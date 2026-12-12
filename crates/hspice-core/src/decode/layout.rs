//! Row layouts, column plans, and the blocked transpose kernel.

use num_complex::{Complex32, Complex64};

use crate::error::{Error, Result};
use crate::hspice::records::Endian;
use crate::model::{Column, ColumnMut, DType, PostVersion, SignalId};

/// Width of an encoded scalar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Prim {
    F32,
    F64,
}

impl Prim {
    pub(crate) const fn size(self) -> usize {
        match self {
            Self::F32 => 4,
            Self::F64 => 8,
        }
    }
}

/// One column inside an encoded row.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Field {
    /// Byte offset within the row.
    pub offset: usize,
    /// Position within the row when counting decoded values.
    pub value_index: usize,
    pub prim: Prim,
    pub complex: bool,
}

/// Shape of one encoded row and of the table framing around rows.
#[derive(Debug, Clone)]
pub(crate) struct RowLayout {
    pub row_bytes: usize,
    pub values_per_row: usize,
    /// One field per column; field 0 is the scale.
    pub fields: Vec<Field>,
    /// Tables end with a value at least [`END_MARKER_THRESHOLD`] in the scale
    /// position.
    pub end_marker: bool,
    /// Each table starts with a sweep value of this width.
    pub sweep: Option<Prim>,
    pub endian: Endian,
}

/// Values at or above this are HSPICE end-of-table markers (nominally 1e30).
pub(crate) const END_MARKER_THRESHOLD: f64 = 9.0e29;

#[inline]
pub(crate) fn is_end_marker(value: f64) -> bool {
    value >= END_MARKER_THRESHOLD
}

impl RowLayout {
    fn build(prims: impl Iterator<Item = (Prim, bool)>) -> (Vec<Field>, usize, usize) {
        let mut fields = Vec::new();
        let mut offset = 0;
        let mut values = 0;
        for (prim, complex) in prims {
            fields.push(Field {
                offset,
                value_index: values,
                prim,
                complex,
            });
            let parts = if complex { 2 } else { 1 };
            offset += parts * prim.size();
            values += parts;
        }
        (fields, offset, values)
    }

    /// Layout of HSPICE binary rows.
    pub(crate) fn hspice(
        version: PostVersion,
        columns: usize,
        complex_signals: usize,
        has_sweep: bool,
        endian: Endian,
    ) -> Self {
        let scale = if version.scale_size() == 8 {
            Prim::F64
        } else {
            Prim::F32
        };
        let value = if version.value_size() == 8 {
            Prim::F64
        } else {
            Prim::F32
        };
        let prims = std::iter::once((scale, false))
            .chain((1..columns).map(|index| (value, index <= complex_signals)));
        let (fields, row_bytes, values_per_row) = Self::build(prims);
        Self {
            row_bytes,
            values_per_row,
            fields,
            end_marker: true,
            sweep: has_sweep.then_some(value),
            endian,
        }
    }

    /// Layout of HSPICE ASCII rows: values arrive already decoded as `f64`.
    pub(crate) fn hspice_ascii(columns: usize, complex_signals: usize, has_sweep: bool) -> Self {
        let mut layout = Self::hspice(
            PostVersion::V2001,
            columns,
            complex_signals,
            has_sweep,
            Endian::Little,
        );
        layout.sweep = has_sweep.then_some(Prim::F64);
        layout
    }

    /// Layout of SPICE3 raw rows: every value is a little-endian `f64`, and
    /// with the `complex` flag every column (the scale included) is a pair.
    pub(crate) fn spice3(columns: usize, complex: bool) -> Self {
        let (fields, row_bytes, values_per_row) =
            Self::build((0..columns).map(|_| (Prim::F64, complex)));
        Self {
            row_bytes,
            values_per_row,
            fields,
            end_marker: false,
            sweep: None,
            endian: Endian::Little,
        }
    }

    pub(crate) fn scale_prim(&self) -> Prim {
        self.fields[0].prim
    }

    /// Scale value of the row starting at `row`.
    #[inline]
    pub(crate) fn scale_of(&self, row: &[u8]) -> f64 {
        read_prim(self.endian, self.scale_prim(), row)
    }
}

/// Reads the value of type `prim` at the start of `bytes`. Callers check
/// that `bytes` holds at least `prim.size()` bytes.
#[inline]
pub(crate) fn read_prim(endian: Endian, prim: Prim, bytes: &[u8]) -> f64 {
    match (prim, endian) {
        (Prim::F32, Endian::Little) => f64::from(Le::f32(field(bytes, 0))),
        (Prim::F32, Endian::Big) => f64::from(Be::f32(field(bytes, 0))),
        (Prim::F64, Endian::Little) => Le::f64(field(bytes, 0)),
        (Prim::F64, Endian::Big) => Be::f64(field(bytes, 0)),
    }
}

/// Requested output precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Precision {
    /// Keep the file's precision: `f32` values stay `f32`. Lossless and
    /// half the memory of `F64` for HSPICE 9601 and 2013 signals.
    #[default]
    Native,
    /// Widen every value to `f64` (or [`Complex64`]).
    F64,
}

/// One selected column and how to decode it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PlanEntry {
    pub id: usize,
    pub field: Field,
    pub dtype: DType,
}

/// The columns to decode, in increasing id order.
#[derive(Debug, Clone)]
pub(crate) struct ColumnPlan {
    pub entries: Vec<PlanEntry>,
    pub columns: usize,
}

impl ColumnPlan {
    /// Plan for `selection` (all columns when `None`). The scale is always
    /// included.
    pub(crate) fn new(
        layout: &RowLayout,
        selection: Option<&[SignalId]>,
        precision: Precision,
    ) -> Self {
        let mut selected = vec![selection.is_none(); layout.fields.len()];
        selected[0] = true;
        for id in selection.unwrap_or_default() {
            if let Some(slot) = selected.get_mut(id.index()) {
                *slot = true;
            }
        }
        let entries = layout
            .fields
            .iter()
            .enumerate()
            .filter(|(index, _)| selected[*index])
            .map(|(id, &field)| PlanEntry {
                id,
                field,
                dtype: output_dtype(field, precision, id == 0),
            })
            .collect();
        Self {
            entries,
            columns: layout.fields.len(),
        }
    }

    pub(crate) fn subset(&self, entries: Vec<PlanEntry>) -> Self {
        Self {
            entries,
            columns: self.columns,
        }
    }

    /// Empty output columns, `None` for unselected ids.
    pub(crate) fn new_columns(&self, capacity: usize) -> Vec<Option<Column>> {
        let mut columns: Vec<Option<Column>> = (0..self.columns).map(|_| None).collect();
        for entry in &self.entries {
            columns[entry.id] = Some(Column::with_capacity(entry.dtype, capacity));
        }
        columns
    }
}

fn output_dtype(field: Field, precision: Precision, is_scale: bool) -> DType {
    let narrow = precision == Precision::Native && field.prim == Prim::F32;
    match (is_scale || !field.complex, narrow) {
        (true, true) => DType::F32,
        (true, false) => DType::F64,
        (false, true) => DType::C32,
        (false, false) => DType::C64,
    }
}

// ============================================================================
// Kernels
// ============================================================================

/// Byte order of encoded values.
pub(crate) trait Order {
    fn f32(bytes: [u8; 4]) -> f32;
    fn f64(bytes: [u8; 8]) -> f64;
}

pub(crate) struct Le;
pub(crate) struct Be;

impl Order for Le {
    #[inline]
    fn f32(bytes: [u8; 4]) -> f32 {
        f32::from_le_bytes(bytes)
    }
    #[inline]
    fn f64(bytes: [u8; 8]) -> f64 {
        f64::from_le_bytes(bytes)
    }
}

impl Order for Be {
    #[inline]
    fn f32(bytes: [u8; 4]) -> f32 {
        f32::from_be_bytes(bytes)
    }
    #[inline]
    fn f64(bytes: [u8; 8]) -> f64 {
        f64::from_be_bytes(bytes)
    }
}

/// The `N` bytes at `offset` in `row`.
///
/// Field offsets come from the row layout, which places every field inside
/// the row, so the zero fallback is never taken; it replaces the panic branch
/// a slice-to-array conversion would otherwise carry, at the same cost.
#[inline]
fn field<const N: usize>(row: &[u8], offset: usize) -> [u8; N] {
    row.get(offset..)
        .and_then(<[u8]>::first_chunk::<N>)
        .copied()
        .unwrap_or([0; N])
}

/// Where one decoded column goes: appended to a [`Column`], or written over
/// a [`ColumnMut`] that holds exactly one value per row.
pub(crate) trait Dest {
    fn dtype(&self) -> DType;
    fn put_f32(self, values: impl ExactSizeIterator<Item = f32>) -> Result<()>;
    fn put_f64(self, values: impl ExactSizeIterator<Item = f64>) -> Result<()>;
    fn put_c32(self, values: impl ExactSizeIterator<Item = Complex32>) -> Result<()>;
    fn put_c64(self, values: impl ExactSizeIterator<Item = Complex64>) -> Result<()>;
}

const WRONG_TYPE: Error = Error::Internal {
    detail: "column type does not match its field",
};

impl Dest for &mut Column {
    fn dtype(&self) -> DType {
        Column::dtype(self)
    }
    #[inline]
    fn put_f32(self, values: impl ExactSizeIterator<Item = f32>) -> Result<()> {
        let Column::F32(out) = self else {
            return Err(WRONG_TYPE);
        };
        out.extend(values);
        Ok(())
    }
    #[inline]
    fn put_f64(self, values: impl ExactSizeIterator<Item = f64>) -> Result<()> {
        let Column::F64(out) = self else {
            return Err(WRONG_TYPE);
        };
        out.extend(values);
        Ok(())
    }
    #[inline]
    fn put_c32(self, values: impl ExactSizeIterator<Item = Complex32>) -> Result<()> {
        let Column::C32(out) = self else {
            return Err(WRONG_TYPE);
        };
        out.extend(values);
        Ok(())
    }
    #[inline]
    fn put_c64(self, values: impl ExactSizeIterator<Item = Complex64>) -> Result<()> {
        let Column::C64(out) = self else {
            return Err(WRONG_TYPE);
        };
        out.extend(values);
        Ok(())
    }
}

/// Overwrites `out` with `values`, which must have the same length.
#[inline]
fn overwrite<T>(out: &mut [T], values: impl ExactSizeIterator<Item = T>) -> Result<()> {
    if values.len() != out.len() {
        return Err(Error::Internal {
            detail: "output length does not match the rows decoded",
        });
    }
    for (slot, value) in out.iter_mut().zip(values) {
        *slot = value;
    }
    Ok(())
}

impl Dest for ColumnMut<'_> {
    fn dtype(&self) -> DType {
        match self {
            Self::F32(_) => DType::F32,
            Self::F64(_) => DType::F64,
            Self::C32(_) => DType::C32,
            Self::C64(_) => DType::C64,
        }
    }
    #[inline]
    fn put_f32(self, values: impl ExactSizeIterator<Item = f32>) -> Result<()> {
        let Self::F32(out) = self else {
            return Err(WRONG_TYPE);
        };
        overwrite(out, values)
    }
    #[inline]
    fn put_f64(self, values: impl ExactSizeIterator<Item = f64>) -> Result<()> {
        let Self::F64(out) = self else {
            return Err(WRONG_TYPE);
        };
        overwrite(out, values)
    }
    #[inline]
    fn put_c32(self, values: impl ExactSizeIterator<Item = Complex32>) -> Result<()> {
        let Self::C32(out) = self else {
            return Err(WRONG_TYPE);
        };
        overwrite(out, values)
    }
    #[inline]
    fn put_c64(self, values: impl ExactSizeIterator<Item = Complex64>) -> Result<()> {
        let Self::C64(out) = self else {
            return Err(WRONG_TYPE);
        };
        overwrite(out, values)
    }
}

/// Decodes one column of whole rows into `out`. Iterating a whole block per
/// column keeps the destination in registers and lets the compiler unroll
/// the loop, instead of touching every column per row.
///
/// # Errors
///
/// [`Error::Internal`] when the output does not fit the field and rows,
/// which [`ColumnPlan`] and the callers rule out.
#[inline]
fn decode_into<O: Order>(
    rows: &[u8],
    row_bytes: usize,
    entry: &PlanEntry,
    out: impl Dest,
) -> Result<()> {
    let off = entry.field.offset;
    let rows = rows.chunks_exact(row_bytes);
    match (entry.field.prim, entry.field.complex, out.dtype()) {
        (Prim::F32, false, DType::F64) => {
            out.put_f64(rows.map(|row| f64::from(O::f32(field(row, off)))))
        }
        // Complex scale values (SPICE3) keep their real part.
        (Prim::F64, _, DType::F64) => out.put_f64(rows.map(|row| O::f64(field(row, off)))),
        (Prim::F32, _, DType::F32) => out.put_f32(rows.map(|row| O::f32(field(row, off)))),
        (Prim::F32, true, DType::C32) => out.put_c32(
            rows.map(|row| Complex32::new(O::f32(field(row, off)), O::f32(field(row, off + 4)))),
        ),
        (Prim::F32, true, DType::C64) => out.put_c64(rows.map(|row| {
            Complex64::new(
                f64::from(O::f32(field(row, off))),
                f64::from(O::f32(field(row, off + 4))),
            )
        })),
        (Prim::F64, true, DType::C64) => out.put_c64(
            rows.map(|row| Complex64::new(O::f64(field(row, off)), O::f64(field(row, off + 8)))),
        ),
        _ => Err(WRONG_TYPE),
    }
}

/// Decodes `rows` (whole rows) for `entry` into `out`, in the layout's byte
/// order.
///
/// # Errors
///
/// See [`decode_into`].
pub(crate) fn decode_entry(
    layout: &RowLayout,
    entry: &PlanEntry,
    rows: &[u8],
    out: impl Dest,
) -> Result<()> {
    match layout.endian {
        Endian::Little => decode_into::<Le>(rows, layout.row_bytes, entry, out),
        Endian::Big => decode_into::<Be>(rows, layout.row_bytes, entry, out),
    }
}

/// The output column planned for `entry`.
fn planned<'a>(columns: &'a mut [Option<Column>], entry: &PlanEntry) -> Result<&'a mut Column> {
    // The error is only built when it is returned: this runs for every
    // value of text data.
    let Some(column) = columns.get_mut(entry.id).and_then(Option::as_mut) else {
        return Err(Error::Internal {
            detail: "planned column is missing",
        });
    };
    Ok(column)
}

/// Plan entries [`decode_f32_quad`] decodes together.
pub(crate) const QUAD: usize = 4;

/// The output type when `entries` are [`QUAD`] real single-precision
/// fields that lie side by side in the row, in order, all decoded to the
/// same real type; `None` otherwise.
pub(crate) fn f32_quad_dtype(entries: &[PlanEntry]) -> Option<DType> {
    let first = entries.first()?;
    let adjacent = entries.len() == QUAD
        && matches!(first.dtype, DType::F32 | DType::F64)
        && entries.iter().enumerate().all(|(index, entry)| {
            entry.field.prim == Prim::F32
                && !entry.field.complex
                && entry.dtype == first.dtype
                && entry.field.offset == first.field.offset + 4 * index
        });
    adjacent.then_some(first.dtype)
}

/// Decodes the [`QUAD`] adjacent single-precision fields at `offset` of
/// every row of `rows` into `outs`. Each row's 16 bytes are read once,
/// which is about 1.7 times as fast as one pass over the rows per field.
pub(crate) fn decode_f32_quad<T: From<f32>>(
    layout: &RowLayout,
    rows: &[u8],
    offset: usize,
    outs: [&mut [T]; QUAD],
) {
    match layout.endian {
        Endian::Little => f32_quad::<Le, T>(rows, layout.row_bytes, offset, outs),
        Endian::Big => f32_quad::<Be, T>(rows, layout.row_bytes, offset, outs),
    }
}

fn f32_quad<O: Order, T: From<f32>>(
    rows: &[u8],
    row_bytes: usize,
    offset: usize,
    outs: [&mut [T]; QUAD],
) {
    let [first, second, third, fourth] = outs;
    let rows = rows.chunks_exact(row_bytes);
    for ((((row, first), second), third), fourth) in
        rows.zip(first).zip(second).zip(third).zip(fourth)
    {
        let bytes: [u8; 4 * QUAD] = field(row, offset);
        let (words, _) = bytes.as_chunks::<4>();
        if let [a, b, c, d] = words {
            *first = T::from(O::f32(*a));
            *second = T::from(O::f32(*b));
            *third = T::from(O::f32(*c));
            *fourth = T::from(O::f32(*d));
        }
    }
}

/// Decodes rows `range` of every planned column into the matching views of
/// `outs`, which hold one view per plan entry, decoding runs of entries
/// that [`f32_quad_dtype`] accepts together.
///
/// # Errors
///
/// [`Error::Internal`] when `outs` does not match `plan`.
pub(crate) fn decode_views(
    layout: &RowLayout,
    plan: &[PlanEntry],
    rows: &[u8],
    outs: &mut [ColumnMut<'_>],
    range: std::ops::Range<usize>,
) -> Result<()> {
    let mut at = 0;
    while let Some(entry) = plan.get(at) {
        let quad = plan.get(at..at + QUAD).and_then(f32_quad_dtype);
        if let (Some(_), Some(views)) = (quad, outs.get_mut(at..at + QUAD)) {
            if decode_quad_views(layout, rows, entry.field.offset, views, &range) {
                at += QUAD;
                continue;
            }
        }
        let Some(out) = outs.get_mut(at) else {
            return Err(Error::Internal {
                detail: "a plan entry has no output view",
            });
        };
        decode_entry(layout, entry, rows, out.slice(range.clone()))?;
        at += 1;
    }
    Ok(())
}

/// Decodes rows `range` of [`QUAD`] views of one real type together;
/// `false` when the views are of mixed or complex types or too short.
fn decode_quad_views(
    layout: &RowLayout,
    rows: &[u8],
    offset: usize,
    views: &mut [ColumnMut<'_>],
    range: &std::ops::Range<usize>,
) -> bool {
    let quad = match views {
        [ColumnMut::F32(first), ColumnMut::F32(second), ColumnMut::F32(third), ColumnMut::F32(fourth)] => {
            sub_views(
                [&mut **first, &mut **second, &mut **third, &mut **fourth],
                range,
            )
            .map(|outs| decode_f32_quad(layout, rows, offset, outs))
        }
        [ColumnMut::F64(first), ColumnMut::F64(second), ColumnMut::F64(third), ColumnMut::F64(fourth)] => {
            sub_views(
                [&mut **first, &mut **second, &mut **third, &mut **fourth],
                range,
            )
            .map(|outs| decode_f32_quad(layout, rows, offset, outs))
        }
        _ => None,
    };
    quad.is_some()
}

/// Rows `range` of each of [`QUAD`] views, or `None` when one is too short.
fn sub_views<'v, T>(
    views: [&'v mut [T]; QUAD],
    range: &std::ops::Range<usize>,
) -> Option<[&'v mut [T]; QUAD]> {
    let [first, second, third, fourth] = views;
    // Each view is moved into `get_mut`, so the parts keep its lifetime.
    Some([
        <[T]>::get_mut(first, range.clone())?,
        <[T]>::get_mut(second, range.clone())?,
        <[T]>::get_mut(third, range.clone())?,
        <[T]>::get_mut(fourth, range.clone())?,
    ])
}

/// Decodes every planned column of the first `n` complete rows of `rows`.
///
/// # Errors
///
/// [`Error::Internal`] when `columns` does not match `plan`.
pub(crate) fn decode_rows(
    layout: &RowLayout,
    plan: &[PlanEntry],
    rows: &[u8],
    n: usize,
    columns: &mut [Option<Column>],
) -> Result<()> {
    let Some(rows) = rows.get(..n * layout.row_bytes) else {
        return Err(Error::Internal {
            detail: "fewer rows than requested to decode",
        });
    };
    for entry in plan {
        decode_entry(layout, entry, rows, planned(columns, entry)?)?;
    }
    Ok(())
}

/// Appends one row of already-decoded values.
///
/// # Errors
///
/// [`Error::Internal`] when `columns` does not match `plan`.
pub(crate) fn push_value_row(
    plan: &[PlanEntry],
    row: &[f64],
    columns: &mut [Option<Column>],
) -> Result<()> {
    let short = || Error::Internal {
        detail: "a value row is shorter than its layout",
    };
    for entry in plan {
        let at = entry.field.value_index;
        let value = *row.get(at).ok_or_else(short)?;
        // The imaginary part follows the real part of a complex value.
        let imaginary = || row.get(at + 1).copied().ok_or_else(short);
        match planned(columns, entry)? {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "Precision::Native stores 32-bit fields as f32 on purpose"
            )]
            Column::F32(values) => values.push(value as f32),
            Column::F64(values) => values.push(value),
            #[expect(
                clippy::cast_possible_truncation,
                reason = "Precision::Native stores 32-bit fields as f32 on purpose"
            )]
            Column::C32(values) => values.push(Complex32::new(value as f32, imaginary()? as f32)),
            Column::C64(values) => values.push(Complex64::new(value, imaginary()?)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn hspice_layout_places_complex_signals_first() {
        let layout = RowLayout::hspice(PostVersion::V9601, 4, 2, false, Endian::Little);
        assert_eq!(layout.row_bytes, 4 + 2 * 8 + 4);
        assert_eq!(layout.values_per_row, 6);
        assert!(layout.fields[2].complex && !layout.fields[3].complex);
        assert_eq!(layout.fields[3].offset, 20);
    }

    #[test]
    fn kernel_decodes_selected_columns_natively() -> TestResult {
        let layout = RowLayout::hspice(PostVersion::V2013, 3, 0, false, Endian::Little);
        let mut bytes = Vec::new();
        for row in 0..3_u8 {
            bytes.extend_from_slice(&f64::from(row).to_le_bytes());
            bytes.extend_from_slice(&(f32::from(row) * 10.0).to_le_bytes());
            bytes.extend_from_slice(&(f32::from(row) * 100.0).to_le_bytes());
        }
        let plan = ColumnPlan::new(&layout, Some(&[SignalId::from_index(2)]), Precision::Native);
        let mut columns = plan.new_columns(0);
        decode_rows(&layout, &plan.entries, &bytes, 3, &mut columns)?;
        assert_eq!(columns[0], Some(Column::F64(vec![0.0, 1.0, 2.0])));
        assert!(columns[1].is_none());
        assert_eq!(columns[2], Some(Column::F32(vec![0.0, 100.0, 200.0])));
        Ok(())
    }
}

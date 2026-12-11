//! Row layouts, column plans, and the blocked transpose kernel.

use num_complex::{Complex32, Complex64};

use crate::hspice::records::Endian;
use crate::model::{Column, DType, PostVersion, SignalId};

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

#[inline]
pub(crate) fn read_prim(endian: Endian, prim: Prim, bytes: &[u8]) -> f64 {
    match (prim, endian) {
        (Prim::F32, Endian::Little) => f64::from(Le::f32(bytes)),
        (Prim::F32, Endian::Big) => f64::from(Be::f32(bytes)),
        (Prim::F64, Endian::Little) => Le::f64(bytes),
        (Prim::F64, Endian::Big) => Be::f64(bytes),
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

pub(crate) trait Order {
    fn f32(bytes: &[u8]) -> f32;
    fn f64(bytes: &[u8]) -> f64;
}

pub(crate) struct Le;
pub(crate) struct Be;

impl Order for Le {
    #[inline(always)]
    fn f32(bytes: &[u8]) -> f32 {
        f32::from_le_bytes(bytes[..4].try_into().expect("4 bytes"))
    }
    #[inline(always)]
    fn f64(bytes: &[u8]) -> f64 {
        f64::from_le_bytes(bytes[..8].try_into().expect("8 bytes"))
    }
}

impl Order for Be {
    #[inline(always)]
    fn f32(bytes: &[u8]) -> f32 {
        f32::from_be_bytes(bytes[..4].try_into().expect("4 bytes"))
    }
    #[inline(always)]
    fn f64(bytes: &[u8]) -> f64 {
        f64::from_be_bytes(bytes[..8].try_into().expect("8 bytes"))
    }
}

/// Decodes one column of `n` complete rows, appending to `out`. Iterating
/// a whole block per column keeps the destination in registers and lets the
/// compiler unroll the loop, instead of touching every column per row.
#[inline]
fn decode_column<O: Order>(rows: &[u8], row_bytes: usize, entry: &PlanEntry, out: &mut Column) {
    let off = entry.field.offset;
    let rows = rows.chunks_exact(row_bytes);
    match (entry.field.prim, entry.field.complex, out) {
        (Prim::F32, false, Column::F32(values)) => {
            values.extend(rows.map(|row| O::f32(&row[off..])));
        }
        (Prim::F32, false, Column::F64(values)) => {
            values.extend(rows.map(|row| f64::from(O::f32(&row[off..]))));
        }
        (Prim::F64, _, Column::F64(values)) => {
            // Complex scale values (SPICE3) keep their real part.
            values.extend(rows.map(|row| O::f64(&row[off..])));
        }
        (Prim::F32, _, Column::F32(values)) => {
            values.extend(rows.map(|row| O::f32(&row[off..])));
        }
        (Prim::F32, true, Column::C32(values)) => {
            values.extend(
                rows.map(|row| Complex32::new(O::f32(&row[off..]), O::f32(&row[off + 4..]))),
            );
        }
        (Prim::F32, true, Column::C64(values)) => {
            values.extend(rows.map(|row| {
                Complex64::new(
                    f64::from(O::f32(&row[off..])),
                    f64::from(O::f32(&row[off + 4..])),
                )
            }));
        }
        (Prim::F64, true, Column::C64(values)) => {
            values.extend(
                rows.map(|row| Complex64::new(O::f64(&row[off..]), O::f64(&row[off + 8..]))),
            );
        }
        (prim, complex, out) => unreachable!(
            "no kernel for {prim:?} complex={complex} into {:?}",
            out.dtype()
        ),
    }
}

/// Decodes every planned column of `n` complete rows.
pub(crate) fn decode_rows(
    layout: &RowLayout,
    plan: &[PlanEntry],
    rows: &[u8],
    n: usize,
    columns: &mut [Option<Column>],
) {
    let rows = &rows[..n * layout.row_bytes];
    match layout.endian {
        Endian::Little => {
            for entry in plan {
                let out = columns[entry.id].as_mut().expect("planned column");
                decode_column::<Le>(rows, layout.row_bytes, entry, out);
            }
        }
        Endian::Big => {
            for entry in plan {
                let out = columns[entry.id].as_mut().expect("planned column");
                decode_column::<Be>(rows, layout.row_bytes, entry, out);
            }
        }
    }
}

/// Appends one row of already-decoded values.
pub(crate) fn push_value_row(plan: &[PlanEntry], row: &[f64], columns: &mut [Option<Column>]) {
    for entry in plan {
        let at = entry.field.value_index;
        let value = row[at];
        match columns[entry.id].as_mut().expect("planned column") {
            #[allow(clippy::cast_possible_truncation)]
            Column::F32(values) => values.push(value as f32),
            Column::F64(values) => values.push(value),
            #[allow(clippy::cast_possible_truncation)]
            Column::C32(values) => values.push(Complex32::new(value as f32, row[at + 1] as f32)),
            Column::C64(values) => values.push(Complex64::new(value, row[at + 1])),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hspice_layout_places_complex_signals_first() {
        let layout = RowLayout::hspice(PostVersion::V9601, 4, 2, false, Endian::Little);
        assert_eq!(layout.row_bytes, 4 + 2 * 8 + 4);
        assert_eq!(layout.values_per_row, 6);
        assert!(layout.fields[2].complex && !layout.fields[3].complex);
        assert_eq!(layout.fields[3].offset, 20);
    }

    #[test]
    fn kernel_decodes_selected_columns_natively() {
        let layout = RowLayout::hspice(PostVersion::V2013, 3, 0, false, Endian::Little);
        let mut bytes = Vec::new();
        for row in 0..3_u8 {
            bytes.extend_from_slice(&f64::from(row).to_le_bytes());
            bytes.extend_from_slice(&(f32::from(row) * 10.0).to_le_bytes());
            bytes.extend_from_slice(&(f32::from(row) * 100.0).to_le_bytes());
        }
        let plan = ColumnPlan::new(&layout, Some(&[SignalId::from_index(2)]), Precision::Native);
        let mut columns = plan.new_columns(0);
        decode_rows(&layout, &plan.entries, &bytes, 3, &mut columns);
        assert_eq!(columns[0], Some(Column::F64(vec![0.0, 1.0, 2.0])));
        assert!(columns[1].is_none());
        assert_eq!(columns[2], Some(Column::F32(vec![0.0, 100.0, 200.0])));
    }
}

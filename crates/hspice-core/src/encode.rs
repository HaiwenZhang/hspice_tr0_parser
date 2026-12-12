//! Column-to-row encoding for the writers.
//!
//! The writers store rows of little-endian values, while waveforms hold
//! columns. [`encode_rows`] lays out a batch of rows by walking one column at
//! a time over a block of rows small enough to stay in cache, checks each
//! value on the way with a branch-free pass, and splits large batches by row
//! range over several threads.

use std::ops::Range;

use crate::model::{Column, Complex32, Complex64};

/// Output rows encoded per block of one column pass: small enough that the
/// block stays in the core's L2 cache.
const BLOCK_BYTES: usize = 256 << 10;

/// Values checked per step before looking for the one that failed.
const CHECK_STEP: usize = 1024;

/// Which part of a column's values a field holds. Real columns have an
/// imaginary part of zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    Re,
    Im,
}

/// How a field is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Width {
    F32,
    F64,
}

impl Width {
    pub(crate) const fn bytes(self) -> usize {
        match self {
            Self::F32 => 4,
            Self::F64 => 8,
        }
    }
}

/// Which values a field accepts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Check {
    /// Any value.
    Any,
    /// Finite, and below `limit` once stored at the field's width.
    Below { limit: f64 },
    /// Only zero; the field is not stored (an imaginary part a format
    /// cannot hold).
    Zero,
}

/// One value of an output row.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Field {
    /// Index into the columns given to [`encode_rows`].
    pub column: usize,
    pub part: Part,
    pub width: Width,
    /// Byte offset in the row; unused for [`Check::Zero`].
    pub offset: usize,
    pub check: Check,
}

/// A value [`encode_rows`] refused.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rejected {
    /// Index of the field in the row format.
    pub field: usize,
    pub value: f64,
}

/// Lays out rows `rows` of `columns` as `row_bytes`-byte rows of `fields`
/// into `out`, with up to `threads` threads.
///
/// `out` must hold exactly `rows.len() * row_bytes` bytes, every column at
/// least `rows.end` values, and every stored field must fit in a row; the
/// caller checks all three (see [`fits`]).
///
/// # Errors
///
/// The first value found that its field does not accept. With several
/// threads this is not necessarily the first in row order.
pub(crate) fn encode_rows(
    fields: &[Field],
    row_bytes: usize,
    columns: &[&Column],
    rows: Range<usize>,
    out: &mut [u8],
    threads: usize,
) -> Result<(), Rejected> {
    let count = rows.end.saturating_sub(rows.start);
    let row_bytes = row_bytes.max(1);
    let share = count.div_ceil(threads.max(1)).max(1);
    let pieces: Vec<(usize, &mut [u8])> = out
        .chunks_mut(share * row_bytes)
        .enumerate()
        .map(|(index, piece)| (rows.start + index * share, piece))
        .collect();
    crate::parallel::map(pieces, threads, |(first, piece)| {
        encode_piece(fields, row_bytes, columns, first, piece)
    })
    .into_iter()
    .collect()
}

/// Whether every stored field of `fields` fits in a `row_bytes`-byte row.
pub(crate) fn fits(fields: &[Field], row_bytes: usize) -> bool {
    fields
        .iter()
        .all(|field| field.check == Check::Zero || field.offset + field.width.bytes() <= row_bytes)
}

/// Encodes the rows of `out`, which start at row `first`, block by block.
fn encode_piece(
    fields: &[Field],
    row_bytes: usize,
    columns: &[&Column],
    first: usize,
    out: &mut [u8],
) -> Result<(), Rejected> {
    let block_rows = (BLOCK_BYTES / row_bytes).max(16);
    for (index, block) in out.chunks_mut(block_rows * row_bytes).enumerate() {
        let start = first + index * block_rows;
        let rows = start..start + block.len() / row_bytes;
        for (at, field) in fields.iter().enumerate() {
            let Some(column) = columns.get(field.column) else {
                continue;
            };
            encode_field(field, column, rows.clone(), row_bytes, block)
                .map_err(|value| Rejected { field: at, value })?;
        }
    }
    Ok(())
}

/// Checks and stores one field of rows `rows`. Returns the refused value.
fn encode_field(
    field: &Field,
    column: &Column,
    rows: Range<usize>,
    stride: usize,
    out: &mut [u8],
) -> Result<(), f64> {
    let re = |c: Complex32| c.re;
    let im = |c: Complex32| c.im;
    let re64 = |c: Complex64| c.re;
    let im64 = |c: Complex64| c.im;
    match (column, field.part) {
        (Column::F32(values), Part::Re) => {
            store_f32(field, slice(values, &rows), stride, out, |v: f32| v)
        }
        (Column::F64(values), Part::Re) => {
            store_f64(field, slice(values, &rows), stride, out, |v: f64| v)
        }
        (Column::C32(values), Part::Re) => store_f32(field, slice(values, &rows), stride, out, re),
        (Column::C32(values), Part::Im) => store_f32(field, slice(values, &rows), stride, out, im),
        (Column::C64(values), Part::Re) => {
            store_f64(field, slice(values, &rows), stride, out, re64)
        }
        (Column::C64(values), Part::Im) => {
            store_f64(field, slice(values, &rows), stride, out, im64)
        }
        // The imaginary part of a real value is zero, which every check
        // accepts.
        (Column::F32(_) | Column::F64(_), Part::Im) => {
            let zeros = std::iter::repeat_n(0.0_f64, rows.len());
            match (field.check, field.width) {
                (Check::Zero, _) => {}
                (_, Width::F32) => scatter(out, stride, field.offset, zeros, |_| [0; 4]),
                (_, Width::F64) => scatter(out, stride, field.offset, zeros, f64::to_le_bytes),
            }
            Ok(())
        }
    }
}

fn slice<'a, T>(values: &'a [T], rows: &Range<usize>) -> &'a [T] {
    values.get(rows.clone()).unwrap_or_default()
}

/// Checks and stores values that are `f32` at the source.
fn store_f32<T: Copy>(
    field: &Field,
    values: &[T],
    stride: usize,
    out: &mut [u8],
    get: impl Fn(T) -> f32 + Copy,
) -> Result<(), f64> {
    match field.check {
        Check::Any => {}
        Check::Zero => return check(values, |v| get(v) == 0.0, |v| f64::from(get(v))),
        Check::Below { limit } => match field.width {
            Width::F32 => {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "the limit is an f32 end marker"
                )]
                let limit = limit as f32;
                check(
                    values,
                    |v| get(v).is_finite() & (get(v) < limit),
                    |v| f64::from(get(v)),
                )?;
            }
            Width::F64 => check(
                values,
                |v| get(v).is_finite() & (f64::from(get(v)) < limit),
                |v| f64::from(get(v)),
            )?,
        },
    }
    match field.width {
        Width::F32 => scatter(out, stride, field.offset, values.iter().copied(), |v| {
            get(v).to_le_bytes()
        }),
        Width::F64 => scatter(out, stride, field.offset, values.iter().copied(), |v| {
            f64::from(get(v)).to_le_bytes()
        }),
    }
    Ok(())
}

/// Checks and stores values that are `f64` at the source.
fn store_f64<T: Copy>(
    field: &Field,
    values: &[T],
    stride: usize,
    out: &mut [u8],
    get: impl Fn(T) -> f64 + Copy,
) -> Result<(), f64> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the field stores f32; the check rejects values f32 cannot hold"
    )]
    let narrow = move |v: T| get(v) as f32;
    match field.check {
        Check::Any => {}
        Check::Zero => return check(values, |v| get(v) == 0.0, get),
        Check::Below { limit } => match field.width {
            Width::F32 => {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "the limit is an f32 end marker"
                )]
                let limit = limit as f32;
                check(
                    values,
                    |v| get(v).is_finite() & narrow(v).is_finite() & (narrow(v) < limit),
                    get,
                )?;
            }
            Width::F64 => check(values, |v| get(v).is_finite() & (get(v) < limit), get)?,
        },
    }
    match field.width {
        Width::F32 => scatter(out, stride, field.offset, values.iter().copied(), |v| {
            narrow(v).to_le_bytes()
        }),
        Width::F64 => scatter(out, stride, field.offset, values.iter().copied(), |v| {
            get(v).to_le_bytes()
        }),
    }
    Ok(())
}

/// Whether `accept` holds for every value. Each step is checked without
/// branches, so it vectorizes; only a failing step is searched for the value
/// to report.
fn check<T: Copy>(
    values: &[T],
    accept: impl Fn(T) -> bool + Copy,
    report: impl Fn(T) -> f64,
) -> Result<(), f64> {
    for step in values.chunks(CHECK_STEP) {
        if !step.iter().fold(true, |ok, &value| ok & accept(value)) {
            if let Some(&value) = step.iter().find(|&&value| !accept(value)) {
                return Err(report(value));
            }
        }
    }
    Ok(())
}

/// Stores `encode(value)` at byte `offset` of each `stride`-byte row of
/// `out`, one row per value.
#[inline]
fn scatter<T, const N: usize>(
    out: &mut [u8],
    stride: usize,
    offset: usize,
    values: impl Iterator<Item = T>,
    encode: impl Fn(T) -> [u8; N],
) {
    for (row, value) in out.chunks_exact_mut(stride).zip(values) {
        if let Some(field) = row.get_mut(offset..offset + N) {
            field.copy_from_slice(&encode(value));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{encode_rows, fits, Check, Field, Part, Rejected, Width};
    use crate::model::{Column, Complex32};

    fn field(column: usize, part: Part, width: Width, offset: usize, check: Check) -> Field {
        Field {
            column,
            part,
            width,
            offset,
            check,
        }
    }

    #[test]
    fn rows_interleave_columns_at_their_widths() -> Result<(), Rejected> {
        let time = Column::F64((0..1000).map(f64::from).collect());
        let wave = Column::C32(
            (0..1000_u16)
                .map(|i| Complex32::new(f32::from(i), -f32::from(i)))
                .collect(),
        );
        let fields = [
            field(0, Part::Re, Width::F64, 0, Check::Any),
            field(1, Part::Re, Width::F32, 8, Check::Any),
            field(1, Part::Im, Width::F64, 12, Check::Any),
        ];
        assert!(fits(&fields, 20));
        for threads in [1, 3] {
            let mut out = vec![0_u8; 990 * 20];
            encode_rows(&fields, 20, &[&time, &wave], 10..1000, &mut out, threads)?;
            for (row, index) in out.as_chunks::<20>().0.iter().zip(10_u16..) {
                let expected = f64::from(index);
                assert_eq!(row[..8], expected.to_le_bytes());
                #[expect(clippy::cast_possible_truncation, reason = "test values are small")]
                let narrow = expected as f32;
                assert_eq!(row[8..12], narrow.to_le_bytes());
                assert_eq!(row[12..], (-expected).to_le_bytes());
            }
        }
        Ok(())
    }

    #[test]
    fn refused_values_name_their_field() {
        let mut values = vec![1.0_f64; 5000];
        values[4321] = 2.0e30;
        let column = Column::F64(values);
        let fields = [field(
            0,
            Part::Re,
            Width::F32,
            0,
            Check::Below { limit: 1.0e30 },
        )];
        let mut out = vec![0_u8; 5000 * 4];
        let refused = encode_rows(&fields, 4, &[&column], 0..5000, &mut out, 4);
        assert_eq!(
            refused,
            Err(Rejected {
                field: 0,
                value: 2.0e30
            })
        );

        let complex = Column::C32(vec![Complex32::new(1.0, 0.5); 10]);
        let fields = [
            field(0, Part::Re, Width::F64, 0, Check::Any),
            field(0, Part::Im, Width::F64, 0, Check::Zero),
        ];
        let mut out = vec![0_u8; 10 * 8];
        let refused = encode_rows(&fields, 8, &[&complex], 0..10, &mut out, 1);
        assert_eq!(
            refused,
            Err(Rejected {
                field: 1,
                value: 0.5
            })
        );
    }
}

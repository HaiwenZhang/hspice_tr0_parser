//! Incremental decoding of HSPICE value streams into column-major tables.
//!
//! The builder consumes the logical value stream (record framing already
//! removed) and recognizes end-of-table markers only at row boundaries, so a
//! table may end anywhere inside a record and the next sweep may start in the
//! same record. It supports the float32 (9601), float64 (2001), and
//! mixed-precision (2013) layouts, and skips decoding unselected columns.

use std::collections::VecDeque;

use num_complex::Complex64;

use crate::types::{DataTable, Endian, PostVersion, VectorData, END_MARKER_THRESHOLD};

trait ValueDecoder {
    const SIZE: usize;

    fn decode(bytes: &[u8]) -> f64;
}

struct F32Little;
struct F32Big;
struct F64Little;
struct F64Big;

impl ValueDecoder for F32Little {
    const SIZE: usize = 4;

    #[inline]
    fn decode(bytes: &[u8]) -> f64 {
        f64::from(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
}

impl ValueDecoder for F32Big {
    const SIZE: usize = 4;

    #[inline]
    fn decode(bytes: &[u8]) -> f64 {
        f64::from(f32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
}

impl ValueDecoder for F64Little {
    const SIZE: usize = 8;

    #[inline]
    fn decode(bytes: &[u8]) -> f64 {
        f64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])
    }
}

impl ValueDecoder for F64Big {
    const SIZE: usize = 8;

    #[inline]
    fn decode(bytes: &[u8]) -> f64 {
        f64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])
    }
}

/// Returns whether a value at a row boundary terminates the current table.
#[inline]
pub(crate) fn is_end_marker(value: f64) -> bool {
    value >= END_MARKER_THRESHOLD
}

/// Shape of one HSPICE data table.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TableLayout {
    pub version: PostVersion,
    /// Scale plus signal vectors.
    pub num_vectors: usize,
    /// Leading signals stored as (real, imaginary) pairs.
    pub num_complex_signals: usize,
    /// Whether each table starts with a sweep value.
    pub has_sweep: bool,
}

impl TableLayout {
    /// Encoded values in one row, counting each complex part separately.
    #[must_use]
    pub(crate) const fn values_per_row(&self) -> usize {
        self.num_vectors + self.num_complex_signals
    }

    /// Encoded bytes in one row.
    #[must_use]
    pub(crate) const fn row_bytes(&self) -> usize {
        self.version.scale_size() + (self.values_per_row() - 1) * self.version.value_size()
    }
}

enum VectorBuilder {
    Real(Vec<f64>),
    Complex(Vec<Complex64>),
    Skipped,
}

/// Rows decoded for one table, or for a contiguous slice of one table.
#[derive(Debug)]
pub(crate) struct TablePart {
    pub sweep_index: usize,
    pub sweep_value: Option<f64>,
    /// One entry per vector; `None` for unselected vectors.
    pub vectors: Vec<Option<VectorData>>,
}

impl TablePart {
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.vectors
            .first()
            .and_then(Option::as_ref)
            .map_or(0, VectorData::len)
    }

    /// Converts a part with every vector selected into a public table.
    pub(crate) fn into_data_table(self) -> DataTable {
        DataTable {
            sweep_value: self.sweep_value,
            vectors: self
                .vectors
                .into_iter()
                .map(|vector| vector.unwrap_or(VectorData::Real(Vec::new())))
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    SweepValue,
    Rows,
    Done,
}

/// Decodes rows directly into final vectors, preserving partial rows across
/// record boundaries.
pub(crate) struct DataTableBuilder {
    layout: TableLayout,
    selected: Vec<bool>,
    expected_tables: usize,
    capacity: usize,
    phase: Phase,
    sweep_index: usize,
    sweep_value: Option<f64>,
    vectors: Vec<VectorBuilder>,
    /// Encoded bytes of an incomplete unit split across records.
    carry: Vec<u8>,
    /// Decoded values of an incomplete row (value-level input).
    pending: Vec<f64>,
    completed: VecDeque<TablePart>,
}

impl DataTableBuilder {
    /// Creates a builder expecting `expected_tables` tables.
    ///
    /// `selection` marks vectors to decode; the scale vector is always decoded.
    pub(crate) fn new(
        layout: TableLayout,
        selection: Option<&[bool]>,
        expected_tables: usize,
        capacity: usize,
    ) -> Self {
        let selected = (0..layout.num_vectors)
            .map(|index| {
                index == 0 || selection.is_none_or(|s| s.get(index).copied().unwrap_or(false))
            })
            .collect();
        let mut builder = Self {
            layout,
            selected,
            expected_tables: expected_tables.max(1),
            capacity,
            phase: Phase::Rows,
            sweep_index: 0,
            sweep_value: None,
            vectors: Vec::new(),
            carry: Vec::new(),
            pending: Vec::with_capacity(layout.values_per_row()),
            completed: VecDeque::new(),
        };
        builder.vectors = builder.new_vectors(capacity);
        builder.phase = builder.table_start_phase();
        builder
    }

    fn table_start_phase(&self) -> Phase {
        if self.layout.has_sweep {
            Phase::SweepValue
        } else {
            Phase::Rows
        }
    }

    fn new_vectors(&self, capacity: usize) -> Vec<VectorBuilder> {
        (0..self.layout.num_vectors)
            .map(|index| {
                if !self.selected[index] {
                    VectorBuilder::Skipped
                } else if index > 0 && index - 1 < self.layout.num_complex_signals {
                    VectorBuilder::Complex(Vec::with_capacity(capacity))
                } else {
                    VectorBuilder::Real(Vec::with_capacity(capacity))
                }
            })
            .collect()
    }

    /// Whether every expected table has been terminated by an end marker.
    #[must_use]
    pub(crate) fn is_done(&self) -> bool {
        self.phase == Phase::Done
    }

    /// Number of rows decoded for the current, unfinished table.
    #[must_use]
    pub(crate) fn current_len(&self) -> usize {
        match self.vectors.first() {
            Some(VectorBuilder::Real(values)) => values.len(),
            Some(VectorBuilder::Complex(values)) => values.len(),
            _ => 0,
        }
    }

    /// Number of tables terminated so far.
    #[must_use]
    pub(crate) fn completed_tables(&self) -> usize {
        self.sweep_index
    }

    /// Encoded bytes or decoded values belonging to an incomplete unit.
    #[must_use]
    pub(crate) fn trailing_len(&self) -> usize {
        self.carry.len() + self.pending.len()
    }

    /// Removes the oldest terminated table part.
    pub(crate) fn pop_completed(&mut self) -> Option<TablePart> {
        self.completed.pop_front()
    }

    /// Drains rows decoded for the current table, keeping its sweep state.
    pub(crate) fn take_current(&mut self, next_capacity: usize) -> TablePart {
        TablePart {
            sweep_index: self.sweep_index,
            sweep_value: self.sweep_value,
            vectors: self.take_vectors(next_capacity),
        }
    }

    fn take_vectors(&mut self, capacity: usize) -> Vec<Option<VectorData>> {
        self.vectors
            .iter_mut()
            .map(|builder| builder.take(capacity))
            .collect()
    }

    fn finish_table(&mut self) {
        let vectors = self.take_vectors(self.capacity);
        self.completed.push_back(TablePart {
            sweep_index: self.sweep_index,
            sweep_value: self.sweep_value.take(),
            vectors,
        });
        self.sweep_index += 1;
        self.phase = if self.sweep_index >= self.expected_tables {
            Phase::Done
        } else {
            self.table_start_phase()
        };
    }

    // ------------------------------------------------------------------
    // Encoded (binary) input
    // ------------------------------------------------------------------

    /// Appends the payload of one record. Rows and values may span records.
    pub(crate) fn push_raw_block(&mut self, bytes: &[u8], endian: Endian) {
        match (self.layout.version, endian) {
            (PostVersion::V9601, Endian::Little) => self.push_bytes::<F32Little, F32Little>(bytes),
            (PostVersion::V9601, Endian::Big) => self.push_bytes::<F32Big, F32Big>(bytes),
            (PostVersion::V2001, Endian::Little) => self.push_bytes::<F64Little, F64Little>(bytes),
            (PostVersion::V2001, Endian::Big) => self.push_bytes::<F64Big, F64Big>(bytes),
            (PostVersion::V2013, Endian::Little) => self.push_bytes::<F64Little, F32Little>(bytes),
            (PostVersion::V2013, Endian::Big) => self.push_bytes::<F64Big, F32Big>(bytes),
        }
    }

    fn push_bytes<X: ValueDecoder, V: ValueDecoder>(&mut self, mut input: &[u8]) {
        if self.layout.num_vectors == 0 {
            return;
        }
        // Complete a unit split across the previous record boundary.
        while !self.carry.is_empty() && !input.is_empty() {
            let need = self.unit_size::<X, V>(&self.carry);
            let take = need.saturating_sub(self.carry.len()).min(input.len());
            self.carry.extend_from_slice(&input[..take]);
            input = &input[take..];

            let carry = std::mem::take(&mut self.carry);
            let used = self.decode_units::<X, V>(&carry);
            self.carry = carry;
            self.carry.drain(..used);
            if used == 0 && take == 0 {
                break;
            }
        }
        if self.carry.is_empty() {
            let used = self.decode_units::<X, V>(input);
            self.carry.extend_from_slice(&input[used..]);
        } else {
            self.carry.extend_from_slice(input);
        }
    }

    /// Bytes needed by the next unit, given the bytes already buffered.
    fn unit_size<X: ValueDecoder, V: ValueDecoder>(&self, buffered: &[u8]) -> usize {
        match self.phase {
            Phase::Done => 0,
            Phase::SweepValue => V::SIZE,
            Phase::Rows if buffered.len() < X::SIZE => X::SIZE,
            Phase::Rows if is_end_marker(X::decode(buffered)) => X::SIZE,
            Phase::Rows => self.layout.row_bytes(),
        }
    }

    /// Decodes complete units from `data`, returning the bytes consumed.
    fn decode_units<X: ValueDecoder, V: ValueDecoder>(&mut self, data: &[u8]) -> usize {
        let row_bytes = self.layout.row_bytes();
        let mut pos = 0;
        loop {
            let rest = &data[pos..];
            match self.phase {
                Phase::Done => return data.len(),
                Phase::SweepValue => {
                    if rest.len() < V::SIZE {
                        break;
                    }
                    self.sweep_value = Some(V::decode(rest));
                    pos += V::SIZE;
                    self.phase = Phase::Rows;
                }
                Phase::Rows => {
                    if rest.len() < X::SIZE {
                        break;
                    }
                    let scale = X::decode(rest);
                    if is_end_marker(scale) {
                        pos += X::SIZE;
                        self.finish_table();
                        continue;
                    }
                    if rest.len() < row_bytes {
                        break;
                    }
                    Self::push_encoded_row::<V>(
                        &mut self.vectors,
                        self.layout.num_complex_signals,
                        scale,
                        &rest[X::SIZE..row_bytes],
                    );
                    pos += row_bytes;
                }
            }
        }
        pos
    }

    #[inline]
    fn push_encoded_row<V: ValueDecoder>(
        vectors: &mut [VectorBuilder],
        num_complex_signals: usize,
        scale_value: f64,
        values: &[u8],
    ) {
        let Some((scale, signals)) = vectors.split_first_mut() else {
            return;
        };
        if let VectorBuilder::Real(scale) = scale {
            scale.push(scale_value);
        }

        if num_complex_signals == 0 {
            for (signal, raw) in signals.iter_mut().zip(values.chunks_exact(V::SIZE)) {
                if let VectorBuilder::Real(signal) = signal {
                    signal.push(V::decode(raw));
                }
            }
            return;
        }

        let mut offset = 0;
        for (index, signal) in signals.iter_mut().enumerate() {
            if index < num_complex_signals {
                if let VectorBuilder::Complex(signal) = signal {
                    signal.push(Complex64::new(
                        V::decode(&values[offset..]),
                        V::decode(&values[offset + V::SIZE..]),
                    ));
                }
                offset += 2 * V::SIZE;
            } else {
                if let VectorBuilder::Real(signal) = signal {
                    signal.push(V::decode(&values[offset..]));
                }
                offset += V::SIZE;
            }
        }
    }

    // ------------------------------------------------------------------
    // Decoded (ASCII) input
    // ------------------------------------------------------------------

    /// Appends one already-decoded value of the logical value stream.
    pub(crate) fn push_value(&mut self, value: f64) {
        match self.phase {
            Phase::Done => {}
            Phase::SweepValue => {
                self.sweep_value = Some(value);
                self.phase = Phase::Rows;
            }
            Phase::Rows => {
                if self.pending.is_empty() && is_end_marker(value) {
                    self.finish_table();
                    return;
                }
                self.pending.push(value);
                if self.pending.len() == self.layout.values_per_row() {
                    Self::push_row(
                        &mut self.vectors,
                        self.layout.num_complex_signals,
                        &self.pending,
                    );
                    self.pending.clear();
                }
            }
        }
    }

    #[inline]
    fn push_row(vectors: &mut [VectorBuilder], num_complex_signals: usize, row: &[f64]) {
        let Some((scale, signals)) = vectors.split_first_mut() else {
            return;
        };
        if let VectorBuilder::Real(scale) = scale {
            scale.push(row[0]);
        }

        let mut column = 1;
        for (index, signal) in signals.iter_mut().enumerate() {
            if index < num_complex_signals {
                if let VectorBuilder::Complex(signal) = signal {
                    signal.push(Complex64::new(row[column], row[column + 1]));
                }
                column += 2;
            } else {
                if let VectorBuilder::Real(signal) = signal {
                    signal.push(row[column]);
                }
                column += 1;
            }
        }
    }
}

impl VectorBuilder {
    fn take(&mut self, capacity: usize) -> Option<VectorData> {
        match self {
            Self::Real(values) => Some(VectorData::Real(std::mem::replace(
                values,
                Vec::with_capacity(capacity),
            ))),
            Self::Complex(values) => Some(VectorData::Complex(std::mem::replace(
                values,
                Vec::with_capacity(capacity),
            ))),
            Self::Skipped => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(version: PostVersion, has_sweep: bool) -> TableLayout {
        TableLayout {
            version,
            num_vectors: 3,
            num_complex_signals: 0,
            has_sweep,
        }
    }

    fn f32s(values: &[f32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    fn real(part: &TablePart, index: usize) -> &[f64] {
        part.vectors[index]
            .as_ref()
            .and_then(VectorData::as_real_slice)
            .expect("real vector")
    }

    #[test]
    fn end_marker_inside_record_starts_next_sweep() {
        let bytes = f32s(&[
            1.0, 0.0, 10.0, 20.0, 1.0, 11.0, 21.0, 1e30, // sweep 1
            2.0, 0.0, 12.0, 22.0, 1e30, // sweep 2 in the same record
        ]);
        let mut builder = DataTableBuilder::new(layout(PostVersion::V9601, true), None, 2, 0);
        builder.push_raw_block(&bytes, Endian::Little);

        assert!(builder.is_done());
        let first = builder.pop_completed().unwrap();
        let second = builder.pop_completed().unwrap();
        assert_eq!(first.sweep_value, Some(1.0));
        assert_eq!(real(&first, 0), [0.0, 1.0]);
        assert_eq!(second.sweep_value, Some(2.0));
        assert_eq!(real(&second, 2), [22.0]);
    }

    #[test]
    fn rows_and_values_split_across_records() {
        let mut bytes = Vec::new();
        for row in 0..4 {
            bytes.extend_from_slice(&f64::from(row).to_le_bytes());
            bytes.extend_from_slice(&f32s(&[row as f32 * 10.0, row as f32 * 100.0]));
        }
        bytes.extend_from_slice(&1e30_f64.to_le_bytes());

        let mut builder = DataTableBuilder::new(layout(PostVersion::V2013, false), None, 1, 0);
        // Split at awkward offsets, including inside an f64 scale value.
        for chunk in bytes.chunks(3) {
            builder.push_raw_block(chunk, Endian::Little);
        }

        assert!(builder.is_done());
        let table = builder.pop_completed().unwrap();
        assert_eq!(real(&table, 0), [0.0, 1.0, 2.0, 3.0]);
        assert_eq!(real(&table, 2), [0.0, 100.0, 200.0, 300.0]);
    }

    #[test]
    fn unselected_vectors_are_not_decoded() {
        let bytes = f32s(&[0.0, 1.0, 2.0, 1.0, 3.0, 4.0, 1e30]);
        let mut builder = DataTableBuilder::new(
            layout(PostVersion::V9601, false),
            Some(&[false, false, true]),
            1,
            0,
        );
        builder.push_raw_block(&bytes, Endian::Little);

        let table = builder.pop_completed().unwrap();
        assert_eq!(real(&table, 0), [0.0, 1.0]);
        assert!(table.vectors[1].is_none());
        assert_eq!(real(&table, 2), [2.0, 4.0]);
    }

    #[test]
    fn data_after_last_table_is_ignored() {
        let bytes = f32s(&[0.0, 1.0, 2.0, 1e30, 9.0, 9.0]);
        let mut builder = DataTableBuilder::new(layout(PostVersion::V9601, false), None, 1, 0);
        builder.push_raw_block(&bytes, Endian::Little);

        assert!(builder.is_done());
        assert_eq!(builder.trailing_len(), 0);
        assert_eq!(builder.pop_completed().unwrap().len(), 1);
    }

    #[test]
    fn missing_end_marker_keeps_complete_rows() {
        let bytes = f32s(&[0.0, 1.0, 2.0, 1.0, 3.0]);
        let mut builder = DataTableBuilder::new(layout(PostVersion::V9601, false), None, 1, 0);
        builder.push_raw_block(&bytes, Endian::Little);

        assert!(!builder.is_done());
        assert_eq!(builder.current_len(), 1);
        assert_eq!(builder.trailing_len(), 8);
    }

    #[test]
    fn decoded_values_follow_the_same_state_machine() {
        let mut builder = DataTableBuilder::new(layout(PostVersion::V2001, true), None, 2, 0);
        for value in [5.0, 0.0, 1.0, 2.0, 1e30, 6.0, 0.0, 3.0, 4.0, 1e30] {
            builder.push_value(value);
        }
        assert!(builder.is_done());
        let first = builder.pop_completed().unwrap();
        let second = builder.pop_completed().unwrap();
        assert_eq!(first.sweep_value, Some(5.0));
        assert_eq!(second.sweep_value, Some(6.0));
        assert_eq!(real(&second, 2), [4.0]);
    }
}

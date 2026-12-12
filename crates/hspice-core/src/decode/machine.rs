//! State machines that turn a logical value stream into table events.
//!
//! [`Machine`] consumes encoded bytes (binary records with their framing
//! already removed, or raw SPICE3 rows); [`ValueMachine`] consumes decoded
//! values (ASCII). Both recognize end-of-table markers only at row
//! boundaries, so a table may end anywhere inside a record and the next sweep
//! may start in the same record. Both apply the same [`Filter`].

use std::ops::Range;
use std::sync::Arc;

use crate::decode::layout::{is_end_marker, read_prim, Prim, RowLayout};
use crate::error::Result;
use crate::num::clamp_to_usize;

/// Receives decoded rows and table boundaries.
///
/// Every method can fail; the machines stop at the first error and return
/// it to their caller.
pub(crate) trait Sink {
    /// A selected table starts.
    fn begin_table(&mut self, table: usize, sweep: Option<f64>) -> Result<()>;
    /// `n` complete encoded rows of the current table; `first_row` is the
    /// row number of `data`'s first row within the table.
    fn rows(&mut self, data: &[u8], n: usize, first_row: u64) -> Result<()>;
    /// One row of decoded values.
    fn value_row(&mut self, row: &[f64], index: u64) -> Result<()>;
    /// The current table ends; `last` when no further table will be emitted.
    fn end_table(&mut self, last: bool) -> Result<()>;
}

/// Which rows to emit.
#[derive(Debug, Clone, Default)]
pub(crate) struct Filter {
    /// Tables to emit (all when `None`).
    pub tables: Option<Range<usize>>,
    /// Row numbers to emit within each table.
    pub rows: Option<Range<u64>>,
    /// Inclusive scale range to emit.
    pub scale: Option<(f64, f64)>,
    /// The scale increases within each table, so reading may stop once it
    /// passes the end of `scale`.
    pub ascending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    SweepValue,
    Rows,
    Done,
}

/// Table bookkeeping shared by both machines.
#[derive(Debug)]
struct Progress {
    phase: Phase,
    table: usize,
    /// Tables in the data.
    expected: usize,
    /// Row number of the next row within the table.
    row: u64,
    /// Fixed rows per table (SPICE3), instead of end markers.
    table_rows: Option<Arc<[u64]>>,
    sweep: Option<f64>,
    started: bool,
    selected: bool,
    /// The rest of the current table is not needed.
    skip_rest: bool,
    filter: Filter,
    /// Phase each table starts in: its sweep value, or directly its rows.
    first_phase: Phase,
}

impl Progress {
    fn new(
        expected: usize,
        has_sweep: bool,
        table_rows: Option<Arc<[u64]>>,
        filter: Filter,
    ) -> Self {
        let first_phase = if has_sweep {
            Phase::SweepValue
        } else {
            Phase::Rows
        };
        Self {
            phase: first_phase,
            table: 0,
            expected: expected.max(1),
            row: 0,
            table_rows,
            sweep: None,
            started: false,
            selected: false,
            skip_rest: false,
            filter,
            first_phase,
        }
    }

    /// Fixed row count of the current table, if tables have one.
    fn limit(&self) -> Option<u64> {
        self.table_rows
            .as_ref()
            .map(|rows| rows.get(self.table).copied().unwrap_or(0))
    }

    fn last_selected_table(&self) -> usize {
        let end = self
            .filter
            .tables
            .as_ref()
            .map_or(self.expected, |tables| tables.end.min(self.expected));
        end.saturating_sub(1)
    }

    fn start_table(&mut self, sink: &mut dyn Sink) -> Result<()> {
        if self.started {
            return Ok(());
        }
        self.started = true;
        self.selected = self
            .filter
            .tables
            .as_ref()
            .is_none_or(|tables| tables.contains(&self.table));
        self.skip_rest = !self.selected;
        if self.selected {
            sink.begin_table(self.table, self.sweep)?;
        }
        Ok(())
    }

    fn finish_table(&mut self, sink: &mut dyn Sink) -> Result<()> {
        self.start_table(sink)?;
        let last = self.table >= self.last_selected_table();
        if self.selected {
            sink.end_table(last)?;
        }
        self.table += 1;
        self.row = 0;
        self.sweep = None;
        self.started = false;
        self.phase = if last || self.table >= self.expected {
            Phase::Done
        } else {
            self.first_phase
        };
        Ok(())
    }

    /// Ends reading early when the rest of the last selected table is not
    /// needed.
    fn maybe_stop(&mut self, sink: &mut dyn Sink) -> Result<()> {
        if self.skip_rest && self.selected && self.table >= self.last_selected_table() {
            sink.end_table(true)?;
            self.phase = Phase::Done;
        }
        Ok(())
    }

    /// Ends a table cut short by the end of the data. Returns whether a
    /// partial table was emitted.
    fn finish_partial(&mut self, sink: &mut dyn Sink) -> Result<bool> {
        if self.phase == Phase::Done {
            return Ok(false);
        }
        let emitted = self.started && self.selected;
        if emitted {
            sink.end_table(true)?;
        }
        self.phase = Phase::Done;
        Ok(emitted)
    }

    /// Admits a run of `n` rows (none of them an end marker). Calls `emit`
    /// for each maximal sub-run that passes the filter.
    fn admit(
        &mut self,
        n: usize,
        scale: impl Fn(usize) -> f64,
        mut emit: impl FnMut(usize, usize, u64) -> Result<()>,
    ) -> Result<()> {
        let base = self.row;
        self.row += n as u64;
        if self.skip_rest || n == 0 {
            return Ok(());
        }
        let mut start = 0;
        let mut end = n;
        if let Some(rows) = &self.filter.rows {
            if base >= rows.end {
                self.skip_rest = true;
                return Ok(());
            }
            start = clamp_to_usize(rows.start.saturating_sub(base), n);
            end = clamp_to_usize(rows.end - base, n);
            if base + n as u64 >= rows.end {
                self.skip_rest = true;
            }
        }
        match self.filter.scale {
            None => {
                if end > start {
                    emit(start, end, base + start as u64)?;
                }
            }
            Some((low, high)) => {
                let mut run_start = None;
                for index in start..end {
                    let value = scale(index);
                    let inside = value >= low && value <= high;
                    if inside {
                        run_start.get_or_insert(index);
                        continue;
                    }
                    if let Some(first) = run_start.take() {
                        emit(first, index, base + first as u64)?;
                    }
                    if self.filter.ascending && value > high {
                        self.skip_rest = true;
                        return Ok(());
                    }
                }
                if let Some(first) = run_start {
                    emit(first, end, base + first as u64)?;
                }
            }
        }
        Ok(())
    }
}

/// Machine for encoded rows.
pub(crate) struct Machine {
    layout: Arc<RowLayout>,
    progress: Progress,
    carry: Vec<u8>,
}

impl Machine {
    pub(crate) fn new(
        layout: Arc<RowLayout>,
        expected_tables: usize,
        table_rows: Option<Arc<[u64]>>,
        filter: Filter,
    ) -> Self {
        let has_sweep = layout.sweep.is_some();
        Self {
            progress: Progress::new(expected_tables, has_sweep, table_rows, filter),
            layout,
            carry: Vec::new(),
        }
    }

    /// Starts inside the first table at row `row` (the data passed to
    /// [`push`](Self::push) must begin at that row).
    pub(crate) fn starting_at_row(mut self, row: u64) -> Self {
        self.progress.phase = Phase::Rows;
        self.progress.row = row;
        self
    }

    pub(crate) fn is_done(&self) -> bool {
        self.progress.phase == Phase::Done
    }

    pub(crate) fn table(&self) -> usize {
        self.progress.table
    }

    pub(crate) fn rows_in_table(&self) -> u64 {
        self.progress.row
    }

    /// Ends a table cut short by the end of the data. Returns whether a
    /// partial table was emitted.
    pub(crate) fn finish_partial(&mut self, sink: &mut dyn Sink) -> Result<bool> {
        self.progress.finish_partial(sink)
    }

    /// Appends payload bytes. Rows and values may span calls.
    pub(crate) fn push(&mut self, mut input: &[u8], sink: &mut dyn Sink) -> Result<()> {
        // Complete a unit split across the previous call.
        while !self.carry.is_empty() && !input.is_empty() {
            let need = self.unit_size(&self.carry);
            let take = need.saturating_sub(self.carry.len()).min(input.len());
            self.carry.extend_from_slice(&input[..take]);
            input = &input[take..];

            let carry = std::mem::take(&mut self.carry);
            let used = self.decode_units(&carry, sink);
            self.carry = carry;
            let used = used?;
            self.carry.drain(..used);
            if used == 0 && take == 0 {
                break;
            }
        }
        if self.carry.is_empty() {
            let used = self.decode_units(input, sink)?;
            self.carry.extend_from_slice(&input[used..]);
        } else {
            self.carry.extend_from_slice(input);
        }
        Ok(())
    }

    /// Bytes needed by the next unit, given the bytes already buffered.
    fn unit_size(&self, buffered: &[u8]) -> usize {
        let scale = self.layout.scale_prim().size();
        match self.progress.phase {
            Phase::Done => 0,
            Phase::SweepValue => self.layout.sweep.map_or(0, Prim::size),
            Phase::Rows if self.layout.end_marker && buffered.len() < scale => scale,
            Phase::Rows
                if self.layout.end_marker && is_end_marker(self.layout.scale_of(buffered)) =>
            {
                scale
            }
            Phase::Rows => self.layout.row_bytes,
        }
    }

    /// Decodes complete units from `data`, returning the bytes consumed.
    fn decode_units(&mut self, data: &[u8], sink: &mut dyn Sink) -> Result<usize> {
        let layout = Arc::clone(&self.layout);
        let row_bytes = layout.row_bytes;
        let scale_size = layout.scale_prim().size();
        let mut pos = 0;
        loop {
            let rest = &data[pos..];
            match self.progress.phase {
                Phase::Done => return Ok(data.len()),
                Phase::SweepValue => {
                    // Without a sweep column there is no value to read.
                    if let Some(prim) = layout.sweep {
                        if rest.len() < prim.size() {
                            break;
                        }
                        self.progress.sweep = Some(read_prim(layout.endian, prim, rest));
                        pos += prim.size();
                    }
                    self.progress.phase = Phase::Rows;
                }
                Phase::Rows => {
                    self.progress.start_table(sink)?;
                    if let Some(limit) = self.progress.limit() {
                        if self.progress.row >= limit {
                            self.progress.finish_table(sink)?;
                            continue;
                        }
                    }
                    let mut complete = rest.len() / row_bytes;
                    if let Some(limit) = self.progress.limit() {
                        complete = clamp_to_usize(limit - self.progress.row, complete);
                    }
                    let run = if layout.end_marker {
                        (0..complete)
                            .find(|&row| is_end_marker(layout.scale_of(&rest[row * row_bytes..])))
                            .unwrap_or(complete)
                    } else {
                        complete
                    };
                    if run > 0 {
                        let block = &rest[..run * row_bytes];
                        self.progress.admit(
                            run,
                            |row| layout.scale_of(&block[row * row_bytes..]),
                            |start, end, first| {
                                sink.rows(
                                    &block[start * row_bytes..end * row_bytes],
                                    end - start,
                                    first,
                                )
                            },
                        )?;
                        pos += run * row_bytes;
                        self.progress.maybe_stop(sink)?;
                        continue;
                    }
                    if !layout.end_marker || rest.len() < scale_size {
                        break;
                    }
                    if is_end_marker(layout.scale_of(rest)) {
                        pos += scale_size;
                        self.progress.finish_table(sink)?;
                        continue;
                    }
                    break;
                }
            }
        }
        Ok(pos)
    }
}

/// Machine for decoded values.
pub(crate) struct ValueMachine {
    values_per_row: usize,
    end_marker: bool,
    progress: Progress,
    pending: Vec<f64>,
}

impl ValueMachine {
    pub(crate) fn new(
        layout: &RowLayout,
        expected_tables: usize,
        table_rows: Option<Arc<[u64]>>,
        filter: Filter,
    ) -> Self {
        Self {
            values_per_row: layout.values_per_row,
            end_marker: layout.end_marker,
            progress: Progress::new(expected_tables, layout.sweep.is_some(), table_rows, filter),
            pending: Vec::with_capacity(layout.values_per_row),
        }
    }

    pub(crate) fn is_done(&self) -> bool {
        self.progress.phase == Phase::Done
    }

    pub(crate) fn table(&self) -> usize {
        self.progress.table
    }

    pub(crate) fn rows_in_table(&self) -> u64 {
        self.progress.row
    }

    /// See [`Machine::finish_partial`].
    pub(crate) fn finish_partial(&mut self, sink: &mut dyn Sink) -> Result<bool> {
        self.progress.finish_partial(sink)
    }

    /// Ends the current table when a fixed row count has been reached.
    fn check_table_rows(&mut self, sink: &mut dyn Sink) -> Result<()> {
        if let Some(limit) = self.progress.limit() {
            if self.progress.phase == Phase::Rows && self.progress.row >= limit {
                self.progress.finish_table(sink)?;
            }
        }
        Ok(())
    }

    pub(crate) fn push(&mut self, value: f64, sink: &mut dyn Sink) -> Result<()> {
        match self.progress.phase {
            Phase::Done => {}
            Phase::SweepValue => {
                self.progress.sweep = Some(value);
                self.progress.phase = Phase::Rows;
            }
            Phase::Rows => {
                self.progress.start_table(sink)?;
                if self.pending.is_empty() && self.end_marker && is_end_marker(value) {
                    return self.progress.finish_table(sink);
                }
                self.pending.push(value);
                if self.pending.len() < self.values_per_row {
                    return Ok(());
                }
                let row = std::mem::take(&mut self.pending);
                // The scale is the first value of a row.
                let scale = row.first().copied().unwrap_or_default();
                let admitted =
                    self.progress
                        .admit(1, |_| scale, |_, _, index| sink.value_row(&row, index));
                self.pending = row;
                self.pending.clear();
                admitted?;
                self.progress.maybe_stop(sink)?;
                self.check_table_rows(sink)?;
            }
        }
        Ok(())
    }

    /// Starts a table with a fixed row count of zero, if any.
    pub(crate) fn prime(&mut self, sink: &mut dyn Sink) -> Result<()> {
        if self.progress.phase == Phase::Rows {
            self.progress.start_table(sink)?;
            self.check_table_rows(sink)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::layout::Prim;
    use crate::hspice::records::Endian;
    use crate::model::PostVersion;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[derive(Default)]
    struct Recorder {
        events: Vec<String>,
        rows: Vec<f64>,
    }

    impl Sink for Recorder {
        fn begin_table(&mut self, table: usize, sweep: Option<f64>) -> Result<()> {
            self.events.push(format!("begin {table} {sweep:?}"));
            Ok(())
        }
        fn rows(&mut self, data: &[u8], n: usize, first_row: u64) -> Result<()> {
            self.events.push(format!("rows {n} @{first_row}"));
            for row in data.chunks_exact(data.len() / n) {
                let bytes = row
                    .first_chunk::<4>()
                    .ok_or(crate::error::Error::Internal {
                        detail: "row shorter than one f32",
                    })?;
                self.rows.push(f64::from(f32::from_le_bytes(*bytes)));
            }
            Ok(())
        }
        fn value_row(&mut self, row: &[f64], index: u64) -> Result<()> {
            self.events.push(format!("value {index}"));
            self.rows.push(row[0]);
            Ok(())
        }
        fn end_table(&mut self, last: bool) -> Result<()> {
            self.events.push(format!("end {last}"));
            Ok(())
        }
    }

    fn f32s(values: &[f32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    fn layout(has_sweep: bool) -> Arc<RowLayout> {
        Arc::new(RowLayout::hspice(
            PostVersion::V9601,
            3,
            0,
            has_sweep,
            Endian::Little,
        ))
    }

    #[test]
    fn end_marker_inside_record_starts_next_sweep() -> TestResult {
        let bytes = f32s(&[
            1.0, 0.0, 10.0, 20.0, 1.0, 11.0, 21.0, 1e30, // sweep 1
            2.0, 0.0, 12.0, 22.0, 1e30, // sweep 2 in the same record
        ]);
        let mut sink = Recorder::default();
        let mut machine = Machine::new(layout(true), 2, None, Filter::default());
        machine.push(&bytes, &mut sink)?;
        assert!(machine.is_done());
        assert_eq!(
            sink.events,
            [
                "begin 0 Some(1.0)",
                "rows 2 @0",
                "end false",
                "begin 1 Some(2.0)",
                "rows 1 @0",
                "end true"
            ]
        );
        Ok(())
    }

    #[test]
    fn rows_split_at_awkward_offsets_are_reassembled() -> TestResult {
        let layout = Arc::new(RowLayout::hspice(
            PostVersion::V2013,
            3,
            0,
            false,
            Endian::Little,
        ));
        let mut bytes = Vec::new();
        for row in 0..4_u8 {
            bytes.extend_from_slice(&f64::from(row).to_le_bytes());
            bytes.extend_from_slice(&f32s(&[f32::from(row) * 10.0, f32::from(row) * 100.0]));
        }
        bytes.extend_from_slice(&1e30_f64.to_le_bytes());
        let mut sink = Recorder::default();
        let mut machine = Machine::new(layout, 1, None, Filter::default());
        for chunk in bytes.chunks(3) {
            machine.push(chunk, &mut sink)?;
        }
        assert!(machine.is_done());
        assert_eq!(
            sink.events.iter().filter(|e| e.starts_with("rows")).count(),
            4
        );
        Ok(())
    }

    #[test]
    fn row_and_scale_filters_select_sub_runs() -> TestResult {
        let bytes = f32s(&[
            0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 2.0, 0.0, 0.0, 3.0, 0.0, 0.0, 4.0, 0.0, 0.0, 1e30,
        ]);
        let filter = Filter {
            rows: Some(1..4),
            scale: Some((2.0, 10.0)),
            ascending: true,
            ..Filter::default()
        };
        let mut sink = Recorder::default();
        let mut machine = Machine::new(layout(false), 1, None, filter);
        machine.push(&bytes, &mut sink)?;
        assert_eq!(sink.rows, [2.0, 3.0]);
        assert!(machine.is_done(), "reading stops after the row range");
        Ok(())
    }

    #[test]
    fn unselected_tables_are_skipped() -> TestResult {
        let bytes = f32s(&[
            1.0, 0.0, 1.0, 2.0, 1e30, 2.0, 5.0, 6.0, 7.0, 1e30, 3.0, 9.0, 9.0, 9.0, 1e30,
        ]);
        let filter = Filter {
            tables: Some(1..2),
            ..Filter::default()
        };
        let mut sink = Recorder::default();
        let mut machine = Machine::new(layout(true), 3, None, filter);
        machine.push(&bytes, &mut sink)?;
        assert_eq!(sink.events, ["begin 1 Some(2.0)", "rows 1 @0", "end true"]);
        assert!(machine.is_done());
        Ok(())
    }

    #[test]
    fn fixed_row_counts_end_tables_without_markers() -> TestResult {
        let layout = Arc::new(RowLayout::spice3(2, false));
        let bytes: Vec<u8> = [0.0_f64, 1.0, 2.0, 3.0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let mut sink = Recorder::default();
        let mut machine = Machine::new(layout, 1, Some(Arc::from([2_u64])), Filter::default());
        machine.push(&bytes, &mut sink)?;
        assert!(machine.is_done());
        assert_eq!(sink.events, ["begin 0 None", "rows 2 @0", "end true"]);
        Ok(())
    }

    #[test]
    fn value_machine_follows_the_same_rules() -> TestResult {
        let layout = RowLayout::hspice_ascii(3, 0, true);
        assert_eq!(layout.sweep, Some(Prim::F64));
        let mut sink = Recorder::default();
        let mut machine = ValueMachine::new(&layout, 2, None, Filter::default());
        for value in [5.0, 0.0, 1.0, 2.0, 1e30, 6.0, 0.0, 3.0, 4.0, 1e30] {
            machine.push(value, &mut sink)?;
        }
        assert!(machine.is_done());
        assert_eq!(
            sink.events,
            [
                "begin 0 Some(5.0)",
                "value 0",
                "end false",
                "begin 1 Some(6.0)",
                "value 0",
                "end true"
            ]
        );
        Ok(())
    }
}

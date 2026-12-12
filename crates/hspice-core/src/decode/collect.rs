//! Sinks that assemble decoded rows into columns.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::decode::layout::{decode_rows, push_value_row, ColumnPlan, PlanEntry, RowLayout};
use crate::decode::machine::Sink;
use crate::error::{Error, Result};
use crate::model::Column;

/// Rows of one table, or a contiguous slice of one table.
#[derive(Debug)]
pub(crate) struct Part {
    pub table: usize,
    pub sweep: Option<f64>,
    pub first_row: u64,
    pub columns: Vec<Option<Column>>,
}

impl Part {
    pub(crate) fn len(&self) -> usize {
        self.columns
            .first()
            .and_then(Option::as_ref)
            .map_or(0, Column::len)
    }

    /// Splits off rows from `at` onward.
    pub(crate) fn split_off(&mut self, at: usize) -> Self {
        Self {
            table: self.table,
            sweep: self.sweep,
            first_row: self.first_row + at as u64,
            columns: self
                .columns
                .iter_mut()
                .map(|column| column.as_mut().map(|column| column.split_off(at, 0)))
                .collect(),
        }
    }
}

/// Target size of a staged block.
const STAGE_BYTES: usize = 256 << 10;

fn block_rows(row_bytes: usize) -> usize {
    (STAGE_BYTES / row_bytes.max(1)).max(16)
}

/// Single-threaded collector.
///
/// Small runs of rows (a record holds about 50) are staged into a contiguous
/// buffer and decoded a few thousand rows at a time, so the per-column loop
/// overhead is amortized and the block stays in cache across columns.
pub(crate) struct Collector {
    layout: Arc<RowLayout>,
    plan: Arc<ColumnPlan>,
    current: Vec<Option<Column>>,
    spare: Option<Vec<Option<Column>>>,
    capacity: usize,
    table: usize,
    sweep: Option<f64>,
    first_row: Option<u64>,
    stage: Vec<u8>,
    staged: usize,
    block_rows: usize,
    pub(crate) completed: VecDeque<Part>,
}

impl Collector {
    /// Capacity for chunks of `chunk_rows`: a chunk is cut once at least
    /// that many rows are decoded, so it can overshoot by about one block.
    pub(crate) fn chunk_capacity(layout: &RowLayout, chunk_rows: usize) -> usize {
        chunk_rows.saturating_add(block_rows(layout.row_bytes) + 64)
    }

    pub(crate) fn new(layout: Arc<RowLayout>, plan: Arc<ColumnPlan>, capacity: usize) -> Self {
        let block_rows = block_rows(layout.row_bytes);
        Self {
            current: plan.new_columns(capacity),
            spare: None,
            capacity,
            table: 0,
            sweep: None,
            first_row: None,
            stage: Vec::new(),
            staged: 0,
            block_rows,
            completed: VecDeque::new(),
            layout,
            plan,
        }
    }

    fn flush(&mut self) -> Result<()> {
        if self.staged > 0 {
            let decoded = decode_rows(
                &self.layout,
                &self.plan.entries,
                &self.stage,
                self.staged,
                &mut self.current,
            );
            self.stage.clear();
            self.staged = 0;
            decoded?;
        }
        Ok(())
    }

    fn fresh_columns(&mut self, capacity: usize) -> Vec<Option<Column>> {
        match self.spare.take() {
            Some(mut columns) => {
                for column in columns.iter_mut().flatten() {
                    column.clear();
                }
                columns
            }
            None => self.plan.new_columns(capacity),
        }
    }

    /// Rows each fresh set of columns is allocated for.
    pub(crate) const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Rows decoded for the current table.
    pub(crate) fn current_len(&mut self) -> Result<usize> {
        self.flush()?;
        Ok(self
            .current
            .first()
            .and_then(Option::as_ref)
            .map_or(0, Column::len))
    }

    /// Takes the current table's rows (the first `limit` of them when given),
    /// keeping its table state.
    pub(crate) fn take_current(
        &mut self,
        limit: Option<usize>,
        next_capacity: usize,
    ) -> Result<Part> {
        self.flush()?;
        let len = self
            .current
            .first()
            .and_then(Option::as_ref)
            .map_or(0, Column::len);
        let first_row = self.first_row.unwrap_or(0);
        let columns = match limit {
            Some(limit) if limit < len => {
                let mut tail = self.fresh_columns(next_capacity);
                for (column, rest) in self.current.iter_mut().zip(tail.iter_mut()) {
                    if let (Some(column), Some(rest)) = (column, rest) {
                        column.move_tail(limit, rest);
                    }
                }
                self.first_row = Some(first_row + limit as u64);
                std::mem::replace(&mut self.current, tail)
            }
            _ => {
                let fresh = self.fresh_columns(next_capacity);
                self.first_row = None;
                std::mem::replace(&mut self.current, fresh)
            }
        };
        Ok(Part {
            table: self.table,
            sweep: self.sweep,
            first_row,
            columns,
        })
    }

    /// Gives back columns of a consumed part for reuse.
    pub(crate) fn recycle(&mut self, columns: Vec<Option<Column>>) {
        let matches = columns.len() == self.current.len()
            && columns
                .iter()
                .zip(&self.current)
                .all(|(old, current)| match (old, current) {
                    (Some(old), Some(current)) => old.dtype() == current.dtype(),
                    (None, None) => true,
                    _ => false,
                });
        if matches {
            self.spare = Some(columns);
        }
    }

    pub(crate) fn into_parts(mut self) -> Result<Vec<Part>> {
        self.flush()?;
        Ok(self.completed.into_iter().collect())
    }
}

impl Sink for Collector {
    fn begin_table(&mut self, table: usize, sweep: Option<f64>) -> Result<()> {
        self.table = table;
        self.sweep = sweep;
        self.first_row = None;
        Ok(())
    }

    fn rows(&mut self, data: &[u8], n: usize, first_row: u64) -> Result<()> {
        let row_bytes = self.layout.row_bytes;
        if self.first_row.is_none() {
            self.first_row = Some(first_row);
        }
        if self.staged == 0 && n >= self.block_rows {
            for block in data[..n * row_bytes].chunks(self.block_rows * row_bytes) {
                decode_rows(
                    &self.layout,
                    &self.plan.entries,
                    block,
                    block.len() / row_bytes,
                    &mut self.current,
                )?;
            }
            return Ok(());
        }
        self.stage.extend_from_slice(&data[..n * row_bytes]);
        self.staged += n;
        if self.staged >= self.block_rows {
            self.flush()?;
        }
        Ok(())
    }

    fn value_row(&mut self, row: &[f64], index: u64) -> Result<()> {
        self.flush()?;
        if self.first_row.is_none() {
            self.first_row = Some(index);
        }
        push_value_row(&self.plan.entries, row, &mut self.current)
    }

    fn end_table(&mut self, last: bool) -> Result<()> {
        self.flush()?;
        let next_capacity = if last { 0 } else { self.capacity };
        let first_row = self.first_row.take().unwrap_or(0);
        let columns = self.fresh_columns(next_capacity);
        let columns = std::mem::replace(&mut self.current, columns);
        self.completed.push_back(Part {
            table: self.table,
            sweep: self.sweep,
            first_row,
            columns,
        });
        Ok(())
    }
}

// ============================================================================
// Parallel collector
// ============================================================================

enum Message {
    Begin(usize, Option<f64>),
    Rows(Arc<Vec<u8>>, usize, u64),
    End(bool),
}

struct Worker {
    sender: SyncSender<Message>,
    handle: JoinHandle<Result<Vec<Part>>>,
}

/// Collector that decodes column groups on worker threads.
///
/// The calling thread parses records and stages rows into blocks; each block
/// is shared with every worker, and each worker decodes its own columns into
/// vectors it owns, so no output is copied or locked.
pub(crate) struct ParallelCollector {
    workers: Vec<Worker>,
    row_bytes: usize,
    block_rows: usize,
    stage: Vec<u8>,
    staged: usize,
    stage_first_row: u64,
    pool: Vec<Arc<Vec<u8>>>,
    done: Receiver<()>,
}

const POOL: usize = 4;

impl ParallelCollector {
    /// Starts one decode thread per column group.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when a thread cannot be spawned.
    pub(crate) fn new(
        layout: &Arc<RowLayout>,
        plan: &Arc<ColumnPlan>,
        threads: usize,
        capacity: usize,
    ) -> Result<Self> {
        let groups = split_plan(&plan.entries, threads);
        let (done_sender, done) = mpsc::channel();
        let workers = groups
            .into_iter()
            .map(|entries| {
                let (sender, receiver) = mpsc::sync_channel::<Message>(POOL);
                let layout = Arc::clone(layout);
                let plan = Arc::new(plan.subset(entries));
                let done_sender = done_sender.clone();
                let handle = std::thread::Builder::new()
                    .name("hspice-decode".into())
                    .spawn(move || {
                        decode_worker(&receiver, &done_sender, layout, plan, capacity)
                    })?;
                Ok(Worker { sender, handle })
            })
            .collect::<Result<Vec<_>>>()?;
        let block_rows = block_rows(layout.row_bytes) * 8;
        Ok(Self {
            workers,
            row_bytes: layout.row_bytes,
            block_rows,
            stage: Vec::with_capacity(block_rows * layout.row_bytes),
            staged: 0,
            stage_first_row: 0,
            pool: Vec::new(),
            done,
        })
    }

    fn broadcast(&self, make: impl Fn() -> Message) {
        for worker in &self.workers {
            // A worker stops early only after an error, which `finish` reports.
            let _ = worker.sender.send(make());
        }
    }

    /// A staging buffer no worker still holds.
    fn free_buffer(&mut self) -> Vec<u8> {
        loop {
            if let Some(index) = self
                .pool
                .iter()
                .position(|block| Arc::strong_count(block) == 1)
            {
                let block = self.pool.swap_remove(index);
                let mut block = Arc::try_unwrap(block).unwrap_or_default();
                block.clear();
                return block;
            }
            if self.pool.len() < POOL {
                return Vec::with_capacity(self.block_rows * self.row_bytes);
            }
            let _ = self.done.recv_timeout(Duration::from_millis(1));
        }
    }

    fn flush(&mut self) {
        if self.staged == 0 {
            return;
        }
        let next = self.free_buffer();
        let block = Arc::new(std::mem::replace(&mut self.stage, next));
        let (n, first) = (self.staged, self.stage_first_row);
        self.broadcast(|| Message::Rows(Arc::clone(&block), n, first));
        self.pool.push(block);
        self.staged = 0;
    }

    /// Waits for the workers and merges their columns per table.
    ///
    /// # Errors
    ///
    /// The first error a worker reported, or [`Error::Internal`] when a
    /// worker thread panicked.
    pub(crate) fn finish(mut self) -> Result<Vec<Part>> {
        self.flush();
        let mut merged: Vec<Part> = Vec::new();
        for (index, worker) in self.workers.into_iter().enumerate() {
            drop(worker.sender);
            let parts = worker.handle.join().map_err(|_| Error::Internal {
                detail: "a decode thread panicked",
            })??;
            if index == 0 {
                merged = parts;
                continue;
            }
            for (target, part) in merged.iter_mut().zip(parts) {
                for (slot, column) in target.columns.iter_mut().zip(part.columns) {
                    if column.is_some() {
                        *slot = column;
                    }
                }
            }
        }
        Ok(merged)
    }
}

/// Body of a decode thread: decodes its column group from every broadcast
/// block until the channel closes or decoding fails.
fn decode_worker(
    receiver: &Receiver<Message>,
    done: &mpsc::Sender<()>,
    layout: Arc<RowLayout>,
    plan: Arc<ColumnPlan>,
    capacity: usize,
) -> Result<Vec<Part>> {
    let mut collector = Collector::new(layout, plan, capacity);
    for message in receiver {
        match message {
            Message::Begin(table, sweep) => collector.begin_table(table, sweep)?,
            Message::Rows(block, n, first) => {
                let decoded = collector.rows(&block, n, first);
                drop(block);
                // The receiving side only waits for free buffers; it may be gone.
                let _ = done.send(());
                decoded?;
            }
            Message::End(last) => collector.end_table(last)?,
        }
    }
    collector.into_parts()
}

impl Sink for ParallelCollector {
    fn begin_table(&mut self, table: usize, sweep: Option<f64>) -> Result<()> {
        self.flush();
        self.broadcast(|| Message::Begin(table, sweep));
        Ok(())
    }

    fn rows(&mut self, data: &[u8], n: usize, first_row: u64) -> Result<()> {
        if self.staged == 0 {
            self.stage_first_row = first_row;
        } else if self.stage_first_row + self.staged as u64 != first_row {
            // Rows were filtered out in between; keep blocks contiguous.
            self.flush();
            self.stage_first_row = first_row;
        }
        self.stage.extend_from_slice(&data[..n * self.row_bytes]);
        self.staged += n;
        if self.staged >= self.block_rows {
            self.flush();
        }
        Ok(())
    }

    fn value_row(&mut self, _row: &[f64], _index: u64) -> Result<()> {
        Err(Error::Internal {
            detail: "decoded values are collected on one thread",
        })
    }

    fn end_table(&mut self, last: bool) -> Result<()> {
        self.flush();
        self.broadcast(|| Message::End(last));
        Ok(())
    }
}

/// Splits plan entries into `threads` groups of similar decoded size.
fn split_plan(entries: &[PlanEntry], threads: usize) -> Vec<Vec<PlanEntry>> {
    let threads = threads.clamp(1, entries.len().max(1));
    let weight = |entry: &PlanEntry| {
        let parts = if entry.field.complex { 2 } else { 1 };
        parts * entry.field.prim.size()
    };
    let total: usize = entries.iter().map(weight).sum();
    let target = total.div_ceil(threads);
    let mut groups: Vec<Vec<PlanEntry>> = Vec::new();
    let mut current = Vec::new();
    let mut size = 0;
    for entry in entries {
        if size >= target && groups.len() + 1 < threads {
            groups.push(std::mem::take(&mut current));
            size = 0;
        }
        size += weight(entry);
        current.push(*entry);
    }
    groups.push(current);
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::layout::Precision;
    use crate::decode::machine::{Filter, Machine};
    use crate::hspice::records::Endian;
    use crate::model::PostVersion;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// `rows` rows of `columns` values; row `r`, column `c` holds `100r + c`
    /// (exact in f32 while it stays below 2^24).
    fn data(rows: usize, columns: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut row_base = 0.0_f32;
        for _ in 0..rows {
            for column in 0..columns {
                bytes.extend_from_slice(&(row_base + f32::from(column)).to_le_bytes());
            }
            row_base += 100.0;
        }
        bytes.extend_from_slice(&1e30_f32.to_le_bytes());
        bytes
    }

    #[test]
    fn parallel_and_sequential_collectors_agree() -> TestResult {
        let layout = Arc::new(RowLayout::hspice(
            PostVersion::V9601,
            7,
            0,
            false,
            Endian::Little,
        ));
        let plan = Arc::new(ColumnPlan::new(&layout, None, Precision::Native));
        let bytes = data(50_000, 7);

        let mut sequential = Collector::new(Arc::clone(&layout), Arc::clone(&plan), 0);
        let mut machine = Machine::new(Arc::clone(&layout), 1, None, Filter::default());
        for record in bytes.chunks(8192) {
            machine.push(record, &mut sequential)?;
        }
        let expected = sequential.into_parts()?;

        let mut parallel = ParallelCollector::new(&layout, &plan, 3, 0)?;
        let mut machine = Machine::new(Arc::clone(&layout), 1, None, Filter::default());
        for record in bytes.chunks(8192) {
            machine.push(record, &mut parallel)?;
        }
        let actual = parallel.finish()?;

        assert_eq!(expected.len(), 1);
        assert_eq!(expected[0].columns, actual[0].columns);
        assert_eq!(actual[0].len(), 50_000);
        Ok(())
    }

    #[test]
    fn take_current_splits_exactly() -> TestResult {
        let layout = Arc::new(RowLayout::hspice(
            PostVersion::V9601,
            2,
            0,
            false,
            Endian::Little,
        ));
        let plan = Arc::new(ColumnPlan::new(&layout, None, Precision::Native));
        let mut collector = Collector::new(Arc::clone(&layout), plan, 4);
        let bytes = data(10, 2);
        collector.begin_table(0, None)?;
        collector.rows(&bytes, 10, 0)?;
        let part = collector.take_current(Some(4), 4)?;
        assert_eq!(part.len(), 4);
        assert_eq!(part.first_row, 0);
        assert_eq!(collector.current_len()?, 6);
        assert_eq!(collector.take_current(None, 4)?.first_row, 4);
        Ok(())
    }
}

//! Row-range parallel decoding of data whose rows can be located directly:
//! indexed HSPICE records and binary SPICE3 plots.
//!
//! The output columns are allocated at their final size up front and split
//! into one slice per task, so each task decodes a contiguous range of rows
//! straight into place. Threads share nothing but the task queue, and the
//! page faults of both input and output are spread over all of them, which
//! is where most of the time goes once the data is in the page cache.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use memmap2::Mmap;

use crate::decode::collect::Part;
use crate::decode::layout::{
    decode_rows, decode_views, is_end_marker, ColumnPlan, PlanEntry, RowLayout,
};
use crate::error::{Error, Result};
use crate::hspice::index::RecordIndex;
use crate::model::{Column, ColumnMut};
use crate::num::{clamp_to_usize, to_usize};
use crate::source::{map_range, InMemory};

/// Bytes of rows decoded per step. Small enough that a step stays in the
/// core's L2 cache while every column is pulled out of it.
const STEP_BYTES: usize = 256 << 10;

/// Bytes of a file mapped at a time by one thread. Mapped pages count as
/// resident memory while mapped, so this bounds what reading a cached file
/// adds to it.
#[cfg(not(test))]
const WINDOW_BYTES: usize = 4 << 20;
/// Small enough that the example files span many windows.
#[cfg(test)]
const WINDOW_BYTES: usize = 64 << 10;

/// Tasks per thread, so faster cores take more of the work.
const TASKS_PER_THREAD: usize = 4;

/// Fewest rows decoded straight from a record; shorter runs are copied
/// together with the row that crosses into the next record, so decoding
/// is not split into many tiny calls.
const MIN_BORROWED_ROWS: usize = 8;

/// How rows are located in the file.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Locate<'a> {
    /// HSPICE records, through their index.
    Records(&'a RecordIndex),
    /// Rows stored back to back from byte `start` (binary SPICE3).
    Contiguous { start: u64 },
}

/// Where the bytes of each row are.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RowSource<'a> {
    pub data: InMemory<'a>,
    pub locate: Locate<'a>,
    pub row_bytes: usize,
}

/// Bytes of the file from offset `base`: the in-memory data, or a map of
/// just the part a task decodes.
struct Span<'a> {
    bytes: SpanBytes<'a>,
    base: u64,
}

enum SpanBytes<'a> {
    Borrowed(&'a [u8]),
    Mapped(Mmap),
}

impl Span<'_> {
    fn bytes(&self) -> &[u8] {
        match &self.bytes {
            SpanBytes::Borrowed(bytes) => bytes,
            SpanBytes::Mapped(map) => map,
        }
    }
}

impl RowSource<'_> {
    /// File offsets that hold rows `rows`.
    fn physical(&self, rows: Range<u64>) -> Range<u64> {
        let row_bytes = self.row_bytes as u64;
        match self.locate {
            Locate::Contiguous { start } => {
                start + rows.start * row_bytes..start + rows.end * row_bytes
            }
            Locate::Records(index) => {
                let byte = |logical: u64| {
                    index
                        .locate(logical)
                        .map(|(record, offset)| record + 16 + offset)
                };
                let first = byte(rows.start * row_bytes);
                let last = (rows.end * row_bytes).checked_sub(1).and_then(byte);
                match (first, last) {
                    (Some(first), Some(last)) if first <= last => first..last + 1,
                    _ => 0..0,
                }
            }
        }
    }

    /// The bytes holding rows `rows`, mapping them when the data is a file.
    fn span(&self, rows: Range<u64>) -> Result<Span<'_>> {
        match self.data {
            InMemory::Memory(bytes) => Ok(Span {
                bytes: SpanBytes::Borrowed(bytes),
                base: 0,
            }),
            InMemory::File(file) => {
                let range = self.physical(rows);
                let base = range.start;
                let bytes = if range.is_empty() {
                    SpanBytes::Borrowed(&[])
                } else {
                    SpanBytes::Mapped(map_range(file, range)?)
                };
                Ok(Span { bytes, base })
            }
        }
    }

    /// Calls `visit(offset, bytes, n)` for consecutive steps of at most
    /// `step_rows` rows of `rows`, where `offset` counts rows from
    /// `rows.start`. Returns `false` when the data ends early or `visit`
    /// returns `false`.
    fn for_each_step(
        &self,
        rows: Range<u64>,
        step_rows: usize,
        stage: &mut Vec<u8>,
        mut visit: impl FnMut(usize, &[u8], usize) -> Result<bool>,
    ) -> Result<bool> {
        let len = clamp_to_usize(rows.end.saturating_sub(rows.start), usize::MAX);
        let window_rows = match self.data {
            InMemory::Memory(_) => len.max(1),
            InMemory::File(_) => (WINDOW_BYTES / self.row_bytes.max(1))
                .next_multiple_of(step_rows)
                .max(step_rows),
        };
        let mut done = 0;
        while done < len {
            let window = window_rows.min(len - done);
            let first = rows.start + done as u64;
            let span = self.span(first..first + window as u64)?;
            let end = done + window;
            while done < end {
                let n = step_rows.min(end - done);
                let first = rows.start + done as u64;
                let offset = done;
                let complete = self.visit_rows(&span, first, n, stage, |at, bytes, k| {
                    visit(offset + at, bytes, k)
                })?;
                if !complete {
                    return Ok(false);
                }
                done += n;
            }
        }
        Ok(true)
    }

    /// Calls `visit(offset, bytes, k)` for runs of `k` rows that together
    /// cover rows `first..first + n` of `span`, `offset` counting from
    /// `first`. Rows are borrowed from `span` where they are contiguous;
    /// rows that cross a record boundary are copied into `stage`. Returns
    /// `false` when the data ends early or `visit` returns `false`.
    fn visit_rows(
        &self,
        span: &Span<'_>,
        first: u64,
        n: usize,
        stage: &mut Vec<u8>,
        mut visit: impl FnMut(usize, &[u8], usize) -> Result<bool>,
    ) -> Result<bool> {
        let data = span.bytes();
        let row_bytes = self.row_bytes as u64;
        let index = match self.locate {
            Locate::Contiguous { start } => {
                let begin = (start + first * row_bytes).saturating_sub(span.base);
                let bytes = usize::try_from(begin)
                    .ok()
                    .and_then(|begin| data.get(begin..begin.checked_add(n * self.row_bytes)?));
                return match bytes {
                    Some(bytes) => visit(0, bytes, n),
                    None => Ok(false),
                };
            }
            Locate::Records(index) => index,
        };
        let mut at = 0;
        while at < n {
            let logical = (first + at as u64) * row_bytes;
            let Some((physical, available)) = index.contiguous(logical) else {
                return Ok(false);
            };
            // Whole rows left in this record.
            let whole = clamp_to_usize(available / row_bytes, n - at);
            let complete = if whole >= MIN_BORROWED_ROWS {
                let bytes = physical
                    .checked_sub(span.base)
                    .and_then(|begin| usize::try_from(begin).ok())
                    .and_then(|begin| data.get(begin..begin.checked_add(whole * self.row_bytes)?));
                let Some(bytes) = bytes else {
                    return Ok(false);
                };
                at += whole;
                visit(at - whole, bytes, whole)?
            } else {
                // The few rows left in this record and the one that crosses
                // into the next.
                let k = (whole + 1).min(n - at);
                let want = k * self.row_bytes;
                stage.clear();
                index.copy_logical(data, span.base, logical, want, stage);
                if stage.len() < want {
                    return Ok(false);
                }
                at += k;
                visit(at - k, stage, k)?
            };
            if !complete {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Rows of one task and the output slices they decode into, in plan order.
struct Task<'a> {
    first: u64,
    outs: Vec<ColumnMut<'a>>,
}

/// Why direct decoding stopped before the end.
enum Stop {
    /// Every row was decoded.
    Done,
    /// The rows are not what the index promised (an end marker inside them,
    /// or data that ends early); the caller decodes sequentially instead,
    /// which handles both.
    Fallback,
}

/// Decodes rows `rows` of `plan` with `threads` threads. Returns `None` when
/// the data does not match what the index promised; the caller then falls
/// back to sequential decoding, which reports such data correctly.
///
/// # Errors
///
/// I/O errors, and [`Error::Internal`] for broken invariants.
pub(crate) fn read_rows(
    source: &RowSource<'_>,
    layout: &RowLayout,
    plan: &ColumnPlan,
    rows: Range<u64>,
    threads: usize,
) -> Result<Option<Vec<Option<Column>>>> {
    let count = to_usize(rows.end.saturating_sub(rows.start), "row count")?;
    let mut columns: Vec<Option<Column>> = (0..plan.columns).map(|_| None).collect();
    for entry in &plan.entries {
        let slot = columns.get_mut(entry.id).ok_or(Error::Internal {
            detail: "planned column is out of range",
        })?;
        *slot = Some(Column::zeroed(entry.dtype, count));
    }

    let step_rows = (STEP_BYTES / layout.row_bytes.max(1)).max(16);
    let task_rows = count
        .div_ceil(threads.max(1) * TASKS_PER_THREAD)
        .max(4 * step_rows);
    let tasks = split_tasks(&mut columns, rows.start, task_rows);
    let stop = AtomicBool::new(false);
    let stage = || Vec::with_capacity(step_rows * layout.row_bytes);
    let outcomes = crate::parallel::map_with(tasks, threads, stage, |stage, mut task| {
        // Once a task found data that does not match the index, or failed,
        // the rest no longer matter.
        if stop.load(Ordering::Relaxed) {
            return Ok(Stop::Fallback);
        }
        let outcome = decode_task(&mut task, source, layout, &plan.entries, step_rows, stage);
        if !matches!(outcome, Ok(Stop::Done)) {
            stop.store(true, Ordering::Relaxed);
        }
        outcome
    });
    let mut fallback = false;
    for outcome in outcomes {
        fallback |= matches!(outcome?, Stop::Fallback);
    }
    Ok((!fallback).then_some(columns))
}

/// Splits every planned column into views of `task_rows` rows and groups the
/// views of the same rows into tasks.
fn split_tasks(columns: &mut [Option<Column>], first: u64, task_rows: usize) -> Vec<Task<'_>> {
    let mut views: Vec<_> = columns
        .iter_mut()
        .flatten()
        .map(|column| column.values_mut().chunks(task_rows).into_iter())
        .collect();
    let mut tasks = Vec::new();
    let mut start = first;
    loop {
        let outs: Vec<ColumnMut<'_>> = views.iter_mut().filter_map(Iterator::next).collect();
        let Some(len) = outs.first().map(ColumnMut::len) else {
            return tasks;
        };
        tasks.push(Task { first: start, outs });
        start += len as u64;
    }
}

fn decode_task(
    task: &mut Task<'_>,
    source: &RowSource<'_>,
    layout: &RowLayout,
    entries: &[PlanEntry],
    step_rows: usize,
    stage: &mut Vec<u8>,
) -> Result<Stop> {
    let len = task.outs.first().map_or(0, ColumnMut::len);
    let outs = &mut task.outs;
    let rows = task.first..task.first + len as u64;
    let complete = source.for_each_step(rows, step_rows, stage, |done, bytes, n| {
        decode_views(layout, entries, bytes, outs, done..done + n)?;
        // The scale is always planned first.
        Ok(!layout.end_marker
            || !outs
                .first_mut()
                .is_some_and(|scale| has_end_marker(&scale.slice(done..done + n))))
    })?;
    Ok(if complete { Stop::Done } else { Stop::Fallback })
}

/// Whether a decoded scale holds an end marker, which would end the table
/// there when decoding sequentially.
fn has_end_marker(scale: &ColumnMut<'_>) -> bool {
    match scale {
        ColumnMut::F32(values) => values.iter().any(|&value| is_end_marker(f64::from(value))),
        ColumnMut::F64(values) => values.iter().any(|&value| is_end_marker(value)),
        ColumnMut::C32(_) | ColumnMut::C64(_) => false,
    }
}

// ============================================================================
// Streaming
// ============================================================================

/// Owner of a [`RowSource`] that worker threads can share.
pub(crate) trait RowAccess: Send + Sync + 'static {
    /// Where the rows are.
    ///
    /// # Errors
    ///
    /// [`Error::Internal`] when the owner no longer has what the rows need.
    fn row_source(&self) -> Result<RowSource<'_>>;
}

/// Rows `first..first + rows` to decode into `columns`.
struct Job {
    seq: usize,
    first: u64,
    rows: usize,
    columns: Vec<Option<Column>>,
}

/// A decoded job. `complete` is false when the rows did not match the index
/// (an end marker inside them, or data that ends early).
struct Done {
    seq: usize,
    first: u64,
    outcome: Result<(Vec<Option<Column>>, bool)>,
}

/// What [`ChunkPipeline::next`] produced.
pub(crate) enum Next {
    Chunk(Part),
    /// Every chunk was delivered.
    End,
    /// The rows from `first_row` on do not match the index; decode them
    /// sequentially instead.
    Fallback {
        first_row: u64,
    },
}

/// Decodes the chunks of a row range on worker threads, several ahead of the
/// reader, and hands them out in order. At most `depth` chunks are in flight,
/// so memory stays bounded by the chunk size.
pub(crate) struct ChunkPipeline {
    plan: Arc<ColumnPlan>,
    jobs: Option<SyncSender<Job>>,
    done: Receiver<Done>,
    workers: Vec<JoinHandle<()>>,
    ready: BTreeMap<usize, Done>,
    spare: Vec<Vec<Option<Column>>>,
    rows: Range<u64>,
    chunk_rows: usize,
    chunks: usize,
    sent: usize,
    delivered: usize,
    depth: usize,
}

impl std::fmt::Debug for ChunkPipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChunkPipeline")
            .field("rows", &self.rows)
            .field("chunk_rows", &self.chunk_rows)
            .field("delivered", &self.delivered)
            .finish_non_exhaustive()
    }
}

impl ChunkPipeline {
    /// Starts up to `threads` workers decoding `rows` in chunks of
    /// `chunk_rows`.
    ///
    /// # Errors
    ///
    /// Returns an error if no thread can be started.
    pub(crate) fn start<A: RowAccess>(
        access: &Arc<A>,
        layout: &Arc<RowLayout>,
        plan: &Arc<ColumnPlan>,
        rows: Range<u64>,
        chunk_rows: usize,
        threads: usize,
    ) -> Result<Self> {
        let chunk_rows = chunk_rows.max(1);
        let count = to_usize(rows.end.saturating_sub(rows.start), "row count")?;
        let threads = threads.max(1);
        let depth = threads;
        let (jobs, queue) = mpsc::sync_channel::<Job>(depth);
        let queue = Arc::new(Mutex::new(queue));
        let (finished, done) = mpsc::channel();
        let mut workers = Vec::with_capacity(threads);
        for index in 0..threads {
            let (access, layout, plan) = (Arc::clone(access), Arc::clone(layout), Arc::clone(plan));
            let (queue, finished) = (Arc::clone(&queue), finished.clone());
            let spawned = std::thread::Builder::new()
                .name(format!("hspice-stream-{index}"))
                .spawn(move || stream_worker(&*access, &layout, &plan, &queue, &finished));
            match spawned {
                Ok(worker) => workers.push(worker),
                // Fewer workers still decode every chunk.
                Err(error) if !workers.is_empty() => {
                    tracing::debug!(%error, "stream decode thread not started");
                    break;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(Self {
            plan: Arc::clone(plan),
            jobs: Some(jobs),
            done,
            workers,
            ready: BTreeMap::new(),
            spare: Vec::new(),
            rows,
            chunk_rows,
            chunks: count.div_ceil(chunk_rows),
            sent: 0,
            delivered: 0,
            depth,
        })
    }

    /// Next chunk in order.
    ///
    /// # Errors
    ///
    /// Decoding errors, and [`Error::Internal`] if a worker is gone.
    pub(crate) fn next(&mut self) -> Result<Next> {
        self.fill()?;
        if self.delivered == self.chunks {
            return Ok(Next::End);
        }
        let done = loop {
            if let Some(done) = self.ready.remove(&self.delivered) {
                break done;
            }
            let done = self.done.recv().map_err(|_| Error::Internal {
                detail: "a stream decode thread stopped",
            })?;
            self.ready.insert(done.seq, done);
        };
        self.delivered += 1;
        let (columns, complete) = done.outcome?;
        if !complete {
            self.spare.push(columns);
            return Ok(Next::Fallback {
                first_row: done.first,
            });
        }
        Ok(Next::Chunk(Part {
            table: 0,
            sweep: None,
            first_row: done.first,
            columns,
        }))
    }

    /// Returns a delivered chunk's columns for reuse.
    pub(crate) fn recycle(&mut self, columns: Vec<Option<Column>>) {
        let fits = columns.len() == self.plan.columns
            && self.plan.entries.iter().all(|entry| {
                columns
                    .get(entry.id)
                    .and_then(Option::as_ref)
                    .is_some_and(|column| column.dtype() == entry.dtype)
            });
        if fits && self.spare.len() < self.depth {
            self.spare.push(columns);
        }
    }

    /// Queues jobs until `depth` chunks are in flight.
    fn fill(&mut self) -> Result<()> {
        let Some(jobs) = &self.jobs else {
            return Ok(());
        };
        while self.sent < self.chunks && self.sent - self.delivered < self.depth {
            let first = self.rows.start + (self.sent * self.chunk_rows) as u64;
            let rows = clamp_rows(self.rows.end - first, self.chunk_rows);
            let mut columns = self
                .spare
                .pop()
                .unwrap_or_else(|| self.plan.new_columns(self.chunk_rows));
            for column in columns.iter_mut().flatten() {
                column.clear();
            }
            let job = Job {
                seq: self.sent,
                first,
                rows,
                columns,
            };
            jobs.send(job).map_err(|_| Error::Internal {
                detail: "the stream decode threads stopped",
            })?;
            self.sent += 1;
        }
        Ok(())
    }
}

impl Drop for ChunkPipeline {
    fn drop(&mut self) {
        // Closing the queue lets every worker finish its job and exit.
        self.jobs = None;
        for worker in self.workers.drain(..) {
            // A worker that panicked has nothing left to clean up.
            let _ = worker.join();
        }
    }
}

/// `remaining` rows, at most `limit`.
fn clamp_rows(remaining: u64, limit: usize) -> usize {
    usize::try_from(remaining).map_or(limit, |remaining| remaining.min(limit))
}

fn stream_worker(
    access: &dyn RowAccess,
    layout: &RowLayout,
    plan: &ColumnPlan,
    queue: &Mutex<Receiver<Job>>,
    finished: &Sender<Done>,
) {
    let step_rows = (STEP_BYTES / layout.row_bytes.max(1)).max(16);
    let mut stage = Vec::with_capacity(step_rows * layout.row_bytes);
    loop {
        // Waiting for a job while holding the lock is fine: the others would
        // wait on the queue anyway.
        let job = match queue.lock() {
            Ok(queue) => queue.recv(),
            Err(_) => return,
        };
        let Ok(mut job) = job else {
            return;
        };
        let outcome = fill_job(access, layout, plan, &mut job, step_rows, &mut stage)
            .map(|complete| (job.columns, complete));
        let done = Done {
            seq: job.seq,
            first: job.first,
            outcome,
        };
        if finished.send(done).is_err() {
            return;
        }
    }
}

/// Decodes the rows of `job` into its columns. Returns whether they all
/// matched the index.
fn fill_job(
    access: &dyn RowAccess,
    layout: &RowLayout,
    plan: &ColumnPlan,
    job: &mut Job,
    step_rows: usize,
    stage: &mut Vec<u8>,
) -> Result<bool> {
    let source = access.row_source()?;
    let columns = &mut job.columns;
    let rows = job.first..job.first + job.rows as u64;
    source.for_each_step(rows, step_rows, stage, |done, bytes, n| {
        decode_rows(layout, &plan.entries, bytes, n, columns)?;
        // The scale is always planned first.
        let scale = plan
            .entries
            .first()
            .and_then(|entry| columns.get(entry.id))
            .and_then(Option::as_ref);
        Ok(!layout.end_marker || !scale.is_some_and(|scale| scale.has_end_marker_from(done)))
    })
}

//! Byte sources: memory maps, owned buffers, and files read with `pread`.
//!
//! Random access (header, index probes, window reads) goes through
//! [`Source::read_at`]. Sequential scans go through [`SeqReader`], which for
//! files runs a background thread that reads large blocks ahead of the
//! decoder, so resident memory stays bounded by a few blocks regardless of
//! file size and a truncated file yields an error rather than `SIGBUS`.

use std::borrow::Cow;
use std::fs::File;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;

use memmap2::Mmap;

use crate::error::{Error, Result};
use crate::num::clamp_to_usize;

/// How a file is accessed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IoMode {
    /// Memory-map small files and read large files with `pread` and
    /// read-ahead.
    #[default]
    Auto,
    /// Memory-map the file. Fastest when the file is already in the page
    /// cache; another process truncating the file can crash this one with
    /// `SIGBUS`.
    Mmap,
    /// Read with `pread` into reusable buffers. Bounded resident memory and
    /// safe against concurrent truncation.
    Read,
}

/// Files at least this large use [`IoMode::Read`] under [`IoMode::Auto`].
pub(crate) const AUTO_READ_THRESHOLD: u64 = 256 << 20;

/// Bytes read ahead per block by the prefetch thread.
const BLOCK: usize = 8 << 20;
/// Space reserved before each block for the unread tail of the previous one.
const HEAD: usize = 64 << 10;
/// Blocks queued ahead of the decoder.
const DEPTH: usize = 2;

/// Share of the pages to be read that must already be in the page cache
/// before a file read with `pread` is mapped for direct decoding.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
const RESIDENT_SHARE: f64 = 0.9;

#[derive(Debug)]
pub(crate) enum Source {
    Mmap(Mmap),
    Bytes(Vec<u8>),
    File {
        file: File,
        len: u64,
        path: PathBuf,
        /// Opened under [`IoMode::Auto`], so it may be mapped when that is
        /// faster.
        auto: bool,
    },
}

/// Data that many threads can read at random, without competing for a
/// file descriptor or the device.
#[derive(Debug, Clone, Copy)]
pub(crate) enum InMemory<'a> {
    /// The whole data, in an owned buffer or a map.
    Memory(&'a [u8]),
    /// A file whose pages are in the page cache; readers map the parts they
    /// need, so resident memory stays bounded by what is in flight.
    File(&'a File),
}

impl Source {
    pub(crate) fn open(path: &Path, mode: IoMode) -> Result<Self> {
        let file = File::open(path).map_err(|error| Error::io_at(path, error))?;
        let len = file
            .metadata()
            .map_err(|error| Error::io_at(path, error))?
            .len();
        let use_read = match mode {
            IoMode::Read => true,
            IoMode::Mmap => false,
            IoMode::Auto => len >= AUTO_READ_THRESHOLD,
        };
        if use_read || len == 0 {
            return Ok(Self::File {
                file,
                len,
                path: path.to_owned(),
                auto: mode == IoMode::Auto,
            });
        }
        // SAFETY: the map is read-only and never mutated by this process.
        // Truncation by another process is the documented risk of IoMode::Mmap.
        let mmap = unsafe { Mmap::map(&file) }.map_err(|error| Error::io_at(path, error))?;
        #[cfg(unix)]
        if let Err(error) = mmap.advise(memmap2::Advice::Sequential) {
            tracing::trace!(%error, "could not set sequential advice");
        }
        Ok(Self::Mmap(mmap))
    }

    pub(crate) fn len(&self) -> u64 {
        match self {
            Self::Mmap(map) => map.len() as u64,
            Self::Bytes(bytes) => bytes.len() as u64,
            Self::File { len, .. } => *len,
        }
    }

    /// The whole content, when it is in memory.
    pub(crate) fn as_slice(&self) -> Option<&[u8]> {
        match self {
            Self::Mmap(map) => Some(map),
            Self::Bytes(bytes) => Some(bytes),
            Self::File { .. } => None,
        }
    }

    /// The data for random access by many threads: the buffer, the map
    /// when bytes `range` of it are in the page cache, or a file opened under
    /// [`IoMode::Auto`] whose bytes `range` are. `None` when the bytes would
    /// have to come from disk, where one sequential reader is faster than
    /// many threads faulting pages in at random.
    pub(crate) fn in_memory(&self, range: Range<u64>) -> Option<InMemory<'_>> {
        match self {
            Self::File {
                file, auto: true, ..
            } => is_resident(file, range).then_some(InMemory::File(file)),
            Self::File { .. } => None,
            Self::Mmap(map) => map_is_resident(map, range).then_some(InMemory::Memory(map)),
            Self::Bytes(bytes) => Some(InMemory::Memory(bytes)),
        }
    }

    /// The data as [`InMemory`], without checking the page cache: for a
    /// reader that [`in_memory`](Self::in_memory) already approved.
    pub(crate) fn as_in_memory(&self) -> InMemory<'_> {
        match self {
            Self::Mmap(map) => InMemory::Memory(map),
            Self::Bytes(bytes) => InMemory::Memory(bytes),
            Self::File { file, .. } => InMemory::File(file),
        }
    }

    /// Converts a file source into an in-memory one (used for text formats,
    /// which are parsed from one slice).
    pub(crate) fn into_memory(self) -> Result<Self> {
        match self {
            Self::File { path, .. } => {
                let bytes = std::fs::read(&path).map_err(|error| Error::io_at(&path, error))?;
                Ok(Self::Bytes(bytes))
            }
            other => Ok(other),
        }
    }

    /// Reads up to `len` bytes at `pos`; shorter only at the end of the data.
    pub(crate) fn read_at(&self, pos: u64, len: usize) -> Result<Cow<'_, [u8]>> {
        match self {
            Self::Mmap(map) => Ok(Cow::Borrowed(slice_at(map, pos, len))),
            Self::Bytes(bytes) => Ok(Cow::Borrowed(slice_at(bytes, pos, len))),
            Self::File {
                file,
                len: total,
                path,
                ..
            } => {
                let start = pos.min(*total);
                let end = pos.saturating_add(len as u64).min(*total);
                // `end - start` is at most `len`, so the conversion is exact.
                let mut buffer = vec![0; clamp_to_usize(end - start, len)];
                read_exact_at(file, &mut buffer, start)
                    .map_err(|error| Error::io_at(path, error))?;
                Ok(Cow::Owned(buffer))
            }
        }
    }
}

impl Source {
    /// Appends up to `len` bytes at `pos` to `out`; fewer only at the end of
    /// the data. Unlike [`read_at`](Self::read_at), never allocates once `out`
    /// has room.
    pub(crate) fn read_into(&self, pos: u64, len: usize, out: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::Mmap(map) => out.extend_from_slice(slice_at(map, pos, len)),
            Self::Bytes(bytes) => out.extend_from_slice(slice_at(bytes, pos, len)),
            Self::File {
                file,
                len: total,
                path,
                ..
            } => {
                let start = pos.min(*total);
                let end = pos.saturating_add(len as u64).min(*total);
                let old = out.len();
                // `end - start` is at most `len`, so the conversion is exact.
                out.resize(old + clamp_to_usize(end - start, len), 0);
                read_exact_at(file, &mut out[old..], start)
                    .map_err(|error| Error::io_at(path, error))?;
            }
        }
        Ok(())
    }
}

/// Whether at least [`RESIDENT_SHARE`] of the pages of `range` of `file` are
/// in the page cache.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
fn is_resident(file: &File, range: Range<u64>) -> bool {
    // SAFETY: the map is read-only and never mutated by this process, as for
    // IoMode::Mmap. Only its page residency is queried; it is dropped here.
    unsafe { Mmap::map(file) }.is_ok_and(|map| map_is_resident(&map, range))
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
fn is_resident(_file: &File, _range: Range<u64>) -> bool {
    false
}

/// Whether at least [`RESIDENT_SHARE`] of the pages of `range` of `map` are
/// in the page cache.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
fn map_is_resident(map: &Mmap, range: Range<u64>) -> bool {
    let share = resident_share(map, range);
    tracing::debug!(?share, "page-cache residency of the rows to read");
    share.is_some_and(|share| share >= RESIDENT_SHARE)
}

/// Without a way to ask, a map the caller chose is taken as resident.
#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
fn map_is_resident(_map: &Mmap, _range: Range<u64>) -> bool {
    true
}

/// Maps bytes `range` of `file`, read-only.
///
/// # Errors
///
/// Returns the OS error when the map cannot be made.
pub(crate) fn map_range(file: &File, range: Range<u64>) -> Result<Mmap> {
    let len = clamp_to_usize(range.end.saturating_sub(range.start), usize::MAX);
    // SAFETY: the map is read-only and never mutated by this process, as for
    // IoMode::Mmap, and only for files opened under IoMode::Auto whose pages
    // are already cached. A concurrent truncation is the risk IoMode::Read
    // exists to avoid.
    let map = unsafe {
        memmap2::MmapOptions::new()
            .offset(range.start)
            .len(len)
            .map(file)
    }?;
    Ok(map)
}

/// Pages sampled to estimate how much of a range is in the page cache.
/// Asking about every page of a large file costs tens of milliseconds.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
const RESIDENCY_SAMPLES: usize = 64;

/// Share of sampled pages of `range` that are in the page cache.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
#[expect(
    clippy::cast_precision_loss,
    reason = "a share needs no more than f64 precision"
)]
fn resident_share(map: &Mmap, range: Range<u64>) -> Option<f64> {
    // SAFETY: sysconf has no preconditions.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    let end = clamp_to_usize(range.end, map.len());
    let first = clamp_to_usize(range.start, end).checked_div(page)?;
    let pages = end.div_ceil(page).saturating_sub(first);
    if pages == 0 {
        return Some(1.0);
    }
    let samples = pages.min(RESIDENCY_SAMPLES);
    let mut resident = 0;
    for sample in 0..samples {
        let start = (first + sample * pages / samples) * page;
        let Some(bytes) = map.get(start..(start + page).min(map.len())) else {
            continue;
        };
        let mut state = 0_u8;
        // SAFETY: `bytes` is one page inside the live mapping and starts on a
        // page boundary (the map does, and `start` is a multiple of the page
        // size); mincore writes one byte for it into `state`.
        let status = unsafe {
            libc::mincore(
                bytes.as_ptr().cast_mut().cast(),
                bytes.len(),
                (&raw mut state).cast(),
            )
        };
        if status != 0 {
            return None;
        }
        resident += usize::from(state & 1 != 0);
    }
    Some(resident as f64 / samples as f64)
}

/// Up to `len` bytes of `data` at `pos`, clamped to the end of `data`.
fn slice_at(data: &[u8], pos: u64, len: usize) -> &[u8] {
    let start = clamp_to_usize(pos, data.len());
    let end = start.saturating_add(len).min(data.len());
    &data[start..end]
}

#[cfg(unix)]
fn read_exact_at(file: &File, buffer: &mut [u8], pos: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buffer, pos)
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut buffer: &mut [u8], mut pos: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buffer.is_empty() {
        match file.seek_read(buffer, pos) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => {
                buffer = &mut buffer[read..];
                pos += read as u64;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn read_exact_at(file: &File, buffer: &mut [u8], pos: u64) -> io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = file;
    file.seek(SeekFrom::Start(pos))?;
    file.read_exact(buffer)
}

/// Owner of a [`Source`] that sequential readers can share.
pub(crate) trait HasSource: Send + Sync + 'static {
    fn source(&self) -> &Source;
}

/// Options for a sequential scan.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ScanOptions {
    /// Ask the OS not to keep the scanned bytes in its page cache.
    pub no_cache: bool,
}

/// Forward-only reader over `[start, end)` of a source.
pub(crate) enum SeqReader<S: HasSource> {
    /// Reads straight from an in-memory source (`Source::Mmap` or
    /// `Source::Bytes`); offsets are therefore valid `usize` values.
    Memory {
        owner: Arc<S>,
        end: usize,
        advised: usize,
    },
    Prefetch(Prefetcher),
}

impl<S: HasSource> SeqReader<S> {
    pub(crate) fn new(owner: &Arc<S>, start: u64, end: u64, options: ScanOptions) -> Result<Self> {
        let end = end.min(owner.source().len());
        match owner.source() {
            Source::File { file, path, .. } => {
                let file = file
                    .try_clone()
                    .map_err(|error| Error::io_at(path, error))?;
                if options.no_cache {
                    disable_cache(&file);
                }
                Ok(Self::Prefetch(Prefetcher::spawn(
                    file,
                    path.clone(),
                    start,
                    end,
                    options.no_cache,
                )?))
            }
            Source::Mmap(map) => Ok(Self::memory(owner, map, start, end)),
            Source::Bytes(bytes) => Ok(Self::memory(owner, bytes, start, end)),
        }
    }

    fn memory(owner: &Arc<S>, data: &[u8], start: u64, end: u64) -> Self {
        Self::Memory {
            owner: Arc::clone(owner),
            end: clamp_to_usize(end, data.len()),
            advised: clamp_to_usize(start, data.len()),
        }
    }

    /// End of the scanned range.
    pub(crate) fn end(&self) -> u64 {
        match self {
            Self::Memory { end, .. } => *end as u64,
            Self::Prefetch(prefetcher) => prefetcher.end,
        }
    }

    /// Returns the bytes from `pos` to as far as is buffered, at least `n`
    /// bytes unless the range ends first. Positions must not move backwards
    /// past the previous call's `pos`.
    pub(crate) fn fill(&mut self, pos: u64, n: usize) -> Result<&[u8]> {
        match self {
            Self::Memory {
                owner,
                end,
                advised,
            } => {
                let end = *end;
                let pos = clamp_to_usize(pos, end);
                match owner.source() {
                    Source::Mmap(map) => {
                        advise_ahead(map, pos, end, advised);
                        Ok(&map[pos..end])
                    }
                    Source::Bytes(bytes) => Ok(&bytes[pos..end]),
                    Source::File { .. } => Err(Error::Internal {
                        detail: "memory reader over a file source",
                    }),
                }
            }
            Self::Prefetch(prefetcher) => prefetcher.fill(pos, n),
        }
    }
}

/// Window over which mapped pages are prefetched ahead of the decoder.
#[cfg(unix)]
const ADVISE_WINDOW: usize = 32 << 20;

/// Prefetching is a hint; other platforms simply fault pages in on access.
#[cfg(not(unix))]
fn advise_ahead(_map: &Mmap, _pos: usize, _end: usize, _advised: &mut usize) {}

#[cfg(unix)]
fn advise_ahead(map: &Mmap, pos: usize, end: usize, advised: &mut usize) {
    if pos + ADVISE_WINDOW / 2 < *advised {
        return;
    }
    let from = (*advised).max(pos);
    let to = (pos + ADVISE_WINDOW).min(end);
    if to > from {
        // A failed hint only costs read-ahead; decoding is unaffected.
        let _ = map.advise_range(memmap2::Advice::WillNeed, from, to - from);
    }
    *advised = to;
}

/// Background reader that keeps `DEPTH` blocks ready.
pub(crate) struct Prefetcher {
    receiver: Option<Receiver<io::Result<Vec<u8>>>>,
    recycle: SyncSender<Vec<u8>>,
    handle: Option<JoinHandle<()>>,
    path: PathBuf,
    /// Buffer holding valid bytes in `buffer[offset..]`.
    buffer: Vec<u8>,
    offset: usize,
    /// File position of `buffer[offset]`.
    position: u64,
    end: u64,
    exhausted: bool,
}

impl Prefetcher {
    fn spawn(file: File, path: PathBuf, start: u64, end: u64, no_cache: bool) -> Result<Self> {
        let (sender, receiver) = mpsc::sync_channel::<io::Result<Vec<u8>>>(DEPTH);
        let (recycle, recycled) = mpsc::sync_channel::<Vec<u8>>(DEPTH + 2);
        let handle = std::thread::Builder::new()
            .name("hspice-prefetch".into())
            .spawn(move || {
                let mut pos = start;
                while pos < end {
                    let len = clamp_to_usize(end - pos, BLOCK);
                    let mut block = recycled
                        .try_recv()
                        .unwrap_or_else(|_| Vec::with_capacity(HEAD + BLOCK));
                    block.resize(HEAD + len, 0);
                    let result = read_exact_at(&file, &mut block[HEAD..], pos).map(|()| block);
                    let failed = result.is_err();
                    if no_cache {
                        drop_cached(&file, pos, len);
                    }
                    if sender.send(result).is_err() || failed {
                        return;
                    }
                    pos += len as u64;
                }
            })
            .map_err(|error| Error::io_at(&path, error))?;
        Ok(Self {
            receiver: Some(receiver),
            recycle,
            handle: Some(handle),
            path,
            buffer: Vec::new(),
            offset: 0,
            position: start,
            end,
            exhausted: start >= end,
        })
    }

    fn buffered_end(&self) -> u64 {
        self.position + (self.buffer.len() - self.offset) as u64
    }

    fn fill(&mut self, pos: u64, n: usize) -> Result<&[u8]> {
        debug_assert!(pos >= self.position, "sequential reader moved backwards");
        let want = pos.saturating_add(n as u64).min(self.end);
        while self.buffered_end() < want && !self.exhausted {
            self.next_block(pos)?;
        }
        let buffered = self.buffer.len() - self.offset;
        let start = self.offset + clamp_to_usize(pos.saturating_sub(self.position), buffered);
        Ok(&self.buffer[start..])
    }

    /// Appends the next block, keeping the unread bytes from `keep_from`.
    fn next_block(&mut self, keep_from: u64) -> Result<()> {
        let received = self
            .receiver
            .as_ref()
            .and_then(|receiver| receiver.recv().ok());
        let Some(block) = received else {
            self.exhausted = true;
            return Ok(());
        };
        let mut block = block.map_err(|error| Error::io_at(&self.path, error))?;
        let old_end = self.buffered_end();
        if keep_from >= old_end {
            // Nothing buffered is still needed: the block starts at old_end.
            let old = std::mem::replace(&mut self.buffer, block);
            let _ = self.recycle.try_send(old);
            self.offset = HEAD;
            self.position = old_end;
            if self.buffered_end() >= self.end {
                self.exhausted = true;
            }
            return Ok(());
        }
        // keep_from < old_end, so the distance lies inside the buffer.
        let buffered = self.buffer.len() - self.offset;
        let keep_start =
            self.offset + clamp_to_usize(keep_from.saturating_sub(self.position), buffered);
        let tail_len = self.buffer.len() - keep_start;
        if tail_len <= HEAD {
            let block_start = HEAD - tail_len;
            block[block_start..HEAD].copy_from_slice(&self.buffer[keep_start..]);
            let old = std::mem::replace(&mut self.buffer, block);
            let _ = self.recycle.try_send(old);
            self.offset = block_start;
        } else {
            self.buffer.drain(..keep_start);
            self.buffer.extend_from_slice(&block[HEAD..]);
            let _ = self.recycle.try_send(block);
            self.offset = 0;
        }
        self.position = keep_from.max(self.position);
        if self.buffered_end() >= self.end {
            self.exhausted = true;
        }
        Ok(())
    }
}

impl Drop for Prefetcher {
    fn drop(&mut self) {
        // Closing the channel makes the thread's next send fail.
        self.receiver.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(target_os = "macos")]
fn disable_cache(file: &File) {
    use std::os::fd::AsRawFd;
    // SAFETY: F_NOCACHE takes an integer flag and only changes caching policy.
    unsafe {
        libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1);
    }
}

#[cfg(not(target_os = "macos"))]
fn disable_cache(_file: &File) {}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn drop_cached(file: &File, pos: u64, len: usize) {
    use std::os::fd::AsRawFd;
    let (Ok(pos), Ok(len)) = (libc::off_t::try_from(pos), libc::off_t::try_from(len)) else {
        // Only a caching hint: skip ranges the kernel API cannot express.
        return;
    };
    // SAFETY: posix_fadvise only gives the kernel a caching hint about a
    // descriptor this function borrows; it reads no memory.
    unsafe {
        libc::posix_fadvise(file.as_raw_fd(), pos, len, libc::POSIX_FADV_DONTNEED);
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn drop_cached(_file: &File, _pos: u64, _len: usize) {}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct Owner(Source);
    impl HasSource for Owner {
        fn source(&self) -> &Source {
            &self.0
        }
    }

    fn temp_file(bytes: &[u8]) -> io::Result<PathBuf> {
        let path = std::env::temp_dir().join(format!(
            "hspice_source_{}_{}.bin",
            std::process::id(),
            bytes.len()
        ));
        std::fs::write(&path, bytes)?;
        Ok(path)
    }

    #[test]
    fn prefetcher_returns_the_same_bytes_as_memory() -> TestResult {
        let bytes: Vec<u8> = (0..=250_u8).cycle().take(BLOCK * 2 + 12345).collect();
        let path = temp_file(&bytes)?;
        let owner = Arc::new(Owner(Source::open(&path, IoMode::Read)?));
        let mut reader = SeqReader::new(&owner, 7, bytes.len() as u64, ScanOptions::default())?;
        let mut pos = 7_usize;
        // Walk in odd strides that straddle block boundaries.
        while pos < bytes.len() {
            let want = 8212.min(bytes.len() - pos);
            let got = reader.fill(pos as u64, want)?;
            assert!(got.len() >= want);
            assert_eq!(&got[..want], &bytes[pos..pos + want]);
            pos += want;
        }
        drop(reader);
        std::fs::remove_file(path).ok();
        Ok(())
    }

    #[test]
    fn read_at_clamps_to_the_end() -> TestResult {
        let source = Source::Bytes(vec![1, 2, 3]);
        assert_eq!(&*source.read_at(1, 10)?, &[2, 3]);
        assert!(source.read_at(5, 2)?.is_empty());
        Ok(())
    }
}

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
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;

use memmap2::Mmap;

use crate::error::{Error, Result};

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

#[derive(Debug)]
pub(crate) enum Source {
    Mmap(Mmap),
    Bytes(Vec<u8>),
    File { file: File, len: u64, path: PathBuf },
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
        let total = self.len();
        let start = pos.min(total);
        let end = pos.saturating_add(len as u64).min(total);
        match self.as_slice() {
            Some(data) => Ok(Cow::Borrowed(&data[start as usize..end as usize])),
            None => {
                let Self::File { file, path, .. } = self else {
                    unreachable!("in-memory sources return above");
                };
                let mut buffer = vec![0; (end - start) as usize];
                read_exact_at(file, &mut buffer, start)
                    .map_err(|error| Error::io_at(path, error))?;
                Ok(Cow::Owned(buffer))
            }
        }
    }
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
    Memory {
        owner: Arc<S>,
        end: u64,
        advised: u64,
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
                )))
            }
            Source::Mmap(_) | Source::Bytes(_) => Ok(Self::Memory {
                owner: Arc::clone(owner),
                end,
                advised: start,
            }),
        }
    }

    /// End of the scanned range.
    pub(crate) fn end(&self) -> u64 {
        match self {
            Self::Memory { end, .. } => *end,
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
                let data = owner
                    .source()
                    .as_slice()
                    .expect("memory readers wrap in-memory sources");
                let end = *end as usize;
                let pos = (pos as usize).min(end);
                #[cfg(unix)]
                if let Source::Mmap(map) = owner.source() {
                    advise_ahead(map, pos, end, advised);
                }
                #[cfg(not(unix))]
                let _ = advised;
                let _ = n;
                Ok(&data[pos..end])
            }
            Self::Prefetch(prefetcher) => prefetcher.fill(pos, n),
        }
    }
}

/// Window over which mapped pages are prefetched ahead of the decoder.
#[cfg(unix)]
const ADVISE_WINDOW: usize = 32 << 20;

#[cfg(unix)]
fn advise_ahead(map: &Mmap, pos: usize, end: usize, advised: &mut u64) {
    if pos + ADVISE_WINDOW / 2 < *advised as usize {
        return;
    }
    let from = (*advised as usize).max(pos);
    let to = (pos + ADVISE_WINDOW).min(end);
    if to > from {
        let _ = map.advise_range(memmap2::Advice::WillNeed, from, to - from);
    }
    *advised = to as u64;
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
    fn spawn(file: File, path: PathBuf, start: u64, end: u64, no_cache: bool) -> Self {
        let (sender, receiver) = mpsc::sync_channel::<io::Result<Vec<u8>>>(DEPTH);
        let (recycle, recycled) = mpsc::sync_channel::<Vec<u8>>(DEPTH + 2);
        let handle = std::thread::Builder::new()
            .name("hspice-prefetch".into())
            .spawn(move || {
                let mut pos = start;
                while pos < end {
                    let len = (end - pos).min(BLOCK as u64) as usize;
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
            .expect("failed to spawn prefetch thread");
        Self {
            receiver: Some(receiver),
            recycle,
            handle: Some(handle),
            path,
            buffer: Vec::new(),
            offset: 0,
            position: start,
            end,
            exhausted: start >= end,
        }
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
        let start = self.offset + (pos.saturating_sub(self.position)) as usize;
        let start = start.min(self.buffer.len());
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
        let keep_start = self.offset + (keep_from.saturating_sub(self.position)) as usize;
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
    // SAFETY: posix_fadvise only gives the kernel a caching hint.
    unsafe {
        libc::posix_fadvise(
            file.as_raw_fd(),
            pos as libc::off_t,
            len as libc::off_t,
            libc::POSIX_FADV_DONTNEED,
        );
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn drop_cached(_file: &File, _pos: u64, _len: usize) {}

#[cfg(test)]
mod tests {
    use super::*;

    struct Owner(Source);
    impl HasSource for Owner {
        fn source(&self) -> &Source {
            &self.0
        }
    }

    fn temp_file(bytes: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "hspice_source_{}_{}.bin",
            std::process::id(),
            bytes.len()
        ));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn prefetcher_returns_the_same_bytes_as_memory() {
        let bytes: Vec<u8> = (0..(BLOCK * 2 + 12345)).map(|i| (i % 251) as u8).collect();
        let path = temp_file(&bytes);
        let owner = Arc::new(Owner(Source::open(&path, IoMode::Read).unwrap()));
        let mut reader =
            SeqReader::new(&owner, 7, bytes.len() as u64, ScanOptions::default()).unwrap();
        let mut pos = 7_u64;
        // Walk in odd strides that straddle block boundaries.
        while pos < bytes.len() as u64 {
            let want = 8212.min(bytes.len() - pos as usize);
            let got = reader.fill(pos, want).unwrap();
            assert!(got.len() >= want);
            assert_eq!(&got[..want], &bytes[pos as usize..pos as usize + want]);
            pos += want as u64;
        }
        drop(reader);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn read_at_clamps_to_the_end() {
        let source = Source::Bytes(vec![1, 2, 3]);
        assert_eq!(&*source.read_at(1, 10).unwrap(), &[2, 3]);
        assert!(source.read_at(5, 2).unwrap().is_empty());
    }
}

//! Reusable streaming of file-backed PE section bytes into guest memory.
//!
//! The loader keeps each image mapped read-only for header and table reads. Section bytes are
//! read with positioned file reads through one bounded buffer, so clean file pages do not stay
//! resident alongside the guest copy. The title and every support DLL share one buffer, and the
//! host mapper reuses its own instance of the same bounded buffer for loading and verification.

use arcane_mem::{GuestSpace, MappedFile, SpaceError};
use std::fmt;
use std::io;

/// Chunk size for streaming section bytes from a file into guest memory. The buffer is reused
/// across sections and images, so the loader never keeps a full image copy on the host heap.
pub(crate) const STREAM_COPY_CHUNK: usize = 1024 * 1024;

/// A reusable buffer that copies file-backed bytes into guest memory in bounded chunks.
#[derive(Default)]
pub(crate) struct SectionStream {
    buffer: Option<Vec<u8>>,
}

/// A failure while reading section bytes or writing them into guest memory.
#[derive(Debug)]
pub(crate) enum StreamError {
    Io(io::Error),
    Space(SpaceError),
}

impl fmt::Display for StreamError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "{error}"),
            Self::Space(error) => write!(formatter, "{error}"),
        }
    }
}

impl SectionStream {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Copies `len` bytes at `offset` in `file` into guest memory starting at `guest`.
    ///
    /// The first copy allocates one fixed-size chunk buffer. Every later copy, including copies
    /// for other images, reuses that same allocation.
    pub(crate) fn copy(
        &mut self,
        file: &MappedFile,
        offset: usize,
        len: usize,
        space: &mut GuestSpace,
        guest: u64,
    ) -> Result<(), StreamError> {
        let mut done = 0_usize;
        while done < len {
            let take = (len - done).min(STREAM_COPY_CHUNK);
            let at = offset
                .checked_add(done)
                .and_then(|at| u64::try_from(at).ok())
                .ok_or_else(|| {
                    StreamError::Io(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "the section file offset is too large",
                    ))
                })?;
            let chunk = self.read_chunk(file, at, take).map_err(StreamError::Io)?;
            let destination = guest
                .checked_add(done as u64)
                .ok_or(StreamError::Space(SpaceError::OutOfRange))?;
            space
                .write(destination, chunk)
                .map_err(StreamError::Space)?;
            done += take;
        }
        Ok(())
    }

    /// Reads up to `len` bytes at `offset` into the reusable buffer and returns that slice.
    ///
    /// Callers that write to a target other than `GuestSpace`, such as the host mapper, use
    /// this method to share the same bounded buffer.
    pub(crate) fn read_chunk(
        &mut self,
        file: &MappedFile,
        offset: u64,
        len: usize,
    ) -> Result<&[u8], io::Error> {
        if len > STREAM_COPY_CHUNK {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the requested chunk is larger than the section stream buffer",
            ));
        }
        let buffer = self
            .buffer
            .get_or_insert_with(|| vec![0_u8; STREAM_COPY_CHUNK]);
        file.read_exact_at(offset, &mut buffer[..len])?;
        Ok(&buffer[..len])
    }

    /// Ensures the chunk buffer is allocated and returns its address, for reuse tests.
    #[cfg(test)]
    pub(crate) fn chunk_pointer(&mut self) -> *const u8 {
        self.buffer
            .get_or_insert_with(|| vec![0_u8; STREAM_COPY_CHUNK])
            .as_ptr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcane_mem::{Protection, RegionKind};
    use std::path::PathBuf;

    fn temp_path(tag: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "arcane-section-stream-{tag}-{}-{stamp}.bin",
            std::process::id()
        ))
    }

    #[test]
    fn copies_in_chunks_and_reuses_one_bounded_buffer() {
        let len = STREAM_COPY_CHUNK * 2 + 123;
        let data: Vec<u8> = (0..len)
            .map(|index| ((index * 13 + 7) % 251) as u8)
            .collect();
        let path = temp_path("reuse");
        std::fs::write(&path, &data).expect("fixture");
        let file = MappedFile::open(&path).expect("map fixture");
        let mut space = GuestSpace::reserve(0x1_4000_0000, 0x40_0000).expect("space");
        let region = space
            .allocate(
                len as u64,
                0,
                Protection::ReadWrite,
                RegionKind::Heap,
                "streamed section",
            )
            .expect("guest region");
        let mut stream = SectionStream::new();
        assert!(stream.buffer.is_none());

        stream
            .copy(&file, 0, len, &mut space, region.start)
            .expect("first copy");
        let buffer = stream.buffer.as_ref().expect("chunk buffer");
        assert_eq!(buffer.len(), STREAM_COPY_CHUNK);
        let address = buffer.as_ptr();
        assert_eq!(
            space.read(region.start, len).expect("guest bytes"),
            data.as_slice()
        );

        let tail = len - 64;
        stream
            .copy(&file, tail, 64, &mut space, region.start)
            .expect("second copy");
        assert_eq!(
            stream.buffer.as_ref().expect("chunk buffer").as_ptr(),
            address,
            "the same bounded buffer is reused"
        );
        assert_eq!(
            space.read(region.start, 64).expect("guest tail"),
            &data[tail..]
        );
        let _ = std::fs::remove_file(&path);
    }
}

use std::fs::OpenOptions;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use memmap2::MmapMut;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ShmError {
    #[error("shared memory I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("payload size {0} exceeds ring capacity {1}")]
    PayloadTooLarge(usize, usize),
    #[error("invalid shared memory offset {offset} + len {len} > capacity {capacity}")]
    OutOfBounds {
        offset: usize,
        len: usize,
        capacity: usize,
    },
}

/// Zero-copy memory-mapped ring buffer for high-FPS window surface & audio frame exchange.
///
/// Writers claim contiguous regions with a lock-free atomic cursor; readers slice directly
/// out of the mapped region with zero heap copies.
pub struct ShmSurfaceRing {
    mmap: MmapMut,
    capacity: usize,
    write_cursor: AtomicU64,
}

impl ShmSurfaceRing {
    /// Create or open a memory-mapped file-backed ring buffer of `capacity` bytes.
    pub fn create_or_open(path: &Path, capacity: usize) -> Result<Self, ShmError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        file.set_len(capacity as u64)?;
        let mmap = unsafe { MmapMut::map_mut(&file)? };
        Ok(Self {
            mmap,
            capacity,
            write_cursor: AtomicU64::new(0),
        })
    }

    /// Create an anonymous (in-memory, OS-backed) shared ring buffer for local tests/benchmarks.
    pub fn create_anonymous(capacity: usize) -> Result<Self, ShmError> {
        let mmap = MmapMut::map_anon(capacity)?;
        Ok(Self {
            mmap,
            capacity,
            write_cursor: AtomicU64::new(0),
        })
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Write a frame payload into the ring buffer, wrapping cleanly at boundaries so each
    /// frame occupies a single contiguous slice (enabling direct GPU upload / DMA).
    pub fn write_frame(&mut self, data: &[u8]) -> Result<u64, ShmError> {
        if data.len() > self.capacity {
            return Err(ShmError::PayloadTooLarge(data.len(), self.capacity));
        }
        // Align each slot to 64 bytes (cache-line / SIMD friendly).
        let aligned_len = (data.len() + 63) & !63;
        let mut cursor = self.write_cursor.load(Ordering::Relaxed) as usize;
        if cursor + aligned_len > self.capacity {
            cursor = 0;
        }
        self.mmap[cursor..cursor + data.len()].copy_from_slice(data);
        let next = (cursor + aligned_len) % self.capacity;
        self.write_cursor.store(next as u64, Ordering::Release);
        Ok(cursor as u64)
    }

    /// Zero-copy read of a frame at `(offset, len)`.
    pub fn read_frame(&self, offset: u64, len: usize) -> Result<&[u8], ShmError> {
        let start = offset as usize;
        let end = start.saturating_add(len);
        if end > self.capacity {
            return Err(ShmError::OutOfBounds {
                offset: start,
                len,
                capacity: self.capacity,
            });
        }
        Ok(&self.mmap[start..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anonymous_ring_write_read_wrap() {
        let mut ring = ShmSurfaceRing::create_anonymous(1024).unwrap();
        let frame1 = vec![0x11u8; 400];
        let frame2 = vec![0x22u8; 400];
        let frame3 = vec![0x33u8; 400];

        let o1 = ring.write_frame(&frame1).unwrap();
        let o2 = ring.write_frame(&frame2).unwrap();
        // Third write wraps cleanly to offset 0
        let o3 = ring.write_frame(&frame3).unwrap();
        assert_eq!(o1, 0);
        assert!(o2 >= 400);
        assert_eq!(o3, 0);
        assert_eq!(ring.read_frame(o2, 400).unwrap(), frame2.as_slice());
        assert_eq!(ring.read_frame(o3, 400).unwrap(), frame3.as_slice());
    }
}

//! A `Read + Seek` over a file the worker can only read in byte ranges: the stream proxy (synchronous range requests)
//! or the prefetched `Blob` (`FileReaderSync`). It reads aligned blocks and keeps the last few, because probing and
//! seeking hop between the start, the end and the middle of a file.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// Where the bytes come from.
pub trait Fetch {
    /// Bytes `start..end` (end exclusive) of the file, and the file's total length. A failed or cut-off fetch is an
    /// error of a kind other than `UnexpectedEof`, so the decoder reports it instead of ending the track
    /// (`tgd_dj_engine::decode::SeekableSource`).
    fn fetch(&self, start: u64, end: u64) -> io::Result<(Vec<u8>, u64)>;
}

/// Blocks kept, oldest dropped first.
const KEEP: usize = 4;

pub struct BlockReader<F> {
    fetch: F,
    block: u64,
    len: u64,
    pos: u64,
    /// `(start, bytes)`, newest last.
    blocks: Vec<(u64, Vec<u8>)>,
    requests: Arc<AtomicU32>,
}

impl<F: Fetch> BlockReader<F> {
    /// Opens the file by reading its first block, which also tells its length.
    pub fn open(fetch: F, block: u64) -> io::Result<Self> {
        let block = block.max(4096);
        let requests = Arc::new(AtomicU32::new(1));
        let (bytes, len) = fetch.fetch(0, block)?;
        let mut reader = Self {
            fetch,
            block,
            len,
            pos: 0,
            blocks: Vec::new(),
            requests,
        };
        reader.check(0, &bytes)?;
        reader.blocks.push((0, bytes));
        Ok(reader)
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Counts the fetches made, for diagnostics.
    pub fn requests(&self) -> Arc<AtomicU32> {
        self.requests.clone()
    }

    fn expected(&self, start: u64) -> u64 {
        self.block.min(self.len.saturating_sub(start))
    }

    fn check(&self, start: u64, bytes: &[u8]) -> io::Result<()> {
        let want = self.expected(start);
        if (bytes.len() as u64) < want {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                format!("got {} of {want} bytes at {start}", bytes.len()),
            ));
        }
        Ok(())
    }

    fn block_at(&mut self, start: u64) -> io::Result<usize> {
        if let Some(i) = self.blocks.iter().position(|(s, _)| *s == start) {
            return Ok(i);
        }
        let end = (start + self.block).min(self.len);
        let (bytes, _) = self.fetch.fetch(start, end)?;
        self.requests.fetch_add(1, Ordering::Relaxed);
        self.check(start, &bytes)?;
        if self.blocks.len() >= KEEP {
            self.blocks.remove(0);
        }
        self.blocks.push((start, bytes));
        Ok(self.blocks.len() - 1)
    }
}

impl<F: Fetch> Read for BlockReader<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let start = self.pos - self.pos % self.block;
        let i = self.block_at(start)?;
        let bytes = &self.blocks[i].1;
        let offset = (self.pos - start) as usize;
        let want = self.expected(start) as usize;
        let n = buf.len().min(want - offset);
        buf[..n].copy_from_slice(&bytes[offset..offset + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl<F: Fetch> Seek for BlockReader<F> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let to = match pos {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::End(d) => i128::from(self.len) + i128::from(d),
            SeekFrom::Current(d) => i128::from(self.pos) + i128::from(d),
        };
        if to < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before the start",
            ));
        }
        self.pos = u64::try_from(to).unwrap_or(u64::MAX);
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Mem {
        data: Vec<u8>,
        calls: RefCell<Vec<(u64, u64)>>,
        cut: bool,
    }

    impl Fetch for &Mem {
        fn fetch(&self, start: u64, end: u64) -> io::Result<(Vec<u8>, u64)> {
            self.calls.borrow_mut().push((start, end));
            // A server answers what the file has, like a range request past its end.
            let end = end.min(self.data.len() as u64);
            let end = if self.cut { end - 1 } else { end };
            Ok((
                self.data[start as usize..end as usize].to_vec(),
                self.data.len() as u64,
            ))
        }
    }

    fn mem(len: usize) -> Mem {
        Mem {
            data: (0..len).map(|i| (i % 251) as u8).collect(),
            calls: RefCell::new(Vec::new()),
            cut: false,
        }
    }

    #[test]
    fn reads_the_whole_file_across_blocks() {
        let m = mem(10_000);
        let mut r = BlockReader::open(&m, 4096).unwrap();
        let mut out = Vec::new();
        r.read_to_end(&mut out).unwrap();
        assert_eq!(out, m.data);
        assert_eq!(
            *m.calls.borrow(),
            vec![(0, 4096), (4096, 8192), (8192, 10_000)]
        );
    }

    #[test]
    fn seeks_reuse_kept_blocks() {
        let m = mem(20_000);
        let mut r = BlockReader::open(&m, 4096).unwrap();
        let mut b = [0u8; 8];
        r.seek(SeekFrom::End(-8)).unwrap();
        r.read_exact(&mut b).unwrap();
        assert_eq!(b.to_vec(), m.data[19_992..].to_vec());
        r.seek(SeekFrom::Start(10)).unwrap();
        r.read_exact(&mut b).unwrap();
        assert_eq!(b.to_vec(), m.data[10..18].to_vec());
        // The first block was kept from open; the last one fetched once.
        assert_eq!(m.calls.borrow().len(), 2);
    }

    #[test]
    fn a_short_answer_is_an_error_not_the_end() {
        let m = Mem {
            cut: true,
            ..mem(10_000)
        };
        let e = BlockReader::open(&m, 4096).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::ConnectionAborted);
    }

    #[test]
    fn past_the_end_reads_nothing() {
        let m = mem(100);
        let mut r = BlockReader::open(&m, 4096).unwrap();
        r.seek(SeekFrom::Start(200)).unwrap();
        assert_eq!(r.read(&mut [0u8; 4]).unwrap(), 0);
        assert!(r.seek(SeekFrom::Current(-500)).is_err());
    }
}

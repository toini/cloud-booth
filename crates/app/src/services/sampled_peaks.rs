//! A waveform for a file that has to be decoded (MP3, M4A, FLAC, AIFF), from a small part of it: the DJ engine's
//! decoder jumps to [`NET_BUCKETS`] points spread over the file and decodes a moment at each, so a set that lasts
//! hours costs a few MB. Only the native side: the web page decodes with `waveform.js`.
//!
//! The decoder blocks, and tokens belong to the UI thread. So the decoders run on worker threads and ask the calling
//! task for each block of the file through a channel.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex, PoisonError, mpsc};

use futures::StreamExt;
use tgd_core::peaks::NET_BUCKETS;
use tgd_dj_engine::decode::{Decoder, SeekableSource};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

/// One range read. An M4A's index is read whole and in order, so much smaller blocks cost it many round trips.
pub const BLOCK_BYTES: u64 = 64 * 1024;
/// Decoders at once, each waiting for at most one block.
const WORKERS: usize = 4;
/// Sample frames per point: what a WAV's 32 KB window holds in 16-bit stereo.
const FRAMES: usize = 8192;

type Block = Arc<Vec<u8>>;

enum Message {
    Read(u64, mpsc::Sender<Block>),
    Peak(usize, f64),
}

/// The file as the decoder sees it: blocks from the shared cache, else asked of the task.
struct Blocks {
    ask: UnboundedSender<Message>,
    cache: Arc<Mutex<HashMap<u64, Block>>>,
    len: u64,
    pos: u64,
}

impl Blocks {
    fn block(&self, index: u64) -> io::Result<Block> {
        let cached = |cache: &Mutex<HashMap<u64, Block>>| {
            let cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
            cache.get(&index).cloned()
        };
        if let Some(block) = cached(&self.cache) {
            return Ok(block);
        }
        // The task gone, or its read failed: not the end of the file, so not `UnexpectedEof`.
        let gone = || io::Error::from(io::ErrorKind::ConnectionAborted);
        let (reply, answer) = mpsc::channel();
        self.ask
            .send(Message::Read(index, reply))
            .map_err(|_| gone())?;
        let block = answer.recv().map_err(|_| gone())?;
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(index, Arc::clone(&block));
        Ok(block)
    }
}

impl Read for Blocks {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || out.is_empty() {
            return Ok(0);
        }
        let block = self.block(self.pos / BLOCK_BYTES)?;
        let from = usize::try_from(self.pos % BLOCK_BYTES).unwrap_or(usize::MAX);
        let part = block.get(from..).unwrap_or_default();
        let n = part.len().min(out.len());
        out[..n].copy_from_slice(&part[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Blocks {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
        };
        self.pos = target.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

/// One worker: every [`WORKERS`]th point from `first`. A point that cannot be decoded stays flat.
fn sample(mut decoder: Decoder, seconds: f64, first: usize, tell: &UnboundedSender<Message>) {
    let mut pcm = Vec::new();
    for i in (first..NET_BUCKETS).step_by(WORKERS) {
        #[allow(clippy::cast_precision_loss)]
        let at = seconds * (i as f64 + 0.5) / NET_BUCKETS as f64;
        pcm.clear();
        if decoder.seek_near(at).is_ok() {
            while pcm.len() < FRAMES * 2 && matches!(decoder.next_block(&mut pcm), Ok(true)) {}
        }
        let peak = pcm.iter().fold(0.0_f32, |max, s| max.max(s.abs()));
        if tell.send(Message::Peak(i, f64::from(peak))).is_err() {
            return;
        }
    }
}

/// The peaks of a file of `len` bytes. `read` gives the bytes from the first offset to the second, both included;
/// `progress` sees the bars after each new one. `seconds` is used when the file does not say how long it is.
pub async fn load<F>(
    len: u64,
    extension: &str,
    seconds: Option<f64>,
    read: impl Fn(u64, u64) -> F,
    mut progress: impl FnMut(&[f64]),
) -> Result<Vec<f64>, String>
where
    F: Future<Output = Result<Vec<u8>, String>>,
{
    let (ask, mut messages) = unbounded_channel();
    let extension = extension.to_owned();
    std::thread::spawn(move || {
        let cache = Arc::new(Mutex::new(HashMap::new()));
        let open = || {
            let blocks = Blocks {
                ask: ask.clone(),
                cache: Arc::clone(&cache),
                len,
                pos: 0,
            };
            Decoder::open(
                Box::new(SeekableSource::new(blocks, Some(len))),
                Some(&extension),
            )
            .ok()
        };
        // The first one alone: the others then find the header in the cache.
        let Some(first) = open() else { return };
        let Some(seconds) = first.duration().or(seconds).filter(|s| *s > 0.0) else {
            return;
        };
        std::thread::scope(|scope| {
            let ask = &ask;
            for worker in 1..WORKERS {
                let open = &open;
                scope.spawn(move || {
                    if let Some(decoder) = open() {
                        sample(decoder, seconds, worker, ask);
                    }
                });
            }
            sample(first, seconds, 0, ask);
        });
    });

    let mut peaks = vec![0.0; NET_BUCKETS];
    let mut found = 0;
    let read = &read;
    let mut events = futures::stream::poll_fn(move |cx| messages.poll_recv(cx))
        .map(|message| async move {
            match message {
                Message::Read(index, reply) => {
                    let start = index * BLOCK_BYTES;
                    let bytes = read(start, (start + BLOCK_BYTES).min(len) - 1).await?;
                    let _ = reply.send(Arc::new(bytes));
                    Ok(None)
                }
                Message::Peak(i, peak) => Ok::<_, String>(Some((i, peak))),
            }
        })
        .buffer_unordered(WORKERS * 2);
    while let Some(event) = events.next().await {
        // An error drops the channel, which stops the workers.
        if let Some((i, peak)) = event? {
            peaks[i] = peak;
            found += 1;
            progress(&peaks);
        }
    }
    if found == NET_BUCKETS && peaks.iter().any(|p| *p > 0.0) {
        Ok(peaks)
    } else {
        Err(format!("decoded {found} of {NET_BUCKETS} points"))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// 16-bit mono AIFF at 8 kHz: silent, then loud from the middle on.
    fn aiff(frames: u32) -> Vec<u8> {
        let mut f = b"FORM".to_vec();
        f.extend((4 + 26 + 16 + frames * 2).to_be_bytes());
        f.extend(b"AIFFCOMM");
        f.extend(18_u32.to_be_bytes());
        f.extend(1_u16.to_be_bytes());
        f.extend(frames.to_be_bytes());
        f.extend(16_u16.to_be_bytes());
        f.extend([0x40, 0x0B, 0xFA, 0, 0, 0, 0, 0, 0, 0]); // 8000 as an 80-bit float
        f.extend(b"SSND");
        f.extend((8 + frames * 2).to_be_bytes());
        f.extend([0; 8]);
        for i in 0..frames {
            let v: i16 = if i < frames / 2 { 0 } else { 16_384 };
            f.extend(v.to_be_bytes());
        }
        f
    }

    fn run<T>(task: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(task)
    }

    #[test]
    fn samples_the_whole_length_from_a_part_of_the_file() {
        let file = aiff(8_000_000);
        let (file, asked, drawn) = (&file, &Cell::new(0), &Cell::new(0));
        let peaks = run(load(
            file.len() as u64,
            "aiff",
            None,
            |a, b| async move {
                asked.set(asked.get() + b - a + 1);
                Ok(file[a as usize..=b as usize].to_vec())
            },
            |_| drawn.set(drawn.get() + 1),
        ))
        .unwrap();
        assert!(peaks[..NET_BUCKETS / 2].iter().all(|p| *p == 0.0));
        assert!(
            peaks[NET_BUCKETS / 2..]
                .iter()
                .all(|p| (p - 0.5).abs() < 0.01)
        );
        assert_eq!(drawn.get(), NET_BUCKETS);
        assert!(asked.get() < file.len() as u64 * 2 / 3);
    }

    #[test]
    fn a_failed_read_or_a_file_that_is_no_audio_is_an_error() {
        let failed = run(load(
            1_000_000,
            "mp3",
            None,
            |_, _| async { Err("HTTP 500".to_owned()) },
            |_| {},
        ));
        assert_eq!(failed, Err("HTTP 500".to_owned()));
        let text = run(load(
            100_000,
            "mp3",
            Some(60.0),
            |a, b| async move { Ok(vec![b'x'; (b - a + 1) as usize]) },
            |_| {},
        ));
        assert!(text.is_err());
    }
}

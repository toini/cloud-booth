//! A waveform for a file that has to be decoded (MP3, M4A, FLAC, AIFF), from a small part of it: the DJ engine's
//! decoder jumps to [`NET_BUCKETS`] points spread over the file and decodes a moment at each, so a set that lasts
//! hours costs a few MB. Only the native side: the web page decodes with `waveform.js`.
//!
//! A FLAC has no index the decoder could jump by: it would search for each point, a dozen reads one after another. So
//! [`flac`] finds the points itself, with one read for each.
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

/// Reads spread evenly over a FLAC first, to learn which byte holds which moment: its bit rate follows the music.
const FLAC_KNOTS: usize = 16;
/// A FLAC's reads in flight at once. They are small, and none waits for another.
const FLAC_READS: usize = 8;

/// What the points of a FLAC need from its start: the audio's first byte, its length in seconds, how much to read
/// for a point, and a header to put before any part of the file, so that the part decodes by itself.
struct FlacHead {
    audio: u64,
    seconds: f64,
    window: u64,
    header: Vec<u8>,
}

async fn flac_head<F>(read: &impl Fn(u64, u64) -> F, len: u64) -> Result<FlacHead, String>
where
    F: Future<Output = Result<Vec<u8>, String>>,
{
    let head = read(0, BLOCK_BYTES.min(len) - 1).await?;
    let info = head
        .get(8..42)
        .filter(|_| head.starts_with(b"fLaC") && head[4] & 0x7F == 0)
        .ok_or("not a plain FLAC")?;
    // STREAMINFO: the longest frame in bytes at byte 7 (0 when unknown), 20 bits of sample rate at byte 10, 36 bits of length ending at byte 18.
    let rate = u32::from_be_bytes([0, info[10], info[11], info[12]]) >> 4;
    let longest = u32::from_be_bytes([0, info[7], info[8], info[9]]);
    let low = u32::from_be_bytes([info[14], info[15], info[16], info[17]]);
    let frames = f64::from(info[13] & 0x0F) * 4_294_967_296.0 + f64::from(low);
    if rate == 0 || frames == 0.0 {
        return Err("a FLAC of unknown length".to_owned());
    }
    // The other metadata blocks (tags, a cover) are stepped over by their lengths.
    let mut at = 4_u64;
    loop {
        let from = usize::try_from(at).unwrap_or(usize::MAX);
        let block = match head.get(from..from.saturating_add(4)) {
            Some(b) => b.to_vec(),
            None if at + 4 < len => read(at, at + 3).await?,
            None => return Err("a FLAC without audio".to_owned()),
        };
        let [kind, a, b, c] = block[..] else {
            return Err("a short read".to_owned());
        };
        at += 4 + u64::from(u32::from_be_bytes([0, a, b, c]));
        if kind & 0x80 != 0 {
            break;
        }
    }
    if at >= len {
        return Err("a FLAC without audio".to_owned());
    }
    let mut header = b"fLaC\x80\0\0\x22".to_vec();
    header.extend(info);
    Ok(FlacHead {
        audio: at,
        seconds: frames / f64::from(rate),
        // A read starts inside a frame, and the decoder wants to see where the one after it starts.
        window: BLOCK_BYTES.max(u64::from(longest) * 4),
        header,
    })
}

/// The first moment in a part of a FLAC: when it is, and its peak.
fn flac_moment(header: &[u8], part: &[u8]) -> Option<(f64, f64)> {
    let file = std::io::Cursor::new([header, part].concat());
    let len = file.get_ref().len() as u64;
    let mut decoder =
        Decoder::open(Box::new(SeekableSource::new(file, Some(len))), Some("flac")).ok()?;
    let mut pcm = Vec::new();
    let mut at = None;
    while pcm.len() < FRAMES * 2 && matches!(decoder.next_block(&mut pcm), Ok(true)) {
        at = at.or(decoder.packet_at());
    }
    let peak = pcm.iter().fold(0.0_f32, |max, s| max.max(s.abs()));
    at.map(|at| (at, f64::from(peak)))
}

/// Where in the file `seconds` is, between the known moments around it. `knots` are (seconds, byte), in order.
fn byte_at(knots: &[(f64, f64)], seconds: f64) -> f64 {
    let after = knots
        .partition_point(|k| k.0 <= seconds)
        .clamp(1, knots.len() - 1);
    let ((t0, b0), (t1, b1)) = (knots[after - 1], knots[after]);
    if t1 <= t0 {
        return b0;
    }
    b0 + (b1 - b0) * ((seconds - t0) / (t1 - t0)).clamp(0.0, 1.0)
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
async fn flac<F>(
    len: u64,
    read: &impl Fn(u64, u64) -> F,
    progress: &mut impl FnMut(&[f64]),
) -> Result<Vec<f64>, String>
where
    F: Future<Output = Result<Vec<u8>, String>>,
{
    let head = flac_head(read, len).await?;
    let header = Arc::new(head.header);
    // The moment at a byte. The decoder is quick, but not for the UI thread.
    let moment = |byte: f64| {
        let start = (byte as u64)
            .min(len.saturating_sub(head.window))
            .max(head.audio);
        let header = Arc::clone(&header);
        async move {
            let part = read(start, (start + head.window).min(len) - 1).await?;
            let (tell, told) = futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let _ = tell.send(flac_moment(&header, &part));
            });
            let found = told.await.ok().flatten();
            Ok::<_, String>(found.map(|(at, peak)| (at, start as f64, peak)))
        }
    };
    let bucket = head.seconds / NET_BUCKETS as f64;
    let mut peaks = vec![0.0; NET_BUCKETS];
    let mut knots = vec![(0.0, head.audio as f64), (head.seconds, len as f64)];
    let learn = |knots: &mut Vec<(f64, f64)>, at: f64, byte: f64| {
        let i = knots.partition_point(|k| k.0 < at);
        // Only what fits between its neighbours: a false frame start would bend the map.
        if i > 0 && i < knots.len() && knots[i - 1].1 < byte && byte < knots[i].1 {
            knots.insert(i, (at, byte));
        }
    };

    let step = (len - head.audio) as f64 / FLAC_KNOTS as f64;
    let mut found = futures::stream::iter(1..FLAC_KNOTS)
        .map(|i| moment(head.audio as f64 + step * i as f64))
        .buffer_unordered(FLAC_READS);
    while let Some(m) = found.next().await {
        if let Some((at, byte, peak)) = m? {
            learn(&mut knots, at, byte);
            peaks[((at / bucket) as usize).min(NET_BUCKETS - 1)] = peak;
            progress(&peaks);
        }
    }

    // Each point where the map puts it; once more, with what that read taught, when it fell outside its bar.
    let mut wanted: Vec<usize> = (0..NET_BUCKETS).collect();
    let mut known = [false; NET_BUCKETS];
    for last in [false, true] {
        let mut missed = Vec::new();
        let map = knots.clone();
        let mut found = futures::stream::iter(std::mem::take(&mut wanted))
            .map(|i| {
                let target = (i as f64 + 0.5) * bucket;
                let read = moment(byte_at(&map, target));
                async move { (i, target, read.await) }
            })
            .buffer_unordered(FLAC_READS);
        while let Some((i, target, m)) = found.next().await {
            let Some((at, byte, peak)) = m? else {
                missed.push(i);
                continue;
            };
            learn(&mut knots, at, byte);
            if !last && (at - target).abs() > bucket / 2.0 {
                missed.push(i);
            } else {
                peaks[i] = peak;
                known[i] = true;
                progress(&peaks);
            }
        }
        wanted = missed;
    }
    // A point that could not be decoded looks like the one before it.
    for i in 1..NET_BUCKETS {
        if !known[i] {
            peaks[i] = peaks[i - 1];
        }
    }
    if known.contains(&true) && peaks.iter().any(|p| *p > 0.0) {
        Ok(peaks)
    } else {
        Err("no FLAC frame could be decoded".to_owned())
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
    // A file with fewer blocks than points is soon read whole, searching or not.
    if extension.eq_ignore_ascii_case("flac") && len > BLOCK_BYTES * NET_BUCKETS as u64 {
        match flac(len, &read, &mut progress).await {
            Ok(peaks) => return Ok(peaks),
            Err(e) => crate::browser::log(&format!("[waveform] FLAC: {e}; searching instead")),
        }
    }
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

    /// 16-bit mono FLAC at 44.1 kHz: quiet, then loud from the middle on, where a frame takes twice the bytes.
    fn flac_file(frames: u32) -> Vec<u8> {
        fn crc16(data: &[u8]) -> u16 {
            data.iter().fold(0, |crc, byte| {
                (0..8).fold(crc ^ (u16::from(*byte) << 8), |c, _| {
                    (c << 1) ^ if c & 0x8000 != 0 { 0x8005 } else { 0 }
                })
            })
        }
        let mut f = b"fLaC\x80\0\0\x22\x10\0\x10\0\0\0\0\0\0\0".to_vec();
        f.extend([0x0A, 0xC4, 0x40, 0xF0]); // 44100 Hz, mono, 16 bits
        f.extend((frames * 4096).to_be_bytes());
        f.extend([0; 16]);
        for i in 0..frames {
            let mut frame = vec![0xFF, 0xF8, 0xC9, 0x08];
            frame.extend(char::from_u32(i).unwrap().to_string().bytes());
            // CRC-8.
            let check = frame.iter().fold(0_u8, |crc, byte| {
                (0..8).fold(crc ^ byte, |c, _| {
                    (c << 1) ^ if c & 0x80 != 0 { 7 } else { 0 }
                })
            });
            frame.push(check);
            if i < frames / 2 {
                frame.extend([0x03, 0x01]); // verbatim, the low 8 bits left out
                frame.extend([10; 4096]);
            } else {
                frame.push(0x02); // verbatim
                frame.extend([0x40, 0].repeat(4096));
            }
            let check = crc16(&frame);
            frame.extend(check.to_be_bytes());
            f.extend(frame);
        }
        f
    }

    #[test]
    fn a_flac_takes_about_one_read_for_a_point() {
        let file = flac_file(1_400);
        let (file, reads) = (&file, &Cell::new(0));
        let peaks = run(load(
            file.len() as u64,
            "flac",
            None,
            |a, b| async move {
                reads.set(reads.get() + 1);
                Ok(file[a as usize..=b as usize].to_vec())
            },
            |_| {},
        ))
        .unwrap();
        let (quiet, loud) = peaks.split_at(NET_BUCKETS / 2);
        assert!(quiet.iter().all(|p| (p - 0.078).abs() < 0.01), "{quiet:?}");
        assert!(loud.iter().all(|p| (p - 0.5).abs() < 0.01), "{loud:?}");
        assert!(reads.get() < NET_BUCKETS * 3 / 2, "{} reads", reads.get());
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

//! The formats the collection holds decode to the right length, with the clicks where they were, and seeks land on the
//! exact frame. AAC in M4A is the exception, pinned below: symphonia 0.6 reads but does not apply the MP4 edit list, so
//! its encoder priming (1024 frames from ffmpeg) and padding stay in.
//!
//! The fixtures are one second at 44.1 kHz with an 8-frame click at frames 10 000 and 30 000, encoded by ffmpeg from
//! the same WAV (see `fixtures/README.md`).

#![allow(clippy::unwrap_used)]

use std::io::{Cursor, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tgd_dj_engine::decode::{DecodeError, Decoder, SeekableSource};

const FRAMES: usize = 44_100;
const CLICKS: [usize; 2] = [10_000, 30_000];

struct Case {
    file: &'static str,
    /// Frames a click may move. Lossless formats keep them in place; lossy codecs smear a click over a few frames.
    slack: usize,
}

const CASES: [Case; 4] = [
    Case {
        file: "clicks.flac",
        slack: 0,
    },
    Case {
        file: "clicks.aiff",
        slack: 0,
    },
    Case {
        file: "clicks-alac.m4a",
        slack: 0,
    },
    Case {
        file: "clicks.mp3",
        slack: 4,
    },
];

fn open(file: &str) -> Decoder {
    let path = format!("{}/tests/fixtures/{file}", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(path).unwrap();
    let len = bytes.len() as u64;
    let ext = file.rsplit('.').next();
    Decoder::open(
        Box::new(SeekableSource::new(Cursor::new(bytes), Some(len))),
        ext,
    )
    .unwrap()
}

fn decode_all(d: &mut Decoder) -> Vec<f32> {
    let mut out = Vec::new();
    while d.next_block(&mut out).unwrap() {}
    out
}

/// The frame of the loudest sample in `[from, to)`, on the left channel.
fn peak(pcm: &[f32], from: usize, to: usize) -> usize {
    (from..to.min(pcm.len() / 2))
        .max_by(|a, b| pcm[a * 2].abs().total_cmp(&pcm[b * 2].abs()))
        .unwrap()
}

#[test]
fn decodes_to_the_right_length_with_the_clicks_in_place() {
    for case in &CASES {
        let mut d = open(case.file);
        assert_eq!(d.sample_rate(), 44_100, "{}", case.file);
        let pcm = decode_all(&mut d);
        assert_eq!(
            pcm.len() / 2,
            FRAMES,
            "{}: encoder delay and padding are trimmed",
            case.file
        );
        for click in CLICKS {
            let at = peak(&pcm, click - 500, click + 500);
            assert!(
                at.abs_diff(click) <= case.slack + 7,
                "{}: click at {at}, expected {click}",
                case.file
            );
        }
    }
}

#[test]
fn seeks_land_on_the_frame() {
    for case in &CASES {
        let mut d = open(case.file);
        // Seek to 1 000 frames before the second click: it must then be 1 000 frames in.
        let target = CLICKS[1] - 1_000;
        d.seek(target as f64 / 44_100.0).unwrap();
        let mut pcm = Vec::new();
        while pcm.len() < 4_000 && d.next_block(&mut pcm).unwrap() {}
        let at = peak(&pcm, 0, 2_000);
        assert!(
            at.abs_diff(1_000) <= case.slack + 7,
            "{}: click {at} frames after the seek, expected 1000",
            case.file
        );
    }
}

/// Pins the AAC limitation (ADR 20261220-83 §1): when a symphonia upgrade starts trimming the priming, this fails, and
/// AAC moves into `CASES`.
#[test]
fn aac_keeps_its_encoder_priming() {
    let mut d = open("clicks.m4a");
    let pcm = decode_all(&mut d);
    assert_eq!(pcm.len() / 2, 46_080, "45 AAC frames of 1024, untrimmed");
    let at = peak(&pcm, CLICKS[0] - 500, CLICKS[0] + 1_500);
    assert!(
        at.abs_diff(CLICKS[0] + 1_024) <= 11,
        "click at {at}: shifted by the priming"
    );
}

/// `size` as an ID3v2.4 syncsafe integer: seven bits a byte.
fn syncsafe(size: usize) -> [u8; 4] {
    [21, 14, 7, 0].map(|shift| (size >> shift & 0x7f) as u8)
}

/// An MPEG-1 Layer 2 frame header (32 kbit/s, 32 kHz, 144 bytes with it), then nothing but zeros.
fn layer_2_frame() -> Vec<u8> {
    let mut frame = vec![0xff, 0xfd, 0x18, 0xc0];
    frame.resize(144, 0);
    frame
}

fn try_open(bytes: Vec<u8>) -> Result<Decoder, DecodeError> {
    let len = bytes.len() as u64;
    let source = SeekableSource::new(Cursor::new(bytes), Some(len));
    Decoder::open(Box::new(source), Some("mp3"))
}

/// Traktor writes a PRIV frame of some 100 KB into the ID3 tag, and cover art is as large: somewhere in them, bytes
/// that look like MPEG frames.
#[test]
fn what_an_id3_tag_holds_is_not_mistaken_for_audio() {
    let mut private = b"TRAKTOR4\0".to_vec();
    private.resize(100_000, 0x55);
    for _ in 0..4 {
        private.extend(layer_2_frame());
    }
    let mut frame = b"PRIV".to_vec();
    frame.extend(syncsafe(private.len()));
    frame.extend([0, 0]);
    frame.extend(private);
    let mut file = b"ID3\x04\0\0".to_vec();
    file.extend(syncsafe(frame.len()));
    file.extend(frame);

    let path = format!("{}/tests/fixtures/clicks.mp3", env!("CARGO_MANIFEST_DIR"));
    let plain = std::fs::read(path).unwrap();
    file.extend(&plain);

    let mut tagged = try_open(file).unwrap();
    let mut plain = try_open(plain).unwrap();
    assert_eq!(tagged.sample_rate(), 44_100);
    assert_eq!(tagged.duration(), plain.duration());
    assert_eq!(decode_all(&mut tagged), decode_all(&mut plain));
}

#[test]
fn an_unknown_codec_is_named() {
    let file: Vec<u8> = (0..8).flat_map(|_| layer_2_frame()).collect();
    let error = try_open(file).err().unwrap().to_string();
    assert!(error.contains("MPEG Audio Layer 2"), "{error}");
}

/// Counts the bytes the decoder asks for.
struct Counted {
    inner: Cursor<Vec<u8>>,
    read: Arc<AtomicU64>,
}

impl Read for Counted {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl Seek for Counted {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(pos)
    }
}

fn open_counted(bytes: Vec<u8>) -> (Decoder, Arc<AtomicU64>) {
    let read = Arc::new(AtomicU64::new(0));
    let len = bytes.len() as u64;
    let source = Counted {
        inner: Cursor::new(bytes),
        read: Arc::clone(&read),
    };
    let source = Box::new(SeekableSource::new(source, Some(len)));
    (Decoder::open(source, Some("mp3")).unwrap(), read)
}

/// `frames` silent MPEG-1 Layer 3 frames at 320 kbit/s and 44.1 kHz, 1044 or 1045 bytes each as encoders round it.
fn silent_mp3(frames: u64) -> Vec<u8> {
    let step = |n: u64| n * 144 * 320_000 / 44_100;
    let mut file = Vec::new();
    for n in 0..frames {
        let padded = step(n + 1) - step(n) == 1045;
        file.extend([0xff, 0xfb, if padded { 0xe2 } else { 0xe0 }, 0x04]);
        file.resize(step(n + 1) as usize, 0);
    }
    file
}

#[test]
fn an_mp3_seek_gives_what_playing_up_to_there_gives() {
    for file in ["noise-cbr.mp3", "noise-vbr.mp3"] {
        let mut d = open(file);
        let all = decode_all(&mut d);
        let frames = all.len() / 2;
        // Back and forth, around the first MP3 frames, and near the end.
        for target in [
            90_000,
            0,
            1,
            1_105,
            1_152,
            60_000,
            30_001,
            frames - 500,
            5_000,
        ] {
            d.seek(target as f64 / 44_100.0).unwrap();
            let after = decode_all(&mut d);
            assert_eq!(after.len() / 2, frames - target, "{file} from {target}");
            assert!(after == all[target * 2..], "{file} from {target}");
        }
    }
}

#[test]
fn a_seek_in_an_hour_long_mp3_reads_next_to_nothing() {
    let frames = 60 * 60 * 44_100 / 1152;
    let (mut d, read) = open_counted(silent_mp3(frames));
    read.store(0, Ordering::Relaxed);
    d.seek(1800.0).unwrap();
    assert!(d.next_block(&mut Vec::new()).unwrap());
    let bytes = read.load(Ordering::Relaxed);
    assert!(bytes < 300_000, "{bytes} bytes read");

    // And it is where it says: what is left to the end is right to the frame.
    let target = frames * 1152 - 30_000;
    d.seek(target as f64 / 44_100.0).unwrap();
    assert_eq!(decode_all(&mut d).len() / 2, 30_000);
}

#[test]
fn an_mp3_whose_steps_break_off_is_read_instead() {
    // Something between the frames, so what follows is not where the steps say.
    let mut file = silent_mp3(2_000);
    let cut = 500 * 144 * 320_000 / 44_100_usize;
    file.splice(cut..cut, [0u8; 300]);
    let (mut d, read) = open_counted(file.clone());
    let all = decode_all(&mut d).len() / 2;
    read.store(0, Ordering::Relaxed);
    let target = all - 30_000;
    d.seek(target as f64 / 44_100.0).unwrap();
    assert!(read.load(Ordering::Relaxed) > file.len() as u64 / 2);
    assert_eq!(decode_all(&mut d).len() / 2, 30_000);
}

#[test]
fn a_near_seek_after_an_exact_one_lands_near() {
    let mut d = open("noise-cbr.mp3");
    let all = decode_all(&mut d).len() / 2;
    d.seek(3.0).unwrap();
    d.seek_near(1.0).unwrap();
    let left = decode_all(&mut d).len() / 2;
    assert!(left.abs_diff(all - 44_100) < 4_410, "{left} of {all} left");
}

#[test]
fn the_packet_time_is_the_files_own_after_a_seek() {
    for name in ["noise-cbr.mp3", "noise-vbr.mp3"] {
        let mut d = open(name);
        for at in [1.0, 0.25, 0.0] {
            d.seek(at).unwrap();
            assert!(d.next_block(&mut Vec::new()).unwrap());
            let packet = d.packet_at().unwrap();
            let long = 1152.0 / f64::from(d.sample_rate());
            assert!(
                packet <= at + 1e-9 && packet > at - long - 1e-9,
                "{name}: the packet with {at} s says it starts at {packet} s"
            );
        }
    }
}

//! The formats the collection holds decode to the right length, with the clicks where they were, and seeks land on the
//! exact frame. AAC in M4A is the exception, pinned below: symphonia 0.6 reads but does not apply the MP4 edit list, so
//! its encoder priming (1024 frames from ffmpeg) and padding stay in.
//!
//! The fixtures are one second at 44.1 kHz with an 8-frame click at frames 10 000 and 30 000, encoded by ffmpeg from
//! the same WAV (see `fixtures/README.md`).

#![allow(clippy::unwrap_used)]

use std::io::Cursor;

use tgd_dj_engine::decode::{Decoder, SeekableSource};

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

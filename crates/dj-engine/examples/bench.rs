//! Real-time factor of the engine's worst case on the device it runs on (ADR 20261220-83, the 32-bit TV risk):
//! two decks with key lock on, 44.1 kHz tracks into 48 kHz output, through a beat-matched fade, plus decoding.
//!
//! cargo ndk -t armeabi-v7a build --release -p tgd-dj-engine --example bench
//! adb push target/armv7-linux-androideabi/release/examples/bench /data/local/tmp/ && adb shell /data/local/tmp/bench
//! Pass audio files as arguments for decode figures; use dense music (or noise), not the click fixtures.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use std::time::{Duration, Instant};

use tgd_dj_engine::decode::{Decoder, SeekableSource};
use tgd_dj_engine::{Beatgrid, CHANNELS, Engine, Event, TrackPlan, TransitionOptions};

const OUT_RATE: u32 = 48_000;
const TRACK_RATE: u32 = 44_100;
/// One render call: 10 ms, what an AudioTrack thread asks for.
const CHUNK: usize = 480;

/// Pseudo-random noise, the densest material for WSOLA's correlation search.
fn noise(seconds: f64, seed: u32) -> Vec<f32> {
    let mut x = seed;
    (0..(seconds * f64::from(TRACK_RATE)) as usize * CHANNELS)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x as f32 / u32::MAX as f32 - 0.5) * 0.5
        })
        .collect()
}

fn main() {
    let tracks = [noise(40.0, 1), noise(60.0, 7)];
    let plan = |id: u64, end: Option<f64>, bpm: f64| TrackPlan {
        id,
        sample_rate: TRACK_RATE,
        start: 0.0,
        end,
        grid: Beatgrid::new(bpm, 0.0),
    };
    let mut engine = Engine::new(OUT_RATE, TransitionOptions::default());
    engine.set_key_lock(true);
    engine.play(plan(0, Some(40.0), 124.0));
    engine.set_tempo(0, 1.04).unwrap();
    let transition = engine.enqueue(plan(1, None, 120.0)).unwrap();
    println!(
        "transition: {:?}, fade from {:.1} s",
        transition.kind, transition.fade_start
    );

    let mut fed = [0usize; 2];
    let mut out = vec![0.0f32; CHUNK * CHANNELS];
    let seconds = 45.0;
    let chunks = (seconds * f64::from(OUT_RATE)) as usize / CHUNK;
    let (mut total, mut fading, mut worst) = (Duration::ZERO, false, Duration::ZERO);
    let (mut fade_time, mut fade_chunks) = (Duration::ZERO, 0usize);
    for _ in 0..chunks {
        for id in engine.loaded() {
            let want = engine.wants(id).unwrap_or(0);
            let pcm = &tracks[id as usize];
            let from = fed[id as usize];
            let to = (from + want * CHANNELS).min(pcm.len());
            if to > from {
                engine.push(id, &pcm[from..to]).unwrap();
                fed[id as usize] = to;
            }
            if to == pcm.len() {
                let _ = engine.end_input(id);
            }
        }
        let started = Instant::now();
        engine.render(&mut out);
        let took = started.elapsed();
        for event in engine.drain_events() {
            match event {
                Event::FadeStarted { .. } => fading = true,
                Event::Ended { id: 0, .. } => fading = false,
                _ => {}
            }
        }
        total += took;
        worst = worst.max(took);
        if fading {
            fade_time += took;
            fade_chunks += 1;
        }
    }
    let chunk_secs = CHUNK as f64 / f64::from(OUT_RATE);
    println!(
        "render: {:.1}% of real time overall, {:.1}% during the fade ({} chunks), worst 10 ms chunk took {:.2} ms",
        100.0 * total.as_secs_f64() / seconds,
        if fade_chunks == 0 {
            0.0
        } else {
            100.0 * fade_time.as_secs_f64() / (fade_chunks as f64 * chunk_secs)
        },
        fade_chunks,
        worst.as_secs_f64() * 1000.0,
    );

    for name in std::env::args().skip(1) {
        let name = name.as_str();
        let Ok(bytes) = std::fs::read(name) else {
            println!("decode {name}: not found next to the binary, skipped");
            continue;
        };
        let rounds = 5;
        let (mut audio, mut took) = (0.0f64, Duration::ZERO);
        for _ in 0..rounds {
            let started = Instant::now();
            let source = SeekableSource::new(
                std::io::Cursor::new(bytes.clone()),
                Some(bytes.len() as u64),
            );
            let mut decoder = Decoder::open(Box::new(source), name.rsplit('.').next()).unwrap();
            let rate = f64::from(decoder.sample_rate());
            let mut block = Vec::new();
            let mut frames = 0usize;
            while decoder.next_block(&mut block).unwrap() {
                frames += block.len() / CHANNELS;
                block.clear();
            }
            took += started.elapsed();
            audio += frames as f64 / rate;
        }
        println!(
            "decode {name}: {:.2}% of real time per track ({audio:.1} s decoded in {:.1} ms)",
            100.0 * took.as_secs_f64() / audio,
            took.as_secs_f64() * 1000.0
        );
    }
}

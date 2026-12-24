//! Renders audio files, one after the other without a gap, through the engine, flat, to raw stereo f32 at the output
//! rate, to compare with another player's output:
//! cargo run --release -p tgd-dj-engine --example render -- <out rate> <out.f32> <file> [<file> …]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs::File;
use std::io::Write;

use tgd_dj_engine::decode::{Decoder, SeekableSource};
use tgd_dj_engine::{CHANNELS, Engine, TrackPlan, TransitionOptions};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out_rate = args[0].parse().unwrap();
    let mut out = std::io::BufWriter::new(File::create(&args[1]).unwrap());
    let mut decoders: Vec<Decoder> = args[2..]
        .iter()
        .map(|path| {
            let file = File::open(path).unwrap();
            let len = file.metadata().unwrap().len();
            let source = Box::new(SeekableSource::new(file, Some(len)));
            Decoder::open(source, path.rsplit('.').next()).unwrap()
        })
        .collect();
    let mut engine = Engine::new(out_rate, TransitionOptions::default());
    let plan = |id: usize, decoder: &Decoder| TrackPlan {
        id: id as u64,
        sample_rate: decoder.sample_rate(),
        start: 0.0,
        end: decoder.duration(),
        grid: None,
    };
    engine.play(plan(0, &decoders[0]));
    let mut queued = 0;
    let mut chunk = vec![0.0f32; 128 * CHANNELS];
    let mut block = Vec::new();
    while !engine.loaded().is_empty() {
        if engine.current() == Some(queued as u64) && queued + 1 < decoders.len() {
            queued += 1;
            engine.enqueue(plan(queued, &decoders[queued])).unwrap();
        }
        for id in engine.loaded() {
            while engine.wants(id).unwrap_or(0) > 0 {
                block.clear();
                if !decoders[id as usize].next_block(&mut block).unwrap() {
                    engine.end_input(id).unwrap();
                    break;
                }
                engine.push(id, &block).unwrap();
            }
        }
        engine.render(&mut chunk);
        for s in &chunk {
            out.write_all(&s.to_le_bytes()).unwrap();
        }
    }
}

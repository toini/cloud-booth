//! Where a constant bit rate MP3's frames are.
//!
//! An MP3 has no index, so symphonia's exact seek reads every frame on the way: half of a one-hour file to reach its
//! middle. At a constant bit rate the frames lie at even steps, though, so a frame's place can be worked out and
//! checked by looking there. A variable bit rate file has no such steps; [`Cbr::find`] and [`Cbr::locate`] say so,
//! and the caller falls back to reading.

use std::io::{ErrorKind, Read, Result, Seek, SeekFrom};

/// Frames measured at the start of the file, to learn how the encoder rounds its steps.
const MEASURED: u64 = 64;
/// How far into the audio the first frame may be.
const SEARCHED: usize = 8 * 1024;
/// The most bytes a frame borrows from the ones before it (the bit reservoir).
const RESERVOIR: u64 = 511;

/// The parts of a frame header that stay the same through a constant bit rate file: version, layer, bit rate, rate.
const SAME: u32 = 0xfffe_fc00;
/// The same without the bit rate: a low bit rate file's Info frame has a higher one, to have room for its contents.
const SAME_KIND: u32 = 0xfffe_0c00;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Header {
    word: u32,
    /// Bits a second.
    bit_rate: u64,
    sample_rate: u64,
    /// Bytes to the next frame.
    size: u64,
    /// Audio frames in it.
    samples: u64,
    /// Bytes of side information after the header (and its checksum).
    side_info: u64,
}

impl Header {
    /// A Layer 3 frame header, or `None` when `bytes` is not one.
    fn parse(bytes: [u8; 4]) -> Option<Self> {
        const V1: [u64; 14] = [
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ];
        const V2: [u64; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
        let word = u32::from_be_bytes(bytes);
        let version = (word >> 19) & 3;
        if word >> 21 != 0x7ff || version == 1 || (word >> 17) & 3 != 1 {
            return None;
        }
        let v1 = version == 3;
        let index = ((word >> 12) & 0xf) as usize;
        let table = if v1 { &V1 } else { &V2 };
        let bit_rate = table.get(index.checked_sub(1)?)? * 1000;
        let sample_rate = [44_100, 48_000, 32_000].get(((word >> 10) & 3) as usize)?
            >> match version {
                3 => 0,
                2 => 1,
                _ => 2,
            };
        let samples = if v1 { 1152 } else { 576 };
        let mono = (word >> 6) & 3 == 3;
        Some(Self {
            word,
            bit_rate,
            sample_rate,
            size: samples / 8 * bit_rate / sample_rate + u64::from((word >> 9) & 1),
            samples,
            side_info: match (v1, mono) {
                (true, false) => 32,
                (true, true) | (false, false) => 17,
                (false, true) => 9,
            },
        })
    }

    fn same_stream(&self, other: &Self) -> bool {
        self.word & SAME == other.word & SAME
    }
}

/// Reads up to `len` bytes at `at`; fewer at the end of the file.
fn read_at(source: &mut (impl Read + Seek), at: u64, len: usize) -> Result<Vec<u8>> {
    source.seek(SeekFrom::Start(at))?;
    let mut bytes = vec![0; len];
    let mut filled = 0;
    while filled < len {
        match source.read(&mut bytes[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e),
        }
    }
    bytes.truncate(filled);
    Ok(bytes)
}

fn header_at(source: &mut (impl Read + Seek), at: u64) -> Result<Option<Header>> {
    let bytes = read_at(source, at, 4)?;
    Ok(bytes.try_into().ok().and_then(Header::parse))
}

fn header_in(bytes: &[u8], at: usize) -> Option<Header> {
    Header::parse(bytes.get(at..at + 4)?.try_into().ok()?)
}

/// The steps of a constant bit rate file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cbr {
    header: Header,
    /// The first audio frame's byte.
    first: u64,
    /// How far the measured frames were from their computed places, least and most.
    off_by: (i64, i64),
    /// Whether the file has an Info frame, which gives its exact length.
    pub tagged: bool,
}

/// A frame to start decoding at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Start {
    pub byte: u64,
    /// Audio frames in the file before it, the encoder's delay included.
    pub samples_before: u64,
}

impl Cbr {
    /// Measures the file's first frames. `None` when it does not start as a constant bit rate Layer 3 file.
    pub fn find(source: &mut (impl Read + Seek)) -> Result<Option<Self>> {
        let mut at = 0;
        loop {
            let tag = read_at(source, at, 10)?;
            if !tag.starts_with(b"ID3") || tag.len() < 10 {
                break;
            }
            let size = tag[6..10]
                .iter()
                .fold(0, |size, b| size << 7 | u64::from(b & 0x7f));
            let footer = if tag[5] & 0x10 == 0 { 0 } else { 10 };
            at += 10 + size + footer;
        }
        let bytes = read_at(source, at, SEARCHED)?;
        let Some((start, header)) = (0..bytes.len()).find_map(|i| {
            let header = header_in(&bytes, i)?;
            let next = header_in(&bytes, i + header.size as usize)?;
            (header.word & SAME_KIND == next.word & SAME_KIND).then_some((i, header))
        }) else {
            return Ok(None);
        };
        // The first frame may be a note about the file in place of audio.
        let note = start + 4 + header.side_info as usize;
        let tagged = match bytes.get(note..note + 4) {
            Some(b"Info") => true,
            Some(b"Xing") => return Ok(None),
            _ if bytes.get(start + 36..start + 40) == Some(b"VBRI") => return Ok(None),
            _ => false,
        };
        let start = start + if tagged { header.size as usize } else { 0 };
        let Some(header) = header_in(&bytes, start) else {
            return Ok(None);
        };
        let first = at + start as u64;

        let mut cbr = Self {
            header,
            first,
            off_by: (0, 0),
            tagged,
        };
        let mut byte = first;
        let measured = read_at(source, first, (MEASURED * (header.size + 1)) as usize + 4)?;
        for frame in 0..=MEASURED {
            let Some(next) = header_in(&measured, (byte - first) as usize) else {
                // A file this short is quick to read.
                return Ok(None);
            };
            if !header.same_stream(&next) {
                return Ok(None);
            }
            let off = byte as i64 - cbr.computed(frame) as i64;
            cbr.off_by = (cbr.off_by.0.min(off), cbr.off_by.1.max(off));
            byte += next.size;
        }
        Ok(Some(cbr))
    }

    fn computed(&self, frame: u64) -> u64 {
        let h = &self.header;
        self.first + frame * (h.samples / 8 * h.bit_rate) / h.sample_rate
    }

    /// Where to start decoding so that the audio frame `sample` (counted from the file's first, the encoder's delay
    /// included) comes out right: a few MP3 frames early, for what it borrows from them. `None` when no frame is
    /// where it should be, as when the bit rate changes after all or something else sits between the frames.
    pub fn locate(&self, source: &mut (impl Read + Seek), sample: u64) -> Result<Option<Start>> {
        let h = &self.header;
        let room = h.size.saturating_sub(4 + 2 + h.side_info).max(1);
        // Two more for the overlap between frames and the filter's memory.
        let early = RESERVOIR.div_ceil(room) + 2;
        let frame = (sample / h.samples).saturating_sub(early);
        let computed = self.computed(frame) as i64;
        for byte in computed + self.off_by.0 - 1..=computed + self.off_by.1 + 1 {
            let Ok(byte) = u64::try_from(byte) else {
                continue;
            };
            if byte < self.first {
                continue;
            }
            if let Some(here) = header_at(source, byte)?.filter(|x| h.same_stream(x))
                && header_at(source, byte + here.size)?.is_some_and(|x| h.same_stream(&x))
            {
                return Ok(Some(Start {
                    byte,
                    samples_before: frame * h.samples,
                }));
            }
        }
        Ok(None)
    }
}

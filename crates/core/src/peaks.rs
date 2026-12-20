//! Waveform peaks of an uncompressed file, read straight from its bytes: the
//! byte-level part of `waveform.js` (`parseHeader`, `peakOf`, `samplePeaks`).
//!
//! A 1-2 GB WAV cannot be decoded in the browser, but the amplitude at any
//! point is readable from the bytes at that offset, so a handful of windows
//! spread over the data gives the picture. Like the JS, only RIFF/WAVE is read:
//! an AIFF file (FORM/AIFF) is refused with [`PeaksError::NotWave`], so
//! `Waveform.razor` shows the same failure it shows today.

/// Buckets from a downloaded copy: reads cost nothing, so full resolution.
pub const BUCKETS: usize = 400;
/// Bytes sampled per bucket from a downloaded copy.
pub const WINDOW_BYTES: usize = 2048;
/// Buckets over the network, where each read is a Drive round trip.
pub const NET_BUCKETS: usize = 80;
/// Bytes per network read: 80 × 32 KB ≈ 2.5 MB.
pub const NET_WINDOW_BYTES: usize = 32 * 1024;
/// The header is looked for in this many leading bytes (`read(0, 4095)`).
pub const HEADER_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PeaksError {
    #[error("not a RIFF/WAVE file")]
    NotWave,
    #[error("data chunk before fmt")]
    DataBeforeFmt,
    #[error("no data chunk in the first bytes")]
    NoDataChunk,
    /// The fmt chunk is cut off by the end of the header bytes (a `RangeError` in JS).
    #[error("fmt chunk cut off")]
    Truncated,
    #[error("unsupported WAV format {0}")]
    UnsupportedFormat(u16),
}

/// What `parseHeader` finds: the fmt fields and where the samples are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WavHeader {
    /// 1 PCM, 3 IEEE float.
    pub format: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub bits: u16,
    pub data_offset: u64,
    pub data_size: u64,
}

fn fourcc(b: &[u8], at: usize) -> Option<&[u8]> {
    b.get(at..at + 4)
}

fn u16_le(b: &[u8], at: usize) -> Option<u16> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}

fn u32_le(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

impl WavHeader {
    /// Walks the RIFF chunk list of the file's first bytes to locate fmt and data.
    /// Pass at least [`HEADER_BYTES`] when the file has them; more is ignored.
    ///
    /// # Errors
    /// Not RIFF/WAVE, data before fmt, no data chunk in the header bytes.
    pub fn parse(head: &[u8]) -> Result<Self, PeaksError> {
        let head = &head[..head.len().min(HEADER_BYTES)];
        if fourcc(head, 0) != Some(b"RIFF") || fourcc(head, 8) != Some(b"WAVE") {
            return Err(PeaksError::NotWave);
        }

        let len = head.len() as u64;
        let mut offset: u64 = 12;
        let mut fmt: Option<(u16, u16, u32, u16)> = None;
        while offset + 8 <= len {
            // offset + 8 <= len, and len fits in usize.
            let at = usize::try_from(offset).map_err(|_| PeaksError::NoDataChunk)?;
            let id = fourcc(head, at).ok_or(PeaksError::Truncated)?;
            let size = u64::from(u32_le(head, at + 4).ok_or(PeaksError::Truncated)?);
            if id == b"fmt " {
                fmt = Some((
                    u16_le(head, at + 8).ok_or(PeaksError::Truncated)?,
                    u16_le(head, at + 10).ok_or(PeaksError::Truncated)?,
                    u32_le(head, at + 12).ok_or(PeaksError::Truncated)?,
                    u16_le(head, at + 22).ok_or(PeaksError::Truncated)?,
                ));
            } else if id == b"data" {
                let (format, channels, sample_rate, bits) = fmt.ok_or(PeaksError::DataBeforeFmt)?;
                return Ok(Self {
                    format,
                    channels,
                    sample_rate,
                    bits,
                    data_offset: offset + 8,
                    data_size: size,
                });
            }
            offset += 8 + size + size % 2; // chunks are word-aligned
        }
        Err(PeaksError::NoDataChunk)
    }

    /// The byte offset of each bucket's window: `buckets` windows of `window`
    /// bytes spread over the data, each on a frame boundary (or samples shear).
    /// Never more windows than the data has distinct bytes to give.
    ///
    /// # Errors
    /// A format other than PCM (1) or float (3).
    pub fn window_starts(&self, max_buckets: usize, window: usize) -> Result<Vec<u64>, PeaksError> {
        if self.format != 1 && self.format != 3 {
            return Err(PeaksError::UnsupportedFormat(self.format));
        }
        let window = window as u64;
        // JS: (bits / 8) * channels, a fraction for odd bit depths; such a file reads as silence anyway.
        let frame = u64::from(self.bits / 8) * u64::from(self.channels);
        let usable = self.data_size.saturating_sub(window);
        let fit = self.data_size.checked_div(window).unwrap_or(0);
        let buckets = (max_buckets as u64).min(fit).max(1);

        Ok((0..buckets)
            .map(|i| {
                // usable * i fits: usable < 2^32 and i < 2^32.
                let raw = self.data_offset + usable * i / buckets;
                if frame == 0 { raw } else { raw - raw % frame }
            })
            .collect())
    }
}

/// Peak amplitude in one window of samples, 0..1. Reads every `bits / 8` bytes
/// as one sample, whatever the channel; 32-bit is always read as float.
#[must_use]
pub fn peak_of(window: &[u8], bits: u16) -> f64 {
    let step = match bits {
        16 => 2,
        24 => 3,
        32 => 4,
        _ => return 0.0,
    };
    let mut peak: f64 = 0.0;
    for s in window.chunks_exact(step) {
        let v = match bits {
            16 => f64::from(i16::from_le_bytes([s[0], s[1]])) / 32768.0,
            24 => {
                let b = i32::from(s[0]) | (i32::from(s[1]) << 8) | (i32::from(s[2]) << 16);
                f64::from(if b & 0x80_0000 != 0 {
                    b - 0x100_0000
                } else {
                    b
                }) / 8_388_608.0
            }
            _ => f64::from(f32::from_le_bytes([s[0], s[1], s[2], s[3]])),
        };
        let a = v.abs();
        if a > peak {
            peak = a;
        }
    }
    peak.min(1.0)
}

/// Peaks of a whole file in memory, as `computePeaks` makes them from the
/// player's downloaded copy: [`BUCKETS`] and [`WINDOW_BYTES`] by default.
/// A window past the end of the file is cut short there, as `Blob.slice` cuts it.
///
/// # Errors
/// See [`WavHeader::parse`] and [`WavHeader::window_starts`].
pub fn compute(bytes: &[u8], max_buckets: usize, window: usize) -> Result<Vec<f64>, PeaksError> {
    let header = WavHeader::parse(bytes)?;
    let starts = header.window_starts(max_buckets, window)?;
    Ok(starts
        .into_iter()
        .map(|start| {
            let from = usize::try_from(start)
                .unwrap_or(usize::MAX)
                .min(bytes.len());
            let to = from.saturating_add(window).min(bytes.len());
            peak_of(&bytes[from..to], header.bits)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A canonical 44-byte-header PCM WAV around `samples`.
    fn wav(format: u16, channels: u16, bits: u16, samples: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
        b.extend_from_slice(b"WAVE");
        b.extend_from_slice(b"fmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&format.to_le_bytes());
        b.extend_from_slice(&channels.to_le_bytes());
        b.extend_from_slice(&44_100u32.to_le_bytes());
        b.extend_from_slice(&(44_100u32 * u32::from(channels) * u32::from(bits / 8)).to_le_bytes());
        b.extend_from_slice(&(channels * bits / 8).to_le_bytes());
        b.extend_from_slice(&bits.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&(samples.len() as u32).to_le_bytes());
        b.extend_from_slice(samples);
        b
    }

    fn pcm16(values: &[i16]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn header_is_found_through_other_chunks() {
        let mut file = wav(1, 2, 16, &pcm16(&[0; 8]));
        // Put an odd-sized LIST chunk between fmt and data: it is padded to a word.
        let list = [b"LIST".as_slice(), &3u32.to_le_bytes(), b"abc", &[0]].concat();
        file.splice(36..36, list);
        let h = WavHeader::parse(&file).unwrap();
        assert_eq!(
            (h.format, h.channels, h.sample_rate, h.bits),
            (1, 2, 44_100, 16)
        );
        assert_eq!((h.data_offset, h.data_size), (56, 16));
    }

    #[test]
    fn header_errors_match_parse_header() {
        assert_eq!(
            WavHeader::parse(b"FORM\0\0\0\0AIFF"),
            Err(PeaksError::NotWave)
        );
        let mut data_first = wav(1, 1, 16, &[]);
        data_first[12..16].copy_from_slice(b"data");
        assert_eq!(
            WavHeader::parse(&data_first),
            Err(PeaksError::DataBeforeFmt)
        );
        assert_eq!(
            WavHeader::parse(&wav(1, 1, 16, &[])[..36]),
            Err(PeaksError::NoDataChunk)
        );
        let float = WavHeader::parse(&wav(2, 1, 16, &[0; 4])).unwrap();
        assert_eq!(
            float.window_starts(4, 2),
            Err(PeaksError::UnsupportedFormat(2))
        );
    }

    #[test]
    fn peaks_of_16_bit_pcm_per_window() {
        // 16 data bytes, windows of 4: usable 12 bytes, so the windows start 3
        // bytes apart, aligned down to 2-byte frames (44, 46, 50, 52) and overlap.
        let samples = pcm16(&[100, -100, 16384, -8192, -32768, 0, 8192, -8192]);
        let peaks = compute(&wav(1, 1, 16, &samples), 400, 4).unwrap();
        let expected = [100.0 / 32768.0, 0.5, 1.0, 1.0];
        assert_eq!(peaks.len(), expected.len());
        for (p, e) in peaks.iter().zip(expected) {
            assert!((p - e).abs() < 1e-12, "{peaks:?}");
        }
    }

    #[test]
    fn window_starts_stay_on_frames_and_never_outnumber_the_data() {
        let h = WavHeader {
            format: 1,
            channels: 2,
            sample_rate: 44_100,
            bits: 24,
            data_offset: 44,
            data_size: 6000,
        };
        let starts = h.window_starts(400, 2048).unwrap();
        // 6000 / 2048 = 2 windows; usable 3952 spread over them. Aligned to
        // 6-byte frames by absolute offset, as the JS does, so 44 becomes 42.
        assert_eq!(starts, [42, 2016]);
        let tiny = WavHeader { data_size: 10, ..h };
        assert_eq!(tiny.window_starts(400, 2048).unwrap(), [42]);
    }

    #[test]
    fn sample_formats() {
        assert!((peak_of(&[0x00, 0x00, 0x80], 24) - 1.0).abs() < 1e-12);
        assert!((peak_of(&[0xFF, 0xFF, 0x3F], 24) - 0.5).abs() < 1e-6);
        assert!((peak_of(&0.75f32.to_le_bytes(), 32) - 0.75).abs() < 1e-12);
        assert!((peak_of(&4.0f32.to_le_bytes(), 32) - 1.0).abs() < 1e-12);
        assert!(peak_of(&f32::NAN.to_le_bytes(), 32).abs() < 1e-12);
        assert!(peak_of(&[0xFF, 0x7F], 8).abs() < 1e-12);
        // A trailing partial sample is not read.
        assert!((peak_of(&[0x00, 0x40, 0xFF], 16) - 0.5).abs() < 1e-12);
    }

    #[test]
    fn the_last_window_is_cut_at_the_end_of_the_file() {
        // A window larger than the data: one bucket, read up to the last byte.
        let samples = pcm16(&[0, 0, 0, 0, 0, 0, 0, 32767]);
        let peaks = compute(&wav(1, 1, 16, &samples), 2, 1000).unwrap();
        assert_eq!(peaks.len(), 1);
        assert!((peaks[0] - 32767.0 / 32768.0).abs() < 1e-12);
    }
}

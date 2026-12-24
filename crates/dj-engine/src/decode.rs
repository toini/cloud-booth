//! Decoding a file to stereo `f32` frames, with sample-exact seeks.
//!
//! The host provides the bytes as a [`MediaSource`] (anything `Read + Seek`). On the web that is a worker's reader over
//! range requests through the stream proxy; on Android a reader over the cast-ticket stream URL. MP3, FLAC, AAC/M4A,
//! ALAC, WAV and AIFF decode; the formats in the collection (ADR 20261018-47 counts WAV, MP3, FLAC, AIFF and M4A).

use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::well_known::FORMAT_ID_MP3;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase};
use symphonia::default::formats::MpaReader;

pub use symphonia::core::io::MediaSource;

use crate::CHANNELS;
use crate::mp3::{Cbr, Start};

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("the file has no audio track the decoder knows")]
    NoAudioTrack,
    /// What the file was taken for, and the codec's id in it.
    #[error("no decoder for {container} audio (codec {codec})")]
    UnknownCodec {
        container: &'static str,
        codec: String,
    },
    #[error("seek target {0} s is not a time")]
    BadSeek(f64),
    #[error(transparent)]
    Codec(#[from] SymphoniaError),
}

/// A `Read + Seek` with a known length, as a [`MediaSource`]. Knowing the length lets the decoder seek and find
/// trailing metadata.
///
/// The reader's errors decide how a track ends: `UnexpectedEof` means the file ended, and the track ends there. A
/// reader over the network must report a failed or cut-off request as another kind (`ConnectionAborted`, `Other`), so
/// that [`Decoder::next_block`] returns it as an error and the host can reconnect, instead of the track ending early.
pub struct SeekableSource<R> {
    inner: R,
    len: Option<u64>,
}

impl<R: Read + Seek + Send + Sync> SeekableSource<R> {
    pub fn new(inner: R, len: Option<u64>) -> Self {
        Self { inner, len }
    }
}

impl<R: Read> Read for SeekableSource<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<R: Seek> Seek for SeekableSource<R> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(pos)
    }
}

impl<R: Read + Seek + Send + Sync> MediaSource for SeekableSource<R> {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}

/// The host's source, able to say it cannot seek: symphonia then does not guess an MP3's length from a few frames,
/// a guess it would also cut the end off by.
struct Source {
    inner: Box<dyn MediaSource>,
    in_order: Arc<AtomicBool>,
}

impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Seek for Source {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(pos)
    }
}

impl MediaSource for Source {
    fn is_seekable(&self) -> bool {
        !self.in_order.load(Ordering::Relaxed) && self.inner.is_seekable()
    }

    fn byte_len(&self) -> Option<u64> {
        self.inner.byte_len()
    }
}

/// How to find a time in the file.
#[derive(Clone, Copy)]
enum Layout {
    /// An MP3 not looked at yet.
    Unknown,
    /// The container's own way. For an MP3 that reads every frame up to there.
    Container,
    Cbr(Cbr),
}

/// One audio file being decoded.
pub struct Decoder {
    /// `None` after a seek failed on a read: the host opens the file again.
    format: Option<Box<dyn FormatReader>>,
    in_order: Arc<AtomicBool>,
    is_mp3: bool,
    layout: Layout,
    /// Silence the encoder put before the audio.
    delay: u32,
    /// The length in frames, when the container says.
    frames: Option<u64>,
    /// Frames left to the end, where the container's reader does not cut it itself.
    left: Option<u64>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    sample_rate: u32,
    duration: Option<f64>,
    /// Frames still to drop from the next decoded packet, to land exactly on a seek target.
    skip: usize,
    /// When the last decoded packet starts, in seconds.
    packet_at: Option<f64>,
    /// Seconds before the reader's own zero: after a jump it counts from where it was opened.
    origin: f64,
    scratch: Vec<f32>,
}

impl Decoder {
    /// Opens `source`. `extension` (`"mp3"`, `"flac"`, ...) is a hint for the probe; the content decides.
    pub fn open(
        source: Box<dyn MediaSource>,
        extension: Option<&str>,
    ) -> Result<Self, DecodeError> {
        let in_order = Arc::new(AtomicBool::new(false));
        let source = Source {
            inner: source,
            in_order: Arc::clone(&in_order),
        };
        let mss = MediaSourceStream::new(Box::new(source), Default::default());
        let format = probe(mss, extension)?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or(DecodeError::NoAudioTrack)?;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or(DecodeError::NoAudioTrack)?;
        let sample_rate = params.sample_rate.ok_or(DecodeError::NoAudioTrack)?;
        let codecs = symphonia::default::get_codecs();
        if codecs.get_audio_decoder(params.codec).is_none() {
            return Err(DecodeError::UnknownCodec {
                container: format.format_info().long_name,
                codec: params.codec.to_string(),
            });
        }
        let decoder = codecs.make_audio_decoder(params, &AudioDecoderOptions::default())?;
        let duration = track.num_frames.map(|n| n as f64 / f64::from(sample_rate));
        let track_id = track.id;
        let time_base = track.time_base;
        let (delay, frames) = (track.delay.unwrap_or(0), track.num_frames);
        let is_mp3 = format.format_info().format == FORMAT_ID_MP3;
        let layout = if is_mp3 {
            Layout::Unknown
        } else {
            Layout::Container
        };
        Ok(Self {
            format: Some(format),
            in_order,
            is_mp3,
            layout,
            delay,
            frames,
            left: None,
            decoder,
            track_id,
            time_base,
            sample_rate,
            duration,
            skip: 0,
            packet_at: None,
            origin: 0.0,
            scratch: Vec::new(),
        })
    }

    /// The file's own sample rate. The engine resamples to the output rate.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// The length in seconds, when the container says.
    #[must_use]
    pub fn duration(&self) -> Option<f64> {
        self.duration
    }

    /// When the packet behind the last [`Self::next_block`] starts, in seconds, as the file numbers it.
    #[must_use]
    pub fn packet_at(&self) -> Option<f64> {
        self.packet_at
    }

    /// Moves to `seconds`, exactly: the next frame [`Self::next_block`] returns is the one at that time.
    ///
    /// Reads little, except in an MP3 with a variable bit rate: nothing in it says where a time is, so everything up
    /// to there is read.
    pub fn seek(&mut self, seconds: f64) -> Result<(), DecodeError> {
        if !seconds.is_finite() {
            return Err(DecodeError::BadSeek(seconds));
        }
        let mut from = seconds.max(0.0);
        if !matches!(self.layout, Layout::Container) && self.jump(seconds)? {
            return Ok(());
        }
        if self.is_mp3 {
            // An MP3 frame needs the ones before it to come out right; symphonia's own allowance leaves out some.
            from = (from - 0.2).max(0.0);
        }
        let time = Time::try_from_secs_f64(from).ok_or(DecodeError::BadSeek(seconds))?;
        let seeked = self.format.as_mut().ok_or_else(closed)?.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time,
                track_id: Some(self.track_id),
            },
        )?;
        self.decoder.reset();
        // Counted in frames from the requested time, not from the container's `required_ts`: that one is rounded down
        // and can land a frame early.
        let rate = f64::from(self.sample_rate);
        let target = (seconds.max(0.0) * rate).round();
        // An MP3's first frame starts before zero, with the encoder's delay, which the decoder leaves out.
        let landed = (self.seconds_of(seeked.actual_ts.get()) * rate)
            .round()
            .max(0.0);
        self.skip = (target - landed).max(0.0) as usize;
        Ok(())
    }

    /// Seeks in a constant bit rate MP3 by working out where the time is. `false` when the file is not one.
    fn jump(&mut self, seconds: f64) -> Result<bool, DecodeError> {
        let target = (seconds.max(0.0) * f64::from(self.sample_rate)).round() as u64;
        let sample = target + u64::from(self.delay);
        let mut mss = self.format.take().ok_or_else(closed)?.into_inner();
        if let Layout::Unknown = self.layout {
            self.layout = Cbr::find(&mut mss)
                .map_err(SymphoniaError::IoError)?
                .map_or(Layout::Container, Layout::Cbr);
        }
        if let Layout::Cbr(cbr) = self.layout
            && let Some(Start {
                byte,
                samples_before,
            }) = cbr
                .locate(&mut mss, sample)
                .map_err(SymphoniaError::IoError)?
        {
            mss.seek(SeekFrom::Start(byte))
                .map_err(SymphoniaError::IoError)?;
            self.in_order.store(true, Ordering::Relaxed);
            let format = MpaReader::try_new(mss, FormatOptions::default());
            self.in_order.store(false, Ordering::Relaxed);
            self.format = Some(Box::new(format?));
            self.decoder.reset();
            self.skip = (sample - samples_before) as usize;
            self.origin =
                (samples_before as f64 - f64::from(self.delay)) / f64::from(self.sample_rate);
            self.left = self
                .frames
                .filter(|_| cbr.tagged)
                .map(|all| all.saturating_sub(target));
            return Ok(true);
        }
        // Past the end, or not at a constant bit rate after all: from the start, the container's way.
        mss.seek(SeekFrom::Start(0))
            .map_err(SymphoniaError::IoError)?;
        self.format = Some(probe(mss, Some("mp3"))?);
        self.left = None;
        self.origin = 0.0;
        Ok(false)
    }

    /// Moves to about `seconds`, reading as little as the container allows. For sampling a picture of the audio,
    /// not for playing: a file with no seek table (an MP3) lands where its average bit rate says.
    pub fn seek_near(&mut self, seconds: f64) -> Result<(), DecodeError> {
        if matches!(self.layout, Layout::Cbr(_)) {
            // The container's reader may start mid-file after a jump, and the exact seek is as cheap here.
            return self.seek(seconds);
        }
        let time =
            Time::try_from_secs_f64(seconds.max(0.0)).ok_or(DecodeError::BadSeek(seconds))?;
        self.format.as_mut().ok_or_else(closed)?.seek(
            SeekMode::Coarse,
            SeekTo::Time {
                time,
                track_id: Some(self.track_id),
            },
        )?;
        self.decoder.reset();
        self.skip = 0;
        self.left = None;
        Ok(())
    }

    /// Appends the next decoded frames to `out` as stereo. Returns `false` at the end of the file.
    pub fn next_block(&mut self, out: &mut Vec<f32>) -> Result<bool, DecodeError> {
        loop {
            if self.left == Some(0) {
                return Ok(false);
            }
            let packet = match self.format.as_mut().ok_or_else(closed)?.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) | Err(SymphoniaError::ResetRequired) => return Ok(false),
                Err(SymphoniaError::IoError(e))
                    if e.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(false);
                }
                Err(e) => return Err(e.into()),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            let buf = match self.decoder.decode(&packet) {
                Ok(buf) => buf,
                // A corrupt packet is skipped, the way a player would.
                Err(SymphoniaError::DecodeError(_)) => {
                    // On the way to a jump's target it still takes its time.
                    if matches!(self.layout, Layout::Cbr(_)) {
                        self.skip = self.skip.saturating_sub(packet.dur.get() as usize);
                    }
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let channels = buf.spec().channels().count().max(1);
            self.scratch.clear();
            buf.copy_to_vec_interleaved(&mut self.scratch);
            let frames = self.scratch.len() / channels;
            let skip = self.skip.min(frames);
            self.skip -= skip;
            let mut take = frames - skip;
            if let Some(left) = self.left.as_mut() {
                take = take.min(usize::try_from(*left).unwrap_or(usize::MAX));
                *left -= take as u64;
            }
            out.reserve(take * CHANNELS);
            for frame in self.scratch.chunks_exact(channels).skip(skip).take(take) {
                let l = frame[0];
                let r = if channels > 1 { frame[1] } else { l };
                out.push(l);
                out.push(r);
            }
            if frames > skip {
                self.packet_at = Some(self.origin + self.seconds_of(packet.pts.get()));
                return Ok(true);
            }
        }
    }

    fn seconds_of(&self, ts: i64) -> f64 {
        match self.time_base {
            Some(tb) => tb
                .calc_time_saturating(symphonia::core::units::Timestamp::new(ts))
                .as_secs_f64(),
            None => ts as f64 / f64::from(self.sample_rate),
        }
    }
}

fn probe(
    mss: MediaSourceStream<'static>,
    extension: Option<&str>,
) -> Result<Box<dyn FormatReader>, DecodeError> {
    let mut hint = Hint::new();
    if let Some(ext) = extension {
        hint.with_extension(ext);
    }
    Ok(symphonia::default::get_probe().probe(
        &hint,
        mss,
        FormatOptions::default(),
        MetadataOptions::default(),
    )?)
}

fn closed() -> DecodeError {
    let error = std::io::Error::new(ErrorKind::NotConnected, "a read failed during a seek");
    SymphoniaError::IoError(error).into()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    /// A 16-bit PCM WAV file of `frames` frames, `channels` channels, whose samples count up so a test can tell
    /// exactly which frame it got.
    pub(crate) fn counting_wav(frames: u32, channels: u16, rate: u32) -> Vec<u8> {
        let data_len = frames * u32::from(channels) * 2;
        let mut w = Vec::new();
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + data_len).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&channels.to_le_bytes());
        w.extend_from_slice(&rate.to_le_bytes());
        w.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
        w.extend_from_slice(&(channels * 2).to_le_bytes());
        w.extend_from_slice(&16u16.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..frames {
            for c in 0..channels {
                let v = (i % 16_000) as i16 * if c == 0 { 1 } else { -1 };
                w.extend_from_slice(&v.to_le_bytes());
            }
        }
        w
    }

    fn open(bytes: Vec<u8>) -> Decoder {
        let len = bytes.len() as u64;
        Decoder::open(
            Box::new(SeekableSource::new(Cursor::new(bytes), Some(len))),
            Some("wav"),
        )
        .unwrap()
    }

    fn decode_all(d: &mut Decoder) -> Vec<f32> {
        let mut out = Vec::new();
        while d.next_block(&mut out).unwrap() {}
        out
    }

    fn frame_number(sample: f32) -> i32 {
        (sample * 32768.0).round() as i32
    }

    #[test]
    fn decodes_every_frame_as_stereo() {
        let mut d = open(counting_wav(10_000, 2, 44_100));
        assert_eq!(d.sample_rate(), 44_100);
        assert!((d.duration().unwrap() - 10_000.0 / 44_100.0).abs() < 1e-9);
        let pcm = decode_all(&mut d);
        assert_eq!(pcm.len(), 20_000);
        assert_eq!(frame_number(pcm[2 * 1234]), 1234);
        assert_eq!(frame_number(pcm[2 * 1234 + 1]), -1234);
    }

    #[test]
    fn mono_plays_on_both_channels() {
        let mut d = open(counting_wav(1_000, 1, 48_000));
        let pcm = decode_all(&mut d);
        assert_eq!(pcm.len(), 2_000);
        assert_eq!(pcm[2 * 500], pcm[2 * 500 + 1]);
    }

    #[test]
    fn seeks_to_the_exact_frame() {
        let mut d = open(counting_wav(44_100, 2, 44_100));
        for target in [0usize, 1, 4_410, 12_345, 44_000] {
            d.seek(target as f64 / 44_100.0).unwrap();
            let mut out = Vec::new();
            assert!(d.next_block(&mut out).unwrap());
            assert_eq!(
                frame_number(out[0]),
                (target % 16_000) as i32,
                "seek to frame {target}"
            );
        }
    }

    /// Fails every read after the first `ok` bytes, the way a dropped connection would.
    struct Flaky {
        inner: Cursor<Vec<u8>>,
        ok: u64,
    }

    impl std::io::Read for Flaky {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.inner.position() >= self.ok {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionAborted,
                    "dropped",
                ));
            }
            self.inner.read(buf)
        }
    }

    impl std::io::Seek for Flaky {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    #[test]
    fn a_dropped_connection_is_an_error_not_the_end() {
        let bytes = counting_wav(44_100, 2, 44_100);
        let len = bytes.len() as u64;
        let flaky = Flaky {
            inner: Cursor::new(bytes),
            ok: 40_000,
        };
        let mut d =
            Decoder::open(Box::new(SeekableSource::new(flaky, Some(len))), Some("wav")).unwrap();
        let mut out = Vec::new();
        let result = loop {
            match d.next_block(&mut out) {
                Ok(true) => {}
                other => break other,
            }
        };
        assert!(result.is_err(), "{result:?}");
    }

    #[test]
    fn rejects_what_is_not_audio() {
        let bytes = b"this is not a media file at all, just text".to_vec();
        let len = bytes.len() as u64;
        assert!(
            Decoder::open(
                Box::new(SeekableSource::new(Cursor::new(bytes), Some(len))),
                None
            )
            .is_err()
        );
    }
}

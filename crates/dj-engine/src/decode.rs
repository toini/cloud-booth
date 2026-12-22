//! Decoding a file to stereo `f32` frames, with sample-exact seeks.
//!
//! The host provides the bytes as a [`MediaSource`] (anything `Read + Seek`). On the web that is a worker's reader over
//! range requests through the stream proxy; on Android a reader over the cast-ticket stream URL. MP3, FLAC, AAC/M4A,
//! ALAC, WAV and AIFF decode; the formats in the collection (ADR 20261018-47 counts WAV, MP3, FLAC, AIFF and M4A).

use std::io::{Read, Seek, SeekFrom};

use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase};

pub use symphonia::core::io::MediaSource;

use crate::CHANNELS;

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

/// One audio file being decoded.
pub struct Decoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    sample_rate: u32,
    duration: Option<f64>,
    /// Frames still to drop from the next decoded packet, to land exactly on a seek target.
    skip: usize,
    /// When the last decoded packet starts, in seconds.
    packet_at: Option<f64>,
    scratch: Vec<f32>,
}

impl Decoder {
    /// Opens `source`. `extension` (`"mp3"`, `"flac"`, ...) is a hint for the probe; the content decides.
    pub fn open(
        source: Box<dyn MediaSource>,
        extension: Option<&str>,
    ) -> Result<Self, DecodeError> {
        let mss = MediaSourceStream::new(source, Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = extension {
            hint.with_extension(ext);
        }
        let format = symphonia::default::get_probe().probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )?;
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
        Ok(Self {
            format,
            decoder,
            track_id,
            time_base,
            sample_rate,
            duration,
            skip: 0,
            packet_at: None,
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
    pub fn seek(&mut self, seconds: f64) -> Result<(), DecodeError> {
        let time =
            Time::try_from_secs_f64(seconds.max(0.0)).ok_or(DecodeError::BadSeek(seconds))?;
        let seeked = self.format.seek(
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
        let landed = (self.seconds_of(seeked.actual_ts.get()) * rate).round();
        self.skip = (target - landed).max(0.0) as usize;
        Ok(())
    }

    /// Moves to about `seconds`, reading as little as the container allows. For sampling a picture of the audio,
    /// not for playing: a file with no seek table (an MP3) lands where its average bit rate says.
    pub fn seek_near(&mut self, seconds: f64) -> Result<(), DecodeError> {
        let time =
            Time::try_from_secs_f64(seconds.max(0.0)).ok_or(DecodeError::BadSeek(seconds))?;
        self.format.seek(
            SeekMode::Coarse,
            SeekTo::Time {
                time,
                track_id: Some(self.track_id),
            },
        )?;
        self.decoder.reset();
        self.skip = 0;
        Ok(())
    }

    /// Appends the next decoded frames to `out` as stereo. Returns `false` at the end of the file.
    pub fn next_block(&mut self, out: &mut Vec<f32>) -> Result<bool, DecodeError> {
        loop {
            let packet = match self.format.next_packet() {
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
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(e) => return Err(e.into()),
            };
            let channels = buf.spec().channels().count().max(1);
            self.scratch.clear();
            buf.copy_to_vec_interleaved(&mut self.scratch);
            let frames = self.scratch.len() / channels;
            let skip = self.skip.min(frames);
            self.skip -= skip;
            out.reserve((frames - skip) * CHANNELS);
            for frame in self.scratch.chunks_exact(channels).skip(skip) {
                let l = frame[0];
                let r = if channels > 1 { frame[1] } else { l };
                out.push(l);
                out.push(r);
            }
            if frames > skip {
                self.packet_at = Some(self.seconds_of(packet.pts.get()));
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

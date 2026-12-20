# Decoder fixtures

One second of 16-bit stereo at 44.1 kHz: silence with an 8-frame click at frames 10 000 and 30 000. The WAV was written by a
script; the files here are ffmpeg encodings of it:

```sh
ffmpeg -i clicks.wav -c:a flac clicks.flac
ffmpeg -i clicks.wav -c:a pcm_s16be clicks.aiff
ffmpeg -i clicks.wav -c:a alac clicks-alac.m4a
ffmpeg -i clicks.wav -c:a libmp3lame -b:a 192k clicks.mp3
ffmpeg -i clicks.wav -c:a aac -b:a 192k clicks.m4a
```

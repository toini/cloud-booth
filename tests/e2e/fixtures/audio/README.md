# Generated audio

Two sine tones, a second each, so that every second is audible. No recording of anyone's.
`fake-drive.mjs` serves them for the fixture collection's compressed files.

```sh
SRC="aevalsrc='0.2*sin(2*PI*t*(330+165*mod(floor(t)\,2)))':s=48000"
# Constant bitrate, no bit reservoir, no Xing header: repeated end to end it is one long valid MP3. At 48 kHz every frame
# is 192 bytes; at 44.1 kHz they are padded, and copies end to end drift from where the bit rate puts a frame.
ffmpeg -f lavfi -i "$SRC:d=10" -ac 1 -c:a libmp3lame -b:a 64k -reservoir 0 -write_xing 0 -id3v2_version 0 -map_metadata -1 -fflags +bitexact tone.mp3
ffmpeg -f lavfi -i "${SRC/48000/16000}:d=40" -ac 1 -sample_fmt s16 -c:a flac -compression_level 8 -map_metadata -1 -fflags +bitexact tone.flac
```

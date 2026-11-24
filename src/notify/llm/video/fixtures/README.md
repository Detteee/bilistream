The synthetic `colors.mp4` fixture contains six one-second scenes at10fps:
red, green, blue, yellow, magenta and cyan. Each source frame is160×90 pixels.
It has no audio or subtitle track and includes no external media references.

The fixture was generated locally using FFmpeg `-f rawvideo -pixel_format rgb24
-video_size 160x90 -framerate 10 -i pipe:0 -c:v mpeg4 -threads 1 -q:v 2
-movflags +faststart`. The input repeats each RGB color for ten complete frames.
Runtime tests use the existing ffmpeg/ffprobe dependencies; no fixture generator
or codec package is added to the application.

Tests decode the resulting contact sheet and inspect scene colors, verify the
requested sampling interval, and send the actual encoded JPEG through a
loopback model endpoint. This establishes extraction and transport behavior,
not live-model answer quality.

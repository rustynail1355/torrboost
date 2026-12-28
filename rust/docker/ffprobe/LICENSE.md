# ffprobe in this image

`/usr/bin/ffprobe` is a separate program from FFmpeg 8.1.3, built without GPL or nonfree parts.
License: GNU LGPL 2.1 or later, full text in `COPYING.LGPLv2.1` next to this file, details in `FFmpeg-LICENSE.md`.
Copyright (c) 2000-2026 the FFmpeg developers. FFmpeg is a trademark of Fabrice Bellard.
This software is based in part on the work of the Independent JPEG Group.

- Source, unmodified: https://ffmpeg.org/releases/ffmpeg-8.1.3.tar.xz
  sha256 `7138d28c96d9d3e3af4ee3d8cad72741f8ffb40da90c1112235dea3ecd3178a3`
- Build scripts: `rust/docker/ffprobe` in the source code of this server; `ffprobe -buildconf` prints the options.
- Linked in: zlib (`zlib-LICENSE`) and musl (`musl-COPYRIGHT`).

Это отдельная программа из FFmpeg 8.1.3, собранная без частей под GPL. Лицензия — GNU LGPL 2.1 или новее,
исходники и способ сборки — по ссылкам выше. Её можно заменить своей: положите другую программу в `/usr/bin/ffprobe`.

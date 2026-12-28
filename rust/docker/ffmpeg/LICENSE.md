# ffmpeg in this image

`/usr/bin/ffmpeg` is a separate program from FFmpeg 8.1.3, built with the x264 library.
License of the program as a whole: GNU GPL 2 or later, full text in `COPYING.GPLv2` next to this file. Most of FFmpeg itself is
under GNU LGPL 2.1 or later, details in `FFmpeg-LICENSE.md`.
Copyright (c) 2000-2026 the FFmpeg developers. FFmpeg is a trademark of Fabrice Bellard.
x264: Copyright (c) 2003-2023 the x264 project, authors in `x264-AUTHORS`, license in `x264-COPYING`.
This software is based in part on the work of the Independent JPEG Group.

- FFmpeg source, unmodified: https://ffmpeg.org/releases/ffmpeg-8.1.3.tar.xz
  sha256 `7138d28c96d9d3e3af4ee3d8cad72741f8ffb40da90c1112235dea3ecd3178a3`
- x264 source, unmodified, commit 31e19f9: https://snapshot.debian.org/package/x264/2%3A0.164.3108%2Bgit31e19f9-2/
  file `x264_0.164.3108+git31e19f9.orig.tar.gz`, sha256 `41606cb8e788a7f8c4514290646d4ba5c7bc68d9e1ccd1a73f446a90546913eb`
- Build scripts: `rust/docker/ffmpeg` and `rust/docker/ffprobe` in the source code of this server; `ffmpeg -buildconf` prints the options.
- Linked in: zlib (`zlib-LICENSE`) and musl (`musl-COPYRIGHT`).

Это отдельная программа из FFmpeg 8.1.3, собранная с библиотекой x264. Лицензия всей программы — GNU GPL 2 или новее,
исходники и способ сборки — по ссылкам выше. Её можно заменить своей, собранной без внешних библиотек: положите её в `/usr/bin/ffmpeg`.
Кодирование в H.264 в некоторых странах защищено патентами, лицензия GPL прав на них не даёт.

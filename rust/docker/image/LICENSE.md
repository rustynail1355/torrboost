# Licenses in this image

| Program | License | Texts |
|---|---|---|
| `/usr/bin/torrserver` | GNU GPL 3.0 | `torrserver/LICENSE`, libraries inside it — `torrserver/THIRD-PARTY.txt` |
| `/usr/bin/ffprobe` | GNU LGPL 2.1 or later | `ffprobe/` |
| `/usr/bin/ffmpeg` | GNU GPL 2 or later | `ffmpeg/` |
| BusyBox 1.37.0 (`/bin`), from the official `busybox:1.37-musl` image | GNU GPL 2 only | `ffmpeg/COPYING.GPLv2`; patches and build settings — `rust/docker/busybox` in the source code of the server |
| `/bin/getconf`, from the same image | BSD 2-Clause | top of `busybox/getconf.c` |

Source code of all of them: the address, version and commit are in `torrserver/SOURCE.txt`; the archives are attached to the release with that version, and for images from ghcr.io also in the tag `<version>-source` of the same image.

Исходники всех программ: адрес, номер и коммит — в `torrserver/SOURCE.txt`, архивы приложены к выпуску с этим номером, а для образов с ghcr.io лежат и в метке `<номер>-source` того же образа.

#!/bin/sh
# Маленький ffprobe: одна программа без библиотек рядом. Внутри контейнера: build.sh <amd64|arm64>…
# Есть все форматы, кодеки и разборщики самого FFmpeg, нет кодирования, фильтров и внешних библиотек. Отличие от
# TorrServer: не разбирает списки DASH (.mpd, нужна libxml2) и дорожки mkv, сжатые bzip2. Сетевых форматов (rtp, sdp) нет нарочно.
# --enable-small не ставить: он выбрасывает полные названия кодеков, и ответы /ffp перестают совпадать с TorrServer.
# Ассемблера нет: ffprobe разбирает несколько кадров, а места он занимает много.
# swresample нужен декодеру Opus, bsfs — чтобы достать заголовок кодека из ts, avi и m2ts: без них в ответах нет полей.
set -eu
mkdir -p /src/out/ffprobe
lic=/src/out/ffprobe/licenses; mkdir "$lic"
cp /ff/ffmpeg-8.1.3/COPYING.LGPLv2.1 /src/docker/ffprobe/LICENSE.md "$lic/"
cp /ff/ffmpeg-8.1.3/LICENSE.md "$lic/FFmpeg-LICENSE.md"
cp /ff/z/LICENSE "$lic/zlib-LICENSE"
cp "$(python3 -c 'import os, ziglang; print(os.path.dirname(ziglang.__file__))')/lib/libc/musl/COPYRIGHT" "$lic/musl-COPYRIGHT"
for arch; do
  case $arch in amd64) cpu=x86_64 ;; arm64) cpu=aarch64 ;; *) echo "не знаю процессора $arch" >&2; exit 1 ;; esac
  w=/tmp/ff-$arch; mkdir -p "$w/bin" "$w/z" "$w/ff"
  export ZIG_GLOBAL_CACHE_DIR=/tmp/zig ZIG_LOCAL_CACHE_DIR=/tmp/zig
  printf '#!/bin/sh\nexec python3 -m ziglang cc -target %s-linux-musl "$@"\n' $cpu >"$w/bin/cc"
  for t in ar ranlib; do printf '#!/bin/sh\nexec python3 -m ziglang %s "$@"\n' $t >"$w/bin/$t"; done
  chmod +x "$w"/bin/*
  cd "$w/z"
  "$w/bin/cc" -Os -DHAVE_UNISTD_H -DHAVE_STDARG_H -c /ff/z/adler32.c /ff/z/crc32.c /ff/z/deflate.c /ff/z/inf*.c /ff/z/trees.c /ff/z/zutil.c /ff/z/compress.c /ff/z/uncompr.c
  "$w/bin/ar" rcs libz.a ./*.o
  cd "$w/ff"
  /ff/ffmpeg-8.1.3/configure --cc="$w/bin/cc" --ar="$w/bin/ar" --ranlib="$w/bin/ranlib" --enable-cross-compile --target-os=linux --arch=$cpu \
    --disable-autodetect --enable-zlib --enable-iconv --disable-everything --enable-demuxers --disable-demuxer=rtp,rtsp,sap,sdp --enable-parsers --enable-decoders --enable-bsfs --enable-protocol=http,tcp,file \
    --disable-programs --enable-ffprobe --disable-doc --disable-debug --disable-stripping --disable-asm --optflags=-Os \
    --disable-avdevice --disable-avfilter --disable-swscale \
    --extra-cflags="-I/ff/z -fstack-protector-strong -ffunction-sections -fdata-sections" --extra-ldflags="-L$w/z -Wl,--gc-sections -s" --extra-ldexeflags=-static \
    >"$w/log" 2>&1 || { tail -n 20 "$w/log" ffbuild/config.log; exit 1; }
  make -j"${JOBS:-6}" ffprobe >"$w/log" 2>&1 || { grep -i -m 20 error "$w/log"; exit 1; }
  cp ffprobe "/src/out/ffprobe/ffprobe-linux-$arch"
  echo "ffprobe $arch: $(stat -c %s ffprobe) байт"
done

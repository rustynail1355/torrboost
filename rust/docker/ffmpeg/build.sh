#!/bin/sh
# Маленький ffmpeg для модуля transcode: одна программа без библиотек рядом. Внутри контейнера: build.sh <amd64|arm64>…
# Есть только то, чем пользуется модуль: чтение mkv, mp4, avi, ts и озвучек отдельными файлами, перевод в H.264, AAC и WebVTT. Лицензия — GPL из-за libx264.
# Нет: AV1 (нужна ещё одна библиотека, dav1d) и видеокарт (их драйверы не подключить к программе без библиотек).
# HDR переводит сам scale, он умеет это с восьмой версии. Ассемблер обязателен: без него видео переводится в разы медленнее.
# С ним -Os не медленнее -O2, а программа меньше на 2 МБ (замер 26.12.2026: H.264, HEVC, HDR, DTS, AC3). HDR через scale втрое дороже, чем через
# библиотеку zimg обычных сборок: 1080p занимает около восьми ядер, 4K не успеть.
# Потокам нужно 2 МБ стека: обычные 128 КБ у musl кодекам малы.
set -eu
mkdir -p /src/out/ffmpeg
lic=/src/out/ffmpeg/licenses; mkdir "$lic"
cp /ff/ffmpeg-8.1.3/COPYING.GPLv2 /src/docker/ffmpeg/LICENSE.md "$lic/"
cp /ff/ffmpeg-8.1.3/LICENSE.md "$lic/FFmpeg-LICENSE.md"
cp /ff/x264/COPYING "$lic/x264-COPYING"
cp /ff/x264/AUTHORS "$lic/x264-AUTHORS"
cp /ff/z/LICENSE "$lic/zlib-LICENSE"
cp "$(python3 -c 'import os, ziglang; print(os.path.dirname(ziglang.__file__))')/lib/libc/musl/COPYRIGHT" "$lic/musl-COPYRIGHT"
safe="-fstack-protector-strong -ffunction-sections -fdata-sections"
for arch; do
  case $arch in amd64) cpu=x86_64 ;; arm64) cpu=aarch64 ;; *) echo "не знаю процессора $arch" >&2; exit 1 ;; esac
  w=/tmp/fm-$arch; mkdir -p "$w/bin" "$w/z" "$w/x" "$w/ff"
  export ZIG_GLOBAL_CACHE_DIR=/tmp/zig ZIG_LOCAL_CACHE_DIR=/tmp/zig
  printf '#!/bin/sh\nexec python3 -m ziglang cc -target %s-linux-musl "$@"\n' $cpu >"$w/bin/cc"
  for t in ar ranlib; do printf '#!/bin/sh\nexec python3 -m ziglang %s "$@"\n' $t >"$w/bin/$t"; done
  chmod +x "$w"/bin/*
  cd "$w/z"
  "$w/bin/cc" -O2 -DHAVE_UNISTD_H -DHAVE_STDARG_H -c /ff/z/adler32.c /ff/z/crc32.c /ff/z/deflate.c /ff/z/inf*.c /ff/z/trees.c /ff/z/zutil.c /ff/z/compress.c /ff/z/uncompr.c
  "$w/bin/ar" rcs libz.a ./*.o
  cd "$w/x"
  as=nasm; [ $arch = amd64 ] || as="$w/bin/cc"
  CC="$w/bin/cc" AS=$as AR="$w/bin/ar" RANLIB="$w/bin/ranlib" STRIP=: /ff/x264/configure --host=$cpu-linux-musl --prefix="$w/x" \
    --enable-static --enable-pic --disable-cli --disable-opencl --bit-depth=8 --chroma-format=420 --extra-cflags="$safe" >"$w/log" 2>&1 \
    || { tail -n 20 "$w/log" config.log; exit 1; }
  make -j"${JOBS:-6}" install-lib-static >"$w/log" 2>&1 || { grep -i -m 20 error "$w/log"; exit 1; }
  cd "$w/ff"
  export PKG_CONFIG_LIBDIR="$w/x/lib/pkgconfig"
  /ff/ffmpeg-8.1.3/configure --cc="$w/bin/cc" --ar="$w/bin/ar" --ranlib="$w/bin/ranlib" --enable-cross-compile --target-os=linux --arch=$cpu \
    --disable-autodetect --enable-zlib --enable-iconv --enable-gpl --enable-libx264 --pkg-config=pkg-config --pkg-config-flags=--static --disable-everything \
    --enable-demuxer=matroska,avi,mov,mpegts,aac,ac3,eac3,dts,flac,mp3,ogg,truehd,wav --enable-muxer=mp4,webvtt,null --enable-protocol=http,tcp,pipe --enable-parsers --enable-bsfs \
    --enable-encoder=libx264,aac,webvtt --enable-indev=lavfi \
    --enable-decoder=wrapped_avframe,h264,hevc,vp8,vp9,mpeg4,msmpeg4v1,msmpeg4v2,msmpeg4v3,h263,mjpeg,png,mpeg1video,mpeg2video,wmv1,wmv2,wmv3,vc1,theora \
    --enable-decoder=aac,aac_latm,ac3,eac3,dca,truehd,mlp,flac,opus,vorbis,mp1,mp2,mp3,alac,wmav1,wmav2,wmapro,pcm_u8,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_f32le,pcm_alaw,pcm_mulaw,pcm_bluray,pcm_dvd,tta,wavpack,adpcm_ms,adpcm_ima_wav \
    --enable-decoder=subrip,srt,ass,ssa,movtext,text,webvtt \
    --enable-filter=scale,crop,format,null,aresample,aformat,anull,color \
    --disable-programs --enable-ffmpeg --disable-doc --disable-debug --disable-stripping --optflags=-Os \
    --extra-cflags="-I/ff/z -I$w/x/include $safe" --extra-ldflags="-L$w/z -L$w/x/lib -Wl,--gc-sections -Wl,-z,stack-size=2097152 -s" --extra-ldexeflags=-static \
    >"$w/log" 2>&1 || { tail -n 20 "$w/log" ffbuild/config.log; exit 1; }
  make -j"${JOBS:-6}" ffmpeg >"$w/log" 2>&1 || { grep -i -m 20 error "$w/log"; tail -n 5 "$w/log"; exit 1; }
  # Нерабочая программа не должна попасть в кэш: переводим секунду картинки.
  run=; [ $arch = amd64 ] || run=qemu-aarch64-static
  $run ./ffmpeg -v error -f lavfi -i color=red:s=320x180:d=1 -vf format=yuv420p -c:v libx264 -preset veryfast -f mp4 -movflags frag_keyframe+empty_moov pipe:1 >"$w/try.mp4"
  [ "$(stat -c %s "$w/try.mp4")" -gt 1000 ] || { echo "ffmpeg $arch не переводит видео" >&2; exit 1; }
  cp ffmpeg "/src/out/ffmpeg/ffmpeg-linux-$arch"
  echo "ffmpeg $arch: $(stat -c %s ffmpeg) байт"
done

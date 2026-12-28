# Исходники ffmpeg для образа сервера: к исходникам FFmpeg и zlib из docker/ffprobe добавлена libx264.
# Сама сборка — build.sh рядом, запускает её ./build.sh ffmpeg.
# libx264 — неизменённый архив авторов, commit 31e19f9, как его хранит Debian: своих выпусков у x264 нет. Берём из архива
# снимков, там версии не пропадают. Новая версия: адрес и сумма здесь, номер — в LICENSE.md.
ARG BASE
FROM $BASE
RUN mkdir /ff/x264 && cd /ff/x264 && for i in 1 2 3 4 5; do curl -sSfL -m 120 -o x.tgz https://snapshot.debian.org/archive/debian/20240801T000000Z/pool/main/x/x264/x264_0.164.3108%2Bgit31e19f9.orig.tar.gz && break; sleep 3; done \
 && echo "41606cb8e788a7f8c4514290646d4ba5c7bc68d9e1ccd1a73f446a90546913eb  x.tgz" | sha256sum -c \
 && tar xf x.tgz --strip-components=1 && rm x.tgz && chmod -R a+rX /ff

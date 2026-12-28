# Исходники ffprobe для образа сервера. Сама сборка — build.sh рядом, запускает её ./build.sh ffprobe.
# FFmpeg — с ffmpeg.org: сумма проверяется здесь, подпись авторов проверена при выборе версии.
# zlib — из исходников Debian, той же системы, что в образе сборки; подпись проверяет apt.
# Новая версия: номер и сумма здесь, номер — в build.sh, LICENSE.md, CHANGELOG.md и README образа. Сверка с TorrServer — tests/ffprobe.py.
ARG BASE=torrserver-boost-build
FROM $BASE
# Сайт отдаёт медленно и обрывает связь: докачиваем с места обрыва.
RUN mkdir /ff && cd /ff && for i in 1 2 3 4 5 6 7 8 9; do curl -sSf -C - -m 300 -o ff.tar.xz https://ffmpeg.org/releases/ffmpeg-8.1.3.tar.xz && break; sleep 3; done \
 && echo "7138d28c96d9d3e3af4ee3d8cad72741f8ffb40da90c1112235dea3ecd3178a3  ff.tar.xz" | sha256sum -c && tar xf ff.tar.xz && rm ff.tar.xz
RUN sed -i 's/^Types: deb$/Types: deb deb-src/' /etc/apt/sources.list.d/debian.sources && apt-get update -qq \
 && mkdir /ff/z && cd /ff/z && apt-get source -qq --download-only zlib && tar xf zlib_*.orig.tar.* --strip-components=1 \
 && rm -rf zlib_* /var/lib/apt/lists/* && chmod -R a+rX /ff

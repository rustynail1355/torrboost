# Образы сервера: полный (часть full, ./build.sh docker) и TorrBoost Mini (часть mini, ./build.sh mini). Программы под оба процессора сборка кладёт в out/.
# Основа — busybox: программе система не нужна (сертификаты внутри неё), а /bin/sh, date и wget
# нужны скрипту запуска, проверке здоровья и тем, кто запускает контейнер своей командой.
FROM --platform=$BUILDPLATFORM busybox:1.37-musl@sha256:ab3c17bffe320906cb217e1ef8d840a2c188a4a133b53216f6f10acb6360981d AS dirs
# Писать может любой пользователь: с `user:` новый том получает эти же права.
# Папка образца — здесь же: созданная самим COPY получила бы права файла, и не root в неё бы не вошёл.
RUN mkdir -p /new/opt/ts/config /new/cache /new/usr/share/torrserver /new/usr/share/licenses/torrserver /new/usr/share/licenses/busybox /lic/ffprobe /lic/ffmpeg && chmod 0777 /new/opt/ts/config /new/cache

FROM busybox:1.37-musl@sha256:ab3c17bffe320906cb217e1ef8d840a2c188a4a133b53216f6f10acb6360981d AS base
ARG VERSION
ARG COMMIT
ARG REPO
LABEL org.opencontainers.image.version="$VERSION" \
      org.opencontainers.image.revision="$COMMIT" \
      org.opencontainers.image.source="$REPO"
ENV TS_CONF_PATH=/opt/ts/config
COPY --from=dirs /new/ /
COPY --chmod=0755 docker/image/docker-entrypoint.sh docker/image/healthcheck.sh /
COPY --chmod=0644 out/licenses/ /usr/share/licenses/torrserver/
# getconf из основы — под BSD: условия стоят в начале файла и должны идти вместе с программой.
COPY --chmod=0644 docker/busybox/getconf.c /usr/share/licenses/busybox/
EXPOSE 8090
HEALTHCHECK --interval=60s --timeout=10s --start-period=20s CMD ["/healthcheck.sh"]
CMD ["/docker-entrypoint.sh"]

FROM base AS mini
ARG TARGETARCH
# GPL-2.0-only — BusyBox из основы.
LABEL org.opencontainers.image.title="TorrBoost Mini" \
      org.opencontainers.image.licenses="GPL-3.0-only AND GPL-2.0-only AND BSD-2-Clause"
COPY --chmod=0644 out/torrserver-mini.conf /usr/share/torrserver/torrserver.conf.example
COPY --chmod=0644 out/torrserver-mini.ru.conf /usr/share/torrserver/torrserver.conf.ru.example
COPY --chmod=0755 out/torrserver-mini-linux-$TARGETARCH /usr/bin/torrserver
COPY --chmod=0644 docker/image/LICENSE.mini.md /usr/share/licenses/LICENSE.md
COPY --chmod=0644 out/ffmpeg/licenses/COPYING.GPLv2 /usr/share/licenses/torrserver/COPYING.GPLv2

FROM base AS full
ARG TARGETARCH
# GPL-2.0-only — BusyBox из основы, GPL-2.0-or-later — ffmpeg, LGPL — ffprobe.
LABEL org.opencontainers.image.title="TorrBoost" \
      org.opencontainers.image.licenses="GPL-3.0-only AND GPL-2.0-only AND GPL-2.0-or-later AND LGPL-2.1-or-later AND BSD-2-Clause"
COPY --from=dirs --chmod=0755 /lic/ /usr/share/licenses/
COPY --chmod=0644 torrserver.conf.example torrserver.conf.ru.example /usr/share/torrserver/
COPY --chmod=0755 out/torrserver-linux-$TARGETARCH /usr/bin/torrserver
COPY --chmod=0644 docker/image/LICENSE.md /usr/share/licenses/
# Для адресов /ffp. Отдельная программа под LGPL: тексты лицензий и ссылка на исходники — рядом.
COPY --chmod=0644 out/ffprobe/licenses/ /usr/share/licenses/ffprobe/
COPY --chmod=0755 out/ffprobe/ffprobe-linux-$TARGETARCH /usr/bin/ffprobe
# Для модуля transcode, по умолчанию выключенного. Тоже отдельная программа, под GPL: в ней libx264.
COPY --chmod=0644 out/ffmpeg/licenses/ /usr/share/licenses/ffmpeg/
COPY --chmod=0755 out/ffmpeg/ffmpeg-linux-$TARGETARCH /usr/bin/ffmpeg

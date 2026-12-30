# TorrBoost in Docker

[Русский](README.md)

## Get a ready image

    docker pull ghcr.io/rustynail1355/torrboost

The small image is `ghcr.io/rustynail1355/torrboost-mini`. Docker picks the CPU, `amd64` or `arm64`, itself. Tags: `latest` is the last release, `3.3` the last of 3.3.x, `3.3.1` exactly that one. The images are the same files that are attached to the [releases](https://github.com/rustynail1355/torrboost/releases); they are in the registry from 3.3.1 on.

The source code of every program in the image is next to it, in the tag `3.3.1-source`:

    docker create --name src ghcr.io/rustynail1355/torrboost:3.3.1-source && docker cp src:/ sources && docker rm src

No access to the registry? Download `torrserver-boost-…-docker-amd64.tar.gz` (`arm64` on ARM) from the release page, run `docker load < file` and use the name it prints in the examples below.

## Build it yourself

You need Linux, Docker and git. In the `rust` folder:

    ./build.sh docker

You get `torrserver-boost:3.3.1` (for this machine's CPU), `…-amd64` and `…-arm64`; anything not built from the `v3.3.1` tag gets `-dev` after the number. The images stay in your local Docker; nothing is pushed anywhere.

To move an image: `docker save torrserver-boost:3.3.1-arm64 | gzip > boost.tgz`, then `docker load < boost.tgz` on the other machine.

A smaller image, TorrBoost Mini: `./build.sh mini` builds `torrserver-boost-mini`. It has the server, the web page and the password; no other modules, `ffmpeg` or `ffprobe`. Folders and startup are the same. The variables of the missing modules (`TS_WEBDAV_ENABLE`, `TS_TORR_DIR`, `TS_FUSE_PATH`, `TS_TELEGRAM_TOKEN`) have no effect; the log says so. It will not start with `TS_SSL_ENABLE=1` or with an address whitelist in `settings.json`: it has neither HTTPS nor that list.

## Run

Try it with no setup (cache in memory, settings and the torrent list are lost with the container):

    docker run -d --name torrserver --log-opt max-size=10m --log-opt max-file=3 -p 0.0.0.0:8090:8090 ghcr.io/rustynail1355/torrboost

Permanent install: take [compose.yml](compose.yml) and next to it run

    mkdir -p config cache && sudo chown 1000:1000 config cache
    docker compose up -d

The server is at `http://machine-address:8090`. Only home networks are allowed in; list other networks in `TS_ALLOW` or the `allow` line.

**The password is off until you turn it on:** the web page offers it on the first visit; `TS_HTTPAUTH=1` or a password in the `[password]` section also turn it on. Do not open port 8090 to the internet even with a password: without HTTPS it travels as plain text, and Docker and reverse proxies can make a stranger look like a home device. That is also why the examples say `0.0.0.0:`; without it Docker opens the port over IPv6 too.

Log: `docker logs torrserver`. Docker keeps at most 30 MB: the limit comes from the `--log-opt` flags and from `logging` in `compose.yml`; without them the log grows while there is space. Log times are UTC; set your own with `TZ` as an offset with the opposite sign, for example `TZ=MSK-3` for Moscow. The image does not know names like `Europe/Moscow`. A health check is built in: `docker ps` shows `healthy`. The log and the comments in `torrserver.conf` are in Russian for now.

## Folders

| Folder in the container | Contents |
|---|---|
| `/opt/ts/config` | settings (`torrserver.conf`, `settings.json`), the torrent list (`torrents`), watched marks (`viewed.json`). Mount it, otherwise all of this is lost with the container |
| `/cache` | room for the disk cache; empty while the cache is in memory |

On first start the settings folder gets a `torrserver.conf` with every line explained and switched off. The comments are in English, or in Russian with `-e LANG=ru`; a file that is already there is left alone. Three lines turn the disk cache on:

    [cache]
    place = disk
    path  = /cache
    size  = 20 GB

After editing the file: `docker restart torrserver`.

## Update

The page shows whether there is a new version: Settings → “Update”. The server cannot replace the image from inside.

Before updating, stop the server and save the settings folder:

    docker compose stop
    sudo cp -a config config.old

Then replace the image and run `docker compose up -d`. You need the copy if you ever go back to the previous build: the new one writes watched marks (`viewed.json`) differently, and the previous one cannot read them. To go back, stop the server, put the previous image in place and restore `viewed.json` from the copy. Without the copy the torrents and settings stay, but the marks start over; the previous build keeps the file it could not read as `viewed.json.bad`.

## What wins

1. A `TS_*` variable.
2. A line in `torrserver.conf`.
3. A setting made in an app (`settings.json`).

If the port is set by a variable, the `port` line in the file has no effect. Set each thing in one place, preferably the file.

## TorrServer variables

| Variable | Effect |
|---|---|
| `TS_PORT`, `TS_IP`, `TS_CONF_PATH`, `TS_RDB=1` | same as in TorrServer |
| `TS_WEBDAV_ENABLE=1` | same as TorrServer: torrents as a read-only network folder at `/dav` |
| `TS_FUSE_PATH` | same as TorrServer: torrents as a folder inside the container. Needs root and `--device /dev/fuse --cap-add SYS_ADMIN --security-opt apparmor=unconfined`; to see it on the host, mount its parent with `:rshared` |
| `TS_TORR_DIR` | a folder inside the container for .torrent files: the torrent appears in the list and **the file is deleted**. TorrServer turns it on by default, here it is off until you set the variable. Mount the folder in `volumes`; the container user must be able to write to it |
| `TS_TELEGRAM_TOKEN` | same as TorrServer: turns on the Telegram bot with this key from @BotFather. Who it answers is set by `WhiteIds` in `tg.cfg` in the settings folder; while the list is empty, it answers only `/id` |
| `TS_ALLOW` | new: who may connect, comma separated: `192.168.1.0/24,10.0.0.5` |
| `TS_HTTPAUTH=1` | same as TorrServer: password login, accounts in `accs.db` in the settings folder (`{"name": "password"}`) or in the `[password]` section of `torrserver.conf`. One difference: with no accounts nobody gets in. Players open already added torrents without a password, as in TorrServer; DLNA and the `TS_FUSE_PATH` folder do not ask for it either |
| `TS_SSL_ENABLE=1`, `TS_SSL_PORT`, `TS_SSL_CERT_PATH`, `TS_SSL_KEY_PATH` | same as TorrServer: a second port (8091) speaks HTTPS, publish it with `0.0.0.0:8091:8091`. Without your own files the server makes a certificate itself and browsers warn about it. If HTTPS fails to start, so does the server. Port numbers must be the same inside and outside, the server builds player links from them: change the plain port with `TS_PORT`, not with a mapping like `8097:8090` |
| `TS_FORCE_HTTPS_ENABLE=1`, `TS_HTTP_MEDIA_ENABLE=1`, `TS_HTTPS_ONLY_ENABLE=1` | same as TorrServer, together with `TS_SSL_ENABLE=1`: redirect the plain port to HTTPS; keep video on the plain port too, because TVs often reject the certificate; close the plain port |
| `TS_PROXYURL`, `TS_PROXYMODE` | same as TorrServer: a proxy for http and https trackers (`tracker`, default), also for peers (`peers`) or for everything (`full`). With `peers`, `udp://` trackers are asked directly and see your address; only with `full` nothing bypasses the proxy. An `https://` proxy works only with `tracker`: with `peers` and `full` the server opens but does not download. With a mistake in the address or the mode the server does not start |
| `TS_MAX_SIZE` | same as TorrServer: do not serve files larger than this many bytes |
| `TS_TORR_ADDR` | same as TorrServer: address and port for peers, `192.168.1.10:50000` or `:50000` |
| `TS_PUBLIC_IPV4_ADDR`, `TS_PUBLIC_IPV6_ADDR` | same as TorrServer: the external address told to trackers |
| `TS_SEARCH_WA_ENABLE=1` | same as TorrServer: with the password on, search works without it |
| `TS_LOG_PATH`, `TS_WEB_LOG_PATH` | same as TorrServer: the log file and the request file, full path inside the container, best in a mounted folder: `/opt/ts/config/torrserver.log`. Differences: `docker logs` is then almost empty, each file with its previous copy (`.old`) takes at most `[log] max_size`, and request bodies, links and passwords are not written |
| `TS_DONTKILL` | no effect: the server always stops when Docker asks |
| `GODEBUG`, `GOGC`, `GOMEMLIMIT` | not needed: these are Go settings |

At start `docker logs` lists every `TS_*` variable that is set but has no effect.

## Track information

`/ffp` works out of the box: the image contains `ffprobe`, as TorrServer does. It is a separate program from FFmpeg 8.1.3, built without extras: 11 MB instead of 125. License: LGPL 2.1 or later, the text and the link to the source are in `/usr/share/licenses/ffprobe`. To build it alone: `./build.sh ffprobe`; the source comes from ffmpeg.org and its checksum is verified. Unlike TorrServer, it does not read DASH lists (`.mpd`) and mkv tracks compressed with bzip2.

## Transcoding

The `transcode` module is off. Turn it on in the "Modules" section of the server page or with `transcode = yes` in `[modules]`. It is for people who watch in Lampa or a browser and hear no sound: AC3, DTS and other audio becomes AAC, the video goes as is. Video is converted to H.264 with the `[transcode] convert` line and needs a strong processor: 1080p HDR takes about eight cores, and an ordinary computer cannot keep up with 4K HDR.

`ffmpeg` in the image is a separate program from FFmpeg 8.1.3 with the x264 library. License: GPL 2 or later, the texts and the links to the source are in `/usr/share/licenses/ffmpeg`. To build it alone: `./build.sh ffmpeg`. It does not convert AV1 video: for that, mount your own static build, `-v /path/ffmpeg:/usr/bin/ffmpeg:ro`. This image does not use a video card: it has no drivers for one.

## If the server will not let you in

The reason is in the log, `docker logs torrserver` or the `TS_LOG_PATH` file: for example, the password is on but no login is set. To reset the settings and the password: `docker exec torrserver torrserver --path /opt/ts/config --reset-settings`, then `docker restart torrserver`. The old files stay next to the new ones, ending in `.bak`. A password turned on by `TS_HTTPAUTH` is not removed this way: unset the variable.

## Permissions

Without the `user` and `cap_drop` lines the server runs as root, like TorrServer, so an existing folder works as it is. Settings from `settings.json` are picked up, but the torrent list and watched marks start afresh: this server neither reads nor changes `config.db`. In `compose.yml` it runs as user 1000 with no extra rights, which is safer. To reuse a folder from TorrServer this way, hand it over first: `sudo chown -R 1000:1000 config`.

## Stop and restart

`docker stop` shuts the server down cleanly. `/restart` restarts the server inside the same container. `/shutdown` ends the container, and Docker brings it back if `restart: unless-stopped` is set.

## Peer port

Everything works without it, but there are no incoming connections. Put `port = 50000` under `[peers]` in `torrserver.conf`, then open that port in `compose.yml` (the lines are there, switched off) and on your router.

## The uTP receive buffer line in the log

The system limits the packet buffer, so some packets may be lost at high speed. The limit can only be raised on the machine itself, not in the container: `sudo sysctl -w net.core.rmem_max=4194304` (until reboot; to keep it, put `net.core.rmem_max=4194304` into `/etc/sysctl.d/torrserver.conf`).

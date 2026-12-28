# TorrServer Boost

[Русский](README.md)

Watch torrents right away instead of waiting for the download: the server fetches the torrent and streams the film to your player as it arrives. This is [TorrServer](https://github.com/YouROK/TorrServer) written from scratch in Rust to put less load on your computer. Addresses and responses are the same, so most apps made for TorrServer only need the new server's address.

![The server's page: torrent list on the left, an open torrent on the right](rust/docs/page-en.png?raw=true)

**Do not open the server's port to the internet.** Out of the box it has no password and lets in only your home network.

## Measurements

One mini PC, the same two live torrents, the servers taking turns.

| Median of 11 runs | TorrServer MatriX.152 | TorrServer Boost |
|---|---|---|
| From adding a torrent to playback | 13.5 s | **5.6 s** |
| Seeking | 1.8 s | **1.4 s** |
| Playback stalls, total over all runs | 22.6 s | **1.4 s** |
| Download speed | 250 Mbit/s | **322 Mbit/s** |
| CPU | 0.99 cores | **0.33 cores** |
| CPU time per gigabyte downloaded | 35 s | **8.2 s** |
| Memory | 86 MB | **14 MB** |

<details>
<summary>How we measured, and what these numbers do not prove</summary>

- **Hardware:** a mini PC with an Intel Core i5-7260U, Linux, Docker, 2 cores for each server.
- **Torrents:** two films, 77 and 103 Mbit/s. The table covers 11 pairs of runs that had enough peers for watching. A run is 2 minutes of playback and two seeks. The servers took turns going first.
- **Conditions:** both capped at 350 Mbit/s, empty cache on disk, port for peers (the people we download from) closed. TorrServer had the settings it ran with in our home; Boost had our home settings too: 50 peers and a 45 GB cache. Out of the box Boost uses 25 peers and a 64 MB cache in memory.
- **Playback and seeking** are the time to the first 20 MB. **Memory** is the program's own memory, the highest value in a run. The disk cache is not part of it; if you keep the cache in memory, add its size.
- **Boost builds** were two development ones from 27 December 2026, 7 and 4 runs (internal numbers `55e3a761` and `07802cfa`, not present in this repository). Version 3.0.0 has not been measured this way.
- **The spread is wide:** time to playback was 7.1–24.1 s for TorrServer and 1.7–12.9 s for Boost. When the speeds were nearly equal, around 310 Mbit/s, Boost used a third of the CPU time per gigabyte, not a quarter.
- This is one computer, one network and two torrents. Your numbers will differ; if you measure, please send them.

</details>

## Boost or Mini

This repository holds two versions built from the same code. The download engine is the same in both.

| | Boost | Boost Mini |
|---|---|---|
| For whom | most people | those who watch in a separate player and want only the essentials |
| What is inside | everything under "Features" | server, web page, password |
| What is missing | — | HTTPS, DLNA, search, subtitles and transcoding in the browser, watched marks and resume positions in Kodi add-ons, network discovery and the other modules |
| Docker image | about 33 MB | about 8.5 MB |
| Memory with no torrents | 4.7 MB | 3.5 MB |
| What to download | the archive for your system or `torrserver-boost-3.0.0-docker-….tar.gz` | `torrserver-boost-mini-3.0.0-docker-….tar.gz`, Docker only for now |

If unsure, take Boost: modules that are off do not run. We expect the load during playback to be the same, but have not measured Mini separately. It has not been run with Kodi yet either.

## Run

Files are on the [releases](https://github.com/rustynail1355/torrserver-boost/releases) page. An ordinary computer needs `amd64`, 64-bit ARM needs `arm64`, older 32-bit ARM needs `armv7` (archive only, no Docker).

**Docker:**

```sh
docker load -i torrserver-boost-3.0.0-docker-amd64.tar.gz
docker run -d --name torrserver --restart unless-stopped --log-opt max-size=10m --log-opt max-file=3 \
  -p 0.0.0.0:8090:8090 -v torrserver-config:/opt/ts/config torrserver-boost:3.0.0-amd64
```

For Mini, replace `torrserver-boost` with `torrserver-boost-mini` in both commands; for ARM, replace `amd64` with `arm64`. Keep `0.0.0.0:` in front of the port: without it Docker opens the port over IPv6 too, and a stranger from the internet may look like a home device to the server. Disk cache, variables and updating are covered in the [image guide](rust/docker/image/README.en.md).

**Linux:** unpack the archive and run it. There is nothing to install.

```sh
mkdir -p ~/torrserver
./torrserver --path ~/torrserver
```

**Windows:** unpack the archive and run `torrserver.exe --path C:\torrserver`. The program is not digitally signed, so Windows may warn you and an antivirus may take it for malware: Kaspersky did that to one of our earlier builds. You can check the file against `SHA256SUMS` on the release page.

Open `http://localhost:8090`, or `http://computer-address:8090` from another device. Put the same address into your app in place of TorrServer's.

## Features

- Several torrents and players at once, seeking, preload, magnet links and .torrent files, playlists, watched marks.
- Cache in memory or on disk.
- Speed that follows the buffer, if you turn it on: downloads fast while little is buffered ahead of the player, then eases off. You set the rules.
- Web page in English and Russian: torrents, playback in the browser, settings with hints, a speed test.
- **On from the start:** subtitles from the torrent, track information, discovery on the home network (apps find the server by themselves), site blocking (pages on your list cannot reach the server).
- **Optional:** password, HTTPS, DLNA, Telegram bot, search in Rutor, Jackett and Prowlarr, TMDB posters, the Media Station X app for TVs, WebDAV network folder, a folder on a Linux disk, a watched folder for .torrent files, transcoding for browsers, access for AI assistants, API description.

Track information needs `ffprobe`, transcoding needs `ffmpeg`. The Docker image of the full version already has both.

## Differences from TorrServer

We compared features with MatriX.152 by running the two servers side by side. Almost everything matches, except:

- **Torrents and watched marks are not carried over.** The server neither reads nor changes `config.db`.
- **Access is stricter.** By default only the home network is let in; add others with the `allow` line in the `[server]` section of `torrserver.conf`. Other websites open in your browser cannot change settings or delete torrents, but they can see the list and add torrents: apps like Lampa rely on that. Through the server such a website can also reach devices on your home network and, if Jackett search is on, see its key.
- **Private torrents** (from trackers that require registration) are not looked up in DHT, the shared network for finding peers: some trackers ban people for that. If the tracker is silent, there will be no peers.
- **Transcoding uses `ffmpeg`,** not GStreamer.
- **Watched marks are kept for 30 days.** You can change that; 0 means forever.
- **The Telegram bot** answers only `/id` while its list of allowed people is empty.
- **The watched .torrent folder** is not turned on by itself in Docker.
- **The page has two languages** instead of seven.
- **There are no** installers, no systemd service and no Docker image for 32-bit ARM.
- **The version number is our own.** Some apps do not recognise it: TorrServer Adder and Melange do not connect, TorrServe on Android hides some features. For them, turn on `as_torrserver` on the page and the server will call itself a regular TorrServer.

The log, `--help` and the comments in the settings file are in Russian for now.

## Not tested yet

Since 27 December 2026 the server has been running in my home on one mini PC: Linux, Docker, Kodi on a TV. The page has been tested in Chrome. The rest is waiting for you:

- **Low-power computers and TV boxes.** They are why this project began, but we have not tested on real low-power devices yet and make no promises.
- **ARM:** the 64-bit version was tested in an emulator, the 32-bit one was only built.
- **Windows** was tested through Wine. **Android** was only built, and it is a command-line program, not an app.
- **Firefox, Safari and real phones.**
- **Apps.** TorrServe, Lampa and Kodi add-ons were checked by their code and requests; the apps themselves were not run.
- **Modules with real devices and services:** network discovery, DLNA, HTTPS and Media Station X on a TV, Telegram, Jackett, TMDB, transcoding with Lampa, WebDAV in Windows and macOS, AI assistants.

If a torrent has only one or two peers, the film may not start or may stall.

## What inspired us

**First of all, [TorrServer](https://github.com/YouROK/TorrServer)** (GPL-3.0), written by [YouROK](https://github.com/YouROK), [tsynik](https://github.com/tsynik) and contributors. Our thanks to them: the idea itself and the whole way the server talks to apps come from there. What set this project off was that TorrServer does not always run well on low-power computers. I wanted to do the same job with less. That is how Boost began.

| Project | License | What it gave us |
|---|---|---|
| [TorrServer](https://github.com/YouROK/TorrServer) | GPL-3.0 | the model for behaviour: addresses, responses, settings, search rules, bot commands |
| [anacrolix/torrent](https://github.com/anacrolix/torrent) | MPL-2.0 | the download engine inside TorrServer. We started with it, measured where the CPU time went, and used that to write our own |
| [libtorrent](https://github.com/arvidn/libtorrent) | BSD-3-Clause | a reference for how much CPU a download engine can use, and a "foreign" client for compatibility checks |
| [BitTorrent protocol documents](https://www.bittorrent.org/beps/bep_0000.html) | — | how DHT, uTP and the exchange with peers and trackers work |

**Other people's work inside the program.** There is no TorrServer Go code here. The files taken from it are the page and DLNA icons, the Media Station X logo and the API description page ([Swagger UI](https://github.com/swagger-api/swagger-ui), Apache-2.0); the DLNA descriptions and the AI assistant tool descriptions repeat its responses. Rust libraries and their licenses are listed in `THIRD-PARTY.txt` next to the program. The Docker image contains BusyBox, and the full version also has `ffmpeg` with x264 and `ffprobe`; their licenses are inside the image and their sources are attached to the release.

## Written by AI

Almost 100% of the code was written by AI (Claude) from my assignments; the decisions were mine. The server's responses are compared with TorrServer's by automated tests. A separate code review was also done by AI; no independent programmer has checked the code. Keep that in mind when deciding whether to trust the program.

## Feedback

I welcome any feedback and criticism: "it doesn't work", "this is done wrong" and "TorrServer is faster for me" included. Write in [Issues](https://github.com/rustynail1355/torrserver-boost/issues), in English or Russian.

If something broke, please include:
- the server version, system and device;
- the app or player;
- what you did and what you saw;
- the log lines from that time. Remove anything personal first: torrent names, addresses, keys.

TorrServer Boost is a separate project. TorrServer's authors are not responsible for it; please do not take questions about it to them.

## Security and responsibility

- Password and HTTPS are there but off; Mini has only the password. The page offers to set a password on the first visit.
- Do not open port 8090 to the internet even with a password: without HTTPS the password travels as plain text, and Docker or a proxy can make a stranger look like a home device.
- The password does not cover everything: players open torrents already on the list without it, and DLNA does not ask for it either.
- The server asks your router to open a port for peers so that downloads are faster. This is a different port, not 8090. Turn it off with `upnp = no` in the `[peers]` section.
- The program contains no films and no catalogue. Like any torrent client, it uploads what it has downloaded to others; you can turn that off with `upload = no` in `[peers]`, but then many peers will stop sending to you. You are responsible for what you watch and share.

## More

| File | Contents |
|---|---|
| [rust/torrserver.conf.example](rust/torrserver.conf.example) | every setting explained (in Russian) |
| [rust/docker/image/README.en.md](rust/docker/image/README.en.md) | Docker image |
| [rust/README.md](rust/README.md) | building and code layout (in Russian) |
| [rust/CHANGELOG.md](rust/CHANGELOG.md) | changes (in Russian) |

## License

GPL-3.0, like TorrServer. See [LICENSE](LICENSE).

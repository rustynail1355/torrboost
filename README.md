# TorrBoost

[Русский](README.ru.md)

Watch torrents right away instead of waiting for the download: the server fetches the torrent and streams the film to your player as it arrives. This is [TorrServer](https://github.com/YouROK/TorrServer) written from scratch in Rust to put less load on your computer. Addresses and responses are the same, so most apps made for TorrServer only need the new server's address.

![The server's page: torrent list on the left, an open torrent on the right](rust/docs/page-en.png?raw=true)

**Do not open the server's port to the internet.** Out of the box it has no password and lets in only your home network.

## Measurements

| Where | Server | Start | Seeking | Stalls per run | CPU, cores | Program memory | Cache in memory |
|---|---|---|---|---|---|---|---|
| **Mini PC**, live torrents, cache on disk | TorrServer | 12.7 s | 1.6 s | none | 1.05 | 97 MB | — |
| | **TorrBoost 3.2.0** | **4.8 s** | **1.1 s** | none | **0.29** | **16 MB** | — |
| **A quarter of a core**, simulated, 64 MB cache limit | TorrServer | 2.8 s | 5.0 s | 12.0 s | 0.23 | 222 MB | 77 MB |
| | **TorrBoost Mini 3.2.0** | **1.1 s** | **1.0 s** | **none** | **0.08** | **13 MB** | 61 MB |
| **Cores 8 times slower**, simulated, 64 MB cache limit | TorrServer | 3.8 s | 6.9 s | 36.1 s | 0.14 | 201 MB | 52 MB |
| | **TorrBoost Mini 3.2.0** | **1.1 s** | **1.3 s** | **none** | **0.06** | **14 MB** | 62 MB |
| **Android TV box**, ARM, live torrents, 256 MB cache limit | TorrServer | 16.3 s | 1.7 s | 6.3 s | 0.87 | about 390 MB, calculated | up to 256 MB |
| | **TorrBoost 3.0.0** | **4.6 s** | **1.4 s** | **none** | **0.21** | **about 20 MB, calculated** | up to 256 MB |
| **Windows 11**, artificial torrent inside the PC, 64 MB cache limit | TorrServer | 3.1 s | 0.9 s | none | 0.06 | 202 MB | 76 MB |
| | **TorrBoost 3.2.0** | **2.5 s** | 0.9 s | none | **0.03** | **9 MB** | 65 MB |

**TorrBoost and Mini perform the same during playback: on the mini PC, the TV box and Windows, the differences in CPU, memory and seeking are within measurement error.**

TorrServer is version MatriX.152. The mini PC is a Core i5-7260U: a 60 Mbit/s film, only 2 pairs of runs. The TV box is a Ugoos SK1 (Amlogic S5, 5 cores), a powerful one: 3 pairs of runs, films of 77 and 103 Mbit/s. The Windows PC is a Core i5-12400: a 50 Mbit/s film, 2 runs of each server. "Simulated" means a server CPU slowed down on purpose, not a real device: an artificial torrent, an 88 Mbit/s film, 2 runs of each server. Compare neighbouring rows only: conditions differ. Total memory is the last two columns added together.

<details>
<summary>More about the measurements</summary>

- **The numbers** are medians; stalls are the average per run. On the mini PC, the TV box and Windows, start is counted from adding the torrent; in the simulation, from pressing "watch" with peers already connected. Playback began after 20 MB, or after two seconds of film in the simulation; seeking is a long jump, timed to the same amount, or to 5 MB on Windows. Memory is taken at the moment when the most was in use.
- **Program memory and cache:** in the simulation and on Windows, the server's whole own memory and the amount of film data in its cache were recorded every 3 seconds; program memory is the difference. On the TV box the cache was not recorded, so the figure is calculated: total memory, 650 MB for TorrServer and 275 MB for TorrBoost, minus a full 256 MB cache. If the cache was not full, the program used more. On the mini PC the cache is on disk, so there is nothing to subtract. On Windows memory means private bytes.
- **Mini PC:** Linux, Docker, 2 cores and a 350 Mbit/s cap for each server; they took turns going first; we only use pairs where both servers had at least 20 connected peers on average. Both servers had our home settings. Each run played 90 seconds. With only two pairs the figures are rough: start was 11.6 and 13.7 s for TorrServer, 3.9 and 5.6 s for TorrBoost. TorrBoost had more peers connected, 49 against 30 on average, which also affects the start. There were more runs on 27 December 2026, on builds before release 3.0.0: 8 pairs, films of 77 and 103 Mbit/s. For TorrServer and TorrBoost they gave a start of 10.8 and 4.6 s (ranging over 7.1–19.8 and 1.7–11.0), seeking 1.8 and 1.3 s, stalls 1.4 and 0.1 s per run, CPU 0.96 and 0.32 cores, memory 87 and 14 MB.
- **TV box:** Android 14, 32-bit system, 1 Gbit/s cable, a limit of 50 peers with at least 20 connected, screen off; the servers took turns going first. Another computer read the film over the network; the box itself did not play it. TorrServer stalled in two runs of three, for 7.4 and 11.5 s. Start depends heavily on the torrent: 6.6–25.9 s for TorrServer and 4.4–7.5 s for TorrBoost.
- **Windows:** the torrent and the server were on one computer, with no internet involved; 13 peers were sending and 12 were silent, all over TCP. Each run played 25 seconds. Do not compare these rows with live torrents.
- **TorrBoost and Mini:** 7 pairs on the mini PC under the same peer condition, 3 on the TV box, 7 runs each on Windows. With live torrents, Mini's median start was longer: 7.3 s against 4.2 on the mini PC and 5.8 against 4.2 on the TV box. The spread within each version is larger than that difference: on the mini PC, 1.6–12.4 s for Mini and 2.5–16.6 s for TorrBoost.
- **Simulation:** 50 peers, all using uTP. TorrServer's stalls were 7.2 and 16.7 s on a quarter of a core, 48.6 and 23.6 s on the slow cores. With half a core, and with cores five times slower, neither server stalled; that was tested on a build from 28 December 2026. A real low-power device may use 2–3 times more CPU than the simulation showed.
- **Builds:** release 3.2.0 on the mini PC, on Windows and in the simulation, measured on 29 December 2026. Release 3.0.0 on the TV box, file `linux-armv7`. TorrBoost and Mini were compared on 3.0.0; Mini for the TV box and Windows was built from the same code and is not in the release.

Your numbers will differ; if you measure, please send them.

</details>

## TorrBoost or Mini

This repository holds two versions built from the same code. The download engine is the same in both.

| | TorrBoost | TorrBoost Mini |
|---|---|---|
| For whom | most people | those who watch in a separate player and want only the essentials |
| What is inside | everything under "Features" | server, web page, manual, full downloads, password |
| What is missing | — | HTTPS, DLNA, search, subtitles and transcoding in the browser, watched marks and resume positions in Kodi add-ons, network discovery and the other modules |
| Docker image | about 33 MB | about 8.5 MB |
| Memory with no torrents | 4.7 MB | 3.5 MB |
| What to download | the archive for your system or the image `ghcr.io/rustynail1355/torrboost` | the image `ghcr.io/rustynail1355/torrboost-mini` or the Android app, `torrserver-boost-mini-3.3.0-android.apk` |

If unsure, take TorrBoost: modules that are off do not run. The load during playback is the same, as the [measurements](#measurements) show. Mini has not been run with Kodi yet.

## Run

Files are on the [releases](https://github.com/rustynail1355/torrboost/releases) page. An ordinary computer needs `amd64`, 64-bit ARM needs `arm64`, older 32-bit ARM needs `armv7` (archive only, no Docker).

**Docker:**

```sh
docker run -d --name torrserver --restart unless-stopped --log-opt max-size=10m --log-opt max-file=3 \
  -p 0.0.0.0:8090:8090 -v torrserver-config:/opt/ts/config ghcr.io/rustynail1355/torrboost
```

For Mini, replace `torrboost` with `torrboost-mini`. Docker picks the image for your CPU, `amd64` or `arm64`, itself. Keep `0.0.0.0:` in front of the port: without it Docker opens the port over IPv6 too, and a stranger from the internet may look like a home device to the server. Disk cache, variables and updating are covered in the [image guide](rust/docker/image/README.en.md).

**Linux:** unpack the archive and run it. There is nothing to install.

```sh
mkdir -p ~/torrserver
./torrserver --path ~/torrserver
```

To have the server start with the computer, run `sudo sh install.sh --local` in the unpacked folder: it installs the program as a systemd service. Updating, going back to the previous version and removal are described in the [installation guide](rust/linux/README.md) (in Russian).

**Android and TVs (experimental):** install `torrserver-boost-mini-3.3.0-android.apk` and open the app once, otherwise Android will not let it start by itself. It contains TorrBoost Mini and needs Android 7 or newer. The app keeps the server running in the background, starts it when the device is turned on and shows the address for your player. It also has Start and Stop buttons and a port setting, all usable with a remote. If the server is not running after the TV is turned on, look for an autostart permission in the TV settings. What has and has not been tested is listed [below](#not-tested-yet).

**Windows:** unpack the archive and run `torrserver.exe --path C:\torrserver`. The program is not digitally signed, so Windows may warn you and an antivirus may take it for malware: Kaspersky did that to one of our earlier builds. You can check the file against `SHA256SUMS` on the release page. Started with a double click or with `--tray`, the program shows an icon near the clock instead of a black window: its menu opens the web page, stops the server, turns on starting at sign-in and exits. With a double click, the settings are kept next to the program; without a window, the log goes to `torrserver.log` beside them. While something is playing, the computer does not go to sleep by itself.

Open `http://localhost:8090`, or `http://computer-address:8090` from another device. Put the same address into your app in place of TorrServer's.

## Features

- Several torrents and players at once, seeking, preload, magnet links and .torrent files, playlists, watched marks.
- Cache in memory or on disk.
- **Full downloads:** a film or a season as ordinary files in your folder. Watching comes first: the server downloads only while the viewer has enough buffered. Downloaded files play from the disk, without the internet. It turns on when you set the folder, which must already exist: the server does not create it. The "Downloads" tab on the page works like a torrent client: queue, speed, files, peers, trackers. Mini has it too.
- **The next episode** starts downloading in advance and opens at once. This works by itself with a cache of 512 MB or more; with a smaller one, turn it on with the `next_episode` line in `[cache]`.
- Speed that follows the buffer, if you turn it on: downloads fast while little is buffered ahead of the player, then eases off. You set the rules.
- **Updating with a button:** Settings → "Update". The server downloads the new release from GitHub, checks its signature, waits until nobody is watching and tries it with your settings. If the new version does not start, the old one stays. On Windows, and on Linux if the server may write to its own folder, it installs the update itself; in Docker, on Android, in Mini and after `install.sh` the page tells you what to do. The server never looks for updates on its own. Version 3.1.0 and older have no such button: move to 3.2.0 by hand.
- **The manual is inside the server,** on the "Manual" tab: installation, players, every setting, troubleshooting. It has a search and works without the internet. If an AI assistant sets the server up for you, give it the address `/llms.txt` on your server: it explains where to start.
- Web page in English and Russian: torrents, playback in the browser, settings with hints, a speed test, and a check of the peer port, DHT, trackers and disk space.
- **Your own language is one text file.** Copy `en.txt`, translate it, and the page shows it without rebuilding the program: [how to translate](rust/lang/README.md).
- **Recovers by itself:** if the connection drops during a film, the server notices in about 20 seconds and calls the peers again. If a power cut empties the settings file, the last working settings come back.
- **On from the start:** subtitles and soundtracks that are separate files in the torrent, track information, discovery on the home network (apps find the server by themselves), site blocking (pages on your list cannot reach the server).
- **Optional:** password, HTTPS, DLNA, Telegram bot, search in Rutor, Jackett and Prowlarr, TMDB posters, the Media Station X app for TVs, WebDAV network folder, a folder on a Linux disk, a watched folder for .torrent files, transcoding for browsers, access for AI assistants, API description.

Track information needs `ffprobe`, transcoding needs `ffmpeg`. The Docker image of the full version already has both. Their memory is capped, but the cap does not work on Linux kernels older than 4.7.

## Differences from TorrServer

We compared features with MatriX.152 by running the two servers side by side. Almost everything matches, except:

- **Torrents and watched marks are not carried over.** The server neither reads nor changes `config.db`.
- **Access is stricter.** By default only the home network is let in; add others with the `allow` line in the `[server]` section of `torrserver.conf`. Other websites open in your browser cannot change settings or delete torrents, but they can see the list and add torrents: apps like Lampa rely on that. Through the server such a website can also reach devices on your home network and, if Jackett search is on, see its key.
- **Private torrents** (from trackers that require registration) are not looked up in DHT, the shared network for finding peers: some trackers ban people for that. If the tracker is silent, there will be no peers.
- **Binding to a VPN address is not full protection.** With an address in the `listen` line of the `[network]` section, calls to peers and tracker requests go out from it, and without that address the server does not download. Name lookups (DNS), modules, links to .torrent files and the downloaded tracker list are not bound to it and may bypass the VPN. For full protection, let the whole server reach the internet only through the VPN.
- **Transcoding uses `ffmpeg`,** not GStreamer.
- **Watched marks are kept for 30 days.** You can change that; 0 means forever.
- **The Telegram bot** answers only `/id` while its list of allowed people is empty.
- **The watched .torrent folder** is not turned on by itself in Docker.
- **The page has two languages** instead of seven, but you can [add your own](rust/lang/README.md).
- **There is no** installer for Windows and no Docker image for 32-bit ARM. On Linux a script installs the server as a systemd service, see [Run](#run).
- **The version number is our own.** Some apps do not recognise it: TorrServer Adder and Melange do not connect, TorrServe on Android hides some features. For them, turn on `as_torrserver` on the page and the server will call itself a regular TorrServer.

The log, `--help` and the comments in the settings file are in Russian for now.

## Not tested yet

Since 27 December 2026 the server has been running in my home on one mini PC: Linux, Docker, Kodi on a TV. The page has been tested in Chrome. The rest is waiting for you:

- **Low-power computers and TV boxes.** They are why this project began, but so far there is only the simulation in the table and one TV box, a powerful one. We have not tested on cheap ones yet and make no promises.
- **ARM:** the 32-bit Linux version was tested on one device, the TV box in the table. The 64-bit one was tested only in an emulator.
- **Android:** on the TV box with a 32-bit system we ran the `linux-armv7` file. The `android-arm64` file is a command-line program and has not been run on a real device.
- **The Android app** is experimental. On the same TV box, Android 14, we tested starting, stopping and autostart after a reboot; changing the port was tested only in an emulator. It has not been run on 64-bit devices, TVs or other Android versions. With the screen off, a TV may cut network access for apps, and the server will stop responding.
- **Windows:** on real Windows 11 the server was run on one computer, with an artificial torrent and without a real player. The rest, including the icon near the clock, starting at sign-in and keeping the computer awake during playback, was tested through Wine.
- **Installation on Linux as a service** was tested only in a container with Debian 13.
- **A real router and a VPN:** opening the port, reopening it after the router restarts, NAT-PMP and PCP, connection loss and binding to a VPN address were tested only on our test bench.
- **Full downloads** were tried with live torrents on one mini PC only, in two short runs; long use and real Windows have not been tested. **The next episode** was confirmed only on our test bench with artificial torrents.
- **The update button** was tested only on our test bench, for Windows through Wine. 3.2.0 is the first release that has it, so nobody has updated from GitHub with it yet.
- **Firefox, Safari and real phones.**
- **Apps.** TorrServe, Lampa and Kodi add-ons were checked by their code and requests; the apps themselves were not run. Soundtracks kept in separate files were not tried in Lampa itself either.
- **Modules with real devices and services:** network discovery, DLNA, HTTPS and Media Station X on a TV, Telegram, Jackett, TMDB, transcoding with Lampa, WebDAV in Windows and macOS, AI assistants.

If a torrent has only one or two peers, the film may not start or may stall.

## What inspired us

**First of all, [TorrServer](https://github.com/YouROK/TorrServer)** (GPL-3.0), written by [YouROK](https://github.com/YouROK), [tsynik](https://github.com/tsynik) and contributors. Our thanks to them: the idea itself and the whole way the server talks to apps come from there. What set this project off was that TorrServer does not always run well on low-power computers. I wanted to do the same job with less. That is how TorrBoost began.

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

I welcome any feedback and criticism: "it doesn't work", "this is done wrong" and "TorrServer is faster for me" included. Write in [Issues](https://github.com/rustynail1355/torrboost/issues), in English or Russian.

If something broke, please include:
- the server version, system and device;
- the app or player;
- what you did and what you saw;
- the log lines from that time. Remove anything personal first: torrent names, addresses, keys.

TorrBoost is a separate project. Up to version 3.2.0 it was called TorrServer Boost, and the release files and the Linux service still carry that name. TorrServer's authors are not responsible for it; please do not take questions about it to them.

## Security and responsibility

- **A typo in `torrserver.conf` means the default value.** One rule for every line, no exceptions: the server starts, the bad line has no effect, and the log and the page say which line it is. So a typo can remove protection: in the `password` line of `[modules]`, the password is asked for only if one is set; in `listen`, the server downloads over every network, bypassing the VPN; in `proxy`, it goes without the proxy. Check the log after editing these lines. The rule does not cover command-line options and Docker variables: with a mistake there the server does not start.
- Password and HTTPS are there but off; Mini has only the password. The page offers to set a password on the first visit.
- Without a password, anyone on the home network can change the download folder and write a file to any folder the server can access. If that matters to you, set a password.
- Do not open port 8090 to the internet even with a password: without HTTPS the password travels as plain text, and Docker or a proxy can make a stranger look like a home device.
- The password does not cover everything: players open torrents already on the list without it, and DLNA does not ask for it either.
- The server asks your router to open a port for peers so that downloads are faster. This is a different port, not 8090. Turn it off with `upnp = no` in the `[peers]` section.
- The program contains no films and no catalogue. Like any torrent client, it uploads what it has downloaded to others (full downloads until the same amount has been uploaded or a day has passed; you can change this in `[download]`); you can turn that off with `upload = no` in `[peers]`, but then many peers will stop sending to you. You are responsible for what you watch and share.

## How to check that a file is genuine

Starting with 3.2.0, each release has two protections.

- **Signature.** `SHA256SUMS` lists the checksum of every file, and `SHA256SUMS.sig` is its signature. The public keys are in [update-keys.txt](rust/update-keys.txt) and inside the program: the “Update” button refuses anything signed with another key, even if it is on this page.
- **Locked releases.** Files of a published release cannot be replaced or deleted on GitHub, not even by the author. Such a release is marked “Immutable”.

To check a file yourself, put it in one folder with `SHA256SUMS` and run on Linux:

```sh
sha256sum -c --ignore-missing SHA256SUMS
```

On Windows, compare the output of `certutil -hashfile FILE SHA256` with the line in `SHA256SUMS`. With [GitHub CLI](https://cli.github.com) one command checks the file against the locked release: `gh release verify-asset v<number> FILE -R rustynail1355/torrboost`. The signature check with OpenSSL is described in [update.md](rust/docs/update.md).

This proves that the file is the one we published. It does not make Windows trust it: see the next section.

## Code signing policy

Releases are not signed yet. How the Windows file will be signed, who approves it and which servers the program contacts: [code signing policy](rust/docs/code-signing.md).

## More

| File | Contents |
|---|---|
| [Manual](rust/docs/manual.md) | installation, players, every setting, troubleshooting, API; the same text is built into the server, no internet needed |
| [For AI assistants](rust/docs/llms.txt) | where an assistant that sets the server up for you should start; on your server it is at `/llms.txt` |
| [rust/torrserver.conf.example](rust/torrserver.conf.example) | every setting explained (in Russian) |
| [rust/docker/image/README.en.md](rust/docker/image/README.en.md) | Docker image |
| [rust/README.md](rust/README.md) | building and code layout (in Russian) |
| [rust/CHANGELOG.md](rust/CHANGELOG.md) | changes (in Russian) |

## License

GPL-3.0, like TorrServer. See [LICENSE](LICENSE).

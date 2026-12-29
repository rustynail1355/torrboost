# Code signing policy

> **Status: not active yet.** No release is signed so far, and the project has not applied to SignPath Foundation yet. This page describes the rules that will apply once the project is accepted.

Once the project is accepted: free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org).

## What will be signed

Only `torrserver.exe`, the Windows program built from the source code in this repository. Docker images, Linux and Android command-line programs are not signed; check them against `SHA256SUMS` on the release page. The Android app is signed with the project's own key, because Android requires it; SignPath has no part in that. FFmpeg, x264 and BusyBox are part of the Docker images only: they are neither inside the Windows program nor signed.

## How a signed file will be made

Versions 3.0.0, 3.0.1, 3.1.0 and 3.2.0 were built on the maintainer's own machine and are not signed.

1. A release gets a version tag. GitHub Actions builds `torrserver.exe` from that tag on GitHub's own servers: [workflow](https://github.com/rustynail1355/torrserver-boost/blob/main/.github/workflows/windows.yml).
2. The same workflow starts the program in Windows and checks its name and version.
3. A person approves the signing request for each release by hand. Files built anywhere else are never signed.

## Team roles

| Role | Who |
|---|---|
| Committers and reviewers | [rustynail1355](https://github.com/rustynail1355) |
| Approvers | [rustynail1355](https://github.com/rustynail1355) |

Changes proposed by anyone else are reviewed by a committer before they are merged. Almost all of the code is written by AI on the maintainer's assignments; the maintainer is responsible for what is released.

## Privacy policy

The program has no telemetry, no advertising and no accounts, and sends nothing to the authors of TorrServer Boost. It is a torrent client, so it does talk to other computers.

**Works from the start:**

| Who sees the request | What for | How to turn it off in `torrserver.conf` |
|---|---|---|
| Trackers and peers of the torrents you open | downloading and sharing. They see your IP address and which torrent it is | do not open the torrent; `upload = no` stops sharing |
| DHT nodes, starting with `router.bittorrent.com`, `dht.transmissionbt.com`, `router.utorrent.com`, `dht.libtorrent.org` | finding peers without a tracker | `dht = no` in `[peers]` |
| GitHub, jsDelivr or raw.githack.com | downloading a public [list of trackers](https://github.com/ngosang/trackerslist), every 12 hours. These trackers are then asked about every torrent you open, private ones too | `list = no` in `[trackers]` |
| Your router | asking it to open a port for peers (UPnP) | `upnp = no` in `[peers]` |
| Devices on your home network | letting apps find the server, finding peers nearby | `discovery = no` in `[modules]`, `lpd = no` in `[peers]` |
| Public DNS servers (Quad9, Google, Cloudflare, OpenDNS) | only while the system's own DNS does not answer | `dns = system` in `[network]` |

**Only when you press “Check for a new version” on the page:** GitHub, to read the list of releases and to download the new version. The server never checks by itself.

**Only if you turn them on:** Telegram bot, search in Rutor, Jackett and Prowlarr, posters from TMDB, Media Station X. These services have their own privacy policies.

| Feature | Who it contacts |
|---|---|
| Telegram bot | Telegram, or the server you set |
| Rutor search | `releases.yourok.ru`: downloads the search database over plain HTTP; the search itself runs on your computer |
| Jackett, Prowlarr | the address you set |
| TMDB posters | `api.themoviedb.org`, `image.tmdb.org`, `imagetmdb.com` |
| Media Station X | the app on your TV opens `tsmsx.yourok.ru`; that site may send requests to the internet through the server. Posters by IMDb number come from `v2.sg.media-imdb.com` |

Torrents, watched marks, settings and logs stay on your computer. They are kept in the folder given in `--path`, or in the folder the program was started from. The log goes to the screen unless you set a file for it.

## Removing the program

There is no installer. On Windows, if you turned on starting at sign-in, turn it off in the menu of the icon near the clock first. Stop the program, then delete `torrserver.exe` and the folder given in `--path`, if you made that folder for the server only. If you started the program without `--path`, its files are next to other files in the folder it was started from: delete only the files the server made, such as `torrserver.conf`, `settings.json`, `secrets.json`, `viewed.json`, `peers.txt`, `torrserver.log`, the `torrserver.conf.last` and `torrserver.conf.before` copies, the `torrents` and `recent` folders, the `downloads` folder with the download list, and, after an update, `torrserver.prev.exe` and the `before-update` folder, which holds a copy of your passwords. If you set a log file, delete it as well. If you chose another folder for the disk cache, delete it too. If Windows asked about network access, the permission can be removed in the firewall settings.

## Reporting a problem

If a signed file looks wrong or harmful, write in [Issues](https://github.com/rustynail1355/torrserver-boost/issues) or to SignPath Foundation: support@signpath.io.

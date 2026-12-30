# TorrBoost manual

[Русский](manual.ru.md)

A full description of the server and every one of its settings. The same text is built into the program, so you do not need the internet to read it:

- on the server page — the “Manual” tab;
- as plain text — `http://server-address:8090/manual.md`, in Russian — `/manual.ru.md`;
- if the server does not start — the `torrserver --manual` command.

The manual inside the program is always from the same version as the server itself. GitHub has the newest one, and it may describe things you do not have yet.

## The essentials

TorrBoost downloads a torrent and passes the film to the player right away. You do not have to wait for the full download. It is [TorrServer](https://github.com/YouROK/TorrServer), written anew in Rust. The addresses and replies are the same, so an app made for TorrServer usually only needs the address of the new server.

| What | Where |
|---|---|
| Server page | `http://computer-address:8090`, on the same computer — `http://localhost:8090` |
| Settings file | `torrserver.conf` in the settings folder |
| Settings folder in Docker | `/opt/ts/config` inside the container |
| Settings folder on Linux, if installed with `install.sh` | `/var/lib/torrserver-boost` |
| Settings folder on Windows | the one named by the `--path` option; with a double click — next to the program |
| Log in Docker | `docker logs torrserver` |
| Log on Linux, service | `journalctl -u torrserver-boost` |
| Log on Windows with the icon by the clock | `torrserver.log` in the settings folder |

Three rules worth knowing right away:

- **Do not open port 8090 to the internet**, even with a password: without HTTPS the password travels as plain text. More in [Password and access](#password-and-access).
- **A typo in the settings file does not stop the server.** A line with an error gets the default value, and this can remove a protection. More in [A typo in the settings](#a-typo-in-the-settings).
- **It is easier to change settings on the page.** It will not let you save a wrong value, and it can undo the last change.

## Installation

The files are on the [releases](https://github.com/rustynail1355/torrboost/releases) page. In the examples `X.Y.Z` is the version number, put in your own.

| Device | What to download |
|---|---|
| Ordinary computer, mini PC, NAS on Intel or AMD | the file with `amd64` in its name |
| Raspberry Pi and other boards with a 64-bit system | `arm64` |
| Old 32-bit boards and Linux set-top boxes | `linux-armv7`, archive only, there is no Docker image |
| Android TV or set-top box | `torrserver-boost-mini-X.Y.Z-android.apk` |

There are two versions: the full one, TorrBoost, and a small one, TorrBoost Mini. If you are not sure which to choose, take the full one. How they differ — [TorrBoost Mini](#torrboost-mini).

### Docker

```
docker run -d --name torrserver --restart unless-stopped --log-opt max-size=10m --log-opt max-file=3 -p 0.0.0.0:8090:8090 -v torrserver-config:/opt/ts/config ghcr.io/rustynail1355/torrboost
```

- Docker picks the image for your CPU itself, Intel/AMD or 64-bit ARM. The small version is `ghcr.io/rustynail1355/torrboost-mini`, a particular number is `ghcr.io/rustynail1355/torrboost:X.Y.Z`, available from 3.3.0 on.
- No access to the registry: download `torrserver-boost-X.Y.Z-docker-amd64.tar.gz` from the release page, run `docker load -i` with that file and use the image name it prints.
- Do not remove `0.0.0.0:` before the port. Without it Docker opens the port over IPv6 too, and a stranger from the internet may look like a home device to the server.
- `-v torrserver-config:/opt/ts/config` keeps the settings and the list of torrents. Without this part they disappear together with the container.
- Disk cache: add `-v /path/on/computer:/cache` and put `place = disk`, `path = /cache` into the settings. The container user is the one who writes to this folder.
- Time in the log is GMT. For Moscow add `-e TZ=MSK-3`. The image does not know names like `Europe/Moscow`.

The same with `docker compose`. The `compose.yml` file is in the repository, in the [rust/docker/image](https://github.com/rustynail1355/torrboost/tree/main/rust/docker/image) folder.

```
mkdir -p config cache && sudo chown 1000:1000 config cache
docker compose up -d
```

Folder owner 1000 is required: in `compose.yml` the server runs as this user, not as root.

The `TS_…` variables are in [Launch options and variables](#launch-options-and-variables).

### Linux without Docker

One command, systemd is required:

```
curl -fsSL https://github.com/rustynail1355/torrboost/releases/latest/download/install.sh | sudo sh
```

Without internet: unpack the archive and run `sudo sh install.sh --local` in its folder.

| Command | What it does |
|---|---|
| `sudo sh install.sh --port 8097` | first install on another port, if 8090 is taken |
| `sudo sh install.sh --version X.Y.Z` | installs the named version |
| `sudo sh install.sh --fuse /srv/torrents` | shows torrents as a folder on this computer, needs the `fuse3` package |
| `sudo sh install.sh --lang en` | messages in English, `--lang ru` in Russian; without it, in the language of the system |
| `sudo sh install.sh rollback` | brings back the previous program |
| `sudo sh install.sh remove` | removes the program, settings and torrents stay |

- If you installed with one command from the internet and have no `install.sh` file, download it: `curl -fsSLO https://github.com/rustynail1355/torrboost/releases/latest/download/install.sh`.
- The service is called `torrserver-boost`: `sudo systemctl status torrserver-boost`, `sudo systemctl restart torrserver-boost`.
- It runs as its own user and does not see `/home`. Make the cache folder somewhere else and give it to the service: `sudo chown torrserver-boost /mnt/disk/cache`.
- If you shut the server down with the button on the page or the `/shutdown` address, the service will not come back up by itself. Start it: `sudo systemctl start torrserver-boost`.

Without a service: unpack the archive and run `./torrserver --path ~/torrserver`. The server works while the window is open.

Tested only in a Debian 13 container.

### Windows

1. Unpack the archive into a permanent folder, for example `C:\torrserver`.
2. Start `torrserver.exe` with a double click. An icon appears by the clock and the page opens.
3. To start the server together with Windows, choose “Start when I sign in to Windows” in the icon menu.

- Windows may warn about an unknown program, and an antivirus may take it for a harmful one: the file has no digital signature yet. You can check the file against `SHA256SUMS` on the release page.
- If Windows asks about network access, allow private networks. Otherwise the TV will not see the server.
- An ordinary window instead of the icon: `torrserver.exe --path C:\torrserver`.
- If you moved the program to another folder, turn autostart on again.
- While something is being watched, the computer will not fall asleep by itself. The screen may turn off.
- Track details need `ffprobe.exe`, transcoding needs `ffmpeg.exe`. Put them next to the program.

On a real Windows 11, starting and watching were tested, on one computer. The icon, autostart and sleep blocking — only through Wine.

### Android and TVs

1. Install `torrserver-boost-mini-X.Y.Z-android.apk`. Android 7 or newer is required.
2. Open the app once: without this Android will not allow autostart. The server starts by itself.
3. The address for the player is shown on the screen.

- Inside is TorrBoost Mini, so there is no DLNA, search or other modules.
- The port is changed on the same screen. If it is taken, the app offers a free one.
- After the device is switched on, the server starts by itself, unless you stopped it with the button. If it did not start, look for an autostart permission in the TV settings.
- With the screen off, the TV may cut the network for apps. Then the server stops answering until the screen is turned on.
- The `android-arm64` file is a command line program, not an app.

The app is experimental. Tested on one set-top box with Android 14.

### Build it yourself

You need Linux, Docker and git. In the `rust` folder of the repository: `./build.sh` — programs for all systems, `./build.sh docker` — the image, `./build.sh mini` — the small image. The results appear in the `out` folder. Details in [rust/README.md](https://github.com/rustynail1355/torrboost/blob/main/rust/README.md).

## First start

1. Open `http://computer-address:8090`. A computer address in a home network looks like this: `192.168.1.10`.
2. The page asks whether to turn on a password. If only you and your family use the server at home, you can answer “No, thanks”. To turn it on later: “Settings” → “Modules” → “Passwords”.
3. Paste a `magnet:` link or the address of a `.torrent` file into the field and press “Add”. For a file from your computer, use the “.torrent file” button or drag the file onto the page.
4. Wait until the list of files appears. This usually takes a few seconds.
5. Press “Watch” or “Link”. Open the copied link in a player, for example in VLC: “Media” → “Open Network Stream”.

For a first try take a popular torrent with more than a hundred seeders. With one or two seeders, the film may not play on any server.

### Check that everything is fine

“Settings” has a “Connection and disk space” section with a “Check” button. In 15 seconds it tells you whether the port for peers is open, whether the router and trackers answer, and whether there is enough space.

Peers are the people the server downloads the film from. The port for peers is a different one, not 8090. If it is closed, films still play, there are just fewer peers.

The page has several test buttons, and they test different things:

| Where | What it tests |
|---|---|
| on the torrent itself | how fast it downloads: 10 seconds at full speed, up to 2 GB |
| “Connection and disk space” | port, router, trackers, space |
| “Network to this device” | speed from the server to the phone or computer where the page is open |

### What a torrent has

| Button | What it does |
|---|---|
| “Watch” | opens the film right in the browser |
| “Link” | copies the file address for a player |
| “Playlist” | an `.m3u` file with all episodes, VLC and Kodi understand it |
| “Playlist from last watched” | the same, but starting from the last one watched |
| “Preload” | loads the beginning of a file so that the film starts at once |
| “Tracks” | which audio and subtitles the file has |
| “Close” | disconnects the peers, the torrent stays in the list |
| “Delete” | removes the torrent from the list together with its cache. If it is downloaded to files, it asks whether to [keep or erase them](#how-to-download) |

## Watching

### In the browser

Press “Watch”. Browsers do not understand every format: AC3 and DTS audio is often silent, H.265 video does not always play. What to do:

- open the “Link” in VLC or another player, it plays everything;
- or turn on the [transcode](#transcode--transcoding-for-the-browser) module: it converts the audio into one the browser understands.

Tested in Chrome. Firefox, Safari and iPhone were not tested.

### In a player on a computer or phone

Any player that opens a network address will do: VLC, mpv, MPC-HC, Infuse. Copy the “Link” and open it. To get a button for your player on the page, choose it: “Settings” → “This page” → “Another player button”.

### On a TV

There are four ways, start with the first one that suits you:

1. **An app for TorrServer** on the TV or set-top box: Lampa, Kodi with an add-on, TorrServe. Enter the server address in it.
2. **DLNA**, if the TV can open “media servers”. Turn on the [dlna](#dlna--the-tv-sees-torrents-by-itself) module. No app needed.
3. **Media Station X**, an app for Samsung, LG and others. The [msx](#msx--media-station-x) module.
4. **Your own server right on an Android box**: [Android and TVs](#android-and-tvs).

The heaviest 4K films take up to 130 Mbit/s. Many TVs connect by cable at only 100 Mbit/s, then 5 GHz Wi-Fi is faster. Check it: open the page in the TV browser and use “Network to this device”.

### Lampa

In the Lampa settings find the TorrServer section and enter the address: `http://192.168.1.10:8090`. If the server has a password, enter the user name and password there too.

- If Lampa is opened over `https://`, the browser may not let it reach the server over `http://`. Then open Lampa over `http://` or turn on the [https](#https--encryption) module.
- No sound — turn on the [transcode](#transcode--transcoding-for-the-browser) module or choose an external player in Lampa.
- Subtitles and voice-overs that sit in the torrent as separate files are served by the [subtitles](#subtitles--external-subtitles-and-audio) module.
- The sites of some Lampa copies are blocked from the start, the list is in the [sitefilter](#sitefilter--site-blocking) module.

Checked against the Lampa code and its requests. The app itself was not run with this server.

### Kodi

Install an add-on for TorrServer and enter the server address and port in its settings. It also works without an add-on: open the playlist `http://192.168.1.10:8090/playlistall/all.m3u` in Kodi, it has all the torrents.

The add-ons were only checked against their code. Kodi was not tried with TorrBoost Mini.

### An app does not recognise the server

Some apps look at the version number and expect the regular TorrServer. TorrServer Adder and Melange do not connect, TorrServe on Android hides some of its buttons. Turn on “Settings” → “Server” → “Pose as the regular TorrServer”. No restart needed. In the file this is `as_torrserver = yes` in the `[server]` section.

## Cache and speed

The cache is the part of the film already downloaded. While it is not empty, the film plays, even if the peers vanished for a minute. The cache does not keep the whole film: old data is erased when space runs out. If you need the complete file, [download it](#downloading-whole-torrents).

### Memory or disk

| | In memory (`ram`) | On disk (`disk`) |
|---|---|---|
| Who it suits | most people | those who seek a lot or watch over slow internet |
| Size | usually 64 MB, no more than 60 % of memory | any, for example 20–50 GB |
| After a restart | lost | stays |
| What you risk | little reserve if the internet is unsteady | SSD wear, disk space |

Disk cache, in the settings file:

```
[cache]
place = disk
path  = /cache
size  = 20 GB
```

Both lines are needed, `place` and `path`. Without a folder the cache stays in memory. Give the folder as a full path, on Windows — `D:\cache`. In Docker it is a path inside the container.

### How much to set

An hour of a 4K film at 80 Mbit/s takes about 36 GB, an hour of ordinary Full HD at 10 Mbit/s — about 4.5 GB. A 64 MB cache is 6 seconds of such 4K or 50 seconds of Full HD. On good internet this is enough. If the film stops although the internet is on average faster than the film, raise the cache to 512 MB or move it to disk.

An example. A device has 2 GB of memory. You wrote `size = 4 GB`. The server takes 60 % of memory, about 1.2 GB, and says so in the log. On a TV box with 2 GB of memory it is better to set no more than 256 MB: the player needs memory too.

### The film takes long to start

Check the `preload` line: how much of the cache to fill before the start. With a 20 GB cache and `preload = 50%` the server first downloads 10 GB. Set `1%` or delete the line: then no more than 32 MB is downloaded before the start.

### Speed by buffer

Usually the server downloads at full speed. If this slows down the rest of the internet at home, there are two ways.

**Simple:** a ceiling for everything, `max = 50 Mbit` in the `[speed]` section.

**Smart:** download fast while there is little film ahead, calmly when there is a lot.

```
[vars]
internet = 100 Mbit

[speed]
until 5 min  = 0.7 * internet
until 10 min = 0.5 * internet
then         = 1.5 * bitrate
```

How this works with a 20 Mbit/s film and 100 Mbit/s internet:

| Buffer ahead | Speed |
|---|---|
| up to 5 minutes | 70 Mbit/s |
| 6 minutes | 60, a smooth transition |
| from 7 to 10 minutes | 50 |
| from 12 minutes, until the cache is full | 30: one and a half times the film bitrate |

- The buffer is limited by the cache. Ten minutes of such a film is about 1.5 GB. With a 64 MB cache the second threshold is never reached.
- If the player is already waiting for data, the rules do not get in the way: only `max` applies.
- An error in one rule turns all the rules off, and the server downloads at full speed.

### Uploading to others

Like any torrent client, the server gives others what it has downloaded. You can turn this off with the line `upload = no` in the `[peers]` section, but then many will stop giving to you too. A softer way is to limit it: `upload = 10 Mbit` in the `[speed]` section.

### Port for peers

The server asks the router to open the port by itself. If the router cannot do that, open the port by hand:

1. Write a number: `port = 50000` in the `[peers]` section.
2. On the router forward port 50000, TCP and UDP, to the address of this computer.
3. In Docker open it there too: `-p 50000:50000/tcp -p 50000:50000/udp`.
4. Restart the server and press “Check” in the “Connection and disk space” section.

If your provider does not give you a public address, forwarding will not help. It does not stop you from watching.

## Downloading whole torrents

A film or a season can be downloaded as ordinary files. They play from the disk without the internet, and other programs can see them. This works in TorrBoost Mini too.

### How to turn it on

Set the folder: “Settings” → “Download” → “Folder”. Or with a line in the file:

```
[download]
path = /films
```

- The folder must already exist, the server does not create it. This is on purpose: if the disk is not connected, the files will not end up on the system disk by mistake.
- The server needs permission to write to it.
- In Docker you also have to give the folder to the container: add `-v /srv/films:/films` to the run command, and write `/films` in the setting.
- An empty line means downloading is off.

Without a password anyone on the home network can change this folder and write a file to any place the server may write to. If you have guests or devices you do not trust at home, [turn on the password](#turn-on-a-password).

### How to download

| What you need | What to press |
|---|---|
| the whole torrent | “Download all” at the torrent |
| a few episodes | the “Downloads” tab: paste the link and tick the files |
| to stop for a while | “Pause”, then “Resume” |
| to check that the files are intact | “Verify files”: damaged parts are downloaded again |
| to remove it from the list and keep the files | “Remove”, then “Remove, keep finished files” |
| to remove it together with the files | “Remove”, then “Delete from disk”. They cannot be brought back |

- “Remove” erases an unfinished file in any case.
- If the disk with the files is disconnected, “Remove” refuses: they cannot be erased. Connect it, or press “Remove from the list only”, and the files stay on the disk, while downloads from this folder that have not started are paused.
- Watching comes first. The server downloads and seeds only when whoever is watching has data in reserve. If the “Downloads” tab says that a download is paused or slowed down because someone is watching, it is not a fault: it continues by itself, and the page does not show the time left meanwhile.
- You can watch while the torrent is still downloading.
- “Delete” on the page of a torrent cancels its download too. If something is on the disk, it asks first: “Delete, keep the files” or “Delete together with the files”. Unfinished files are erased in any case; if there are no finished ones, the first choice is not offered. Only the files of this torrent are erased, everything else in the folder is left alone. A finished file that you unticked earlier stays too.
- “Delete all torrents” in the settings works the same way: one question for all of them. If the disk with the files of some torrents is disconnected, those stay in the list and the rest are deleted; the page names them and offers to remove them from the list only.
- If you delete a torrent in Lampa, the bot or another app, the download is not cancelled and the files stay. Cancel it on the “Downloads” tab.
- The server still gives what it downloaded to others: until it has given the same amount or until a day has passed, whichever comes first. Change this with the [`seed_ratio`](#download-seed_ratio) and [`seed_time`](#download-seed_time) lines.
- A power cut may lose up to 30 seconds of the download; they are downloaded again.

### The queue

Three torrents download at once, the rest wait. The “To top”, “Up” and “Down” buttons at a torrent on the “Downloads” tab change the order. “To top” starts the download right away, and the last of those that were downloading waits instead.

- A dead torrent does not hold up the others. If there is no data for five minutes, the next one gets the place, and the server comes back to this one in half an hour and tries again.
- A `magnet:` link has no list of files until at least one seeder is found. Such a download joins the list at once. When the description arrives, all files are downloaded, and you can untick the ones you do not need.
- You can untick a file while downloading. Unfinished data is erased, a finished file stays on the disk. You cannot tick such a finished file again while it is still in the folder.
- An unfinished file has the same name as a finished one, and a player will show it as complete. To tell them apart, turn on [`part`](#download-part).

How many to download at once, the speed limit and the times are in the [Download](#download) section.

### The download has stopped

| What you see | Why | What to do |
|---|---|---|
| “no download folder is set” | the `path` line is empty or has a typo | write the full path |
| “no folder, is the disk connected?” | the disk was disconnected or the folder was renamed | bring it back, the server continues by itself |
| “folder … has no started files, is the disk connected?” | the folder is there but empty: the disk is not connected in its place | connect it, the server continues by itself. If you deleted the files yourself, remove those torrents from the list |
| “not enough space” when adding | the files do not fit together with the queue and the reserve | free some space or tick fewer files |
| “the disk is running out of space” | less is free than `free` asks for | free some space: it continues when 256 MB more than the reserve is available |
| “no data, next try in …” | nobody is seeding | wait: the server comes back to it by itself. If it stays that way, find another torrent |
| “queued” | all places are taken, usually three | wait, press “To top” or increase [`active`](#download-active) |
| “this file already exists” | the folder has a file with the same name, and the server does not overwrite files that are not its own | move it or change the folder |
| “this file is already being downloaded with the torrent …” | two torrents have the same file names | wait for the first one and move its files away |
| the files are missing from the disk | they were deleted or changed by another program | “Verify files” downloads them again |

If a finished file is replaced by another one of the same length, the server will not notice. “Verify files” helps.

## Password and access

### Who the server lets in

Right after installation the server has no password, but it lets in only the home network: addresses like `192.168.…`, `10.…`, `172.16.…`–`172.31.…` and the same kind of IPv6 addresses. Everyone else gets 403.

To let someone else in, list the networks in the `allow` line of the `[server]` section. Your list replaces the usual one, so include the home network too:

```
[server]
allow = 192.168.1.0/24, 100.64.0.0/10
```

The second network in the example is Tailscale addresses: the server does not count them as home ones.

### Turn on a password

On the page: “Settings” → “Modules” → “Passwords”, enter a user name and password. It works at once. Enter the same name and password in Lampa, Kodi and other apps.

In the file:

```
[modules]
password = yes

[password]
user     = admin
password = "my #1 password"
```

Quotes are needed if the password has a space or a `#` sign. More users go into the `accs.db` file next to the settings: `{"masha": "password1", "petya": "password2"}`. Everyone has the same rights.

### What the password does not cover

- **Watching torrents already added.** TVs and players cannot ask for a password, so a film from the list opens by its link without one. You need to know the torrent hash, and the list will not show it.
- **DLNA.** The TV sees the torrents without a password. Who they are shown to is set by the `allow` line of the `[dlna]` section.
- **The FUSE folder and the Telegram bot.** The bot has its own list of allowed people.
- **The server version** (`/echo`) and **this manual.** The manual holds only general text: none of your settings or torrents are in it.

### Forgot the password

You cannot look it up, only set a new one.

1. In the `torrserver.conf` file, `[modules]` section, write `password = no`.
2. Restart the server, open the page and set a new password: “Settings” → “Modules” → “Passwords”.

Deleting the line is not enough: while a password is written somewhere, the server asks for it. Only the words `no`, `n`, `off`, `false`, `нет` turn it off. If the password is turned on by the Docker variable `TS_HTTPAUTH`, remove it.

### Access from the internet

The safest way is not to open the server at all, but to get into your home network through a VPN: WireGuard, Tailscale or the one built into the router. The server will not ask you to set up anything except the `allow` line with the addresses of this VPN.

If there is no way without an open port:

1. Turn on a password.
2. Turn on [https](#https--encryption) and open only its port, 8091, to the outside. Do not open port 8090.
3. If there is a reverse proxy or Docker in front of the server, do not rely on `allow`: a stranger may reach the server from the proxy's home address. Restrict access in the proxy itself.
4. If DLNA is on, set `allow = home` for it.

### Other people's sites

A site open in a browser in your home can talk to the server. Lampa works this way. So other sites are allowed to see the list and add torrents, but not to delete torrents or change settings. Through the server such a site can also reach devices in your network, and with Jackett search turned on, see its key. If this matters, turn on a password or block the sites in the [sitefilter](#sitefilter--site-blocking) module.

## VPN and proxy

### The most reliable way

Send the whole server through the VPN: for example, a Docker container in the network of the VPN container (`network_mode: "container:name"`). Then nothing goes around the VPN. Everything below covers only a part.

### Bind downloads to the VPN address

Enter the address the VPN gave to this computer, and any free port:

```
[network]
listen = 10.8.0.2:50000
```

- If this address is missing (the VPN is not up), the server does not download, the page works and shows the reason. When the address appears, the server restarts by itself.
- Calls to peers and requests to trackers go from this address.
- **These go past it:** site name lookups (DNS), all modules, downloading `.torrent` files by link and the tracker list.
- **A typo is dangerous.** A mistake in the address, an empty line, `:50000` without an address or the name `tun0` instead of an address — and the server downloads through all networks, past the VPN. Look at the log after editing.
- Not tested on a real VPN, only on a test bench.

### Proxy

```
[network]
proxy      = socks5://user:password@192.168.1.2:1080
proxy_mode = full
```

| What | `tracker` (default) | `peers` | `full` |
|---|---|---|---|
| http and https trackers, tracker list, `.torrent` files by link | proxy | proxy | proxy |
| Peers | direct | proxy | proxy |
| `udp://` trackers | direct | direct, they see your address | off |
| uTP, DHT, incoming, UPnP, discovery at home | work | off | off |
| Modules | direct | direct | do not go to the internet |

- Only `full` hides your address from trackers and peers completely. The price: fewer peers, search and posters do not work.
- An `https://` proxy is good only for `tracker`.
- With an error in the address the server works without a proxy, directly.
- It is better to enter the proxy password on the page: it goes into `secrets.json`, not into the shared file.
- If the proxy is in your network and allows access to home addresses, a harmful torrent can send a request to a home device through it. Block home addresses in the proxy itself.

## Modules

A module is an optional part of the server. A module that is off does not run in the background and takes no memory.

To turn one on: “Settings” → “Modules” → tick the box. It works at once. Or add the line `name = yes` to the `[modules]` section of the file, then a restart is needed. The module's own lines are in the section with its name, for example `[dlna]`. Changed from the page, they work at once; changed in the file, after a restart.

If a module did not start, the server keeps working, and the reason is written on the page under the module and in the log. The exception is [https](#https--encryption).

TorrBoost Mini has only `web` and `password`.

### `web` — web page

On the page: “Web page”. Default: on.

The page with torrents, settings and this manual. While it is closed, the server spends nothing on it. A page that is turned off can only be brought back in the file: `web = yes` and a restart. The manual as plain text, `/manual.md`, opens without the page too.

Your own translation is in the chapter [Translating into another language](#translating-into-another-language).

### `password` — password

On the page: “Passwords”. Default: off.

Asks for a user name and password. How to turn it on, what it protects and what it does not, and what to do if you forgot it — see [Password and access](#password-and-access).

The module turns on by itself as soon as a password is written. Only the words `no`, `n`, `off`, `false`, `нет` in the `password` line of the `[modules]` section turn it off. If it is on but no password is set anywhere, the server lets nobody in and says so in the log.

#### `[password] user`

On the page: “User name”. Default: `admin`.

The name for signing in. No colon.

#### `[password] password`

On the page: “Password”. Default: not set.

The password itself. If it has a space or `#` inside, put it in quotes: `password = "my #1"`. Without quotes, everything after `#` is treated as a comment. The line `password = no` in this section is the password “no”, not a refusal of a password. A password entered on the page is stored in `secrets.json`; a line in the file takes priority.

#### `[password] open_search`

On the page: “Search without a password”. Default: `no`.

`yes` — torrent search is open to those who do not know the password too. Needed by a few apps that cannot send the password when searching.

### `viewed` — watched marks

On the page: “Watched marks”. Default: on.

Remembers which episodes were already opened. The mark is set by any player that opened the file. It is kept for 30 days after the last viewing; the [viewed_days](#server-viewed_days) line changes this. The marks are stored in the file `viewed.json`.

### `discovery` — network discovery

On the page: “Network discovery”. Default: on.

Apps find the server by themselves, no need to type an address. It works over the Bonjour (mDNS) protocol, UDP port 5353. The whole home network sees the server's name, address and version. In Docker with the usual network (without `network_mode: host`) the server will most likely not be found: Docker does not let such packets out.

Not tested on real phones and TVs.

#### `[discovery] name`

On the page: “Name on the network”. Default: not set.

The name apps see the server under. Empty means the name set in an app, and if there is none, `TorrServer: computer name`.

### `dlna` — the TV sees torrents by itself

On the page: “DLNA”. Default: off.

The TV shows the server in its list of sources next to USB. No app is needed. The files of a torrent appear when you go into it.

- You need UDP port 1900 and a TCP port from 9080–9179, the first free one.
- In Docker you need the line `network_mode: host`, otherwise the TV will not see the server.
- The TV and the server must be in the same network. Guest Wi-Fi will not do.
- **There is no password.** If the server is open beyond your home, set `allow = home`.

Not tested on a real TV.

#### `[dlna] name`

On the page: “Name on the TV”. Default: not set.

The name on the TV screen. Empty means the name set in an app, and if there is none, `TorrServer: computer name`.

#### `[dlna] allow`

On the page: “Who may see it”. Default: `all`.

Who to show torrents to: `all` — everyone the server lets in, `home` — the home network only, or a list: `192.168.1.20, 192.168.2.0/24`. It does not affect the page and apps. With a mistake in the line it is `all`, so everyone the server lets in will see the torrents.

### `subtitles` — external subtitles and audio

On the page: “External subtitles and audio”. Default: on.

Gives apps, for example Lampa, the subtitles and voice-overs that are separate files in the torrent. What is inside the film itself, the player finds without this module. Voice-overs were not tested in Lampa itself.

### `mediainfo` — track details

On the page: “Track details”. Default: on.

Codec, audio, subtitles, duration — for apps and for the “Tracks” button. Not needed for watching. It requires the `ffprobe` program: Docker has it, on other systems install `ffmpeg` or put `ffprobe` next to the server.

### `transcode` — transcoding for the browser

On the page: “Video transcoding”. Default: off.

Needed if you watch in a browser or Lampa and there is no sound. It converts AC3, DTS and other audio to AAC, which is easy. Video is usually passed as it is. It requires the `ffmpeg` and `ffprobe` programs: Docker has them.

Converting the video itself loads the processor heavily. HDR in 1080p takes about eight cores, and an ordinary computer cannot keep up with 4K HDR. Try an external player first.

Tested in Chrome. Lampa, a graphics card and `ffmpeg` on Windows were not tested.

#### `[transcode] convert`

On the page: “Video to convert”. Default: not set.

Which video to convert to H.264, separated by commas: `h264`, `h265`, `av1`, `vp9`, `vp8`, `avi`, `hdr` or `no`. Empty means as set by the app, usually none. An example for a browser without H.265: `convert = h265`.

#### `[transcode] keep_audio`

On the page: “Sound to keep”. Default: `no`.

Which audio to leave alone because your browser plays it itself: `ac3`, `eac3`, `opus`, `flac`, `mp3`. AAC is never changed.

#### `[transcode] bitrate`

On the page: “Video quality”. Default: `10000`.

Video quality in kbit/s, from 100 to 200000. It only applies when video is being converted.

#### `[transcode] audio_bitrate`

On the page: “Sound quality”. Default: `256`.

Audio quality in kbit/s, from 16 to 1024. For multichannel audio twice as much is taken.

#### `[transcode] audio_channels`

On the page: “Sound channels”. Default: `0`.

How many audio channels, from 0 to 8. `0` — as in the film, `2` — stereo: choose it if you cannot hear speech in quiet scenes.

#### `[transcode] gpu`

On the page: “Graphics card”. Default: `yes`.

Convert video on the graphics card. If that fails, the server switches to the processor by itself and says so in the log. The Docker image does not use the graphics card: it has no drivers.

#### `[transcode] fast`

On the page: “Faster but worse”. Default: `no`.

`yes` — faster, but the picture is worse. For a weak processor.

#### `[transcode] subtitles`

On the page: “Subtitles”. Default: `yes`.

Show subtitles in the browser player.

#### `[transcode] max`

On the page: “Viewers at once”. Default: `4`.

How many viewers can watch with transcoding at the same time, from 1 to 16. Each one takes processor time.

### `sitefilter` — site blocking

On the page: “Site blocking”. Default: on.

Does not answer pages of the sites on the list: they get error 403 `Banned`. It does not affect peers. Thirteen sites are blocked right away while the module is on: abhq.ru, abmsx.tech, akter.black, bylampa.online, lampa.click, lampa.land, lampa1.ru, line.pm, nnmtv.pw, tvigl.info, uspeh.sbs, usph.xyz, xabb.ru.

On the page the module has three more lists, including “Allow only these addresses”. Be careful: if your device is not in it, the page will close for you too. You can fix this in the file `settings.json`, section `waf`, with the server stopped.

#### `[sitefilter] sites`

On the page: “Also block”. Default: not set.

Which sites to block besides these thirteen, separated by commas: `example.com, example.org`. Subdomains are blocked together with the site, no asterisk needed.

### `search_rutor` — search in the Rutor database

On the page: “Search: Rutor”. Default: off.

Searches torrents by title right on the page and in apps. It downloads the database to disk, about 280 MB, and updates it every 3 hours. After the first turning on you can search in a minute or two. The database comes without encryption: your provider sees that you download it. With a proxy in `full` mode the database is not updated.

### `search_torznab` — search through Jackett and Prowlarr

On the page: “Search: Jackett, Prowlarr”. Default: off.

Searches your trackers. You need your own Jackett or Prowlarr, these are separate programs.

1. Add trackers in Jackett and copy the API key at the top of its page.
2. Enter the address and the key on the server's page.
3. Press “Test speed” in the “Search servers” list. You should see “The server responds and the key works.”

If the server runs in Docker, `localhost` in the address is the container itself. Enter the address of the computer with Jackett: `192.168.1.10`. Not tested with a real Jackett.

#### `[search_torznab] url`

On the page: “Jackett or Prowlarr address”. Default: not set.

The address. To search all Jackett trackers at once: `http://192.168.1.10:9117/api/v2.0/indexers/all/results/torznab`.

#### `[search_torznab] key`

On the page: “API key”. Default: not set.

The API key. Search will not start without it. A website open in a browser in your home may see this key in the search results.

#### `[search_torznab] categories`

On the page: “Where to search”. Default: `5000,2000`.

Where to search: `2000` — movies, `5000` — TV shows, `all` — everywhere. If it does not find something that is surely there, set `all`.

### `tmdb` — posters

On the page: “Posters from TMDB”. Default: off.

Looks for a poster in the themoviedb.org database when you add a torrent. The key is free: [TMDB settings](https://www.themoviedb.org/settings/api), the “API Key” line, not the “Access Token”. To see posters in the list, turn them on in the “This page” section. Not tested with a real TMDB.

#### `[tmdb] key`

On the page: “API key”. Default: not set.

The API key. Apps in your network can get it from the server, TorrServer works the same way.

#### `[tmdb] url`

On the page: “TMDB address”. Default: `https://api.themoviedb.org`.

The address of the database. Change it if the usual one does not open and there is a mirror.

#### `[tmdb] images`

On the page: “Picture address”. Default: `https://image.tmdb.org`.

Where to take pictures from. The browser downloads them, not the server.

#### `[tmdb] images_ru`

On the page: “Picture address for Russian search”. Default: `https://imagetmdb.com`.

The same for searching in Russian.

### `https` — encryption

On the page: “HTTPS”. Default: off.

Opens a second port where the page and the password travel encrypted. No restart is needed. The server makes its own certificate, for a year, and renews it itself. A browser will warn you about such a certificate: download it with the “Download” button and add it to the trusted ones on your computer. Phones and TVs usually do not accept it.

To let the TV play over the plain port while everything else goes over HTTPS:

```
[modules]
https = yes

[https]
redirect   = yes
http_media = yes
```

**If HTTPS did not start** and you asked for `redirect`, `only` or launched with the `--ssl` option, the server will not start at all. This is on purpose, so that the password is not sent in the open. The reason is in the log. A common one: `http_media` is on without `redirect`, or together with `only`, or the HTTPS port equals the plain one. To turn it off for a while: `https = no` in `[modules]`.

Not tested on real TVs and phones.

#### `[https] port`

On the page: “HTTPS port”. Default: `8091`.

The HTTPS port, from 1 to 65535. It must not be the same as the plain one. In Docker, open it there too; the numbers outside and inside must be the same.

#### `[https] cert`

On the page: “Certificate file”. Default: not set.

Your own certificate, the full path to a PEM file. It is set together with `key` and only in the settings file. The page has an “Upload your own” button, which is more reliable. If there is no file, the server takes the certificate it made itself.

#### `[https] key`

On the page: “Key file”. Default: not set.

The key to the certificate, full path. Do not show it to anyone.

#### `[https] redirect`

On the page: “Redirect to HTTPS”. Default: `no`.

The plain port sends everyone to HTTPS.

#### `[https] http_media`

On the page: “Video without HTTPS”. Default: `no`.

Together with `redirect`: keep video and playlists on the plain port too. Without `redirect`, HTTPS will not start with this line.

#### `[https] only`

On the page: “Close the plain port”. Default: `no`.

Close the plain port completely. You will have to open the page at the new address, and old links in players will stop working. It cannot be used together with `http_media`.

### `watch_folder` — a folder with .torrent files

On the page: “.torrent folder”. Default: off.

Put a `.torrent` file into the folder and the torrent appears in the list. **The file itself is deleted from the folder.** Files that were there before you turned the module on are not touched: copy them in again.

#### `[watch_folder] path`

On the page: “Folder”. Default: not set.

The folder, full path. It is set only in the file. The server must have the right to delete from it. The `torrents` folder inside the settings folder will not do, it is for the server's own use.

### `webdav` — torrents as a network folder

On the page: “Network folder (WebDAV)”. Default: off.

The address is `http://192.168.1.10:8090/dav`, read only. It suits programs that can use WebDAV: Infuse, Kodi, rclone. With a password on, it is protected by it. Windows Explorer and macOS were not tested.

### `fuse` — torrents as a folder on disk

On the page: “Torrent folder (FUSE)”. Default: off.

Linux only. Torrents are seen as ordinary files, and any program on this computer can open them. **There is no password.** The `fuse3` package is needed. For a service the easiest way is: `sudo sh install.sh --fuse /srv/torrents`.

In Docker you need root and the lines `--device /dev/fuse --cap-add SYS_ADMIN --security-opt apparmor=unconfined`. This removes part of the container's protection.

#### `[fuse] path`

On the page: “Folder”. Default: not set.

An empty folder, full path. If it does not exist, the server creates it. It is set only in the file.

### `telegram` — bot

On the page: “Telegram bot”. Default: off.

Add torrents and control the server with messages. No port needs to be opened: the server asks Telegram itself.

1. In Telegram, send the bot @BotFather the command `/newbot`, it will give you a key.
2. Enter the key on the page and turn the module on.
3. Send your bot `/id`, it will reply with your number.
4. In the file `tg.cfg` next to the settings, enter the number as a number, without quotes: `"WhiteIds": [123456789]`. No restart is needed.

While the list is empty, the bot only answers `/id`. Whoever is on the list can do anything, even delete all torrents: do not add strangers. If Telegram does not open for you, enter a proxy in the `Socks5` line in the same file.

The main commands: `/add` — add, `/list` — list, `/search` — find, `/link` — a link for the player, `/remove` — delete, `/help` — all the others.

Not tested with the real Telegram, only with a fake one.

#### `[telegram] token`

On the page: “Bot token”. Default: not set.

The bot's key. Whoever knows it controls the bot. If you showed it to someone by accident, revoke it at @BotFather with the `/revoke` command.

### `msx` — Media Station X

On the page: “Media Station X”. Default: off.

Torrents in the Media Station X app, available for Samsung, LG and other TVs. In the app, enter the start address `http://192.168.1.10:8090/msx/start.json`. The menu is taken from the site tsmsx.yourok.ru, so internet is needed. Not tested on a TV.

#### `[msx] sites`

On the page: “Trusted sites”. Default: `tsmsx.yourok.ru, msx.benzac.de`.

The sites of the app. They can go to the internet through your server and see the `folder` folder. Do not add unfamiliar ones.

#### `[msx] folder`

On the page: “My files folder”. Default: not set.

A folder with your films for the “My files” section, full path. It is set only in the file.

#### `[msx] remove`

On the page: “Remove torrents from the menu”. Default: `no`.

`yes` — “Remove” appears in the menu. If an app site is hacked, it will be able to erase your torrent list.

### `mcp` — access for an AI assistant

On the page: “Access for AI (MCP)”. Default: off.

An assistant that supports MCP (a way to connect programs to AI) can search, add and delete torrents and mark them as watched. The address for it is `http://192.168.1.10:8090/mcp`, type “Streamable HTTP”. If a password is on, the assistant needs the same user name and password.

- The assistant does not see the server's settings, keys and passwords through this address.
- **A torrent it has deleted cannot be brought back.** A line about it stays in the log.
- To let the assistant understand the server itself, give it the address `http://192.168.1.10:8090/llms.txt`. It opens without this module too.

Not tested with a real assistant.

### `api_docs` — API description

On the page: “API reference”. Default: off.

A page for developers: `http://192.168.1.10:8090/swagger`. Only the parts that are on are described. A short version is in the section [API for apps](#api-for-apps).

## Updating and going back

The server does not update itself and does not ask about new versions. You can check with a button: “Settings” → “Update” → “Check for a new version”. It then asks the [releases](https://github.com/rustynail1355/torrboost/releases) page on GitHub once.

### Updating with the button

| Where the server runs | What the button does |
|---|---|
| Windows or Linux, unpacked from the archive, and the server may write to the program folder | installs the new version itself |
| Linux, installed with `install.sh` | shows a command: only the administrator changes the program |
| Docker | shows which image to download and how to load it |
| Android | offers the `.apk` to download |
| the server may not write to the program folder | says which file to replace |
| your own build | suggests building the new version from source |

How the server updates itself:

1. It downloads the archive and checks the author's signature. If the signature is someone else's or the file is damaged, it refuses and nothing on the disk changes.
2. It waits until nobody has been watching for 10 seconds in a row. A forgotten pause holds it for 10 minutes at most. “Do not wait, interrupt playback” updates at once.
3. It copies the settings, passwords, torrent list and download list (without the films) to the `before-update` folder inside the settings folder.
4. It starts the new version as a trial. If that fails, the old version and the settings come back, and the page shows the reason.
5. If it works, the page opens again. The old program stays next to the new one as `torrserver.prev`.

**The new version is not installed because of a settings line.** This happens when it does not understand a line that protects the server and the old version did. Updating silently would leave you without that protection. These are the lines:

| Section | Lines |
|---|---|
| `[modules]` | `password` |
| `[password]` | `password` |
| `[server]` | `allow`, `listen` |
| `[network]` | `listen`, `proxy`, `proxy_mode` |
| `[dlna]` | `allow` |
| `[https]` | `only` |

The page and the log name the line and say what to do:

1. Correct it in `torrserver.conf` the way the new version understands it.
2. **Do not restart the server.** The old version will not understand the new line and after a restart will use the default value, which leaves you without this protection. While the server is running, the previous settings stay in effect.
3. Press the update button again.

If the update fails again, the `torrserver.conf` the server was running with comes back, and your edit stays in `torrserver.conf.bak`. Typos that were there before do not stop an update.

To go back to the old version: stop the server, move the new program away and rename `torrserver.prev` to `torrserver` (on Windows, `torrserver.prev.exe` to `torrserver.exe`). If the settings do not fit, copy the files from `before-update` back.

If a Windows computer was switched off in the middle of an update and `torrserver.exe` is gone, rename `torrserver.prev.exe` back.

### What to save before updating

Copy the whole settings folder while the server is stopped. The most important things in it:

| File | What is in it |
|---|---|
| `torrserver.conf`, `settings.json` | settings |
| `secrets.json`, `accs.db` | passwords and keys. Do not send them to anyone |
| the `torrents` folder | the torrent list |
| `viewed.json` | watched marks |
| the `downloads` folder | what is being downloaded and what is done. The films themselves are not in it |
| `tg.cfg`, `ssl`, `server.pem`, `server.key`, `blocklist` | the bot, certificates, blocked addresses, if you set them up |

There is no need to keep the `recent` folder, the `peers.txt` file, the search database in `modules` and the cache: the server will build them again.

### How to update and go back by hand

**Docker compose.** Stop and make a copy: `docker compose stop`, `sudo cp -a config config.old`. Then run `docker compose pull` and `docker compose up -d`. To go back: stop, write the previous number instead of `latest` in `compose.yml`, restore `viewed.json` from the copy, start.

**Docker run.** Get the new image: `docker pull ghcr.io/rustynail1355/torrboost`. Remove the container (`docker rm -f torrserver`) and create it again with the new image and the same `-v torrserver-config:…`. The settings are in the volume and will not be lost.

**Linux, service.** Repeat the install command. If the new version did not start, the installer brings back the previous one with its settings by itself. To go back later: `sudo sh install.sh rollback`. This command changes only the program, and the previous settings are in `/opt/torrserver-boost/prev/settings.tar`. Going back to 3.2.0, change a size in `preload`, such as `200 MB`, to a share, such as `1%`: 3.2.0 does not understand it and fills half of the cache before the film starts.

**Windows and Linux from the archive.** Stop the server (on Windows, “Exit” in the icon menu), copy the settings folder, replace the program. To go back, put the previous file and the copy back.

**Android.** Install the new file over the old one. The only way back to the previous version is to remove the app, and the settings and the list are lost with it.

The copy is needed because the previous version may not understand the new `viewed.json`. Then it sets it aside with the ending `.bad` and starts the marks over. Torrents and settings stay.

### Resetting settings

On the page: “Settings” → “Reset, delete and shut down” → “Restore default settings”. This button does not touch the port, addresses, access list, proxy and passwords, so that you do not lose access.

If the page does not open, reset everything, including passwords, with a command:

| System | Command |
|---|---|
| Docker run | `docker stop torrserver`, then `docker run --rm -v torrserver-config:/opt/ts/config IMAGE torrserver --path /opt/ts/config --reset-settings`, then `docker start torrserver`. Instead of `IMAGE` use the name from your run command |
| Docker compose | `docker compose stop`, then `docker compose run --rm torrserver torrserver --path /opt/ts/config --reset-settings`, then `docker compose up -d` |
| Linux, service | `sudo systemctl stop torrserver-boost`, then `sudo runuser -u torrserver-boost -- /opt/torrserver-boost/torrserver --path /var/lib/torrserver-boost --reset-settings`, then `sudo systemctl start torrserver-boost` |
| Windows | “Exit” in the icon menu, then `torrserver.exe --path C:\torrserver --reset-settings` |
| Android | only “Clear data” in the app settings, the torrent list is lost too |

Torrents, marks and the `accs.db` file stay. The previous settings are kept next to them with the ending `.bak`. The command for the Linux service is derived from the code and was not tested live.

### Moving from TorrServer

The torrent list and marks are not carried over: this server does not read or change the `config.db` database. The settings from `settings.json` are picked up if you point to the same folder. You can go back to TorrServer at any time. If you run both servers side by side, give them different ports and folders.

## The settings file

The file is called `torrserver.conf` and is in the settings folder. Save it in UTF-8 encoding.

```
[cache]
place = disk           # after the hash sign is a comment
path  = /cache
#ahead = 95%           # a hash at the start: the line is off, the default value is shown
```

If there is no file, create it yourself or change any setting on the page. A sample with all the lines is [torrserver.conf.example](https://github.com/rustynail1355/torrboost/blob/main/rust/torrserver.conf.example); in Docker it appears by itself. The comments are in English; there is [a Russian one](https://github.com/rustynail1355/torrboost/blob/main/rust/torrserver.conf.ru.example) too, and `install.sh` and the Android app take it if the system language is Russian, Docker takes it with the `LANG=ru` variable. A file you already have is never replaced.

### What you can write on the right

| What | Examples |
|---|---|
| Speed | `350 Mbit`, `40 MB/s`. `Mbit` is a million bits per second, 8 Mbit = 1 megabyte |
| Size | `45 GB`, `800 MB` |
| Time | `30 s`, `5 min`, `1 h`, `7 days` |
| Share | `70%` or `0.7` |
| Yes and no | `yes` and `no`, the first letter is enough. `1` and `0` do not work |
| Calculation | `0.7 * internet` |

Russian words work too: `50 мбит`, `45 гб`, `5 мин`, `да`, `нет`.

### What takes priority

1. A launch option or a Docker variable.
2. A line in `torrserver.conf`.
3. What is set in an app (`settings.json`).
4. The default value.

An app can change a line from the file, but only until a restart. Set a setting in one place, preferably in the file or on the page: they are the same thing, the page edits this file.

### When a change takes effect

From the page, at once. If a restart is needed, the page says so and shows the “Restart the server” button.

After editing by hand, restart the server. Without a restart, within a few seconds, only these take effect: `names`, `max_file`, `keep_position`, `merge_playlist`, `viewed_days`, `as_torrserver`, `keep_ends`, `proxy`, `proxy_mode`, the `[download]` section except `max`, and, if the `until` and `then` rules were already on, the `[speed]` section too, except `upload`.

| System | How to restart |
|---|---|
| Docker | `docker restart torrserver` |
| Linux, service | `sudo systemctl restart torrserver-boost` |
| Windows | in the icon menu “Stop the server”, then “Start the server” |
| Any | `curl http://localhost:8090/restart -H 'Content-Type: application/json' -d '{}'` |

### A typo in the settings

**One rule for all lines: the server starts, the line with the mistake takes its default value, the others work.** The log and the top of “Settings” say which line was not accepted and what was taken instead.

Why it is so: a typo in a small thing will not leave you without a film. The price: a typo can remove protection. After editing such lines, be sure to look into the log.

| Where the mistake is | What happens |
|---|---|
| `password` in `[modules]` | the password is asked only if it is set in `[password]` or on the page. If it is set nowhere, **the server is open** |
| the password is in the wrong section or written as `pasword` | the line does nothing. If there is no password anywhere else, **the server is open** |
| `listen` in `[network]` | **downloading goes through all networks, bypassing the VPN** |
| `proxy` | **downloading goes without the proxy, directly** |
| `proxy_mode` | only trackers go through the proxy, peers go directly |
| `allow` in `[dlna]` | everyone the server lets in will see the torrents |
| `allow` in `[server]` | lets in only the home network. Those listed beyond it lose access |
| `port` in `[server]` | 8090: the page opens on a different port than you expect |
| `port` in `[peers]` | a random port, port forwarding on the router stops working |
| `place` or `path` in `[cache]` | the cache is in memory, the size is from `size`, but no more than 60 % of memory |
| `size` in `[cache]` | 64 MB. A number without a unit, `size = 20`, is a mistake too |
| any `until` or `then` rule | all rules are turned off, full speed |
| `cert` or `key` in `[https]` | the server takes the certificate it made itself |
| one address in a list | the whole line takes the default value, not just this address |
| a section name, for example `[cahce]` | all lines under it are skipped |
| a line name, for example `sise` | the line is skipped. What is set in an app applies, then the default |
| the same line a second time | the first one applies |

The rule does not cover:

- **launch options and Docker variables**: with a mistake in them the server will not start and will write the reason;
- **correct but incompatible `[https]` lines**: for example, `only` together with `http_media`. See [https](#https--encryption);
- **edits on the fly**: if you save the file with a new mistake while the server is running, the file is not taken at all and the previous settings stay. After a restart the general rule applies.

### If the file gets damaged

| File | What it is |
|---|---|
| `torrserver.conf.bak` | the previous file, as it was before an edit from the page or a reset |
| `torrserver.conf.last` | the last settings the server started with |
| `torrserver.conf.before` | the previous whole file, if the new one broke off halfway |
| `….bad` | a file that could not be read |

At startup the server replaces an empty file with the last working one by itself. These copies may contain passwords: do not send them to anyone.

## All settings

Under each line it says what it is called on the page, the default value, what can be written and when a change takes effect. An automatic check compares this part with the program.

“At once” — both from the page and from the file. “From the page at once” — and after an edit in the file a restart is needed. Watching may stop for a few seconds then.

If you do not know what to touch, touch nothing: the default values suit most people. Most often people change the [cache size](#cache-size), the [speed limit](#speed-max) and the [password](#password-and-access).

### Your own values

#### `[vars]`

Numbers you give a name to, so you do not repeat them below. Any names, in Latin letters. Example: `internet = 100 Mbit`, and then `max = 0.7 * internet`. Needed mainly for the speed rules.

### Server

#### `[server] port`

On the page: “Port”. Default: `8090`. Allowed: from `1` to `65535`. Takes effect after a restart.

The port players and apps come to. Change it if 8090 is taken, for example by your old TorrServer. After the change, fix the address in all apps. In Docker change the port mapping too and keep the numbers outside and inside the same: the server builds links from them.

#### `[server] listen`

On the page: “Server addresses”. Default: `all`. Takes effect after a restart.

On which addresses of the computer to accept connections. `all` — on all of them. `127.0.0.1` — only from this same computer: the TV will not connect then. You can list several separated by commas: `192.168.1.10, 10.8.0.2`. Do not confuse it with `listen` in the `[network]` section, that one is for peers.

#### `[server] allow`

On the page: “Who may connect”. Default: `home`. Takes effect after a restart.

Who to let in. `home` — home networks. Your own list replaces the default one: `192.168.1.0/24, 10.0.0.5`. More in [Who the server lets in](#who-the-server-lets-in). The risk: forget your own network and you will not get in. The page warns about this, the file does not.

#### `[server] names`

On the page: “Own server names”. Default: not set. Takes effect at once.

The server's own names, if you open it not by address but as `tv.example.com`. Without this you get error 421 `unknown host name`. Home names like `nas` and `nuc.local` work anyway. Write them without `http://` and the port.

#### `[server] idle_timeout`

On the page: “Close when idle”. Default: `30 s`. Allowed: from `1 s` to `30 days`. Takes effect at once when changed on the page.

After how long to close a torrent nobody is watching. A closed one takes no memory and does not download, but takes a few seconds to open again. If you often come back to a film after a break, set `10 min`. A paused player usually keeps the connection, so for the server this is still watching.

#### `[server] responsive`

On the page: “Send video at once”. Default: `yes`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

`yes` — video goes to the player as soon as it is downloaded. Seeking takes about 0.3 s, but once in a while the picture may break up for a moment. `no` — only verified data: about 1.3 s and no glitches.

#### `[server] max_file`

On the page: “Largest file”. Default: `no`. Allowed: `no` or a size. Takes effect at once.

Do not serve files bigger than this size. Useful if the TV cannot cope with heavy ones: `max_file = 60 GB`.

#### `[server] keep_position`

On the page: “Remember playback position”. Default: `no`. Allowed: `yes` or `no`. Takes effect at once.

Remember the minute where you stopped. The app sends the position: Kodi with TorrSpy, Lampa. An ordinary player does not send it. The [viewed](#viewed--watched-marks) module is needed.

#### `[server] merge_playlist`

On the page: “Common playlist lists every file”. Default: `no`. Allowed: `yes` or `no`. Takes effect at once.

What is in the common playlist `/playlistall/all.m3u`. `no` — a list of torrents, `yes` — all files of all torrents right away in one list.

#### `[server] viewed_days`

On the page: “Days to keep watched marks”. Default: `30`. Allowed: from `0` to `36500`. Takes effect at once.

How many days to keep the watched mark and the stop position after the last viewing. `0` — forever, as in TorrServer.

#### `[server] read_only`

On the page: “Read only”. Default: `no`. Allowed: `yes` or `no`. Takes effect after a restart.

Write nothing: neither torrents nor settings. Handy for showing the server to guests. It can be turned off only in the file, nothing can be changed from the page any more.

#### `[server] as_torrserver`

On the page: “Pose as the regular TorrServer”. Default: `no`. Allowed: `yes` or `no`. Takes effect at once.

Introduce itself to apps as a regular TorrServer. Turn it on if an app does not recognise the server or hides buttons. It does not affect how the server works.

### Speed

#### `[speed] max`

On the page: “Download limit”. Default: `no`. Allowed: `no` or from `16 KB/s` to `2097151 KB/s`. Takes effect at once when changed on the page.

A common download limit for all torrents: `max = 50 Mbit`. Set it below the film's bitrate and the film will keep stopping. Heavy 4K needs up to 130 Mbit/s.

#### `[speed] upload`

On the page: “Upload limit”. Default: `no`. Allowed: `no` or from `0.01 Mbit` to `2097151 KB/s`. Takes effect at once when changed on the page.

A limit on uploading to others. If video calls lag while you are watching, set half of your plan's upload speed.

#### `[speed] until`

A speed rule: how fast to download while the film's buffer is below a threshold. `until 5 min = 0.7 * internet`. The threshold can also be set as a size: `until 4 GB = 300 Mbit`. There can be several rules, in ascending order. After them a `then` is required. On the page it is “Speed by buffer”. A worked example is in [Speed by buffer](#speed-by-buffer).

#### `[speed] then`

The last rule: the speed when the buffer is above all thresholds. `then = 1.5 * bitrate`, where `bitrate` is how much one second of this film takes. Do not set less than `1 * bitrate`: the buffer will start to melt.

#### `[speed] smooth`

On the page: “Smooth change”. Default: `2 min`. Allowed: from `0` to `1 h`. Takes effect at once when changed on the page.

Over how much buffer the speed changes smoothly from one rule to another. Has no effect without rules.

### Cache

#### `[cache] place`

On the page: “Where to keep it”. Default: `ram`. Allowed: `ram` or `disk`. Takes effect at once when changed on the page.

Where the downloaded part of the film is kept: `ram` — in memory, `disk` — on disk. A disk also needs a `path` line. Which to choose — see [Memory or disk](#memory-or-disk). In practice a change of place waits for a server restart.

#### `[cache] path`

On the page: “Folder on disk”. Default: not set. Allowed: a full path. Takes effect at once when changed on the page.

The folder for the cache, full path: `/cache`, `D:\cache`. The server puts its own folders there and does not touch other files. If it has no right to write, it takes the `cache` folder next to the settings and writes to the log. A change of folder waits for a restart.

#### `[cache] size`

On the page: “Size”. Default: `64 MB`. Allowed: from `32 MB` to `1024 TB`. Takes effect at once when changed on the page.

How much space to give to all torrents together. In memory the cache takes no more than 60 % of all memory: if you write more, the server takes 60 % and says so in the log. In Docker the container limit counts. On disk any size works; if space runs out, the server shrinks the cache itself. Examples are in [How much to set](#how-much-to-set).

#### `[cache] ahead`

On the page: “Share ahead”. Default: `95%`. Allowed: from `5%` to `100%`. Takes effect at once when changed on the page.

Which part of the cache goes ahead of the playback position. The rest is kept for quick rewinding. If you often rewind, use `80%`. At least 10 seconds of the film stay behind, if they fit.

#### `[cache] preload`

On the page: “Fill before start”. Default: `50%`. Allowed: from `0` to `100%` or a size, for example `200 MB`. Takes effect at once when changed on the page.

How much of the cache to fill before playback starts, if an app asks for preloading. Without this line, no more than 32 MB. Write a size, `200 MB`, or a share of the cache, `1%`; on the page the unit is chosen next to the number. A size does not change with the cache and never exceeds it. Your own number works as written: with a 20 GB cache and `50%` you would have to wait for 10 GB. Parts of a percent work too: `0.3%` of 45 GB is about 140 MB. TorrServer apps know only whole percents: instead of a size they see its share of the cache, at least 1. A half sent by an app does not count as your own number.

#### `[cache] clear_on_stop`

On the page: “Clear on close”. Default: `no`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

Erase the cache on disk when a torrent closes or the server stops. `no` — a film started yesterday continues from what is already downloaded.

#### `[cache] next_episode`

On the page: “Next episode”. Default: `32 MB`. Allowed: `no` or from `0` to `1 GB`. Takes effect at once when changed on the page.

How much of the next episode of the same torrent to download in advance, so that it starts at once. Without this line it works only with a [cache](#memory-or-disk) of 512 MB or more, in memory or on disk alike. Write the line yourself and it works with any cache; `no` turns it off completely.

The server begins the next episode when a minute of the current one is downloaded ahead, or, if the bitrate is unknown or the cache is small, when the cache is full. If less than 30 seconds are left, the current episode comes first again. It takes no more than an eighth of the cache: if not everything fits, it takes what does, first the beginning of the episode, then the end of the file, where the index may be. With a small cache this space is taken from the reserve of the current episode, and a heavy film may stall more often.

### Download

How to use it: [Downloading whole torrents](#downloading-whole-torrents).

#### `[download] path`

On the page: “Folder”. Default: not set. Allowed: a full path. Takes effect at once.

Where to put downloaded files, for example `/films` or `D:\Films`. The folder must exist. A new folder applies only to new downloads, the ones already started stay in the old one. A typo turns downloading off.

#### `[download] free`

On the page: “Keep free”. Default: `1 GB`. Allowed: `no` or from `0` to `1024 TB`. Takes effect at once.

How much space to always leave on the disk. If less is left, the download waits. With `no` the disk may fill up completely, and if the settings are on the same disk, the server will not be able to save them.

#### `[download] active`

On the page: “Download at once”. Default: `3`. Allowed: `no` or from `1` to `100000`. Takes effect at once.

How many torrents to download at the same time. `no` means all at once. On the test bench a film next to 50 downloads played without stalls and used 60 MB more memory than next to one. A weak router may not cope with that many connections: if the internet drops out, use a smaller number.

#### `[download] max`

On the page: “Speed limit”. Default: `no`. Allowed: `no` or from `16 KB/s` to `2097151 KB/s`. Takes effect at once when changed on the page.

A speed limit for all downloads together, for example `50 Mbit`. It does not affect watching. Use it so that downloads do not take up the whole home internet connection.

#### `[download] stalled`

On the page: “Wait for data”. Default: `5 min`. Allowed: `no` or from `5 s` to `30 days`. Takes effect at once.

How long to wait for data before giving the place to the next torrent. `no` means wait forever: then dead torrents may take all the places.

#### `[download] retry`

On the page: “Try again after”. Default: `30 min`. Allowed: from `5 s` to `30 days`. Takes effect at once.

How long until a torrent that had no data is tried again.

#### `[download] part`

On the page: “Mark unfinished files”. Default: `no`. Allowed: `yes` or `no`. Takes effect at once.

Add `.part` to the file name until the file is complete. Handy when Kodi or another player sees the folder: it will not take an unfinished file for a whole one. Applies only to new downloads.

#### `[download] seeds`

On the page: “Seed at once”. Default: `3`. Allowed: `no` or from `1` to `100000`. Takes effect at once.

How many finished torrents to give to others at the same time, the rest wait their turn. `no` means all.

#### `[download] seed_ratio`

On the page: “How much to seed”. Default: `1`. Allowed: `no` or from `0` to `100000%`. Takes effect at once.

How much to give to others after downloading. `1` is as much as was downloaded, `2` is twice as much, `no` means do not seed. The more people seed, the longer a torrent lives.

#### `[download] seed_time`

On the page: “No longer than”. Default: `24 h`. Allowed: `no` or from `1 min` to `3650 days`. Takes effect at once.

The longest time to seed. `no` means no time limit, then only `seed_ratio` decides. The time runs from the start of seeding: waiting for a place among `seeds` does not count, a pause does. An unpopular torrent may never be taken by anyone.

### Processor

#### `[cpu] cores`

On the page: “Cores to use”. Default: `all`. Allowed: `all` or from `1` to `1024`. Takes effect after a restart.

How many cores may be used. Set fewer if something else important runs on the computer. This applies to transcoding too.

### Peers

Peers are the people the server downloads the film from. To avoid connecting to certain addresses, put a file `blocklist` next to the settings, one range per line: `name:1.2.3.4-1.2.3.9`. It is read at startup.

#### `[peers] connections`

On the page: “Peers per torrent”. Default: `25`. Allowed: from `1` to `1000`. Takes effect at once when changed on the page.

How many peers to keep for one torrent. If there is not enough speed, the server takes up to twice as many itself. On a weak router a large number can cause dropouts.

#### `[peers] port`

On the page: “Incoming port”. Default: `auto`. Allowed: `auto` or from `1` to `65535`. Takes effect at once when changed on the page.

The port peers call. `auto` — any free one, a new one at each start. If you open a port on the router, enter a number: `50000`. This is not the page's port. A change waits for a restart. How to open it — see [Port for peers](#port-for-peers).

#### `[peers] upnp`

On the page: “Open the port for me”. Default: `yes`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

Ask the router to open the port by itself. Turn it off if you do not want programs to open ports on your router.

#### `[peers] upload`

On the page: “Share what you have”. Default: `yes`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

Share what is downloaded with others. Turn it off and many peers will stop sending to you too, and films may stop.

#### `[peers] tcp`

On the page: “TCP connections”. Default: `yes`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

Ordinary connections. Do not turn off together with `utp`: there will be nothing left to download over.

#### `[peers] utp`

On the page: “uTP connections”. Default: `yes`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

uTP connections, they give way to the rest of your internet traffic. Without them there are noticeably fewer peers.

#### `[peers] utp_buffer`

On the page: “uTP buffer”. Default: `4 MB`. Allowed: from `64 KB` to `256 MB`. Takes effect at once when changed on the page.

The receive buffer of uTP, so that data is not lost at high speed. If the log says the system gave less, raise its limit: `sudo sysctl -w net.core.rmem_max=4194304`. A change waits for a restart.

#### `[peers] dht`

On the page: “DHT”. Default: `yes`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

Look for peers without a tracker, through the common DHT network. Torrents from private trackers are not searched in it: you could get banned for that.

#### `[peers] pex`

On the page: “PEX”. Default: `yes`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

Learn about new peers from those already connected.

#### `[peers] lpd`

On the page: “Search at home”. Default: `yes`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

Look for peers in the home network. Useful if another computer at home has already downloaded the same thing.

#### `[peers] lpd_ipv6`

On the page: “Search at home over IPv6”. Default: `no`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

The same over IPv6. `ipv6 = yes` is needed too.

#### `[peers] ipv6`

On the page: “IPv6”. Default: `no`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

Connect to peers over IPv6. Turn it on if your provider gives it: there will be more peers. A change waits for a restart.

#### `[peers] encrypt`

On the page: “Encrypted only”. Default: `no`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

Encrypted connections only. Helps if your provider slows down torrents. There will be fewer peers, and the processor is busier.

#### `[peers] encrypt_incoming`

On the page: “Encrypt incoming peers”. Default: `no`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

Answer with encryption to a peer that calls by itself and can do both. It is harder for the provider to recognise a torrent, there are no fewer peers, but the processor is busier.

#### `[peers] plain_first`

On the page: “Call without encryption first”. Default: `yes`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

Call first without encryption, and with encryption if that was not accepted. The processor is less busy, but it is easier for the provider to recognise a torrent. Has no effect with `encrypt = yes`.

### Trackers

A tracker is a server that tells where the peers are.

#### `[trackers] mode`

On the page: “Shared trackers”. Default: `add`. Allowed: `add` or `replace` or `remove` or `keep`. Takes effect at once when changed on the page.

What to do with public trackers. `add` — add them to the torrent's trackers, `replace` — keep only the public ones, `remove` — remove all, `keep` — change nothing. Public trackers are asked about torrents from private trackers too; if your tracker forbids this, set `keep`.

#### `[trackers] list`

On the page: “Where the list comes from”. Default: `auto`. Takes effect at once when changed on the page.

Where to take public trackers from. `auto` — a ready list from the internet, `no` — do not download, or your own address `https://…`. The first 40 are taken.

#### `[trackers] extra`

On the page: “Your trackers”. Default: not set. Takes effect at once when changed on the page.

Your own trackers separated by commas: `udp://tracker.example.com:1337/announce`.

#### `[trackers] refresh`

On the page: “Refresh every”. Default: `12 h`. Allowed: from `1 min` to `30 days`. Takes effect at once when changed on the page.

How often to update the downloaded list.

### Known peers

The server remembers who sent fast, and who was silent or sent damaged data. It calls the fast ones first. There is usually no reason to change these lines.

#### `[known_peers] save`

On the page: “Remember peers”. Default: `yes`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

Keep this memory in the file `peers.txt`, so that films start faster after a restart too. The file has no torrent names. A change waits for a restart.

#### `[known_peers] good_speed`

On the page: “Good from this speed”. Default: `1 MB/s`. Allowed: from `16 KB/s` to `2097151 KB/s`. Takes effect at once when changed on the page.

From what speed a peer counts as good. On slow internet lower it, otherwise nobody will become good.

#### `[known_peers] good_queue`

On the page: “Ask a good peer for”. Default: `64`. Allowed: from `2` to `250`. Takes effect at once when changed on the page.

How many 16 KB blocks to ask a good one for at once. More means a faster ramp-up.

#### `[known_peers] dead_after`

On the page: “Bad after silences”. Default: `3`. Allowed: from `1` to `100`. Takes effect at once when changed on the page.

How many times a peer must stay silent to get into the bad ones.

#### `[known_peers] keep`

On the page: “Remember for”. Default: `7 days`. Allowed: from `1 h` to `365 days`. Takes effect at once when changed on the page.

How long to remember a peer. For bad ones the time doubles each time.

#### `[known_peers] keep_max`

On the page: “Remember at most”. Default: `90 days`. Allowed: from `1 h` to `3650 days`. Takes effect at once when changed on the page.

The time does not grow beyond this.

#### `[known_peers] dropped`

On the page: “Leave dropped peers for”. Default: `30 min`. Allowed: from `1 s` to `7 days`. Takes effect at once when changed on the page.

How long not to call one that was disconnected for sending slowly.

#### `[known_peers] size`

On the page: “Peers to remember”. Default: `300`. Allowed: from `1` to `100000`. Takes effect at once when changed on the page.

How many good and how many bad ones to remember, each counted separately.

### Network

#### `[network] proxy`

On the page: “Proxy”. Default: not set. Takes effect at once when changed on the page.

A proxy: `socks5://user:password@192.168.1.2:1080`. It can be `socks5`, `socks4`, `http` and `https`, the last one for trackers only. **With a mistake in the address the server downloads without the proxy.** More in [Proxy](#proxy).

#### `[network] proxy_mode`

On the page: “What goes through the proxy”. Default: `tracker`. Allowed: `tracker` or `peers` or `full`. Takes effect at once when changed on the page.

What to send through the proxy: `tracker` — trackers only, `peers` — peers too, `full` — everything. Only `full` can hide your address completely.

#### `[network] listen`

On the page: “Address for peers”. Default: `all`. Takes effect after a restart.

The address and port for peers, if the computer has several networks or a VPN: `10.8.0.2:50000`. **With a mistake in the line downloading goes through all networks, bypassing the VPN.** What is bound and what is not — see [Bind downloads to the VPN address](#bind-downloads-to-the-vpn-address).

#### `[network] public_ipv4`

On the page: “Public IPv4”. Default: `auto`. Takes effect after a restart.

The external address the server tells the trackers. `auto` and `no` — the tracker sees it itself. Enter it only if the tracker sees the wrong one.

#### `[network] public_ipv6`

On the page: “Public IPv6”. Default: `auto`. Takes effect after a restart.

The same for IPv6.

#### `[network] dns`

On the page: “DNS”. Default: `auto`. Takes effect after a restart.

How to find site addresses. `auto` — through the system, and if it does not answer, through fallback ones: Quad9, Google, Cloudflare, OpenDNS. `system` — through the system only. Or your own list: `9.9.9.9, 1.1.1.1`.

### Urgent blocks

The player is already waiting for data and a peer is slow: the server asks someone else for the same block. There is usually no reason to change this.

#### `[urgent] delay`

On the page: “Wait for a block”. Default: `0.15 s`. Allowed: from `0.02 s` to `5 s`. Takes effect at once when changed on the page.

How long to wait before asking a second one. Less means smoother, but more extra downloading.

#### `[urgent] window`

On the page: “Measure speed over”. Default: `2 s`. Allowed: from `0.5 s` to `1 min`. Takes effect at once when changed on the page.

Over what time to measure who is the fastest now.

#### `[urgent] copies`

On the page: “Ask at once”. Default: `3`. Allowed: from `1` to `10`. Takes effect at once when changed on the page.

How many peers to ask for one block at the same time.

### Log

#### `[log] file`

On the page: “Log file”. Default: not set. Allowed: a full path. Takes effect after a restart.

The log file, full path. Empty — to the screen, in Docker you can see it with `docker logs`. With the icon on Windows — `torrserver.log` in the settings folder.

#### `[log] requests`

On the page: “Request file”. Default: not set. Allowed: a full path. Takes effect after a restart.

The requests file: when, which device and what it asked for. Needed only for troubleshooting. It has no passwords, keys or links, but it has the addresses of your devices.

#### `[log] max_size`

On the page: “Space for the log”. Default: `100 MB`. Allowed: from `1 MB` to `1 TB`. Takes effect after a restart.

How much space the log may take, and the same for requests. Old entries are deleted.

#### `[log] stall_after`

On the page: “Record pauses from”. Default: `5 s`. Allowed: from `0.5 s` to `10 min`. Takes effect at once when changed on the page.

If the player waits for data longer than this, write the reason to the log. This line shows who is to blame: peers, disk or processor.

#### `[log] debug`

On the page: “Detailed log”. Default: `no`. Allowed: `yes` or `no`. Takes effect at once when changed on the page.

A detailed log: peers and speed every 10 seconds, open files, modules. Turn it on for the time you are looking for a fault.

### Fine tuning

The values were chosen by measurements. Change them only if you know why, and one at a time: then you can see what helped.

#### `[expert] connect_timeout`

On the page: “Wait for a peer”. Default: `20 s`. Allowed: from `3 s` to `2 min`. Takes effect at once when changed on the page.

How long to wait for an answer from a new peer. Over uTP, no longer than 15 s.

#### `[expert] handshake_timeout`

On the page: “Wait for a handshake”. Default: `8 s`. Allowed: from `1 s` to `1 min`. Takes effect at once when changed on the page.

How long to wait until a new peer introduces itself. Increase it on a very slow connection.

#### `[expert] half_open`

On the page: “Connect at once”. Default: `100`. Allowed: from `1` to `500`. Takes effect at once when changed on the page.

How many new peers to connect to at the same time. If everyone at home loses internet when a film is opened, the router cannot cope: set `20`.

#### `[expert] reserve`

On the page: “Spare addresses”. Default: `2000`. Allowed: from `50` to `10000`. Takes effect at once when changed on the page.

How many peer addresses to remember, connected ones included.

#### `[expert] repeat_after`

On the page: “Ask again after”. Default: `1 s`. Allowed: from `0.1 s` to `1 min`. Takes effect at once when changed on the page.

After how long to ask another peer for a block that has not arrived.

#### `[expert] start_queue`

On the page: “Ask a new peer for”. Default: `32`. Allowed: from `2` to `250`. Takes effect after a restart.

How many 16 KB blocks to ask an unknown peer for at once.

#### `[expert] trials`

On the page: “Places for new peers”. Default: `5`. Allowed: from `1` to `100`. Takes effect at once when changed on the page.

How many places to give to trying new peers when all are taken.

#### `[expert] top_share`

On the page: “Keep the fastest”. Default: `25%`. Allowed: from `1%` to `50%`. Takes effect at once when changed on the page.

What share of the fastest peers is never disconnected.

#### `[expert] top_min`

On the page: “Keep at least”. Default: `10`. Allowed: from `1` to `1000`. Takes effect at once when changed on the page.

And no fewer than this many, but no more than half of the connected ones.

#### `[expert] silent_after`

On the page: “Wait for a silent peer”. Default: `15 s`. Allowed: from `1 s` to `10 min`. Takes effect at once when changed on the page.

We ask and the peer is silent for this long — we look for a replacement.

#### `[expert] choked_after`

On the page: “Wait for permission”. Default: `30 s`. Allowed: from `1 s` to `1 h`. Takes effect at once when changed on the page.

The peer does not allow downloading for this long — we look for a replacement.

#### `[expert] prove_time`

On the page: “Trial time”. Default: `30 s`. Allowed: from `5 s` to `1 h`. Takes effect at once when changed on the page.

How long not to disconnect a new peer for being slow while it is showing what it can do.

#### `[expert] replace_every`

On the page: “Replace the slowest every”. Default: `2 s`. Allowed: from `0.1 s` to `10 min`. Takes effect at once when changed on the page.

Do not replace peers more often than this, even if there is not enough speed.

#### `[expert] ban_after`

On the page: “Bad pieces before a ban”. Default: `2`. Allowed: from `1` to `100`. Takes effect at once when changed on the page.

After how many damaged pieces to stop connecting to a peer.

#### `[expert] slow_down`

On the page: “Slow down over”. Default: `10 s`. Allowed: from `0.1 s` to `10 min`. Takes effect at once when changed on the page.

How fast to lower the speed under the `until` and `then` rules.

#### `[expert] speed_up`

On the page: “Speed up over”. Default: `2 s`. Allowed: from `0.1 s` to `10 min`. Takes effect at once when changed on the page.

How fast to raise it.

#### `[expert] player_gap`

On the page: “Wait for the player”. Default: `10 s`. Allowed: from `1 s` to `10 min`. Takes effect at once when changed on the page.

How long to wait for a player that closed the connection before deciding it has gone.

#### `[expert] keep_ends`

On the page: “Protect file ends”. Default: `8 MB`. Allowed: from `1 MB` to `64 MB`. Takes effect at once.

Do not push the start and end of a file of this size out of the disk: the film's index is there, and the player will not start without it. Each end is no more than an eighth of the cache.

## Launch options and variables

Options are rarely needed: everything is in the file too. An option takes priority over the file, and what it sets cannot be changed for good on the page. With a mistake in an option the server will not start. `torrserver --help` prints the full list.

| Option | What it does |
|---|---|
| `--path FOLDER` | the settings folder, usually the current one |
| `--port`, `--ip`, `--allow` | the same as `port`, `listen`, `allow` in the `[server]` section |
| `--httpauth` | ask for a password |
| `--ssl`, `--sslport`, `--sslcert`, `--sslkey` | HTTPS |
| `--force-https`, `--http-media`, `--https-only` | the same as `redirect`, `http_media`, `only`. `--ssl` is also needed |
| `--proxyurl`, `--proxymode` | proxy |
| `--torrentaddr ADDRESS` | address and port for peers |
| `--logpath`, `--weblogpath` | the log and requests files |
| `--rdb` | read only |
| `--ui` | open the page in a browser |
| `--tray` | an icon by the clock, Windows only. `--tray=no` — an ordinary window |
| `--as-torrserver` | introduce itself as a regular TorrServer |
| `--reset-settings` | reset the settings and exit |
| `--manual`, `--manual=ru` | print this manual in English or in Russian and exit |
| `--version` | version |
| `--help`, `--help=en`, `--help=ru` | help on the options. Without a language it uses the language of the system, or English if there is no translation |

The proxy password and the bot key are better passed in the `TS_PROXYURL` and `TS_TELEGRAM_TOKEN` variables than in options: options are visible in the process list.

### Docker variables

The names are the same as in TorrServer. A variable takes priority over the file.

| Variable | What it does |
|---|---|
| `TS_PORT`, `TS_IP`, `TS_ALLOW` | port, addresses, who to let in |
| `TS_CONF_PATH` | the settings folder, usually `/opt/ts/config` |
| `TS_HTTPAUTH=1` | ask for a password. Set the password itself too, otherwise nobody will get in |
| `TS_SSL_ENABLE=1`, `TS_SSL_PORT`, `TS_SSL_CERT_PATH`, `TS_SSL_KEY_PATH` | HTTPS |
| `TS_FORCE_HTTPS_ENABLE=1`, `TS_HTTP_MEDIA_ENABLE=1`, `TS_HTTPS_ONLY_ENABLE=1` | the same as `redirect`, `http_media`, `only` |
| `TS_PROXYURL`, `TS_PROXYMODE` | proxy |
| `TS_TORR_ADDR` | address and port for peers |
| `TS_PUBLIC_IPV4_ADDR`, `TS_PUBLIC_IPV6_ADDR` | external address |
| `TS_WEBDAV_ENABLE=1`, `TS_FUSE_PATH`, `TS_TORR_DIR`, `TS_TELEGRAM_TOKEN` | turn on their module |
| `TS_SEARCH_WA_ENABLE=1` | search is open without a password |
| `TS_MAX_SIZE` | file size limit in bytes |
| `TS_RDB=1` | read only |
| `TS_LOG_PATH`, `TS_WEB_LOG_PATH` | the log and requests files |
| `LANG` | `ru` — Russian comments in a new `torrserver.conf`, Russian `--help` and messages about options; otherwise English |
| `TZ` | time zone for the log: Moscow is `MSK-3` |

An unknown variable `TS_…` with the words AUTH, PASS, ALLOW, SSL or HTTPS in its name stops the startup: it may be a typo in a protection. About the others the server writes to the log and keeps working.

## Translating into another language

All texts are in plain text files, no programming is needed. Notepad will do.

1. Take the English file [en.txt](https://github.com/rustynail1355/torrboost/blob/main/rust/lang/en.txt) and name the copy after your language code: `de.txt` for German, `uk.txt` for Ukrainian.
2. In the `[language]` section write the name of the language: `name = Deutsch`.
3. Translate what is to the right of `=`. Change nothing on the left.
4. Save it as UTF-8.
5. Put the file into the `lang` folder next to `torrserver.conf`. Create the folder if it does not exist.
6. Reload the page and choose the language: “Settings” → “This page”. After each edit of the file just reload the page.

What not to translate:

- words in braces, `{size}` or `{1}`: the program puts a number or a name there. You may move them within the sentence;
- `\n`, which is a line break;
- the setting values `home`, `auto`, `all`, `yes`, `no`: they are typed into the file exactly like this;
- in the `[bot]` section, commands such as `/list`, emoji and marks such as `<b>`.

You do not have to translate everything: where a line is missing, the English text is shown. Start with the `[page]` section, it has what people see most.

A file in the `lang` folder changes only the page. The bot, the Windows icon, the Android app and error messages get the language when it becomes part of the program. Send the file to [Issues](https://github.com/rustynail1355/torrboost/issues). More details: [how to translate](https://github.com/rustynail1355/torrboost/blob/main/rust/lang/README.md).

This manual exists only in Russian and English. With any other language the page shows the English one.

## TorrBoost Mini

A small version from the same code: the server, the page, the password and this manual. It downloads films the same way, and the load while watching is the same. It is released as a Docker image and an Android app.

What it does not have: HTTPS, DLNA, search, transcoding, subtitles from separate files, watched marks, stop position, network discovery, network folders, the Telegram bot, posters, Media Station X, site blocking, access for AI assistants, API description.

- The `keep_position`, `viewed_days` and `open_search` lines have no effect in it.
- If you turn on in the file a module it does not have, the server works, and a line about it appears in the log.
- If you ask for HTTPS (`--ssl`, `redirect`, `only`), Mini will not start: working silently without encryption is not allowed.
- You can move to the full version with the same settings folder, the torrents stay.

## If something does not work

Look at the log first: it almost always gives the reason and some advice. Where to find it — [The essentials](#the-essentials). Then press “Check” under “Connection and disk space”.

### The page does not open from another device

- **`http://localhost:8090` opens on the same computer.** The firewall or Docker is in the way. Allow incoming connections on TCP 8090. In Docker, check that the command has `-p 0.0.0.0:8090:8090`.
- **It does not open there either.** The server is not running. Look at the log.
- **The devices are on different networks.** A guest Wi-Fi usually cannot see the home network.
- The `[server]` section has `listen = 127.0.0.1` — change it back to `all`.

### Error 403 `forbidden`

The address of the device does not look like a home one. This happens when you connect through a VPN, for example Tailscale. Add its network to `allow` in the `[server]` section together with the home one: `192.168.1.0/24, 100.64.0.0/10`. A restart is needed.

### Error 403 `Banned`

The [sitefilter](#sitefilter--site-blocking) module has stepped in: the site or address is on the blocked list. A common case is a copy of Lampa from one of the thirteen blocked sites. Open Lampa from another address or turn the module off.

### Error 421 `unknown host name`

You opened the server by a name of its own that it does not know about. Add the name to `names` in the `[server]` section. No restart is needed.

### Error 403 `forbidden for other sites`

Another site sent the command, or an address like `/shutdown` was typed right into the browser. Use the buttons on the server page. If the error appears on that page itself, turn off the ad blocker for this address: it hides where the request came from.

### It asks for a password and does not let you in

- The default name is `admin`.
- The screen says “The password is on, but no user is set” — add `password` to the `[password]` section and restart the server.
- A password with `#` or a space must be in quotes in the file.
- Forgot it — [Forgot the password](#forgot-the-password).

### The server does not start

| In the log | Why | What to do |
|---|---|---|
| `порт [::]:8090 не открыт` (port not open) | the port is taken, most often by a second TorrServer | stop it or change the port |
| `unknown option`, `a value is needed` | a typo in a launch option or a Docker variable | fix it, the list is in `--help` |
| `HTTPS не запустился` (HTTPS did not start) | the HTTPS port is taken or the `[https]` lines do not fit each other | fix it or put `https = no` for a while |
| `Permission denied` in Docker | the folder belongs to another user | `sudo chown -R 1000:1000 config cache` |

After a bad change made from the page, the server brings the old file back by itself and puts the new one into `torrserver.conf.bak`.

### A setting has no effect

1. Look at the top of “Settings” for an error.
2. After editing the file, restart the server.
3. If the setting is marked “launch option”, a launch option or a Docker variable is holding it: change it there.
4. The line must be under its own heading, with no `#` at the start.

### “Getting the file list” and nothing happens

The server has found nobody who is sharing. Check in this order:

1. Another torrent with over a hundred seeders. If it works, the problem is in the first one.
2. “Check” under “Connection and disk space”. If trackers and DHT are silent, the internet connection, VPN or proxy is not letting them through.
3. A torrent from a private tracker: take the link while signed in to it, the link holds your personal key.

### The film stops

1. Press “Test speed” on the torrent. If the speed is lower than the film needs, there are too few seeders: take another torrent.
2. If the speed is enough, press “Network to this device” on the device you watch on. If it is low, the problem is the Wi-Fi or the cable.
3. If that is enough too, make the cache bigger: 256 or 512 MB.
4. Check whether you have `upload = no`, a small `max` or `until` rules.

The log gives the exact reason, in the line `чтение ждёт N с` (reading has been waiting N s):

| In the line | Meaning |
|---|---|
| `кусок есть у 0` (0 have the piece) | nobody has this part of the film, only another torrent will help |
| `из них дают качать 0` (0 of them allow downloading) | there are people, but they do not give |
| `из них молчат` (of them silent) almost all | the peers do not answer |
| `пачек на диск в работе` (disk write batches in progress) is large | the disk cannot keep up |

The line `процессор занят на N %` (CPU is N % busy) means the device itself cannot cope: turn off video transcoding and programs you do not need.

### A slow start

Check `preload`: [The film takes long to start](#the-film-takes-long-to-start).

### The picture breaks up for a moment

Put `responsive = no` in the `[server]` section. Seeking will get slower: about 1.3 s instead of 0.3.

### Slow seeking backwards

This part of the film has already been erased from the cache. Make `size` bigger or lower `ahead` to `80%`.

### No sound in the browser

The browser does not understand AC3 or DTS. Open the “Link” in VLC or turn on [transcode](#transcode--transcoding-for-the-browser).

### The cache is smaller than set

The log says `Кэш уменьшен до N МБ` (cache reduced to N MB). In memory it will not take more than 60 %. If you need more, [move it to disk](#memory-or-disk).

### The disk cache does not work

- `place = disk, а папка path не указана` (the path folder is not set) — fill in `path`.
- `папка кэша не годится` (the cache folder is not usable) — the server has no rights to it. In Docker the folder also has to be mounted: `-v /disk/cache:/cache`.
- A Linux service cannot see `/home`: make the folder somewhere else.
- `кэш не пишется` (the cache cannot be written) — most often the disk is full.

### A torrent is marked “not saved”

The server could not write it to the settings folder: no space, no rights or the list is full (10,000 torrents). You can watch, but it will disappear after it is closed. Fix the cause and the server will save it by itself.

### VPN is on and nothing downloads

The log says `адреса из [network] listen сейчас нет у этого компьютера` (this computer does not have the address from [network] listen right now). The VPN is not up or has given a different address. This is protection, not a fault. Bring the VPN up or correct the address.

### It downloads past the VPN

There is a mistake in the `listen` line of the `[network]` section: the port is missing, the name `tun0` is written there or the line is empty. The right form is `10.8.0.2:50000`.

### An app does not see the server or hides buttons

Turn on “Pose as the regular TorrServer”: [An app does not recognise the server](#an-app-does-not-recognise-the-server). If the server did not show up in the list by itself, type its address by hand.

### The TV does not see DLNA

Turn the module on and check that the TV is on the same network. Docker needs `network_mode: host`. The firewall must let UDP 1900 and TCP 9080–9179 through.

### The TV does not play over HTTPS

It does not trust the certificate the server made. Put `redirect = yes` and `http_media = yes`: video will go over the ordinary port.

### The Telegram bot is silent

- It answers nothing except `/id` — your number is not listed in `WhiteIds` in the `tg.cfg` file, as a number and without quotes.
- It does not answer `/id` either — the key is wrong, another program is listening to the same bot or Telegram cannot be reached. The reason is written under the module on the page. After fixing the key, turn the module off and on.

### Search finds nothing

- Rutor: after turning it on, wait a minute or two while the database loads. It needs about 300 MB on disk.
- Jackett: press “Test speed” in “Search servers”, try `categories = all`.

### Watched marks are gone

They are kept for 30 days after the last viewing. To keep them forever, put `viewed_days = 0`.

### A link in Docker points to the wrong port

The ports outside and inside are different, for example `8097:8090`. Make them the same: `-e TS_PORT=8097 -p 0.0.0.0:8097:8097`.

### Nothing helped

Write in [Issues](https://github.com/rustynail1355/torrboost/issues), in Russian or English. Include the version, the system, the app or player, what you did, what you saw and the log lines from that time. First remove torrent names, addresses and keys from them.

## API for apps

The addresses and answers are the same as in TorrServer MatriX. In the examples the server is at `192.168.1.10`, and the torrent hash is made up. The examples were written from the code.

```
S=http://192.168.1.10:8090
H=0123456789abcdef0123456789abcdef01234567
```

### Working with torrents

```
curl $S/echo
curl $S/torrents -d '{"action":"add","link":"magnet:?xt=urn:btih:'$H'","title":"My film","save_to_db":true}'
curl $S/torrents -d '{"action":"list"}'
curl $S/torrents -d '{"action":"get","hash":"'$H'"}'
curl $S/torrents -d '{"action":"drop","hash":"'$H'"}'
curl $S/torrents -d '{"action":"rem","hash":"'$H'"}'
curl -F file=@film.torrent -F save=1 $S/torrent/upload
```

- `add` answers at once, and the file list comes later. Keep asking with `get` until the `file_stats` field appears. The file number in it, `id`, starts from 1.
- Without `"save_to_db":true` the torrent will leave the list when it is closed.
- `drop` closes a torrent, `rem` removes it together with its cache, `wipe` removes **all** of them.
- `set` replaces the title, poster and category as a whole: whatever you do not send is erased.

### Video and playlists

| Address | What it returns |
|---|---|
| `GET /play/HASH/NUMBER` | a file of a torrent from the list, with seeking |
| `GET /stream/name.mkv?link=HASH&index=NUMBER&play` | the same, `link` can also be a magnet |
| `GET /stream/x?link=HASH&index=NUMBER&preload` | load the beginning and answer when it is ready |
| `GET /playlist?hash=HASH` | the playlist of a torrent |
| `GET /playlistall/all.m3u` | the playlist of the whole list |

For `/stream`, what matters is that the word is in the address at all: `play=0` also starts playback. If the torrent is not in the list, add `save` so that it stays there.

### Status

| Address | What it returns |
|---|---|
| `GET /state?hash=HASH` | speed, peers and buffer, in short |
| `POST /cache` with `{"action":"get","hash":"HASH"}` | the cache of a torrent piece by piece |
| `GET /stat` | details as text, including where the peers come from |
| `POST /viewed` with `{"action":"list"}` | watched marks |
| `GET /ffp/HASH/NUMBER` | the tracks of a file, the `mediainfo` module |
| `GET /search?query=…`, `GET /torznab/search?query=…` | search, if the module is on |

### Downloading whole torrents by request

```
curl $S/downloads
curl $S/downloads -H 'Content-Type: application/json' -d '{"action":"add","hash":"'$H'","files":[1,2]}'
curl $S/downloads -H 'Content-Type: application/json' -d '{"action":"pause","hash":"'$H'"}'
curl $S/downloads -H 'Content-Type: application/json' -d '{"action":"remove","hash":"'$H'","erase":false}'
```

- Actions: `add`, `pause`, `resume`, `check`, `remove`, `remove_all`, `move`, `files`, `cancel`. The reply is always the whole list.
- `move` changes the order, the `to` field is `top`, `up` or `down`. `files` sets the whole new set of numbers. `cancel` closes a torrent that was opened only to choose files.
- The `now` field says what is happening with a torrent: `loading`, `yields`, `waiting`, `info`, `stalled`, `blocked`, `checking`, `paused`, `seeding`, `seed_waiting`, `done`. Details of one torrent, with peers and trackers: `GET /downloads?hash=HASH`.
- `add` accepts the `hash` of a torrent from the list or a `link`. Without `files` everything is downloaded.
- `remove` with `"erase":true` also erases finished files, and they cannot be brought back. If the disk is disconnected, the answer is 409 with `"lost":true`; `"forget":true` removes from the list only and leaves the files alone.
- `rem` in `/torrents` does not cancel the download and does not erase files. To delete a torrent together with its files, send two requests: first `remove` with `"erase":true` here, then, after a 200 answer, `rem` there. A 500 answer with a `stays` field means that the torrent has left the downloads but the named file was not erased: you may send `rem`, and erase the file yourself. The `have` and `done` fields of the files in `GET /downloads` show whether there is anything to erase; with `"known":false` it is not known yet, and `"made":false` means that the server has put nothing on the disk.
- `remove_all` deletes all torrents from the list together with their downloads, `erase` and `forget` mean the same as for `remove`. With `"hashes":[…]` it deletes only these; a `hash` field here is error 400. With `"known":[…]` it leaves the downloads that are not in it: they were added after you asked the user. The `removed` field of the answer says what came of it: `count` is how many were deleted, `kept` is which were not and why (`"lost":true` means that the disk is disconnected), `stays` is which files were not erased. The answer is 200 even if some torrents stayed. `wipe` in `/torrents` works as before: it leaves the downloads and the files alone.
- Sizes are in bytes. An error is a 4xx or 5xx code with the reason in the `error` field: 409 means not possible now, 507 means not enough space.

### Changing settings

```
curl $S/conf
curl $S/conf -H 'Content-Type: application/json' -d '{"set":{"cache.size":"256 MB"}}'
curl $S/modules
curl $S/modules -H 'Content-Type: application/json' -d '{"action":"set","id":"dlna","enabled":true}'
curl $S/restart -H 'Content-Type: application/json' -d '{}'
```

- A setting name is the section and the line joined by a dot, as in the file: `cache.size`.
- `/conf` checks the value before writing. On an error the answer is 400 with the reason in the `errors` field, and the file does not change.
- The port, addresses, `allow`, `names` and `read_only` require `"confirm":true`, otherwise the answer is 409.
- Undo the last change: `{"undo":true}`. Go back to the default: `{"reset":"cache.size"}`.
- There is also `/settings`, as in TorrServer. There `set` replaces all settings at once: whatever you do not send becomes zero. For your own programs use `/conf`.

### Access for programs

- The password is ordinary HTTP Basic: `curl -u admin:password …`.
- A program from a home address can do everything. A page of another site in a browser can only view, add and close torrents.
- `/shutdown`, `/conf` and `/modules` typed into the browser address bar answer 403. From `curl` they work.
- Open without a password: `/echo`, watching and playlists of added torrents, `/manual.md`, `/manual.ru.md`, `/llms.txt`.

## What has not been tested for real

This manual was written from the program code. It works on the test bench, but we have not seen it on real devices:

- downloading whole torrents with live torrents, on real Windows and on Android;
- weak computers and cheap TV boxes;
- ARM, apart from one TV box;
- a real router, VPN and a dropped connection;
- Firefox, Safari, real phones;
- the Lampa and TorrServe apps and Kodi add-ons: checked against their code and requests;
- DLNA, HTTPS and Media Station X on a TV, network discovery;
- real Telegram, Jackett, TMDB and AI assistants;
- WebDAV on Windows and macOS;
- installing on Linux as a service — only in a container, some of the reset and rollback commands were derived from the code.

If you have tried it yourself, write in [Issues](https://github.com/rustynail1355/torrboost/issues) whether it worked or not.

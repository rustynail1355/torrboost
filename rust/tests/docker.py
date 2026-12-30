#!/usr/bin/env python3
"""Проверка образа torrserver-boost: просмотр, настройки, переменные, остановка, права.

Запуск там, где собран образ, прямо на машине: tests/docker.py <образ> [папка с compare.py]
Своя сеть Docker без выхода наружу; трекер и раздающий живут в этом процессе. За собой всё убирает.
Образ TorrBoost Mini узнаёт по названию в метке: проверок ffprobe, ffmpeg и модулей, которых в нём нет, не делает.
Код 0 — ошибок нет.
"""
import hashlib, http.client, http.server, json, os, re, shutil, struct, subprocess, sys, tempfile, threading, time, urllib.parse
sys.path.insert(0, sys.argv[2] if len(sys.argv) > 2 else os.path.expanduser("~/tslite"))
import compare as C

IMG, TAG = sys.argv[1], f"tsdocker{os.getpid()}"
ROOT = tempfile.mkdtemp(prefix="tslite-docker-")
# Третий файл раздачи — звук WAV: по нему видно, что ffprobe в образе работает.
WAV = C.FILES[2][1]
AT = len(C.DATA) - WAV
C.DATA = C.DATA[:AT] + struct.pack("<4sI8sIHHIIHH4sI", b"RIFF", WAV - 8, b"WAVEfmt ", 16, 1, 2, 48000, 192000, 4, 16, b"data", WAV - 44) + C.DATA[AT + 44:]
MINI = subprocess.run(["docker", "image", "inspect", "-f", '{{index .Config.Labels "org.opencontainers.image.title"}}', IMG], capture_output=True, text=True, check=True).stdout.strip() == "TorrBoost Mini"
# Четвёртый — ролик на 14 секунд, его делает ffmpeg самого образа: на нём проверяем перекодирование.
FILM = b"" if MINI else subprocess.run(["docker", "run", "--rm", "--network", "none", IMG, "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=red:s=320x180:r=25:d=14", "-c:v", "libx264",
                       "-g", "50", "-f", "mp4", "-movflags", "frag_keyframe+empty_moov", "pipe:1"], stdout=subprocess.PIPE, check=True, timeout=60).stdout
if FILM: C.DATA += FILM; C.FILES.append(("zz.mp4", len(FILM))); C.INFO["files"].append({"length": len(FILM), "path": ["zz.mp4"]})
C.PIECES = [C.DATA[i:i + C.PIECE] for i in range(0, len(C.DATA), C.PIECE)]
C.INFO["pieces"] = b"".join(hashlib.sha1(p).digest() for p in C.PIECES)
C.IH = hashlib.sha1(C.benc(C.INFO)).digest(); C.HASH = C.IH.hex()
SHA = hashlib.sha1(C.DATA[:C.FILES[0][1]]).hexdigest()
bad = 0


def sh(*cmd, ok=True):
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
    if ok and r.returncode: raise RuntimeError(f"{' '.join(cmd)}: {r.stderr}")
    return r


def say(name, got, want=True):
    global bad
    good = want(got) if callable(want) else got == want
    bad += not good
    print("  ок " if good else "ОШИБ", name, "" if good else f": {got!r}", flush=True)


class Track(C.Track):
    """Трекер узнаёт порт пиров из запроса и посылает туда раздающего."""
    seen = {}

    def do_GET(self):
        q = urllib.parse.parse_qs(urllib.parse.urlsplit(self.path).query)
        if self.path.startswith("/announce") and "port" in q:
            to = (self.client_address[0], int(q["port"][0]))
            if to not in Track.seen:
                Track.seen[to] = True
                threading.Thread(target=seeder, args=to, daemon=True).start()
        if self.path.startswith("/small/"):
            b = small(int(self.path[7:]))[1]
            self.send_response(200); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b); return
        super().do_GET()


def small(n):
    """Маленькая раздача со своим хешем: один кусок, поэтому короче 16 КБ."""
    info = C.benc({"name": f"раздача {n}.mkv", "length": 1000 + n % 15000, "piece length": 16384, "pieces": hashlib.sha1(b"%d" % n).digest()})
    return hashlib.sha1(info).hexdigest(), b"d4:info" + info + b"e"


def seeder(host, port):
    # compare.peer ходит на 127.0.0.1: подставляем адрес контейнера.
    class S:
        def __getattr__(self, n): return getattr(C.socket, n)
        def create_connection(self, a, **k): return SOCK.create_connection((host, a[1]), **k)
    ns = dict(C.peer.__globals__, socket=S())
    type(C.peer)(C.peer.__code__, ns)(port, lambda: time.time() < END)


SOUND = (200, [("pcm_s16le", "48000", 2)])
SOCK, END = C.socket, time.time() + 1800


class Box:
    n = 0

    def __init__(self, *opts, cmd=(), port=8090, wait=True, img=IMG):
        Box.n += 1
        self.name, self.port = f"{TAG}-{Box.n}", port
        sh("docker", "run", "-d", "--name", self.name, "--network", TAG, *opts, img, *cmd)
        if wait: self.up()

    def up(self, want=200):
        for _ in range(100):
            self.ip = self.look("{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}")
            try:
                if self.ip and self.req("GET", "/echo")[0] == want: return self
            except OSError: pass
            time.sleep(.1)
        raise RuntimeError("не поднялся: " + self.log())

    def look(self, f): return sh("docker", "inspect", "-f", f, self.name).stdout.strip()
    def log(self): r = sh("docker", "logs", self.name); return r.stdout + r.stderr
    def run(self, *cmd): return sh("docker", "exec", self.name, *cmd, ok=False)

    def req(self, m, path, body=None, **h):
        c = http.client.HTTPConnection(self.ip, self.port, timeout=60)
        if body is not None: body = json.dumps(body); h.setdefault("Content-Type", "application/json")
        c.request(m, path, body, h); r = c.getresponse(); d = r.read(); c.close()
        return r.status, d

    def play(self):
        s, d = self.req("POST", "/torrents", {"action": "add", "link": f"http://{GATE}:{C.TRACK_PORT}/t.torrent", "title": "x"})
        if s != 200: return f"add {s} {d[:200]}"
        d = self.req("GET", f"/stream/f.mkv?link={C.HASH}&index=1&play")
        return hashlib.sha1(d[1]).hexdigest() == SHA or f"{d[0]}, {len(d[1])} байт"

    def film(self):
        s, d = self.req("GET", f"/gst/{C.HASH}/master.m3u8?index=4")
        if s != 200: return s, d[:300]
        kept = b"VIDEO-RANGE=SDR" not in d  # так помечено только переведённое
        init = self.req("GET", f"/gst/{C.HASH}/init.mp4")[1]; parts = [self.req("GET", f"/gst/{C.HASH}/seg/{i}.m4s") for i in range(3)]
        return s, [p[0] for p in parts], not kept and b"avc1" in init and all(b"moof" in p[1] for p in parts)

    def tracks(self):
        s, d = self.req("GET", f"/ffp/{C.HASH}/3")
        if s != 200: return s, d[:200]
        return s, [(t["codec_name"], t["sample_rate"], t["channels"]) for t in json.loads(d).get("streams") or []]

    def add(self, n):
        q = {"action": "add", "link": f"http://{GATE}:{C.TRACK_PORT}/small/{n}", "title": f"Фильм {n}", "save_to_db": True}
        try: return self.req("POST", "/torrents", q)[0] == 200
        except (OSError, http.client.HTTPException): return False

    def list(self): return {x["hash"]: x["title"] for x in json.loads(self.req("POST", "/torrents", {"action": "list"})[1])}

    def health(self): return self.run("/healthcheck.sh").returncode

    def stop(self):
        t = time.time(); sh("docker", "stop", "-t", "25", self.name)
        return self.look("{{.State.ExitCode}}"), time.time() - t

    def rm(self): sh("docker", "rm", "-f", self.name)


def folder(name, conf=None):
    d = f"{ROOT}/{name}"; os.makedirs(d)
    if conf is not None: open(d + "/torrserver.conf", "w").write(conf)
    return d


def tests():
    global GATE
    print("== новая установка без настроек")
    GATE = sh("docker", "network", "inspect", "-f", "{{(index .IPAM.Config 0).Gateway}}", TAG).stdout.strip()
    C.TORRENT = C.benc({"announce": f"http://{GATE}:{C.TRACK_PORT}/announce", "info": C.INFO})
    b = Box()
    say("фильм целиком, байты верны", b.play())
    if not MINI:
        say("ffprobe на месте, дорожки видны", (json.loads(b.req("GET", "/ffp/status")[1]), b.tracks()), ({"available": True}, SOUND))
        say("лицензия ffprobe и ссылка на исходники в образе", b.run("cat", "/usr/share/licenses/ffprobe/LICENSE.md", "/usr/share/licenses/ffprobe/COPYING.LGPLv2.1").stdout,
            lambda t: f"https://ffmpeg.org/releases/ffmpeg-{b.run('ffprobe', '-version').stdout.split()[2]}.tar.xz" in t and "GNU LESSER GENERAL PUBLIC LICENSE" in t)
        say("лицензия ffmpeg и ссылки на исходники в образе", b.run("sh", "-c", "cat /usr/share/licenses/ffmpeg/*").stdout,
            lambda t: f"ffmpeg-{b.run('ffmpeg', '-version').stdout.split()[2]}.tar.xz" in t and "x264_0.164.3108+git31e19f9.orig.tar.gz" in t and "GNU GENERAL PUBLIC LICENSE" in t)
        say("перекодирование выключено", b.req("GET", "/gst/echo")[0], 404)
        b.req("POST", "/modules", {"action": "set", "id": "transcode", "enabled": True, "settings": {"convert": "h264"}})
        say("включается, ffmpeg и перевод HDR на месте", b.req("GET", "/gst/echo"), lambda r: r[0] == 200 and all(json.loads(r[1])[k]["works"] for k in ("gstreamer", "gst_discoverer", "hdr_tone_mapping")))
        say("видео переводится", b.film(), (200, [200] * 3, True))
        b.req("POST", "/modules", {"action": "set", "id": "transcode", "enabled": False}); time.sleep(1); say("ffmpeg не остался", b.run("ps").stdout, lambda t: "torrserver" in t and "ffmpeg" not in t)
    if MINI:
        say("ffmpeg и ffprobe в образе нет", b.run("sh", "-c", "command -v ffmpeg ffprobe").stdout, "")
        say("лицензии в образе", b.run("sh", "-c", "cat /usr/share/licenses/LICENSE.md /usr/share/licenses/torrserver/*").stdout, lambda t: "BusyBox" in t and "GNU GENERAL PUBLIC LICENSE" in t and "Version 2, June 1991" in t and "Source code: " in t)
    say("кэш в памяти, папка кэша пуста", b.run("ls", "-A", "/cache").stdout, "")
    say("файл настроек положен, без LANG английский", b.run("head", "-1", "/opt/ts/config/torrserver.conf").stdout, lambda t: "settings" in t)
    r = Box("-e", "LANG=ru_RU.UTF-8"); say("с LANG=ru_RU.UTF-8 русский", r.run("head", "-1", "/opt/ts/config/torrserver.conf").stdout, lambda t: "настройки" in t); r.rm()
    say("проверка здоровья", b.health(), 0)
    ver = b.run("torrserver", "--version").stdout.split()[-1]
    say("версия программы и метки образа одна", (ver, sh("docker", "image", "inspect", "-f", '{{index .Config.Labels "org.opencontainers.image.version"}}', IMG).stdout.strip()), lambda p: p[0] == p[1] and re.match(r"\d+\.\d+\.\d+", p[0]))
    say("сервер — первый процесс", b.run("cat", "/proc/1/comm").stdout.strip(), "torrserver")
    say("остановка: код и срок", b.stop(), lambda r: r[0] == "0" and r[1] < 10); b.rm()

    print("== кэш на диске, не root, корень только для чтения")
    conf, cache = folder("conf", "[server]\nport = 8095 # свой\n[cache]\nplace = disk\npath = /cache\nsize = 1 GB\n"), folder("cache")
    safe = ["--user", f"{os.getuid()}:{os.getgid()}", "--cap-drop", "ALL", "--security-opt", "no-new-privileges:true", "--read-only"]
    disk = [*safe, "-v", conf + ":/opt/ts/config", "-v", cache + ":/cache"]
    b = Box(*disk, port=8095)
    say("фильм целиком, байты верны", b.play())
    if not MINI: say("дорожки видны и без root", b.tracks(), SOUND)
    say("кэш лежит в папке", int(sh("du", "-sm", cache).stdout.split()[0]), lambda n: n >= 40)
    say("проверка здоровья по порту из файла", b.health(), 0)
    print("== настройки переживают пересоздание")
    old = json.loads(b.req("POST", "/settings", {"action": "get"})[1])
    say("приложение меняет настройки", b.req("POST", "/settings", {"action": "set", "sets": {**old, "ConnectionsLimit": 77}})[0], 200)
    say("страница меняет настройки", b.req("POST", "/conf", {"set": {"cache.ahead": "80%"}})[0], 200)
    b.stop(); b.rm(); b = Box(*disk, port=8095)
    new = json.loads(b.req("POST", "/settings", {"action": "get"})[1])
    say("остались", (new["ConnectionsLimit"], new["ReaderReadAHead"], new["UseDisk"]), (77, 80, True))
    print("== список раздач")
    many = Box("--user", f"{os.getuid()}:{os.getgid()}", "--ulimit", "nofile=1024:524288")
    say("200 раздач подряд при обычном пределе файлов: приняты все", sum(many.add(n) for n in range(200)), 200)
    many.stop(); say("записаны все, ошибок нет", (many.look("{{.State.ExitCode}}"), "ОШИБКА" in many.log()), ("0", False))
    sh("docker", "start", many.name); many.up(); say("и видны после запуска", len(many.list()), 200); many.rm()
    b2 = Box("--ulimit", "nofile=1024:1024"); say("предел поднять нельзя: сказано в журнале", "только 1024" in b2.log()); b2.rm()
    want = {small(n)[0]: f"Фильм {n}" for n in range(5)}
    say("раздачи сохранены", all(b.add(n) for n in range(5))); b.stop(); b.rm(); b = Box(*disk, port=8095)
    say("список после пересоздания", b.list(), want)
    say("файлы базы принадлежат пользователю контейнера, чужим закрыты на запись",
        {(s.st_uid, s.st_mode & 0o022) for d, ds, fs in os.walk(conf) for s in [os.stat(os.path.join(d, f)) for f in ds + fs if f != "torrserver.conf"]}, {(os.getuid(), 0)})
    sure, n, kills, errs = dict(want), 100, int(os.environ.get("KILLS", "12")), []
    lost, err, empty = [], [], 0
    for turn in range(kills):
        was = len(sure)  # убит посреди записи и пересоздан
        go = [True]

        def writer(k):
            while go[0]:
                if b.add(k): sure[small(k)[0]] = f"Фильм {k}"
                k += 4
        ts = [threading.Thread(target=writer, args=(n + i,)) for i in range(4)]
        for t in ts: t.start()
        time.sleep(.2 + turn % 12 * .037); sh("docker", "kill", "-s", "KILL", b.name); go[0] = False
        for t in ts: t.join()
        empty += len(sure) == was; n += 10000; errs += [l for l in b.log().splitlines() if "ОШИБКА" in l]; b.rm(); b = Box(*disk, port=8095); got = b.list()
        lost = [h for h in sure if got.get(h) != sure[h]]; err = errs + [l for l in b.log().splitlines() if "ОШИБКА" in l]
        if lost or err: break
    print("   кругов", kills, "всего подтверждено", len(sure))
    say(f"{kills} раз убит посреди записи: из {len(sure)} подтверждённых раздач не пропало ничего, ошибок базы нет, пустых кругов нет", (lost, err, empty), ([], [], 0))
    say("недописанных файлов нет", [f for f in os.listdir(conf + "/torrents") if f.endswith(".tmp")], [])
    print("== перезапуск и остановка")
    at = b.look("{{.State.StartedAt}}")
    say("/restart", b.req("POST", "/restart", {})[0], 200); time.sleep(1); b.up()
    say("тот же контейнер, сервер отвечает", (b.look("{{.State.StartedAt}}") == at, "Перезапуск" in b.log()), (True, True))
    say("после перезапуска играет", b.play())
    c = SOCK.create_connection((b.ip, 8095)); c.sendall(f"GET /stream/f.mkv?link={C.HASH}&index=1&play HTTP/1.1\r\nHost: a\r\n\r\n".encode()); c.recv(1000)
    say("остановка при открытом плеере", b.stop(), lambda r: r[0] == "0" and r[1] < 15); c.close(); b.rm()

    print("== как запускает пульт, папка от root")
    ts = folder("old")
    start = ("/bin/sh", "-c", "date -u +%s > /opt/ts/config/.started; exec /docker-entrypoint.sh")
    b = Box("--restart", "unless-stopped", "-e", "TZ=Europe/Moscow", "-e", "TS_LOG_PATH=/opt/ts/config/torrserver.log", "-v", ts + ":/opt/ts/config", cmd=start)
    was = b.run("cat", "/opt/ts/config/.started").stdout
    say("отметка старта", was.strip(), lambda s: s.isdigit()); time.sleep(1.1)
    b.req("GET", "/shutdown"); time.sleep(2); b.up()
    say("/shutdown: Docker поднял заново", (b.look("{{.RestartCount}}"), b.run("cat", "/opt/ts/config/.started").stdout > was), ("1", True))
    say("TS_LOG_PATH: журнал в файле", b.run("cat", "/opt/ts/config/torrserver.log").stdout, lambda t: t.count("слушает") == 2)
    b.run("sh", "-c", "chown -R %d:%d /opt/ts/config" % (os.getuid(), os.getgid())); b.rm()

    print("== переменные")
    b = Box("-e", "TS_PORT=9000", "-e", "TS_ALLOW=192.0.2.0/24,127.0.0.1", "-e", "TS_TELEGRAM_TOKEN=123:SECRET", "-e", "TS_DONTKILL=1", "-v", conf + ":/opt/ts/config", "-e", "http_proxy=http://192.0.2.1:1", *safe, wait=False, port=9000)
    b.up(403); say("TS_PORT важнее файла, TS_ALLOW не пускает чужих", True)
    say("проверка здоровья по TS_PORT", b.health(), 0)
    say("о непонятой сказано, ключа в журнале нет", b.log(), lambda l: "TS_DONTKILL" in l and "TS_TELEGRAM_TOKEN" not in l and "SECRET" not in l); b.rm()
    b = Box("-e", "TS_MAX_SIZE=5000000", "-e", "TS_TORR_ADDR=:7001", "-e", "TS_PUBLIC_IPV4_ADDR=9.8.7.6", "-e", "TS_PROXYURL=http://u:SECRET@127.0.0.1:9", "-e", "TS_PROXYMODE=peers", *([] if MINI else ["-e", "TS_SEARCH_WA_ENABLE=1"]), *safe)
    say("TS_MAX_SIZE, TS_TORR_ADDR, TS_PUBLIC_IPV4_ADDR, TS_PROXYURL, TS_PROXYMODE, TS_SEARCH_WA_ENABLE: запустился, пароля прокси нет ни в журнале, ни в списке процессов",
        (b.health(), b.log() + b.run("cat", "/proc/1/cmdline").stdout), lambda r: r[0] == 0 and "SECRET" not in r[1] and "не действует" not in r[1])
    say("TS_TORR_ADDR: порт пиров", b.req("GET", "/stat")[1].decode(), lambda x: "Listen port: 7001" in x); b.rm()
    acc = folder("acc"); open(acc + "/accs.db", "w").write('{"u": "p"}')
    b = Box("-e", "TS_HTTPAUTH=true", "-v", acc + ":/opt/ts/config", *safe)
    say("TS_HTTPAUTH: без пароля и с неверным закрыто, с верным открыто", [b.req("GET", "/modules", **h)[0] for h in ({}, {"Authorization": "Basic dTp4"}, {"Authorization": "Basic dTpw"})], [401, 401, 200])
    say("проверка здоровья пароля не требует", b.health(), 0)
    b.rm()
    for v in "TS_PROXYURL=gopher://u:SECRET@1.2.3.4:1", "TS_MAX_SIZE=много", "TS_SSL_CERT_PATH=/нет", "TS_SSL_PORT=8090":
        b = Box("-e", v, "-e", "TS_SSL_ENABLE=1", "-e", "LANG=ru", wait=False); code = sh("docker", "wait", b.name).stdout.strip()
        say(v.split("=")[0] + ": не запускается и объясняет", (code, b.log()), lambda r: r[0] == "1" and any(w in r[1] for w in ("ОШИБКА", "прокси бывает", "нужно число", *(["HTTPS в TorrBoost Mini нет"] if MINI else []))) and "SECRET" not in r[1]); b.rm()
    if not MINI:
        drop = folder("drop")
        b = Box("-e", "TS_TORR_DIR=/in", "-v", drop + ":/in", "-v", folder("dropconf") + ":/opt/ts/config", *safe)
        open(drop + "/a.part", "wb").write(small(77)[1]); os.rename(drop + "/a.part", drop + "/a.torrent"); end = time.time() + 20
        while os.listdir(drop) and time.time() < end: time.sleep(.2)
        say("TS_TORR_DIR: раздача в списке, файл удалён", (os.listdir(drop), small(77)[0] in b.list()), ([], True)); b.rm()
        b = Box(); say("без TS_TORR_DIR папка выключена", [m["enabled"] for m in json.loads(b.req("GET", "/modules")[1])["modules"] if m["id"] == "watch_folder"], [False]); b.rm()
    b = Box("-e", "TS_HTTP_AUTH=1", wait=False); code = sh("docker", "wait", b.name).stdout.strip()
    say("опечатка в имени TS_HTTPAUTH: не запускается и объясняет", (code, "TS_HTTP_AUTH" in b.log()), ("1", True)); b.rm()
    b = Box("-e", "TZ=MSK-3"); say("TZ=MSK-3: в журнале московское время", " +03:00 " in b.log()); b.rm()
    b = Box("-e", "TS_HTTPS_ONLY_ENABLE=1"); say("TS_HTTPS_ONLY_ENABLE без TS_SSL_ENABLE не мешает", "не действует" in b.log()); b.rm()
    if not MINI:
        # Своему сертификату нужна папка, куда можно писать.
        b = Box("-e", "TS_SSL_ENABLE=1", "-e", "TS_FORCE_HTTPS_ENABLE=1", "-v", folder("ssl") + ":/opt/ts/config", *safe, wait=False).up(307); say("TS_FORCE_HTTPS_ENABLE переводит на HTTPS", (b.req("GET", "/modules")[0], b.health()), (307, 0)); b.rm()
        b = Box("-e", "TS_SSL_ENABLE=true", "-e", "TS_HTTPS_ONLY_ENABLE=1", "-e", "TS_SSL_PORT=8443", "-v", folder("sslonly") + ":/opt/ts/config", *safe, wait=False); time.sleep(3)
        say("TS_HTTPS_ONLY_ENABLE: обычного порта нет, проверка здоровья проходит", ("слушает 0.0.0.0:8090" in b.log(), "8443" in b.log(), b.health()), (False, True, 0)); b.rm()
    if MINI:
        b = Box("-e", "TS_SSL_ENABLE=1", wait=False); code = sh("docker", "wait", b.name).stdout.strip()
        say("TS_SSL_ENABLE: не запускается и объясняет", (code, "HTTPS в TorrBoost Mini нет" in b.log()), ("1", True)); b.rm()
        b = Box("-e", "TS_TORR_DIR=/cache/in", "-e", "TS_WEBDAV_ENABLE=1", "-e", "TS_TELEGRAM_TOKEN=123:SECRET")
        say("о переменных отсутствующих модулей сказано, ключа бота в журнале нет", (b.log(), b.health()), lambda r: r[1] == 0 and "SECRET" not in r[0] and all(f"Модуль {m} включён" in r[0] for m in ("watch_folder", "webdav", "telegram"))); b.rm()
    b = Box(cmd=("sleep", "60"), wait=False); say("проверка здоровья видит, что сервера нет", b.health(), 1); b.rm()
    p = folder("vars", "[vars]\np = 9001\n[server]\nport = p\nport = 7\n")
    b = Box(*safe, "-v", p + ":/opt/ts/config", port=9001)
    open(p + "/torrserver.conf", "w").write("[server]\nport = 9002\n")
    say("проверка здоровья: порт расчётом, правка файла без перезапуска", b.health(), 0); b.rm()
    ro = folder("ro")
    b = Box("-e", "TS_RDB=1", "-v", ro + ":/opt/ts/config:ro", *safe); say("TS_RDB, папка только для чтения", os.listdir(ro), []); b.rm()
    b = Box("--user", "12345:12345", "-v", ro + ":/opt/ts/config")
    say("чужая папка: работает и предупреждает", "chown" in b.log()); b.rm()
    b = Box("--cap-drop", "ALL", "-v", ro + ":/opt/ts/config"); say("root без прав на чужую папку: предупреждает", "chown" in b.log()); b.rm()
    b = Box("--user", "12345:12345", "-v", TAG + ":/opt/ts/config")
    say("новый том с user: раздача переживает пересоздание", b.add(1)); b.stop(); b.rm()
    b = Box("--user", "12345:12345", "-v", TAG + ":/opt/ts/config"); say("она в списке", list(b.list().values()), ["Фильм 1"])
    say("новый том с user: писать можно", (b.run("test", "-s", "/opt/ts/config/torrserver.conf").returncode, "chown" in b.log()), (0, False)); b.rm()

    print("== без IPv6")
    p = f"{ROOT}/no6.json"
    json.dump({"defaultAction": "SCMP_ACT_ALLOW", "syscalls": [{"names": ["socket"], "action": "SCMP_ACT_ERRNO", "errnoRet": 97,
              "args": [{"index": 0, "value": 10, "op": "SCMP_CMP_EQ"}]}]}, open(p, "w"))
    b = Box("--security-opt", "seccomp=" + p)
    say("фильм целиком, байты верны", b.play()); say("слушает IPv4", "0.0.0.0:8090" in b.log()); say("проверка здоровья", b.health(), 0); b.rm()


srv = http.server.ThreadingHTTPServer(("0.0.0.0", C.TRACK_PORT), Track)
srv.handle_error = lambda *a: None  # убитый сервер бросает соединения
threading.Thread(target=srv.serve_forever, daemon=True).start()
try:
    sh("docker", "network", "create", "--internal", TAG)
    tests()
finally:
    left = sh("docker", "ps", "-aq", "--filter", "name=^/?" + TAG + "-").stdout.split()
    if left: sh("docker", "rm", "-f", *left, ok=False)
    sh("docker", "network", "rm", TAG, ok=False); sh("docker", "volume", "rm", TAG, ok=False)
    shutil.rmtree(ROOT, ignore_errors=True)
print("ошибок:", bad); sys.exit(bool(bad))

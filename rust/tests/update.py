#!/usr/bin/env python3
"""Обновление кнопкой: поддельный сервер выпусков, подпись пробным ключом, исправная и нарочно сломанные новые версии.

Запуск на стенде из папки rust, не в Docker (там сервер себя не меняет):
  ~/venv/bin/python tests/update.py <прежняя> <новая> <ключ.pem> [папка для снимков]
Обе программы собраны с TS_UPDATE_SITE=http://127.0.0.1:18390/releases и TS_UPDATE_KEYS=<открытый ключ>, новая — с файлом
VERSION «<номер> коммит», где номер на единицу больше среднего числа нынешнего: 3.2.0 → 3.3.0. Настоящий GitHub и настоящий ключ не участвуют. Для Windows — tests/update_wine.py.
"""
import base64, hashlib, http.server, io, json, os, re, shutil, signal, socket, stat, subprocess, sys, tarfile, tempfile, threading, time, urllib.request
sys.path.insert(0, os.path.expanduser("~/tslite"))
import compare as C

OLD, NEW, KEY = map(os.path.abspath, sys.argv[1:4]); SHOTS = sys.argv[4] if len(sys.argv) > 4 else None
SITE, PORT, PEERS, C.TRACK_PORT = 18390, 18391, 18392, 18393
FILES, HITS, SLOW, bad = {}, [], [0], []
MOVED = [False]  # репозиторий переименован: старый адрес отвечает 301, а файлы, как на GitHub, лежат за двумя 302
def numbers():
    """Номер этой сборки из Cargo.toml и следующий за ним: им притворяется новая версия."""
    old = re.search(r'^version = "(\d+)\.(\d+)\.(\d+)"', open("Cargo.toml", encoding="utf-8").read(), re.M).groups()
    return ".".join(old), f"{old[0]}.{int(old[1]) + 1}.0"


WAS, V = numbers()


def ok(name, cond, extra=""):
    print("ок  " if cond else "НЕТ ", name, "" if cond else str(extra)[:900], flush=True)
    if not cond: bad.append(name)


class Site(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        HITS.append(self.path); b = FILES.get(self.path.replace("/releases/", "", 1))
        if MOVED[0]:
            p = self.path; b = FILES.get(p[7:]) if p.startswith("/asset/") else None
            to = "/new" + p if p.startswith("/releases/") else "/new/releases/by-number/" + p[14:] if p.startswith("/new/releases/latest/") else "/asset/" + p.split("/", 3 + p.startswith("/new/releases/by-number/"))[-1] if p.startswith("/new/") else None
            if to: self.send_response(301 if p.startswith("/releases/") else 302); self.send_header("Location", to); self.send_header("Content-Length", "0"); self.end_headers(); return
        self.send_response(200 if b is not None else 404); self.send_header("Content-Length", str(len(b or b""))); self.end_headers()
        for i in range(0, len(b or b""), 1 << 20):
            self.wfile.write(b[i:i + (1 << 20)]); time.sleep(SLOW[0])

    def log_message(self, *a): pass


def release(body, v=V, key=KEY, spoil="", ours="torrserver-boost"):
    """Выпуск с программой `body`: те же имена и тот же порядок подписи, что у release.sh."""
    name = f"{ours}-{v}-linux-amd64"; buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz", format=tarfile.GNU_FORMAT) as t:
        for n, b in ((name + "/README.md", b"x"), (name + "/torrserver", body)):
            i = tarfile.TarInfo(n); i.size = len(b); i.mode = 0o755; t.addfile(i, io.BytesIO(b))
    pack = buf.getvalue(); line = lambda b, n: f"{hashlib.sha256(b).hexdigest()}  {n}\n"
    sums = (line(pack, name + ".tar.gz") + line(b"", f"{ours}-{v}-source.tar.gz")).encode()
    with tempfile.NamedTemporaryFile() as f:
        f.write(sums); f.flush()
        sig = subprocess.run(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", key, "-in", f.name], capture_output=True, check=True).stdout.hex()
    if spoil == "sums": sums = sums.replace(b"linux-amd64", b"linux-amd65")
    if spoil == "pack": pack = pack[:-9] + bytes([pack[-9] ^ 1]) + pack[-8:]
    if spoil == "cut": pack = pack[:len(pack) // 2]
    FILES.clear(); FILES.update({"latest/download/SHA256SUMS": sums, "latest/download/SHA256SUMS.sig": (sig + "\n").encode(), f"download/v{v}/{name}.tar.gz": pack})
    if spoil == "nosig": del FILES["latest/download/SHA256SUMS.sig"]


def sh(trial, version=f"TorrServer Boost {V}"):
    """Сломанная новая версия: на --version отвечает как надо, на пробе делает `trial`."""
    return f'#!/bin/sh\nif [ "$1" = --version ]; then echo "{version}"; exit; fi\nd=$2\n{trial}\n'.encode()


class Box:
    auth = {}

    def __init__(self, args=(), conf=""):
        self.root = tempfile.mkdtemp(prefix="update-"); os.makedirs(self.root + "/app")
        self.exe = self.root + "/app/torrserver"; shutil.copy(OLD, self.exe); os.makedirs(self.root + "/cfg")
        self.conf = f"[peers]\nport = {PEERS}\nupnp = no\ndht = no\nlpd = no\n[trackers]\nlist = no\n[modules]\ndiscovery = no\n" + conf
        open(self.root + "/cfg/torrserver.conf", "w").write(self.conf)
        self.s = C.Srv(self.exe, PORT, PEERS, self.root, keep=True, args=args); self.pid = self.s.p.pid

    def __call__(self, m, p, b=None, **h): return self.s.req(m, p, b, {**self.auth, **h})

    def get(self): return json.loads(self("GET", "/update")[2])

    def post(self, action, **k):
        r = self("POST", "/update", {"action": action, **k}); return r[0], json.loads(r[2])

    def end(self, secs=60):
        """Ждёт, чем кончится."""
        until, seen = time.time() + secs, []
        while time.time() < until:
            try:
                d = self.get(); seen.append(d["state"])
                if d["state"] in ("failed", "idle"): return d, seen
            except (OSError, ValueError): seen.append("-")
            time.sleep(.1)
        return {"state": "нет конца", "why": seen[-5:]}, seen

    def text(self, f="cfg/torrserver.conf"): return open(f"{self.root}/{f}").read()
    def left(self): return sorted(os.listdir(self.root + "/app"))
    def close(self): self.s.stop(); shutil.rmtree(self.root, ignore_errors=True)


def refusals(b):
    evil = {"Origin": "http://evil.example"}
    ok("чужому сайту закрыто", b("GET", "/update", None, **evil)[0] == 403 and b("POST", "/update", {"action": "check"}, **evil)[0] == 403)
    ok("сам сервер на страницу выпусков не ходит", b.get()["state"] == "idle" and not HITS, HITS)
    good = open(NEW, "rb").read(); alien = b.root + "/alien.pem"; subprocess.run(["openssl", "genpkey", "-algorithm", "ed25519", "-out", alien], check=True)
    for name, k, word in (("чужая подпись", {"key": alien}, "подпись"), ("список сумм изменён", {"spoil": "sums"}, "подпись"), ("подписи нет", {"spoil": "nosig"}, "нет нужного файла")):
        release(good, **k); c, d = b.post("check"); ok(f"отказ: {name}", c == 502 and word in d["error"], d)
        ok(f"и не ставит: {name}", b.post("install", version=V)[0] == 502 and b.left() == ["torrserver"], b.left())
    for v in ("3.0.0", "3.0.9"):
        release(good, v=v); c, d = b.post("check"); ok(f"старый подписанный выпуск {v} не новее", c == 200 and d["newer"] is False and b.post("install", version=v)[0] == 409, d)
    release(good); c, d = b.post("check"); ok("новая версия видна", c == 200 and d["newer"] and d["latest"] == V and d["how"] == "self", d)
    ok("не та версия, что показали", b.post("install", version="99.0.0")[0] == 409)


def broken(b):
    """Каждая сломанная версия: прежняя работает в том же процессе, настройки прежние, лишних файлов нет."""
    good = open(NEW, "rb").read(); ruin = 'echo "[server]" > "$d/torrserver.conf"; rm -f "$d/viewed.json"; echo x > "$d/tg_langs.json"; echo "порт занят" >&2; exit 1'
    cases = [("архив изменён", dict(body=good, spoil="pack"), "не совпал", 0), ("архив оборван", dict(body=good, spoil="cut"), "", 0),
             ("внутри не программа", dict(body=os.urandom(5000)), "не запускается", 0), ("внутри другой номер", dict(body=sh("", "TorrServer Boost 3.1.9")), "другая программа", 0),
             ("падает сразу", dict(body=sh("kill -SEGV $$")), "не запустилась", 1), ("выходит без ошибки", dict(body=sh("exit 0")), "не запустилась", 1),
             ("портит настройки и выходит", dict(body=sh(ruin)), "порт занят", 1)]
    json.dump({"a": 1}, open(b.root + "/cfg/tg_langs.json", "w")); was = b.text("cfg/tg_langs.json")
    for name, k, word, stopped in cases:
        release(**k); t = time.time(); c, d = b.post("install", version=V); b.post("now"); d, seen = b.end()
        ok(f"сломанная версия, {name}: прежняя работает", c == 200 and d["state"] == "failed" and word in d["why"] and b.s.p.poll() is None and WAS in d["version"], d)
        ok(f"  настройки и файлы те же ({time.time() - t:.1f} с, без ответа {seen.count('-') / 10:.1f} с)", b.text() == b.conf and b.text("cfg/tg_langs.json") == was and b.left() == ["torrserver"], (b.left(), b.text()))
        if not stopped: ok("  сервер ради этого не останавливали", "-" not in seen, seen)
    ok("программа на месте прежняя", open(b.exe, "rb").read() == open(OLD, "rb").read())


def watching(b):
    """Пока смотрят, замена ждёт; «не ждать» — прерывает. Всё это на сломанной версии, чтобы сервер остался прежним."""
    open(b.root + "/t.torrent", "wb").write(C.TORRENT)
    b("POST", "/torrents", {"action": "add", "link": f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent", "save_to_db": True}); time.sleep(1)
    # Плеер взял немного и держит соединение: это и есть просмотр.
    s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096); s.settimeout(30); s.connect(("127.0.0.1", PORT))
    s.sendall(f"GET /stream/x.mkv?link={C.HASH}&index=1&play HTTP/1.1\r\nHost: nas\r\n\r\n".encode()); ok("идёт просмотр", b"200 OK" in s.recv(500))
    release(sh("exit 3")); b.post("install", version=V); time.sleep(13); d = b.get(); ok("пока смотрят, замена ждёт", d["state"] == "waiting", d)
    ok("второе обновление рядом не начать", b.post("check")[0] == 409)
    b.post("now"); d, _ = b.end(); s.close(); ok("«не ждать» начинает сразу", d["state"] == "failed" and "3" in d["why"], d)
    ok("раздача в списке осталась", C.HASH in b("POST", "/torrents", {"action": "list"})[2].decode())


def success(b):
    release(open(NEW, "rb").read()); b.post("install", version=V, confirm=True); b.post("now"); t = time.time(); d, seen = b.end()
    ok(f"исправная версия встала ({time.time() - t:.1f} с, без ответа {seen.count('-') / 10:.1f} с)", d["version"] == V and d["state"] == "idle", d)
    ok("процесс тот же: служба ничего не заметила", b.s.p.poll() is None and os.readlink(f"/proc/{b.pid}/exe") == b.exe, os.readlink(f"/proc/{b.pid}/exe"))
    line = open(f"/proc/{b.pid}/cmdline").read().split("\0")[1:-1]; ok("ключи запуска прежние", line == ["--path", b.root + "/cfg", "--port", str(PORT), "--ip", "127.0.0.1"], line)
    fds = os.listdir(f"/proc/{b.pid}/fd"); ok("чужих открытых файлов не досталось", len(fds) < 40, len(fds))
    ok("прежняя программа рядом", b.left() == ["torrserver", "torrserver.prev"] and open(b.root + "/app/torrserver.prev", "rb").read() == open(OLD, "rb").read(), b.left())
    ok("настройки и раздачи те же", b.text() == b.conf and C.HASH in b("POST", "/torrents", {"action": "list"})[2].decode())
    ok("копия настроек только для владельца", stat.S_IMODE(os.stat(b.root + "/cfg/before-update/torrserver.conf").st_mode) == 0o600)
    release(open(NEW, "rb").read()); d = b.post("check")[1]; ok("после обновления новее нет", d["newer"] is False, d)


def unusual():
    """HTTPS, обрыв посреди пробы и замена, которой помешали в последний миг."""
    release(open(NEW, "rb").read()); b = Box(args=("--ssl", "--sslport", "18394")); b.post("install", version=V); b.post("now"); d, _ = b.end(); ok("с HTTPS исправная версия встаёт", d["version"] == V and d["state"] == "idle", d); b.close()
    ruin = 'echo "[server]" > "$d/torrserver.conf"; echo x > "$d/torrents/new.json"; '
    b = Box(); release(sh(ruin + 'chmod 555 "${0%/*}"; exit 86')); b.post("install", version=V); b.post("now"); d, _ = b.end(); os.chmod(b.root + "/app", 0o755)
    ok("проба прошла, а файл не заменить: настройки прежние", d["state"] == "failed" and "не заменить" in d["why"] and b.text() == b.conf and not os.path.exists(b.root + "/cfg/torrents/new.json"), d); b.close()
    b = Box(); release(sh(ruin + "sleep 5")); b.post("install", version=V); b.post("now"); time.sleep(2); b.s.p.kill(); b.s.p.wait(); spoiled = b.text() != b.conf; time.sleep(4)
    b.s = C.Srv(b.exe, PORT, PEERS, b.root, keep=True); ok("убили посреди пробы: при запуске настройки вернулись", spoiled and b.text() == b.conf and WAS in b.get()["version"], b.text()); b.close()


def typos():
    """Опечатки в настройках: сервер берёт значения по умолчанию, и пробе они тоже не мешают. Файл при этом не меняется."""
    b = Box(conf="password = что-то\n[network]\nlisten = tun0\nproxy = куда-то\n[cache]\nplace = disc\n"); told = lambda: json.loads(b("GET", "/conf")[2])["problems"]
    was = told(); ok("опечатки: сервер работает и называет каждую", len(was) == 4 and all(any(w in p for p in was) for w in ("password", "listen", "proxy", "place")), was)
    release(sh('echo "[server]" > "$d/torrserver.conf"; echo "порт занят" >&2; exit 1')); b.post("install", version=V); b.post("now"); d, _ = b.end()
    ok("опечатки, сломанная версия: прежняя работает, файл прежний", d["state"] == "failed" and "порт занят" in d["why"] and WAS in d["version"] and b.text() == b.conf and told() == was, d)
    release(open(NEW, "rb").read()); b.post("install", version=V); b.post("now"); d, _ = b.end()
    ok("опечатки, исправная версия встаёт, файл прежний", d["version"] == V and d["state"] == "idle" and b.text() == b.conf, d)
    ok("  и о тех же опечатках говорит новая", told() == was, told())
    # Запусков с этим файлом четыре: первый, после неудачи, проба и новая версия.
    log = open(b.root + "/out.log").read(); ok("  о них есть в журнале", log.count("ОШИБКА в torrserver.conf") >= 4 * len(was), log[-1500:]); b.close()


def protected():
    """Новая версия не понимает защитную строку, которую понимала прежняя: обновления нет, причина ясная, пароля в ней нет.
    Непонимание изображает обёртка: портит строку в файле и запускает настоящую новую программу."""
    conf = (f"password = yes\ndlna = yes\n[password]\nuser = admin\npassword = taina-7\n[server]\nallow = 127.0.0.1\n[network]\nlisten = 127.0.0.1:{PEERS}\n"
            "proxy = socks5://u:parol-8@127.0.0.1:1\nproxy_mode = peers\n[dlna]\nallow = 127.0.0.1\n")
    b = Box(conf=conf); b.auth = {"Authorization": "Basic " + base64.b64encode(b"admin:taina-7").decode()}
    ok("защитные строки: пароль спрашивается", b.s.req("GET", "/update", None, {})[0] == 401 and b.get()["state"] == "idle")
    for a, z, name, then in (("password = yes", "password = что-то", "[modules] password", "спрашивал бы пароль"), ("password = taina-7", "passwort = taina-7", "[password] password", "без этого пароля"),
                             ("allow = 127.0.0.1$", "allow = сосед", "[server] allow", "домашнюю сеть"), (f"listen = 127.0.0.1:{PEERS}", "listen = tun0", "[network] listen", "мимо него"),
                             ("proxy = .*", "proxy = куда-то", "[network] proxy ", "без прокси"), ("proxy_mode = peers", "proxy_mode = все", "[network] proxy_mode", "только трекеры"),
                             ("allow = 127.0.0.1$", "allow = тв", "[dlna] allow", "в DLNA")):
        part = "/^\\[" + name[1:name.index("]")] + "\\]/,/^\\[/"
        release(sh(f"sed -i '{part}s#^{a}#{z}#' \"$d/torrserver.conf\"; exec {NEW} \"$@\"")); b.post("install", version=V); b.post("now"); d, _ = b.end(); why = d.get("why", "")
        ok(f"новая не понимает {name.strip()}: не ставится и говорит почему", d["state"] == "failed" and WAS in d["version"] and all(w in why for w in (name, then, f"Версия {V}", "не поставлена, работает прежняя", "Что сделать")), d)
        ok("  пароля в причине нет, настройки прежние", "taina" not in why and "parol-8" not in why and b.text() == b.conf and b.left() == ["torrserver"], (why, b.left()))
    # После отказа строку переписывают, а прежняя такую правку не принимает. Ошиблись, новая падает, пробу оборвали — прежняя
    # каждый раз защищает как раньше.
    secret = lambda: b.s.req("GET", "/update", None, {})[0] == 401
    def rewrite(line):
        open(b.root + "/cfg/torrserver.conf", "w").write(b.conf.replace("password = yes", line)); time.sleep(6)  # файл сервер смотрит раз в 5 с
    def go(body): release(body); b.post("install", version=V); b.post("now"); d, _ = b.end(); return d, d.get("why", "")
    ok("отказ есть и в журнале", (log := open(b.root + "/out.log").read()).count("Обновление не удалось: ") == 7 and "taina" not in log and "parol-8" not in log, log[-1500:])
    rewrite("password = что-то"); d, why = go(open(NEW, "rb").read())
    ok("правка с ошибкой: не ставится, пароль действует", d["state"] == "failed" and "не понимает и новая версия" in why and "[modules] password" in why and "torrserver.conf.bak" in why and secret(), d)
    ok("  вернулся рабочий файл, правка рядом", b.text() == b.conf and "что-то" in b.text("cfg/torrserver.conf.bak"), b.text())
    open(b.root + "/cfg/torrserver.conf", "w", encoding="utf-16").write(b.conf); time.sleep(6); d, why = go(open(NEW, "rb").read())
    ok("правку сохранили в UTF-16: не ставится, файл вернулся", d["state"] == "failed" and "сохраните его в UTF-8" in why and b.text() == b.conf and secret(), d)
    rewrite("password = по-новому"); d, why = go(sh('echo "порт занят" >&2; exit 1'))
    ok("правка, а новая падает: пароль действует, рабочий файл на месте", d["state"] == "failed" and "порт занят" in why and "torrserver.conf.bak" in why and secret() and b.text() == b.conf and "по-новому" in b.text("cfg/torrserver.conf.bak"), d)
    rewrite("password = по-новому"); release(sh("sleep 5")); b.post("install", version=V); b.post("now"); time.sleep(3); going = os.path.exists(b.root + "/cfg/before-update.trial"); b.s.p.kill(); b.s.p.wait(); time.sleep(4)
    b.s = C.Srv(b.exe, PORT, PEERS, b.root, keep=True); b.pid = b.s.p.pid; ok("правка, а пробу оборвали: при запуске пароль действует", going and secret() and b.text() == b.conf, b.text())
    rewrite("password = по-новому"); d, _ = go(sh(f"sed -i 's#^password = по-новому#password = yes#' \"$d/torrserver.conf\"; exec {NEW} \"$@\"")); ok("правку новая поняла: ставится, пароль действует", d["version"] == V and secret(), d)
    b.close(); b = Box(conf=conf); b.auth = {"Authorization": "Basic " + base64.b64encode(b"admin:taina-7").decode()}
    release(open(NEW, "rb").read()); b.post("install", version=V); b.post("now"); d, _ = b.end(); ok("все строки понятны: новая встаёт, пароль действует", d["version"] == V and b.s.req("GET", "/update", None, {})[0] == 401 and b.text() == b.conf, d); b.close()


def renamed():
    """Репозиторий переименовали; в выпуске новые имена файлов; программа называет себя по-новому или совсем чужой."""
    MOVED[0] = True
    try:
        release(open(NEW, "rb").read()); b = Box(); c, d = b.post("check"); ok("переименованный репозиторий: выпуск виден", c == 200 and d["newer"] and sum("/asset/" in h for h in HITS[-8:]) == 2, (d, HITS[-8:]))
        b.post("install", version=V); b.post("now"); d, _ = b.end(); ok("переименованный репозиторий: версия встала", d["version"] == V and d["state"] == "idle", d); b.close()
    finally: MOVED[0] = False
    b = Box(); release(open(NEW, "rb").read(), ours="torrboost"); c, d = b.post("check"); ok("новые имена файлов: выпуск виден", c == 200 and d["newer"], d)
    # Прежнее имя в --version — от настоящей программы, новое — от обёртки вокруг неё.
    wrap = lambda said: f'#!/bin/sh\n[ "$1" = --version ] && echo "{said}" && exit\nexec {NEW} "$@"\n'.encode()
    release(wrap(f"Boost {V}"), ours="torrboost"); b.post("install", version=V); b.post("now"); d, _ = b.end(); ok("чужое имя в --version: отказ", d["state"] == "failed" and "другая программа" in d["why"], d)
    release(wrap(f"TorrBoost {V}"), ours="torrboost"); b.post("install", version=V); b.post("now"); d, _ = b.end(); ok("новые имена файлов и новое имя в --version: версия встала", d["version"] == V and d["state"] == "idle", d); b.close()


def places():
    release(open(NEW, "rb").read())
    b = Box(); os.chmod(b.root + "/app", 0o555); d = b.post("check")[1]
    ok("папка закрыта: сервер это говорит и не ставит", d["how"] == "closed" and d["file"] == b.exe and b.post("install", version=V)[0] == 409, d); os.chmod(b.root + "/app", 0o755); b.close()
    b = Box(args=("--rdb",)); ok("только чтение: не ставит", b.post("install", version=V)[0] == 403); b.close()
    b = Box(conf="[network]\nproxy = http://127.0.0.1:1\nproxy_mode = full\n"); n = len(HITS); c, d = b.post("check"); ok("всё через прокси http: мимо него не идёт", c == 409 and "прокси" in d["error"] and len(HITS) == n, d); b.close()
    # Просят остановиться посреди пробы: выходят оба, прежний файл на месте.
    b = Box(); release(sh("sleep 60")); b.post("install", version=V); b.post("now"); time.sleep(3); b.s.p.send_signal(signal.SIGTERM)
    try: code = b.s.p.wait(15)
    except subprocess.TimeoutExpired: code = "висит"
    ok("остановка посреди пробы", code == 0 and b.left() == ["torrserver"], (code, b.left())); b.close()


def page(b):
    from playwright.sync_api import sync_playwright
    if SHOTS: os.makedirs(SHOTS, exist_ok=True)
    shot = lambda pg, n: SHOTS and pg.screenshot(path=f"{SHOTS}/{n}.png", full_page=True)
    with sync_playwright() as p:
        br = p.chromium.launch(args=["--host-resolver-rules=MAP nas 127.0.0.1"]); pg = br.new_page(viewport={"width": 1200, "height": 900}, locale="ru-RU", device_scale_factor=2)
        errs = []; pg.on("pageerror", lambda e: errs.append(str(e)))
        def go():
            pg.goto(f"http://nas:{PORT}/#settings"); pg.wait_for_selector("[data-a='grp:update']")
            if not pg.locator("[data-a=upd]").is_visible(): pg.click("[data-a='grp:update']")
        go(); shot(pg, "0-start"); FILES.clear(); pg.click("[data-a=upd]"); pg.wait_for_selector("#msg:visible"); ok("страница: нет выпуска — видна причина", "нет нужного файла" in pg.inner_text("#msg"), pg.inner_text("#msg"))
        release(sh('echo "<b>порт занят</b>" >&2; exit 1')); pg.click("[data-a=upd]"); pg.wait_for_selector("[data-a=updgo]"); shot(pg, "1-new")
        pg.click("[data-a=updgo]"); ok("страница: спрашивает ещё раз", "Точно обновить" in pg.inner_text("[data-a=updgo]")); pg.click("[data-a=updgo]"); pg.wait_for_selector(".box .err", timeout=60000); t = pg.inner_text(".box .err")
        ok("страница: сломанная версия — причина текстом, сервер прежний", "<b>порт занят</b>" in t and "Работает прежняя" in t, t); shot(pg, "2-failed")
        SLOW[0] = .15; release(open(NEW, "rb").read()); pg.click("[data-a=upd]"); pg.wait_for_selector("text=Есть версия"); pg.click("[data-a=updgo]"); pg.click("[data-a=updgo]"); pg.wait_for_selector("text=Скачиваю"); shot(pg, "3-load"); pg.reload(); pg.wait_for_selector("text=/Скачиваю|Всё скачано/"); ok("страница: открыли заново — ход обновления виден", True)
        pg.wait_for_selector("text=Пробую новую", timeout=60000); shot(pg, "4-trial"); pg.wait_for_event("load", timeout=60000); SLOW[0] = 0
        go(); pg.click("[data-a=upd]"); pg.wait_for_selector("text=Стоит последняя"); ok("страница: открылась сама, версия новая", V in pg.inner_text("#out")); shot(pg, "5-done")
        real = json.loads(b("GET", "/update")[2])
        for how in ("docker", "script", "android", "closed", "own"):
            pg.route("**/update", lambda q: q.fulfill(json={**real, "how": how, "latest": "9.9.9", "newer": True})); pg.click("[data-a=upd]"); pg.wait_for_selector("text=9.9.9"); t = pg.inner_text(".box")
            ok(f"страница, {how}: есть что делать, кнопки нет", len(t) > 90 and "{" not in t and "undefined" not in t and not pg.locator("[data-a=updgo]").count(), t); shot(pg, "how-" + how); pg.unroute("**/update")
        pg.set_viewport_size({"width": 390, "height": 800}); ok("страница: на телефоне не шире экрана", pg.evaluate("document.documentElement.scrollWidth") <= 390); ok("страница: без ошибок", not errs, errs); br.close()


def main():
    http.server.ThreadingHTTPServer.daemon_threads = True
    threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", SITE), Site).serve_forever, daemon=True).start()
    threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", C.TRACK_PORT), C.Track).serve_forever, daemon=True).start()
    b = Box()
    try: refusals(b); broken(b); watching(b); success(b)
    finally:
        if bad: print(open(b.root + "/out.log").read()[-3000:])
        b.close()
    unusual(); typos(); protected(); renamed(); places(); b = Box()
    try: page(b)
    finally: b.close()
    print("не прошло:", len(bad), bad or ""); return 1 if bad else 0


if __name__ == "__main__": sys.exit(main())

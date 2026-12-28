#!/usr/bin/env python3
"""Журнал: файл, запросы, предел размера, подробный режим, нет паролей и ключей, застрявший диск не мешает фильму.

Запуск на стенде: ./iso.sh <этот файл в каталоге стенда> <сборка>
"""
import glob, hashlib, http.server, json, os, sys, tempfile, threading, time, urllib.parse
sys.path.insert(0, "/t")
import compare as C

H = C.HASH; FILM = f"/stream/film.mkv?link={H}&index=1&play"; bad = 0
BASE = "[server]\nlisten = 127.0.0.1\n[modules]\ndiscovery = no\n[peers]\nport = %d\ndht = no\nupnp = no\n[trackers]\nmode = keep\n"


def check(name, ok, more=""):
    global bad
    bad += not ok; print("  " + ("ок  " if ok else "НЕТ ") + name + ("" if ok else f": {str(more)[-700:]}"), flush=True)


def start(binary, port, conf="", *keys):
    root = tempfile.mkdtemp(prefix="ts-log-"); os.mkdir(root + "/cfg")
    open(root + "/cfg/torrserver.conf", "w").write(BASE % (port + 200) + conf.replace("ROOT", root))
    s = C.Srv.__new__(C.Srv); s.port, s.root = port, root; s.log = open(root + "/out.log", "ab")
    s.p = C.subprocess.Popen([binary, "--path", root + "/cfg", "--port", str(port), *(k.replace("ROOT", root) for k in keys)], stdout=s.log, stderr=s.log, cwd=root)
    for _ in range(100):
        try:
            if s.req("GET", "/echo")[0]: return s
        except OSError: time.sleep(.1)
    raise SystemExit("не поднялся: " + read(root + "/out.log"))


def read(p): return open(p, encoding="utf8", errors="replace").read() if os.path.exists(p) else ""
def add(s): return s.req("POST", "/torrents", {"action": "add", "link": f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent"}, timeout=60)


def film(s, port):
    """Весь первый файл через настоящего раздающего."""
    alive = [True]; threading.Thread(target=C.peer, args=(port + 200, lambda: alive[0]), daemon=True).start()
    r = s.req("GET", FILM, timeout=120); alive[0] = False
    return r[0] == 200 and hashlib.sha1(r[2]).digest() == hashlib.sha1(C.DATA[:C.FILES[0][1]]).digest()


def main():
    b = os.path.abspath(sys.argv[1]); js = {"Content-Type": "application/json"}
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", C.TRACK_PORT), C.Track); threading.Thread(target=srv.serve_forever, daemon=True).start()

    print("== обычный запуск"); s = start(b, 18610)
    add(s); s.req("GET", "/echo"); s.stop(); out = read(s.root + "/out.log")
    check("файлов журнала нет", not glob.glob(s.root + "/**/*.log*", recursive=True)[1:], glob.glob(s.root + "/**/*.log*", recursive=True))
    check("у каждой строки время", all(l[4] == l[7] == "-" and l[13] == ":" and l[20] in "+-" for l in out.splitlines()), out)
    check("адресов устройств и запросов нет", "GET" not in out and "| 127.0.0.1" not in out, out)

    print("== файлы ключами, без паролей и ключей")
    s = start(b, 18611, "", "--logpath", "журнал/a.log", "--weblogpath=ROOT/b.log")
    A, W = s.root + "/журнал/a.log", s.root + "/b.log"; add(s); check("фильм целиком", film(s, 18611))
    q = urllib.parse.quote; auth = {"Authorization": "Basic U0VDUkVUOlNFQ1JFVA=="}
    s.req("GET", FILM + "&token=SECRET", headers={**auth, "Range": "bytes=0-99"})
    s.req("GET", "/stream/x?play&index=1&link=" + q(f"magnet:?xt=urn:btih:{H}&tr=http://127.0.0.1:1/ann?passkey=SECRET", safe=""))
    s.req("GET", "/stream/x?stat&link=" + q("http://u:SECRET@127.0.0.1:1/SECRET.torrent", safe=""), timeout=90)
    s.req("POST", "/torrents", {"action": "add", "link": "http://u:SECRET@127.0.0.1:1/a?key=SECRET"}, timeout=90)
    s.req("GET", "/torznab/search?query=x&apikey=SECRET"); s.req("GET", "/less%0a" + q("подделка") + "?SECRET=1&title=SECRET")
    s.req("GET", "/stream/" + q(q("http://u:SECRET@h/a", safe=""), safe="") + "?stat"); s.req("GET", "/x%3Ftoken=SECRET")
    s.req("POST", "/conf", {"set": {"network.proxy": "socks5://u:SECRET@127.0.0.1:1", "log.debug": "yes"}, "modules": [{"id": "password", "enabled": False, "settings": {"user": "u", "password": "SECRET"}}]}, js)
    s.req("GET", "/none"); time.sleep(.5); a, w, out = read(A), read(W), read(s.root + "/out.log")
    check("запрос фильма записан: код, адрес, хеш, часть", any(f"206 | 127.0.0.1 | GET" in l and H in l and "bytes=0-99" in l for l in w.splitlines()), w)
    check("тайн нет", "SECRET" not in a + w + out and "U0VDUkVU" not in a + w + out, a + w + out)
    check("строку не подделать", not any(l.startswith("подделка") for l in w.splitlines()) and all(l[4] == "-" for l in w.splitlines()), w)
    check("журнал — в файле, на экране — где он", "слушает" in a and "слушает" not in out and "a.log" in out, out)
    time.sleep(11); check("подробный включился на ходу", "качаем" not in a.split("Настройки записаны")[0] and "качаем" in read(A), read(A)[-900:])
    check("файлы видит только владелец", all(os.stat(p).st_mode & 0o777 == 0o600 for p in (A, W)), [oct(os.stat(p).st_mode) for p in (A, W)])
    s.req("POST", "/restart", {}, js); time.sleep(3); check("после перезапуска пишет дальше", read(A).count("слушает") == 2, read(A)); s.stop()
    check("последняя строка дошла", "останавливаюсь" in read(A), read(A))

    print("== предел размера"); s = start(b, 18612, "[log]\nrequests = ROOT/w.log\nmax_size = 1 MB\n")
    def many():
        for _ in range(3000): s.req("GET", "/echo?" + "index=1&" * 15)
    ts = [threading.Thread(target=many) for _ in range(6)]; [t.start() for t in ts]; [t.join() for t in ts]; time.sleep(.5)
    n = [os.path.getsize(s.root + "/" + f) if os.path.exists(s.root + "/" + f) else 0 for f in ("w.log", "w.log.old")]
    check("вместе не больше 1 МБ, прежний есть", sum(n) <= 1 << 20 and n[1] > 400000, n); s.stop()

    print("== диск застрял: журнал в трубе, которую не читают")
    d = tempfile.mkdtemp(); os.mkfifo(d + "/p.log"); fd = os.open(d + "/p.log", os.O_RDWR | os.O_NONBLOCK)
    s = start(b, 18613, "", "--logpath", d + "/p.log", "--weblogpath", d + "/p.log"); add(s)
    t = time.time()
    for _ in range(8000): s.req("GET", "/echo?index=1&index=2&index=3")
    took = time.time() - t; check("сервер отвечает", took < 60, took); check("фильм целиком", film(s, 18613))
    s.req("POST", "/restart", {}, js); t = time.time(); time.sleep(1); up = False
    while not up and time.time() - t < 40:
        try: up = s.req("GET", "/echo", timeout=5)[0] == 200
        except OSError: time.sleep(.3)
    check("перезапуск не виснет", up and time.time() - t < 25, time.time() - t); check("на экране сказано", "диск не отвечает" in read(s.root + "/out.log"), read(s.root + "/out.log"))
    t = time.time(); s.p.terminate(); s.p.wait(30); check("останавливается", time.time() - t < 10, time.time() - t); os.close(fd)

    print("== негодный файл"); s = start(b, 18614, "", "--logpath", "/proc/нет/a.log")
    time.sleep(.3); out = read(s.root + "/out.log"); check("журнал остался на экране, сервер работает", "не открылся" in out and "слушает" in out, out); s.stop()
    print(f"провалов: {bad}"); sys.exit(bad > 0)


main()

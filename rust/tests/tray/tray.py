"""Значок, меню, автозапуск и просмотр в Wine. Запускает run.sh: tray.py <часть>."""
import hashlib, os, pathlib, subprocess as sp, sys, time, urllib.request as U
part = sys.argv[1]; T = pathlib.Path("/t"); EXE = "/t/torrserver.exe"; bad = 0
os.environ.update(DISPLAY=":7", WINEDEBUG="-all", LC_ALL="C.UTF-8", HOME="/tmp/h", WINEPREFIX="/tmp/h/p", WINEDLLOVERRIDES="mscoree,mshtml=")
os.makedirs("/tmp/h", exist_ok=True)
sp.Popen(["Xvfb", ":7", "-screen", "0", "1000x700x24"], stderr=sp.DEVNULL); time.sleep(1)
sp.run(["wineboot", "-i"], stdout=sp.DEVNULL, stderr=sp.DEVNULL, timeout=150)
sp.Popen(["wine", "explorer", "/desktop=shell,1000x700"], stdout=sp.DEVNULL, stderr=sp.DEVNULL); time.sleep(3)
cfg = pathlib.Path("/tmp/папка настроек"); cfg.mkdir()
(cfg / "torrserver.conf").write_text("[server]\nport = 8190\n[peers]\nupnp = no\ndht = no\nlpd = no\n[trackers]\nlist = no\n[modules]\ndiscovery = no\n")
WDIR = "Z:" + str(cfg).replace("/", "\\")


def ok(what, good, more=""):
    global bad; bad += not good; print("ОК  " if good else "ПЛОХО", what, "" if good else more, flush=True)


def until(f, t=15):
    end = time.time() + t
    while time.time() < end:
        if f(): return True
        time.sleep(.2)
    return False


def echo():
    try: return U.urlopen("http://127.0.0.1:8190/echo", timeout=1).status == 200
    except Exception: return False


def run(*a): return sp.run(a, capture_output=True, text=True, timeout=30).stdout
def drive(*a): return run("wine", "/t/drive.exe", *map(str, a)).strip()
def start(*a, **k): return sp.Popen(["wine", EXE, *a], stdout=k.pop("out", sp.PIPE), stderr=sp.STDOUT, **k)
def log(): return (cfg / "torrserver.log").read_text() if (cfg / "torrserver.log").exists() else ""
def shot(n): run("import", "-window", "root", f"/t/{n}.png")
def gone(p): return until(lambda: p.poll() is not None, 25)


def menu(downs, name=None):
    """Открывает меню правой кнопкой и выбирает строку клавишами."""
    run("xdotool", "mousemove", "500", "400"); drive("post", "0x8001", 0, 0x205); time.sleep(.8)
    if name: shot(name)
    for _ in range(downs): run("xdotool", "key", "Down"); time.sleep(.1)
    run("xdotool", "key", "Return"); time.sleep(.5)


def auto():
    r = run("wine", "reg", "query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run")
    return next((l.strip() for l in r.splitlines() if "torrserver.exe" in l), "")


def up(*a):
    p = start("--tray", "--path", WDIR, *a); ok("сервер отвечает", until(echo, 30), log()); return p


def torrent():
    n = "фильм.mkv".encode(); info = b"d6:lengthi5000000e4:name%d:%s12:piece lengthi16384e6:pieces%d:%se" % (len(n), n, 306 * 20, b"x" * 6120)
    h = hashlib.sha1(info).hexdigest(); b = "b"; body = b'--b\r\nContent-Disposition: form-data; name="save"\r\n\r\ntrue\r\n--b\r\nContent-Disposition: form-data; name="file"; filename="a.torrent"\r\n\r\nd4:info' + info + b"e\r\n--b--\r\n"
    U.urlopen(U.Request("http://127.0.0.1:8190/torrent/upload", body, {"Content-Type": "multipart/form-data; boundary=b"}), timeout=10).read(); return h


if part == "menu":
    p = up(); ok("окно значка есть", "icon=1" in drive()); time.sleep(1); shot("icon")
    ok("журнал в файле", "слушает" in log(), log())
    q = start("--tray", "--path", WDIR); ok("вторая копия вышла сама", gone(q) and q.returncode == 0 and echo(), q.returncode)
    # пункты, доступные клавишам: страница, остановить, автозапуск, выйти (черты пропускаются)
    menu(2, "menu"); ok("остановлен, программа жива", until(lambda: not echo()) and p.poll() is None and until(lambda: "остановлен из меню" in log()), log())
    menu(2, "menu-stopped"); ok("запущен снова", until(echo), log())
    menu(2); until(lambda: not echo()); q = start("--tray", "--path", WDIR + "\\"); ok("запуск ещё раз поднимает остановленный", until(echo) and gone(q), log())
    menu(3); ok("автозапуск записан", "--tray --path" in auto(), auto()); print("    ", auto())
    menu(0, "menu-auto"); menu(3); ok("автозапуск убран", auto() == "", auto())
    menu(4); ok("выход из меню", gone(p) and p.returncode == 0 and not echo(), (p.returncode, log())); ok("журнал: остановка", "останавливаюсь" in log())
elif part == "end":
    p = up(); h = torrent(); import socket; c = socket.create_connection(("127.0.0.1", 8190)); c.sendall(f"GET /play/{h}/1 HTTP/1.1\r\nHost: 127.0.0.1:8190\r\n\r\n".encode()); time.sleep(2)
    t0 = time.time(); drive("post", "0x16", 1, 0); ok("выключение Windows при открытом фильме: вышел сам", gone(p) and "останавливаюсь" in log(), log())
    ok("раздача сохранена", (cfg / "torrents" / f"{h}.torrent").exists(), list(cfg.rglob("*"))); print("     вышел за", round(time.time() - t0, 1), "с")
    p = up(); drive("post", "0x10", 0, 0); ok("taskkill без /F: вышел сам", gone(p) and p.returncode == 0, p.returncode)
    p = up("--dontkill"); drive("post", "0x10", 0, 0); time.sleep(2); ok("--dontkill: на просьбу не вышел", echo())
    menu(3); time.sleep(.5); ok("автозапуск с лишним ключом: отказ в окне", "box=1" in drive() and "torrserver.conf" in drive("box") + "torrserver.conf" and auto() == "", drive()); shot("refuse"); print("    ", drive("box")); run("xdotool", "key", "Return")
    U.urlopen("http://127.0.0.1:8190/shutdown", timeout=5).read(); ok("/shutdown завершает программу со значком", gone(p))
elif part == "play":
    p = up(); h = torrent(); s = U.Request(f"http://127.0.0.1:8190/play/{h}/1"); import http.client, socket
    ok("до просмотра запрета нет", "не уснёт" not in log())
    c = socket.create_connection(("127.0.0.1", 8190)); c.sendall(f"GET /play/{h}/1 HTTP/1.1\r\nHost: 127.0.0.1:8190\r\n\r\n".encode())
    ok("просмотр: сон запрещён", until(lambda: "не уснёт; читателей: 1" in log()), log()); c.close()
    ok("закрыт: сон разрешён", until(lambda: "снова можно спать; читателей: 0" in log()), log())
    c = socket.create_connection(("127.0.0.1", 8190)); c.sendall(f"GET /play/{h}/1 HTTP/1.1\r\nHost: 127.0.0.1:8190\r\n\r\n".encode()); time.sleep(2)
    n = log().count("можно спать"); drive("post", "0x10", 0, 0); ok("остановка посреди просмотра", gone(p), log()); print("\n".join(log().splitlines()[-8:]))
elif part == "plain":
    # порт занят: причина в окне и в журнале
    import socket; s = socket.socket(); s.bind(("127.0.0.1", 8190)); s.listen()
    p = start("--tray", "--path", WDIR); ok("порт занят: окно с причиной", until(lambda: "box=1" in drive()), log()); shot("busy"); print("    ", drive("box")); run("xdotool", "key", "Return"); ok("и выход с ошибкой", gone(p) and p.returncode == 1, p.returncode); s.close()
    # без значка всё как раньше
    (cfg / "torrserver.log").unlink(missing_ok=True)
    p = start("--path", WDIR); ok("без ключа отвечает", until(echo, 30)); ok("без ключа значка нет, файла журнала нет", "icon=0" in drive() and not log(), drive())
    U.urlopen("http://127.0.0.1:8190/shutdown", timeout=5).read(); ok("без ключа выходит", gone(p)); ok("без ключа журнал на экране", "слушает" in p.stdout.read().decode())
    ok("--help на экране", "--tray" in run("wine", EXE, "--help"))
    # двойной щелчок: своё окно консоли, без ключей
    sp.Popen(["wine", "start", "Z:\\t\\torrserver.exe"], cwd=cfg, stdin=sp.DEVNULL, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
    ok("двойной щелчок: отвечает", until(echo, 30)); time.sleep(1); shot("click"); ok("двойной щелчок: значок", "icon=1" in drive(), drive()); ok("двойной щелчок: журнал в файле", "слушает" in log())
    drive("post", "0x10", 0, 0); ok("двойной щелчок: вышел", until(lambda: not echo()))
print("ИТОГ", part, "плохих:", bad); sys.exit(bad > 0)

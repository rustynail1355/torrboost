#!/usr/bin/env python3
"""Обновление кнопкой в Windows (Wine): сломанная версия, исправная в окне и со значком. Запуск на стенде из папки rust:
  tests/update_wine.py <прежняя.exe> <новая.exe> <ключ.pem>
Сборки и номера те же, что для tests/update.py. Нужны образы tslite-wine-x (его делает tests/tray/run.sh) и torrserver-boost-build.
"""
import hashlib, http.server, io, json, os, re, shutil, subprocess as sp, sys, tempfile, threading, time, urllib.request as U, zipfile
def numbers():
    """Номер этой сборки из Cargo.toml и следующий за ним: им притворяется новая версия."""
    old = re.search(r'^version = "(\d+)\.(\d+)\.(\d+)"', open("Cargo.toml", encoding="utf-8").read(), re.M).groups()
    return ".".join(old), f"{old[0]}.{int(old[1]) + 1}.0"


# Внутри контейнера Cargo.toml нет, номера приходят ключами.
WAS, V = sys.argv[2:4] if sys.argv[1:2] == ["inside"] else numbers()
bad = 0
WHY = f"Версия {V} не поставлена, работает прежняя. [network] listen: " + "очень длинная причина, " * 20 + "конец"
BROKEN = '#include <stdio.h>\n#include <string.h>\nint main(int c,char**v){if(c>1&&!strcmp(v[1],"--version")){puts("TorrServer Boost %s");return 0;}fputs("nope\\n",stderr);return 3;}\n' % V
# Не поняла защитную строку: код 87, причина — последней строкой.
REFUSED = BROKEN.replace("nope", WHY).replace("return 3", "return 87")


def outside():
    old, new, key = map(os.path.abspath, sys.argv[1:4]); d = tempfile.mkdtemp(prefix="update-wine-"); os.chmod(d, 0o755); me = ["-u", f"{os.getuid()}:{os.getgid()}"]
    shutil.copy(old, d + "/old.exe"); shutil.copy(new, d + "/new.exe"); shutil.copy(__file__, d + "/t.py"); [open(f"{d}/{k}.c", "w").write(c) for k, c in (("broken", BROKEN), ("refused", REFUSED))]
    for k in ("broken", "refused"): sp.run(["docker", "run", "--rm", *me, "-v", d + ":/o", "torrserver-boost-build", "x86_64-w64-mingw32-gcc", "-o", f"/o/{k}.exe", f"/o/{k}.c"], check=True)
    for kind in ("new", "broken", "refused"):
        name = f"torrserver-boost-{V}-windows-amd64"; buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z: z.writestr(name + "/README.md", "x"); z.write(f"{d}/{kind}.exe", name + "/torrserver.exe")
        w = f"{d}/site-{kind}"; os.makedirs(w); open(f"{w}/pack", "wb").write(buf.getvalue())
        open(w + "/SHA256SUMS", "w").write(f"{hashlib.sha256(buf.getvalue()).hexdigest()}  {name}.zip\n{'0' * 64}  torrserver-boost-{V}-source.tar.gz\n")
        open(w + "/SHA256SUMS.sig", "w").write(sp.run(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", key, "-in", w + "/SHA256SUMS"], capture_output=True, check=True).stdout.hex() + "\n")
    r = sp.run(["docker", "run", "--rm", "--init", "--network", "none", "--cpus", "2", *me, "-v", d + ":/t", "tslite-wine-x", "python3", "/t/t.py", "inside", WAS, V], timeout=560).returncode
    shutil.rmtree(d, ignore_errors=True); return r


def ok(what, good, more=""):
    global bad; bad += not good; print("ок  " if good else "НЕТ ", what, "" if good else str(more)[-1500:], flush=True)


KIND = ["broken"]


class Site(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        n = self.path.rsplit("/", 1)[1]; b = open(f"/t/site-{KIND[0]}/" + (n if n.startswith("SHA") else "pack"), "rb").read()
        self.send_response(200); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)

    def log_message(self, *a): pass


def call(body=None, path="/update"):
    r = U.Request("http://127.0.0.1:8190" + path, None if body is None else json.dumps(body).encode(), {"Content-Type": "application/json"})
    return json.loads(U.urlopen(r, timeout=30).read() or b"{}")


def until(f, t):
    end = time.time() + t
    while time.time() < end:
        try:
            v = f()
            if v: return v
        except Exception: pass
        time.sleep(.2)


def install(kind):
    KIND[0] = kind; call({"action": "check"}); call({"action": "install", "version": V}); call({"action": "now"})
    return until(lambda: (lambda d: d if d["state"] in ("failed", "idle") else None)(call()), 120) or {"state": "нет конца", "version": "", "why": ""}


def inside():
    os.environ.update(DISPLAY=":7", WINEDEBUG="-all", LC_ALL="C.UTF-8", HOME="/tmp/h", WINEPREFIX="/tmp/h/p", WINEDLLOVERRIDES="mscoree,mshtml="); os.makedirs("/tmp/h")
    sp.Popen(["Xvfb", ":7", "-screen", "0", "1000x700x24"], stderr=sp.DEVNULL); time.sleep(1); sp.run(["wineboot", "-i"], stdout=sp.DEVNULL, stderr=sp.DEVNULL, timeout=150)
    sp.Popen(["wine", "explorer", "/desktop=shell,1000x700"], stdout=sp.DEVNULL, stderr=sp.DEVNULL); time.sleep(3)
    threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", 18390), Site).serve_forever, daemon=True).start()
    for mode in ("окно", "значок"):
        app, cfg = f"/tmp/Мои программы {mode}", f"/tmp/настройки {mode}"; os.makedirs(app); os.makedirs(cfg); shutil.copy("/t/old.exe", app + "/torrserver.exe")
        text = "[server]\nport = 8190\n[peers]\nupnp = no\ndht = no\nlpd = no\n[trackers]\nlist = no\n[modules]\ndiscovery = no\n"; open(cfg + "/torrserver.conf", "w").write(text)
        out = open(f"/tmp/{mode}.log", "w+"); p = sp.Popen(["wine", app + "/torrserver.exe", "--tray=" + ("yes" if mode == "значок" else "no"), "--path", "Z:" + cfg.replace("/", "\\")], stdout=out, stderr=out)
        log = lambda: open(f"/tmp/{mode}.log").read() + (open(cfg + "/torrserver.log").read() if os.path.exists(cfg + "/torrserver.log") else "")
        ok(f"{mode}: сервер отвечает", until(lambda: call(), 60), log()); d = call({"action": "check"}); ok(f"{mode}: может заменить себя", d["how"] == "self" and d["newer"], d)
        d = install("broken"); ok(f"{mode}: сломанная версия — работает прежняя, причина видна", d["state"] == "failed" and "nope" in d["why"] and WAS in d["version"] and os.listdir(app) == ["torrserver.exe"] and p.poll() is None, (d, os.listdir(app), log()))
        d = install("refused"); ok(f"{mode}: отказ новой версии — причина целиком, работает прежняя", d["state"] == "failed" and d["why"] == WHY and WAS in d["version"] and os.listdir(app) == ["torrserver.exe"], d)
        t = time.time(); d = install("new"); ok(f"{mode}: исправная встала за {time.time() - t:.0f} с", d["state"] == "idle" and d["version"] == V and sorted(os.listdir(app)) == ["torrserver.exe", "torrserver.prev.exe"], (d, os.listdir(app), log()))
        ok(f"{mode}: программа новая, прежняя рядом, настройки те же", open(app + "/torrserver.exe", "rb").read() == open("/t/new.exe", "rb").read() and open(app + "/torrserver.prev.exe", "rb").read() == open("/t/old.exe", "rb").read() and open(cfg + "/torrserver.conf").read() == text)
        ok(f"{mode}: работает из своего файла", d["file"].endswith("\\torrserver.exe"), d["file"])
        if mode == "окно": ok("окно: первый процесс ждёт нового", p.poll() is None)
        else: ok("значок: первый процесс вышел", until(lambda: p.poll() is not None, 10), "висит")
        U.urlopen("http://127.0.0.1:8190/shutdown", timeout=10).read()
        if mode == "окно": ok("окно: остановили новый — вышел и первый, код 0", until(lambda: p.poll() is not None, 30) and p.returncode == 0, p.poll())
        time.sleep(2)
    print("не прошло:", bad); return 1 if bad else 0


if __name__ == "__main__": sys.exit(inside() if sys.argv[1] == "inside" else outside())

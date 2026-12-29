#!/usr/bin/env python3
"""HTTPS в сервере на Rust: то, чего не проверяет сверка с TorrServer (разделы https* и fork в mods4.py).

Пароль, чужие адреса, имена и сайты действуют на втором порту так же, как на обычном; закрытый ключ не виден ни в
ответах, ни в журнале; смена сертификата файлами на ходу; отказ запуска; ссылки в плейлисте; только новые шифры.
  ./iso.sh /t/https.py <сборка>                      (на стенде)
  NET=msxnet ./iso.sh /t/https.py <сборка>           то же и чужой адрес: сеть — как для msx.py
  ./iso.sh /t/https.py <сборка> speed <прежняя>      скорость обычного HTTP против прежней сборки и скорость HTTPS
Сертификаты — временные, из openssl, стираются в конце.
"""
import base64, http.client, http.server, json, os, shutil, socket, ssl, subprocess, sys, tempfile, threading, time
sys.path.insert(0, "/t")
import compare as C, mods as M

PORT, TLS, bad = 18096, 18443, 0
CTX = ssl._create_unverified_context()


def ok(name, good, why=""):
    global bad
    bad += not good; print("да " if good else "НЕТ", name, "" if good else why, flush=True)


def pair(d, name):
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-days", "9", "-subj", "/CN=" + name,
                    "-addext", "subjectAltName=DNS:" + name, "-keyout", d + "/k.pem", "-out", d + "/c.pem"], check=True, capture_output=True)


def ask(method, path, body=None, tls=True, host=None, src=None, ctx=CTX, **h):
    a = dict(timeout=20, source_address=(src, 0) if src else None)
    c = http.client.HTTPSConnection("127.0.0.1", TLS, context=ctx, **a) if tls else http.client.HTTPConnection("127.0.0.1", PORT, **a)
    c.putrequest(method, path, skip_host=True); c.putheader("Host", host or f"127.0.0.1:{TLS if tls else PORT}")
    if body is not None:
        body = body if isinstance(body, bytes) else json.dumps(body).encode(); c.putheader("Content-Type", "application/json"); c.putheader("Content-Length", str(len(body)))
    for k, v in h.items(): c.putheader(k.replace("_", "-"), v)
    c.endheaders(body); r = c.getresponse(); d = r.read(); c.close()
    return r.status, {k.lower(): v for k, v in r.getheaders()}, d


class Run:
    def __init__(self, binary, conf, *args):
        self.d = tempfile.mkdtemp(); os.makedirs(self.d + "/cfg"); open(self.d + "/cfg/torrserver.conf", "w").write(conf)
        self.log = open(self.d + "/log", "ab")
        self.p = subprocess.Popen([binary, "--path", self.d + "/cfg", "--port", str(PORT), *(() if "--ip" in args else ("--ip", "127.0.0.1")), *args], stdout=self.log, stderr=self.log)
    def up(self, tls=True):
        for _ in range(100):
            try: ask("GET", "/echo", tls=tls); return self
            except OSError: time.sleep(.1)
            if self.p.poll() is not None: break
        raise SystemExit("не поднялся: " + self.text())
    def code(self):
        try: return self.p.wait(15)
        except subprocess.TimeoutExpired: return "работает"
    def text(self): return open(self.d + "/log").read()
    def stop(self):
        if self.p.poll() is None: self.p.terminate(); self.p.wait(20)
        shutil.rmtree(self.d, ignore_errors=True)


CONF = f"[modules]\nhttps = yes\ndiscovery = no\n[https]\nport = {TLS}\n"


def same_guards(binary):
    s = Run(binary, CONF.replace("[https]", "password = yes\n[password]\nuser = u\npassword = p\n[https]")).up()
    try:
        me = {"Authorization": "Basic " + base64.b64encode(b"u:p").decode()}; no = {"Authorization": "Basic " + base64.b64encode(b"u:x").decode()}
        both = lambda *a, **k: (ask(*a, **k)[0], ask(*a, tls=False, **k)[0])
        ok("без пароля закрыто", both("GET", "/modules") == (401, 401), both("GET", "/modules"))
        ok("неверный пароль не подходит", both("GET", "/modules", **no) == (401, 401)); ok("верный подходит", both("GET", "/modules", **me) == (200, 200))
        ok("сертификат без пароля не меняется и не виден", [ask(m, p)[0] for m, p in (("GET", "/ssl/status"), ("POST", "/ssl/regenerate"), ("POST", "/ssl/upload"), ("GET", "/ssl/cert"))] == [401] * 4)
        ok("чужое имя", both("GET", "/echo", host="evil.example", **me) == (421, 421), both("GET", "/echo", host="evil.example", **me))
        evil = {"Origin": "https://evil.example"}
        got = [both(m, p, b, **me, **evil) for m, p, b in (("POST", "/ssl/regenerate", {}), ("POST", "/ssl/paths", {"cert": "/a", "key": "/a"}), ("GET", "/ssl/status", None), ("GET", "/shutdown", None), ("POST", "/modules", {"action": "set", "id": "msx", "enabled": True}))]
        ok("чужой сайт", got == [(403, 403)] * 5, got)
        own = {"Origin": f"https://127.0.0.1:{TLS}"}
        ok("своя страница по HTTPS", ask("POST", "/ssl/selfsigned", {}, **me, **own)[0] == 200)
        ok("запрос самого сервера", both("GET", "/modules", X_TorrServer_Own="1", **me)[0] == both("GET", "/modules", X_TorrServer_Own="1", **me)[1] != 200, both("GET", "/modules", X_TorrServer_Own="1", **me))
        ok("на порту HTTPS без шифрования пароль не принимается", http_on_tls(me)[0] in (307, 421), http_on_tls(me))
        for v, good in ((ssl.TLSVersion.TLSv1_1, False), (ssl.TLSVersion.TLSv1_2, True), (ssl.TLSVersion.TLSv1_3, True)):
            ctx = ssl._create_unverified_context(); ctx.set_ciphers("ALL:@SECLEVEL=0"); ctx.minimum_version = ctx.maximum_version = v
            try: got = ask("GET", "/echo", ctx=ctx)[0] == 200
            except OSError: got = False
            ok(v.name + (" работает" if good else " не принимается"), got == good)
        key = open(s.d + "/cfg/server.key").read(); mode = oct(os.stat(s.d + "/cfg/server.key").st_mode)[-3:]
        ok("файл ключа читает только владелец", mode == "600", mode)
        said = b"".join(ask(m, p, b, **me)[2] for m, p, b in (("GET", "/ssl/status", None), ("GET", "/ssl/cert", None), ("GET", "/conf", None), ("GET", "/modules", None), ("POST", "/settings", {"action": "get"}))).decode() + s.text()
        ok("ключа нет в ответах и журнале", "PRIVATE" not in said and key.split("\n")[1] not in said)
    finally: s.stop()


def stranger(binary):
    ip = next(l.split()[0] for l in open("/etc/hosts") if l.split() and l.split()[-1] == socket.gethostname())
    if ip.startswith(("10.", "192.168.", "172.", "127.")): return print("пропущено: нужна NET=msxnet")
    s = Run(binary, CONF, "--ip", "0.0.0.0").up()
    try:
        for tls, port in (True, TLS), (False, PORT):
            c = socket.create_connection((ip, port)); c = CTX.wrap_socket(c) if tls else c
            c.sendall(f"GET /modules HTTP/1.1\r\nHost: {ip}:{port}\r\nConnection: close\r\n\r\n".encode()); got = c.recv(99).split(b"\r")[0]; c.close()
            ok(f"чужой адрес, {'HTTPS' if tls else 'HTTP'}", b" 403 " in got, got)
    finally: s.stop()


def one_way(binary):
    """`only` включают с обычного порта: ответ на саму правку доходит."""
    s = Run(binary, CONF).up()
    try:
        for i in range(5):
            r = ask("POST", "/modules", {"action": "set", "id": "https", "settings": {"only": True}}, tls=False); time.sleep(1.5)
            try: ask("GET", "/echo", tls=False); shut = False
            except OSError: shut = True
            b = ask("POST", "/modules", {"action": "set", "id": "https", "settings": {"only": False}}); time.sleep(.5)
            if not (r[0] == b[0] == 200 and shut and ask("GET", "/echo", tls=False)[0] == 200): return ok("закрыть обычный порт с него самого и вернуть", False, (i, r, shut, b))
        ok("закрыть обычный порт с него самого и вернуть, 5 раз", True)
    finally: s.stop()


def busy_port(binary):
    """Новый порт занят, правка пришла через сам HTTPS: ответ доходит, обычный порт работает и при `only`."""
    s = Run(binary, CONF + "only = yes\n").up(); busy = socket.create_server(("127.0.0.1", 18444))
    try:
        r = ask("POST", "/modules", {"action": "set", "id": "https", "settings": {"port": 18444}}); got = json.loads(r[2]); time.sleep(1)
        ok("смена порта на занятый: ответ дошёл, ошибка видна", r[0] == 200 and got["state"] == "failed", got); ok("обычный порт открылся", ask("GET", "/echo", tls=False)[0] == 200)
        r = ask("POST", "/settings", {"action": "set", "sets": {"SslCert": "/dev/zero", "SslKey": "/dev/zero", "SslPort": PORT}}, tls=False); ok("SslPort равен обычному: отказ", r[0] == 400, r)
        ask("POST", "/settings", {"action": "set", "sets": {"SslCert": "/dev/zero", "SslKey": "/dev/zero"}}, tls=False); got = json.loads(ask("POST", "/settings", {"action": "get"}, tls=False)[2])
        ok("пути сертификата запросом не меняются", got["SslCert"] == got["SslKey"] == "", (got["SslCert"], got["SslKey"]))
        r = ask("POST", "/modules", {"action": "set", "id": "https", "settings": {"cert": "/a", "key": "/b"}}, tls=False); ok("и через /modules", r[0] == 400, r)
    finally: s.stop(); busy.close()


def lost_port(binary):
    """`only` сняли, а обычный порт занял другой: в журнале одна запись, порт открывается, как только освободится."""
    s = Run(binary, CONF + "only = yes\n").up(); busy = socket.create_server(("127.0.0.1", PORT))
    try:
        r = ask("POST", "/modules", {"action": "set", "id": "https", "settings": {"only": False}}); time.sleep(17); n = s.text().count("обычный порт не открылся")
        ok("обычный порт занят: одна запись за 17 с", r[0] == 200 and n == 1, n); busy.close(); time.sleep(7)
        ok("освободился — открылся", ask("GET", "/echo", tls=False)[0] == 200)
    finally: s.stop(); busy.close()


def http_on_tls(h):
    c = http.client.HTTPConnection("127.0.0.1", TLS, timeout=10); c.request("GET", "/modules", headers=h); r = c.getresponse(); return r.status, r.getheader("Location"), r.read()


def files(binary):
    d = tempfile.mkdtemp(); pair(d, "tv.example.com"); s = Run(binary, CONF + f"cert = {d}/c.pem\nkey = {d}/k.pem\n").up()
    seen = lambda: ssl.get_server_certificate(("127.0.0.1", TLS))
    try:
        ok("имя из своего сертификата принимается", ask("GET", "/echo", host=f"tv.example.com:{TLS}")[0] == 200); was = seen()
        ctx = ssl.create_default_context(cafile=d + "/c.pem"); w = ctx.wrap_socket(socket.create_connection(("127.0.0.1", TLS)), server_hostname="tv.example.com"); w.close(); ok("клиент с проверкой сертификата подключается", True)
        pair(d, "new.example.com"); time.sleep(6); now = seen()
        ok("заменённые файлы подхватываются сами", now != was and ask("GET", "/echo", host="new.example.com")[0] == 200 and ask("GET", "/echo", host="tv.example.com")[0] == 421)
        open(d + "/c.pem", "w").write("мусор"); time.sleep(6); ok("негодная замена не ломает", seen() == now and "не взят" in s.text())
    finally: s.stop(); shutil.rmtree(d)


def refusals(binary):
    busy = socket.create_server(("127.0.0.1", TLS))
    for name, conf, args in (("ключ --ssl, порт занят", "[modules]\ndiscovery = no\n", ("--ssl", "--sslport", str(TLS))), ("only в файле, порт занят", CONF + "only = yes\n", ()),
                             ("--https-only без --ssl", "", ("--https-only",)), ("--ssl=no --https-only", "", ("--ssl=no", "--https-only")), ("файла нет", "", ("--ssl", "--sslcert", "/нет", "--sslkey", "/нет"))):
        s = Run(binary, conf, *args); c = s.code(); ok(name + ": сервер не запускается и объясняет", c not in (0, "работает") and ("HTTPS" in s.text() or "--ssl" in s.text()), (c, s.text()[-400:])); s.stop()
    s = Run(binary, CONF + "only = дa\n"); s.up(tls=False); ok("only с опечаткой: действует обычное no, обычный порт открыт", "[https] only" in s.text(), s.text()[-400:]); s.stop()
    s = Run(binary, CONF + "only =\n"); s.up(tls=False); ok("пустое only, порт занят: обычный порт работает", True); s.stop()
    s = Run(binary, CONF, "--ssl=no", "--https-only=no"); s.up(tls=False); ok("--ssl=no выключает", ask("GET", "/ssl/status", tls=False)[0] == 404); s.stop()
    s = Run(binary, CONF); s.up(tls=False); ok("просто включённый в файле, порт занят: обычный порт работает", ask("GET", "/echo", tls=False)[0] == 200); s.stop(); busy.close()


class Media(C.Srv):
    """Обычный порт отдаёт только видео: готовность узнаём по HTTPS."""
    def req(self, method, path, body=None, headers=None, timeout=0): return ask(method, path, body)


def links(binary):
    threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", C.TRACK_PORT), C.Track).serve_forever, daemon=True).start()
    root = tempfile.mkdtemp(); os.makedirs(root + "/cfg"); s = Media(binary, PORT, 18296, root, args=("--ssl", "--sslport", str(TLS), "--force-https", "--http-media"))
    try:
        M.add(s)
        base = json.loads(ask("GET", "/mediabase")[2])["base"]; ok("адрес для плееров — обычный порт", base == f"http://127.0.0.1:{PORT}", base)
        l = ask("GET", "/playlist?hash=" + C.HASH)[2].decode(); ok("плейлист ведёт на обычный порт", f"http://127.0.0.1:{PORT}/" in l and "https" not in l, l[:300])
        r = ask("POST", "/modules", {"action": "set", "id": "mcp", "enabled": True}); r = ask("POST", "/mcp", {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "get_playlist_url", "arguments": {"hash": C.HASH}}}, Accept="application/json, text/event-stream")
        ok("ссылка от mcp — тоже", f"http://127.0.0.1:{PORT}/playlist" in r[2].decode(), r)
        u = f"/stream/f?link={C.HASH}&index=2&play"; a, b = ask("GET", u), ask("GET", u, tls=False); ok("видео по обоим портам одинаковое", a[0] == b[0] == 200 and a[2] == b[2] and len(a[2]) > 0, (a[0], b[0]))
        r = ask("GET", u, Range="bytes=100-299"); ok("часть файла", r[0] == 206 and r[2] == a[2][100:300])
    finally: s.stop(); shutil.rmtree(root)


def speed(new, old):
    def cpu(p): f = open(f"/proc/{p}/stat").read().rsplit(")", 1)[1].split(); return (int(f[11]) + int(f[12])) / os.sysconf("SC_CLK_TCK")
    def rss(p): return int(next(l for l in open(f"/proc/{p}/status") if l.startswith("VmRSS")).split()[1]) / 1024
    def big(s, tls):
        c = http.client.HTTPSConnection("127.0.0.1", TLS, context=CTX) if tls else http.client.HTTPConnection("127.0.0.1", PORT)
        a, t, n = cpu(s.p.pid), time.time(), 0; c.request("GET", "/download/3000"); r = c.getresponse(); buf = memoryview(bytearray(1 << 20))
        while k := r.readinto(buf): n += k
        t = time.time() - t; return n / t / 1e6, (cpu(s.p.pid) - a) / (n / 1e9)
    def small(s, tls, many=8000):
        c = http.client.HTTPSConnection("127.0.0.1", TLS, context=CTX) if tls else http.client.HTTPConnection("127.0.0.1", PORT)
        a = cpu(s.p.pid)
        for _ in range(many): c.request("GET", "/echo"); c.getresponse().read()
        return (cpu(s.p.pid) - a) / many * 1e6
    out = {}
    for _ in range(5):
        for name, b, conf, tls in (("прежняя, HTTP", old, "[modules]\ndiscovery = no\n", False), ("новая, HTTP, модуль выключен", new, "[modules]\ndiscovery = no\n", False), ("новая, HTTP, модуль включён", new, CONF, False), ("новая, HTTPS", new, CONF, True)):
            s = Run(b, conf).up(tls=False)
            if tls: s.up()
            idle = rss(s.p.pid); x = big(s, tls); y = small(s, tls); out.setdefault(name, []).append((*x, y, idle)); s.stop()
    for k, v in out.items():
        m = [sorted(c)[len(c) // 2] for c in zip(*v)]; print(f"{k:32} {m[0]:7.0f} МБ/с  {m[1]:.3f} с процессора на ГБ  {m[2]:5.1f} мкс на короткий запрос  {m[3]:.1f} МБ памяти в покое")


if __name__ == "__main__":
    b = os.path.abspath(sys.argv[1])
    if sys.argv[2:3] == ["speed"]: speed(b, os.path.abspath(sys.argv[3])); sys.exit()
    for f in stranger, same_guards, one_way, busy_port, lost_port, files, refusals, links: print("==", f.__name__); f(b)
    print("не прошло:", bad); sys.exit(bool(bad))

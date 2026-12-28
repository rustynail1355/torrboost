"""Ссылки на .torrent: что Jackett и трекеры присылают вместо файла и как долго. Сверка с TorrServer.
Запуск: python3 links.py <эталон TorrServer> <проверяемый сервер>; нужен только 127.0.0.1. Занимает минуты две."""
import base64, gzip, http.server, json, os, subprocess, sys, tempfile, threading, time, urllib.error, urllib.request

SITE, HASH = 18555, "0123456789abcdef0123456789abcdef01234567"
MAG = "magnet:?xt=urn:btih:%s&dn=a&tr=%s"


def torrent(name, pieces=1):
    n, size = name.encode(), 16384 * pieces
    return b"d4:infod6:lengthi%de4:name%d:%s12:piece lengthi16384e6:pieces%d:" % (size, len(n), n, 20 * pieces) + b"a" * (20 * pieces) + b"ee"


BIG = torrent("big", 1_000_000)  # 20 МБ: раньше предел был 16


class Site(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def send(self, code, body=b"", **h):
        self.send_response(code)
        for k, v in h.items(): self.send_header(k.replace("_", "-"), v)
        if "Transfer_Encoding" not in h: self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        p, t = self.path, torrent(self.path[1:].split("?")[0] or "x")
        try:
            if p.startswith("/slow"): time.sleep(int(p[5:])); self.send(200, t)
            elif p == "/to-magnet": self.send(302, Location=MAG % (HASH, "udp%3A%2F%2F192.0.2.1%3A1337"))
            elif p == "/to-magnet-plain": self.send(302, Location=MAG % (HASH, "udp://192.0.2.1:1337"))
            elif p == "/to-query": self.send(302, Location="/dl?u=http://a/b")
            elif p == "/dir/near": self.send(302, Location="next")
            elif p == "/no-scheme": self.send(302, Location=f"//127.0.0.1:{SITE}/other")
            elif p.startswith("/loop"): n = int(p[5:]); self.send(302, Location=f"/loop{n - 1}") if n else self.send(200, t)
            elif p == "/gzip": self.send(200, gzip.compress(t), Content_Encoding="gzip")
            elif p == "/chunked": self.send(200, b"%x\r\n%s\r\n0\r\n\r\n" % (len(t), t), Transfer_Encoding="chunked")
            elif p == "/big": self.send(200, BIG)
            elif p == "/tail": self.send(200, t + b"\r\n")
            elif p == "/password":
                ok = self.headers.get("Authorization") == "Basic " + base64.b64encode(b"me:pass").decode()
                self.send(200 if ok else 401, t if ok else b"")
            elif p == "/404": self.send(404, b"no")
            elif p == "/500": self.send(500, b"no")
            elif p == "/html": self.send(200, b"<html>login</html>", Content_Type="text/html")
            elif p == "/empty": self.send(200)
            else: self.send(200, t)
        except OSError: pass

    def log_message(self, *a): pass


CASES = ["plain", "slow1", "slow20", "slow50", "to-magnet", "to-magnet-plain", "to-query", "dir/near", "no-scheme", "loop5", "loop8", "loop9", "loop30",
         "gzip", "chunked", "big", "tail", "password", "404", "500", "html", "empty"]


def ask(port, case):
    who = "me:pass@" if case == "password" else ""
    body = json.dumps({"action": "add", "link": f"http://{who}127.0.0.1:{SITE}/{case}", "save_to_db": False}).encode()
    start = time.time()
    try:
        with urllib.request.urlopen(urllib.request.Request(f"http://127.0.0.1:{port}/torrents", body), timeout=90) as r: d = json.load(r); out = (r.status, d["hash"])
        text = ""
    except urllib.error.HTTPError as e: out, text = (e.code, ""), e.read().decode(errors="replace")[:120]
    return out, text.strip(), time.time() - start


class Server:
    """TorrServer иногда падает на добавлении раздачи — тогда запускаем заново и спрашиваем ещё раз."""
    def __init__(self, exe, port): self.exe, self.port, self.dir, self.falls, self.p = os.path.abspath(exe), port, tempfile.mkdtemp(), 0, None

    def up(self):
        if self.p and self.p.poll() is None: return
        self.p = subprocess.Popen([self.exe, "-p", str(self.port), "-d", self.dir], cwd=self.dir, stdout=open(self.dir + "/log", "ab"), stderr=subprocess.STDOUT)
        for _ in range(100):
            try: urllib.request.urlopen(f"http://127.0.0.1:{self.port}/echo", timeout=2).read(); return
            except OSError: time.sleep(0.1)
        raise SystemExit("не запустился: " + open(self.dir + "/log", errors="replace").read()[-600:])

    def all(self, res):
        for c in CASES:
            for _ in range(3):
                self.up()
                try: res[c] = ask(self.port, c); break
                except OSError as e: self.falls += 1; res[c] = ((0, ""), f"сервер упал: {e}", 0.0); time.sleep(0.5)


threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", SITE), Site).serve_forever, daemon=True).start()
two, res, bad = [Server(exe, 18601 + i) for i, exe in enumerate(sys.argv[1:3])], [{}, {}], 0
try:
    work = [threading.Thread(target=s.all, args=(r,)) for s, r in zip(two, res)]
    for t in work: t.start()
    for t in work: t.join()
finally:
    for s in two: s.p and s.p.kill()
for c in CASES:
    (a, at, _), (b, bt, sec) = res[0][c], res[1][c]
    same = a == b; bad += not same
    print("ok " if same else "НЕТ", f"{c:16} эталон {a[0]} {a[1][:8]:8} проверяемый {b[0]} {b[1][:8]:8} {sec:5.1f} с  {bt}" + ("" if same else f"  | эталон: {at}"))
print("различий:", bad, "падений:", two[0].falls, two[1].falls)
for s in two:
    if s.falls: print(open(s.dir + "/log", errors="replace").read()[-1200:])
sys.exit(bad != 0)

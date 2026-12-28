#!/usr/bin/env python3
"""Поиск через Jackett и Prowlarr в сервере на Rust: то, чего не проверяет сверка с TorrServer (раздел torznab в mods.py).

Ключ не попадает в журнал и на страницу, чужой сайт не управляет проверкой, выключение не ждёт чужой сервер,
прокси не обходится. Jackett поддельный. Запуск на стенде: ./iso.sh /t/torznab.py <сборка>
"""
import http.client, http.server, json, os, socket, sys, tempfile, threading, time, urllib.parse as U
sys.path.insert(0, "/t")
import compare as C

ITEM = '<rss><channel><item><title>%s</title><size>1</size></item></channel></rss>'
KEYS = ("KEYFILE", "KEYURL", "KEYPASS", "KEYAPP")
asked, wait, bad = [], threading.Event(), 0


def ok(name, good, why=""):
    global bad
    bad += not good; print("да " if good else "НЕТ", name, "" if good else why, flush=True)


class Jackett(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        u = U.urlsplit(self.path); q = dict(U.parse_qsl(u.query)); asked.append((u.path, q, dict(self.headers)))
        if q.get("q") == "долго": wait.wait(60)
        if q.get("q") == "капля":
            self.send_response(200); self.end_headers()
            try:
                for _ in range(600): self.wfile.write(b" "); time.sleep(.1)
            except OSError: pass
            return
        if q.get("q") == "вход":
            self.send_response(302); self.send_header("Location", "/login"); self.end_headers(); return
        b = "<html><body>login</body></html>" if u.path == "/login" else '<error code="100" description="Invalid API Key"/>' if q.get("q") == "ключ" else ITEM % u.path
        self.send_response(200); self.end_headers(); self.wfile.write(b.encode())
    def log_message(self, *a): pass


def main():
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 18210), Jackett); srv.daemon_threads = True
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    d = tempfile.mkdtemp(); os.makedirs(d + "/cfg")
    conf = lambda more="": open(d + "/cfg/torrserver.conf", "w").write(
        "[modules]\nsearch_torznab = yes\n[search_torznab]\nurl = \"http://me:KEYPASS@127.0.0.1:18210/own/api?apikey=KEYURL\"\nkey = KEYFILE\n" + more)
    conf(); C.SETS["TorznabUrls"] = []
    s = C.Srv(os.path.abspath(sys.argv[1]), 18096, 18296, d)
    find = lambda q, i="", **k: json.loads(s.req("GET", f"/torznab/search/?query={U.quote(q)}{i}", **k)[2])
    names = lambda r: [x["Title"] for x in r]
    try:
        ok("свой сервер из файла", names(find("a")) == ["/own/api"], asked)
        p, q, h = asked[-1]
        ok("что спросили", q == {"apikey": "KEYFILE", "t": "search", "q": "a", "cat": "5000,2000"} and h.get("Authorization", "").startswith("Basic "), asked[-1])
        sets = json.loads(s.req("POST", "/settings", {"action": "get"})[2])
        sets["TorznabUrls"] = [{"Host": "http://127.0.0.1:18210/app?k=KEYAPP", "Key": "KEYAPP"}]
        s.req("POST", "/settings", {"action": "set", "sets": sets})
        ok("список приложения раньше своего", names(find("a")) == ["/app/api", "/own/api"])
        ok("номер — один сервер", names(find("a", "&index=1")) == ["/own/api"] and names(find("a", "&index=0")) == ["/app/api"])
        ok("отказ и страница входа — пусто", find("ключ") == [] and find("вход") == [])
        page = s.req("GET", "/modules")[2].decode(); foreign = s.req("POST", "/settings", {"action": "get"}, {"Origin": "http://evil.example"})[2].decode()
        ok("на странице ключей нет", not any(k in page + foreign for k in KEYS), page)
        ok("адрес на странице виден", "127.0.0.1:18210/own/api" in page)
        n = len(asked); r = s.req("POST", "/torznab/test", {"host": "127.0.0.1:18210", "key": "k"}, {"Origin": "http://evil.example"})
        ok("чужой сайт проверку не запускает", r[0] == 403 and len(asked) == n, r)

        # Выключение посреди поиска: Jackett молчит.
        got = []; t = threading.Thread(target=lambda: got.append(find("долго"))); t.start(); time.sleep(1); t0 = time.time()
        r = s.req("POST", "/modules", {"action": "set", "id": "search_torznab", "enabled": False}); took = time.time() - t0; t.join(5)
        ok("выключается сразу", r[0] == 200 and json.loads(r[2])["state"] == "off" and took < 2 and got == [[]], (took, got, r))
        r = s.req("GET", "/torznab/search/?query=a"); ok("выключен — 400 и []", (r[0], r[2]) == (400, b"[]"), r)
        s.req("POST", "/modules", {"action": "set", "id": "search_torznab", "enabled": True})

        t = threading.Thread(target=lambda: got.append(find("капля"))); t.start(); time.sleep(1); t0 = time.time()
        s.req("POST", "/modules", {"action": "set", "id": "search_torznab", "enabled": False}); ok("и когда сервер шлёт понемногу", time.time() - t0 < 2, time.time() - t0); t.join(5)
        s.req("POST", "/modules", {"action": "set", "id": "search_torznab", "enabled": True})

        # Клиент ушёл: места освобождаются, пятый поиск не ждёт четырёх брошенных.
        for _ in range(4):
            c = http.client.HTTPConnection("127.0.0.1", 18096); c.request("GET", "/torznab/search/?query=" + U.quote("долго")); time.sleep(.3); c.sock.shutdown(socket.SHUT_RDWR); c.close()
        t0 = time.time(); r = find("a", timeout=20); ok("ушедшие места не держат", len(r) == 2 and time.time() - t0 < 3, time.time() - t0)
        wait.set()
        log = open(d + "/out.log", encoding="utf8").read()
        ok("в журнале причина есть, ключей нет", "Invalid API Key" in log and "unexpected xml root: html" in log and not any(k in log for k in KEYS), log[-1500:])
        ok("без адреса и ключа в отказе", all(k not in s.req("POST", "/torznab/test", {"host": "http://127.0.0.1:1/?a=KEYURL", "key": "KEYFILE"})[2].decode() for k in KEYS))
    finally: s.stop()
    # Прокси на всё: домашний Jackett работает, в интернет модуль не ходит.
    conf("[network]\nproxy = socks5://127.0.0.1:1\nproxy_mode = full\n")
    s = C.Srv(os.path.abspath(sys.argv[1]), 18096, 18296, d, keep=True)
    try:
        ok("за прокси: дома", len(find("a")) == 2)
        r = json.loads(s.req("POST", "/torznab/test", {"host": "http://9.9.9.9", "key": "k"})[2]); ok("за прокси: не в интернет", not r["success"] and "proxy" in r["error"], r)
    finally: s.stop(); srv.shutdown()
    print("НЕ прошло:", bad); sys.exit(bool(bad))


main()

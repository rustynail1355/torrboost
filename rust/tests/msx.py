#!/usr/bin/env python3
"""Media Station X в сервере на Rust: то, чего не проверяет сверка с TorrServer (раздел msx в mods4.py).

Сайту приложения через /msx/proxy открыт только интернет, даже по имени и после перенаправления; оборванный ответ не
выглядит целым; выключение не ждёт чужой сервер; через /files не видно настроек. Интернет изображает сеть Docker с
адресом не из домашних:
  docker network create --internal --subnet 198.51.44.0/24 msxnet
  NET=msxnet ./iso.sh /t/msx.py <сборка>        (на стенде)
"""
import http.client, http.server, json, os, socket, sys, tempfile, threading, time, urllib.parse as U
sys.path.insert(0, "/t")
import compare as C

UP, SITE = 18211, {"Origin": "http://tsmsx.yourok.ru"}
asked, bad = [], 0


def ok(name, good, why=""):
    global bad
    bad += not good; print("да " if good else "НЕТ", name, "" if good else why, flush=True)


class Far(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def do_GET(self):
        n = int(self.headers.get("Content-Length") or 0); asked.append((self.command, self.path, dict(self.headers), self.rfile.read(n)))
        p = U.urlsplit(self.path).path
        if p.startswith("/to/"):
            self.send_response(302); self.send_header("Location", U.unquote(p[4:])); self.send_header("Content-Length", "0"); self.end_headers(); return
        self.send_response(404 if p == "/no" else 200); self.send_header("Content-Type", "video/mp4" if p == "/film" else "text/x-test")
        if p in ("/parts", "/torn", "/slow"):
            self.send_header("Transfer-Encoding", "chunked"); self.end_headers()
            try:
                for i in range(600 if p == "/slow" else 5):
                    self.wfile.write(b"5\r\nabcde\r\n"); self.wfile.flush(); time.sleep(.1 if p == "/slow" else 0)
                if p == "/parts": self.wfile.write(b"0\r\n\r\n")
            except OSError: asked.append("ушли")
            self.close_connection = True; return
        b = b"x" * 3_000_000 if p == "/big" else b"x" * 100_000_000 if p == "/film" else b"far"
        self.send_header("Content-Length", str(len(b))); self.end_headers()
        try:
            if self.command != "HEAD": self.wfile.write(b)
        except OSError: pass
    do_POST = do_HEAD = do_PUT = do_GET
    def log_message(self, *a): pass


def main():
    ip = next(l.split()[0] for l in open("/etc/hosts") if l.split() and l.split()[-1] == socket.gethostname())
    assert not ip.startswith(("10.", "192.168.", "172.", "127.")), f"нужна сеть с адресом не из домашних, а здесь {ip}"
    srv = http.server.ThreadingHTTPServer(("0.0.0.0", UP), Far); srv.daemon_threads = True
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    d = tempfile.mkdtemp(); v = d + "/v"; os.makedirs(d + "/cfg"); os.makedirs(v + "/под")
    open(v + "/a.txt", "w").write("привет"); open(v + "/x.html", "w").write("<script>1</script>"); open(d + "/cfg/secrets.json", "w").write("{}")
    os.symlink(d + "/cfg", v + "/ссылка"); os.symlink(v + "/под", v + "/фильмы")
    conf = lambda folder: open(d + "/cfg/torrserver.conf", "w").write(f"[modules]\nmsx = yes\ndiscovery = no\n[msx]\nfolder = {folder}\n")
    conf(v); s = C.Srv(os.path.abspath(sys.argv[1]), 18096, 18296, d)
    home, far = f"http://127.0.0.1:{UP}", f"http://{ip}:{UP}"
    def px(url, m="GET", h=None, more="", b=None):
        asked.clear(); return s.req(m, "/msx/proxy?url=" + U.quote(url, "") + more, b, h)
    put = lambda **k: json.loads(s.req("POST", "/modules", dict(action="set", id="msx", **k))[2])
    try:
        r = px(far + "/a", more="&header=X-A:%20b&header=Host:%20evil&header=Content-Length:%2099&header=transfer-encoding:chunked")
        h = asked[0][2]; ok("программе из дома интернет открыт", (r[0], r[2], r[1].get("content-type")) == (200, b"far", "text/x-test"), r)
        ok("заголовки: свой ушёл, границы запроса целы", h.get("X-A") == "b" and h["Host"] == f"{ip}:{UP}" and "Content-Length" not in h and "transfer-encoding" not in h, h)
        r = px(far + "/a", "POST", b="тело".encode()); ok("тело доходит", asked[0][0] == "POST" and asked[0][3] == "тело".encode(), asked)
        ok("код чужого сервера", px(far + "/no")[0] == 404)
        r = px(far + "/a", "HEAD"); ok("HEAD: длина без тела", r[1].get("content-length") == "3" and r[2] == b"", r)
        r = px(far + "/big"); ok("большой ответ целиком", len(r[2]) == 3_000_000 and r[1].get("content-length") == "3000000", len(r[2]))
        r = px(far + "/parts"); ok("длина неизвестна: частями", r[2] == b"abcde" * 5 and r[1].get("transfer-encoding") == "chunked", r)
        try: r = px(far + "/torn"); ok("оборванный ответ не выглядит целым", False, r)
        except http.client.IncompleteRead: ok("оборванный ответ не выглядит целым", True)
        r = px(f"http://127.0.0.1:{s.port}/shutdown"); ok("сам себя сервер не слушается", r[0] == 500 and s.req("GET", "/echo")[0] == 200, r)
        for u in ("://", "file:///etc/passwd", "ftp://a/"): ok("негодный адрес " + u, px(u)[0] == 500)

        r = px(far + "/a", h=SITE); ok("сайт приложения: интернет открыт", (r[0], r[2]) == (200, b"far"), r)
        ok("ответ не станет страницей сервера", r[1].get("content-security-policy") == "sandbox" and r[1].get("x-content-type-options") == "nosniff", r[1])
        for u in (home, f"http://localhost:{UP}", f"http://0.0.0.0:{UP}", f"http://[::ffff:127.0.0.1]:{UP}", f"http://127.0.0.1:{s.port}/echo"):
            for h in (SITE, None): r = px(u, h=h); ok(f"домой нельзя, {u}, {h}", r[0] == 500 and not asked, (r, asked))
        for u in (home + "/a", f"http://localhost:{UP}/a"):
            r = px(far + "/to/" + U.quote(u, ""), h=SITE); ok(f"и по перенаправлению, {u}", r[0] == 500 and len(asked) == 1, (r, asked))
        r = px(far + "/to/" + U.quote(far + "/a", ""), h=SITE); ok("перенаправление внутри интернета", r[2] == b"far", r)
        for h in ({"Origin": "http://evil.example"}, {"Origin": "null"}, {"Origin": "http://tsmsx.yourok.ru.evil.example"}, {"User-Agent": "Mozilla/5.0"}):
            r = px(far + "/a", h=h); ok(f"остальным закрыто: {h}", r[0] == 403 and not asked, r)

        r = s.req("GET", "/msx/"); ok("страница меню закрыта от прав сервера", r[1].get("content-security-policy") == "sandbox", r)
        for p in ("/msx/start.json", "/msx/trn", "/logo.png"):
            ok("чужой странице открыто: " + p, s.req("GET", p, None, {"Origin": "null"})[0] == 200)
        r = s.req("GET", "/msx/start.json")[2]; ok("задать первую страницу чужой не может", s.req("POST", "/msx/start.json", '"x"', {"Origin": "null"})[0] == 403 and s.req("GET", "/msx/start.json")[2] == r)

        r = s.req("GET", "/files/", None, SITE); names = r[2].decode()
        ok("список папки", r[0] == 200 and all(f">{n}</a>" in names for n in ("a.txt", "под/", "фильмы/", "x.html")), names)
        r = s.req("GET", "/files/a.txt", None, {"Range": "bytes=2-5"}); ok("часть файла", (r[0], r[2]) == (206, "привет".encode()[2:6]), r)
        r = s.req("GET", "/files/x.html"); ok("страница с диска не исполняется", "html" not in r[1]["content-type"] and "sandbox" in r[1].get("content-security-policy", ""), r[1])
        for p in ("%D1%81%D1%81%D1%8B%D0%BB%D0%BA%D0%B0/", "%D1%81%D1%81%D1%8B%D0%BB%D0%BA%D0%B0/secrets.json", "../cfg/secrets.json", "%2e%2e/cfg/secrets.json", "..%5ccfg", "/etc/passwd"):
            ok("не видно: " + p, s.req("GET", "/files/" + p)[0] == 404)
        ok("чужой сайт файлы не читает", s.req("GET", "/files/a.txt", None, {"Origin": "http://evil.example"})[0] == 403)
        ok("командой папку не задать", s.req("POST", "/files", '"/"')[0] == 403 and json.loads(s.req("GET", "/files")[2]) == v)
        r = put(settings={"folder": "/"}); ok("со страницы тоже", "error" in r and json.loads(s.req("GET", "/files")[2]) == v, r)
        r = put(settings={"folder": None}); ok("убрать можно", s.req("GET", "/files")[2] == b'""' and s.req("GET", "/files/a.txt")[0] == 404, r)

        c = http.client.HTTPConnection("127.0.0.1", s.port, timeout=20); asked.clear(); c.request("GET", "/msx/proxy?url=" + U.quote(far + "/slow", "")); r = c.getresponse(); r.read(5); c.sock and c.sock.close(); r.close(); c.close()
        till = time.time() + 5
        while "ушли" not in asked and time.time() < till: time.sleep(.1)
        ok("клиент ушёл — чужой сервер отпущен", "ушли" in asked, asked)
        got = []
        def slow():
            try: px(far + "/slow"); got.append("целый")
            except (http.client.HTTPException, OSError): got.append("обрыв")
        t = threading.Thread(target=slow); t.start(); time.sleep(1); a = time.time(); r = put(enabled=False); a = time.time() - a; t.join(20)
        ok("выключение не ждёт чужой сервер", r.get("state") == "off" and a < 2 and got == ["обрыв"], (r, a, got))
        # телевизор на паузе: ответ не читает, а модуль перезапускают
        put(enabled=True); open(v + "/big.mkv", "wb").truncate(1 << 30)
        conf(v); s.stop(); s = C.Srv(os.path.abspath(sys.argv[1]), 18096, 18296, d, keep=True)
        for path in ("/files/big.mkv", "/msx/proxy?url=" + U.quote(far + "/film", "")):
            k = socket.create_connection(("127.0.0.1", s.port)); k.sendall(f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".encode()); time.sleep(2)
            a = time.time(); r = put(settings={"sites": "a.example"}); a = time.time() - a; k.close()
            ok("пауза не мешает перезапуску: " + path[:12], r.get("state") == "running" and a < 2, (r, a)); put(settings={"sites": None})
        put(enabled=False)
        ok("выключен: адресов нет, исключений тоже", all(s.req("GET", p, None, SITE)[0] == 404 for p in ("/msx/", "/msx/proxy", "/files", "/logo.png")))
        threads = len(os.listdir(f"/proc/{s.p.pid}/task")); print("потоков после выключения:", threads)
        log = open(d + "/out.log", encoding="utf8", errors="replace").read(); ok("в журнале нет паник", "panicked" not in log, log[-800:])
    finally: s.stop()
    print("ошибок:", bad); sys.exit(bool(bad))


if __name__ == "__main__": main()

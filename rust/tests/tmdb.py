#!/usr/bin/env python3
"""Постеры из TMDB в сервере на Rust: модуль tmdb и поля TMDBSettings.

По умолчанию выключен, без ключа никуда не обращается, ключ не попадает в журнал и чужим сайтам. TMDB подставной:
с настоящим модуль здесь не проверяется. Запуск на стенде: ./iso.sh /t/tmdb.py <сборка>
"""
import http.server, json, os, sys, tempfile, threading, time, urllib.parse as U
sys.path.insert(0, "/t")
import compare as C

KEYS = ("KEYFILE77", "KEYAPP77", "KEYPAGE77")
asked, wait, bad = [], threading.Event(), 0


def ok(name, good, why=""):
    global bad
    bad += not good; print("да " if good else "НЕТ", name, "" if good else why, flush=True)


class Tmdb(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        u = U.urlsplit(self.path); q = dict(U.parse_qsl(u.query)); asked.append((u.path, q)); w = q.get("query", "")
        code, body = 200, {"results": [{"poster_path": "/one.jpg"}, {"poster_path": None}, {"name": "без постера"}, {"poster_path": "/two.jpg"}]}
        if w == "долго": wait.wait(60)
        if w == "нет": body = {"results": []}
        if w == "ключ": code, body = 401, {"status_message": "Invalid API key: " + q.get("api_key", "")}
        if w == "сбой": code = 500
        if w == "переезд" and u.path != "/new": self.send_response(302); self.send_header("Location", "/new?" + u.query); self.end_headers(); return
        b = b"<html>" if w == "страница" else json.dumps(body).encode()
        self.send_response(code); self.send_header("Content-Length", str(len(b))); self.end_headers()
        try: self.wfile.write(b)
        except OSError: pass
    def log_message(self, *a): pass


def main():
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 18220), Tmdb); srv.daemon_threads = True
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    d = tempfile.mkdtemp(); os.makedirs(d + "/cfg"); binary, fake = os.path.abspath(sys.argv[1]), "http://127.0.0.1:18220"
    conf = lambda t: open(d + "/cfg/torrserver.conf", "w").write(t)
    usual = {"APIKey": "", "APIURL": "https://api.themoviedb.org", "ImageURL": "https://image.tmdb.org", "ImageURLRu": "https://imagetmdb.com"}
    C.SETS["TMDBSettings"] = dict(usual, APIURL=fake)
    evil = {"Origin": "http://evil.example"}
    conf("")
    s = C.Srv(binary, 18096, 18296, d)
    find = lambda q, lang="ru", **k: s.req("GET", f"/tmdb/search?query={U.quote(q)}&language={lang}", **k)
    mod = lambda **k: json.loads(s.req("POST", "/modules", {"action": "set", "id": "tmdb", **k})[2])
    sets = lambda **k: json.loads(s.req("GET", "/tmdb/settings", **k)[2])
    logs = lambda: open(d + "/out.log", encoding="utf8").read()
    try:
        m = [x for x in json.loads(s.req("GET", "/modules")[2])["modules"] if x["id"] == "tmdb"][0]
        ok("обычно выключен", not m["enabled"] and not m["default"] and find("a")[0] == 404, m)
        m = mod(enabled=True)
        ok("без ключа не запускается и говорит, где его взять", m["state"] == "failed" and "themoviedb.org/settings/api" in m["error"], m)
        ok("и в TMDB не ходит", find("a")[0] == 404 and not asked, asked)

        # Ключ прислало приложение, как у TorrServer.
        x = json.loads(s.req("POST", "/settings", {"action": "get"})[2]); x["TMDBSettings"]["APIKey"] = "KEYAPP77"
        s.req("POST", "/settings", {"action": "set", "sets": x})
        r = find("Кин-дза-дза & Ко"); ok("ключ приложения действует", r[0] == 200 and json.loads(r[2]) == ["https://imagetmdb.com/t/p/w300/one.jpg", "https://imagetmdb.com/t/p/w300/two.jpg"], r)
        ok("запрос как у TorrServer", asked[-1] == ("/3/search/multi", {"api_key": "KEYAPP77", "language": "ru", "include_image_language": "ru,null,en", "query": "Кин-дза-дза & Ко"}), asked[-1])
        r = find("a", "en"); ok("по-английски картинки с другого адреса", json.loads(r[2])[0] == "https://image.tmdb.org/t/p/w300/one.jpg" and asked[-1][1]["language"] == "en", r)

        # Ключ со страницы главнее, в ответах его нет.
        m = mod(settings={"key": "KEYPAGE77", "images": "http://img.example/"}); find("a")
        ok("ключ со страницы главнее", m["state"] == "running" and asked[-1][1]["api_key"] == "KEYPAGE77", (m, asked[-1]))
        ok("со страницы ключ пишется в secrets.json, виден только владельцу", "KEYPAGE77" not in open(d + "/cfg/torrserver.conf").read() and "KEYPAGE77" in open(d + "/cfg/secrets.json").read() and os.stat(d + "/cfg/secrets.json").st_mode & 0o77 == 0)
        ok("приложение видит то, что действует", sets() == dict(usual, APIURL=fake, APIKey="KEYPAGE77", ImageURL="http://img.example/"), sets())
        ok("чужой сайт ключа не видит", sets(headers=evil)["APIKey"] == "" and not any(k in s.req("GET", "/modules")[2].decode() for k in KEYS), sets(headers=evil))
        n = len(asked); r = [find("a", headers=h)[0] for h in (evil, {"Referer": "http://evil.example/"}, {"User-Agent": "Mozilla/5.0"})]
        ok("чужой сайт искать не может", r == [403] * 3 and len(asked) == n, r)
        ok("своя страница может", find("a", headers={"User-Agent": "Mozilla/5.0", "Referer": "http://127.0.0.1:18096/"})[0] == 200)

        ok("ничего не нашлось", find("нет")[2] == b"[]"); ok("пустой запрос", find(" ")[0] == 400)
        for w, words in (("ключ", "не принял ключ"), ("сбой", "кодом 500"), ("страница", "непонятно")):
            r = find(w); ok("отказ объяснён: " + w, r[0] == 502 and words in json.loads(r[2])["error"], r)
        got = []; t = threading.Thread(target=lambda: got.append(find("долго")[0])); t.start(); time.sleep(1); t0 = time.time(); m = mod(enabled=False); took = time.time() - t0; t.join(5)
        ok("выключается, не дожидаясь TMDB", m["state"] == "off" and took < 2 and got == [503], (m, took, got)); wait.set()
        ok("выключен — приложению ключ из [tmdb] не отдаём", sets()["APIKey"] == "KEYAPP77", sets())
    finally: s.stop()

    # Всё из файла; TMDB не отвечает; прокси на всё не обходится.
    conf("[modules]\ntmdb = yes\n[tmdb]\nkey = KEYFILE77\nurl = 127.0.0.1:1\n[log]\ndebug = yes\n")
    s = C.Srv(binary, 18096, 18296, d, keep=True)
    try:
        r = find("a"); ok("нет связи: сказано, без ключа", r[0] == 502 and "не отвечает" in r[2].decode() and not any(k in r[2].decode() for k in KEYS), r)
    finally: s.stop()
    conf(f"[modules]\ntmdb = yes\n[tmdb]\nkey = KEYFILE77\nurl = {fake}/3\n[log]\ndebug = yes\n")
    s = C.Srv(binary, 18096, 18296, d, keep=True)
    try:
        ok("переадресация", find("переезд")[0] == 200 and asked[-1][0] == "/new"); ok("ключ и адрес из файла", find("a")[0] == 200 and asked[-1][0] == "/3/search/multi" and asked[-1][1]["api_key"] == "KEYFILE77", asked[-1])
    finally: s.stop()
    conf("[modules]\ntmdb = yes\n[tmdb]\nkey = KEYFILE77\nurl = http://9.9.9.9\n[network]\nproxy = socks5://127.0.0.1:1\nproxy_mode = full\n")
    s = C.Srv(binary, 18096, 18296, d, keep=True)
    try: r = find("a"); ok("за прокси в интернет напрямую не ходит", r[0] == 502 and "proxy" in r[2].decode(), r)
    finally: s.stop(); srv.shutdown()
    ok("ключей в журнале нет", "tmdb: TMDB не принял ключ" in logs() and not any(k in logs() for k in KEYS), logs()[-1500:])
    print("НЕ прошло:", bad); sys.exit(bool(bad))


main()

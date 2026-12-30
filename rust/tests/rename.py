#!/usr/bin/env python3
"""Смена имени: выпуск 3.2.0 → переходный → следующий, где по-новому названы файлы и программа.

Запуск на стенде из папки rust, как tests/update.py:
  ~/venv/bin/python tests/rename.py <3.2.0> <номер>=<переходная> <номер>=<следующая> <ключ.pem>
Все три собраны с адресом и ключом поддельной страницы выпусков. Следующая на --version отвечает «TorrBoost <номер>».
"""
import http.server, os, subprocess, sys, threading
old, mid, last, key = sys.argv[1:5]
(V1, mid), (V2, last) = mid.split("=", 1), last.split("=", 1)
sys.argv = [sys.argv[0], old, mid, key]
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import update as T

HASH = T.C.HASH
said = lambda f: subprocess.run([os.path.abspath(f), "--version"], capture_output=True, text=True).stdout.strip()


def go(b, v):
    """Кнопка: проверить, поставить, не ждать."""
    c, d = b.post("check")
    if c != 200: return c, d
    b.post("install", version=v); b.post("now"); return c, b.end()[0]


def main():
    http.server.ThreadingHTTPServer.daemon_threads = True
    for port, h in ((T.SITE, T.Site), (T.C.TRACK_PORT, T.C.Track)): threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", port), h).serve_forever, daemon=True).start()
    T.ok("имена программ те, что нужны", [said(f) for f in (old, mid, last)] == ["TorrServer Boost 3.2.0", f"TorrServer Boost {V1}", f"TorrBoost {V2}"], [said(f) for f in (old, mid, last)])
    page = lambda b: b("GET", "/")[2].decode(errors="replace"); body = lambda f: open(f, "rb").read()
    conf = "password = yes\n[password]\nuser = admin\npassword = taina-7\n"; b = T.Box(conf=conf)
    b.auth = {"Authorization": "Basic " + T.base64.b64encode(b"admin:taina-7").decode()}
    open(b.root + "/t.torrent", "wb").write(T.C.TORRENT); b("POST", "/torrents", {"action": "add", "link": f"http://127.0.0.1:{T.C.TRACK_PORT}/t.torrent", "save_to_db": True}); T.time.sleep(1)
    kept = lambda: HASH in b("POST", "/torrents", {"action": "list"})[2].decode() and b.text() == b.conf and b.s.req("GET", "/update", None, {})[0] == 401
    T.ok("3.2.0 работает, раздача есть, пароль спрашивается", "<title>TorrServer Boost" in page(b) and kept())
    echo = b("GET", "/echo")[2]
    # Через выпуск перескочить нельзя: 3.2.0 новых имён не знает. Важно, что она при этом цела и говорит причину.
    T.release(body(last), v=V2, ours="torrboost"); c, d = go(b, V2); T.ok("3.2.0 сразу на новые имена: отказ, сервер цел", c == 502 and "не указан номер версии" in d["error"] and kept() and b.left() == ["torrserver"], (c, d))
    T.MOVED[0] = True  # репозиторий уже переименован
    T.release(body(mid), v=V1); c, d = go(b, V1); T.ok(f"3.2.0 → {V1} через переименованный репозиторий", c == 200 and d["version"] == V1 and d["state"] == "idle", d)
    T.ok("  раздача, пароль и настройки на месте, процесс тот же", kept() and b.s.p.poll() is None); T.ok("  страница называется TorrBoost", "<title>TorrBoost" in page(b))
    T.ok("  /echo — по-прежнему только номер", all(T.re.fullmatch(rb"\d+\.\d+\.\d+", e) for e in (echo, b("GET", "/echo")[2])), b("GET", "/echo"))
    T.release(body(last), v=V2, ours="torrboost"); c, d = go(b, V2); T.ok(f"{V1} → {V2} с новыми именами файлов и программы", c == 200 and d["version"] == V2 and d["state"] == "idle", d)
    T.ok("  раздача, пароль и настройки на месте", kept() and b.left() == ["torrserver", "torrserver.prev"], b.left()); b.close()
    print("не прошло:", len(T.bad), T.bad or ""); return 1 if T.bad else 0


if __name__ == "__main__": sys.exit(main())

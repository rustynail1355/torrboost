#!/usr/bin/env python3
"""Фильм, который Lampa открывает второй раз, после перезапуска сервера: python3 again.py <сборка>.
Раздачи в списке нет, фильм остался в кэше на диске. Пиров во второй раз нет совсем: видно, что нужно от них."""
import os, sys, tempfile, threading, time, http.server, json
import compare as C, mods as M

b = os.path.abspath(sys.argv[1]); d = tempfile.mkdtemp(); on = True; peer = C.peer
C.peer = lambda port, alive: peer(port, alive) if on else None
threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", C.TRACK_PORT), C.Track).serve_forever, daemon=True).start()
s = C.Srv(b, 18096, 18296, d); M.post(s, "/torrents", {"action": "add", "link": f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent", "save_to_db": False}); M.wait_files(s)
r = s.req("GET", f"/stream?link={C.HASH}&index=1&play"); assert r[2] == C.DATA[:len(r[2])] and len(r[2]) > 1 << 20; time.sleep(3); s.stop()
on = False; s = C.Srv(b, 18096, 18296, d, keep=True)
print("в списке после перезапуска:", len(json.loads(M.post(s, "/torrents", {"action": "list"})[2])))
t = time.time(); M.post(s, "/torrents", {"action": "add", "link": "magnet:?xt=urn:btih:" + C.HASH, "save_to_db": False}); files = None
while not files and time.time() - t < 15: files = json.loads(M.post(s, "/torrents", {"action": "get", "hash": C.HASH})[2]).get("file_stats"); time.sleep(.02)
print("список файлов:", f"{time.time() - t:.2f} с" if files else "не появился за 15 с")
if files:
    r = s.req("GET", f"/stream?link={C.HASH}&index=1&play", headers={"Range": "bytes=0-1048575"}); print(f"первый МБ: {time.time() - t:.2f} с, код {r[0]}, верный: {r[2] == C.DATA[:1 << 20]}")
s.stop()

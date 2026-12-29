#!/usr/bin/env python3
"""Озвучки и субтитры рядом с фильмом — запросами, которые шлёт Lampa: python3 near.py <сборка>.
Обычный просмотр: /audio/<хеш>/<номер>, потом сам файл по ссылке из ответа. Субтитры больше 2 МБ: /subs и ?track=.
Просмотр с перекодированием и audio=1000 проверяет transcode.py, раздел voice. Рядом нужны compare.py и mods.py."""
import base64, hashlib, http.server, json, os, sys, tempfile, threading, time
import compare as C, mods as M

BAD = []
def ok(name, good, more=""):
    print("ок   " if good else "ПЛОХО", name, "" if good else more, flush=True)
    if not good: BAD.append(name)

MB = 1 << 20
def ass(size, mark):
    """Субтитры с оформлением: почти весь размер — знаки в скобках, как у настоящих больших файлов."""
    head = "[Script Info]\r\nScriptType: v4.00+\r\n\r\n[Events]\r\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\n"
    out, n, at = [head], len(head), 0
    while n < size - 400:
        when = f"{at // 3600}:{at // 60 % 60:02}:{at % 60:02}"; s = f"Dialogue: 0,{when}.00,{when}.90,Default,,0,0,0,,{{\\pos({at},1)\\blur3{'\\c&H112233&' * 25}}}{mark} {at}\r\n"
        out.append(s); n += len(s.encode()); at += 1
    b = "".join(out).encode(); return b + b" " * (size - len(b))

def torrent(files):
    C.FILES = [(p, len(b)) for p, b in files]; C.DATA = b"".join(b for _, b in files)
    C.PIECES[:] = [C.DATA[i:i + C.PIECE] for i in range(0, len(C.DATA), C.PIECE)]
    C.INFO.update(name="Аниме", files=[{"length": len(b), "path": p.split("/")} for p, b in files], pieces=b"".join(hashlib.sha1(p).digest() for p in C.PIECES))
    C.IH = hashlib.sha1(C.benc(C.INFO)).digest(); C.HASH = M.H = C.IH.hex()
    C.TORRENT = C.benc({"announce": f"http://127.0.0.1:{C.TRACK_PORT}/announce", "info": C.INFO})

def rss(pid, key="VmRSS"):
    return int(next(l for l in open(f"/proc/{pid}/status") if l.startswith(key)).split()[1]) // 1024

def main():
    b = os.path.abspath(sys.argv[1]); d = tempfile.mkdtemp()
    film, voice = lambda n: os.urandom(MB + n), lambda n: os.urandom(300_000 + n)
    big, huge = ass(8 * MB, "Большие"), ass(16 * MB + 1, "Огромные")
    files = [(f"Show - {n:02}.mkv", film(n)) for n in (1, 2)]
    files += [(f"{s}/Show - {n:02}.mka", voice(n + i)) for i, s in enumerate(("Rus Sound/[AniDUB]", "Rus Sound/Студия Банда")) for n in (1, 2)]
    files += [("Rus Sound/[AniDUB]/Show - 01.ass", ass(5000, "Надписи")), ("Subs/Show - 01.ass", big), ("Subs/Show - 01.full.ass", huge), ("OST/01 Theme.flac", voice(9))]
    torrent(files)
    threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", C.TRACK_PORT), C.Track).serve_forever, daemon=True).start()
    os.makedirs(d + "/cfg"); open(d + "/cfg/torrserver.conf", "w").write("[modules]\npassword = yes\ndiscovery = no\n[password]\nuser = u\npassword = secret-1\n")
    s = C.Srv(b, 18096, 18296, d); plain = s.req; me = {"Authorization": "Basic " + base64.b64encode(b"u:secret-1").decode()}
    s.req = lambda m, p, body=None, headers=None, timeout=60: plain(m, p, body, {**me, **(headers or {})}, timeout)
    M.add(s, "Аниме")
    ids = {f["path"]: f["id"] for f in json.loads(M.post(s, "/torrents", {"action": "get", "hash": C.HASH})[2])["file_stats"]}
    num = lambda p: ids["Аниме/" + p]; data = dict(files)
    lampa = {"Origin": "http://lampa.mx"}  # страница приложения: ответ без разрешения чужим сайтам браузер ей не отдал бы
    ask = lambda p: (lambda r: (r[0], r[1], json.loads(r[2]) if r[0] == 200 and r[2][:1] in b"[{" else r[2]))(plain("GET", p, headers=lampa))
    for n in (1, 2):
        code, head, got = ask(f"/audio/{C.HASH}/{num(f'Show - {n:02}.mkv')}"); got = got if code == 200 else []
        ok(f"серия {n}: озвучки двух студий", [x["title"] for x in got] == [f"AniDUB - Show - {n:02}.mka", f"Студия Банда - Show - {n:02}.mka"], (code, got))
        ok(f"серия {n}: язык, вид и размер", [(x["lang"], x["format"], x["size"]) for x in got] == [("ru", "mka", len(data[f"{p}/Show - {n:02}.mka"])) for p in ("Rus Sound/[AniDUB]", "Rus Sound/Студия Банда")], got)
        ok(f"серия {n}: ответ доступен странице Lampa", head.get("access-control-allow-origin") == "*", head)
        for x in got:
            want = data[next(p for p, i in ids.items() if i == x["index"])[len("Аниме/"):]]
            r = plain("GET", x["url"], headers=lampa); part = plain("GET", x["url"], headers={**lampa, "Range": "bytes=1000-1999"})
            ok(f"серия {n}: файл {x['title'][:12]} по ссылке, целиком и частью", r[0] == 200 and r[2] == want and part[0] == 206 and part[2] == want[1000:2000], (r[0], len(r[2]), part[0]))
    ok("не видео — 400, нет файла — 404", (ask(f"/audio/{C.HASH}/{num('OST/01 Theme.flac')}")[0], ask(f"/audio/{C.HASH}/99")[0]) == (400, 404))
    ok("чужой раздачи без пароля нет", ask(f"/audio/{'a' * 40}/1")[0] == 401)
    code, _, got = ask(f"/subs/{C.HASH}/{num('Show - 01.mkv')}"); got = got if code == 200 else []
    ok("субтитры 8 МБ в списке, больше 16 МБ — нет", [x["name"] for x in got] == ["Show - 01.ass"], got)
    was = rss(s.p.pid)
    if got:
        t = time.time(); r = plain("GET", got[0]["url"] + "&format=vtt", headers=lampa); took = time.time() - t
        v = r[2].decode(); last = v.rstrip().splitlines()[-1]
        ok("субтитры 8 МБ открываются до последней реплики", r[0] == 200 and "Большие 0" in v and last == f"Большие {big.count(b'Dialogue') - 1}", (r[0], last))
        r = plain("GET", got[0]["url"] + "&format=original", headers=lampa); ok("и как есть, с оформлением", r[0] == 200 and r[2] == big, (r[0], len(r[2])))
        print(f"      перевод 8 МБ за {took:.2f} с; память сервера {was} МБ до, наибольшая {rss(s.p.pid, 'VmHWM')} МБ")
    log = open(d + "/out.log", encoding="utf8", errors="replace").read()
    ok("почему нет больших, написано в журнале", any("Show - 01.full.ass" in l and "16" in l for l in log.splitlines()), log[-600:])
    M.post(s, "/modules", {"action": "set", "id": "subtitles", "enabled": False}); ok("модуль выключен — адреса нет", s.req("GET", f"/audio/{C.HASH}/1")[0] == 404)
    s.stop(); print("плохо:", len(BAD), BAD); sys.exit(bool(BAD))
main()

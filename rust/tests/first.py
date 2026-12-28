#!/usr/bin/env python3
"""Каркас против TorrServer: /echo, добавление раздачи и просмотр, те же запросы и те же байты.

Временная часть compare.py: тот проходит все адреса сразу, а каркас знает не все. Когда появятся
/cache, /settings, /stat и база, этот файл удаляется, дальше работает compare.py.
Запуск на стенде: ./iso.sh <этот файл в каталоге стенда> bin/ts-152-stock bin/<сборка>
"""
import base64, hashlib, http.server, importlib.util, json, os, random, socket, sys, tempfile, threading, time, urllib.parse, zlib
sys.path.insert(0, "/t")
import compare as C, mods as M

H, n1 = C.HASH, C.FILES[0][1]
U = f"/stream/film.mkv?link={H}&index=%d&play"


def torrs(h, **f):
    """torrs://: zlib и base62, как в приложениях."""
    b = bytes.fromhex(h)
    for tag, k in enumerate(("title", "poster", "tracker", "category")):
        if k in f: v = f[k].encode(); b += bytes([tag]) + len(v).to_bytes(2, "little") + v
    n = int.from_bytes(zlib.compress(b, 9), "big"); d = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"; o = ""
    while n: n, x = divmod(n, 62); o = d[x] + o
    return o


def apps(s, out):
    """Адреса приложений, которым не нужны ни настройки, ни база. Раздача уже открыта."""
    g = lambda n, p, body="text", m="GET", **h: out.__setitem__(n, M.norm(s, s.req(m, p, headers=h, timeout=90), body))
    up = lambda files, **k: M.brief(s.req("POST", "/torrent/upload", *M.form(files, **k), timeout=60))
    for n, p in (("1", "1"), ("слово", "abc"), ("пусто", ""), ("0", "0")): g("download " + n, "/download/" + p, "sha")
    g("download кусок", "/download/300", "sha", Range="bytes=5-1004"); g("download хвост", "/download/1000000", "sha", Range="bytes=-7"); g("download HEAD", "/download/1", m="HEAD")
    for p in ("/search/?query=x", "/torznab/search/?query=x&index=-1"): g(p, p)
    for n, p in (("m3u, TSC", f"/stream/?link={H}&m3u"), ("m3u, mpv", f"/stream?m3u&link={H}"), ("m3u, имя", f"/stream/%D0%AF%20x?link={H}&m3u&index=3"),
                 ("m3u8", f"/stream/a.M3U8?link={H}&m3u"), ("m3u HEAD", f"/stream/a?link={H}&m3u"), ("playlist", f"/playlist?hash={H}"), ("playlist имя", f"/playlist/film?hash={H}"),
                 ("playlist с 3", f"/playlist?hash={H}&index=3"), ("playlist с 99", f"/playlist?hash={H}&index=99"), ("playlist fromlast", f"/playlist?hash={H}&fromlast"),
                 ("playlist без hash", "/playlist"), ("playlist чужой", f"/playlist?hash={'a' * 40}"), ("playlist не hash", "/playlist?hash=zz"),
                 *((f"общий {q}", "/playlistall/all.m3u" + q) for q in ("", "?category=tv", "?category=uncategorized", "?search=%D1%82%D0%95%D1%81%D1%82", "?search=zzz"))):
        g(n, p, m="HEAD" if "HEAD" in n else "GET")
    g("playlist кусок", f"/playlist?hash={H}", Range="bytes=3-9"); g("playlist https", f"/playlist?hash={H}", **{"X-Forwarded-Proto": "https"})
    e = s.req("GET", f"/playlist?hash={H}")[1].get("etag", ""); g("playlist 304", f"/playlist?hash={H}", **{"If-None-Match": e})
    for n, p, h in (("файл 2", f"{H}/2", {}), ("диапазон", f"{H}/1", {"Range": "bytes=1000-70000"}), ("индекс 99", f"{H}/99", {}), ("индекс слово", f"{H}/x", {}),
                    ("индекс -1", f"{H}/-1", {}), ("индекс -2", f"{H}/-2", {}), ("чужой", "a" * 40 + "/1", {}), ("не hash", "zzz/1", {}), ("без индекса", H, {}), ("лишнее", f"{H}/1/2", {})):
        g("play " + n, "/play/" + p, "sha", **h)
    g("play HEAD", f"/play/{H}/1", "sha", "HEAD"); g("play base32", f"/play/{base64.b32encode(bytes.fromhex(H)).decode()}/2", "sha")
    out["get base32"] = M.brief(s.req("POST", "/torrents", {"action": "get", "hash": base64.b32encode(bytes.fromhex(H)).decode()}))
    t = torrs(H, title="Из ссылки", category="tv", tracker="http://127.0.0.1:1/a")
    for n, l in (("torrs", "torrs://" + t), ("torrs без приставки", t)): g("stream " + n, f"/stream/f?index=2&play&link={urllib.parse.quote(l, safe='')}", "sha")
    out["add torrs"] = M.brief(s.req("POST", "/torrents", {"action": "add", "link": "torrs://" + t}, timeout=60))
    out["add torrs мусор"] = s.req("POST", "/torrents", {"action": "add", "link": "torrs://zzz"})[0]; out["stream torrs мусор"] = s.req("GET", "/stream/x?play&link=torrs%3A%2F%2Fzzz")[0]
    out["save_to_db строкой"] = s.req("POST", "/torrents", {"action": "add", "link": H, "save_to_db": "false"})[0]
    out["upload битый"] = up([("x.torrent", b"x")]); out["upload пусто"] = up([]); out["upload не форма"] = s.req("POST", "/torrent/upload", {"a": 1})[0]
    out["upload"] = up([("t.torrent", C.TORRENT)], save="true", title="Другое", category="tv", poster="", data="d")
    out["upload два, один битый"] = up([("b", b"x"), ("t.torrent", C.TORRENT)]); out["upload дважды"] = up([("a", C.TORRENT), ("b", C.TORRENT)])
    T = lambda **k: s.req("POST", "/torrents", k)
    out["set без хеша"] = T(action="set")[0]; out["set чужой"] = T(action="set", hash="a" * 40, title="x")[0]
    for n, k in (("всё", dict(title="Новое", category="movie", data="d2")), ("без data", dict(title="Ещё", category="")), ("без названия", {})):
        out["set " + n] = [T(action="set", hash=H, **k)[0], M.brief(T(action="get", hash=H))]
    m = f"magnet:?xt=urn:btih:{H}&tr=udp://127.0.0.1:1&dn=X"
    out["magnet с трекером без пути"] = [T(action="add", link=m)[0], s.req("GET", "/stream/x?stat&link=" + urllib.parse.quote(m, safe=""))[0]]


def films():
    """Ещё две раздачи: копии стенда compare.py с другими данными, у каждой свой раздающий."""
    out = []
    for i, size in ((1, 40), (2, 6)):
        c = importlib.util.module_from_spec(importlib.util.find_spec("compare")); c.__loader__.exec_module(c)
        c.FILES = [(f"film {i}.mkv", size * c.PIECE + i)]; c.DATA = random.Random(i).randbytes(c.FILES[0][1])
        c.PIECES = [c.DATA[k:k + c.PIECE] for k in range(0, len(c.DATA), c.PIECE)]
        c.INFO = {"name": c.FILES[0][0], "length": len(c.DATA), "piece length": c.PIECE, "pieces": b"".join(hashlib.sha1(p).digest() for p in c.PIECES)}
        c.IH = hashlib.sha1(c.benc(c.INFO)).digest(); c.HASH = c.IH.hex(); c.TORRENT = c.benc({"info": c.INFO})
        out.append(c)
    return out


def several(binary, port, root):
    """/cache, preload, drop и rem при трёх открытых раздачах, закрытие по простою. Возвращает ответы для сравнения."""
    C.SETS["TorrentDisconnectTimeout"] = 4
    try: s = C.Srv(binary, port, port + 200, root)
    finally: C.SETS["TorrentDisconnectTimeout"] = 3600
    out, (F, G) = {}, films()
    for c in (F, G): threading.Thread(target=c.peer, args=(port + 200, lambda: s.p.poll() is None), daemon=True).start()
    T = lambda **k: s.req("POST", "/torrents", k, timeout=60)
    K = lambda h, **k: s.req("POST", "/cache", {"action": "get", "hash": h, **k})
    names = lambda: sorted(t["title"] for t in json.loads(T(action="list")[2]))
    up = lambda c, t: s.req("POST", "/torrent/upload", *M.form([("t", c.TORRENT)], title=t), timeout=60)[0]
    disk = lambda c: os.path.isdir(f"{root}/cache/{c.HASH}")

    def player(c):
        """Плеер, который начал смотреть и встал на паузу: соединение открыто, данных не берёт."""
        k = socket.create_connection(("127.0.0.1", port)); k.settimeout(60)
        k.sendall(f"GET /stream/a?link={c.HASH}&index=1&play HTTP/1.1\r\nHost: a\r\n\r\n".encode()); return k

    def rest(k, c):
        """Дочитывает фильм и сверяет байты."""
        b = b""
        try:
            while d := k.recv(1 << 20): b += d
        except OSError: pass
        return hashlib.sha1(b.partition(b"\r\n\r\n")[2]).digest() == hashlib.sha1(c.DATA).digest()

    def gone(what, sec=15):
        t = time.time()
        while time.time() - t < sec:
            if what not in names(): return True
            time.sleep(.3)
        return False
    try:
        out["cache без хеша"] = K("")[0]; out["cache чужой"] = K("a" * 40)[0]; out["cache не хеш"] = K("zz")[0]
        out["cache без action"] = s.req("POST", "/cache", {"hash": H})[0]; out["cache мусор"] = s.req("POST", "/cache", "{")[0]
        out["загрузка"] = [up(C, "A"), up(F, "B"), up(G, "C")]; out["три раздачи"] = names()

        # предзагрузка: ответ приходит, когда готово, а пока греется, это видно по get
        seen = []; done = threading.Event()
        def look():
            while not done.is_set():
                x = json.loads(T(action="get", hash=H)[2] or b"{}"); seen.append((x.get("stat"), x.get("stat_string"), x.get("preload_size", 0) > 0)); time.sleep(.01)
        w = threading.Thread(target=look); w.start()
        r = s.req("GET", f"/stream/film.mkv?link={H}&index=1&preload", timeout=90); done.set(); w.join()
        out["preload"] = [r[0], r[2], {k: v for k, v in r[1].items() if k != "date"}]; out["preload виден"] = (2, "Torrent preload", True) in seen
        time.sleep(1.5); x = json.loads(T(action="get", hash=H)[2])
        out["после preload"] = [x["stat"], x["preload_size"], x["preloaded_bytes"] >= x["preload_size"] - C.PIECE]
        c = json.loads(K(H.upper())[2]); p = c["Pieces"]; n = C.FILES[0][1] // C.PIECE
        out["кэш"] = [sorted(c), c["Hash"], c["Capacity"], c["PiecesLength"], c["PiecesCount"], c["Readers"], {q["Length"] for q in p.values()} == {C.PIECE}]
        out["кэш: куски"] = [C.shape(p["0"]), p["0"]["Completed"], all(k == str(q["Id"]) for k, q in p.items()), str(n - 1) in p, "25" in p]
        out["кэш: сумма"] = c["Filled"] == sum(q["Size"] for q in p.values()); out["кэш: раздача"] = [c["Torrent"][k] for k in ("hash", "title", "stat")]
        for n, q in (("preload без номера", ""), ("preload 99", "&index=99"), ("preload слово", "&index=x")): out[n] = s.req("GET", f"/stream/f?link={H}&preload{q}", timeout=90)[0]
        out["preload HEAD"] = s.req("HEAD", f"/stream?preload&index=1&link={G.HASH}", timeout=90)[0]
        r = s.req("GET", f"/stream/f?link={G.HASH}&index=1&preload&stat", timeout=90); out["preload stat"] = [r[0], json.loads(r[2])["hash"]]
        r = s.req("GET", f"/stream/f?link={G.HASH}&index=1&preload&play", timeout=90); out["preload play"] = [r[0], hashlib.sha1(r[2]).digest() == hashlib.sha1(G.DATA).digest()]

        # пока B смотрят, с соседними делают что хотят
        k = player(F); time.sleep(2); c = json.loads(K(F.HASH)[2]); out["кэш: плеер"] = [C.shape(c["Readers"]), len(c["Readers"])]
        out["drop A"] = T(action="drop", hash=H)[0]; time.sleep(1); out["после drop A"] = [names(), disk(C)]
        out["rem C"] = T(action="rem", hash=G.HASH)[0]; time.sleep(1.5); out["после rem C"] = [names(), disk(G)]
        out["rem A после drop"] = T(action="rem", hash=H)[0]; time.sleep(1.5); out["кэш A"] = disk(C); out["кэш B"] = disk(F)
        out["C снова"] = [up(G, "C2"), names()]
        try: out["C читается"] = hashlib.sha1(s.req("GET", f"/play/{G.HASH}/1", timeout=30)[2]).digest() == hashlib.sha1(G.DATA).digest()
        except TimeoutError: out["C читается"] = "зависло"

        # простой 4 секунды: C никто не смотрит, B на паузе
        out["C закрыта сама"] = gone("C2"); time.sleep(6); out["B на паузе"] = names(); out["B досмотрели"] = rest(k, F); k.close()
        for _ in range(10): T(action="get", hash=F.HASH); time.sleep(1)
        out["B: спрашивают"] = names(); out["B закрыта сама"] = gone("B"); out["кэш B после простоя"] = disk(F)
        out["поток закрытой"] = [up(F, "B2"), rest(player(F), F)]
        k = player(F); time.sleep(1); T(action="rem", hash=F.HASH); out["rem под плеером"] = [rest(k, F), gone("B2")]; time.sleep(1.5); out["кэш B стёрт"] = disk(F); k.close()
        T(action="wipe"); out["wipe"] = names()
    finally: s.stop()
    return out


# TorrServer отвечает хуже и не каждый раз: раздачу, которую закрыли или удалили и тут же открыли снова,
# он отдаёт не целиком или зависает на ней. От нас требуется верный ответ.
BETTER = {"поток закрытой": [200, True], "C читается": True}
# Ответ зависит от части, которой ещё нет: расхождение показывается, но не считается.
WAIT = {"playlist fromlast": "модуль «просмотрено»"}


def guard(binary, port, root):
    """Чего TorrServer не умеет: отказы чужим страницам и пределы загрузки. Возвращает число ошибок."""
    s = C.Srv(binary, port, port + 200, root); bad = 0

    def say(name, got, want):
        nonlocal bad
        bad += got != want; print("  ок " if got == want else "РАЗН", "защита:", name, "" if got == want else f"{got} вместо {want}")
    T = lambda a, o, **k: s.req("POST", "/torrents", json.dumps({"action": a, **k}).encode(), {"Origin": o, "Content-Type": "text/plain"} if o else {}, timeout=60)[0]
    E, X = "http://evil.example", "chrome-extension://abc"
    b, h = M.form([("t.torrent", C.TORRENT)]); up = lambda o: s.req("POST", "/torrent/upload", b, dict(h, Origin=o), timeout=60)[0]
    own = f"http://127.0.0.1:{port}"
    try:
        for o in (E, "null", "https://127.0.0.1:%d.evil.example" % port): say(f"загрузка со страницы {o}", up(o), 403)
        say("раздача не появилась", s.req("POST", "/torrents", {"action": "list"})[2], b"[]")
        for o in (X, own): say(f"загрузка от {o}", up(o), 200)
        say("shutdown от расширения", s.req("GET", "/shutdown", headers={"Origin": X})[0], 403)
        for d in ("%0D%0A", "%250D%250A"):  # перевод строки, закодированный один и два раза
            m = f"magnet:?xt=urn:btih:{H}&tr=http://127.0.0.1:1/a{d}X"
            say("перевод строки в трекере " + d, s.req("GET", "/stream/x?stat&link=" + m.replace("&", "%26"))[0], 400)
        m = urllib.parse.quote(f"magnet:?xt=urn:btih:{H}&tr=http://127.0.0.1:{port}/shutdown&tr=udp://127.0.0.1:1&dn=a b", safe="")
        say("свой адрес среди трекеров", [s.req("GET", "/stream/x?stat&link=" + m)[0], s.req("GET", "/echo")[0]], [200, 200])
        for a in ("rem", "wipe", "set"): say(f"{a} с чужой страницы", T(a, E, hash=H), 403)
        for a in ("add", "get", "list"): say(f"{a} с чужой страницы", T(a, E, hash=H, link=H), 200)
        for l in ("file:///etc/hostname", "file:/etc/hostname", "ftp://a/b"): say("ссылка " + l, T("add", "", link=l), 400)
        say("wipe своей", [T("wipe", ""), s.req("POST", "/torrents", {"action": "list"})[2]], [200, b"[]"])
        say("форма больше предела", s.req("POST", "/torrent/upload", b"x" * ((32 << 20) + 1), h, timeout=60)[0], 413)
        say("поля формы больше предела", s.req("POST", "/torrent/upload", *M.form([("t", C.TORRENT)], title="x" * (300 << 10)))[0], 413)
        evil = "http://127.0.0.1:0%d/shutdown" % port; evil += "?" * (32 - len(evil))
        for p in ("/playlist?hash=", "/play/"): s.req("GET", p + urllib.parse.quote(evil, safe=""))
        say("адрес вместо хеша", s.req("POST", "/torrents", {"action": "get", "hash": evil})[0], 404)
        say("перевод строки в ссылке", s.req("GET", "/stream/x?link=" + urllib.parse.quote(f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent HTTP/1.1\r\nHost: a\r\n\r\n", safe=""))[0], 400)
        hold = []
        for _ in range(4):  # формы, которые не досылают
            c = socket.create_connection(("127.0.0.1", port)); hold.append(c)
            c.sendall(f"POST /torrent/upload HTTP/1.1\r\nHost: a\r\nContent-Type: {h['Content-Type']}\r\nContent-Length: 999\r\n\r\nx".encode())
        time.sleep(1); say("пятая загрузка сразу", up(own), 503)
        for c in hold: c.close()
        time.sleep(1); say("места вернулись", up(own), 200)
        say("сервер жив", s.req("GET", "/echo")[0], 200)
    finally: s.stop()
    return bad


def run(binary, port, root):
    s = C.Srv(binary, port, port + 200, root); out = {}

    def rec(name, r, body="shape"):
        st, h, d = r
        h = {k: v for k, v in h.items() if k != "date"}
        if "last-modified" in h: h["last-modified"] = "есть"
        if body == "sha": b = [len(d), hashlib.sha1(d).hexdigest()]
        else:
            h.pop("content-length", None)
            try: b = C.shape(json.loads(d)) if body == "shape" else None
            except ValueError: b = d.decode("utf8", "replace")
        out[name] = [st, h, b]
    T = lambda **k: s.req("POST", "/torrents", k, timeout=90)
    R = lambda i, rng=None, m="GET", **h: s.req(m, U % i, headers={**({"Range": rng} if rng else {}), **h}, timeout=120)
    try:
        rec("echo", s.req("GET", "/echo"), None)
        rec("list пусто", T(action="list")); rec("get чужой", T(action="get", hash="a" * 40)); rec("rem чужой", T(action="rem", hash="b" * 40))
        for n, b in ("без action", {}), ("add без ссылки", {"action": "add"}), ("get без хеша", {"action": "get"}): r = T(**b); out[n] = r[0]
        r = s.req("POST", "/torrents", "{"); out["мусор"] = r[0]
        r = T(Action="add", Link=f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent", title="Тест 100%", лишнее=1); a = json.loads(r[2])
        out["add"] = [r[0], r[1].get("content-type"), a.get("hash"), a.get("title")]
        for _ in range(60):
            g = json.loads(T(action="get", hash=H)[2])
            if g.get("file_stats"): break
            time.sleep(.5)
        out["поля"] = {k: g.get(k) for k in ("hash", "title", "name", "category", "poster", "stat", "stat_string", "torrent_size", "file_stats")}
        rec("начало", R(1, "bytes=0-1048575"), "sha"); rec("хвост", R(1, "bytes=-65536"), "sha")
        rec("середина", R(1, f"bytes={n1 // 2}-{n1 // 2 + 3000000}"), "sha")
        rec("субтитры", R(2), "sha"); rec("файл 3", R(3), "sha"); rec("файл 1", R(1), "sha")
        rec("HEAD", R(1, None, "HEAD"), "sha"); rec("HEAD Range", R(1, "bytes=5-", "HEAD"), "sha")
        rec("416", R(1, f"bytes={n1 + 5}-")); rec("индекс 99", R(99)); rec("нет индекса", s.req("GET", f"/stream/x?link={H}&play"))
        rec("без link", s.req("GET", "/stream/x?play"))
        rec("DLNA", R(1, "bytes=0-9", **{"getContentFeatures.dlna.org": "1"}), "sha")
        tag = out["начало"][1].get("etag", "x")
        rec("If-Range", R(1, "bytes=0-9", **{"If-Range": tag}), "sha"); rec("If-None-Match", R(2, **{"If-None-Match": tag.replace("x", "y")}), "sha")
        rec("304", R(1, **{"If-None-Match": tag})); rec("CORS", R(1, "bytes=0-9", Origin="http://a"), "sha")
        rec("OPTIONS", s.req("OPTIONS", U % 1, headers={"Origin": "http://a", "Access-Control-Request-Method": "GET"}))
        out["байты верны"] = out["файл 1"][2][1] == hashlib.sha1(C.DATA[:n1]).hexdigest()
        apps(s, out)
        rec("нет адреса", s.req("GET", "/no-such-page"))
    finally:
        s.p.terminate()
        try: out["выход по SIGTERM"] = s.p.wait(10)
        except Exception as e: out["выход по SIGTERM"] = repr(e); s.p.kill()
    return out


threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", C.TRACK_PORT), C.Track).serve_forever, daemon=True).start()
root = tempfile.mkdtemp(); a, b = (run(os.path.abspath(x), p, f"{root}/{p}") for x, p in zip(sys.argv[1:3], (18090, 18091))); bad = 0
for x, y, z in zip((a, b), sys.argv[1:3], (18093, 18094)): x.update(several(os.path.abspath(y), z, f"{root}/{z}"))
for k in a:
    ok = a[k] == b.get(k) or k in BETTER and b.get(k) == BETTER[k]; bad += not ok and k not in WAIT
    print("  ок " if ok else f"ЖДЁТ ({WAIT[k]})" if k in WAIT else "РАЗН", k, "" if ok else f"\n   A: {json.dumps(a[k], ensure_ascii=False)[:900]}\n   B: {json.dumps(b.get(k), ensure_ascii=False)[:900]}")
bad += guard(os.path.abspath(sys.argv[2]), 18092, f"{root}/guard")
print("расхождений:", bad); sys.exit(bool(bad))

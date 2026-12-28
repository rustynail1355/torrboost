#!/usr/bin/env python3
"""Сетевая папка /dav: сверка с TorrServer и то, чего в нём нет.

Запуск на стенде: ./iso.sh /t/webdav.py bin/ts-152-stock bin/<сборка>. Код 0 — расхождений нет.
"""
import hashlib, http.client, http.server, json, os, sys, tempfile, threading, time, urllib.parse as U
import xml.etree.ElementTree as X
sys.path.insert(0, "/t")
import compare as C, mods as M

D = "{DAV:}"
# Блокировок у нас нет нарочно: по классу 1 программы видят, что папка только для чтения.
SKIP = {D + "supportedlock", D + "lockdiscovery"}
bad = 0


def ok(name, good, why=""):
    global bad
    bad += not good; print("да " if good else "НЕТ", name, "" if good else str(why)[:1500], flush=True)


def find(s, path, depth="1", body=None, **head):
    h = {} if depth is None else {"Depth": depth}
    return s.req("PROPFIND", path, body, {**h, **head})


def parse(r):
    """{адрес: {свойство: значение}} из ответа 207; ненайденные свойства — в «нет»."""
    out = {}
    for x in X.fromstring(r[2]).iter(D + "response"):
        p = out.setdefault(U.unquote(x.find(D + "href").text), {})
        for ps in x.iter(D + "propstat"):
            found = " 200 " in ps.find(D + "status").text
            for v in ps.find(D + "prop"):
                if v.tag in SKIP: continue
                if found: p[v.tag] = "папка" if v.find(D + "collection") is not None else (v.text or "")
                else: p.setdefault("нет", []).append(v.tag)
        p.get("нет", []).sort()
    return out


def walk(s, start="/dav/"):
    out, todo, seen = {}, [start], set()
    while todo:
        p = todo.pop(); seen.add(p); r = find(s, U.quote(p))
        assert r[0] == 207, (p, r)
        for h, v in parse(r).items():
            out[h] = v
            if h.endswith("/") and h not in seen: todo.append(h)
    return dict(sorted(out.items()))


def plain(tree):
    """Без времени добавления раздачи и метки, которая от него считается."""
    own = lambda h, k: h.strip("/").count("/") >= 2 and k in (D + "getlastmodified", D + "getetag")
    return {h: {k: "есть" if own(h, k) else v for k, v in p.items()} for h, p in tree.items()}


ASK = '<?xml version="1.0"?><a:propfind xmlns:a="DAV:" xmlns:z="urn:z"><a:prop><a:getcontentlength/><a:resourcetype/><z:owner/><a:quota-used-bytes/></a:prop></a:propfind>'


def scenario(s):
    out = {"пусто": plain(walk(s))}
    M.add(s, "Кино & 'сказка'"); tree = walk(s); out["дерево"] = plain(tree)
    files = [h for h in tree if not h.endswith("/")]; big = U.quote(next(h for h in files if "big" in h)); d = U.quote("/dav/other/Кино & 'сказка'")
    for h in files:
        r = s.req("GET", U.quote(h), timeout=120); out["файл " + h] = [r[0], len(r[2]), hashlib.sha1(r[2]).hexdigest(), r[1].get("content-length"), r[1].get("accept-ranges")]
    n = C.FILES[0][1]; tag = s.req("HEAD", big)[1]["etag"]
    for rng in ("bytes=0-0", "bytes=-100", f"bytes={n - 5}-", f"bytes=1000000-3000000", f"bytes={n}-"):
        r = s.req("GET", big, None, {"Range": rng}); out["часть " + rng] = [r[0], hashlib.sha1(r[2]).hexdigest() if r[0] == 206 else "", r[1].get("content-range")]
    r = s.req("HEAD", big); out["HEAD"] = [r[0], r[1].get("content-length"), len(r[2]), "etag" in r[1], "last-modified" in r[1]]
    out["метка та же"] = s.req("GET", big, None, {"If-None-Match": tag})[0]
    out["метка в списке та же"] = tree[U.unquote(big)][D + "getetag"] == tag
    out["GET папки"] = s.req("GET", d + "/")[0]; out["нет такого"] = [s.req("GET", "/dav/nope")[0], find(s, "/dav/other/nope")[0], find(s, "/davno")[0]]
    for q in ("/dav", d, big): out["одна строка " + U.unquote(q)] = plain(parse(find(s, q, "0")))
    out["названные свойства"] = parse(find(s, d, "1", ASK)); out["только имена"] = sorted(parse(find(s, big, "0", '<propfind xmlns="DAV:"><propname/></propfind>')).popitem()[1])
    out["вся глубина"] = plain(parse(find(s, "/dav/", "infinity"))) == out["дерево"] and plain(parse(find(s, "/dav/", None))) == out["дерево"]
    out["негодная глубина и тело"] = [find(s, "/dav/", "2")[0], find(s, "/dav/", "0", "<a")[0]]
    for m, p, h in (("PUT", big, {}), ("PUT", d + "/x", {}), ("DELETE", big, {}), ("MKCOL", d + "/x", {}), ("MOVE", big, {"Destination": d + "/x"}), ("COPY", big, {"Destination": d + "/x"})):
        out[f"{m} {U.unquote(p)} отказ"] = 400 <= s.req(m, p, "1" if m == "PUT" else None, h)[0] < 500
    out["после попыток записи"] = plain(walk(s)) == out["дерево"]
    return out


def torrent(name, files):
    size = sum(n for n, _ in files)
    i = {"name": name, "piece length": C.PIECE, "files": [{"length": n, "path": p} for n, p in files], "pieces": b"a" * 20 * ((size + C.PIECE - 1) // C.PIECE)}
    return C.benc({"info": i})


def cpu(s):
    f = open(f"/proc/{s.p.pid}/stat").read().rsplit(")", 1)[1].split(); return (int(f[11]) + int(f[12])) / os.sysconf("SC_CLK_TCK")


def own(b, root):
    """Чего нет в TorrServer или что у нас иначе."""
    s = C.Srv(b, 18096, 18296, root + "/own", args=("--webdav",)); M.add(s)
    state = lambda: json.loads(M.post(s, "/torrents", {"action": "list"})[2])
    try:
        r = s.req("OPTIONS", "/dav/"); ok("класс 1, записи нет", r[0] == 200 and r[1]["dav"] == "1" and "PUT" not in r[1]["allow"], r)
        ok("код 207 назван", b" 207 Multi-Status" in raw(s, "PROPFIND /dav/ HTTP/1.1\r\nHost: a\r\nDepth: 0\r\n"))
        ok("LOCK — 405", s.req("LOCK", "/dav/")[0] == 405)
        for body in ('<!DOCTYPE a [<!ENTITY x "y">]><propfind xmlns="DAV:"><allprop/></propfind>', "<a>" * 20000, "\xff\xfe"): ok("негодное тело — отказ " + body[:12], find(s, "/dav/", "0", body.encode("latin1"))[0] in (400, 413))
        big = U.quote(next(h for h in walk(s) if "big" in h))
        # доступ: те же проверки, что у остального сервера
        for m in ("PROPFIND", "GET", "HEAD", "OPTIONS"):
            for h in ({"Host": "evil.example"}, {"X-TorrServer-Own": "1"}): ok(f"{m} {h} закрыт", s.req(m, big, None, h)[0] in (403, 421))
        evil = {"Origin": "http://evil.example"}
        r = s.req("OPTIONS", "/dav/", None, evil); ok("чужому сайту PROPFIND браузер не разрешит", "PROPFIND" not in r[1].get("access-control-allow-methods", ""), r)
        ok("чужому сайту писать нельзя", all(s.req(m, big, None, evil)[0] == 403 for m in ("PUT", "DELETE", "MOVE", "MKCOL", "PROPPATCH")))
        r = s.req("GET", big, None, {"Range": "bytes=0-9"}); ok("страница из раздачи без прав", C.GUARD <= set(r[1].items()), r[1])
        # имена от чужих людей
        evilt = torrent("..", [(9, ["..", "..", "etc", "passwd"]), (9, ["a\nb<&>\"'\x01.mkv"]), (9, ["C:\\x\\y.mkv"]), (9, ["ж" * 300 + ".mkv"]), (9, ["dup.mkv"]), (9, ["dup.mkv"]), (9, ["d%2Fe #?.mkv"]), (9, ["\ufffe]]>.srt"])])
        r = s.req("POST", "/torrent/upload", *M.form([("t.torrent", evilt)], title="../..", save="1")); ok("раздача с дурными именами загружена", r[0] == 200, r)
        t = walk(s); seen = [h for h in t if not h.endswith("/") and "Тест" not in h]
        ok("все восемь файлов видны по одному", len(seen) == 8 and all(s.req("HEAD", U.quote(h))[0] == 200 for h in seen), seen)
        ok("наружу не выйти", all(".." not in h.split("/") and len(p.encode()) <= 255 for h in t for p in h.split("/")) and all(s.req("GET", p)[0] == 404 for p in ("/dav/../echo", "/dav/other/../../echo", "/dav/%2e%2e/%2e%2e/etc/passwd", "/dav/other/%2e%2e/other/")), t)
        # большая папка уходит частями, длинные чужие имена свойств не раздувают ответ
        r = s.req("POST", "/torrent/upload", *M.form([("t.torrent", torrent("Б", [(9, [f"{i:05}.mkv"]) for i in range(30000)]))], title="Большая")); h_ = json.loads(r[2]); h_ = (h_[0] if isinstance(h_, list) else h_)["hash"]
        r = find(s, "/dav/other/" + U.quote("Большая/")); ok("30 000 файлов одним ответом, частями", r[0] == 207 and len(parse(r)) == 30001 and r[1].get("transfer-encoding") == "chunked", [r[0], r[1], len(r[2])])
        r = find(s, "/dav/", "infinity"); ok("вся глубина больше предела — отказ, который понимают программы", r[0] == 403 and b"propfind-finite-depth" in r[2], r[:2])
        ok("пространство имён на 60 КБ — отказ", find(s, "/dav/", "0", '<propfind xmlns="DAV:"><prop><a xmlns="' + "x" * 60000 + '"/></prop></propfind>')[0] == 400)
        M.post(s, "/torrents", {"action": "rem", "hash": h_})
        # знаки, которых не понимает Windows, заменены; совпавшие после этого файлы открываются каждый свой
        two = torrent("W", [(9, ["a:b.mkv"]), (10, ["a_b.mkv"]), (11, ["a?b.mkv"]), (12, ["Сериал...", "NUL.srt"])])
        r = s.req("POST", "/torrent/upload", *M.form([("t.torrent", two)], title="Чужой: Завет", save="1")); w = walk(s); w = {h: v[D + "getcontentlength"] for h, v in w.items() if "Чужой_ Завет/" in h and not h.endswith("/")}
        ok("имена для Windows, файлы не потерялись", sorted(w.values(), key=int) == ["9", "10", "11", "12"] and "/dav/other/Чужой_ Завет/Сериал.._/_NUL.srt" in w and all(not set(h) & set(':?*"<>|') for h in walk(s)) and all(s.req("HEAD", U.quote(h))[1]["content-length"] == n for h, n in w.items()), w)
        # закрытую раздачу список не открывает, чтение — открывает
        s.stop(); s = C.Srv(b, 18096, 18296, root + "/own", keep=True, args=("--webdav",))
        t = walk(s); ok("после перезапуска дерево то же, раздачи не открыты", len(t) > 10 and all(x["stat"] == 5 for x in state()), state())
        ok("вся глубина раздач не открывает", len(parse(find(s, "/dav/", "infinity"))) == len(t) and all(x["stat"] == 5 for x in state()))
        r = s.req("GET", big, None, {"Range": "bytes=5000000-5999999"}); ok("чтение открывает", r[0] == 206 and r[2] == C.DATA[5000000:6000000], r[:2])
        # раздача, о которой ещё ничего не известно
        m = "magnet:?xt=urn:btih:" + "ab" * 20 + "&dn=wait"; M.post(s, "/torrents", {"action": "add", "link": m, "title": "Ждёт"}); w = "/dav/other/" + U.quote("Ждёт")
        a = time.time(); r = find(s, "/dav/other/"); ok("соседняя без описания список не держит", r[0] == 207 and time.time() - a < 1)
        st = json.loads(M.post(s, "/settings", {"action": "get"})[2]); show = lambda on: M.post(s, "/settings", {"action": "set", "sets": dict(st, ShowFSActiveTorr=on)})
        show(True); n = walk(s); show(False); ok("ShowFSActiveTorr: без описания не видна, закрытые видны", "/dav/other/Ждёт/" not in n and len(n) == len(t), list(n))
        c = http.client.HTTPConnection("127.0.0.1", s.port, timeout=30); c.request("PROPFIND", w, None, {"Depth": "1"}); time.sleep(.5)
        ok("пока ждём её, остальные отвечают", find(s, "/dav/")[0] == 207); a = time.time()
        r = M.post(s, "/torrents", {"action": "rem", "hash": "ab" * 20}); ok("удалили — ожидание кончилось", c.getresponse().status == 404 and time.time() - a < 3, time.time() - a); c.close()
        # ключ запуска главнее страницы
        r = M.post(s, "/modules", {"action": "set", "id": "webdav", "enabled": False}); ok("ключ --webdav со страницы не выключить", r[0] == 400 and find(s, "/dav/")[0] == 207, r)
        s.stop(); s = C.Srv(b, 18096, 18296, root + "/own", keep=True); put = lambda on: M.post(s, "/modules", {"action": "set", "id": "webdav", "enabled": on})
        ok("без ключа выключен", find(s, "/dav/")[0] == 404); put(True); ok("включился на ходу", find(s, "/dav/")[0] == 207)
        c = http.client.HTTPConnection("127.0.0.1", s.port, timeout=30); c.request("GET", big); q = c.getresponse(); q.read(100000); a = time.time(); r = put(False)
        ok("выключился при идущем чтении", json.loads(r[2])["state"] == "off" and time.time() - a < 5 and find(s, "/dav/")[0] == 404, [r, time.time() - a])
        try: cut = len(q.read()) < C.FILES[0][1] - 100000
        except (OSError, http.client.HTTPException): cut = True
        ok("и чтение оборвалось", cut)
    finally: s.stop()


def raw(s, head):
    import socket
    with socket.create_connection(("127.0.0.1", s.port), timeout=10) as c: c.sendall((head + "Connection: close\r\n\r\n").encode()); return C.recvn(c, 40)


def price(b, root, tag):
    """Цена: список из 300 раздач и чтение файла, который уже в кэше."""
    s = C.Srv(b, 18097, 18297, root + "/p" + tag, args=("--webdav",))
    try:
        M.add(s); big = U.quote(next(h for h in walk(s) if "big" in h)); s.req("GET", big, timeout=120)
        a, t = cpu(s), time.time()
        for _ in range(20): s.req("GET", big, timeout=120)
        out = {"чтение, мс процессора на ГБ": round((cpu(s) - a) * 1000 / (20 * C.FILES[0][1] / 2**30)), "ГБ/с": round(20 * C.FILES[0][1] / 2**30 / (time.time() - t), 1)}
        for i in range(300): s.req("POST", "/torrent/upload", *M.form([("t.torrent", torrent(f"Раздача {i}", [(99, [f"{j}.mkv"]) for j in range(10)]))], save="1"))
        time.sleep(2); a, t = cpu(s), time.time()
        for _ in range(20): r = find(s, "/dav/other/")
        out["список 300 раздач, мс"] = round((time.time() - t) * 50, 1); out["из них процессор"] = round((cpu(s) - a) * 50, 1); out["строк"] = len(parse(r)); return out
    finally: s.stop()


def main():
    a, b = map(os.path.abspath, sys.argv[1:3]); root = tempfile.mkdtemp(); C.SETS["ShowFSActiveTorr"] = False
    threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", C.TRACK_PORT), C.Track).serve_forever, daemon=True).start(); res = []
    for n, x in (("A", a), ("B", b)):
        s = C.Srv(x, 18096, 18296, root + "/" + n, args=("--webdav",))
        try: res.append(scenario(s))
        finally: s.stop()
    for k in res[0]: ok("как у TorrServer: " + k, res[0][k] == res[1][k], f"\n  A: {res[0][k]}\n  B: {res[1][k]}")
    own(b, root)
    if "price" in sys.argv: print("TorrServer", price(a, root, "A")); print("наш       ", price(b, root, "B"))
    print("расхождений и ошибок:", bad); sys.exit(bool(bad))


if __name__ == "__main__": main()

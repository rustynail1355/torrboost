#!/usr/bin/env python3
"""База раздач против TorrServer: что в списке после перезапуска, как открываются раздачи из базы.

В конце — внезапная смерть (SIGKILL) посреди записи, только для проверяемой сборки: подтверждённое
обязано остаться, база — прочитаться без ошибок.
Запуск на стенде: ./iso.sh <этот файл в каталоге стенда> bin/ts-152-stock bin/<сборка>
"""
import hashlib, http.server, json, os, signal, sys, tempfile, threading, time
sys.path.insert(0, "/t")
import compare as C, mods as M

H = C.HASH; LINK = f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent"


def small(n):
    """Маленькая раздача со своим хешем."""
    name = f"раздача {n}.mkv".encode()
    info = b"d6:lengthi%de4:name%d:%s12:piece lengthi16384e6:pieces20:%se" % (1000 + n, len(name), name, hashlib.sha1(b"%d" % n).digest())
    return hashlib.sha1(info).hexdigest(), b"d4:info" + info + b"e"


def run(binary, port, root):
    out, s = {}, C.Srv(binary, port, port + 200, root)
    T = lambda **k: s.req("POST", "/torrents", k, timeout=90)

    def see(name, r):
        out[name] = json.loads(json.dumps([r[0], M.norm(s, r, "text") if r[0] != 200 or not r[2] else body(r[2])]))

    def body(b):
        v = json.loads(b)
        for x in v if isinstance(v, list) else [v]:
            x["timestamp"] = bool(x.get("timestamp"))
            for k in list(x):  # счётчики качалки у двух программ разные
                if k not in ("title", "category", "poster", "data", "timestamp", "name", "hash", "stat", "stat_string", "torrent_size", "file_stats"): del x[k]
            if x.get("stat") in (0, 1, 2, 3): x["stat"] = x["stat_string"] = "открыта"
        return v

    def again(keep=True):
        nonlocal s
        s.stop(); s = C.Srv(binary, port, port + 200, root, keep=keep)

    def ready():
        for _ in range(60):
            if json.loads(T(action="get", hash=H)[2] or b"{}").get("file_stats"): return
            time.sleep(.5)

    up = lambda n, **k: s.req("POST", "/torrent/upload", *M.form([("t", small(n)[1])], **k), timeout=60)
    ids = lambda: sorted(x["hash"] for x in json.loads(T(action="list")[2]))
    try:
        # без сохранения — только до перезапуска или закрытия
        T(action="add", link=LINK, title="Временная"); ready(); T(action="drop", hash=H); out["drop без базы"] = ids()
        T(action="add", link=LINK, title="Временная"); ready(); again(); out["перезапуск без базы"] = ids()
        T(action="add", link=LINK, title="Тест", poster="http://a/p.jpg", category="movie", save_to_db=True); ready(); time.sleep(2)
        see("открыта и в базе", T(action="get", hash=H)); T(action="drop", hash=H); see("закрыта, в базе", T(action="list"))
        again(); see("после перезапуска", T(action="list"))
        see("get из базы", T(action="get", hash=H)); ready(); see("get открыл", T(action="get", hash=H))
        T(action="set", hash=H, title="Новое", category="tv"); see("set открытой", T(action="get", hash=H)); again(); see("set пережил перезапуск", T(action="list"))
        T(action="set", hash=H, title="Закрытой", poster="http://a/x.png", data="своё"); see("set закрытой", T(action="list"))
        T(action="set", hash=H, title="Опять")  # без названия TorrServer показывает пустую строку, а мы — имя раздачи
        for n, p in ("playlist", f"/playlist?hash={H}"), ("общий", "/playlistall/all.m3u"): out[n + " из базы"] = M.norm(s, s.req("GET", p, timeout=90), "text"); again()
        for n, p in ("play", f"/play/{H}/2"), ("stream", f"/stream/x?link={H}&index=2&play"): out[n + " из базы"] = M.norm(s, s.req("GET", p, timeout=90), "sha"); again()
        see("stream stat из базы", s.req("GET", f"/stream/x?link={H}&stat&title=Чужое".replace("Чужое", "%D0%A7"), timeout=90))
        T(action="rem", hash=H); out["rem открытой"] = ids(); again(); out["rem пережил перезапуск"] = ids()
        s.req("GET", f"/stream/x?link=http%3A%2F%2F127.0.0.1%3A{C.TRACK_PORT}%2Ft.torrent&save&title=S", timeout=90); again(); see("stream save", T(action="list"))
        T(action="rem", hash=H); out["rem закрытой"] = ids()
        up(1, save="1", title="Один"); up(2, save=""); up(3); time.sleep(2); again(); see("upload", (200, {}, json.dumps(sorted(json.loads(T(action="list")[2]), key=lambda x: x["hash"])).encode()))
        T(action="wipe"); out["wipe"] = ids(); again(); out["wipe пережил перезапуск"] = ids()
    finally: s.stop()
    return out


def ours(binary, port, root):
    """Чего в TorrServer нет или что сравнивать нечем. Возвращает число ошибок."""
    bad, s = 0, C.Srv(binary, port, port + 200, root)

    def say(name, got, want=True):
        nonlocal bad
        bad += got != want; print("  ок " if got == want else "РАЗН", "база:", name, "" if got == want else f"{got} вместо {want}")
    T = lambda **k: s.req("POST", "/torrents", k, timeout=90)
    up = lambda n: s.req("POST", "/torrent/upload", *M.form([("t", small(n)[1])], save="1", title=f"№{n}"), timeout=20)
    ids = lambda: {x["hash"] for x in json.loads(T(action="list")[2])}
    base = f"{root}/cfg/torrents"
    again = lambda *a: C.Srv(binary, port, port + 200, root, keep=True, args=a)
    log = lambda: open(root + "/out.log", encoding="utf8").read()
    # внезапная смерть в случайном месте записи
    sure, n = set(), 0
    for turn in range(12):
        stop = threading.Timer(.15 + turn * .037, lambda: s.p.send_signal(signal.SIGKILL)); stop.start()
        try:
            while True:
                n += 1; h = small(n)[0]
                if up(n)[0] == 200: sure.add(h)
                if n % 5 == 0:
                    gone = small(n - 2)[0]; sure.discard(gone); T(action="rem", hash=gone)
        except Exception: pass
        s.p.wait(); s = again()
        if not sure <= ids(): break
    say(f"SIGKILL посреди записи, 12 раз, раздач {len(sure)}", sure <= ids()); say("ошибок чтения базы нет", "ОШИБКА" in log(), False)
    say("временных файлов нет", [f for f in os.listdir(base) if f.endswith(".tmp")], [])
    # чужая страница не меняет записанное: закрыть и добавить заново с другим названием
    x = min(sure); T(action="drop", hash=x); was = json.loads(T(action="get", hash=x)[2]); T(action="drop", hash=x)
    s.req("POST", "/torrents", json.dumps({"action": "add", "link": x, "title": "чужое", "poster": "http://evil/", "data": "d", "save_to_db": True}).encode(), {"Origin": "http://evil.example", "Content-Type": "text/plain"})
    now = json.loads(T(action="get", hash=x)[2]); say("чужая страница не меняет записанное", [now[k] for k in ("title", "poster", "data")], [was[k] for k in ("title", "poster", "data")])
    # испорченная карточка и испорченное описание
    a, b, *_ = sorted(sure); all = ids(); s.stop()
    open(f"{base}/{a}.json", "w").write('{"title":'); open(f"{base}/{b}.torrent", "wb").write(b"d4:info")
    s = again(); say("испорченная карточка отнимает одну раздачу", ids() == all - {a}); say("и названа в журнале", f"{a}.json" in log())
    r = json.loads(T(action="get", hash=b)[2]); say("испорченное описание не прячет раздачу", (r["stat"], r["title"][0]), (5, "№"))
    T(action="rem", hash=a); say("испорченная удаляется", os.path.exists(f"{base}/{a}.json"), False)
    s.stop(); s = again("--rdb"); was = ids()
    T(action="rem", hash=b); T(action="wipe"); up(100000); s.stop(); s = again(); say("только для чтения", ids() == was)
    # отметки «просмотрено»
    T(action="add", link=LINK, save_to_db=True); time.sleep(1); s.req("GET", f"/stream/x?link={H}&index=2&play", timeout=90)
    s.p.send_signal(signal.SIGKILL); s.p.wait(); s = again()
    say("отметка пережила SIGKILL", {h: {f: t for f, (t, _) in m.items()} for h, m in json.load(open(f"{root}/cfg/viewed.json"))["marks"].items()}, {H: {"2": 0.0}})
    p = lambda q: s.req("GET", f"/playlist?hash={H}{q}", timeout=90)[2]; say("fromlast", p("&fromlast") == p("&index=2") != p(""))
    s.stop(); return bad


threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", C.TRACK_PORT), C.Track).serve_forever, daemon=True).start()
root = tempfile.mkdtemp(); a, b = (run(os.path.abspath(x), p, f"{root}/{p}") for x, p in zip(sys.argv[1:3], (18090, 18091))); bad = 0
for k in a:
    ok = a[k] == b.get(k); bad += not ok
    print("  ок " if ok else "РАЗН", k, "" if ok else f"\n   A: {json.dumps(a[k], ensure_ascii=False)[:1200]}\n   B: {json.dumps(b.get(k), ensure_ascii=False)[:1200]}")
bad += ours(os.path.abspath(sys.argv[2]), 18092, f"{root}/ours")
print("расхождений:", bad); sys.exit(bool(bad))

#!/usr/bin/env python3
"""Бот Telegram: те же сообщения и кнопки, что у TorrServer, и то, чего у TorrServer нет.

Telegram поддельный, ключ выдуман. Запуск на стенде: ./iso.sh /t/telegram.py bin/ts-152-stock <сборка>
"""
import hashlib, http.server, json, os, re, sys, tempfile, threading, time, urllib.parse as U, zlib
sys.path.insert(0, "/t")
import compare as C, mods as M, tg4 as G

H, ME, OTHER, TOKEN = G.H, G.ME, G.OTHER, G.TOKEN
LINK = f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent"
TG = {"HostTG": f"http://127.0.0.1:{G.TG}", "HostWeb": "tv.example.com:8090", "WhiteIds": [ME]}
bad = 0
# Подставной Telegram ставит date = 1, а сообщение из прошлого бот считает опоздавшим.
undated = G.Bot.text
G.Bot.text = lambda self, t, **k: undated(self, t, **{"date": int(time.time()), **k})


def ok(name, good, why=""):
    global bad
    bad += not good; print("да " if good else "НЕТ", name, "" if good else f"\n    {why}", flush=True)


# Одинаковое у обеих программ: слова, кнопки и ссылки. Пустые ответы на нажатие и удаления не сравниваются.
SAME = ["/start | пусто", "/list | пусто", "/clear | пусто", "/stats | пусто", "/db | пусто", "/hash | пусто", "/export | пусто", "/categories | пусто", "/status | пусто", "/snake", "\ffstatusrefresh|" + "a" * 40, "\ffstatusstop|" + "a" * 40, "/lang", "/lang xx", "просто текст",
        "добавить", "/list", "/list compact", "/db", "/hash", "/hash 1", "/hash 9", "/categories", "/server", "/link", "/link 1", "/link 1 2", "/play " + H, "/m3u", "/m3u 1", "/m3u 1 fromlast",
        "/m3uall", "/speedtest", "/speedtest 5", "/speedtest 999", "/set", "/set 1 Новое <b>", "/list | ещё", "/viewed", "/viewed 1", "/viewed set 1", "/viewed set 1 2", "/viewed 1 | ещё", "/viewed rem 1 2",
        "/viewed 1 | после", "/preload", "/preload 1 x", "/import", "/import мусор", "/rutor", "/rutor abc", "/torznab abc", "/remove", "/remove " + "a" * 40, "/clear", "/shutdown", "/settings", "\ffset|page|1a", "\ffset|page|1b", "\ffset|page|2", "\ffset|page|2a", "\ffset|page|2b", "\ffset|page|2c", "\ffset|нет", "/preset", "/preset zzz", "/ffp", "/ffp 9 1", "/queue", "/lang en", "/list | en", "/lang ru",
        "\ffm3u|" + H, "\ffhash|0", "\ffhashrefresh|0", "\ffdb|0", "\ffexport|0", "\ffrefresh|0|0", "\fнет", "\ffclear|0", "\ffshutdown|0"]


def shape(calls):
    out = []
    for m, p in calls:
        if m in ("deleteMessage", "setMyCommands") or m == "answerCallbackQuery" and not p.get("text"): continue
        text = p.get("text") or p.get("caption") or ""
        if text.startswith("⏳"): continue  # промежуточные надписи свои
        # Намеренные отличия: размер виден и у открытой раздачи, в «добавлен» название вместо ссылки, справка без повтора.
        text = text.replace(LINK, "Lite Test").replace("&amp;", "&").replace("/stats, /stat — /stats - Сводная статистика, ", "/stats - Сводная статистика\n  • ")
        if m != "answerCallbackQuery" and "<code>" + H in text and "БД" not in text: text = text.replace(" <i>52 MiB</i>", "")
        keys = [[(b["text"], U.unquote(b.get("url", "")), re.sub(r"\|1\|[0-9a-f]{16}$", "|1", b.get("callback_data", ""))) for b in row] for row in (p.get("reply_markup") or {}).get("inline_keyboard", [])]
        text = re.sub(r"TorrServer [\w.+-]+$", "TorrServer ВЕРСИЯ", U.unquote(text)).strip()
        out.append([m, text, keys])
    return out


def step(bot, name):
    t = name.split(" | ")[0]
    if t == "добавить": return bot.text(LINK, quiet=2)
    return bot.press(t) if t[0] == "\f" else bot.text(t)


def start(binary, d, conf="", **cfg):
    os.makedirs(d + "/cfg", exist_ok=True); json.dump({**TG, **cfg}, open(d + "/cfg/tg.cfg", "w"))
    if conf: open(d + "/cfg/torrserver.conf", "w").write(conf)


def wait(good, sec=20):
    end = time.time() + sec
    while time.time() < end:
        if good(): return True
        time.sleep(.1)
    return False


def same(a, b, root):
    got = []
    for name, binary, args in (("A", a, ("-T", TOKEN)), ("B", b, ("-T", TOKEN))):
        d = f"{root}/{name}"; start(binary, d)
        bot = G.Bot(); s = C.Srv(binary, 18096, 18296, d, args=args)
        try: wait(lambda: bot.polls); got.append([shape(step(bot, n)) for n in SAME]); name == "B" and ok("ключа из -T нет ни на странице, ни в журнале", TOKEN.encode() not in b"".join(s.req("GET", p)[2] for p in ("/conf", "/modules", "/state")) + open(d + "/out.log", "rb").read())
        finally: s.stop(); bot.srv.shutdown(); bot.srv.server_close()
    for n, x, y in zip(SAME, *got):
        ok("как TorrServer: " + repr(n)[:40], x == y, f"A: {json.dumps(x, ensure_ascii=False)[:900]}\n    B: {json.dumps(y, ensure_ascii=False)[:900]}")


def ours(b, root):
    d = root + "/own"; conf = f"[modules]\ntelegram = yes\n[telegram]\ntoken = {TOKEN}\n"
    start(b, d, conf, WhiteIds=[]); bot = G.Bot(); s = C.Srv(b, 18096, 18296, d)
    cfg = lambda **k: json.dump({**TG, **k}, open(d + "/cfg/tg.cfg", "w"))
    info = lambda: next(m for m in json.loads(s.req("GET", "/modules")[2])["modules"] if m["id"] == "telegram")
    put = lambda **k: json.loads(s.req("POST", "/modules", dict(action="set", id="telegram", **k))[2])
    ids = lambda: [x["hash"] for x in json.loads(s.req("POST", "/torrents", {"action": "list"})[2])]
    words = lambda calls: " ".join(str(p.get("text") or "") for _, p in calls)
    try:
        wait(lambda: bot.polls)
        ok("список пуст: на /list молчит", not bot.text("/list") and not bot.press("\ffclear|1", answer=False) and not bot.text(LINK))
        r = bot.text("/id"); ok("список пуст: на /id говорит номер", len(r) == 1 and str(ME) in words(r) and "WhiteIds" in words(r), r)
        cfg(); ok("вписали номер — слушается без перезапуска", "Нет торрентов" in words(bot.text("/list")))
        ok("чужому молчит", not bot.text("/id", who=OTHER) and not bot.text(LINK, who=OTHER) and not bot.press("\ffshutdown|1", who=OTHER, answer=False) and ids() == [] and s.p.poll() is None)

        r = bot.text(LINK, quiet=2); ok("добавил и записал в базу", ids() == [H] and "Торрент добавлен" in words(r), r)
        s.req("POST", "/torrents", {"action": "set", "hash": H, "title": "Имя", "poster": "http://a/p.jpg", "category": "movie"})
        bot.text("/set 1 Другое"); x = json.loads(s.req("POST", "/torrents", {"action": "list"})[2])[0]
        ok("/set не стирает постер и категорию", (x["title"], x["poster"], x["category"]) == ("Другое", "http://a/p.jpg", "movie"), x)
        r = bot.press("\ffiles|" + H, quiet=1); keys = [k for _, p in r for row in (p.get("reply_markup") or {}).get("inline_keyboard", []) for k in row]
        url = next((k["url"] for k in keys if "url" in k), ""); ok("файлы: ссылка закодирована", url.startswith("http://tv.example.com:8090/stream/") and " " not in url and url.isascii(), keys)
        path = U.urlsplit(url); code = s.req("GET", path.path + "?" + path.query, None, {"Range": "bytes=0-9"}, timeout=60); ok("по ссылке открывается файл", code[0] == 206, code[0])
        r = bot.press("\fflink|" + H); data = [k["callback_data"] for _, p in r for row in (p.get("reply_markup") or {}).get("inline_keyboard", []) for k in row]
        ok("«Ссылка» спрашивает, какой файл", "\fflink|" + H + "|2" in data, data); r = bot.press("\fflink|" + H + "|2"); ok("и даёт её", f"/play/{H}/2" in words(r), r)
        ok("номер за концом списка", "номер файла" in words(bot.text("/link 1 99")) and "номер файла" in words(bot.text("/preload 1 99", quiet=1)))
        ok("предзагрузка", "Предзагрузка запущена" in words(bot.text("/preload 1 2", quiet=3)))
        ok("/stat и /cache", "pieces:" in words(bot.text("/stat")) and "Ёмкость" in words(bot.text("/cache 1")))
        heat = lambda n: M.post(s, "/settings", {"action": "set", "sets": dict(C.SETS, TorrentsSavePath=d + "/cache", PeersListenPort=18296, **n)})
        heat({"PreloadCache": 0}); time.sleep(1); r = bot.text("/preload 1 1", quiet=3); off = words(r)
        heat({"PreloadCache": 50, "DownloadRateLimit": 100}); time.sleep(1); one, two = words(bot.text("/preload 1 1", quiet=3)), words(bot.text("/preload 1 3", quiet=3))
        ok("предзагрузка: честно о выключенной и о занятой", "выключена" in off and "запущена" in one and "уже греется" in two, [off, one, two]); heat({})
        live = [bot.mid + 1]; r = bot.text("/status 1"); edits = lambda c, n=1: [p for m, p in c if m == "editMessageText" and (n is None or p["message_id"] == mid)]
        works = lambda c: re.search("Torrent (working|preload)", words(c) if isinstance(c, list) else c)
        ok("/status 1", len(r) == 1 and works(r) and "Кэш:" in words(r) and [b.split("|")[0] for b in G.buttons(r)] == ["\ffstatusrefresh", "\ffstatusstop"], r)
        ok("/status — все раздачи", works(bot.text("/status")) and works(bot.press("\ffstatusall|0")) and works(bot.press("\ffstatus|" + H))); live.append(bot.mid)
        r = bot.text("/snake 1 10 2"); mid = bot.mid; cells = sum(words(r).split("<code>")[0].split("🟩кэш")[0].count(c) for c in "🟩🟦🔵⬜"); ok("/snake 1 10 2 — двадцать клеток", cells == 20 and "🟩" in words(r).split("🟩кэш")[0], r)
        # Плеер стоит в другом месте — змейка меняется сама.
        import socket
        c = socket.create_connection(("127.0.0.1", 18096)); c.sendall(f"GET /stream?link={H}&index=1&play HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=9000000-\r\n\r\n".encode()); c.recv(1000)
        ok("змейка обновляется сама", wait(lambda: any(p.get("message_id") == mid and "🔵" in p["text"].split("🟩кэш")[0] for m, p in list(bot.calls) if m == "editMessageText"), 12), bot.calls)
        press = lambda data, mid=mid: bot.send(1, answer=True, callback_query={"id": "1", "from": {"id": ME, "first_name": "И"}, "chat_instance": "1", "data": data, "message": {"message_id": mid, "date": 1, "chat": {"id": ME, "type": "private"}, "text": "x"}})
        r = press(f"\ffsnakestop|{H}|10|2"); c.close(); last = edits(r)[-1:]; ok("«Стоп»", last and "остановлено" in last[0]["text"] and len(list(G.buttons([("", last[0])]))) == 1, r)
        for i in live: press("\ffstatusstop|" + H, i)  # иначе их правки попадут в ответы на следующие сообщения
        bot.calls = []; time.sleep(5); ok("после «Стоп» не меняется", not edits(list(bot.calls)), bot.calls)
        # Telegram держит правку дольше, чем «Стоп» готов ждать: после неё сообщение не оживает.
        bot.text("/status 1"); mid, real, held = bot.mid, bot.handle, []
        def slow(method, p):
            if method == "editMessageText" and p["message_id"] == mid and not held: held.append(1); time.sleep(5)
            return real(method, p)
        bot.handle = slow; wait(lambda: held, 10); press("\ffstatusstop|" + H, mid); time.sleep(3); bot.calls = []; time.sleep(7); bot.handle = real; ok("«Стоп» во время долгой правки", held and not edits(list(bot.calls)), bot.calls)
        reply = {"message_id": 5, "date": 1, "chat": {"id": ME, "type": "private"}, "text": "x", "reply_markup": {"inline_keyboard": [[{"text": "a", "callback_data": "\ffiles|" + H}]]}}
        ok("ответ на сообщение раздачи", f"/play/{H}/1" in words(bot.text("/link", reply_to_message=reply)))
        bot.text("/set 1 обезьяна", reply_to_message=reply); ok("номер в ответе — часть названия", json.loads(s.req("POST", "/torrents", {"action": "list"})[2])[0]["title"] == "1 обезьяна")
        s.req("POST", "/viewed", {"action": "rem", "hash": H, "file_index": -1})
        evil = "/set 1 \",\"action\":\"wipe\",\"x\":\"\\"; bot.text(evil); ok("кавычки в названии остаются названием", ids() == [H] and json.loads(s.req("POST", "/torrents", {"action": "list"})[2])[0]["title"] == evil[7:])
        r = bot.text("/remove 1", date=int(time.time()) - 600); ok("опоздавший /remove 1 спрашивает", ids() == [H] and list(G.buttons(r)) == ["\fdelete|" + H], r)
        ok("от имени группы не слушается", not bot.text("/list", sender_chat={"id": -100, "type": "supergroup"}))
        bot.press("\ffdrop|" + H); ok("закрыл, но не удалил", ids() == [H]); bot.press("\fdelete|" + H); ok("удалил", ids() == [])
        doc = lambda n: bot.text("", document={"file_id": "F", "file_unique_id": "f", "file_name": n}, quiet=1); r = doc("имя.torrent")
        ok("файл .torrent скачан и отдан серверу", "Торрент добавлен" in words(r) and ids() == [H], r)
        s.req("POST", "/torrents", {"action": "set", "hash": H, "title": "Своё", "poster": "http://a/p.jpg", "category": "movie"}); doc(".TORRENT"); x = json.loads(s.req("POST", "/torrents", {"action": "list"})[2]); ok("тот же файл ещё раз не стирает название и постер", [(t["title"], t["poster"], t["category"]) for t in x] == [("Своё", "http://a/p.jpg", "movie")], x)
        bot.press("\fdelete|" + H); good = C.TORRENT; C.TORRENT = b"<html>404</html>"; r = doc("a.torrent"); C.TORRENT = good; ok("не .torrent внутри — отказ словами", ids() == [] and "Ошибка" in words(r) or "❌" in words(r), r)
        ok("прочие файлы не трогает", not doc("a.txt"))
        t = time.time(); r = bot.text(f"/import magnet:?xt=urn:btih:{'c' * 40}&dn=x torrs://мусор", quiet=.5); ok("отвечает и во время долгого /import", "пуста" in words(bot.text("/db")) and time.time() - t < 15)

        group = lambda t: bot.send(message={"message_id": 1, "date": 1, "from": {"id": ME, "first_name": "И"}, "chat": {"id": -100, "type": "supergroup"}, "text": t})
        ok("в группе: чужой бот и разговоры", not group("/list@other_bot") and not group("привет")); r = group("/echo@Proverka_Bot"); ok("в группе: своему", len(r) == 1 and int(r[0][1]["chat_id"]) == -100, r)

        # Выключение посреди ожидания раздачи без пиров и обновления её состояния.
        s.req("POST", "/torrents", {"action": "add", "link": "magnet:?xt=urn:btih:" + "d" * 40}); r = bot.text("/status " + "d" * 40); ok("состояние раздачи без описания видно сразу", "getting info" in words(r), r)
        t = time.time(); r = put(enabled=False); ok("выключается быстро", r["state"] == "off" and time.time() - t < 3, [r, time.time() - t])
        bot.fail = 502; put(enabled=True); ok("нет связи — работает, причина видна", wait(lambda: "нет связи" in info()["error"]) and info()["state"] == "running", info())
        bot.fail = None; ok("связь появилась", wait(lambda: not info()["error"]) and "пуста" in words(bot.text("/db")), info())
        bot.fail = 401; put(enabled=False); put(enabled=True); ok("негодный ключ", wait(lambda: "не принял" in info()["error"]), info()); bot.fail = None
        put(enabled=False); fd = lambda: len(os.listdir(f"/proc/{s.p.pid}/fd")); time.sleep(1); was = fd()
        for _ in range(5): put(enabled=True); time.sleep(.3); put(enabled=False)
        time.sleep(1); ok("соединения не копятся", fd() <= was + 1, [was, fd()])
        ok("ключа нет ни на странице, ни в настройках", TOKEN.encode() not in s.req("GET", "/modules")[2] + s.req("GET", "/conf")[2] + s.req("GET", "/state")[2] + s.req("POST", "/settings", {"action": "get"})[2])

        cfg(Socks5="http://user:" + "SEKRET" + "@h:1"); r = put(enabled=True); ok("негодный прокси — отказ без пароля", r["state"] == "failed" and "Socks5" in r["error"] and "SEKRET" not in json.dumps(r), r)
        cfg(Socks5="127.0.0.1:1"); n = bot.polls; put(enabled=False); put(enabled=True); time.sleep(2); ok("прокси не отвечает — напрямую не идём", bot.polls == n and info()["error"], info())
        cfg(); put(enabled=False); put(enabled=True); wait(lambda: not info()["error"])
        ok("старое «Да» не действует", "устарел" in words(bot.press("\ffshutdown|1")) + words(bot.press("\ffclear|1|" + "0" * 16)) and s.p.poll() is None)
        s.req("POST", "/torrents", {"action": "add", "link": LINK, "save_to_db": True}); time.sleep(2); yes = next(G.buttons(bot.text("/clear")))
        bot.press(yes); gone = ids(); s.req("POST", "/torrents", {"action": "add", "link": LINK, "save_to_db": True}); time.sleep(2); r = bot.press(yes); ok("«Да» стирает один раз", gone == [] and ids() == [H] and "устарел" in words(r), [gone, r])
        yes = next(G.buttons(bot.text("/shutdown"))); n = bot.uid + 1; calls = bot.press(yes, quiet=1); ok("остановил сервер", wait(lambda: s.p.poll() is not None), calls)
        ok("нажатие подтверждено: после запуска не повторится", not [u for u in bot.up if u["update_id"] <= n], bot.up)
        s = C.Srv(b, 18096, 18296, d, keep=True); time.sleep(2); bot.press(yes); time.sleep(3); ok("и повтор того же нажатия после запуска не выключает", s.p.poll() is None); s.stop()
        s = C.Srv(b, 18096, 18296, d, keep=True, args=("--rdb",)); n = bot.polls; wait(lambda: bot.polls > n)
        x = "http://127.0.0.1:%d/t.torrent" % C.TRACK_PORT; bot.text("/remove 1"); r = bot.text(x, quiet=2); ok("только для чтения: раздача уже в базе — без ложной тревоги", "Торрент добавлен" in words(r) and "не записана" not in words(r), r)
        bot.text("", document={"file_id": "F", "file_unique_id": "f", "file_name": "a.torrent"}, quiet=1); ok("только для чтения: файл .torrent — отказ", "только чтение" in words(list(bot.calls)), bot.calls)
        ok("только для чтения — так и говорит", all("только чтение" in words(bot.text(t)) for t in ("/clear", "/remove " + "a" * 40)))
    finally: s.stop(); bot.srv.shutdown(); bot.srv.server_close()
    log = open(d + "/out.log", encoding="utf8", errors="replace").read(); ok("ключа нет в журнале", TOKEN not in log and "PROVERKA" not in log and "SEKRET" not in log and "panic" not in log, log[-1500:])


JACKETT, KEY, asked = 18211, "KLYUCH-JACKETT", []


class Jackett(http.server.BaseHTTPRequestHandler):
    """На запрос «N штук» отдаёт N раздач; первая без magnet, со ссылкой, в которой ключ."""
    def do_GET(self):
        q = dict(U.parse_qsl(U.urlsplit(self.path).query)); asked.append(q.get("q")); n = int(re.match(r"\d*", q.get("q", ""))[0] or 0)
        if "долго" in q.get("q", ""): time.sleep(20)
        item = lambda i: f"<item><title>&lt;b&gt; {i} {q['q'].replace('&', '&amp;')}</title><size>{i << 30}</size>" + (
            f"<link>{LINK.replace('t.torrent', 'no.torrent') if 'битая' in q['q'] else LINK}?jackett_apikey={KEY}</link>" if i == 1 or "ссылки" in q["q"] else f'<torznab:attr name="magneturl" value="magnet:?xt=urn:btih:{i:040x}&amp;dn=x"/>') + '<torznab:attr name="seeders" value="7"/></item>'
        b = ('<rss xmlns:torznab="x"><channel>' + "".join(map(item, range(1, n + 1))) + "</channel></rss>").encode()
        self.send_response(200); self.send_header("Content-Length", str(len(b))); self.end_headers()
        try: self.wfile.write(b)
        except OSError: pass
    def log_message(self, *a): pass


def search(b, root):
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", JACKETT), Jackett); srv.daemon_threads = True; threading.Thread(target=srv.serve_forever, daemon=True).start()
    d = root + "/search"; start(b, d, f"[modules]\ntelegram = yes\nsearch_torznab = yes\n[telegram]\ntoken = {TOKEN}\n[search_torznab]\nurl = http://127.0.0.1:{JACKETT}\nkey = {KEY}\n")
    bot = G.Bot(); s = C.Srv(b, 18096, 18296, d); seen = []
    def keep(calls): seen.extend(calls); return calls
    texts = lambda calls: [str(p.get("text") or "") for _, p in calls]; data = lambda calls: list(G.buttons(calls))
    ids = lambda: [x["hash"] for x in json.loads(s.req("POST", "/torrents", {"action": "list"})[2])]
    def line(q, who=ME, quiet=1.5):
        r = keep(bot.send(quiet, inline_query={"id": "7", "from": {"id": who, "is_bot": False, "first_name": "И"}, "query": q, "offset": ""}))
        return [p for m, p in r if m == "answerInlineQuery"]
    said = lambda r: [x["input_message_content"]["message_text"] for x in r["results"]]
    try:
        wait(lambda: bot.polls)
        r = keep(bot.text("/search 12 штук & 50%", quiet=1.5)); ok("поиск: запрос дошёл целиком", asked == ["12 штук & 50%"], asked)
        ok("поиск: десять раздач и «Ещё»", len(data(r)) == 11 and "1. <b>&lt;b&gt; 1 12 штук &amp; 50%</b> (1.0 GB) S:7" in " ".join(texts(r)).replace("GiB", "GB") and "10 из 12" in texts(r)[-1], r)
        more = data(r)[-1]; first = data(r)[0]; r = keep(bot.press(more, quiet=1)); ok("«Ещё» — остальные две", len(data(r)) == 2 and "12. <b>" in " ".join(texts(r)), r)
        keep(bot.text("/torznab 3 другое", quiet=1)); r = keep(bot.press(first, quiet=3)); ok("кнопка прежнего поиска добавляет своё", ids() == [H] and "Торрент добавлен" in " ".join(texts(r)), [ids(), r])
        ok("чужая и старая кнопка", all("устарел" in " ".join(texts(keep(bot.press(x)))) for x in ("\ffadd|0", "\ffadd|99|" + first.split("|")[2], "\ffmore|x|1", "\ffmore|99|" + first.split("|")[2])))
        ok("ничего нет", "«0 &lt;i&gt;» ничего не найдено (RuTor+Torznab)" in " ".join(texts(keep(bot.text("/search 0 <i>", quiet=1)))))
        ok("номер сервера — не слово запроса", keep(bot.text("/torznab 1 тест 1", quiet=1)) and asked[-1] == "1 тест", asked[-1])
        ok("без слов и с выключенным", "Использование: /search" in " ".join(texts(bot.text("/search"))) and "RuTor отключён" in " ".join(texts(bot.text("/rutor abc"))))

        r = line("list"); ok("строка ввода: свои раздачи", len(r) == 1 and said(r[0]) == [f"http://tv.example.com:8090/play/{H}/1"] and r[0]["is_personal"], r)
        r = line("25 штук"); ok("строка ввода: до двадцати, только magnet", len(r) == 1 and len(said(r[0])) == 20 and all(t.startswith("magnet:?xt=") for t in said(r[0])), r)
        r = line("3 ссылки"); ok("строка ввода: ссылку с ключом не даёт", len(r) == 1 and said(r[0]) == ["/search 3 ссылки"], r)
        # Jackett больше не отдаёт файл: в чат уходит отказ, а не адрес с ключом.
        r = keep(bot.text("/search 1 битая", quiet=1)); r = keep(bot.press(data(r)[0], quiet=2)); ok("битая ссылка Jackett", "Ошибка" in " ".join(texts(r)) and KEY not in json.dumps(r), r)
        n = len(asked); r = line("5", quiet=1); ok("строка ввода: одна буква — не ищем", len(r) == 1 and len(asked) == n, r)
        ok("строка ввода: чужому молчит", not line("2 штуки", who=OTHER) and not line("", who=OTHER) and len(asked) == n)
        for q in ("2 ш", "2 шт"): bot.send(0, inline_query={"id": "6", "from": {"id": ME, "first_name": "И"}, "query": q, "offset": ""})
        r = line("2 штуки"); ok("пока печатает, Jackett не спрашиваем", asked[n:] == ["2 штуки"] and [p["inline_query_id"] for p in r] == ["7"], [asked[n:], r])
        line("2 долго", quiet=.1); late = lambda: [p for m, p in list(bot.calls) if m == "answerInlineQuery"]; wait(late, 15); r = late(); seen.extend(bot.calls); ok("Jackett думает — отвечаем в срок и не запоминаем", len(r) == 1 and r[0]["cache_time"] == 0, r)
        ok("ключа Jackett нет ни в одном сообщении", KEY not in json.dumps(seen, ensure_ascii=False), "")
    finally: s.stop(); bot.srv.shutdown(); bot.srv.server_close(); srv.shutdown(); srv.server_close()
    log = open(d + "/out.log", encoding="utf8", errors="replace").read(); ok("ключей нет в журнале", TOKEN not in log and KEY not in log and "panic" not in log, log[-1500:])


def rutor(b, root):
    """База Rutor — готовая, как после TorrServer: в закрытой сети загрузить её неоткуда."""
    d = root + "/rutor"; start(b, d, f"[modules]\ntelegram = yes\nsearch_rutor = yes\n[telegram]\ntoken = {TOKEN}\n")
    z = zlib.compressobj(9, zlib.DEFLATED, -15); all = [{"Title": f"Фильм {i}", "Name": "Фильм", "Size": "1 GB", "Hash": f"{i:040x}", "Magnet": f"magnet:?xt=urn:btih:{i:040x}"} for i in range(1, 601)]
    open(d + "/cfg/rutor.ls", "wb").write(z.compress(json.dumps(all).encode()) + z.flush())
    bot = G.Bot(); s = C.Srv(b, 18096, 18296, d); find = lambda more="": json.loads(s.req("GET", "/search/?query=" + U.quote("фильм") + more)[2])
    try:
        ok("Rutor: база взята", wait(lambda: bot.polls and len(find()) == 600)); full = find()
        ok("Rutor: limit — первые из того же списка", find("&limit=3") == full[:3] and find("&limit=x") == full)
        r = bot.text("/rutor фильм", quiet=1.5); ok("Rutor: бот нашёл, не больше 500", len(list(G.buttons(r))) == 11 and "10 из 500" in str(r[-1][1].get("text")), r)
    finally: s.stop(); bot.srv.shutdown(); bot.srv.server_close()


def upload(b, root):
    d = root + "/up"; start(b, d, f"[modules]\ntelegram = yes\n[telegram]\ntoken = {TOKEN}\n"); bot = G.Bot(); s = C.Srv(b, 18096, 18296, d)
    words = lambda calls: " ".join(str(p.get("text") or p.get("caption") or "") for _, p in calls)
    info = lambda: next(m for m in json.loads(s.req("GET", "/modules")[2])["modules"] if m["id"] == "telegram")
    docs = lambda: [p for m, p in list(bot.calls) if m == "sendDocument"]; want = lambda n: hashlib.sha1(bytes(s.req("GET", f"/play/{H}/{n}", timeout=120)[2])).hexdigest()
    try:
        wait(lambda: bot.polls); M.add(s); sizes = [n for _, n in C.FILES]; small = min(range(len(sizes)), key=lambda i: sizes[i]) + 1; big = max(range(len(sizes)), key=lambda i: sizes[i]) + 1
        r = bot.press("\ffiles|" + H, quiet=1); ok("в списке файлов есть «Скачать все» и подсказка", "\ffall|all|" + H in list(G.buttons(r)) and "2-12" in words(r), r)
        bot.press(f"\fupload|{H}|{small}"); wait(docs, 30); x = docs(); ok("маленький файл дошёл целиком", x and x[0]["document"][1:] == [sizes[small - 1], want(small)] and int(x[0]["chat_id"]) == ME, [x, sizes])
        bot.press(f"\fupload|{H}|{big}"); wait(docs, 90); x = docs(); ok("большой файл дошёл целиком", x and x[0]["document"][1:] == [sizes[big - 1], want(big)], [x, sizes])
        ok("видно, сколько отправлено", any("Загрузка торрента" in str(p.get("text")) for m, p in bot.calls if m == "editMessageText"), [m for m, _ in bot.calls]); time.sleep(1); ok("сообщение о ходе убрано", any(m == "deleteMessage" for m, _ in bot.calls))
        reply = {"message_id": 5, "date": 1, "chat": {"id": ME, "type": "private"}, "text": "x", "reply_markup": {"inline_keyboard": [[{"text": "a", "callback_data": f"\fupload|{H}|1"}]]}}
        bot.text("2-3", reply_to_message={**reply, "from": {"id": OTHER, "is_bot": False, "first_name": "И"}}); time.sleep(1); ok("«2-3» в ответ человеку — просто слова", not docs() and "пуста" in words(bot.text("/queue")))
        bot.text("2-3", reply_to_message={**reply, "from": {"id": 5, "is_bot": True, "first_name": "b"}}); wait(lambda: len(docs()) >= 2, 60); time.sleep(1); ok("«2-3» в ответ на список — два файла", [x["document"][1] for x in docs()] == sizes[1:3], docs())
        bot.flaky = 1; bot.press(f"\fupload|{H}|{small}"); wait(lambda: len(docs()) >= 1, 30); ok("после отказа 502 повторил с начала", docs() and docs()[-1]["document"][1:] == [sizes[small - 1], want(small)], docs())
        bot.press(f"\fupload|{H}|999"); time.sleep(1); ok("файла с таким номером нет — так и говорит", not docs() and "всего файлов" in words(bot.calls), bot.calls)
        # Странный Telegram: принял файл и не ответил; отказал, не дослушав; просит подождать.
        tries, odd, page = [], [], bot.srv.RequestHandlerClass; real = page.do_POST
        def strange(h):
            if not h.path.endswith("/sendDocument") or not odd: return real(h)
            tries.append(time.time()); n = int(h.headers["Content-Length"]); how = odd[0]; h.close_connection = True
            if how == "молчит": h.rfile.read(n); return
            if how == "отказ": h.rfile.read(100000); b = b"<h1>413</h1>"; code = 413
            else: h.rfile.read(n); odd.clear(); b = json.dumps({"ok": False, "error_code": 429, "description": "Too Many Requests", "parameters": {"retry_after": 2}}).encode(); code = 429
            h.send_response(code); h.send_header("Content-Length", str(len(b))); h.end_headers(); h.wfile.write(b); h.wfile.flush()
        page.do_POST = strange
        for how, n, text in (("молчит", small, "не ответил"), ("отказ", big, "Ошибка загрузки")):
            odd[:] = [how]; tries.clear(); bot.press(f"\fupload|{H}|{n}"); wait(lambda: text in words(list(bot.calls)), 90); time.sleep(4); ok(f"Telegram {how}: один раз и словами", len(tries) == 1 and text in words(bot.calls), [len(tries), bot.calls])
        odd[:] = ["позже"]; tries.clear(); bot.press(f"\fupload|{H}|{small}"); wait(docs, 30); ok("просят подождать — ждёт и шлёт", len(tries) == 1 and len(docs()) == 1 and time.time() - tries[0] >= 2, [tries, docs()]); page.do_POST = real; time.sleep(1)
        ok("очередь пуста", "пуста" in words(bot.text("/queue"))); ok("чужому не шлёт", not bot.press(f"\fupload|{H}|1", who=OTHER, answer=False))
        r = [words(bot.text(t)) for t in ("/ffp", "/ffp 1", "/ffp 1 0", "/ffp 9 1", "/ffp " + "a" * 40 + " 1")]; ok("/ffp: чего не хватает", "Использование" in r[0] and "Использование" in r[1] and "номер файла" in r[2] and "хэш" in r[3] and "не найден" in r[4], r)
        r = words(bot.text("/ffp 1 1", quiet=2)); ok("/ffp без ffprobe или без модуля — словами", "ffprobe" in r or "mediainfo" in r, r)
        # Раздача без пиров держит очередь: за ней ждут, «Отмена» убирает.
        dead = "e" * 40; s.req("POST", "/torrents", {"action": "add", "link": "magnet:?xt=urn:btih:" + dead}); r = bot.press(f"\fupload|{dead}|1"); stop = next(G.buttons(r))
        r = bot.press(f"\fupload|{H}|{small}"); second = next(G.buttons(r)); r = bot.text("/queue"); ok("/queue: одна идёт, одна ждёт", dead in words(r) and H in words(r) and "В очереди" in words(r), r)
        ok("бот при этом отвечает", "TorrServer" in words(bot.text("/echo"))); bot.press(second); r = bot.text("/queue"); ok("ждущую отменили", H not in words(r) and dead in words(r), r)
        r = bot.press(stop, quiet=1.5); ok("идущую отменили", "Остановка" in words(r) and "пуста" in words(bot.text("/queue")), r); ok("старая «Отмена»", "устарел" in words(bot.press(stop)))
        bot.press(f"\fupload|{dead}|1"); t = time.time(); s.req("POST", "/modules", {"action": "set", "id": "telegram", "enabled": False}); ok("выключается посреди отправки", info()["state"] == "off" and time.time() - t < 3, time.time() - t)
    finally: s.stop(); bot.srv.shutdown(); bot.srv.server_close()
    log = open(d + "/out.log", encoding="utf8", errors="replace").read(); ok("в журнале чисто", TOKEN not in log and "panic" not in log, log[-1500:])


def settings(b, root):
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", JACKETT), Jackett); srv.daemon_threads = True; threading.Thread(target=srv.serve_forever, daemon=True).start()
    d = root + "/set"; start(b, d, f"[modules]\ntelegram = yes\n[telegram]\ntoken = {TOKEN}\n", WhiteIds=[ME, OTHER]); seen = []
    bot = G.Bot(); s = C.Srv(b, 18096, 18296, d); sets = lambda: json.loads(s.req("POST", "/settings", {"action": "get"})[2])
    def keep(calls): seen.extend(calls); return calls
    say = lambda t, **k: keep(bot.text(t, **k)); press = lambda x, **k: keep(bot.press("\f" + x, **k)); words = lambda calls: " ".join(str(p.get("text") or p.get("caption") or "") for _, p in calls)
    def reply(what, value, who=ME, **k):
        press("fset|ask|" + what); m = {"message_id": bot.mid, "date": 1, "chat": {"id": ME, "type": "private"}, "text": "x"}
        return keep(bot.text(value, who=who, reply_to_message=m, quiet=1, **{"chat": {"id": ME, "type": "private"}, **k}))
    KEYS = ("KLYUCH-TMDB", KEY, "KLYUCH-ADRES")
    try:
        wait(lambda: bot.polls)
        # Два нажатия одной пачкой: разбираются одновременно, и ни одно не теряется.
        for _ in range(5):
            was = sets(); up = [{"update_id": bot.uid + 1 + i, "callback_query": {"id": "1", "from": {"id": ME, "first_name": "И"}, "chat_instance": "1", "data": "\ffset|" + k + "|1b", "message": {"message_id": 777, "date": 1, "chat": {"id": ME, "type": "private"}, "text": "x"}}} for i, k in enumerate(("dht", "pex", "ipv6"))]
            with bot.lock: bot.uid += 3; bot.up += up; bot.lock.notify_all()
            both = wait(lambda: all(sets()[k] is not was[k] for k in ("DisableDHT", "DisablePEX", "EnableIPv6")), 5)
            if not both: break
        ok("три нажатия сразу", both, [was, sets()]); time.sleep(1)
        was = sets()["DisableDHT"]; r = press("fset|dht|1b"); ok("переключатель", sets()["DisableDHT"] is not was and "DHT " + "❌✅"[was] in words(r) and "Сохранено" in words(r), r); press("fset|dht|1b"); ok("и обратно", sets()["DisableDHT"] is was)
        r = press("fset|cache|128|2a"); ok("число", sets()["CacheSize"] == 128 << 20 and "128 ✓" in json.dumps(r, ensure_ascii=False), r)
        was = sets(); r = press("fset|port|80|2b") + press("fset|cache|0|2a") + press("fset|conn|x|2b"); ok("негодное число ничего не меняет", sets() == was and "Сохранено" not in words(r), r)
        reply("torrentssavepath", "clear"); r = press("fset|usedisk|1c"); ok("диск без папки: говорит, чего не хватает", sets()["UseDisk"] is False and "TorrentsSavePath" in words(r), r)
        r = reply("torrentssavepath", "cache"); ok("неполный путь", "полный путь" in words(r) and not sets()["UseDisk"], r)
        r = reply("torrentssavepath", d + "/cache2"); ok("папка кэша", sets()["TorrentsSavePath"] == d + "/cache2" and sets()["UseDisk"], r); reply("torrentssavepath", "clear"); ok("clear", not sets()["TorrentsSavePath"] and not sets()["UseDisk"])
        r = reply("friendlyname", 'Имя <1> ","x":"'); ok("имя с кавычками", sets()["FriendlyName"] == 'Имя <1> ","x":"' and "&lt;1&gt;" in words(r), r)
        r = reply("friendlyname", "чужое", who=OTHER); ok("отвечает тот, кого спросили", sets()["FriendlyName"].startswith("Имя"), r)
        r = reply("friendlyname", ""); ok("прислали не текст — не стираем", sets()["FriendlyName"].startswith("Имя"), r)
        r = reply("tmdbkey", KEYS[0]); ok("ключ TMDB записан, сообщение с ним стёрто", sets()["TMDBSettings"]["APIKey"] == KEYS[0] and any(m == "deleteMessage" for m, _ in r), r)
        host = "http://" + f"me:{KEYS[2]}@127.0.0.1:{JACKETT}/api?apikey={KEYS[2]}"; r = reply("torznab_add", f"{host}|{KEY}|метка"); x = sets()["TorznabUrls"]; ok("Jackett добавлен", x and (x[-1]["Host"], x[-1]["Key"], x[-1]["Name"]) == (host, KEY, "метка"), [x, r])
        r = reply("torznab_test", f"{host}|{KEY}"); ok("проверка при выключенном поиске", "Torznab отключён" in words(r), r)
        press("fset|torznab|1a"); r = reply("torznab_test", f"{host}|{KEY}"); ok("проверка Jackett: ошибка словами", "❌ Torznab:" in words(r), r)
        r = keep(bot.press("\ffset|export", quiet=1)); doc = next((p["document"] for m, p in r if m == "sendDocument"), [""] * 3); ok("выгрузка без ключей", json.loads(doc[2])["FriendlyName"].startswith("Имя") and json.loads(doc[2])["TorznabUrls"][-1]["Host"] == f"http://127.0.0.1:{JACKETT}/api", doc)
        for p in ("1", "3", "4"): press("fset|page|" + p)
        r = reply("torznab_add", f"http://127.0.0.1:1 {KEY}"); ok("ключ через пробел — не показываем и не пишем", len(sets()["TorznabUrls"]) == len(x) and "Формат" in words(r), r)
        press("fset|torznab_clear|1"); r = press("fset|torznab_clear"); ok("серверы: сначала вопрос", sets()["TorznabUrls"] and "Стереть" in words(r), r)
        keep(bot.press(next(G.buttons(r)), quiet=1)); ok("серверы стёрты", not sets()["TorznabUrls"])
        r = say("/preset cache 256 conn 40"); yes = next(G.buttons(r)); ok("набор: сначала вопрос", sets()["CacheSize"] != 256 << 20 and "Поменять" in words(r), r)
        bot.press(yes, who=OTHER); ok("набор: чужое «Да»", sets()["CacheSize"] != 256 << 20)
        r = keep(bot.press(yes, quiet=1)); ok("набор применён, остальное на месте", (sets()["CacheSize"], sets()["ConnectionsLimit"]) == (256 << 20, 40) and sets()["FriendlyName"].startswith("Имя"), r)
        press("fset|conn|25|2b"); r = keep(bot.press(yes, quiet=1)); ok("«Да» действует один раз", sets()["ConnectionsLimit"] == 25, r)
        r = say("/preset cache 64 conn"); ok("недописанный набор", "Использование" in words(r) or "/preset" in words(r), r)
        press("fset|reset_def|1"); ok("старая кнопка сброса", sets()["CacheSize"] == 256 << 20); yes = next(G.buttons(press("fset|reset_confirm"))); r = keep(bot.press(yes, quiet=1)); ok("сброс", sets()["CacheSize"] == 64 << 20 and "сброшены" in words(r), r)
        ok("бот после сброса работает", "пуста" in words(say("/db")))
        ok("ключей нет ни в одном сообщении", not any(k in json.dumps(seen, ensure_ascii=False) for k in KEYS), [k for k in KEYS if k in json.dumps(seen, ensure_ascii=False)])
    finally: s.stop(); bot.srv.shutdown(); bot.srv.server_close(); srv.shutdown(); srv.server_close()
    log = open(d + "/out.log", encoding="utf8", errors="replace").read(); ok("ключей нет в журнале", not any(k in log for k in KEYS + (TOKEN, "panic")), log[-1500:])


def locked(b, root):
    """Сервер под паролем: бот спрашивает его изнутри, мимо пароля, поэтому сам не должен ничего выдать."""
    PASS = ("PAROL-IZ-FAJLA", "PAROL-IZ-ACCS", "KLYUCH-TMDB", KEY, "KLYUCH-ADRES", TOKEN)
    d = root + "/pass"; start(b, d, f"[modules]\ntelegram = yes\npassword = yes\nsearch_torznab = yes\n[telegram]\ntoken = {TOKEN}\n[password]\nuser = dom\npassword = {PASS[0]}\n[search_torznab]\nurl = http://127.0.0.1:1/?apikey={PASS[4]}\nkey = {KEY}\n")
    json.dump({"gost": PASS[1]}, open(d + "/cfg/accs.db", "w")); bot = G.Bot(); s = C.Srv(b, 18096, 18296, d); seen, answered = [], []
    said = ["/settings", "/preset cache 128", "/server", "/stat", "/stats", "/echo", "/export", "/list", "/db", "/help", "/queue", "/torznab abc", "/search abc", "/link 1", "/m3u 1", "/m3uall", "/cache 1", "/status 1", "/ffp 1 1", "/speedtest"]
    pressed = ["fset|page|" + p for p in ("1", "1a", "1b", "1c", "2", "2a", "2b", "2c", "3", "4")] + ["fset|" + x for x in ("export", "ask|tmdbkey", "ask|torznab_add", "ask|torznab_test", "torznab_clear", "reset_confirm")]
    try:
        wait(lambda: bot.polls); get = lambda **h: s.req("POST", "/settings", {"action": "get"}, h)[0]
        import base64
        ok("пароль закрыл настройки", get() == 401 and get(Authorization="Basic " + base64.b64encode(f"dom:{PASS[0]}".encode()).decode()) == 200, get())
        r = bot.press("\ffset|ask|tmdbkey"); seen += r + bot.text(PASS[2], reply_to_message={"message_id": bot.mid, "date": 1, "chat": {"id": ME, "type": "private"}, "text": "x"}, quiet=1); seen += bot.text(LINK, quiet=2)
        for x in said: r = bot.text(x, quiet=.8); answered.append(len(r)); seen += r
        for x in pressed: r = bot.press("\f" + x); answered.append(len(r)); seen += r
        ok("под паролем бот отвечает своему на всё", all(answered), answered)
        text = json.dumps(seen, ensure_ascii=False); ok("ни одного ключа и пароля в чате", not any(k in text for k in PASS), [(k, text[max(0, text.find(k) - 200):][:400]) for k in PASS if k in text])
        r = [x for t in said + [LINK] for x in bot.text(t, who=OTHER, quiet=.1)] + [x for t in pressed for x in bot.press("\f" + t, who=OTHER, quiet=.1, answer=False)] + bot.send(.3, inline_query={"id": "7", "from": {"id": OTHER, "is_bot": False, "first_name": "И"}, "query": "list", "offset": ""})
        ok("чужому молчит на всё", not r, r)
    finally: s.stop(); bot.srv.shutdown(); bot.srv.server_close()
    log = open(d + "/out.log", encoding="utf8", errors="replace").read(); ok("и в журнале их нет", not any(k in log for k in PASS + ("panic",)), log[-1500:])


def main():
    a, b = map(os.path.abspath, sys.argv[1:3]); root = tempfile.mkdtemp(prefix="tslite-tg-")
    threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", C.TRACK_PORT), C.Track).serve_forever, daemon=True).start()
    if len(sys.argv) < 4: same(a, b, root)
    ours(b, root); search(b, root); rutor(b, root); settings(b, root); upload(b, root); locked(b, root); print("ошибок:", bad); sys.exit(bool(bad))


if __name__ == "__main__": main()

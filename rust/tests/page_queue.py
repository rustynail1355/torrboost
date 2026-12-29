#!/usr/bin/env python3
"""Вкладка «Загрузки» и очередь вместе: настоящий браузер, настоящий сервер, семь своих раздач. Сеть не нужна.

Запуск на стенде из папки с compare.py: ~/venv/bin/python page_queue.py bin/<сборка> [папка для снимков]
Четыре прохода рядом: ПК и телефон, по-русски и по-английски; один — ключом --only=pc-ru. Раздающие здесь же: их скорость
меняется на ходу, раздачу без раздающих можно «оживить», описание они отдают и по magnet.
"""
import hashlib, http.server, json, os, random, shutil, socket, struct, subprocess, sys, tempfile, threading, time
sys.path.insert(0, os.getcwd())
import compare as C, texts
from playwright.sync_api import sync_playwright

PIECE, MB, BLOCK = 128 << 10, 1 << 20, 16 << 10
C.peer = lambda *a: None
bad = []


def ok(name, cond, extra=""):
    print("ок  " if cond else "НЕТ ", WHO + ": " + name, "" if cond else str(extra)[:900], flush=True)
    if not cond: bad.append(name)


class Torrent:
    """Раздача из трёх файлов и её единственный раздающий: сам звонит серверу, пока `on`; `rate` — байт в секунду."""
    all = {}

    def __init__(self, name, sizes=(5 * MB + 77, 5 * MB, 3 * MB + 5), rate=700_000, on=True):
        self.name, self.rate, self.on, rnd = name, rate, on, random.Random(name)
        self.files = [(f"{name} {i + 1}.mkv", rnd.randbytes(n)) for i, n in enumerate(sizes)]
        data = b"".join(d for _, d in self.files); self.pieces = [data[i:i + PIECE] for i in range(0, len(data), PIECE)]
        self.info = C.benc({"name": name, "piece length": PIECE, "files": [{"length": len(d), "path": [f]} for f, d in self.files], "pieces": b"".join(hashlib.sha1(p).digest() for p in self.pieces)})
        self.hash = hashlib.sha1(self.info).hexdigest(); Torrent.all[self.hash] = self

    def torrent(self): return b"d8:announce%d:%s4:info" % (len(ANN), ANN.encode()) + self.info + b"e"

    def seed(self, port, alive):
        while alive():
            if not self.on: time.sleep(.1); continue
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=5) as s: self.talk(s)
            except (OSError, EOFError): time.sleep(.3)

    def talk(self, s):
        s.settimeout(1); s.sendall(b"\x13BitTorrent protocol" + bytes(5) + b"\x10" + bytes(2) + bytes.fromhex(self.hash) + b"-PY0001-" + os.urandom(12)); C.recvn(s, 68)
        send = lambda b: s.sendall(struct.pack(">I", len(b)) + b)
        send(b"\x14\x00" + C.benc({"m": {"ut_metadata": 3}, "metadata_size": len(self.info)}))
        bits = bytearray((len(self.pieces) + 7) // 8)
        for i in range(len(self.pieces)): bits[i // 8] |= 128 >> (i % 8)
        send(b"\x05" + bits); send(b"\x01"); theirs, buf = 0, b""
        while self.on:
            while len(buf) < 4 or len(buf) < 4 + struct.unpack(">I", buf[:4])[0]:
                try: c = s.recv(65536)
                except socket.timeout:
                    if not self.on: return
                    continue
                if not c: raise EOFError
                buf += c
            n = struct.unpack(">I", buf[:4])[0]; m, buf = buf[4:4 + n], buf[4 + n:]
            if not m: continue
            if m[0] == 6:
                i, o, l = struct.unpack(">III", m[1:13]); time.sleep(l / self.rate); send(struct.pack(">BII", 7, i, o) + self.pieces[i][o:o + l])
            elif m[0] == 20 and m[1] == 0:
                at = m.find(b"11:ut_metadatai"); theirs = int(m[at + 15:m.index(b"e", at + 15)]) if at > 0 else 0
            elif m[0] == 20 and theirs and b"8:msg_typei0e" in m:
                at = m.index(b"5:piecei") + 8; k = int(m[at:m.index(b"e", at)])
                send(bytes([20, theirs]) + C.benc({"msg_type": 1, "piece": k, "total_size": len(self.info)}) + self.info[k * BLOCK:(k + 1) * BLOCK])


class Track(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        h = self.path.strip("/").removesuffix(".torrent"); b = Torrent.all[h].torrent() if h in Torrent.all else C.benc({"interval": 1800, "peers": b""})
        self.send_response(200); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)

    def log_message(self, *a): pass


def until(f, secs=25):
    end = time.time() + secs
    while time.time() < end:
        v = f()
        if v: return v
        time.sleep(.15)


def main():
    global WHO, ANN, api
    args = [a for a in sys.argv[1:] if not a.startswith("--")]; only = next((a[7:] for a in sys.argv if a.startswith("--only=")), None)
    if not only: return max([p.wait() for p in [subprocess.Popen([sys.executable, "-X", "utf8", *sys.argv, f"--only={w}"]) for w in ("pc-ru", "pc-en", "phone-ru", "phone-en")]])
    WHO = only; big, lang = only.startswith("pc"), only[-2:]; base = 18600 + 10 * ["pc-ru", "pc-en", "phone-ru", "phone-en"].index(only) + (40 if "mini" in args[0] else 0)
    shots = args[1] if len(args) > 1 else None
    if shots: os.makedirs(shots, exist_ok=True)
    L = texts.page(lang)
    ANN = f"http://127.0.0.1:{base + 2}/announce"
    track = http.server.ThreadingHTTPServer(("127.0.0.1", base + 2), Track); threading.Thread(target=track.serve_forever, daemon=True).start()
    root = tempfile.mkdtemp(prefix="pagequeue-"); films = root + "/films"; os.makedirs(films); os.makedirs(root + "/cfg")
    open(root + "/cfg/torrserver.conf", "w").write(f"[peers]\nport = {base + 1}\nupnp = no\ndht = no\npex = no\nlpd = no\nutp = no\n[trackers]\nmode = keep\nlist = no\n")
    srv = C.Srv(os.path.abspath(args[0]), base, base + 1, root, keep=True)
    api = lambda p, b=None: json.loads(srv.req("POST" if b is not None else "GET", p, b)[2] or b"null"); api("/password", {"decline": True})
    try:
        with sync_playwright() as p:
            br = p.chromium.launch(args=["--host-resolver-rules=MAP nas 127.0.0.1"])
            c = br.new_context(viewport={"width": 1280 if big else 390, "height": 900 if big else 800}, locale="ru-RU" if lang == "ru" else "en-US", **({} if big else {"has_touch": True, "is_mobile": True})); pg = c.new_page()
            try: play(pg, Run(pg, big, L, films, shots, only), srv, base)
            except Exception as e: ok("дошли до конца", False, repr(e)[:700]); shots and pg.screenshot(path=f"{shots}/{only}-fail.png")
            br.close()
    finally:
        srv.stop(); track.shutdown()
        if bad: print("\n".join(l for l in open(root + "/out.log", errors="replace").read().splitlines() if "трекер" not in l and "скачан файл" not in l)[-3000:])
        shutil.rmtree(root, ignore_errors=True)
    print(WHO, "не прошло:", len(bad), bad if bad else ""); return 1 if bad else 0


class Run:
    """Страница и то, что о той же раздаче говорит сервер."""
    def __init__(self, pg, big, L, films, shots, who):
        self.pg, self.big, self.L, self.films, self.shots, self.who, self.errs = pg, big, L, films, shots, who, []
        pg.on("pageerror", lambda e: self.errs.append(str(e))); pg.on("console", lambda m: self.errs.append(m.text) if m.type == "error" and "status of 4" not in m.text and "status of 5" not in m.text else None); pg.set_default_timeout(9000)

    def see(self, s): return self.pg.locator(s + ":visible").first
    def list(self): return api("/downloads")["list"]
    def row(self, t): return next((r for r in self.list() if r["hash"] == t.hash), None) or {"now": "", "pos": 0, "files": []}
    def now(self, *names): return [self.row(t)["now"] for t in names]
    def shot(self, k):
        w = self.pg.evaluate("document.documentElement.scrollWidth-document.documentElement.clientWidth"); ok(f"«{k}»: не шире экрана", w <= 0, w)
        t = self.pg.inner_text("#dlv") if self.pg.locator("#dlv").count() else ""; ok(f"«{k}»: нет пустых мест в надписях", not any(x in t for x in ("undefined", "NaN", "null", "{")), t)
        if self.shots: self.pg.screenshot(path=f"{self.shots}/{self.who}-{k}.png")

    def home(self):
        """К списку: на телефоне он на отдельном экране."""
        if not self.big and self.see("[data-a=back]").count():
            try: self.see("[data-a=back]").click(timeout=1500)
            except Exception: pass  # страница вернулась к списку сама
        self.see("#dlq").wait_for()

    def open(self, t): self.home(); self.see(f"[data-a='dlopen:{t.hash}']").click(); self.see("[data-a^='dldel:']").wait_for(); self.pg.wait_for_selector(f"[data-h='{t.hash}']") if self.row(t)["files"] else None

    def says(self, t, now):
        """Подпись в строке — та, что положена этому состоянию."""
        self.home(); s = f"#dlq [data-dl='{t.hash}']"; want = self.L["dlnow"][now].split(",")[0]
        try: self.pg.wait_for_function("([s,w])=>{const e=document.querySelector(s);return e&&e.textContent.includes(w)}", arg=[s, want], timeout=6000); return True
        except Exception: print("     ", t.name, "ждали:", want, "видим:", self.pg.locator(s).all_inner_texts(), self.row(t)["now"]); return False

    def disk(self, t, i, part=False): return os.path.join(self.films, t.name, t.files[i][0]) + (".part" if part else "")


def play(pg, r, srv, base):
    L, see, url = r.L, r.see, f"http://nas:{base}"; msg = lambda: pg.inner_text("#msg") if pg.locator("#msg").count() else ""
    A, B, D, E, F = (Torrent(n) for n in ("Alpha", "Beta", "Delta", "Echo", "Foxtrot")); X, M = Torrent("Dead", on=False), Torrent("Magnet", on=False); V = Torrent("View", (30 * MB, 1000, 1000), rate=250_000)
    for t in Torrent.all.values(): threading.Thread(target=t.seed, args=(base + 1, lambda: srv.p.poll() is None), daemon=True).start()

    # настройки: все строки раздела на странице, у каждой название и подсказка
    pg.goto(url); see("[data-a=dlpage]").click(); see("[data-a=dlset]").click(); pg.wait_for_selector("#o-download-path"); have = {x["key"] for x in api("/conf")["items"] if x["key"].startswith("download.")}
    keys = ("path", "free", "active", "max", "stalled", "retry", "part", "seeds", "seed_ratio", "seed_time"); ok("сервер знает все настройки", have == {"download." + k for k in keys}, have)
    text = pg.inner_text("body"); ok("все настройки на странице, с названиями", all(pg.locator(f"#o-download-{k.replace('_', '-')}").count() == 1 and L["s"]["download." + k][0] in text for k in keys), text[:900])
    for k, v in (("path", r.films), ("max", "80 Mbit"), ("stalled", "6 s"), ("retry", "8 s"), ("seeds", "2")): pg.fill(f"#o-download-{k}", v); pg.keyboard.press("Tab")
    e = pg.locator("#o-download-part"); e.check() if e.get_attribute("type") == "checkbox" else e.fill("yes"); r.shot("settings"); see("[data-a=save]").click(); pg.wait_for_selector("#save", state="hidden")
    got = {x["key"][9:]: x["value"] for x in api("/conf")["items"] if x["key"].startswith("download.")}; ok("настройки записаны", (got["path"], got["stalled"], got["retry"], got["seeds"], got["part"]) == (r.films, "6 s", "8 s", "2", "yes"), got)

    # окно выбора: «Отмена» закрывает раздачу, «Скачать» берёт отмеченное
    pg.goto(url + "/#downloads"); pg.wait_for_selector("#dln", state="attached"); links = lambda: [t["hash"] for t in api("/torrents", {"action": "list"}) or []]
    pg.fill("#link", f"http://127.0.0.1:{base + 2}/{F.hash}.torrent"); pg.keyboard.press("Enter"); pg.wait_for_selector("[data-nf='3']"); r.shot("choice"); ok("окно выбора: раздача открыта, в загрузках её нет", F.hash in links() and not r.list()); see("[data-a=dlcancel]").click(); ok("«Отмена»: раздача закрыта", until(lambda: F.hash not in links(), 5), links())
    for t in (A, B, D, E, F, X, M): t.rate = 120_000
    pg.fill("#link", f"http://127.0.0.1:{base + 2}/{A.hash}.torrent"); pg.keyboard.press("Enter"); pg.wait_for_selector("[data-nf='3']"); pg.uncheck("[data-nf='3']"); see("[data-a=dladd]").click(); see(f"[data-a='dlopen:{A.hash}']").wait_for(); ok("скачиваем только отмеченное", [f["id"] for f in r.row(A)["files"]] == [1, 2], r.row(A))

    # три сразу, остальные ждут
    pg.set_input_files("#file", [{"name": t.name + ".torrent", "mimeType": "", "buffer": t.torrent()} for t in (B, D, E, F)]); ok("четыре файла .torrent — друг за другом", until(lambda: [x["title"] for x in r.list()] == [t.name for t in (A, B, D, E, F)], 12), [x["title"] for x in r.list()])
    ok("качаются три, две ждут", until(lambda: r.now(A, B, D, E, F) == ["loading"] * 3 + ["waiting"] * 2, 10), r.now(A, B, D, E, F)); ok("на странице то же", all([r.says(t, n) for t, n in ((A, "loading"), (D, "loading"), (E, "waiting"), (F, "waiting"))]))
    ok("внизу «3 из 3»", until(lambda: "3" in pg.inner_text("#dlb") and L["dlratio"].replace("{count}", "3").replace("{all}", "3") in pg.inner_text("#dlb"), 5) if r.big else True, pg.inner_text("#dlb")); ok("скорость и остаток посчитаны", until(lambda: r.row(A).get("down_speed") and r.row(A).get("eta"), 8), r.row(A)); r.shot("queue")

    ok("у ждущей известно, что скачано: ничего", until(lambda: r.row(F).get("known") is True, 5), r.row(F))
    # порядок
    r.open(F); see(f"[data-a='dlmove:top:{F.hash}']").click(); ok("«В начало»: качается первой, последняя из трёх ждёт", until(lambda: r.row(F)["pos"] == 1 and r.now(F, A, B, D) == ["loading"] * 3 + ["waiting"], 6), [(x["title"], x["now"]) for x in r.list()])
    see(f"[data-a='dlmove:down:{F.hash}']").click(); ok("«Ниже»", until(lambda: [x["title"] for x in r.list()][:2] == ["Alpha", "Foxtrot"], 4)); pg.wait_for_selector(f"[data-a='dlmove:up:{F.hash}']:not([disabled])"); see(f"[data-a='dlmove:up:{F.hash}']").click(); ok("«Выше»", until(lambda: r.row(F)["pos"] == 1, 4))
    r.home(); ok("порядок строк на странице — порядок очереди", until(lambda: pg.eval_on_selector_all("#dlq [data-dl]", "l=>l.map(e=>e.dataset.dl)") == [x["hash"] for x in r.list()], 5))

    # пиры и трекеры
    r.open(F); see("[data-a='dltab:peers']").click(); ok("пир виден", until(lambda: "127.0.0.1" in pg.inner_text("#dld") and "100 %" in pg.inner_text("#dld"), 6), pg.inner_text("#dld")); r.shot("peers"); see("[data-a='dltab:track']").click(); ok("трекер виден и отвечает", until(lambda: f"127.0.0.1:{base + 2}" in pg.inner_text("#dld") and L["dltr"]["ok"] in pg.inner_text("#dld"), 8), pg.inner_text("#dld")); r.shot("trackers"); ok("ключа трекера нет", "announce" not in pg.inner_text("#dld")); see("[data-a='dltab:files']").click()

    # файлы на ходу
    ok("первый файл начат", until(lambda: r.row(F)["files"][0]["have"] > 0 and os.path.exists(r.disk(F, 0, True)), 10), r.row(F)); pg.wait_for_selector("[data-dx='1']:has-text('%')"); pg.click("[data-df='1']"); pg.wait_for_selector("[data-a^='dloff:']"); r.shot("warn"); ok("недокачанный: сперва вопрос", len(r.row(F)["files"]) == 3); see("[data-a^='dloff:']").click()
    ok("снят на ходу", until(lambda: [f["id"] for f in r.row(F)["files"]] == [2, 3], 4), r.row(F)["files"]); ok("скачанная часть стёрта", until(lambda: not os.path.exists(r.disk(F, 0, True)) and not os.path.exists(r.disk(F, 0)), 8), os.listdir(r.films + "/" + F.name)); ok("остальное качается", until(lambda: r.row(F)["now"] == "loading" and r.row(F)["have"] > 0, 8), r.row(F))
    pg.wait_for_selector("[data-df='1']:not(:checked)"); pg.click("[data-df='1']"); ok("возвращён на ходу", until(lambda: [f["id"] for f in sorted(r.row(F)["files"], key=lambda f: f["id"])] == [1, 2, 3], 5), (msg(), r.row(F)["files"])); pg.wait_for_selector("[data-df='1']:checked")

    # мёртвая раздача отдаёт место, потом оживает
    r.home(); pg.set_input_files("#file", {"name": "x.torrent", "mimeType": "", "buffer": X.torrent()}); pg.wait_for_selector("[data-nf='1']"); see("[data-a=dladd]").click(); see(f"[data-a='dlopen:{X.hash}']").wait_for(); r.open(X); see(f"[data-a='dlmove:top:{X.hash}']").click()
    ok("мёртвая заняла место", until(lambda: r.now(X) == ["loading"], 5), r.now(X)); ok("без данных место отдано следующей", until(lambda: r.now(X)[0] == "stalled" and sum(x["now"] == "loading" for x in r.list()) == 3, 14), [(x["title"], x["now"], x["retry"]) for x in r.list()])
    r.home(); ok("на странице «нет данных»", r.says(X, "stalled")); r.shot("stalled"); X.on = True; ok("ожила — снова качается", until(lambda: r.row(X)["now"] == "loading" and r.row(X)["have"] > 0, 25), r.row(X)); ok("и на странице", r.says(X, "loading"))

    # magnet без описания
    pg.fill("#link", f"magnet:?xt=urn:btih:{M.hash}&dn=Magnet"); pg.keyboard.press("Enter"); pg.wait_for_selector("[data-a='dladd:all']"); see("[data-a='dladd:all']").click(); see(f"[data-a='dlopen:{M.hash}']").wait_for(); r.open(M); see(f"[data-a='dlmove:top:{M.hash}']").click(); ok("magnet без описания: ищем", until(lambda: r.now(M) == ["info"] and r.row(M)["info"] is False, 5), r.row(M)); ok("на странице так и сказано", r.says(M, "info")); r.shot("magnet")
    M.on = True; ok("описание пришло — качаются все файлы", until(lambda: len(r.row(M)["files"]) == 3 and r.row(M)["have"] > 0, 25), r.row(M)); r.open(M); ok("файлы видны на странице", pg.locator("[data-df]:checked").count() == 3)

    # просмотр важнее: закачка уступает и сама продолжается
    api("/torrents", {"action": "add", "link": f"http://127.0.0.1:{base + 2}/{V.hash}.torrent", "save_to_db": False}); s = socket.create_connection(("127.0.0.1", base)); s.sendall(f"GET /stream/x?link={V.hash}&index=1&play HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".encode()); s.settimeout(.5); stop = threading.Event()
    def watch():
        while not stop.is_set():
            try:
                if not s.recv(65536): return
            except OSError: pass
    threading.Thread(target=watch, daemon=True).start(); ok("закачка уступает просмотру", until(lambda: api("/downloads")["yields"] and any(x["now"] == "yields" for x in r.list()), 15), r.now(A, B, F, X, M)); ok("срока у неё нет", all(x["eta"] is None for x in r.list() if x["now"] in ("yields", "slowed")), r.list()); ok("и подпись та же", r.says(next(t for t in (A, B, F, X, M) if r.now(t) == ["yields"]), "yields")); r.home(); ok("на странице это видно", until(lambda: see("#dly").count() and L["dlyield"] in pg.inner_text("#dly"), 6)); r.shot("yield")
    stop.set(); time.sleep(.6); s.close(); V.rate = 9e9; ok("просмотр кончился — качаем дальше", until(lambda: not api("/downloads")["yields"] and sum(x["now"] == "loading" for x in r.list()) == 3, 25), [(x["title"], x["now"]) for x in r.list()]); ok("и полоса на странице убрана", until(lambda: not see("#dly").count(), 6))

    # место кончилось и появилось
    api("/conf", {"set": {"download.free": "100000 GB"}}); ok("места нет", until(lambda: any(x["why"] == "no_space" for x in r.list()), 8), r.list()); k = next(t for t in Torrent.all.values() if r.row(t).get("why") == "no_space"); r.home(); ok("на странице причина", until(lambda: L["dlwhy"]["no_space"] in pg.inner_text("#dlq"), 6), pg.inner_text("#dlq")); r.shot("nospace"); ok("смотреть при этом можно", see(f"[data-a='dlplay:{k.hash}']").count() == 1 and srv.req("GET", f"/stream/x?link={k.hash}&index=2&play", headers={"Range": "bytes=0-99999"})[2] == k.files[1][1][:100000])
    pg.fill("#link", f"http://127.0.0.1:{base + 2}/{V.hash}.torrent"); pg.keyboard.press("Enter"); pg.wait_for_selector("[data-nf='1']"); see("[data-a=dladd]").click(); ok("новую не берёт и говорит почему", until(lambda: "МБ" in msg() or "MB" in msg(), 5), msg()); ok("выбор при отказе цел", pg.locator("[data-nf='1']:checked").count() == 1); see("[data-a=dlcancel]").click()
    api("/conf", {"set": {"download.free": "1 MB"}}); ok("место появилось — само продолжилось", until(lambda: not any(x["why"] for x in r.list()) and sum(x["now"] == "loading" for x in r.list()) == 3, 15), [(x["title"], x["now"], x["why"]) for x in r.list()])

    # пауза, докачать всё, проверить файлы
    r.open(B); see(f"[data-a='dlpause:{B.hash}']").click(); ok("пауза", until(lambda: r.now(B) == ["paused"], 4)); see(f"[data-a='dlresume:{B.hash}']").click(); ok("продолжение", until(lambda: r.now(B)[0] in ("loading", "waiting"), 4), r.now(B))
    for t in Torrent.all.values(): t.rate = 40_000_000
    every = (A, B, D, E, F, X, M); ok("всё докачалось", until(lambda: all(r.row(t)["state"] in ("seed", "done") for t in every), 60), [(x["title"], x["now"], x["have"], x["size"], x["error"]) for x in r.list()])
    ok("раздаются две, остальные ждут", until(lambda: sorted(r.now(*every)) == ["seed_waiting"] * 5 + ["seeding"] * 2, 6), r.now(*every)); ok("на странице то же", r.says(next(t for t in every if r.now(t) == ["seed_waiting"]), "seed_waiting")); r.shot("done")
    good = lambda t, i: os.path.exists(r.disk(t, i)) and open(r.disk(t, i), "rb").read() == t.files[i][1]; ok("файлы целы, пометок .part нет", all(good(t, i) for t in every for i in range(3) if (t, i) != (A, 2)) and not [f for _, _, fs in os.walk(r.films) for f in fs if f.endswith(".part")], [(t.name, i) for t in every for i in range(3) if not good(t, i)])
    ok("невыбранного файла нет", not os.path.exists(r.disk(A, 2)))

    # перезапуск: сервер ещё не знает, что скачано; стереть начатое без вопроса нельзя, готовое оставить можно
    N = Torrent("Night", rate=300_000); threading.Thread(target=N.seed, args=(base + 1, lambda: True), daemon=True).start(); api("/downloads", {"action": "add", "link": f"http://127.0.0.1:{base + 2}/{N.hash}.torrent", "files": [1, 2]})
    ok("начата", until(lambda: r.row(N)["files"] and r.row(N)["files"][0]["have"] > 0, 12), r.row(N)); api("/downloads", {"action": "pause", "hash": N.hash}); api("/conf", {"set": {"download.seed_ratio": "no"}}); ok("раздача кончилась", until(lambda: r.row(E)["state"] == "done", 6)); time.sleep(1)
    srv.stop(); srv.p = C.Srv(srv.p.args[0], base, base + 1, srv.root, keep=True).p; time.sleep(2)
    pg.reload(); r.open(E); ok("после перезапуска скачанное — скачано", r.says(E, "done") and "0 %" not in pg.inner_text(f"#dlq tr[data-a='dlopen:{E.hash}']").replace("100 %", ""), r.row(E)); r.open(E); pg.focus(f"[data-a='dldel:{E.hash}']"); pg.keyboard.press("Enter"); ok("«Убрать, готовое оставить» на месте", see(f"[data-a='dlrem:{E.hash}']").count() == 1); ok("фокус на «Отменить»", until(lambda: pg.evaluate("document.activeElement.dataset.a") == "dlno", 2), pg.evaluate("document.activeElement.outerHTML")); see("[data-a=dlno]").click()
    r.open(N); pg.click("[data-df='3']"); ok("файл добавлен к стоящей, пауза цела", until(lambda: len(r.row(N)["files"]) == 3, 5) and r.now(N) == ["paused"], (msg(), r.row(N))); pg.wait_for_selector("[data-df='3']:checked"); pg.click("[data-df='1']"); pg.wait_for_selector("[data-a^='dloff:']"); r.shot("blind"); ok("начатое: сперва вопрос", len(r.row(N)["files"]) == 3 and os.path.exists(r.disk(N, 0, True))); see("[data-a=dlno]").click()
    # набор поменяли в другом окне, а эта страница видит прежний: сервер отказывает, начатое цело
    old, posted = {k: api(k) for k in ("/downloads", f"/downloads?hash={N.hash}")}, []
    def stale(q):
        k = "/downloads" + q.request.url.partition("/downloads")[2]
        if q.request.method == "POST": posted.append(q.request.post_data_json); return q.continue_()
        return q.continue_() if posted or k not in old else q.fulfill(json=old[k])
    api("/downloads", {"action": "files", "hash": N.hash, "files": [1, 3]}); until(lambda: len(r.row(N)["files"]) == 2, 5); old = {k: api(k) for k in old}; pg.route("**/downloads*", stale); pg.wait_for_selector("[data-df='2']:not(:checked)"); pg.wait_for_timeout(2300)
    ok("в другом окне файл вернули", until(lambda: api("/downloads", {"action": "files", "hash": N.hash, "files": [1, 2, 3]}).get("list"), 8)); pg.click("[data-df='3']"); see("[data-a^='dloff:']").click() if until(lambda: posted or see("[data-a^='dloff:']").count(), 3) and not posted else None
    ok("устаревший набор: понятный отказ", until(lambda: L["dlchanged"] in msg(), 5), msg()); ok("ничего не снято и не стёрто", posted and posted[0].get("was") == [1, 3] and sorted(f["id"] for f in r.row(N)["files"]) == [1, 2, 3] and os.path.exists(r.disk(N, 0, True)), (posted, r.row(N))); pg.unroute("**/downloads*"); pg.wait_for_timeout(2300)

    # диск подключился позже сервера: пока его нет, «не знаем», а не ноль
    srv.stop(); os.rename(r.films, r.films + "-disk"); srv.p = C.Srv(srv.p.args[0], base, base + 1, srv.root, keep=True).p; time.sleep(2.5); a = r.row(N); os.mkdir(r.films); time.sleep(6.5); b = r.row(N); ok("папки нет или она пустая: скачанное неизвестно", a["known"] is False and b["known"] is False, (a, b))
    pg.reload(); pg.wait_for_selector("[data-df='1']"); pg.click("[data-df='1']"); pg.wait_for_selector("[data-a^='dloff:']"); ok("и страница спрашивает", L["dlwarnq"].split("{")[0] in pg.inner_text("#dld"), pg.inner_text("#dld")); r.shot("nodisk"); see("[data-a=dlno]").click(); os.rmdir(r.films); os.rename(r.films + "-disk", r.films); ok("диск вернулся — видно, сколько скачано", until(lambda: r.row(N)["known"] and r.row(N)["have"] > 0, 9), r.row(N))

    # готовый снять — остаётся; убрать — по выбору
    r.open(A); pg.click("[data-df='1']"); ok("готовый снят", until(lambda: [f["id"] for f in r.row(A)["files"]] == [2], 5), r.row(A)); time.sleep(1.5); ok("и остался на диске", good(A, 0)); 
    again = lambda: pg.click("[data-df='1']") or until(lambda: L["dlexists"].split("{file}")[1] in msg() and A.files[0][0] in msg(), 2)  # первые секунды файл ещё убирается
    ok("выбрать снова нельзя, сказано почему", until(again, 12) and [f["id"] for f in r.row(A)["files"]] == [2] and good(A, 0), msg()); pg.wait_for_selector("[data-df='1']:not(:checked)"); r.open(A); see(f"[data-a='dldel:{A.hash}']").click(); r.shot("remove"); see(f"[data-a='dlrem:{A.hash}']").click(); ok("«Убрать» оставляет готовое", until(lambda: r.now(A) == [""], 5) and good(A, 1))
    r.open(B); see(f"[data-a='dldel:{B.hash}']").click(); see(f"[data-a='dlrem:{B.hash}:1']").click(); ok("«Стереть с диска» стирает", until(lambda: r.now(B) == [""] and not os.path.exists(r.films + "/" + B.name), 6), os.listdir(r.films)); r.home(); ok("после «Убрать» виден список", see("#dlq").count() == 1)
    ok("ошибок на странице нет", not r.errs, r.errs)


if __name__ == "__main__": sys.exit(main())

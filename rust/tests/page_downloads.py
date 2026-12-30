#!/usr/bin/env python3
"""Вкладка «Загрузки» в настоящем браузере на подставном сервере: сборка программы не нужна.

Запуск откуда угодно: python page_downloads.py [папка для снимков] [--chrome]
Страница собирается из crates/modules/page так же, как в build.rs. Ответы сервера — вся договорённость о /downloads: сперва
с новыми полями, потом без них, как у прежней сборки. Настоящий сервер проверяет page.py.
"""
import http.server, json, os, pathlib, subprocess, sys, threading, time
import texts
from playwright.sync_api import sync_playwright

PAGE = pathlib.Path(__file__).resolve().parent.parent / "crates/modules/page"
G, HASH = 1 << 30, [c * 40 for c in "abcdef123"]
EVIL = 'Реки <img src=x onerror=window.pwned=1> "\'><b>1</b>'
NEW = "9" * 40
bad = []


def ok(name, cond, extra=""):
    print("ок  " if cond else "НЕТ ", name, "" if cond else str(extra)[:900], flush=True)
    if not cond: bad.append(name)


def html():
    r = lambda n: (PAGE / n).read_text(encoding="utf-8")
    js = "var LANG={en:%s,ru:%s};\n" % tuple(json.dumps(texts.page(c), ensure_ascii=False) for c in ("en", "ru")) + r("app.js").replace("lang().then(mods).then(route);", r("downloads.js") + "lang().then(mods).then(route);")
    return r("index.html").replace("/*CSS*/", r("app.css") + r("downloads.css")).replace("/*JS*/", '"use strict";(function(){' + js + "})();").encode()


class World:
    """Состояние подставного сервера. new — есть ли новые поля и действия."""
    def __init__(self, new): self.lost = self.stays = False; self.off, self.removed = set(), None; self.cards = [HASH[1]]; self.new, self.said, self.yields, self.path, self.opened, self.info, self.slow, self.refuse, self.late = new, [], False, "/films", False, False, 0, False, 0; self.list = [
        self.one(0, "Отпуск на озере", "queue", "loading", 4, have=.6, down=5.2e6, up=4e5, peers=18, seeders=12, eta=660),
        self.one(1, EVIL, "queue", "loading", 8, have=.35, skip=4, down=3.2e6, peers=9, seeders=4, eta=1700),
        self.one(2, "Уроки гитары", "queue", "stalled", 2, have=.1, retry=1500, peers=2, why="stalled"),
        self.one(3, "Поход в горы", "queue", "waiting", 3),
        dict(self.one(4, "magnet", "queue", "info", 0), info=False),
        self.one(5, "Школьный концерт", "paused", "paused", 1, have=.5),
        self.one(6, "Сад и огород", "seed", "seeding", 1, have=1, up=8e5, given=3 * G, peers=4, finished=1798500000),
        self.one(7, "Семейный архив", "done", "done", 2, have=1, given=9 * G, finished=1798000000),
        self.one(8, "Новогодний утренник", "queue", "blocked", 1, why="missing", error="файла нет: /films/Утренник.mkv")]

    def one(self, i, title, state, now, n, have=0, skip=0, down=0, up=0, peers=0, seeders=0, eta=None, retry=None, why=None, error=None, given=0, finished=None):
        files = [{"id": k + 1, "path": f"/films/{i}/Серия {k + 1}.mkv", "size": 2 * G, "have": int(2 * G * max(0, min(1, have * (n - skip) - k + skip))), "done": have * (n - skip) >= k + 1 - skip} for k in range(n)]
        return {"hash": HASH[i], "title": title, "state": state, "now": now, "info": True, "made": have > 0 or why == "missing", "known": True, "down_speed": down, "up_speed": up, "eta": eta, "peers": peers, "seeders": seeders, "up": given, "added": 1798400000, "finished": finished,
                "loading": now == "loading", "why": why, "error": error, "retry": retry, "checking": None, "files": files[skip:], "others": [{"id": f["id"], "path": f"{i}/Серия {f['id']}.mkv", "size": f["size"]} for f in files[:skip]]}

    def show(self, h=None):
        pos, out = 0, []
        for r in self.list:
            r = dict(r, size=sum(f["size"] for f in r["files"]), have=sum(f["have"] for f in r["files"]), pos=None)
            if r["state"] in ("queue", "paused"): pos += 1; r["pos"] = pos
            if self.yields and r["now"] == "loading": r.update(now=self.yields, eta=None, **({"down_speed": 0} if self.yields == "yields" else {}))
            if h == r["hash"] and self.new: return dict(r, peer_list=[{"addr": "81.23.144.17:51413", "client": "qB <b>5</b>", "has": 1, "down_speed": 3e6, "up_speed": 0}], tracker_list=[{"host": "tracker.example.org", "state": "ok", "next": 1500}, {"host": "t.example.net:80", "state": "failed", "next": None}])
            r.pop("others")
            if not self.new:
                for k in ("now", "pos", "info", "known", "down_speed", "up_speed", "eta", "peers", "seeders", "added", "finished", "retry"): r.pop(k)
            out.append(r)
        d = {"path": self.path, "free": 412 * G if self.path else None, "list": out if self.path else []}
        return dict(d, down_speed=0 if self.yields == "yields" else 8.4e6, up_speed=1.2e6, yields=self.yields == "yields") if self.new else d

    def act(self, q):
        self.said.append(q); a, r = q["action"], next((r for r in self.list if r["hash"] == q.get("hash")), None)
        if a == "cancel": self.opened = False; return 200 if self.new else 400
        if a == "remove_all":
            mine = [h for h in self.cards if h in q.get("hashes", self.cards)]; kept = [h for h in mine if h in self.off and not q["forget"]]; gone = [h for h in mine if h not in kept]
            self.removed = {"count": len(gone), "stays": ["/films/x.mkv"] if self.stays else [], "kept": [{"hash": h, "title": next(r["title"] for r in self.list if r["hash"] == h), "lost": True, "error": "файлов нет на месте"} for h in kept]}
            self.cards = [h for h in self.cards if h not in gone]; self.list = [r for r in self.list if r["hash"] not in gone]; return 200
        if a in ("move", "files") and not self.new: return 400
        if a == "files" and set(q["was"]) != {f["id"] for f in r["files"]}: return 409
        if a == "pause": r.update(state="paused", now="paused")
        elif a == "resume": r.update(state="queue", now="waiting")
        elif a == "remove" and self.lost and not q.get("forget"): return 409
        elif a == "remove": self.list.remove(r); return 500 if self.stays else 200
        elif a == "move":
            i = self.list.index(r); self.list.insert({"top": 0, "up": max(0, i - 1), "down": i + 1}[q["to"]], self.list.pop(i))
        elif a == "files" and len(q["files"]) > len(r["files"]):
            for f in [f for f in r["others"] if f["id"] in q["files"]]: r["others"].remove(f); r["files"].append(dict(f, have=0, done=False)); r["files"].sort(key=lambda f: f["id"])
        elif a == "files": r["others"] += [f for f in r["files"] if f["id"] not in q["files"]]; r["files"] = [f for f in r["files"] if f["id"] in q["files"]]
        elif a == "add" and r:
            for f in [f for f in r["others"] if f["id"] in q["files"]]: r["others"].remove(f); r["files"].append(dict(f, have=0, done=False)); r["files"].sort(key=lambda f: f["id"])
        elif a == "add": self.list.insert(6, dict(self.one(3, "Зимняя рыбалка", "queue", "waiting", len(q.get("files") or [1] * 6)), hash=NEW))
        return 200


def serve(world, port):
    page = html()

    class H(http.server.BaseHTTPRequestHandler):
        def log_message(self, *a): pass
        def send(self, d, code=200, kind="application/json"):
            b = d if isinstance(d, bytes) else json.dumps(d).encode(); self.send_response(code); self.send_header("Content-Type", kind); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
        def do_GET(self):
            w, p = world[0], self.path
            if p == "/": return self.send(page, kind="text/html; charset=utf-8")
            if p.startswith("/downloads"): d = w.show(p.partition("hash=")[2] or None); time.sleep(w.late); return self.send(d)
            if p.startswith("/state"): return self.send({"torrents": [], "rev": "1", "cache": None, "mem": 9 << 20})
            if p == "/modules": return self.send({"modules": [{"id": "viewed", "enabled": True, "state": "running", "settings": []}], "offer_password": False})
            if p == "/conf": return self.send({"items": [{"key": "download." + k, "value": v, "default": v, "source": "default", "apply": "now", "edit": True} for k, v in (("path", w.path or ""), ("active", "3"), ("seeds", "3"), ("max", "no"))] if w.new else []})
            self.send({}, 404)
        def do_POST(self):
            w, b = world[0], self.rfile.read(int(self.headers.get("Content-Length", 0)))
            if self.path == "/torrent/upload": w.said.append({"upload": b"save" in b}); w.opened = w.info = True; return self.send({"hash": NEW, "title": "Зимняя рыбалка"})
            q = json.loads(b or b"{}")
            if self.path == "/downloads" and w.refuse: w.said.append(q); return self.send({"error": "не хватает места"}, 507)
            if self.path == "/downloads": time.sleep(w.slow); code = w.act(q); return self.send(dict(w.show(), removed=w.removed) if q["action"] == "remove_all" else w.show() if code == 200 else {"error": "unknown action", "lost": w.lost, **({"error": "файл не стёрт: /films/x.mkv", "stays": "/films/x.mkv"} if code == 500 else {})}, code)
            if self.path == "/viewed": return self.send([{"file_index": 1}] if q["hash"] == HASH[0] else [])
            if self.path == "/torrents":
                files = lambda n: [{"id": k + 1, "path": f"x/Серия {k + 1}.mkv", "length": 2 * G} for k in range(n)]
                name = lambda h: next((r["title"] for r in w.list if r["hash"] == h), "Без загрузки")
                if q["action"] == "list": return self.send([{"hash": h, "title": name(h), "stat": 3, "torrent_size": 16 * G, "file_stats": files(8)} for h in w.cards])
                w.said.append(q)
                if q["action"] == "rem": w.cards = [h for h in w.cards if h != q["hash"]]; return self.send({})
                if q["action"] == "add": w.opened = True; return self.send({"hash": NEW, "title": "Зимняя рыбалка", "stat": 1})
                return self.send({"hash": NEW, "title": "Зимняя рыбалка", "file_stats": files(40) if w.info else []})
            self.send({}, 404)
    s = http.server.ThreadingHTTPServer(("127.0.0.1", port), H); threading.Thread(target=s.serve_forever, daemon=True).start(); return f"http://127.0.0.1:{s.server_address[1]}"


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]; shots = args[0] if args else None
    if shots: os.makedirs(shots, exist_ok=True)
    only = [int(a[7:]) for a in sys.argv if a.startswith("--only=")]
    if not only:  # ПК и телефон — рядом, каждый со своим сервером и браузером
        return max([p.wait() for p in [subprocess.Popen([sys.executable, "-X", "utf8", *sys.argv, f"--only={w}"]) for w in (1200, 390)]])
    world = [World(True)]; url = serve(world, 0)
    with sync_playwright() as p:
        br = p.chromium.launch(**({"channel": "chrome"} if "--chrome" in sys.argv else {}))
        for wide in only:
            world[0] = World(True); page(br, url, world, wide, shots)
            world[0] = World(False); old(br, url, world, wide, shots)
            world[0] = World(True); card(br, url, world, wide, shots)
            every(br, url, world, wide, shots)
        br.close()
    print("не прошло:", len(bad), bad if bad else ""); return 1 if bad else 0


def tab(br, w):
    c = br.new_context(viewport={"width": w, "height": 900 if w > 800 else 800}, locale="ru-RU", device_scale_factor=2, **({} if w > 800 else {"has_touch": True, "is_mobile": True})); pg = c.new_page(); pg.errs = []
    pg.on("pageerror", lambda e: pg.errs.append(str(e))); pg.set_default_timeout(6000); return pg


def over(pg): return pg.evaluate("document.documentElement.scrollWidth-document.documentElement.clientWidth")


def page(br, url, world, wide, shots):
    w, big, n = world[0], wide > 800, "ПК: " if wide > 800 else "телефон: "; pg = tab(br, wide); see = lambda s: pg.locator(s + ":visible")
    shot = lambda k: shots and pg.screenshot(path=f"{shots}/{'pc' if big else 'phone'}-{k}.png")
    def last(a): return next((q for q in reversed(w.said) if q.get("action") == a), None)
    def said(a, **k):
        for _ in range(40):
            q = last(a)
            if q and all(q.get(x) == v for x, v in k.items()): return True
            pg.wait_for_timeout(50)
    back = lambda: None if big else see("[data-a=back]").click()
    pg.goto(url); see("[data-a=dlpage]").click(); pg.wait_for_selector("#dlq"); see(f"[data-a='dlopen:{HASH[0]}']").first.wait_for()
    t = pg.inner_text("#dlv"); ok(n + "строки и состояния", all(s in t for s in ("качается", "нет данных, попробуем через 25 мин", "ищем описание", "пауза", "раздаётся, отдано 3 ГБ", "Файлы пропали с диска")) and "undefined" not in t and "NaN" not in t, t)
    ok(n + "чужое название — только текст", EVIL in t and not pg.evaluate("window.pwned")); ok(n + "не шире экрана, шапка в одну строку", over(pg) <= 0 and pg.locator("header").bounding_box()["height"] < 64, over(pg)); shot("list")
    ok(n + "итог внизу", "67 Мбит/с, без предела" in pg.inner_text("#dlb") and (not big or "3 из 3" not in pg.inner_text("#dlb") and "2 из 3" in pg.inner_text("#dlb")), pg.inner_text("#dlb"))
    if big: see("[data-a='dlfl:wait']").click()
    else: pg.select_option("#dlfs", "wait")
    ok(n + "фильтр «Ждут»", pg.locator("#dlq tbody tr").count() == 3)
    if big: see("[data-a='dlfl:all']").click()
    else: pg.select_option("#dlfs", "all")
    # подробности и порядок
    see(f"[data-a='dlopen:{HASH[1]}']").first.click(); pg.wait_for_selector("[data-df='1']"); ok(n + "галочки: выбранные и нет", [pg.is_checked(f"[data-df='{i}']") for i in (1, 4, 5, 8)] == [False, False, True, True]); shot("files"); ok(n + "адрес помнит раздачу", pg.url.endswith("#downloads/" + HASH[1]))
    e = pg.query_selector("[data-df='6']"); pg.wait_for_timeout(2600); ok(n + "опрос не пересоздаёт галочки", e.evaluate("e=>e.isConnected"))
    see("[data-a='dltab:peers']").click(); ok(n + "пиры", "81.23.144.17:51413" in pg.inner_text("#dld") and not pg.locator("#dld td b").count()); shot("peers")
    see("[data-a='dltab:track']").click(); ok(n + "трекеры", "не отвечает" in pg.inner_text("#dld") and "25 мин" in pg.inner_text("#dld")); see("[data-a='dltab:about']").click(); ok(n + "сведения", "/films/1" in pg.inner_text("#dld")); see("[data-a='dltab:files']").click()
    see(f"[data-a='dlmove:top:{HASH[1]}']").click(); ok(n + "«В начало»", said("move", hash=HASH[1], to="top")); pg.wait_for_selector(f"[data-a='dlmove:top:{HASH[1]}'][disabled]")
    see(f"[data-a='dlmove:down:{HASH[1]}']").click(); ok(n + "«Ниже»", said("move", to="down"))
    see(f"[data-a='dlpause:{HASH[1]}']").click(); see(f"[data-a='dlresume:{HASH[1]}']").click(); ok(n + "пауза и продолжение", said("pause") and said("resume"))
    # файлы на ходу
    pg.click("[data-df='2']"); ok(n + "добавить файл: весь набор", said("files", hash=HASH[1]) and sorted(last("files")["files"]) == [2, 5, 6, 7, 8], last("files")); w.said.clear(); pg.wait_for_selector("[data-df='2']:checked"); pg.wait_for_timeout(300)
    # в другой вкладке набор уже поменяли: сервер отказывает, страница перечитывает
    w.late = 9; pg.wait_for_timeout(100); r1 = w.list[1]; f8 = r1["files"].pop(); r1["others"].append(f8); pg.click("[data-df='3']"); w.late = 0; pg.wait_for_selector("#msg:has-text('в другом окне')"); pg.wait_for_selector("[data-df='8']:not(:checked)"); ok(n + "устаревший набор: отказ, список перечитан", {f["id"] for f in r1["files"]} == {2, 5, 6, 7} and not pg.is_checked("[data-df='3']"), [f["id"] for f in r1["files"]]); r1["others"].remove(f8); r1["files"].append(f8); pg.wait_for_selector("[data-df='8']:checked"); w.said.clear()
    pg.click("[data-df='6']"); pg.wait_for_selector("[data-a^='dloff:']"); ok(n + "недокачанный: сперва вопрос", not last("files") and pg.is_checked("[data-df='6']")); shot("warn"); see("[data-a^='dloff:']").click(); ok(n + "и только потом снимаем", said("files") and 6 not in last("files")["files"])
    pg.wait_for_timeout(300); done = next(f["id"] for f in w.list[1]["files"] if f["done"]); pg.click(f"[data-df='{done}']"); pg.wait_for_selector("#msg:has-text('остался на диске')"); ok(n + "готовый: снят без стирания", done not in last("files")["files"] and not last("files").get("erase"))
    back(); see(f"[data-a='dlopen:{HASH[5]}']").first.click(); pg.wait_for_selector("[data-df='1']"); k = len(w.said); pg.click("[data-df='1']"); pg.wait_for_selector("#msg:has-text('Хотя бы один')"); ok(n + "последний файл не снять", pg.is_checked("[data-df='1']") and len(w.said) == k, w.said[k:])
    # просмотр
    back(); see(f"[data-a='dlplay:{HASH[0]}']").first.click(); pg.wait_for_selector("#player video", state="attached"); src = pg.locator("#player").inner_text(); ok(n + "«Смотреть»: первая непросмотренная", "Серия 2.mkv" in src, src); see("[data-a=stopplay]").click()
    see(f"[data-a='dlplay:{HASH[5]}']").first.click(); pg.wait_for_selector("#player video", state="attached"); src = pg.locator("#player").inner_text(); ok(n + "«Смотреть» у другой: её отметки и её файл", "Серия 1.mkv" in src, src); pg.evaluate("window.isSecureContext&&(navigator.clipboard.writeText=s=>{window.took=s;return Promise.resolve()})"); see("[data-a='copy:1']").click(); ok(n + "«Ссылка» в плеере — на то, что играет", HASH[5] in (pg.evaluate("window.took") or ""), pg.evaluate("window.took")); see("[data-a=stopplay]").click()
    # медленный сервер: два щелчка подряд и поздний ответ опроса
    r = next(x for x in w.list if x["hash"] == HASH[3]); w.slow = .4; see(f"[data-a='dlopen:{HASH[3]}']").first.click(); pg.wait_for_selector("[data-df='1']"); pg.click("[data-df='1']"); pg.click("[data-df='2']"); pg.wait_for_timeout(1300); ok(n + "две галочки подряд сняты обе", [f["id"] for f in r["files"]] == [3], r["files"])
    w.slow = 0; w.late = 1.2; pg.wait_for_timeout(2300); pg.click("[data-df='1']"); pg.wait_for_selector("[data-df='1']:checked"); hold = [pg.is_checked("[data-df='1']") or pg.wait_for_timeout(200) for _ in range(12) if not pg.wait_for_timeout(120)]; w.late = 0; ok(n + "поздний ответ опроса не откатывает сделанное", all(hold), hold); back()
    # новая раздача
    pg.goto(url + "/#downloads"); pg.wait_for_selector("#dlq"); pg.fill("#link", "кино"); pg.keyboard.press("Enter"); pg.wait_for_selector("#msg:has-text('не ссылка')"); pg.fill("#link", "magnet:?xt=urn:btih:" + NEW); pg.keyboard.press("Enter"); pg.wait_for_selector("[data-a='dladd:all']"); ok(n + "ссылка: пока без записи в «Раздачи»", last("add")["save_to_db"] is False); w.info = True; pg.wait_for_selector("[data-nf='1']"); shot("new")
    see("[data-a=dlcancel]").click(); ok(n + "«Отмена» закрывает раздачу", said("cancel", hash=NEW)); pg.fill("#link", "magnet:?xt=urn:btih:" + NEW); pg.keyboard.press("Enter"); pg.wait_for_selector("[data-nf='1']"); see("[data-a=dlmark]").click(); ok(n + "«Ничего»: качать нечего", pg.is_disabled("[data-a=dladd]")); pg.check("[data-nf='2']"); pg.evaluate("document.querySelector('.nf').scrollTop=600"); pg.check("[data-nf='30']"); pg.uncheck("[data-nf='30']"); pg.wait_for_timeout(2300); ok(n + "список файлов не прыгает к началу", pg.evaluate("document.querySelector('.nf').scrollTop") > 300); pg.check("[data-nf='3']"); w.refuse = True; see("[data-a=dladd]").click(); pg.wait_for_selector("#msg:has-text('не хватает места')"); w.refuse = False; ok(n + "отказ сервера не теряет выбор", pg.is_checked("[data-nf='3']") and not pg.is_checked("[data-nf='1']")); see("[data-a=dladd]").click(); ok(n + "качаем выбранное, по той же ссылке", said("add", files=[2, 3], link="magnet:?xt=urn:btih:" + NEW), last("add")); pg.wait_for_selector(f"[data-a='dlopen:{NEW}']")
    pg.set_input_files("#file", {"name": "a.torrent", "mimeType": "", "buffer": b"d1:ae"}); pg.wait_for_selector("[data-nf='1']"); ok(n + "файл .torrent: тоже без записи", {"upload": False} in w.said); see("[data-a=home]").click(); ok(n + "ушли со вкладки — раздача закрыта", said("cancel"))
    pg.go_back(); pg.wait_for_selector("#dlq")
    # уступает просмотру, убрать, пусто
    w.yields = "slowed"; pg.wait_for_selector("#dlq >> text=Качается медленнее: идёт просмотр"); shot("slowed"); ok(n + "видно, что закачка идёт медленнее", see("#dly").count() == 0 and over(pg) <= 0)
    w.yields = "yields"; pg.wait_for_selector("#dly:not([hidden])"); pg.wait_for_selector("#dlq >> text=Пауза: идёт просмотр"); shot("yield"); ok(n + "видно, что закачка уступает", over(pg) <= 0); w.yields = False
    see(f"[data-a='dlopen:{HASH[7]}']").first.click(); pg.focus(f"[data-a='dldel:{HASH[7]}']"); pg.keyboard.press("Enter"); pg.wait_for_selector("[data-a=dlno]"); at = lambda: pg.evaluate("document.activeElement.getAttribute('data-a')"); ok(n + "клавиатура: фокус на «Отменить», потом снова на «Убрать»", at() == "dlno" and not pg.keyboard.press("Enter") and not pg.wait_for_timeout(200) and at() == f"dldel:{HASH[7]}", at()); pg.keyboard.press("Enter"); see(f"[data-a='dlrem:{HASH[7]}']").click(); ok(n + "«Убрать» оставляет готовое", said("remove", hash=HASH[7], erase=False)); pg.wait_for_selector(f"[data-a='dlopen:{HASH[7]}']", state="detached"); ok(n + "после «Убрать» виден список", see("#dlq").count() == 1)
    # диск отключён: стереть нечего, убрать можно только из списка
    w.lost = True; see(f"[data-a='dlopen:{HASH[8]}']").first.click(); see(f"[data-a='dldel:{HASH[8]}']").click(); see(f"[data-a='dlrem:{HASH[8]}:1']").click(); pg.wait_for_selector(f"[data-a='dlforget:{HASH[8]}']"); shot("lost"); ok(n + "без диска: сказано, раздача в списке", "нет на месте, диск не подключён" in see(".box").first.inner_text() and over(pg) <= 0 and any(r["hash"] == HASH[8] for r in w.list))
    see(f"[data-a='dlforget:{HASH[8]}']").click(); pg.wait_for_selector(f"[data-a='dlopen:{HASH[8]}']", state="detached"); ok(n + "без диска: убрана только из списка", said("remove", hash=HASH[8], forget=True)); w.lost = False
    # окно сузили — остаёмся в списке, а не в подробностях, которых не открывали
    if big: see("[data-a='dlfl:all']").click(); pg.set_viewport_size({"width": 390, "height": 800}); pg.wait_for_timeout(2300); ok(n + "узкое окно: виден список", see("#dlq").count() == 1); pg.set_viewport_size({"width": wide, "height": 900})
    # докачалась под фильтром «Качаются»: выбор прежний
    if big:
        see("[data-a='dlfl:load']").click(); h = pg.locator("#dlq .cur [data-dl]").get_attribute("data-dl"); next(x for x in w.list if x["hash"] == h).update(state="done", now="done"); pg.wait_for_selector(f"#dlq [data-dl='{h}']", state="detached"); ok(n + "докачалась: подробности прежние", pg.locator(f"[data-a='dldel:{h}']").count() == 1); see("[data-a='dlfl:all']").click()
        pg.focus("#dlq tbody tr:nth-child(2) .nm button"); pg.keyboard.press("Enter"); pg.wait_for_timeout(400); ok(n + "клавиатура: фокус остаётся на строке", (pg.evaluate("document.activeElement.getAttribute('data-a')") or "").startswith("dlopen:"))
    pg.evaluate("document.documentElement.className='dark'"); shot("dark"); w.path = None; pg.wait_for_selector("[data-a=dlset]:has-text('Указать папку')"); ok(n + "нет папки — сказано, что делать", True); shot("nodir")
    # место под четвёртую вкладку в шапке
    pg.set_viewport_size({"width": wide if big else 360, "height": 800}); ok(n + "четыре вкладки помещаются в шапке", pg.locator(".tab").count() == 4 and over(pg) <= 0 and pg.locator("header").bounding_box()["height"] < 64, over(pg))
    ok(n + "ошибок на странице нет", not pg.errs, pg.errs); pg.context.close()


def old(br, url, world, wide, shots):
    n = "прежний сервер, " + ("ПК: " if wide > 800 else "телефон: "); w = world[0]; pg = tab(br, wide); pg.goto(f"{url}/#downloads/{HASH[1]}"); pg.wait_for_selector("[data-df='1']"); t = pg.inner_text("#dlv")
    ok(n + "без новых полей работает", "undefined" not in t and "NaN" not in t and "качается" in t, t); ok(n + "кнопок порядка, пиров и трекеров нет", not pg.locator("[data-a^='dlmove:'],[data-a='dltab:peers'],[data-a='dltab:track']").count()); ok(n + "добавить файл можно, снять нельзя", pg.is_enabled("[data-df='1']") and pg.is_disabled("[data-df='5']")); pg.click("[data-df='1']"); pg.wait_for_selector("[data-df='1']:checked"); ok(n + "ошибок нет", not pg.errs and over(pg) <= 0, pg.errs)
    if shots: pg.screenshot(path=f"{shots}/{'pc' if wide > 800 else 'phone'}-old.png")
    pg.context.close()


def card(br, url, world, wide, shots):
    """«Удалить» на странице раздачи: вопрос про файлы, только если они есть."""
    w, big = world[0], wide > 800; n = ("ПК" if big else "телефон") + ", удаление: "; w.cards = [*HASH[:1], *HASH[2:], NEW]; pg = tab(br, wide); see = lambda s: pg.locator(s + ":visible")
    shot = lambda k: shots and pg.screenshot(path=f"{shots}/{'pc' if big else 'phone'}-{k}.png")
    did = lambda: [(q["action"], q.get("erase"), q.get("forget")) for q in w.said if q.get("action") in ("remove", "rem")]
    text = lambda: see(".c .box").first.inner_text()

    def ask(h, first=True):
        w.said.clear(); pg.goto(f"{url}/#{h}"); pg.reload(); see("[data-a=del]").wait_for(); pg.wait_for_timeout(300); see("[data-a=del]").click()
        if first: see("[data-a='delgo:wipe']").wait_for()

    def gone(h, want):
        for _ in range(40):
            if h not in w.cards: break
            pg.wait_for_timeout(50)
        pg.wait_for_timeout(200); return did() == want and not see("[data-a=del]").count()

    a, seed, part, plain, off = HASH[0], HASH[6], HASH[5], HASH[3], HASH[7]
    ask(a); t = text(); ok(n + "есть и готовое, и недокачанное: сказано", "Отпуск на озере" in t and "4.8 ГБ" in t.replace(",", ".") and "Недокачанные файлы сотрутся" in t and "готовые файлы оставить" in t, t)
    ok(n + "до ответа ничего не удалено, фокус на «Отменить», не шире экрана", not did() and pg.evaluate("document.activeElement.getAttribute('data-a')") == "delno" and over(pg) <= 0); shot("delete-part")
    pg.wait_for_timeout(2300); ok(n + "опрос вопрос не закрывает", see("[data-a='delgo:wipe']").count() == 1)
    see("[data-a=delno]").click(); ok(n + "«Отменить»: всё на месте", not see(".c .box").count() and not did() and a in w.cards)
    see("[data-a=del]").click(); see("[data-a='delgo:wipe']").click(); ok(n + "вместе с файлами: сперва загрузка, потом раздача", gone(a, [("remove", True, False), ("rem", None, None)]), did())
    ask(seed); t = text(); ok(n + "всё скачано: про недокачанное не пишем", "Недокачанные" not in t and "Удалить, файлы оставить" in t, t); shot("delete")
    see("[data-a='delgo:keep']").click(); ok(n + "файлы оставить", gone(seed, [("remove", False, False), ("rem", None, None)]) and "остались на диске" in pg.inner_text("#msg"), did())
    ask(part); ok(n + "готовых файлов нет: «оставить» не обещаем", not see("[data-a='delgo:keep']").count() and "Недокачанные файлы сотрутся" in text(), text())
    ask(plain, False); pg.wait_for_selector("text=Точно удалить?"); pg.wait_for_timeout(400); ok(n + "на диске пусто: вопроса про файлы нет", not see(".c .box").count() and not did()); see("[data-a=del]").click(); ok(n + "и загрузка отменяется тоже", gone(plain, [("remove", False, False), ("rem", None, None)]), did())
    r = next(r for r in w.list if r["hash"] == HASH[2]); r["known"] = False; [f.update(have=0, done=False) for f in r["files"]]; ask(HASH[2]); ok(n + "неизвестно, сколько скачано: спрашиваем", "пока неизвестно" in text() and see("[data-a='delgo:keep']").count() == 1, text())
    ask(HASH[8]); ok(n + "файлы пропали: спрашиваем", "пока неизвестно" in text(), text())
    w.lost = True; ask(off); see("[data-a='delgo:wipe']").click(); see("[data-a='delgo:list']").wait_for(); ok(n + "диск отключён: раздача на месте", did() == [("remove", True, False)] and off in w.cards and "диск не подключён" in text(), did()); shot("delete-lost"); w.said.clear()
    see("[data-a='delgo:list']").click(); ok(n + "диск отключён: только из списка", gone(off, [("remove", False, True), ("rem", None, None)]), did()); w.lost = False
    bad4 = next(r for r in w.list if r["hash"] == HASH[4]); bad4.update(error="такой файл уже есть", why="error", now="blocked", made=False); ask(HASH[4], False); pg.wait_for_selector("text=Точно удалить?"); pg.wait_for_timeout(400); ok(n + "на диске чужой файл, а не наш: вопроса нет", not see(".c .box").count() and not did())
    w.stays = True; ask(HASH[8]); see("[data-a='delgo:wipe']").click(); ok(n + "файл не стёрся: сказано, раздача удалена", gone(HASH[8], [("remove", True, False), ("rem", None, None)]) and "не стёрт" in pg.inner_text("#msg"), (did(), pg.inner_text("#msg"))); w.stays = False
    # вопрос открыт, и тут докачался первый файл: на месте «Отменить» не появляется «стереть»
    r = next(r for r in w.list if r["hash"] == HASH[5]); ask(HASH[5]); at = see("[data-a=delno]").bounding_box(); r["files"][0].update(have=2 * G, done=True); see("[data-a='delgo:keep']").wait_for(); under = pg.evaluate("([x,y])=>{const e=document.elementFromPoint(x,y).closest('[data-a]');return e&&e.getAttribute('data-a')}", [at["x"] + at["width"] / 2, at["y"] + at["height"] / 2]); ok(n + "докачался при вопросе: на месте «Отменить» нет «стереть»", under != "delgo:wipe", under)
    w.slow = .5; see("[data-a='delgo:keep']").click(); ok(n + "нажали: кнопок больше нет, второй раз не нажать", not see(".c .box").count()); w.slow = 0; ok(n + "и раздача удалена", gone(HASH[5], [("remove", False, False), ("rem", None, None)]), did())
    # загрузку добавили с другого устройства между двумя нажатиями: страница о ней ещё не знает
    w.list = []; pg.reload(); ask(NEW, False); pg.wait_for_selector("text=Точно удалить?"); pg.wait_for_timeout(400); w.list = [dict(w.one(0, "Зимняя рыбалка", "done", "done", 1, have=1), hash=NEW)]; see("[data-a=del]").click(); see("[data-a='delgo:wipe']").wait_for(); ok(n + "успело скачаться: всё равно спрашиваем", not did(), did())
    w.list = []; pg.reload(); ask(NEW, False); pg.wait_for_timeout(400); see("[data-a=del]").click(); ok(n + "загрузки нет: только раздача", gone(NEW, [("rem", None, None)]), did())
    ok(n + "ошибок на странице нет", not pg.errs, pg.errs); pg.context.close()


def every(br, url, world, wide, shots):
    """«Удалить все раздачи» в настройках: один вопрос на всех, отключённый диск остальным не мешает."""
    big = wide > 800; n = ("ПК" if big else "телефон") + ", удалить все: "; pg = tab(br, wide); see = lambda s: pg.locator(s + ":visible"); note = lambda: pg.inner_text("#msg")
    shot = lambda k: shots and pg.screenshot(path=f"{shots}/{'pc' if big else 'phone'}-{k}.png")

    def start(cards, **o):
        w = world[0] = World(True); w.cards = list(cards); [setattr(w, k, v) for k, v in o.items()]
        pg.goto(url + "/#settings"); pg.reload(); see("[data-a='grp:danger']").wait_for(); pg.wait_for_timeout(400)
        if not see("[data-a=wipe]").count(): see("[data-a='grp:danger']").click()
        see("[data-a=wipe]").click(); return w
    known = lambda w: [q.get("known") for q in w.said if q.get("action") == "remove_all"]
    did = lambda w: [(q["action"], q.get("erase"), q.get("forget"), q.get("hashes")) for q in w.said if q.get("action") in ("remove", "rem", "wipe", "remove_all")]
    text = lambda: see(".c .box").first.inner_text()

    w = start([*HASH[:1], HASH[3], HASH[6], HASH[7], NEW]); see("[data-a='wipego:wipe']").wait_for(); t = text().replace(",", ".")
    ok(n + "сказано, у скольких есть файлы и сколько места", "У 3 из них" in t and "11 ГБ" in t and "Недокачанные файлы сотрутся" in t and "готовые файлы оставить" in t, t)
    ok(n + "до ответа ничего не удалено, фокус на «Отменить», не шире экрана", not did(w) and pg.evaluate("document.activeElement.getAttribute('data-a')") == "delno" and over(pg) <= 0, over(pg)); see(".c .box").first.scroll_into_view_if_needed(); shot("wipe-ask")
    ok(n + "выделено «оставить»", "p" in see("[data-a='wipego:keep']").get_attribute("class").split())
    pg.wait_for_timeout(2300); ok(n + "опрос вопрос не закрывает", see("[data-a='wipego:wipe']").count() == 1)
    see("[data-a=delno]").click(); ok(n + "«Отменить»: всё на месте", not see(".c .box").count() and not did(w) and len(w.cards) == 5)
    see("[data-a=wipe]").click(); w.slow = .5; see("[data-a='wipego:keep']").click(); ok(n + "пока удаляем, второй раз не нажать", see("[data-a=wipe]").is_disabled() and not see(".c .box").count())
    pg.wait_for_function("!document.querySelector('[data-a=wipe]').disabled"); ok(n + "файлы оставить: один запрос", did(w) == [("remove_all", False, False, None)] and not w.cards and "остались на диске" in note(), (did(w), note())); ok(n + "сказано, о каких загрузках спросили", sorted(known(w)[0]) == sorted([*HASH[:1], HASH[3], HASH[6], HASH[7]]) and len(known(w)) == 1, known(w))
    ok(n + "чужие загрузки не тронуты", [r["hash"] for r in w.list] == [HASH[i] for i in (1, 2, 4, 5, 8)])
    w = start([HASH[6]]); see("[data-a='wipego:wipe']").wait_for(); ok(n + "всё скачано: про недокачанное не пишем", "Недокачанные" not in text(), text()); see("[data-a='wipego:wipe']").click(); pg.wait_for_function("document.querySelector('#msg').textContent==='Удалено'"); ok(n + "вместе с файлами", did(w) == [("remove_all", True, False, None)], did(w))
    w = start([HASH[5]]); see("[data-a='wipego:wipe']").wait_for(); ok(n + "готовых нет: «оставить» не обещаем", not see("[data-a='wipego:keep']").count())
    w = start([HASH[8], HASH[6]]); see("[data-a='wipego:wipe']").wait_for(); ok(n + "сколько скачано, неизвестно: так и пишем", "пока неизвестно" in text(), text())
    w = start([HASH[3], NEW]); pg.wait_for_selector("text=Точно удалить?"); pg.wait_for_timeout(400); ok(n + "на диске пусто: вопроса про файлы нет", not see(".c .box").count() and not did(w)); see("[data-a=wipe]").click(); pg.wait_for_timeout(400); ok(n + "и удалено", did(w) == [("remove_all", False, False, None)] and not w.cards, did(w))
    # диск одной отключён, у другой не стёрся файл; название с разметкой остаётся текстом
    w = start([HASH[1], HASH[6], HASH[7]], off={HASH[1]}, stays=True); see("[data-a='wipego:wipe']").click(); see("[data-a='wipego:list']").wait_for(); t = text()
    ok(n + "диск отключён: итог и что осталось", "Удалено раздач: 2" in t and EVIL in t and "диск не подключён" in t and "/films/x.mkv" in t and w.cards == [HASH[1]] and not pg.evaluate("window.pwned"), t); ok(n + "итог не шире экрана", over(pg) <= 0, over(pg)); see(".c .box").first.scroll_into_view_if_needed(); shot("wipe-lost")
    w.said.clear(); w.stays = False; w.cards.append(NEW); see("[data-a='wipego:list']").click(); pg.wait_for_timeout(500); ok(n + "убрать из списка — только названные", did(w) == [("remove_all", False, True, [HASH[1]])] and w.cards == [NEW] and not see(".c .box").count(), (did(w), w.cards))
    w = start([HASH[6]]); see("[data-a='wipego:wipe']").wait_for(); w.refuse = True; see("[data-a='wipego:wipe']").click(); pg.wait_for_timeout(400); ok(n + "сервер отказал: сказано, кнопка снова работает", "не хватает места" in note() and see("[data-a=wipe]").is_enabled() and w.cards == [HASH[6]], note())
    ok(n + "ошибок на странице нет", not pg.errs, pg.errs); pg.context.close()


if __name__ == "__main__": sys.exit(main())

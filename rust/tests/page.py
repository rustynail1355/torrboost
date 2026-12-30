#!/usr/bin/env python3
"""Веб-страница в настоящем браузере и на настоящем сервере со своей раздачей.

Запуск на стенде: ~/venv/bin/python <этот файл> bin/<сборка> [папка для снимков]
ПК (1200) и телефон (390): добавление, файлы, просмотр, проверка скорости, настройки, отмена, сброс, перезапуск,
языки, кнопка «Назад», чужие названия, запросы наружу. Модули, которых в сборке нет, проверяются с подменёнными
ответами. Страница открывается по имени http://nas, а не localhost: только так браузер ведёт себя, как дома.
"""
import base64, http.server, json, os, re, shutil, subprocess, sys, tempfile, threading, time, urllib.parse as U
sys.path.insert(0, os.getcwd())
import compare as C
from playwright.sync_api import sync_playwright

PORT, PEERS, C.TRACK_PORT = 18310, 18311, 18312
URL, bad, outside = f"http://nas:{PORT}", [], set()
EVIL = 'Кино <img src=x onerror=window.pwned=1> "\'><b>1</b>'
JS = {"Content-Type": "application/json"}


def ok(name, cond, extra=""):
    print("ок  " if cond else "НЕТ ", name, "" if cond else str(extra)[:700], flush=True)
    if not cond: bad.append(name)


class Api:
    """Запросы программы, а не браузера."""
    def __init__(self, port): self.port = port
    def __call__(self, m, p, b=None, **h): return C.Srv.req(self, m, p, b, {**(JS if b is not None else {}), **h})
    def json(self, m, p, b=None): return json.loads(self(m, p, b)[2])


api = Api(PORT)


def main():
    binary, shots = os.path.abspath(sys.argv[1]), sys.argv[2] if len(sys.argv) > 2 else None
    if shots: os.makedirs(shots, exist_ok=True)
    root = tempfile.mkdtemp(prefix="webpage-"); os.makedirs(root + "/cfg/lang")
    json.dump({"_": "Deutsch", "add": "Hinzufügen", "torrents": "<b>Torrents</b>", "units": ["<b>B</b>"] * 5}, open(root + "/cfg/lang/de.json", "w"))
    open(root + "/cfg/torrserver.conf", "w").write("[speed]\nmax = 20 Mbit\nuntil 5 min = 15 Mbit\nthen = 10 Mbit\n[urgent]\ndelay = 9 h\n")
    open(root + "/t.torrent", "wb").write(C.TORRENT)
    track = http.server.ThreadingHTTPServer(("127.0.0.1", C.TRACK_PORT), C.Track); threading.Thread(target=track.serve_forever, daemon=True).start()
    srv = C.Srv(binary, PORT, PEERS, root)
    try:
        with sync_playwright() as p:
            br = p.chromium.launch(args=["--host-resolver-rules=MAP nas 127.0.0.1"])
            first(br, binary, shots); api("POST", "/password", {"decline": True})
            http_part(); speed_part(); checking(br, shots); stored(br); unsaved(br, root, shots); strange(br); adding(br, root, shots)
            have = {m["id"] for m in api.json("GET", "/modules")["modules"]}
            if "search_torznab" in have: servers(br, shots)
            if "sitefilter" in have: lists(br)
            more(br, shots, "viewed" in have)
            if "tmdb" in have: posters(br, root, shots)
            downloads(br, root, shots); desktop(br, root, shots); phone(p, br, shots); manual(p, br, shots); faked(br, shots)
            srv.stop(); conffile(br, binary, shots); br.close()
    finally:
        srv.stop(); track.shutdown()
        if bad: print(open(root + "/out.log").read()[-2000:])
        shutil.rmtree(root, ignore_errors=True)
    ok("со страницы нет запросов наружу", not outside, outside)
    print("не прошло:", len(bad), bad if bad else "")
    return 1 if bad else 0


def http_part():
    r = api("GET", "/", **{"Accept-Encoding": "gzip"}); tag = r[1].get("etag", "")
    ok("страница сжата заранее, не больше 72 КБ", r[1].get("content-encoding") == "gzip" and len(r[2]) <= 72 << 10, r[1]); print("      размер:", len(r[2]), "байт")
    ok("повторный заход — 304 без тела", (lambda x: x[0] == 304 and not x[2])(api("GET", "/", **{"Accept-Encoding": "gzip", "If-None-Match": tag})))
    ok("без gzip — тот же HTML", api("GET", "/")[2].startswith(b"<!DOCTYPE html>") and api("GET", "/", **{"Accept-Encoding": "gzip;q=0"})[2].startswith(b"<!DOCTYPE"))
    evil, web = {"Origin": "http://evil.example"}, {"User-Agent": "Mozilla/5.0"}
    for m, p, b in (("GET", "/modules", None), ("POST", "/modules", {"action": "set", "id": "web", "enabled": False}), ("GET", "/conf", None), ("POST", "/speed", {"hash": C.HASH})):
        ok(f"чужому сайту закрыто: {m} {p}", api(m, p, b, **evil)[0] == 403 and api(m, p, b, Referer="http://evil.example/")[0] == 403)
    ok("картинке с чужого сайта закрыто", api("GET", "/modules", **web)[0] == 403)
    ok("не JSON не принимается", api("POST", "/modules", '{"action":"set"}', **{"Content-Type": "text/plain"})[0] == 415 and api("POST", "/speed", "{}", **{"Content-Type": "text/plain"})[0] == 415)
    for n, b in {"без действия": {"id": "web", "enabled": True}, "чужой модуль": {"action": "set", "id": "нет", "enabled": True}, "пусто": {"action": "set", "id": "web"},
                 "не тот вид": {"action": "set", "id": "web", "enabled": "да"}, "чужая строка": {"action": "set", "id": "web", "settings": {"x": "1"}}}.items():
        r = api("POST", "/modules", b); ok("модули, отказ: " + n, r[0] == 400, r)
    ok("проверка скорости: чужой хеш", api("POST", "/speed", {"hash": "a" * 40})[0] == 404 and api("POST", "/speed", {"hash": "x"})[0] == 400)


def checking(br, shots):
    """Кнопка «Проверить»: настоящий ответ сервера, потом подменённый — плохой и с чужими словами от роутера."""
    evil = {"Origin": "http://evil.example"}; ok("проверка: чужому сайту закрыта", api("POST", "/check", {}, **evil)[0] == 403)
    t = time.time(); r = api.json("POST", "/check", {})["checks"]; ok("проверка: пять строк, не дольше 15 с", [c["id"] for c in r] == ["port", "router", "dht", "trackers", "disk"] and time.time() - t < 15, r); print("      ", [(c["code"], c["state"]) for c in r], f"{time.time() - t:.1f} с")
    pg = tab(br); pg.goto(URL + "/#settings"); pg.wait_for_selector("[data-a='grp:check']"); group(pg, "check"); pg.click("[data-a=check]"); ok("проверка: видно, что идёт", pg.locator("text=Проверяю").count() + pg.locator(".ck").count() > 0)
    pg.wait_for_selector(".ck", timeout=16000); ok("проверка: пять строк на странице, без пустых мест", pg.locator(".ck").count() == 5 and "{" not in pg.inner_text("#out") and "undefined" not in pg.inner_text("#out"), pg.inner_text("#out"))
    fake = [("port", "bad", "port_grey", {"wan": "100.64.0.7"}), ("router", "bad", "router_refused", {"port": 5000, "why": EVIL}), ("router", "ok", "router_open", {"port": 5000, "outer": 6000, "by": "NAT-PMP"}), ("dht", "ok", "dht_ok", {"count": 42}), ("disk", "bad", "disk_tight", {"free": 0, "need": 3 << 30, "size": 9 << 30})]
    pg.route("**/check", lambda q: q.fulfill(json={"checks": [dict(zip(("id", "state", "code", "facts"), f)) for f in fake]})); pg.click("[data-a=check]"); pg.wait_for_selector(".ck.bad"); text = pg.inner_text("#out")
    ok("проверка: совет к плохому, порт снаружи, слова роутера — только текст", all(s in text for s in ("100.64.0.7", "Снаружи он 6000", EVIL, "Свободно 0", "3 ГБ")) and not pg.evaluate("window.pwned"), text); shot(pg, shots, "pc-check")
    pg.set_viewport_size({"width": 390, "height": 800}); ok("проверка: на телефоне не шире экрана", pg.evaluate("document.documentElement.scrollWidth") <= 390); shot(pg, shots, "phone-check"); ok("проверка: без ошибок на странице", not pg.errs, pg.errs); pg.context.close()


def stored(br):
    """Сохранённая и закрытая раздача: видна в списке, открывается со своими файлами, удаляется совсем."""
    link = {"action": "add", "link": f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent", "title": "Из базы", "save_to_db": True}
    api("POST", "/torrents", link); time.sleep(1); api("POST", "/torrents", {"action": "drop", "hash": C.HASH}); time.sleep(1)
    live = lambda: api.json("GET", "/state")["torrents"]; pg = tab(br); pg.goto(URL); pg.wait_for_selector(".t:has-text('Из базы')"); ok("закрытая из базы видна в списке", live() == [])
    pg.click(".t:has-text('Из базы')"); pg.wait_for_selector(".f"); ok("закрытая из базы открывается с файлами", pg.locator(".f").count() == 2, pg.inner_text("body"))
    r = api("GET", f"/stream/x.mkv?link={C.HASH}&index=1&play", Range="bytes=0-99"); ok("и отдаёт видео", r[0] == 206 and len(r[2]) == 100, r[0]); pg.wait_for_selector("#live progress", timeout=8000)
    pg.click("[data-a=shut]"); pg.wait_for_timeout(1500); ok("«Закрыть» оставляет её в списке", live() == [] and pg.locator(".t:has-text('Из базы')").count() == 1, live())
    if not pg.locator("[data-a=del]").count(): pg.click(".t:has-text('Из базы')")
    pg.click("[data-a=del]"); pg.click("[data-a=del]"); pg.wait_for_selector("text=Раздач пока нет"); ok("закрытая из базы удаляется", api.json("POST", "/torrents", {"action": "list"}) == [] and not pg.errs, pg.errs); pg.context.close()


def unsaved(br, root, shots):
    """Запись не удалась: раздача играет и остаётся в списке, а страница говорит почему."""
    base, away = root + "/cfg/torrents", root + "/cfg/away"
    if os.path.isdir(base): os.rename(base, away)
    open(base, "w").close()
    link = {"action": "add", "link": f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent", "title": "Без места", "save_to_db": True}
    ok("раздача без записи открывается", api("POST", "/torrents", link)[0] == 200); time.sleep(1)
    why = api.json("GET", "/state")["torrents"][0]["unsaved"]; ok("причина в /state", bool(why), why)
    pg = tab(br); pg.goto(f"{URL}/#{C.HASH}"); pg.wait_for_selector("#lost:not([hidden])"); text = pg.inner_text("#lost")
    ok("страница говорит, почему раздача не сохранена", "не сохранена" in text and why in text, text)
    ok("и отмечает её в списке", "не сохранена" in pg.inner_text(".t:has-text('Без места')")); shot(pg, shots, "pc-unsaved")
    os.remove(base)
    if os.path.isdir(away): os.rename(away, base)
    pg.wait_for_selector("#lost", state="hidden", timeout=15000); ok("место появилось — сохранена сама", os.path.exists(f"{base}/{C.HASH}.json"))
    api("POST", "/torrents", {"action": "rem", "hash": C.HASH}); time.sleep(1); ok("без ошибок на странице", not pg.errs, pg.errs); pg.context.close()


def downloads(br, root, shots):
    """Скачивание целиком: без папки кнопка ведёт в настройки, с папкой — ход, пауза, проверка, готовые файлы, «Убрать»."""
    link = {"action": "add", "link": f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent", "title": EVIL, "save_to_db": True}; api("POST", "/torrents", link); time.sleep(1)
    pg = tab(br); pg.goto(f"{URL}/#{C.HASH}"); pg.wait_for_selector("[data-a=dlall]"); ok("скачивание: без папки у файлов кнопки нет", not pg.locator("[data-a^='dlone:']").count())
    pg.click("[data-a=dlall]"); pg.wait_for_selector("#o-download-path"); ok("скачивание: без папки — в настройки", "папку" in pg.inner_text("body"), pg.inner_text("body")[:300])
    was = conf(root); os.makedirs(root + "/films"); field(pg, "download.path", root + "/films"); field(pg, "download.seed_ratio", "no"); shot(pg, shots, "pc-download-set"); save(pg)
    ok("скачивание: папка со страницы действует сразу", api.json("GET", "/downloads")["path"] == root + "/films"); pg.context.close()
    pg = tab(br); pg.goto(f"{URL}/#{C.HASH}"); pg.wait_for_selector("[data-a^='dlone:']"); pg.click("[data-a=dlall]"); pg.wait_for_selector(f"[data-dl='{C.HASH}']"); shot(pg, shots, "pc-download")
    word = lambda w: pg.wait_for_function("w=>[...document.querySelectorAll('[data-dl]')].some(e=>e.textContent.includes(w))", arg=w, timeout=60000)
    pg.click(f"[data-a='dlgo:{C.HASH}']"); pg.wait_for_selector("[data-df='1']"); ok("скачивание: из раздачи — на вкладку «Загрузки»", pg.url.endswith("#downloads/" + C.HASH))
    if pg.locator("[data-a^='dlpause:']").count(): pg.click("[data-a^='dlpause:']"); word("пауза"); pg.click("[data-a^='dlresume:']")
    word("скачано"); ok("скачивание: файлы на диске", sorted(os.listdir(root + "/films/" + C.INFO["name"])) == sorted(f for f, _ in C.FILES), os.listdir(root + "/films")); pg.wait_for_selector("text=на диске")
    pg.click("[data-a^='dlcheck:']"); time.sleep(3); word("скачано"); shot(pg, shots, "pc-download-done"); ok("скачивание: чужое название — только текст", not pg.evaluate("window.pwned"))
    pg.goto(URL); pg.click("[data-a=dlpage]"); pg.wait_for_selector("#dlq [data-dl]"); ok("скачивание: одна строка в списке", pg.locator("#dlq [data-dl]").count() == 1); pg.set_viewport_size({"width": 390, "height": 800}); ok("скачивание: на телефоне не шире экрана", wide(pg) <= 0, wide(pg)); shot(pg, shots, "phone-download")
    pg.click(f"[data-a='dlopen:{C.HASH}']"); pg.click("[data-a^='dldel:']"); pg.click(f"[data-a='dlrem:{C.HASH}:1']"); pg.wait_for_selector("[data-dl]", state="detached"); time.sleep(1); ok("скачивание: стёрто с диска", os.listdir(root + "/films") == [], os.listdir(root + "/films"))
    # то же с самой раздачи: оставить файлы, потом скачать снова и удалить вместе с ними; чужой файл рядом цел
    films, names = root + "/films/" + C.INFO["name"], sorted(f for f, _ in C.FILES); pg.set_viewport_size({"width": 1200, "height": 900})
    for how in ("keep", "wipe"):
        shutil.rmtree(films, ignore_errors=True); api("POST", "/torrents", link); time.sleep(1); pg.goto(f"{URL}/#{C.HASH}"); pg.reload(); pg.wait_for_selector("[data-a=dlall]"); pg.click("[data-a=dlall]"); word("скачано"); open(films + "/чужой.txt", "w").write("x")
        if how == "wipe":  # приложение удаляет старым запросом: файлы и загрузка целы
            api("POST", "/torrents", {"action": "rem", "hash": C.HASH}); time.sleep(2); left = sorted(os.listdir(films)); ok("rem из приложения: файлы и загрузка на месте", left == sorted(names + ["чужой.txt"]) and len(api.json("GET", "/downloads")["list"]) == 1, left)
            api("POST", "/torrents", link); time.sleep(1); pg.goto(f"{URL}/#{C.HASH}"); pg.reload(); word("скачано")
        pg.click("[data-a=del]"); pg.click(f"[data-a='delgo:{how}']"); pg.wait_for_selector("text=Раздач пока нет"); time.sleep(1); left = sorted(os.listdir(films))
        ok(f"удаление раздачи, {how}: на диске то, что выбрали", left == sorted((names if how == "keep" else []) + ["чужой.txt"]) and api.json("GET", "/downloads")["list"] == [] and api.json("POST", "/torrents", {"action": "list"}) == [], left)
    # «Удалить все раздачи» в настройках: файлы оставить, потом стереть; чужой файл рядом цел
    for how in ("keep", "wipe"):
        shutil.rmtree(films, ignore_errors=True); api("POST", "/torrents", link); time.sleep(1); pg.goto(f"{URL}/#{C.HASH}"); pg.reload(); pg.wait_for_selector("[data-a=dlall]"); pg.click("[data-a=dlall]"); word("скачано"); open(films + "/чужой.txt", "w").write("x")
        pg.goto(URL + "/#settings"); pg.reload(); pg.wait_for_selector("[data-a='grp:danger']"); time.sleep(1)
        if not pg.locator("[data-a=wipe]").count(): pg.click("[data-a='grp:danger']")
        pg.click("[data-a=wipe]"); pg.wait_for_selector(f"[data-a='wipego:{how}']"); pg.locator("[data-a='wipego:wipe']").scroll_into_view_if_needed(); shot(pg, shots, "pc-wipe-ask"); pg.click(f"[data-a='wipego:{how}']"); pg.wait_for_selector("[data-a=wipe]:not([disabled])"); time.sleep(1); left = sorted(os.listdir(films))
        ok(f"удалить все раздачи, {how}: на диске то, что выбрали", left == sorted((names if how == "keep" else []) + ["чужой.txt"]) and api.json("GET", "/downloads")["list"] == [] and api.json("POST", "/torrents", {"action": "list"}) == [], left)
    shutil.rmtree(films); ok("скачивание: без ошибок на странице", not pg.errs, pg.errs); pg.context.close()
    open(root + "/cfg/torrserver.conf", "w", encoding="utf-8").write(was); api("POST", "/torrents", {"action": "rem", "hash": C.HASH}); time.sleep(6)


def strange(br):
    """Поле data пишет кто угодно: раздача без списка файлов всё равно открывается и удаляется."""
    evil = [{"id": '1"><button data-a="wipe">', "path": "x.mkv", "length": 1}]
    pg = tab(br)
    for i, f in enumerate(({}, [None], "x", evil, [{"id": 1, "path": {}}], [{"id": 1, "path": "\ud800.mkv"}])):
        h = f"{i + 1:040x}"; api("POST", "/torrents", {"action": "add", "link": h, "title": "Чужая", "data": json.dumps({"TorrServer": {"Files": f}})})
        pg.goto(f"{URL}/#{h}"); pg.reload(); pg.wait_for_selector("[data-a=del]"); ok(f"странные данные раздачи: {json.dumps(f)[:30]}", not pg.errs and not pg.locator(".c [data-a=wipe],.f").count(), pg.errs)
        pg.click("[data-a=del]"); pg.click("[data-a=del]"); pg.wait_for_selector("text=Раздач пока нет")
    # набранное не теряется, когда список раздач меняется
    pg.click("[data-a=set]"); pg.wait_for_selector("[data-a='grp:cache']"); group(pg, "cache"); pg.click("#o-cache-size"); pg.fill("#o-cache-size", "недописано")
    api("POST", "/torrents", {"action": "add", "link": "a" * 40, "title": "Новая"}); pg.wait_for_selector(".t:has-text('Новая')"); ok("набранное в настройках не пропадает", pg.input_value("#o-cache-size") == "недописано")
    api("POST", "/torrents", {"action": "rem", "hash": "a" * 40}); pg.context.close()


def adding(br, root, shots):
    """Название, постер и категория при добавлении, своя категория, порядок списка, повтор, перетаскивание файла."""
    pg = tab(br); pg.goto(URL); pg.wait_for_selector("text=Раздач пока нет"); every = lambda: {t["hash"]: (t["title"], t["category"], t["poster"]) for t in api.json("POST", "/torrents", {"action": "list"})}
    ok("поля добавления сначала спрятаны", not pg.locator("#an").count()); pg.fill("#link", "a" * 40); pg.click("[data-a=more]"); ok("поля открылись, ссылка на месте", pg.is_visible("#ap") and pg.input_value("#link") == "a" * 40)
    pg.fill("#an", "Яблоко 10"); pg.fill("#ap", "http://nas/p.jpg"); pg.select_option("#ac", "tv"); shot(pg, shots, "pc-add"); pg.click("#add button.p"); pg.wait_for_selector("h1:has-text('Яблоко 10')")
    ok("название, постер и категория записаны", every().get("a" * 40) == ("Яблоко 10", "tv", "http://nas/p.jpg"), every()); ok("поля закрылись и пусты", not pg.locator("#an").count() and pg.input_value("#link") == "")
    # своя категория: её ставят приложения, страница не должна её стирать
    time.sleep(1.1); api("POST", "/torrents", {"action": "add", "link": "b" * 40, "title": "яблоко 9", "category": "Аниме <b>", "save_to_db": True}); pg.click(".t:has-text('яблоко 9')"); pg.wait_for_selector("h1:has-text('яблоко 9')"); ok("своя категория видна", "Аниме <b>" in pg.inner_text(".c .row >> nth=0"), pg.inner_text(".c"))
    pg.click("[data-a=ren]"); ok("и выбрана в окне «Изменить»", pg.input_value("#tcat") == "Аниме <b>", pg.input_value("#tcat")); pg.fill("#name", "Яблоко 9"); pg.click("form#ren button.p"); pg.wait_for_selector("h1:has-text('Яблоко 9')")
    ok("«Изменить» не стирает свою категорию", every()["b" * 40][:2] == ("Яблоко 9", "Аниме <b>"), every()); pg.click("[data-a=ren]"); pg.select_option("#tcat", ""); pg.click("form#ren button.p"); pg.wait_for_selector("#ren", state="detached"); ok("а убрать её можно", every()["b" * 40][1] == "", every())
    api("POST", "/torrents", {"action": "set", "hash": "b" * 40, "title": "Яблоко 9", "category": "Аниме <b>"}); pg.wait_for_selector("#cat option:has-text('Аниме')", state="attached"); pg.select_option("#cat", "Аниме <b>"); ok("отбор по своей категории", pg.locator(".t").count() == 1)
    api("POST", "/torrents", {"action": "set", "hash": "b" * 40, "title": "Яблоко 9", "category": ""}); pg.wait_for_selector("#rows:has-text('Ничего не нашлось')"); ok("категория пропала — отбор виден", pg.input_value("#cat") == "Аниме <b>"); pg.select_option("#cat", ""); ok("и снимается", pg.locator(".t").count() == 2)
    names = lambda: [x.split("\n")[0] for x in pg.locator(".t").all_inner_texts()]; ok("сначала новые", names() == ["Яблоко 9", "Яблоко 10"], names()); pg.select_option("#sort", "abc"); ok("по названию, числа по величине", names() == ["Яблоко 9", "Яблоко 10"], names())
    api("POST", "/torrents", {"action": "add", "link": "c" * 40, "title": "Арбуз"}); pg.wait_for_selector(".t:has-text('Арбуз')"); ok("новая встаёт по алфавиту", names() == ["Арбуз", "Яблоко 9", "Яблоко 10"], names()); pg.reload(); pg.wait_for_selector(".t"); ok("порядок помнится", names()[0] == "Арбуз"); pg.select_option("#sort", ""); shot(pg, shots, "pc-list")
    pg.fill("#link", "magnet:?dn=x&xt=urn:btih:" + "A" * 40 + "&tr=http://x"); pg.click("#add button.p"); pg.wait_for_selector("#msg:has-text('уже есть')"); pg.wait_for_url("**#" + "a" * 40); ok("повтор: открыта прежняя, она не изменилась", every()["a" * 40] == ("Яблоко 10", "tv", "http://nas/p.jpg") and every()["a" * 40][0] == "Яблоко 10" and len(every()) == 3, pg.url)
    api("POST", "/torrents", {"action": "add", "link": f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent", "title": "На время"}); pg.wait_for_selector(".t:has-text('На время')"); pg.fill("#link", C.HASH); pg.click("#add button.p"); pg.wait_for_selector("h1:has-text('На время')"); api("POST", "/torrents", {"action": "drop", "hash": C.HASH}); time.sleep(1)
    ok("открытая на время после «Добавить» остаётся в списке", every().get(C.HASH, [""])[0] == "На время", every()); api("POST", "/torrents", {"action": "rem", "hash": C.HASH}); time.sleep(.5); pg.goto(URL); pg.wait_for_selector(".t"); drop = """([names, b64]) => {const d = new DataTransfer(), b = Uint8Array.from(atob(b64), c => c.charCodeAt(0)); names.forEach(n => d.items.add(new File([b], n)));
      const e = new DragEvent('drop', {dataTransfer: d, bubbles: true, cancelable: true}); document.body.dispatchEvent(e); return e.defaultPrevented}"""; body = base64.b64encode(C.TORRENT).decode()
    ok("чужой файл не принят, страница не ушла", pg.evaluate(drop, [["x.txt"], body]) and pg.is_visible("#msg:has-text('не файл .torrent')")); pg.click("[data-a=more]"); pg.fill("#an", "Брошенный"); pg.select_option("#ac", "movie"); pg.evaluate(drop, [["x.torrent"], body]); pg.wait_for_selector("h1:has-text('Брошенный')"); ok("файл можно бросить на страницу", every()[C.HASH][:2] == ("Брошенный", "movie"), every())
    api("POST", "/torrents", {"action": "rem", "hash": C.HASH}); time.sleep(.5); pg.click("[data-a=more]"); pg.fill("#an", "Общее"); pg.select_option("#ac", "music"); pg.set_input_files("#file", [root + "/t.torrent"] * 2); end = time.time() + 5
    while C.HASH not in every() and time.time() < end: time.sleep(.1)
    ok("файлов несколько — общая только категория", every()[C.HASH][:2] == (C.INFO["name"], "music"), every()); ok("добавление: ошибок в консоли нет", not pg.errs, pg.errs)
    for h in every(): api("POST", "/torrents", {"action": "rem", "hash": h})
    pg.context.close()


def speed_part():
    """Проверка целиком: медленный раздающий, поэтому раздача за десять секунд не кончается."""
    fast = C.recvn
    def slow(s, n): time.sleep(.01 if n == 4 else 0); return fast(s, n)
    C.recvn = slow; got = []
    api("POST", "/torrents", {"action": "add", "link": f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent"}); ask = lambda: api("POST", "/speed", {"hash": C.HASH})
    t0 = time.time(); t = threading.Thread(target=lambda: got.append((ask(), time.time() - t0))); t.start(); time.sleep(3)
    ok("вторая проверка сразу — отказ", ask()[0] == 409); t.join(); r, sec = got[0]; d = json.loads(r[2]); print("       10 секунд:", d, f"{sec:.1f} с")
    ok("проверка длится 10 секунд и считает верно", r[0] == 200 and 9.9 < sec < 13 and d["peers"] == 1 and abs(d["average"] * 10 / d["bytes"] - 1) < .1 and d["best"] >= d["average"] > 0, r)
    ok("после проверки ограничение вернулось", (time.sleep(4), next(x for x in api.json("GET", "/state")["torrents"])["down"] < d["average"] / 2)[1], api("GET", "/state"))
    # сохранённая раздача закрыта: проверка открывает её сама
    api("POST", "/torrents", {"action": "add", "link": f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent", "save_to_db": True}); time.sleep(1)
    api("POST", "/torrents", {"action": "drop", "hash": C.HASH}); time.sleep(1); ok("сохранённая закрыта", api.json("GET", "/state")["torrents"] == [])
    C.recvn = fast; r = ask(); ok("проверка скорости открывает раздачу из базы", r[0] in (200, 422), r)
    api("POST", "/torrents", {"action": "rem", "hash": C.HASH}); time.sleep(1); ok("пустой список после удаления", api.json("GET", "/state")["torrents"] == [])


class Jackett(http.server.BaseHTTPRequestHandler):
    """Два сервера поиска на одном порту: /one и /two, ключ у каждого свой."""
    def do_GET(self):
        u = U.urlsplit(self.path); q = dict(U.parse_qsl(u.query)); n = u.path.split("/")[1]; asked.append((n, q)); item = lambda t, size, seed, peer: f'<item><title>{t}</title><size>{size}</size><link>magnet:?xt=urn:btih:{"e" * 40}</link><torznab:attr name="seeders" value="{seed}"/><torznab:attr name="peers" value="{peer}"/></item>'
        b = '<error code="100" description="Invalid &lt;img src=x onerror=window.pwned=1&gt;"/>' if q.get("apikey") != "key-" + n else "<caps><server/></caps>" if q.get("t") == "caps" else "<rss><channel>" + (item("Большой", 9 << 30, 1, 5) + item("Средний &lt;b&gt;", 3 << 30, 50, 2) if n == "one" else "".join(item(f"Малый {i}", 700 << 20, 7, 30) for i in range(70))) + "</channel></rss>"
        self.send_response(200); self.end_headers(); self.wfile.write(b.encode())
    def log_message(self, *a): pass


asked = []


def servers(br, shots):
    """Серверы поиска, порядок найденного."""
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 18313), Jackett); srv.daemon_threads = True; threading.Thread(target=srv.serve_forever, daemon=True).start()
    api("POST", "/modules", {"action": "set", "id": "search_torznab", "enabled": True}); saved = lambda: api.json("POST", "/settings", {"action": "get"})["TorznabUrls"] or []
    sets = api.json("POST", "/settings", {"action": "get"}); sets["TorznabUrls"] = []; api("POST", "/settings", {"action": "set", "sets": sets})
    before = {k: v for k, v in api.json("POST", "/settings", {"action": "get"}).items() if k != "TorznabUrls"}
    pg = tab(br); pg.goto(URL + "/#settings"); pg.wait_for_selector("#tz"); ok("одного Rutor мало — выбирать не из чего", not pg.locator("#src").count())
    fill = lambda n, h, k, c="": [pg.fill("#tz" + x, v) for x, v in zip("nhkc", (n, h, k, c))]; new = "[data-a='tztest:new']"
    pg.click(new); pg.wait_for_selector("text=Нужны адрес и ключ"); fill("Первый <b>", "127.0.0.1:18313/one", "нет"); pg.click(new); pg.wait_for_selector("text=Не получилось: api error: Invalid <img"); ok("неверный ключ объяснён, чужое — текст", True)
    pg.fill("#tzk", "key-one"); pg.click(new); pg.wait_for_selector("text=ключ подходит"); ok("поля после проверки целы", pg.input_value("#tzh") == "127.0.0.1:18313/one"); pg.click("#tz button.p"); pg.wait_for_selector("[data-a='tzdel:0']")
    fill("", "http://127.0.0.1:18313/two/api?apikey=key-two", "key-two", "all"); pg.press("#tzc", "Enter"); pg.wait_for_selector("[data-a='tzdel:1']")
    ok("записаны, как в TorrServer", [(x["Name"], x["Key"], x["CatType"], x["Categories"]) for x in saved()] == [("Первый <b>", "key-one", "default", ""), ("", "key-two", "all", "")], saved())
    now = {k: v for k, v in api.json("POST", "/settings", {"action": "get"}).items() if k != "TorznabUrls"}; ok("остальные настройки не задеты", now == before, {k: (before.get(k), v) for k, v in now.items() if before.get(k) != v})
    ok("ключей на странице нет", "key-" not in pg.inner_html("#out"), re.findall(".{60}key-.{20}", pg.inner_html("#out"))); pg.click("[data-a='tztest:1']"); pg.wait_for_selector("text=ключ подходит"); ok("проверка записанного — его ключом", asked[-1] == ("two", {"apikey": "key-two", "t": "caps"}), asked[-1]); shot(pg, shots, "pc-search-servers")
    pg.goto(URL); pg.wait_for_selector("#src"); find = lambda: (pg.fill("#link", "кино"), pg.click("#add button.p"), pg.wait_for_selector("#fsort")); names = lambda: [x.split("\n")[0] for x in pg.locator(".l .f .n").all_inner_texts()]
    find(); ok("искали на обоих", names()[0].startswith("Средний <b>") and pg.locator(".l .f").count() == 60, names()[:3]); pg.click("[data-a=fmore]"); ok("показаны все", pg.locator(".l .f").count() == 72); shot(pg, shots, "pc-found")
    top = lambda v: (pg.select_option("#fsort", v), names())[1]; ok("порядок: размер, качающие", (top("big")[0][:7], top("small")[0][:5], top("peers")[0][:5]) == ("Большой", "Малый", "Малый"), names()[:3]); asked.clear()
    pg.select_option("#src", "0"); find(); ok("только выбранный", {n for n, _ in asked} == {"one"} and len(names()) == 2 and asked[0][1]["cat"] == "5000,2000", asked)
    top("small"); pg.click(".l .f >> nth=0 >> button"); pg.wait_for_selector("h1:has-text('Средний')"); ok("добавлена та, на которую нажали", True); api("POST", "/torrents", {"action": "rem", "hash": "e" * 40})
    pg.goto(URL + "/#settings"); pg.click("[data-a='tzdel:0']"); ok("удаление переспрашивает", len(saved()) == 2); pg.click("[data-a='tzdel:0']"); pg.wait_for_selector("[data-a='tzdel:1']", state="detached"); ok("удалён тот", [x["Key"] for x in saved()] == ["key-two"])
    sets = api.json("POST", "/settings", {"action": "get"}); sets["TorznabUrls"] = []; api("POST", "/settings", {"action": "set", "sets": sets}); pg.click("[data-a='tzdel:0']"); pg.click("[data-a='tzdel:0']"); pg.wait_for_selector("#msg:has-text('Список уже изменился')"); ok("список сменило приложение: сказано", not pg.locator("[data-a='tzdel:0']").count())
    # медленный первый поиск не затирает второй; записать не вышло — введённое цело
    pg.fill("#tzh", "127.0.0.1:18313/one"); pg.fill("#tzk", "key-one"); pg.route("**/settings", lambda r: r.fulfill(json={"TorznabUrls": []})); pg.click("#tz button.p"); pg.wait_for_selector("#msg:has-text('только для чтения')"); ok("сервер не записал: сказано, введённое цело", pg.input_value("#tzk") == "key-one"); pg.unroute("**/settings")
    late = []; pg.route("**/torznab/search/**", lambda r: late.append(r) if "slow" in r.request.url else r.fulfill(json=[{"Title": "Новый"}])); pg.goto(URL); pg.fill("#link", "slow"); pg.press("#link", "Enter"); pg.wait_for_selector("text=Ищем"); pg.fill("#link", "два"); pg.press("#link", "Enter"); pg.wait_for_selector(".l .f:has-text('Новый')")
    late[0].fulfill(json=[{"Title": "Старый"}]); pg.wait_for_timeout(300); ok("поздний ответ прежнего поиска не затирает новый", names() == ["Новый"] or "Новый" in names()[0], names()); pg.unroute("**/torznab/search/**"); ok("поиск: ошибок в консоли нет", not pg.errs, pg.errs); pg.context.close()
    api("POST", "/modules", {"action": "set", "id": "search_torznab", "enabled": False}); srv.shutdown()


def lists(br):
    """Запрет сайтов: списки адресов."""
    pg = tab(br); pg.goto(URL + "/#settings"); pg.wait_for_selector("#waf-referers")
    pg.fill("#waf-referers", "http://NAS:18310/"); pg.click("[data-a=wafsave]"); pg.wait_for_selector("#msg:has-text('адрес самого сервера')"); ok("свой адрес запретить нельзя", "nas" not in api("GET", "/waf")[2].decode().lower())
    pg.fill("#waf-blacklist", "8.8.8.8\nчушь"); pg.fill("#waf-referers", "evil.example"); pg.click("[data-a=wafsave]"); pg.wait_for_selector("text=страница перестанет открываться"); ok("опасное переспрашивает", "8.8.8.8" not in api("GET", "/waf")[2].decode()); pg.click("[data-a=wafsave]"); pg.wait_for_selector("text=Строка 2 не подходит")
    w = api.json("GET", "/waf"); ok("списки записаны", "8.8.8.8" in w["blacklist"] and "evil.example" in w["referers"] and "127.0.0.0/8" in w["whitelist"] or not w["whitelist"], w); api("POST", "/waf", {"whitelist": w["whitelist"], "blacklist": "", "referers": ""}); ok("списки: ошибок в консоли нет", not pg.errs, pg.errs); pg.context.close()


def more(br, shots, viewed):
    """Карта кэша, отметки, плейлист с последнего, папки. Без отметок в сборке нет и их кнопок."""
    pg = tab(br); pg.goto(URL + "/#settings"); pg.wait_for_selector(".c > p.h:last-child"); ok("версия внизу", api("GET", "/echo")[2].decode().strip() in pg.inner_text(".c > p.h:last-child"))
    # раздача: карта, отметки, папки
    api("POST", "/torrents", {"action": "add", "link": f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent", "save_to_db": True}); api("GET", f"/stream/x?link={C.HASH}&index=1&play", Range="bytes=0-3000000"); [api("POST", "/viewed", {"action": "set", "hash": C.HASH, "file_index": i}) for i in (1, 3)]
    pg.goto(URL + "/#" + C.HASH); pg.wait_for_selector("text=Снять отметки" if viewed else ".f")
    if not viewed: ok("отметок в сборке нет: нет и кнопок", not pg.locator("[data-a=unsee]").count() and "с последнего" not in pg.inner_text(".c"), pg.inner_text(".c"))
    pg.click("[data-a=map]"); pg.wait_for_selector("#map canvas"); pg.wait_for_selector("#map p >> text=/кусков: [1-9]/"); d = api.json("POST", "/cache", {"action": "get", "hash": C.HASH})
    dots = pg.evaluate("(()=>{const c=document.querySelector('#map canvas'),d=c.getContext('2d').getImageData(0,0,c.width,c.height).data;let n=0;for(let i=0;i<d.length;i+=4)if(d[i]<20&&d[i+1]>90&&d[i+1]<125&&d[i+2]>55)n++;return n/64})()"); ok("карта: закрашено столько, сколько скачано", abs(dots - len(d["Pieces"])) <= 1, (dots, len(d["Pieces"]))); pg.wait_for_selector("#live:has-text('раздающих 1')"); ok("раздающие видны", True); shot(pg, shots, "pc-map")
    if viewed: r = api("GET", pg.get_attribute("text=Плейлист с последнего", "href")); ok("плейлист с последнего", r[0] == 200 and b"index=3" in r[2] and b"index=1&" not in r[2], r[2]); pg.click("[data-a=unsee]"); pg.click("[data-a=unsee]"); pg.wait_for_selector("[data-a=unsee]", state="detached"); ok("отметки сняты", api.json("POST", "/viewed", {"action": "list", "hash": C.HASH}) in ([], None))
    pg.check("#allf"); 
    with pg.expect_download() as got: pg.click(".f:has-text('02 film.srt') >> text=Скачать")
    ok("файл скачивается под своим именем", got.value.suggested_filename == "02 film.srt" and os.path.getsize(got.value.path()) == C.FILES[1][1], (got.value.suggested_filename, os.path.getsize(got.value.path()), got.value.url)); ok("скачивание не ставит отметку", not viewed or api.json("POST", "/viewed", {"action": "list", "hash": C.HASH}) in ([], None)); ok("ошибок в консоли нет: карта, файлы", not pg.errs, pg.errs)
    tree = [{"hash": C.HASH, "title": "Папки", "stat": 3, "file_stats": [{"id": i + 1, "path": n, "length": 9} for i, n in enumerate(("S/a.mkv", "S/b.mkv", "S/Extra <i>/c.mkv", "d.txt"))]}]
    pg.route("**/torrents", lambda r: r.fulfill(json=tree)); pg.reload(); pg.check("#allf"); ok("папки", [x for x in pg.locator("h3").all_inner_texts()] == ["S", "S / Extra <i>", "/"], pg.locator("h3").all_inner_texts()); pg.context.close()
    api("POST", "/torrents", {"action": "rem", "hash": C.HASH})


def tab(br, w=1200, h=800, **kw):
    pg = br.new_context(viewport={"width": w, "height": h}, locale="ru-RU", **kw).new_page(); pg.errs = []
    pg.on("pageerror", lambda e: pg.errs.append(str(e)))
    pg.on("console", lambda m: pg.errs.append(m.text) if m.type == "error" and "status of 4" not in m.text else None)
    pg.on("request", lambda r: outside.add(r.url) if not re.match(r"http://([^/@]*@)?nas:|data:|blob:", r.url) else None)
    pg.set_default_timeout(8000)
    return pg


def shot(pg, shots, name):
    if shots: pg.evaluate("scrollTo(0,0)"); pg.screenshot(path=f"{shots}/{name}.png", full_page=True)


def wide(pg): return pg.evaluate("document.documentElement.scrollWidth-document.documentElement.clientWidth")


def overlap(pg, box, items):
    """Соседние надписи внутри box, налезающие друг на друга."""
    return pg.evaluate("""([box,items])=>{const r=[],q=e=>{const g=document.createRange();g.selectNodeContents(e);return g.getBoundingClientRect()};
      for(const b of document.querySelectorAll(box)){const l=[...b.querySelectorAll(items)].filter(e=>e.offsetParent);
        for(let i=1;i<l.length;i++){const x=q(l[i-1]),y=q(l[i]);if(x.width&&y.width&&x.right>y.left+1&&y.right>x.left+1&&x.bottom>y.top+3&&y.bottom>x.top+3)r.push(l[i-1].textContent+' / '+l[i].textContent)}}return r}""", [box, items])


def small(pg):
    """Видимые кнопки и поля ниже 44 пикселей: пальцем в них не попасть."""
    return pg.evaluate("""[...document.querySelectorAll('button,a.b,select,input:not([type=checkbox])')].filter(e=>e.offsetParent&&e.getBoundingClientRect().height<43.5).map(e=>e.outerHTML.slice(0,80))""")


def conf(root): return open(root + "/cfg/torrserver.conf", encoding="utf-8").read()


def group(pg, *names):
    for g in names:
        if pg.get_attribute(f"[data-a='grp:{g}']", "aria-expanded") == "false": pg.click(f"[data-a='grp:{g}']")


def field(pg, k, v): pg.fill("#o-" + k.replace(".", "-").replace("_", "-"), v); pg.keyboard.press("Tab")
def save(pg): pg.click("[data-a=save]"); pg.wait_for_selector("#save", state="hidden")


def desktop(br, root, shots):
    pg = tab(br); pg.goto(URL); pg.wait_for_selector("text=Раздач пока нет"); ok("пустой список", True)
    bar = pg.evaluate("(()=>{const l=document.querySelector('.l');return [l.scrollWidth,l.clientWidth]})()"); ok("под списком нет полосы прокрутки", bar[0] <= bar[1], bar)
    pg.fill("#link", "просто слова"); pg.click("#add button.p"); ok("не ссылка — понятный отказ", pg.is_visible("#msg")); pg.fill("#link", "")
    pg.set_input_files("#file", root + "/t.torrent"); pg.wait_for_selector(".f"); ok("файл .torrent добавлен и открыт", C.HASH in pg.url)
    ok("показаны видео без субтитров", pg.locator(".f").count() == 2); pg.check("#allf"); ok("все файлы", pg.locator(".f").count() == 3); pg.uncheck("#allf")
    r = api("GET", pg.get_attribute("a:has-text('Плейлист')", "href")); ok("плейлист", r[0] == 200 and b"#EXTM3U" in r[2] and b"clip.mp4" in r[2], r)
    pg.evaluate("document.execCommand=()=>{window.copied=document.activeElement.value;return true}")
    pg.locator(".f").nth(1).get_by_text("Ссылка").click(); link = pg.evaluate("window.copied") or ""
    r = api("GET", link.replace(URL, ""), Range="bytes=0-99"); off = C.FILES[0][1] + C.FILES[1][1]
    ok("скопированная ссылка отдаёт байты файла", r[0] == 206 and r[2] == C.DATA[off:off + 100], f"{link} {r[0]}")
    # проверка скорости: потолок в файле 20 Мбит/с, раздающий на этой же машине много быстрее
    ok("сначала спрашивает", (pg.click("[data-a=test]"), pg.is_visible("text=не больше 2 ГБ"))[1]); shot(pg, shots, "pc-test-ask")
    pg.click("[data-a=notest]"); ok("отмена ничего не запускает", not pg.locator(".c .box").count())
    pg.click("[data-a=test]"); t = time.time(); pg.click(".box [data-a=test]"); pg.wait_for_selector("text=В среднем", timeout=20000)
    text = pg.inner_text(".c [role=status]"); print("      ", text, f"{time.time() - t:.1f} с"); shot(pg, shots, "pc-torrent")
    ok("скорость без ограничений", float(text.split("среднем ")[1].split()[0].replace(",", ".")) > 25, text)
    pg.click("[data-a=test]"); pg.click(".box [data-a=test]"); pg.wait_for_selector("#msg:has-text('целиком')"); ok("скачанную целиком проверять нечего", True)
    pg.locator(".f").nth(1).get_by_text("Смотреть").click(); pg.wait_for_selector("#player video"); pg.wait_for_selector("#perr", state="visible"); ok("неизвестный формат объяснён", True)
    pg.keyboard.press("Escape"); ok("Esc закрывает плеер", not pg.is_visible("#player"))
    pg.wait_for_selector("#live progress"); pg.wait_for_timeout(1500); ok("живые цифры", "Мбит/с" in pg.inner_text("#live") and "Пиры" in pg.inner_text("#live"), pg.inner_text("#live")); print("      ", pg.inner_text("#live"))
    ok("память сервера в шапке", "память" in pg.inner_text("#st"), pg.inner_text("#st"))
    # чужое название: только текст
    pg.click("[data-a=ren]"); pg.fill("#name", EVIL); pg.select_option("#tcat", "movie"); pg.click("form#ren button.p"); pg.wait_for_selector("h1:has-text('Кино <img')")
    ok("название — только текст", pg.inner_text("h1") == EVIL and not pg.evaluate("window.pwned") and not pg.locator(".l img,.c img,h1 b,.t b").count() and "Фильм" in pg.inner_text(".c")); shot(pg, shots, "pc-evil")

    pg.click("[data-a=set]"); pg.wait_for_selector("[data-a='grp:cache']"); ok("ошибка файла видна", "delay" in pg.inner_text(".c .err"))
    group(pg, "cache", "speed", "server", "test")
    ok("правила скорости одним полем", pg.input_value("#o-speed-rules") == "until 5 min = 15 Mbit\nthen = 10 Mbit")
    pg.click("[data-a='hint:cache.size']"); ok("подсказка", "[cache] size" in pg.inner_text(".s:has(#o-cache-size)"))
    pg.click("[data-a='hint:server.as_torrserver']"); pg.click("[data-a='hint:server.responsive']"); ok("подсказки двух новых строк", "TorrServe на Android" in pg.inner_text("#out") and "1,3 с" in pg.inner_text("#out")); shot(pg, shots, "pc-settings")
    pg.click("[data-a=net]"); pg.wait_for_timeout(1000); ok("замер сети идёт", "Проверяем" in pg.inner_text(".s:has([data-a=net])")); t = time.time(); pg.evaluate("new Promise(r=>setTimeout(r,50))"); ok("страница при замере отвечает", time.time() - t < 1, time.time() - t); pg.wait_for_selector(".s:has([data-a=net]) em:has-text('Мбит/с')", timeout=15000)
    print("       сеть:", pg.inner_text(".s:has([data-a=net]) em")); ok("замер сети", float(pg.inner_text(".s:has([data-a=net]) em").split()[0]) > 100); shot(pg, shots, "pc-net")
    field(pg, "cache.size", "много"); pg.click("[data-a=save]"); pg.wait_for_selector("#o-cache-size.bad"); ok("ошибка у поля", True); shot(pg, shots, "pc-settings-error")
    field(pg, "cache.size", "1 GB"); save(pg); ok("сохранено", "size = 1 GB" in conf(root), conf(root))
    pg.check("#o-server-as-torrserver"); save(pg); ok("«обычный TorrServer» действует сразу", api("GET", "/echo")[2] == b"MatriX.152"); pg.uncheck("#o-server-as-torrserver"); save(pg)
    again = lambda: (pg.evaluate("window.dispatchEvent(new Event('hashchange'))"), pg.wait_for_timeout(700))  # страница перерисовалась сама
    pg.click("#o-cache-size", click_count=3); pg.keyboard.type("51"); again(); pg.keyboard.type("2 MB"); ok("перерисовка не мешает печатать", pg.input_value("#o-cache-size") == "512 MB" and not pg.is_visible("#save"), pg.input_value("#o-cache-size"))
    pg.keyboard.press("Tab"); ok("набранное до и после перерисовки — одна правка", "→ 512 MB" in pg.inner_text("#save"), pg.inner_text("#save")); pg.click("[data-a=undo]")
    pg.click("#o-cache-size", click_count=3); pg.keyboard.type("3 GB"); again(); pg.keyboard.press("Tab"); ok("правка, после которой страница перерисовалась, не пропала", "→ 3 GB" in pg.inner_text("#save"), pg.inner_text("#save")); pg.click("[data-a=undo]"); ok("перерисовка: ошибок нет", not pg.errs, pg.errs)
    # предзагрузка: мегабайты и проценты, кэш здесь 1 ГБ
    pre = lambda: (pg.input_value("#o-cache-preload"), pg.input_value("#preu")); unit = lambda u: pg.select_option("#preu", u); app = lambda: api.json("POST", "/settings", {"action": "get"})["PreloadCache"]
    row = ".s:has(#o-cache-preload)"
    if pg.locator("[data-a='def:cache.preload']").count(): pg.click("[data-a='def:cache.preload']"); save(pg)
    ok("предзагрузка без своего числа — пустое поле", pre() == ("", "MB") and "32" in pg.get_attribute("#o-cache-preload", "placeholder"), pre())
    field(pg, "cache.preload", "200"); save(pg); ok("предзагрузка в мегабайтах", "preload = 200 MB" in conf(root) and pre() == ("200", "MB") and app() == 19, (conf(root), pre(), app())); shot(pg, shots, "pc-preload-mb")
    unit("%"); ok("сохранённое пересчитано в проценты", pre() == ("19.53", "%") and "200 МБ" in pg.inner_text(row), (pre(), pg.inner_text(row))); shot(pg, shots, "pc-preload-percent")
    unit("MB"); ok("и назад без потерь", pre() == ("200", "MB") and not pg.is_visible("#save"), pre())
    field(pg, "cache.preload", "50"); ok("после Tab подпись не устарела", pre() == ("50", "MB")); save(pg); unit("%"); ok("после сохранения число уже не «набранное»", pre() == ("4.88", "%"), pre())
    field(pg, "cache.size", "2 GB"); unit("MB"); ok("кэш сменили — пересчёт от нового", pre() == ("100", "MB"), pre()); pg.click("[data-a=undo]")
    pg.fill("#o-cache-preload", "7"); pg.click("#preu"); ok("выбор единицы открывается с первого раза", pg.evaluate("document.activeElement.id") == "preu" and "7 MB" in pg.inner_text("#save"), pg.inner_text("#save")); pg.keyboard.press("Escape"); pg.click("[data-a=undo]")
    pg.fill("#o-cache-preload", "0,3"); pg.focus("#preu"); unit("%"); ok("набранное число остаётся числом", pre() == ("0.3", "%"), pre()); save(pg); ok("доля процента", "preload = 0.3%" in conf(root) and pre() == ("0.3", "%") and app() == 1, (conf(root), pre(), app()))
    field(pg, "cache.preload", "300"); pg.click("[data-a=save]"); pg.wait_for_selector("#o-cache-preload.bad"); ok("300% не принято", "200 MB" in pg.inner_text(row + " .err"), pg.inner_text(row)); pg.click("[data-a=undo]")
    unit("MB"); field(pg, "cache.preload", "5000"); ok("больше кэша — сказано", "не больше кэша" in pg.inner_text(row), pg.inner_text(row)); pg.click("[data-a=undo]")
    unit("%"); field(pg, "cache.preload", "200 MB / 45 GB"); save(pg); ok("формула видна как написана", pg.input_value("#o-cache-preload") == "200 MB / 45 GB" and not pg.locator("#preu").count(), pg.inner_text(row))
    pg.click("[data-a='def:cache.preload']"); save(pg); ok("предзагрузка сброшена", pre()[0] == "" and "\npreload" not in conf(root), (pre(), conf(root))); ok("предзагрузка: ошибок нет", not pg.errs, pg.errs)
    pg.fill("#q", "dht"); ok("поиск настройки", pg.locator("#out .s").count() == 1); pg.fill("#q", "")
    pg.check("#hints")
    while pg.locator(".gh[aria-expanded=false]").count(): pg.locator(".gh[aria-expanded=false]").first.click()
    keys = [i["key"] for i in api.json("GET", "/conf")["items"]]; ids = pg.evaluate("[...document.querySelectorAll('[data-o]')].map(e=>e.dataset.o)")
    ok(f"все строки файла на странице: {len(keys)}", sorted(set(keys) - {"server.port", "server.listen"}) == sorted(set(ids) - {"server.port", "server.listen"}), set(keys) ^ set(ids))
    ok("без подсказки строк нет", not pg.evaluate("[...document.querySelectorAll('#out .s')].filter(e=>!e.querySelector('.h:not(.err)')).length")); shot(pg, shots, "pc-settings-all"); pg.uncheck("#hints")

    mods = [m["id"] for m in api.json("GET", "/modules")["modules"]]; print("       модули сборки:", mods)
    ok("на странице ровно модули сборки", pg.evaluate("[...document.querySelectorAll('[data-m]')].map(e=>e.dataset.m)") == mods)
    if "api_docs" in mods:
        pg.check("#m-api_docs"); end = time.time() + 5  # надпись «Сохранено» могла остаться от прошлого шага
        while api("GET", "/swagger/index.html")[0] != 200 and time.time() < end: time.sleep(.1)
        ok("модуль включился на ходу", api("GET", "/swagger/index.html")[0] == 200 and "api_docs = yes" in conf(root), conf(root))
        pg.uncheck("#m-api_docs"); pg.wait_for_timeout(600); ok("модуль выключился", api("GET", "/swagger/index.html")[0] == 404)
    # остальные модули сборки: переключить и вернуть, сервер при этом тот же
    state = lambda i: next((m["enabled"], m["state"]) for m in api.json("GET", "/modules")["modules"] if m["id"] == i); up = api("GET", "/conf")[0]
    if "password" in mods:
        pg.click("#m-password"); pg.wait_for_selector("#pw"); ok("пароль без логина не включается: страница просит ввести", state("password") == (False, "off"), state("password")); pg.click("[data-a=pwno]")
    # сервер здесь открыт только этому компьютеру, а папок и ключа бота нет: эти модули обязаны отказаться и объяснить
    no = {"discovery": "только этому компьютеру", "dlna": "только этому компьютеру", "fuse": "впишите папку", "telegram": "впишите ключ бота", "tmdb": "нужен ключ API", "watch_folder": "папк"}
    # без ffmpeg перекодирование работает, но на странице сказано, чего не хватает
    lack = {"transcode": "нет программы"} if not (shutil.which("ffmpeg") and shutil.which("ffprobe")) else {}; why = lambda i: next(m["error"] for m in api.json("GET", "/modules")["modules"] if m["id"] == i)
    for i in [i for i in mods if i not in ("web", "api_docs", "password")]:
        was = state(i); seen = []; told = why(i)
        for _ in range(2):
            pg.click(f"#m-{i}"); pg.wait_for_timeout(800); seen.append(state(i)); told += why(i)
        ok(f"модуль {i} переключается на ходу", up == 200 and seen[1] == was and {x for x, _ in seen} == {True, False} and dict(seen)[True] == ("failed" if i in no else "running") and ((no | lack)[i] in told if i in no | lack else not told), (was, seen, told))
    pg.select_option("#lang", "en"); ok("английский", pg.inner_text("[data-a=set]") == "Settings"); shot(pg, shots, "pc-settings-en")
    pg.select_option("#lang", "de"); pg.wait_for_selector("text=Hinzufügen"); ok("язык из папки: разметка из него не исполняется", pg.locator(".bk b,.t b,.st b").count() == 0)
    pg.select_option("#lang", "ru"); pg.select_option("#dark", "dark"); shot(pg, shots, "pc-dark"); pg.emulate_media(color_scheme="light"); pg.select_option("#dark", "auto"); page = lambda: pg.evaluate("document.documentElement.className"); lit = page(); pg.emulate_media(color_scheme="dark"); pg.wait_for_selector("html.dark"); ok("тема как в системе, меняется сразу", (lit, page()) == ("", "dark"), (lit, page())); pg.select_option("#dark", ""); ok("светлая остаётся светлой", page() == "")
    ok("на ПК нет горизонтальной прокрутки", wide(pg) <= 0, wide(pg)); ok("ПК: ошибок в консоли нет", not pg.errs, pg.errs)
    pg.click("#m-web"); ok("web: сначала вопрос", pg.is_visible("[data-a=weboff]")); pg.click("[data-a=weboff]"); pg.wait_for_selector("text=web = yes"); ok("web выключен", api("GET", "/")[0] == 404)
    r = api("POST", "/modules", {"action": "set", "id": "web", "enabled": True}); ok("web включён обратно", r[0] == 200 and json.loads(r[2])["state"] == "running" and api("GET", "/")[0] == 200, r)
    pg.context.close()


def first(br, binary, shots):
    """Первый вход: предложение пароля один раз, отказ, пустые поля, включение без окна браузера."""
    root = tempfile.mkdtemp(prefix="webpass-"); os.makedirs(root + "/cfg"); port = PORT + 7; one = Api(port); url = f"http://nas:{port}"
    srv = subprocess.Popen([binary, "--path", root + "/cfg", "--port", str(port), "--ip", "127.0.0.1"], stdout=open(root + "/out.log", "ab"), stderr=subprocess.STDOUT, cwd=root); time.sleep(3)
    on = lambda: one("GET", "/state")[0] == 401
    try:
        # отказ помнит сервер, а не браузер
        a, b = tab(br), tab(br); a.goto(url); a.wait_for_selector("[data-a=pwon]"); ok("первый вход: пароль предложен", not on()); shot(a, shots, "pass-ask")
        a.click("[data-a=pwlater]"); a.wait_for_timeout(500); b.goto(url); b.wait_for_selector("text=Раздач пока нет"); ok("после отказа не предлагают и в другом браузере", not b.locator("[data-a=pwon]").count() and not a.locator(".box").count())
        s = json.load(open(root + "/cfg/settings.json")); s.pop("PasswordDeclined"); srv.terminate(); srv.wait(20); json.dump(s, open(root + "/cfg/settings.json", "w"))
        srv = subprocess.Popen([binary, "--path", root + "/cfg", "--port", str(port), "--ip", "127.0.0.1"], stdout=open(root + "/out.log", "ab"), stderr=subprocess.STDOUT, cwd=root); time.sleep(3)
        for w, h in ((1200, 800), (360, 640)):
            a.set_viewport_size({"width": w, "height": h}); a.goto(url); a.reload(); a.wait_for_selector("[data-a=pwon]"); ok(f"{w}: вопрос помещается", wide(a) <= 0 and not small(a), small(a)); a.click("[data-a=pwon]")
            ok(f"{w}: сразу просит пароль и предупреждает о Kodi", a.evaluate("document.activeElement.id") == "pp" and "Kodi" in a.inner_text("#pw") and wide(a) <= 0 and not small(a), a.inner_text("#pw")); shot(a, shots, f"pass-form-{w}")
        a.click("#pw button.p"); a.wait_for_selector("#msg:has-text('нужны и имя, и пароль')"); ok("пустой пароль не ставится", not on() and a.is_visible("#pw"))
        a.fill("#pp", "мой #1 \"п\""); one("POST", "/torrents", {"action": "add", "link": "b" * 40, "title": "Новая"}); a.set_viewport_size({"width": 1200, "height": 800}); a.wait_for_selector(".t:has-text('Новая')"); ok("набранное не пропадает", a.input_value("#pp") == 'мой #1 "п"')
        a.click("[data-a=pwno]"); ok("не ввели — пароля нет, вопрос остался", not on() and a.is_visible("[data-a=pwon]")); a.click("[data-a=pwon]")
        # обычный порт перевели на HTTPS: набранный пароль не должен уйти открытым текстом
        c = tab(br); c.goto(url); c.wait_for_selector("[data-a=pwon]"); c.click("[data-a=pwon]"); c.fill("#pp", "чужой"); c.route("**/modules", lambda r: r.abort())
        c.click("[data-a=set]"); c.wait_for_timeout(1000); ok("список модулей недоступен — форма пароля закрыта", not c.locator("#pw").count() and not c.locator("[data-a=pwon]").count()); c.context.close()
        b.reload(); b.wait_for_selector("[data-a=pwon]"); b.click("[data-a=pwon]"); b.fill("#pp", "чужой")
        a.fill("#pu", "Дом "); a.fill("#pp", "мой #1 \"п\""); a.click("#pw button.p"); a.wait_for_selector("#pw", state="detached"); ok("пароль включён", on())
        a.wait_for_timeout(5000); ok("страница работает дальше", a.locator(".t:has-text('Новая')").count() == 1 and "Мбит/с" in a.inner_text("#st") and not a.locator(".box").count(), a.inner_text("body"))
        a.reload(); a.wait_for_selector(".t:has-text('Новая')"); ok("и после обновления", True); a.click("[data-a=set]"); a.wait_for_selector("#m-password"); ok("в настройках включён", a.is_checked("#m-password")); shot(a, shots, "pass-on")
        b.click("#pw button.p"); b.wait_for_timeout(1000); ok("второе окно пароль не переписало", on() and one("GET", "/state", Authorization="Basic " + base64.b64encode('Дом:мой #1 "п"'.encode()).decode())[0] == 200)
        a.fill("#ms-password-password", "другой"); a.keyboard.press("Tab"); a.wait_for_timeout(4000); ok("смена в настройках страницу не выбрасывает", a.locator("#m-password").count() == 1 and a.is_checked("#m-password") and one("GET", "/state", Authorization="Basic " + base64.b64encode("Дом:другой".encode()).decode())[0] == 200)
        a.click("[data-a=back]") if a.is_visible(".bk") else a.click("[data-a=set]"); a.reload(); a.wait_for_selector(".t:has-text('Новая')"); ok("и после обновления пускает", True)
        log = open(root + "/out.log", encoding="utf-8").read(); ok("пароля нет в журнале", "мой #1" not in log and "другой" not in log and "чужой" not in log, log[-500:]); ok("пароль: ошибок в консоли нет", not a.errs, a.errs)
        a.context.close(); b.context.close()
    finally:
        srv.terminate(); srv.wait(20)
        if bad: print(open(root + "/out.log").read()[-3000:])
        shutil.rmtree(root, ignore_errors=True)


def conffile(br, binary, shots):
    """Правка torrserver.conf со страницы: строки, перезапуск, отмена, сброс, закрытый файл."""
    root = tempfile.mkdtemp(prefix="webconf-"); os.makedirs(root + "/cfg"); path = root + "/cfg/torrserver.conf"
    first = f"# мои пояснения\n[server]\n#idle_timeout = 30 s   # когда закрывать\nlisten = 127.0.0.1\nport = {PORT}\n\n[cache]\nsize = 512 MB   # хватает\n"
    open(path, "w", encoding="utf-8").write(first)
    # порт задан в файле, а не ключом: иначе страница его не меняет
    srv = subprocess.Popen([binary, "--path", root + "/cfg"], stdout=open(root + "/out.log", "ab"), stderr=subprocess.STDOUT, cwd=root); time.sleep(3); api("POST", "/password", {"decline": True})
    pg = tab(br); state = lambda: api.json("GET", "/conf"); item = lambda k: next(i for i in state()["items"] if i["key"] == k)
    try:
        pg.goto(URL + "/#settings"); pg.wait_for_selector("[data-a='grp:cache']"); group(pg, "server", "cache", "speed", "cpu", "log", "danger")
        field(pg, "server.idle_timeout", "2 min"); ok("в панели видно, что изменится", "30 s → 2 min" in pg.inner_text("#save")); shot(pg, shots, "conf-panel")
        save(pg); ok("строка образца включена, пояснения целы", conf(root) == first.replace("#idle_timeout = 30 s ", "idle_timeout = 2 min "), conf(root))
        ok("действует сразу", item("server.idle_timeout")["value"] == "2 min" and not item("server.idle_timeout")["waiting"])
        field(pg, "speed.rules", "until 5 min = 300 Mbit"); pg.click("[data-a=save]"); pg.wait_for_selector("textarea.bad"); ok("неполные правила не приняты", "until" not in conf(root))
        field(pg, "speed.vars", "internet = 400 Mbit"); field(pg, "speed.rules", "5 min = 0.7 * internet\nthen = 100 Mbit"); save(pg)
        ok("правила и величины в файле", "[vars]\ninternet = 400 Mbit" in conf(root) and "until 5 min = 0.7 * internet\nthen = 100 Mbit" in conf(root), conf(root))
        pg.click("[data-a=revert]"); pg.wait_for_selector(".box ul"); api("POST", "/conf", {"set": {"peers.dht": "no"}}); pg.click("[data-a=revert]"); pg.wait_for_selector("#msg:has-text('только что изменились')"); ok("чужую правку отмена не стирает", "dht = no" in conf(root) and "until" in conf(root)); api("POST", "/conf", {"undo": True}); api("POST", "/conf", {"set": {"speed.rules": ""}}); api("POST", "/conf", {"set": {"speed.rules": "5 min = 0.7 * internet\nthen = 100 Mbit"}}); pg.reload(); pg.wait_for_selector("[data-a=revert]"); group(pg, "speed", "cpu")
        pg.click("[data-a=revert]"); pg.wait_for_selector(".box ul"); ok("отмена сначала показывает список", "until" in pg.inner_text(".box:has(ul)")); shot(pg, shots, "conf-undo")
        pg.click("[data-a=revert]"); pg.wait_for_selector("#msg:has-text('Вернули')"); ok("отмена вернула файл", "\nuntil" not in conf(root) and "2 min" in conf(root), conf(root))
        field(pg, "cpu.cores", "1"); ok("предупреждение о перезапуске", "после перезапуска" in pg.inner_text("#save")); save(pg); ok("ждёт перезапуска", item("cpu.cores")["waiting"] and "ядер" in pg.inner_text(".box")); shot(pg, shots, "conf-restart")
        pg.click("[data-a=restart]"); pg.click("[data-a=restart]"); pg.wait_for_selector("#wait"); pg.wait_for_selector("[data-a='grp:cache']", timeout=30000)
        ok("перезапустился тем же процессом", srv.poll() is None and not item("cpu.cores")["waiting"] and item("cpu.cores")["value"] == "1")
        group(pg, "server"); busy = http.server.HTTPServer(("127.0.0.1", PORT + 9), C.Track); field(pg, "server.port", str(PORT + 9)); pg.click("[data-a=save]")
        pg.wait_for_selector("#o-server-port.bad"); ok("занятый порт не принят", str(PORT + 9) not in conf(root)); busy.server_close()
        pg.click("[data-a=save]"); pg.wait_for_selector("text=Всё равно сохранить"); ok("порт спрашивает подтверждение", str(PORT + 9) not in conf(root)); pg.click("[data-a=save]"); pg.wait_for_selector("#save", state="hidden"); ok("порт записан", f"port = {PORT + 9}" in conf(root))
        pg.click("[data-a=restart]"); pg.click("[data-a=restart]"); pg.wait_for_url(f"**:{PORT + 9}/", timeout=30000); pg.wait_for_selector("#link"); ok("страница открылась на новом порту", True)
        new = Api(PORT + 9); r = new("POST", "/conf", {"undo": True, "confirm": True}); ok("порт возвращён отменой", r[0] == 200 and f"port = {PORT}\n" in conf(root), r); new("POST", "/restart", {}); time.sleep(5)
        pg.goto(URL + "/#settings"); pg.wait_for_selector("[data-a='grp:cache']"); group(pg, "server", "cache", "danger")
        field(pg, "server.names", "tv.example.com"); pg.click("[data-a=save]"); pg.wait_for_selector("text=Всё равно сохранить"); ok("свои имена: объяснено, что изменится", "именам" in pg.inner_text("#save"), pg.inner_text("#save")); pg.click("[data-a=save]"); pg.wait_for_selector("#save", state="hidden")
        pg.click("[data-a='def:cache.size']"); ok("вернуть одну", "512 MB → 64 MB" in pg.inner_text("#save")); pg.click("[data-a=undo]")
        pg.click("[data-a='reset:all']"); t = pg.inner_text("#save"); ok("общий сброс показывает список", "512 MB → 64 MB" in t and "не сбрасываются" in t and "tv.example" not in t, t); shot(pg, shots, "conf-reset"); save(pg)
        odd = [i["key"] for i in state()["items"] if i["value"] != i["default"] and i["key"] not in ("server.port", "server.listen", "server.names")]; ok("всё обычное, доступ не тронут", not odd and item("server.names")["value"] == "tv.example.com", odd)
        ok("пояснения пережили всё", "# мои пояснения" in conf(root) and "# хватает" in conf(root), conf(root))
        os.chmod(path, 0o444); pg.reload(); pg.wait_for_selector("[data-a='grp:cache']"); group(pg, "cpu"); was = conf(root); field(pg, "cpu.cores", "2"); pg.click("[data-a=save]"); pg.wait_for_selector("#save pre")
        ok("закрытый файл: показана строка", pg.inner_text("#save pre").strip() == "[cpu]\ncores = 2" and conf(root) == was, pg.inner_text("#save pre")); os.chmod(path, 0o600); pg.click("[data-a=nolines]")
        errs = [e for e in pg.errs if "CONNECTION_REFUSED" not in e]; ok("настройки: ошибок в консоли нет", not errs, errs)  # отказ в связи — это перезапуск
        pg.set_viewport_size({"width": 360, "height": 640}); pg.reload(); pg.wait_for_selector(".gh"); pg.check("#hints")
        while pg.locator(".gh[aria-expanded=false]").count(): pg.locator(".gh[aria-expanded=false]").first.click()
        pg.click("[data-a=revert]"); ok("телефон 360: всё помещается", wide(pg) <= 0 and not small(pg), (wide(pg), small(pg)))
        pg.context.close()
    finally:
        srv.terminate(); srv.wait(20)
        if bad: print(open(root + "/out.log").read()[-3000:])
        shutil.rmtree(root, ignore_errors=True)


def phone(p, br, shots):
    pg = tab(br, 390, 780, has_touch=True, is_mobile=True, device_scale_factor=2, user_agent=p.devices["Pixel 5"]["user_agent"])
    pg.goto(URL); pg.wait_for_selector(".t"); pg.tap("[data-a=more]"); shot(pg, shots, "phone-list"); ok("телефон: список виден, раздача скрыта", not pg.is_visible(".c"))
    ok("телефон: список не шире экрана", wide(pg) <= 0, wide(pg)); ok("телефон: кнопки списка под палец", not small(pg), small(pg))
    pg.set_viewport_size({"width": 360, "height": 640}); ok("телефон 360: шапка в одну строку", wide(pg) <= 0 and pg.locator("header").bounding_box()["height"] < 64 and not overlap(pg, "header", "b,.tab,.st")); pg.set_viewport_size({"width": 390, "height": 780})
    pg.tap(".t"); pg.wait_for_selector(".f"); ok("телефон: открылась раздача, список скрыт", not pg.is_visible(".l") and pg.is_visible(".bk"))
    pg.tap("[data-a=test]"); ok("телефон: вопрос перед проверкой помещается", wide(pg) <= 0 and pg.is_visible(".box") and not small(pg), small(pg)); shot(pg, shots, "phone-torrent"); pg.tap("[data-a=notest]")
    ok("Android: кнопка приложения", (pg.get_attribute(".row a.b", "href") or "").startswith("intent://nas"))
    pg.go_back(); pg.wait_for_selector(".l", state="visible"); ok("системная «Назад» ведёт в список", pg.is_visible(".t"))
    pg.tap("[data-a=set]"); pg.wait_for_selector("#m-web"); group(pg, "server", "test"); pg.tap("[data-a='hint:server.as_torrserver']"); pg.tap("[data-a='hint:server.responsive']"); shot(pg, shots, "phone-settings"); pg.check("#hints")
    while pg.locator(".gh[aria-expanded=false]").count(): pg.locator(".gh[aria-expanded=false]").first.tap()
    ok("телефон: все настройки не шире экрана", wide(pg) <= 0, wide(pg)); ok("телефон: настройки под палец", not small(pg), small(pg))
    o = overlap(pg, ".s", ":scope>div,:scope>.v,:scope>.h"); ok("телефон: надписи настроек не налезают", not o, o[:5])
    field(pg, "cache.size", "2 GB"); pg.wait_for_selector("#save", state="visible"); ok("телефон: панель сохранения в экране", pg.evaluate("(()=>{const r=document.querySelector('#save').getBoundingClientRect();return r.left>=0&&r.right<=innerWidth&&r.bottom<=innerHeight})()")); pg.tap("[data-a=undo]")
    pg.tap(".bk"); pg.wait_for_selector(".t"); ok("«‹ Раздачи» ведёт в список", pg.is_visible(".l")); ok("телефон: ошибок в консоли нет", not pg.errs, pg.errs)
    many = [{"hash": f"{i:040x}", "title": f"Раздача {i}", "torrent_size": 1 << 30, "stat": 5} for i in range(1, 60)]
    pg.route("**/torrents", lambda r: r.fulfill(json=many)); pg.reload(); pg.wait_for_selector(".t >> nth=50"); pg.evaluate("window.scrollTo(0,1500)"); pg.wait_for_timeout(200)
    pg.locator(".t").nth(28).tap(); pg.wait_for_timeout(300); top = pg.evaluate("scrollY"); pg.go_back(); pg.wait_for_timeout(300); ok("список возвращается на то же место", top == 0 and abs(pg.evaluate("scrollY") - 1500) < 80)
    pg.context.close()


def manual(p, br, shots):
    """Вкладка «Инструкции»: главы, поиск, ссылки, язык, телефон. Каждая глава открыта, каждая ссылка внутри ведёт на место."""
    pg = tab(br); pg.goto(URL); pg.wait_for_selector(".t"); pg.click("[data-a=man]"); pg.wait_for_selector("#toc a")
    text = api("GET", "/manual.ru.md")[2].decode(); heads = [l for l in re.sub(r"(?ms)^```.*?^```$", "", text).split("\n") if re.match("#{2,4} ", l)]
    n = sum(l.startswith("## ") for l in heads); ok(f"главы в оглавлении: {n}", pg.locator("#toc a").count() == n and n > 10); shot(pg, shots, "pc-manual")
    ids, links, broad, raw = [], set(), [], []
    for h in pg.evaluate("[...document.querySelectorAll('#toc a')].map(a=>a.getAttribute('href'))"):
        pg.evaluate("h=>{location.hash=h}", h); pg.wait_for_function("h=>document.getElementById('m-'+decodeURIComponent(h.slice(8)))", arg=h)
        ids += pg.evaluate("[...document.querySelectorAll('.md [id^=m-]')].map(e=>e.id.slice(2))"); links |= set(pg.evaluate("[...document.querySelectorAll('.md a[href^=\"#manual/\"]')].map(a=>decodeURIComponent(a.getAttribute('href').slice(8)))"))
        if wide(pg) > 0: broad.append(h)
        raw += re.findall(r"\*\*.{0,30}|\]\(.{0,30}|\|[-| ]{3,}", pg.evaluate("[...document.querySelectorAll('.md :not(pre):not(code)')].filter(e=>!e.closest('pre')).map(e=>[...e.childNodes].filter(n=>n.nodeType==3).map(n=>n.data).join('')).join('\\n')"))
    ok(f"показаны все заголовки: {len(heads)}", len(ids) == len(set(ids)) == len(heads), (len(ids), len(set(ids)))); ok("ссылки внутри ведут на место", links <= set(ids), links - set(ids)); ok("разметка не видна как текст", not raw, raw[:5]); ok("главы не шире экрана", not broad, broad)
    pg.fill("#mq", "cache size"); ok("поиск ставит настройку первой", "[cache] size" in pg.locator("#toc a").first.inner_text(), pg.locator("#toc a").first.inner_text()); pg.locator("#toc a").first.click(); pg.wait_for_selector("#m-cache-size", state="visible")
    top = pg.evaluate("document.getElementById('m-cache-size').getBoundingClientRect().top"); ok("открыта на нужной строке", 0 <= top < 400, top); pg.wait_for_timeout(2500); ok("опрос не сбивает место и поиск", abs(pg.evaluate("document.getElementById('m-cache-size').getBoundingClientRect().top") - top) < 2 and pg.input_value("#mq") == "cache size"); shot(pg, shots, "pc-manual-search")
    pg.fill("#mq", "ыыы"); ok("ничего не найдено", not pg.locator("#toc a").count()); pg.fill("#mq", "")
    pg.evaluate("document.execCommand=()=>{window.copied=document.activeElement.value;return true}"); pg.click("[data-a=mai]"); link = pg.evaluate("window.copied") or ""; ok("адрес для ИИ копируется и открывается", link.endswith("/llms.txt") and api("GET", link.replace(URL, ""))[2].startswith(b"# "), link)
    pg.click("[data-a=set]"); pg.wait_for_selector("[data-a='grp:page']"); group(pg, "page"); pg.select_option("#lang", "en"); pg.click("[data-a=man]"); pg.wait_for_selector("#toc a:has-text('Settings file')"); ok("английский текст", pg.inner_text("[data-a=man]") == "Manual"); shot(pg, shots, "pc-manual-en")
    pg.click("[data-a=man]"); ok("вторым нажатием — обратно к раздачам", pg.locator(".t").count() > 0 and not pg.locator("#toc").count()); ok("инструкции: ошибок в консоли нет", not pg.errs, pg.errs); pg.context.close()
    pg = tab(br, 390, 780, has_touch=True, is_mobile=True, device_scale_factor=2, user_agent=p.devices["Pixel 5"]["user_agent"]); pg.goto(URL); pg.wait_for_selector(".t"); pg.tap("[data-a=man]"); pg.wait_for_selector("#toc a")
    ok("телефон: сначала оглавление", pg.is_visible("#toc") and not pg.is_visible(".md")); ok("телефон: оглавление под палец", wide(pg) <= 0 and not small(pg), small(pg)); shot(pg, shots, "phone-manual")
    pg.fill("#mq", "cache size"); pg.locator("#toc a").first.tap(); pg.wait_for_selector("#m-cache-size"); ok("телефон: глава на весь экран", not pg.is_visible("#toc") and wide(pg) <= 0, wide(pg)); shot(pg, shots, "phone-manual-text")
    pg.tap(".bk"); pg.wait_for_selector("#toc", state="visible"); ok("телефон: назад — в оглавление, поиск на месте", pg.is_visible("#toc") and pg.input_value("#mq") == "cache size"); pg.fill("#mq", "")
    for w in (390, 360):
        pg.set_viewport_size({"width": w, "height": 740}); ok(f"телефон {w}: шапка с тремя вкладками помещается", wide(pg) <= 0 and not overlap(pg, "header", "b,.tab,.st"))
    ok("телефон: ошибок в инструкциях нет", not pg.errs, pg.errs); pg.context.close()


class Tmdb(http.server.BaseHTTPRequestHandler):
    """Подставной TMDB вместе с картинками. Имя постера — по названию, чтобы видеть, что искали."""
    said = []
    def do_GET(self):
        u = U.urlsplit(self.path); q = dict(U.parse_qsl(u.query)); kind = "application/json"; code = 200
        if u.path.startswith("/t/p/"): kind, b = "image/svg+xml", b'<svg xmlns="http://www.w3.org/2000/svg" width="66" height="99"><rect width="66" height="99" fill="%s"/></svg>' % (b"#369" if "-0" in u.path else b"#963")
        else:
            self.said.append((q["language"], q["query"])); w = q["query"]; n = "".join(f"{ord(c):x}" for c in w[:6]); time.sleep(1.5 if w.startswith("Медленный") else 0)
            code = 500 if w.startswith("Сбой") else 200; b = json.dumps({"results": [{"poster_path": f"/{q['language']}-{n}-{i}.svg"} for i in range(0 if w.startswith("Пусто") else 15)]}).encode()
        self.send_response(code); self.send_header("Content-Type", kind); self.send_header("Content-Length", str(len(b))); self.end_headers()
        try: self.wfile.write(b)
        except OSError: pass
    def log_message(self, *a): pass


def posters(br, root, shots):
    """Постеры из TMDB: при добавлении, в «Изменить», у файлов; без модуля страница прежняя."""
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 18314), Tmdb); srv.daemon_threads = True; threading.Thread(target=srv.serve_forever, daemon=True).start(); said, at = Tmdb.said, "http://nas:18314"
    every = lambda: {t["hash"]: (t["title"], t["category"], t["poster"]) for t in api.json("POST", "/torrents", {"action": "list"})}
    pic = lambda w, i=0, l="ru": f"{at}/t/p/w300/{l}-{''.join(f'{ord(c):x}' for c in w[:6])}-{i}.svg"
    def until(f, sec=6):
        end = time.time() + sec
        while not f() and time.time() < end: time.sleep(.05)
        return f()
    mag = lambda c, dn: f"magnet:?xt=urn:btih:{c * 40}&dn={U.quote_plus(dn)}"
    sets = api.json("POST", "/settings", {"action": "get"}); sets["TMDBSettings"] = {"APIKey": "", "APIURL": ""}; api("POST", "/settings", {"action": "set", "sets": sets})  # в compare.SETS ключ «x»
    pg = tab(br); pg.goto(URL); pg.click("[data-a=more]"); ok("модуль выключен: ничего лишнего", not pg.locator("#pka").count()); pg.goto(URL + "/#settings"); pg.wait_for_selector("#m-tmdb")
    pg.check("#m-tmdb"); pg.wait_for_selector("text=нужен ключ API"); ok("включили без ключа: сказано, где взять", "themoviedb.org/settings/api" in pg.inner_text("#out")); pg.click("[data-a='hint:tmdb.key']"); shot(pg, shots, "pc-tmdb")
    api("POST", "/modules", {"action": "set", "id": "tmdb", "enabled": True, "settings": {"url": "http://127.0.0.1:18314", "images": at, "images_ru": at}}); pg.fill("#ms-tmdb-key", "KEYTMDB77"); pg.keyboard.press("Tab"); pg.wait_for_selector("text=нужен ключ API", state="detached")
    ok("ключ принят и на странице не виден", "KEYTMDB77" not in pg.content() and pg.get_attribute("#ms-tmdb-key", "placeholder") == "задан")

    pg.goto(URL); pg.reload(); pg.wait_for_selector("#link"); pg.fill("#link", mag("1", "Большой куш / Snatch (2000) BDRip 1080p")); pg.click("[data-a=more]"); pg.wait_for_selector("#pka .pk button")
    ok("открыли поля: искали по названию без лишнего", said == [("ru", "Большой куш")], said); ok("первый подставлен, предложено двенадцать", pg.input_value("#ap") == pic("Большой куш") and pg.locator("#pka .pk button").count() == 12, pg.input_value("#ap"))
    pg.wait_for_timeout(300); ok("картинки видны", pg.evaluate("[...document.querySelectorAll('#pka img')].every(i=>i.naturalWidth>0)")); shot(pg, shots, "pc-poster-add")
    pg.click("[data-a='pset:a3']"); ok("выбран другой", pg.input_value("#ap") == pic("Большой куш", 3)); pg.fill("#an", "Другое имя"); until(lambda: len(said) > 1); pg.wait_for_timeout(300)
    ok("после выбора новое название постер не меняет, а предлагает", said[-1] == ("ru", "Другое имя") and pg.input_value("#ap") == pic("Большой куш", 3) and pic("Другое имя") in pg.inner_html("#pka"), said)
    pg.click("[data-a='plang:a']"); ok("язык: ищем по-английски и подставляем", until(lambda: pg.input_value("#ap") == pic("Другое имя", 0, "en")) and pg.inner_text("[data-a='plang:a']") == "EN" and pg.evaluate("document.activeElement.getAttribute('data-a')") == "plang:a", said)
    pg.click("[data-a='plang:a']"); until(lambda: pg.input_value("#ap") == pic("Другое имя")); pg.click("#add button.p"); pg.wait_for_selector("h1:has-text('Другое имя')"); ok("записан вместе с раздачей", every()["1" * 40] == ("Другое имя", "", pic("Другое имя")), every())

    # поля не открывали: постер ставится сам, как в TorrServer
    pg.fill("#link", mag("2", "Dune.Part.Two.2024.2160p.WEB-DL")); pg.click("#add button.p"); ok("без полей — первый найденный", until(lambda: every().get("2" * 40, [""] * 3)[2] == pic("Dune Part Two")), every()); ok("название не тронуто", every()["2" * 40][0].startswith("Dune"), every())
    pg.fill("#link", mag("3", "Убранный")); pg.click("[data-a=more]"); pg.wait_for_selector("#pka .pk"); pg.click("[data-a='pclr:a']"); ok("убрали — поле пусто", pg.input_value("#ap") == ""); pg.click("#add button.p"); until(lambda: "3" * 40 in every()); pg.wait_for_timeout(800); ok("убранный сам не возвращается", every()["3" * 40][2] == "", every())
    n = len(said); pg.fill("#link", mag("1", "Большой куш")); pg.click("#add button.p"); pg.wait_for_selector("#msg:has-text('уже есть')"); pg.wait_for_timeout(400); ok("повтор ничего не ищет", len(said) == n and every()["1" * 40][2] == pic("Другое имя"), said[n:])
    pg.click("[data-a=more]"); pg.fill("#an", "Пусто"); pg.wait_for_selector("#pka >> text=Постер не нашёлся"); pg.fill("#an", "Сбой"); pg.wait_for_selector("#pka >> text=TMDB ответил кодом 500"); ok("не нашёлся и сбой — сказано", pg.input_value("#ap") == "")
    pg.fill("#an", "Медленный"); pg.click("[data-a='pfind:a']"); pg.fill("#an", "Быстрый"); pg.click("[data-a='pfind:a']"); until(lambda: pg.input_value("#ap") == pic("Быстрый")); pg.wait_for_timeout(1700); ok("поздний ответ не затирает новый", pg.input_value("#ap") == pic("Быстрый"), pg.input_value("#ap"))
    pg.fill("#an", "Прежний"); pg.click("[data-a='pfind:a']"); until(lambda: pg.input_value("#ap") == pic("Прежний")); pg.fill("#link", mag("4", "Пусто")); pg.fill("#an", ""); ok("сменили ссылку — прежний постер снят сразу", pg.input_value("#ap") == ""); pg.click("#add button.p"); until(lambda: "4" * 40 in every()); pg.wait_for_timeout(500); ok("и новой раздаче не достался", every()["4" * 40][2] == "", every())
    n = len(said); b32 = base64.b32encode(bytes.fromhex("4" * 40)).decode(); pg.goto(URL); pg.wait_for_selector(".t"); pg.fill("#link", f"magnet:?xt=urn:btih:{b32}&dn=" + U.quote("Дюна")); pg.click("[data-a=more]"); until(lambda: pg.input_value("#ap") == pic("Дюна")); pg.click("#add button.p"); pg.wait_for_timeout(1000); ok("повтор другой ссылкой: в записанном постер не появился", every()["4" * 40][2] == "", every()); pg.click("[data-a=more]")
    pg.fill("#ap", "http://nas:18310/own.svg"); pg.fill("#an", "Ещё"); pg.wait_for_timeout(1000); ok("свой адрес поиск не меняет", pg.input_value("#ap") == "http://nas:18310/own.svg")
    pg.fill("#an", "Пусто"); pg.click("[data-a='plang:a']"); pg.wait_for_selector("#pka >> text=Постер не нашёлся"); ok("смена языка без находок свой адрес не стирает", pg.input_value("#ap") == "http://nas:18310/own.svg"); pg.click("[data-a='plang:a']")
    pg.fill("#an", "Быстрый"); pg.click("[data-a='pfind:a']"); pg.wait_for_selector("#pka .pk button"); pg.route("**/tmdb/search*", lambda r: (time.sleep(1), r.continue_())); pg.click("[data-a='plang:a']"); pg.click("[data-a='pclr:a']"); pg.wait_for_timeout(1800); ok("поздний ответ не затирает выбор человека", pg.input_value("#ap") == "", pg.input_value("#ap")); pg.unroute("**/tmdb/search*"); pg.click("[data-a='plang:a']"); pg.click("[data-a=more]")

    # «Изменить»
    pg.goto(URL + "/#" + "3" * 40); pg.click("[data-a=ren]"); ok("«Изменить» без постера: предложен первый", until(lambda: pg.input_value("#poster") == pic("Убранный")), pg.input_value("#poster")); pg.click("[data-a='pset:r1']"); shot(pg, shots, "pc-poster-edit")
    ok("до «Сохранить» ничего не записано", every()["3" * 40][2] == ""); pg.click("form#ren .row button.p"); pg.wait_for_selector("#ren", state="detached"); ok("выбранный записан", every()["3" * 40] == ("Убранный", "", pic("Убранный", 1)), every())
    pg.click("[data-a=ren]"); pg.wait_for_selector("#pkr .pk button"); ok("постер есть: только предлагаем", pg.input_value("#poster") == pic("Убранный", 1)); pg.click("[data-a='pclr:r']"); pg.click("form#ren .row button.p"); pg.wait_for_selector("#ren", state="detached"); ok("убрать можно", every()["3" * 40][2] == "", every())

    # файлы
    n = len(said); pg.set_input_files("#file", root + "/t.torrent"); ok("файл .torrent: постер ставится сам", until(lambda: every().get(C.HASH, [""] * 3)[2].startswith(at)), every()); ok("название файла прежнее", every()[C.HASH][0] == C.INFO["name"], every())
    api("POST", "/torrents", {"action": "set", "hash": C.HASH, "title": "Моё", "poster": ""}); pg.wait_for_selector(".t:has-text('Моё')"); n = len(said); pg.set_input_files("#file", root + "/t.torrent"); pg.wait_for_timeout(1000); ok("повторный файл ничего не ищет", len(said) == n and every()[C.HASH][2] == "", (said[n:], every()))
    ok("ключа в журнале нет", "KEYTMDB77" not in open(root + "/out.log").read()); ok("постеры: ошибок в консоли нет", not [e for e in pg.errs if "status of 502" not in e and "own.svg" not in e and "ERR_CONNECTION" not in e], pg.errs); pg.context.close()

    ph = tab(br, 390, 780, has_touch=True, is_mobile=True); ph.goto(URL); ph.tap("[data-a=more]"); ph.fill("#an", "Телефон"); ph.wait_for_selector("#pka .pk button"); ph.wait_for_timeout(300); ok("телефон: постеры не шире экрана, кнопки под палец", wide(ph) <= 0 and not small(ph), (wide(ph), small(ph))); shot(ph, shots, "phone-poster-add"); ph.context.close()
    api("POST", "/modules", {"action": "set", "id": "tmdb", "enabled": False, "settings": {"key": None, "url": None, "images": None, "images_ru": None}}); srv.shutdown()
    for h in every(): api("POST", "/torrents", {"action": "rem", "hash": h})


def faked(br, shots):
    """Модули, которых в сборке пока нет."""
    m = lambda id, **k: dict({"id": id, "enabled": True, "state": "running", "default": False, "source": "default", "restart_required": False, "error": "", "settings": []}, **k)
    s = lambda key, value, **k: dict({"key": key, "type": "string", "value": value, "changed": bool(value)}, **k)
    mods = [m("web"), m("viewed"), m("mediainfo"), m("search_rutor", source="app"), m("новый_модуль", enabled=False, state="off"),
            m("dlna", state="failed", error="порт 1900 занят <b>", settings=[s("name", "ТВ")]), m("fuse", enabled=False, state="unavailable", error="нет /dev/fuse"),
            m("https", settings=[s("port", 8091)]), m("search_torznab", settings=[s("url", "http://a"), {"key": "key", "type": "secret", "set": True, "changed": True}, s("categories", "")])]
    names = ["Show.S01E01.mkv", "Show.S01E02<img src=x onerror=window.pwned=1>.mkv", "Show.S02E01.mkv", "readme.txt"]
    tor = [{"hash": C.HASH, "title": "Сериал", "category": "tv", "torrent_size": 9 << 30, "stat": 3, "poster": "javascript:alert(1)", "file_stats": [{"id": i + 1, "path": "Show/" + n, "length": 3 << 30} for i, n in enumerate(names)]}]
    sent, pg = [], tab(br)

    def modules(r):
        if r.request.method == "POST": sent.append(r.request.post_data_json); r.fulfill(json=mods[0])
        else: r.fulfill(json={"modules": mods})
    find = lambda t, seed: [{"Title": t, "Size": "1 GB", "Seed": seed, "Magnet": "magnet:?xt=urn:btih:" + C.HASH}]
    pg.route("**/modules", modules); pg.route("**/torrents", lambda r: r.fulfill(json=tor)); pg.route("**/viewed", lambda r: (sent.append(r.request.post_data_json), r.fulfill(json=[{"hash": C.HASH, "file_index": 1}])))
    pg.route("**/ffp/**", lambda r: r.fulfill(json={"streams": [{"codec_type": "audio", "codec_name": "ac3", "channels": 6, "tags": {"language": "rus", "title": "<img src=x onerror=window.pwned=1>"}}]}))
    pg.route("**/search/?query=*", lambda r: r.fulfill(json=find("Из Torznab", 5) if "torznab" in r.request.url else find("Из Rutor <i>", 50)))
    ssl = {"port": "8443", "read_only": False, "cert_from_flags": False, "cert": {"source": "self-signed", "not_after": "2037-01-02T00:00:00Z", "error": "<img src=x onerror=window.pwned=1>"}}; asked = []
    def tls(r): asked.append((r.request.url.rsplit("/", 1)[1], r.request.post_data or "")); r.fulfill(json=ssl)
    pg.route("**/ssl/*", tls)
    pg.goto(URL + "/#" + C.HASH); pg.wait_for_selector("#season"); pg.wait_for_selector("[data-seen='1']:checked"); ok("отметка просмотра", True)
    ok("первый сезон", pg.locator(".f").count() == 2); ok("имя файла — только текст", "<img src=x" in pg.inner_text(".f >> nth=1") and not pg.locator(".f img").count()); pg.select_option("#season", "2"); ok("второй сезон", pg.locator(".f").count() == 1)
    pg.click("[data-a='probe:3']"); pg.wait_for_selector("text=audio ac3 6 ch rus <img"); ok("дорожки", True)
    pg.check("[data-seen='3']"); pg.wait_for_timeout(200); ok("отметка отправлена", any(x.get("action") == "set" and x.get("file_index") == 3 for x in sent), sent)
    pg.fill("#link", "фильм"); pg.click("#add button.p"); pg.wait_for_selector("text=Из Torznab"); ok("поиск: оба источника, больше раздающих выше", pg.locator("[data-a='take:0']").locator("..").inner_text().startswith("Из Rutor <i>"))
    pg.click("[data-a=set]"); pg.wait_for_selector("#m-dlna"); t = pg.inner_text("#out"); ok("сбой модуля объяснён", "порт 1900 занят <b>" in t and "не запустился" in t, t[:300]); ok("недоступный нельзя включить", pg.is_disabled("#m-fuse")); ok("незнакомый модуль показан", "новый_модуль" in t)
    pg.wait_for_selector("[data-a='ssl:regenerate']"); ok("сертификат: срок и адрес", "2037" in pg.inner_text("#out") and pg.locator("a[href='https://nas:8443/']").count() == 1)
    pg.click("[data-a='ssl:regenerate']"); one = len(asked); pg.click("[data-a='ssl:regenerate']"); pg.wait_for_timeout(200); ok("новый сертификат — со второго нажатия", one == 1 and asked[-1][0] == "regenerate", asked)
    pem = lambda n: {"name": n, "mimeType": "", "buffer": f"-----BEGIN {n}-----".encode()}
    with pg.expect_file_chooser() as f: pg.click("[data-a='ssl:file']")
    n = len(asked); f.value.set_files([pem("CERTIFICATE")]); pg.wait_for_timeout(300); ok("одного файла мало", len(asked) == n, asked)
    with pg.expect_file_chooser() as f: pg.click("[data-a='ssl:file']")
    f.value.set_files([pem("PRIVATE KEY"), pem("CERTIFICATE")]); pg.wait_for_timeout(300); ok("загрузка: сертификат и ключ на своих местах", asked[-1][0] == "upload" and re.search(r'name="key".*?PRIVATE KEY.*?name="cert".*?CERTIFICATE', asked[-1][1], re.S), asked[-1])
    ok("ключ не показан", pg.input_value("#ms-search-torznab-key") == "" and pg.get_attribute("#ms-search-torznab-key", "placeholder") == "задан"); pg.fill("#ms-search-torznab-url", "http://c"); pg.keyboard.press("Tab"); pg.wait_for_timeout(200)
    ok("строка модуля отправлена", sent[-1] == {"action": "set", "id": "search_torznab", "settings": {"url": "http://c"}}, sent[-1]); shot(pg, shots, "pc-modules")
    pg.check("[id='m-новый_модуль']"); pg.wait_for_timeout(200); ok("незнакомый модуль включается", sent[-1] == {"action": "set", "id": "новый_модуль", "enabled": True}, sent[-1])
    ok("подмена: ошибок в консоли нет, чужое не исполнилось", not pg.errs and not pg.evaluate("window.pwned"), pg.errs); pg.context.close()


if __name__ == "__main__": sys.exit(main())

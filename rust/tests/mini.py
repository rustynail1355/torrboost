#!/usr/bin/env python3
"""TorrBoost Mini: каких модулей нет, что об этом сказано и что без HTTPS он не запускается, если его просили.

python3 tests/mini.py <программа Mini> [образец настроек Mini]. Сеть не нужна. Просмотр проверяет compare.py, страницу — page.py.
"""
import base64, json, os, re, subprocess, sys, tempfile, time, urllib.error, urllib.request
BIN = os.path.abspath(sys.argv[1]); PORT = 18930; bad = 0
QUIET = "[peers]\nupnp = no\nlpd = no\ndht = no\n[trackers]\nlist = no\n"


def say(name, got, want=True):
    global bad
    ok = want(got) if callable(want) else got == want
    bad += not ok; print("ок  " if ok else "НЕТ ", name, "" if ok else f"получено {got!r}", flush=True)


class Srv:
    def __init__(self, conf="", *keys, files={}):
        global PORT
        PORT += 1; self.port, self.dir = PORT, tempfile.mkdtemp(prefix="mini-")
        for n, t in {"torrserver.conf": QUIET + conf, **files}.items(): open(f"{self.dir}/{n}", "w").write(t)
        self.out = open(self.dir + "/out", "w")
        self.p = subprocess.Popen([BIN, "--path", self.dir, "--port", str(PORT), "--ip", "127.0.0.1", *keys], stdout=self.out, stderr=self.out)
        for _ in range(100):
            if self.p.poll() is not None: break
            try: self.req("GET", "/echo"); break
            except OSError: time.sleep(.05)

    def req(self, m, path, body=None, **head):
        r = urllib.request.Request(f"http://127.0.0.1:{self.port}{path}", json.dumps(body).encode() if body is not None else None, {"Content-Type": "application/json", **head}, method=m)
        try:
            with urllib.request.urlopen(r, timeout=10) as a: return a.status, a.read().decode()
        except urllib.error.HTTPError as e: return e.code, e.read().decode()

    def log(self): return open(self.dir + "/out").read()

    def stop(self): self.p.terminate(); self.p.wait(20); return self.log()


s = Srv()
say("в программе только страница и пароль", sorted(m["id"] for m in json.loads(s.req("GET", "/modules")[1])["modules"]), ["password", "web"])
say("страница открывается", s.req("GET", "/")[0], 200)
say("настройки отметок не показаны", [i["key"] for i in json.loads(s.req("GET", "/conf")[1])["items"]], lambda k: "server.port" in k and not {"server.viewed_days", "server.keep_position"} & set(k))
say("/viewed: list, set и rem — 404", [s.req("POST", "/viewed", {"action": a, "hash": "0" * 40, "file_index": 1})[0] for a in ("list", "set", "rem")], [404] * 3)
say("прочего нет", {p: s.req("GET", p)[0] for p in ("/waf", "/subs/x/1", "/ffp/status", "/swagger", "/msx", "/dav", "/ssl/status", "/tmdb/search?query=x")}, lambda d: set(d.values()) == {404})
say("поиск отвечает «выключен», а не 404", [s.req("GET", p) for p in ("/search/?query=x", "/torznab/search/?query=x")], [(400, "[]")] * 2)
say("включить то, чего нет, нельзя", s.req("POST", "/modules", {"action": "set", "id": "viewed", "enabled": True})[0], 400)
evil = {"Origin": "http://evil.example"}
say("чужому сайту закрыто: стирать, модули, пароль, настройки", [s.req(m, p, b, **evil)[0] for m, p, b in (("POST", "/torrents", {"action": "wipe"}), ("GET", "/modules", None), ("POST", "/modules", {"action": "set", "id": "web", "enabled": False}), ("POST", "/password", {"user": "x", "password": "y"}), ("POST", "/conf", {"set": {"server.allow": "all"}}), ("GET", "/shutdown", None))], [403] * 6)
say("чужое имя сервера не принимается", s.req("GET", "/echo", Host="evil.example")[0], 421)
sets = json.loads(s.req("POST", "/settings", {"action": "get"})[1]); sets["UploadRateLimit"] = 1250
say("пульт меняет предел отдачи", (s.req("POST", "/settings", {"action": "set", "sets": sets})[0], json.loads(s.req("POST", "/settings", {"action": "get"})[1])["UploadRateLimit"]), (200, 1250))
say("пароль включается со страницы и закрывает", (s.req("POST", "/password", {"user": "a", "password": "b"})[0], s.req("GET", "/modules")[0], s.req("GET", "/echo")[0]), (200, 401, 200))
basic = lambda u, p: {"Authorization": "Basic " + base64.b64encode(f"{u}:{p}".encode()).decode()}
say("верный пароль пускает, неверный нет", [s.req("GET", "/modules", **basic("a", p))[0] for p in ("b", "c")], [200, 401])
log = s.stop()
say("имя в журнале, про обычные модули ни слова", ("TorrBoost Mini" in log, "не действует" in log), (True, False))
again = Srv(files={n: open(f"{s.dir}/{n}").read() for n in os.listdir(s.dir) if n.endswith((".json", ".conf"))}); say("после перезапуска пароль тот же", [again.req("GET", "/modules", **h)[0] for h in ({}, basic("a", "b"))], [401, 200]); again.stop()
s = Srv(files={"torrserver.conf": "", "settings.json": '{"BitTorr": {"DisableDHT": true, "DisableUPNP": true, "RetrackersMode": 0}}'}); log = s.stop(); text = open(s.dir + "/torrserver.conf").read()
say("пустой файл настроек стал образцом Mini", (len(sys.argv) < 3 or text == open(sys.argv[2]).read(), "TorrBoost Mini" in text, "dlna" in text, "был пуст" in log), (True, True, False, True))
s = Srv("", "--httpauth", files={"accs.db": '{"u": "p"}'}); say("--httpauth и accs.db", [s.req("GET", "/modules", **h)[0] for h in ({}, basic("u", "x"), basic("u", "p"))], [401, 401, 200]); s.stop()
s = Srv("[password]\nuser = f\npassword = g\n"); say("пароль из файла настроек", [s.req("GET", "/modules", **h)[0] for h in ({}, basic("f", "g"))], [401, 200]); s.stop()
for name, conf, files, up in (("белый список в settings.json", "", {"settings.json": json.dumps({"waf": {"whitelist": ["10.0.0.0/8"]}})}, False), ("белый список в wip.txt", "", {"wip.txt": "# дом\n10.0.0.0/8\n"}, False),
                              ("белый список, но запрет сайтов выключен", "[modules]\nsitefilter = no\n", {"wip.txt": "10.0.0.0/8\n"}, True), ("пустые списки", "", {"wip.txt": "# дом\n", "settings.json": json.dumps({"waf": {"whitelist": [], "blacklist": None, "referers": []}})}, True)):
    s = Srv(conf, files=files); code = s.p.poll(); log = s.stop() if code is None else s.log()
    say(f"{name}: {'работает молча' if up else 'не запускается и говорит почему'}", (code, "не запускаем" in log, "не действует" in log), (None, False, False) if up else (1, True, True))
s = Srv("[modules]\ndlna = yes\nhttps = yes\n[sitefilter]\nsites = a.example\n", "--webdav", files={"settings.json": json.dumps({"waf": {"referers": ["evil.example"]}})})
log = s.stop()
say("о включённом, но отсутствующем сказано", [m for m in ("dlna", "https", "sitefilter", "webdav") if f"Модуль {m} включён в настройках" in log] + ["waf"] * ("/waf не действует" in log), ["dlna", "https", "sitefilter", "webdav", "waf"])
for name, conf, keys in (("только HTTPS", "[modules]\nhttps = yes\n[https]\nonly = yes\n", ()), ("перевод на HTTPS", "[modules]\nhttps = yes\n[https]\nredirect = yes\n", ()), ("ключ --ssl", "", ("--ssl",))):
    s = Srv(conf, *keys); code = s.p.poll(); log = s.stop() if code is None else s.log()
    say(f"{name}: не запускается и говорит почему", (code, "не запускаем" in log), (1, True))
h = subprocess.run([BIN, "--help"], capture_output=True, text=True).stdout
say("в подсказке нет лишних ключей", [k for k in ("--ssl", "--webdav", "--tgtoken", "--fusepath", "--torrentsdir", "--searchwa", "--https-only") if k in h] + ["--httpauth"] * ("--httpauth" in h), ["--httpauth"])
if len(sys.argv) > 2:
    t = re.sub(r"(?m)^#(upnp|lpd|dht|list)( *)= \S+", r"\1\2= no", open(sys.argv[2]).read())
    t = re.sub(r"(?ms)^\[(server|modules)\]\n.*?(?=^\n)", lambda m: re.sub(r"(?m)^#(?!port|names)", "", m[0]), t)
    s = Srv(files={"torrserver.conf": t}); say("образец с включёнными строками работает", s.req("GET", "/modules")[0], 200); log = s.stop(); say("образец настроек читается без замечаний", "torrserver.conf," in log or "строка " in log, False)
    t = open(sys.argv[2]).read(); say("в образце только свои модули", [x for x in ("dlna", "telegram", "viewed", "transcode", "[https]", "[tmdb]") if x in t], [])
print("ошибок:", bad); sys.exit(bad > 0)

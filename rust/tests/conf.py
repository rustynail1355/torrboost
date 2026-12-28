#!/usr/bin/env python3
"""Настройки по сети: /settings против TorrServer, /conf, перезапуск, чужие сайты.

Запуск на стенде: ./iso.sh <этот файл в каталоге стенда> bin/ts-152-stock bin/<сборка>
"""
import http.server, json, os, socket, sys, tempfile, threading, time
sys.path.insert(0, "/t")
import compare as C

bad = 0


def check(name, ok, more=""):
    global bad
    bad += not ok; print("  ок " if ok else "РАЗН", name, "" if ok else str(more)[:900])


def settings(s):
    """Один и тот же круг у обоих серверов."""
    S = lambda b, **h: s.req("POST", "/settings", b, h)
    out = {}
    def rec(n, r): out[n] = [r[0], r[1].get("content-type"), r[1].get("content-length"), r[2].decode() if len(r[2]) < 200 else "…"]
    sets = json.loads(S({"action": "get"})[2]); r = S({"action": "get"})
    skip = ("TorrentsSavePath", "PeersListenPort")
    out["get"] = [r[0], r[1].get("content-type"), {k: v for k, v in sets.items() if k not in skip}]
    sets["UploadRateLimit"] = 1250; rec("set", S({"action": "set", "sets": sets}))
    out["set → get"] = json.loads(S({"action": "get"})[2]) == sets
    out["файл"] = C.conf(s.root) == sets
    rec("set текстом", S(json.dumps({"Action": "set", "Sets": sets}), **{"Content-Type": "text/plain"}))
    for n, b in {"без action": {}, "set без sets": {"action": "set"}, "чужое действие": {"action": "нет"}, "не тот вид": {"action": "set", "sets": {"CacheSize": "a"}}}.items():
        out[n] = S(b)[0]
    out["мусор"] = S("{")[0]
    S({"action": "set", "sets": {"cachesize": 0, "ReaderReadAHead": 500, "UseDisk": True, "DisableUTP": True}})
    out["нули и границы"] = json.loads(S({"action": "get"})[2])
    rec("def", S({"action": "def"})); out["обычные"] = json.loads(S({"action": "get"})[2])
    return out


def wait(s, ok, sec=15):
    for _ in range(sec * 10):
        try:
            if ok(): return True
        except (OSError, ValueError): pass
        time.sleep(.1)
    return False


def ours(b, root, port):
    s = C.Srv(b, port, port + 200, root); path = root + "/cfg/torrserver.conf"; js = {"Content-Type": "application/json"}
    P = lambda body, **h: s.req("POST", "/conf", body, {**js, **h}); text = lambda: open(path, encoding="utf8").read()
    item = lambda k: next(i for i in json.loads(s.req("GET", "/conf")[2])["items"] if i["key"] == k)
    pid = s.p.pid
    try:
        r = P({"set": {"cache.size": "2 GB", "server.as_torrserver": "yes", "server.names": "tv.example.com"}})
        check("имена требуют подтверждения", r[0] == 409 and b"server.names" in r[2], r)
        r = P({"set": {"cache.size": "2 GB", "server.as_torrserver": "yes", "server.names": "tv.example.com"}, "confirm": True})
        check("запись", r[0] == 200 and "size = 2 GB" in text(), r)
        check("права файла", os.stat(path).st_mode & 0o777 == 0o600, oct(os.stat(path).st_mode))
        check("/echo сразу как у TorrServer", s.req("GET", "/echo")[2] == b"MatriX.152")
        check("своё имя пускает", s.req("GET", "/echo", None, {"Host": f"tv.example.com:{port}"})[0] == 200)
        check("чужое имя нет", s.req("GET", "/echo", None, {"Host": "evil.example"})[0] == 421)
        evil = {"Origin": "http://evil.example"}
        for n, a in (("/conf", ("POST", "/conf", {"set": {"cache.size": "1 GB"}})), ("/conf GET", ("GET", "/conf", None)), ("/restart", ("POST", "/restart", {})),
                     ("/settings set", ("POST", "/settings", {"action": "set", "sets": {}})), ("/settings def", ("POST", "/settings", {"action": "def"}))):
            check("чужой сайт: " + n, s.req(*a, {**js, **evil})[0] == 403)
        x = json.loads(s.req("POST", "/settings", {"action": "get"})[2]); x["TMDBSettings"]["APIKey"] = "ключ"; x["Лишнее"] = 1
        s.req("POST", "/settings", {"action": "set", "sets": x})
        r = s.req("POST", "/settings", {"action": "get"}, evil)
        check("чужому сайту — без ключей", r[0] == 200 and "ключ" not in r[2].decode() and json.loads(r[2])["Лишнее"] == 1, r)
        check("/conf не json", s.req("POST", "/conf", '{"undo":true}', {"Content-Type": "text/plain"})[0] == 415)
        r = P({"set": {"cache.size": "5 min", "нет": "1"}}); check("ошибки по строкам", r[0] == 400 and len(json.loads(r[2])["errors"]) == 2, r)
        r = P({"undo": True}); check("отмена", r[0] in (200, 409), r)
        if r[0] == 409: r = P({"undo": True, "confirm": True})
        check("отмена вернула", r[0] == 200 and "size" not in text() and s.req("GET", "/echo")[2] != b"MatriX.152", text())
        P({"set": {"cache.ahead": "80%", "peers.dht": "no"}}); r = P({"reset": "cache"})
        check("сброс блока", item("cache.ahead")["value"] == "95%" and item("peers.dht")["value"] == "no", r)
        P({"reset": "all"}); check("сброс всего", item("peers.dht")["value"] == "yes")
        # перезапуск на другой порт и возврат, если порт заняли
        l = socket.create_server(("127.0.0.1", port + 1))
        r = P({"set": {"server.max_file": "1 GB"}}); check("max_file", r[0] == 200)
        r = s.req("POST", "/restart", {}, js); check("перезапуск", r[0] == 200, r)
        time.sleep(1); check("поднялся сам", wait(s, lambda: s.req("GET", "/echo")[0] == 200) and s.p.pid == pid and s.p.poll() is None)
        check("запасной файл убран", not os.path.exists(path + ".good"))
        l.close()
    finally: s.stop()
    # порт из файла, а не ключом
    q = C.Srv.__new__(C.Srv); q.port, q.root = port + 2, root; q.log = open(root + "/out2.log", "ab")
    open(path, "w").write(f"[server]\nport = {port + 2}\nlisten = 127.0.0.1\n"); q.p = C.subprocess.Popen([b, "--path", root + "/cfg"], stdout=q.log, stderr=q.log)
    try:
        check("порт из файла", wait(q, lambda: q.req("GET", "/echo")[0] == 200))
        l = socket.create_server(("127.0.0.1", port + 3)); l.close()
        r = q.req("POST", "/conf", {"set": {"server.port": str(port + 3)}, "confirm": True}, js); check("новый порт", r[0] == 200, r)
        l = socket.create_server(("127.0.0.1", port + 3))  # заняли уже после проверки
        q.req("POST", "/restart", {}, js); time.sleep(1.5)
        check("занятый порт: вернулся прежний файл", wait(q, lambda: q.req("GET", "/echo")[0] == 200) and f"port = {port + 2}" in text(), text())
        check("новый файл остался в .bak", f"port = {port + 3}" in open(path + ".bak").read()); l.close()
        q.req("POST", "/conf", {"set": {"server.port": str(port + 3)}, "confirm": True}, js); q.req("POST", "/restart", {}, js); q.port = port + 3
        check("свободный порт: переехал", wait(q, lambda: q.req("GET", "/echo")[0] == 200) and q.p.poll() is None)
        # негодный порт пиров из /settings не оставляет без сервера
        busy = socket.create_server(("0.0.0.0", port + 9)); x = json.loads(q.req("POST", "/settings", {"action": "get"})[2])
        x["PeersListenPort"] = port + 9; q.req("POST", "/settings", {"action": "set", "sets": x}); q.req("POST", "/restart", {}, js); time.sleep(1.5)
        check("занятый порт пиров: сервер поднялся", wait(q, lambda: q.req("GET", "/echo")[0] == 200) and q.p.poll() is None); busy.close()
        # правка руками на ходу
        open(path, "a").write("as_torrserver = yes\n"); check("правка руками подхвачена", wait(q, lambda: q.req("GET", "/echo")[2] == b"MatriX.152"))
    finally: q.stop()
    # вторая копия, которой порт не достался, файл работающей не трогает
    open(path, "w").write(f"[server]\nport = {q.port}\nlisten = 127.0.0.1\n[network]\nproxy = socks5://127.0.0.1:1\n")
    q.p = C.subprocess.Popen([b, "--path", root + "/cfg"], stdout=q.log, stderr=q.log)
    try:
        wait(q, lambda: q.req("GET", "/echo")[0] == 200); open(path, "w").close()
        r = C.subprocess.run([b, "--path", root + "/cfg", "--port", str(q.port), "--ip", "127.0.0.1"], capture_output=True, text=True, timeout=60); time.sleep(6)
        now = next(i for i in json.loads(q.req("GET", "/conf")[2])["items"] if i["key"] == "network.proxy")["value"]
        check("вторая копия: файл цел, прокси действует", r.returncode != 0 and os.path.getsize(path) == 0 and "127.0.0.1:1" in now, (r, now))
    finally: q.stop()
    # пустой файл при запуске: возвращаются последние рабочие настройки, вместе с портом и прокси
    q.p = C.subprocess.Popen([b, "--path", root + "/cfg"], stdout=q.log, stderr=q.log)
    try: check("пустой файл: вернулись последние настройки", wait(q, lambda: q.req("GET", "/echo")[0] == 200) and "socks5://127.0.0.1:1" in text() and f"port = {q.port}" in text(), text()[:200])
    finally: q.stop()
    # копии нет: вместо файла образец, пустой — рядом
    os.remove(path + ".last"); open(path, "w").close(); q.p = C.subprocess.Popen([b, "--path", root + "/cfg", "--port", str(q.port), "--ip", "127.0.0.1"], stdout=q.log, stderr=q.log)
    try: check("пустой файл: сервер поднялся", wait(q, lambda: q.req("GET", "/echo")[0] == 200))
    finally: q.stop()
    check("пустой файл: записан образец", text().startswith("# torrserver.conf") and "\n#port " in text() and "\n#dlna " in text() and os.path.getsize(path + ".bad") == 0, text()[:200])
    open(path, "w").write("[server]\nport = 9000\n")
    r = C.subprocess.run([b, "--path", root + "/cfg", "--reset-settings"], capture_output=True, text=True)
    check("--reset-settings", r.returncode == 0 and "\n#dlna " in text() and "port = 9000" in open(path + ".bak").read() and not os.path.exists(path + ".last") and os.path.exists(root + "/cfg/settings.json.bak"), r)
    logs = open(root + "/out.log").read() + open(root + "/out2.log").read(); check("в журнале нет ключей", "ключ\"" not in logs)


def main():
    a, b = map(os.path.abspath, sys.argv[1:3]); root = tempfile.mkdtemp(prefix="ts-conf-")
    C.SETS["StoreSettingsInJson"] = True; got = []
    for n, x, port in (("a", a, 18090), ("b", b, 18091)):
        s = C.Srv(x, port, port + 200, f"{root}/{n}")
        try: got.append(settings(s))
        finally: s.stop()
    for k in got[0]: check("/settings " + k, got[0][k] == got[1][k], f"\n   A: {got[0][k]}\n   B: {got[1][k]}")
    ours(b, root + "/c", 18095)
    print("расхождений:", bad, "| журналы:", root); sys.exit(bool(bad))


if __name__ == "__main__": main()

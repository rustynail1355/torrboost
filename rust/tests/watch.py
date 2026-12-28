#!/usr/bin/env python3
"""Папка с .torrent: ни один файл не теряется, даже когда сервер убивают посреди работы.

Запуск: tests/watch.py <программа>. Сеть не нужна, порт 18099 на 127.0.0.1. Код 0 — ошибок нет.
Правило, которое проверяется: положенный файл либо лежит в папке, либо раздача есть в списке.
"""
import hashlib, http.client, json, os, random, signal, subprocess, sys, tempfile, threading, time

BIN, PORT, ROUNDS = os.path.abspath(sys.argv[1]), 18099, int(os.environ.get("ROUNDS", "15"))
ROOT = tempfile.mkdtemp(prefix="tslite-watch-")
IN, CFG = ROOT + "/in", ROOT + "/cfg"
bad = 0


def say(name, got, want=True):
    global bad
    bad += got != want
    print("  ок " if got == want else "ОШИБ", name, "" if got == want else f": {got!r}", flush=True)


def torrent(n):
    name = f"film {n}".encode()
    info = b"d6:lengthi1000e4:name%d:%s12:piece lengthi16384e6:pieces20:%se" % (len(name), name, hashlib.sha1(b"%d" % n).digest())
    return hashlib.sha1(info).hexdigest(), b"d4:info" + info + b"e"


def req(m, path, body=None):
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=20)
    c.request(m, path, body and json.dumps(body), {"Content-Type": "application/json"}); r = c.getresponse(); d = r.read(); c.close()
    return r.status, d


def start(*args):
    log = open(ROOT + "/log", "ab")
    p = subprocess.Popen([BIN, "--ip", "127.0.0.1", "--port", str(PORT), "--path", CFG, *args], stdout=log, stderr=log)
    for _ in range(200):
        try:
            if req("GET", "/echo")[0] == 200: return p
        except OSError: time.sleep(.05)
    raise RuntimeError(open(ROOT + "/log").read()[-2000:])


def stop(p, sig=signal.SIGTERM): p.send_signal(sig); p.wait(30)
def listed(): return {t["hash"] for t in json.loads(req("POST", "/torrents", {"action": "list"})[1])}
def inside(): return sorted(f for f in os.listdir(IN) if f.endswith(".torrent"))


def put(n, slow=False):
    h, b = torrent(n)
    if slow:  # как обычное копирование: файл растёт на глазах
        with open(f"{IN}/{n}.torrent", "wb") as f: f.write(b[:60]); f.flush(); time.sleep(.02); f.write(b[60:])
    else:
        with open(f"{IN}/{n}.part", "wb") as f: f.write(b)
        os.rename(f"{IN}/{n}.part", f"{IN}/{n}.torrent")
    return h


def until(ok, wait):
    end = time.time() + wait
    while not ok() and time.time() < end: time.sleep(.1)
    return ok()


os.makedirs(IN); os.makedirs(CFG)
print("== без ключа папка не трогается")
p = start(); put(0); time.sleep(2.5); say("файл на месте, список пуст", (inside(), listed()), (["0.torrent"], set())); stop(p)

print("== сервер убит посреди работы, кругов", ROUNDS)
put_all, n, lost, taken = {0: torrent(0)[0]}, 1, [], 0
for turn in range(ROUNDS):
    p = start("--torrentsdir", IN); go = [True]

    def writer():
        global n
        while go[0]: put_all[n] = put(n, n % 5 == 0); n += 1; time.sleep(.004)
    t = threading.Thread(target=writer); t.start()
    time.sleep(1.0 + random.random() * 1.2); stop(p, signal.SIGKILL); go[0] = False; t.join()
    p = start("--torrentsdir", IN); have, left = listed(), {int(f.split(".")[0]) for f in inside()}; stop(p)
    lost += [k for k, h in put_all.items() if h not in have and k not in left]; taken = len(have)
    if lost: break
say(f"положено {len(put_all)}, взято {taken}, потеряно", lost, [])
say("сервер при этом брал файлы", taken > ROUNDS)

print("== база не пишется, потом снова пишется")
for f in os.listdir(IN): os.remove(f"{IN}/{f}")
base, away = CFG + "/torrents", CFG + "/away"
p = start("--torrentsdir", IN); os.rename(base, away); open(base, "w").close()
h = put(900001); time.sleep(4); say("файл остался", (inside(), h in listed()), (["900001.torrent"], False))
os.remove(base); os.rename(away, base)
say("и взят, когда база ожила", until(lambda: h in listed() and not inside(), 25))
print("== удалённая из списка не возвращается")
req("POST", "/torrents", {"action": "rem", "hash": h}); time.sleep(3); say("нет в списке", h in listed(), False)
print("== папку нельзя сменить по сети")
r = req("POST", "/conf", {"modules": {"watch_folder": {"path": "/"}}}); q = req("POST", "/modules", {"action": "set", "id": "watch_folder", "settings": {"path": "/"}})
now = [s["value"] for m in json.loads(req("GET", "/modules")[1])["modules"] if m["id"] == "watch_folder" for s in m["settings"]]
say(f"ответы {r[0]} и {q[0]}, папка прежняя", now, [IN]); stop(p)
p = start("--rdb", "--torrentsdir", IN); put(900002); time.sleep(2.5); say("база только для чтения: файл на месте", inside(), ["900002.torrent"]); stop(p)
print("ошибок:", bad, "| журнал:", ROOT); sys.exit(bool(bad))

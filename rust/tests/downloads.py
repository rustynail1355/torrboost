#!/usr/bin/env python3
"""Скачивание целиком снаружи: готовая программа, своя раздача на 52 МБ, свой раздающий, сеть не нужна.

Запуск на стенде из папки с compare.py: python3 downloads.py bin/<сборка> [папка на диске в 400 МБ]
Что проверяем: отказы, выбор файлов, порядок, перезапуск посреди загрузки, отключённый и полный диск, пропажу и порчу
файла, просмотр с диска без пиров, предел раздачи со вторым сервером, удаление, очередь из нескольких раздач.
PART=no — начатые файлы без пометки .part, как обычно; без этого — с пометкой.
"""
import hashlib, http.server, json, os, socket, struct, sys, tempfile, threading, time
sys.path.insert(0, os.getcwd())
import compare as C

BIN, SMALL = os.path.abspath(sys.argv[1]), sys.argv[2] if len(sys.argv) > 2 else None
MARK = "part = " + os.environ.get("PART", "yes")
H, bad, ports = C.HASH, [], iter(range(18900, 18990, 2))
real_peer = C.peer
at = [sum(n for _, n in C.FILES[:i]) for i in range(4)]
PART = [hashlib.sha256(C.DATA[at[i]:at[i + 1]]).hexdigest() for i in range(3)]


def ok(name, cond, extra=""):
    print("ок  " if cond else "НЕТ ", name, "" if cond else str(extra)[:900], flush=True)
    if not cond: bad.append(name)


class Box:
    """Сервер со своей папкой настроек; `films` переживает перезапуск."""
    def __init__(self, films, lines="", speed="", peers=True):
        self.root = tempfile.mkdtemp(prefix="dl-"); self.films = films; self.port, self.pp = next(ports), next(ports) + 1000
        os.makedirs(self.root + "/cfg"); self.conf(lines, speed); self.up(peers)

    def conf(self, lines="", speed=""):
        path = f"path = {self.films}\n" if self.films else ""
        open(self.root + "/cfg/torrserver.conf", "w").write(f"[server]\nidle_timeout = 1 h\n[download]\n{path}{MARK}\n{lines}\n[peers]\nport = {self.pp}\nupnp = no\ndht = no\npex = no\nlpd = no\n[trackers]\nmode = keep\nlist = no\n[speed]\n{speed}\n")

    def up(self, peers=True):
        C.peer = real_peer if peers else lambda *a: None
        self.s = C.Srv(BIN, self.port, self.pp, self.root, keep=True)

    def kill(self): self.s.p.kill(); self.s.p.wait()

    def post(self, path="/downloads", **b): r = self.s.req("POST", path, b); return r[0], r[2].decode()

    def add(self, **b): return self.post(action="add", link=f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent", **b)

    def get(self): return json.loads(self.s.req("GET", "/downloads")[2])

    def one(self): l = self.get()["list"]; return l[0] if l else {}

    def wait(self, what, f, secs=40):
        end = time.time() + secs
        while time.time() < end:
            d = self.one()
            if f(d): return ok(what, True)
            time.sleep(.2)
        ok(what, False, f"{self.one()} {self.log()[-600:]}")

    def log(self): return open(self.root + "/out.log", errors="replace").read()

    def files(self): return sorted(os.path.relpath(os.path.join(d, f), self.films) for d, _, fs in os.walk(self.films) for f in fs)

    def play(self, i, rng=None):
        r = self.s.req("GET", f"/stream/x?link={H}&index={i}&play", headers={"Range": rng} if rng else {}, timeout=20); return r[2]


TWIN = C.benc({"info": dict(C.INFO, private=1)})  # другая раздача с теми же именами файлов


def whole(path, i): return hashlib.sha256(open(path, "rb").read()).hexdigest() == PART[i]


def new(name): d = tempfile.mkdtemp(prefix=f"films-{name}-"); return d


def refusals():
    b = Box("")
    ok("без папки — отказ", b.add()[0] == 409 and "не задана" in b.add()[1], b.add()); ok("без папки — список пуст", b.get()["list"] == [] and not b.get()["path"], b.get()); b.s.stop()
    b = Box("films"); code, text = b.add()
    ok("опечатка в папке: причина в ответе", code == 409 and "нужен полный путь" in text, text); ok("и в журнале", "[download] path" in b.log() and "Скачивание выключено" in b.log(), b.log()[-600:])
    ok("и на странице", "Скачивание выключено" in b.s.req("GET", "/conf")[2].decode()); b.s.stop()
    gone = new("x") + "/нет"; b = Box(gone); ok("папки нет — не создаём", b.add()[0] == 409 and not os.path.exists(gone), b.add()); b.s.stop()
    b = Box(new("busy"), "free = 100000 GB"); r = b.add(); ok("места мало — отказ с цифрами", r[0] == 507 and "МБ" in r[1], r); b.s.stop()
    b = Box(new("site")); r = b.s.req("POST", "/downloads", {"action": "add", "hash": H}, {"Origin": "http://evil.example"}); ok("чужой сайт — отказ", r[0] == 403, r)
    ok("чужой сайт не видит и списка", b.s.req("GET", "/downloads", headers={"Origin": "http://evil.example"})[0] == 403)
    ok("неизвестный хеш, действие, файл", [b.post(action="pause", hash="a" * 40)[0], b.post(action="zzz", hash=H)[0], b.add(files=[9])[0], b.add(files="x")[0]] == [404, 400, 400, 400]); b.s.stop()


def choose():
    """Сначала один файл, потом остальные; чужой файл с тем же именем не трогаем."""
    b = Box(new("choose"), "seed_ratio = no")
    ok("выбран один файл", b.add(files=[3])[0] == 200); b.wait("один файл скачан", lambda d: d.get("state") == "done")
    f = b.one()["files"]; ok("он цел, лишнего нет", whole(f[0]["path"], 2) and b.files().__len__() <= 3 and not any("big film" in x for x in b.files()), b.files())
    full = os.path.join(os.path.dirname(f[0]["path"]), C.FILES[0][0]); open(full, "w").write("чужое")
    r = b.add(); ok("чужой файл — отказ", r[0] == 409 and "уже есть" in r[1] and open(full).read() == "чужое", r); os.remove(full)
    ok("добавить остальные", b.add()[0] == 200); b.wait("скачаны все", lambda d: d.get("state") == "done" and len(d["files"]) == 3)
    ok("все целы", all(whole(x["path"], x["id"] - 1) for x in b.one()["files"])); ok("следов .part нет", not any(x.endswith(".part") for x in b.files()), b.files())
    # порча: проверка находит и докачивает
    p = next(x["path"] for x in b.one()["files"] if x["id"] == 1)
    with open(p, "r+b") as x: x.seek(5 << 20); x.write(b"\0" * 1000)
    b.post(action="check", hash=H); b.wait("порча найдена и докачана", lambda d: d.get("state") == "done" and d["checking"] is None and whole(next(x["path"] for x in d["files"] if x["id"] == 1), 0))
    # без пиров и после перезапуска играет с диска
    b.kill(); b.up(peers=False); t = time.time(); d = b.play(1); ok("играет с диска без пиров", d == C.DATA[:at[1]], len(d)); print(f"     40 МБ за {time.time() - t:.2f} с")
    ok("и с середины", b.play(3, "bytes=7000000-7999999") == C.DATA[at[2] + 7000000:at[2] + 8000000])
    os.remove(p); b.post(action="check", hash=H); b.wait("файл пропал — сказано, заново не качаем", lambda d: d.get("why") == "missing" and not os.path.exists(p + ".part"))
    was = b.files(); codes = [b.post(action="remove_all", erase=True, **k)[0] for k in ({"hash": H}, {"hashes": None}, {"hashes": H})]
    ok("ошибка в запросе «удалить все» — отказ, ничего не стёрто", codes == [400] * 3 and was and b.files() == was and len(b.get()["list"]) == 1, (codes, b.files()))
    films = b.films; r = b.post(action="remove", hash=H, erase=True); ok("убрать вместе с файлами", r[0] == 200 and b.get()["list"] == []); time.sleep(1); ok("папка пуста, сама цела", os.path.isdir(films) and not os.listdir(films), b.files())
    ok("служебное убрано", os.listdir(b.root + "/cfg/downloads") == ["list.json"], os.listdir(b.root + "/cfg/downloads")); b.s.stop()


def aliens():
    """Чужие файлы и раздачи с одинаковыми именами."""
    if MARK.endswith("no"): return print("пропуск: готового имени отдельно от начатого нет")
    b = Box(new("aliens"), "seed_ratio = no", "max = 8 Mbit"); b.add(files=[1]); b.wait("качается", lambda d: d.get("have", 0) > 3 << 20)
    r = b.post(action="add", link=f"http://127.0.0.1:{C.TRACK_PORT}/twin.torrent"); ok("вторая раздача с тем же именем — отказ", r[0] == 409 and "уже скачивается" in r[1], r)
    p = b.one()["files"][0]["path"]; open(p, "w").write("моё"); b.post(action="pause", hash=H); time.sleep(1.5); b.post(action="remove", hash=H, erase=True)
    ok("стирание не трогает чужой файл с готовым именем", open(p).read() == "моё" and not os.path.exists(p + ".part"), b.files()); b.s.stop()


def restart():
    """Питание пропало посреди загрузки, потом отключили диск."""
    b = Box(new("restart"), "seed_ratio = no", "max = 10 Mbit"); b.add(); b.wait("качается", lambda d: d.get("have", 0) > 42 << 20, 60)  # карта пишется раз в 30 с
    b.kill(); had = json.load(open(b.root + "/cfg/downloads/list.json")); ok("список на диске", len(had) == 1); b.up(peers=False); b.wait("после сбоя скачанное найдено", lambda d: d.get("have", 0) > 20 << 20, 10); print("     найдено", b.one()["have"] >> 20, "МБ"); had = b.one()["have"]
    b.s.stop(); b.up(); b.wait("дальше", lambda d: d.get("have", 0) > had + (2 << 20))
    b.post(action="pause", hash=H); time.sleep(1.5); a = b.one()["have"]; time.sleep(2); ok("пауза", b.one()["have"] == a and b.one()["state"] == "paused", b.one()); b.post(action="resume", hash=H); time.sleep(1.5)
    away = b.films + "-off"; os.rename(b.films, away); b.wait("диск отключён — сказано", lambda d: d.get("why") == "no_folder", 15); ok("на его месте ничего не создано", not os.path.exists(b.films))
    os.rename(away, b.films); b.wait("диск вернулся — докачано", lambda d: d.get("state") == "done", 70); ok("всё цело", all(whole(x["path"], x["id"] - 1) for x in b.one()["files"])); b.s.stop()


def unplugged():
    """Диск отключён, на его месте пустая папка: ничего не заводим, «Убрать» не врёт."""
    b = Box(new("unplugged"), "seed_ratio = no\nmax = 24 Mbit"); b.add(files=[1]); b.wait("качается", lambda d: d.get("have", 0) > 3 << 20)
    b.post(action="pause", hash=H); time.sleep(1.5); was = b.files(); b.s.stop(); away = b.films + "-off"; os.rename(b.films, away); os.mkdir(b.films); b.up()
    r = b.post(action="remove", hash=H); ok("«Убрать» — отказ, раздача в списке", r[0] == 409 and json.loads(r[1])["lost"] is True and len(b.get()["list"]) == 1, r)
    r = b.post(action="files", hash=H, files=[2]); ok("другой файл — отказ", r[0] == 409 and "диск не подключён" in r[1], r)
    giver(b, 0); r = add(b, 0); until(b, "следующая раздача ждёт диск", lambda d: d[0]["now"] == "blocked" and d[0]["why"] == "no_folder", 5); b.post(action="resume", hash=H); time.sleep(3)
    ok("в пустой папке ничего не заведено", os.listdir(b.films) == [], b.files()); os.rmdir(b.films); os.rename(away, b.films); ok("начатое цело", b.files() == was, b.files())
    b.conf("seed_ratio = no"); until(b, "диск вернулся — следующая скачана", lambda d: d[0]["state"] == "done", 90); b.wait("и первая", lambda d: d.get("state") == "done", 60); ok("цела", whole(b.one()["files"][0]["path"], 0))
    os.rename(b.films, away); r = b.post(action="remove", hash=H, erase=True); ok("стереть готовое без диска — отказ", r[0] == 409, r); r = b.post(action="remove", hash=H, forget=True); ok("убрать только из списка", r[0] == 200 and [d["hash"] for d in b.get()["list"]] == [HASHES[0]], r)
    os.rename(away, b.films); ok("файл остался", any("big film" in x for x in b.files()), b.files()); b.s.stop()


def full():
    if not SMALL: return print("пропуск: маленький диск не назван")
    films = SMALL + "/films"; os.makedirs(films); b = Box(films, "free = no\nseed_ratio = no", "max = 40 Mbit"); st = os.statvfs(SMALL); room = st.f_bavail * st.f_frsize
    r = b.add(); ok("на маленький диск принято", r[0] == 200, r)
    with open(SMALL + "/ballast", "wb") as f: f.write(bytes(max(0, room - (25 << 20))))
    b.wait("диск полон — сказано", lambda d: d.get("why") == "no_space"); ok("сервер жив, фильм играет", b.play(3, "bytes=0-99999") == C.DATA[at[2]:at[2] + 100000]); ok("сервер на месте", b.s.p.poll() is None)
    os.remove(SMALL + "/ballast"); b.wait("место появилось — докачано", lambda d: d.get("state") == "done", 60); ok("всё цело", all(whole(x["path"], x["id"] - 1) for x in b.one()["files"])); b.s.stop()


def give():
    """Второй сервер качает у первого: раздача кончается, когда отдано 0,2 размера."""
    a = Box(new("give"), "seed_ratio = 0.2"); a.add(); a.wait("скачано, раздаётся", lambda d: d.get("state") == "seed"); a.kill(); a.up(peers=False); a.wait("раздаёт и после перезапуска", lambda d: d.get("state") == "seed" and d["loading"] is False)
    C.Track.peers = b"\x7f\0\0\1" + a.pp.to_bytes(2, "big"); b = Box("", peers=False)
    try:
        b.post("/torrents", action="add", link=f"http://127.0.0.1:{C.TRACK_PORT}/t.torrent"); d = b.play(1, "bytes=0-5999999"); ok("второй сервер получил начало фильма от первого", d == C.DATA[:6000000], len(d))
        try: b.play(1)  # остальное может и не прийти: на пределе первый перестаёт отдавать
        except Exception: pass
        a.wait("предел достигнут — раздача кончилась", lambda d: d.get("state") == "done" and d["up"] >= .2 * len(C.DATA)); print("     отдано", a.one()["up"] >> 20, "МБ")
    finally: C.Track.peers = b""; a.s.stop(); b.s.stop()


MANY = [dict(C.INFO, name=f"Q{i}") for i in range(6)]  # разные раздачи с одинаковым содержимым
HASHES = [hashlib.sha1(C.benc(i)).hexdigest() for i in MANY]


def giver(b, i):
    """Раздающий для раздачи `i`; живёт, пока жив сервер."""
    def go():
        while b.s.p.poll() is None:
            try:
                with socket.create_connection(("127.0.0.1", b.pp), timeout=5) as s:
                    s.settimeout(90); s.sendall(b"\x13BitTorrent protocol" + bytes(8) + bytes.fromhex(HASHES[i]) + b"-PY0001-" + os.urandom(12)); C.recvn(s, 68)
                    n = len(C.PIECES); bits = bytearray((n + 7) // 8)
                    for k in range(n): bits[k // 8] |= 128 >> (k % 8)
                    s.sendall(struct.pack(">IB", 1 + len(bits), 5) + bits + struct.pack(">IB", 1, 1))
                    while True:
                        ln = struct.unpack(">I", C.recvn(s, 4))[0]
                        if not ln: continue
                        m = C.recvn(s, ln)
                        if m[0] == 6: k, o, l = struct.unpack(">III", m[1:13]); s.sendall(struct.pack(">IBII", 9 + l, 7, k, o) + C.PIECES[k][o:o + l])
            except (OSError, EOFError): time.sleep(.3)
    threading.Thread(target=go, daemon=True).start()


def add(b, i, **k): return b.post(action="add", link=f"http://127.0.0.1:{C.TRACK_PORT}/q{i}.torrent", **k)


def rows(b): return {HASHES.index(d["hash"]): d for d in b.get()["list"] if d["hash"] in HASHES}


def until(b, what, f, secs=60):
    end = time.time() + secs
    while time.time() < end:
        d = rows(b)
        if f(d): return ok(what, True)
        time.sleep(.2)
    ok(what, False, f"{ {i: (x['now'], x['pos'], x['have'], x['why'], x['retry']) for i, x in rows(b).items()} } {b.log()[-500:]}")


def line():
    """Очередь: первая без раздающих, порядок, возврат к ней."""
    b = Box(new("line"), "active = 1\nstalled = 5 s\nretry = 12 s\nseed_ratio = no\nmax = 40 Mbit"); [giver(b, i) for i in (1, 2)]
    for i in range(3): ok(f"раздача {i} принята", add(b, i)[0] == 200)
    until(b, "первая пробует, остальные ждут", lambda d: [d[i]["now"] for i in range(3)] == ["loading", "waiting", "waiting"], 4)
    ok("места по порядку", [rows(b)[i]["pos"] for i in range(3)] == [1, 2, 3], rows(b))
    until(b, "данных нет — качаем вторую", lambda d: d[0]["now"] == "stalled" and d[0]["why"] == "stalled" and d[0]["retry"] is not None and d[1]["now"] == "loading" and d[1]["have"] > 0, 12)
    until(b, "видны скорость и срок", lambda d: d[1]["down_speed"] > 100000 and d[1]["eta"] and d[1]["peers"] == 1 and d[1]["seeders"] == 1, 10)
    b.post(action="pause", hash=HASHES[1]); until(b, "вторая на паузе — третья", lambda d: d[1]["now"] == "paused" and d[2]["now"] == "loading", 5); b.post(action="resume", hash=HASHES[1])
    r = b.post(action="move", hash=HASHES[2], to="top"); ok("третью — в начало", r[0] == 200 and [rows(b)[i]["pos"] for i in (2, 0, 1)] == [1, 2, 3], r)
    until(b, "она и качается", lambda d: d[2]["now"] == "loading" and d[1]["now"] == "waiting", 4)
    ok("чужое слово, чужая раздача", [b.post(action="move", hash=HASHES[2], to="zz")[0], b.post(action="move", hash=HASHES[5], to="up")[0]] == [400, 404])
    until(b, "первую пробуем снова, третья не стоит", lambda d: d[0]["now"] == "stalled" and d[0]["retry"] is None and d[2]["now"] == "loading", 20)
    b.kill(); b.up(peers=False); [giver(b, i) for i in (0, 1, 2)]; ok("порядок пережил перезапуск", [rows(b)[i]["pos"] for i in (2, 0, 1)] == [1, 2, 3], rows(b))
    b.conf("active = no\nseed_ratio = no"); until(b, "сняли пределы — скачаны все", lambda d: all(d[i]["state"] == "done" for i in range(3)), 90)
    ok("все целы", all(whole(x["path"], x["id"] - 1) for d in rows(b).values() for x in d["files"])); ok("скачанную не подвинуть", b.post(action="move", hash=HASHES[0], to="up")[0] == 409); b.s.stop()


def swap():
    """Файлы меняются на ходу; ссылка без описания; отмена выбора."""
    b = Box(new("swap"), "seed_ratio = no\nmax = 24 Mbit"); giver(b, 3); add(b, 3)
    until(b, "качается", lambda d: d[3]["have"] > 4 << 20, 20); first = rows(b)[3]["files"][0]["path"]
    one = json.loads(b.s.req("GET", "/downloads?hash=" + HASHES[3])[2]); ok("подробности: пир и трекер", one["peer_list"] and one["peer_list"][0]["has"] == 1 and one["tracker_list"][0]["host"] == f"127.0.0.1:{C.TRACK_PORT}" and one["others"] == [], one)
    r = b.post(action="files", hash=HASHES[3], files=[3]); ok("оставили один файл", r[0] == 200 and [f["id"] for f in rows(b)[3]["files"]] == [3], r)
    until(b, "он скачан", lambda d: d[3]["state"] == "done", 60); ok("и цел", whole(rows(b)[3]["files"][0]["path"], 2)); ok("лишний стёрт", not os.path.exists(first) and not os.path.exists(first + ".part"), b.files())
    one = json.loads(b.s.req("GET", "/downloads?hash=" + HASHES[3])[2]); ok("невыбранные названы", [f["id"] for f in one["others"]] == [1, 2], one["others"])
    ok("пустой выбор и чужой номер", [b.post(action="files", hash=HASHES[3], files=[])[0], b.post(action="files", hash=HASHES[3], files=[3, 9])[0]] == [400, 400]); ok("отказ ничего не сломал", [f["id"] for f in rows(b)[3]["files"]] == [3])
    b.conf("seed_ratio = no"); b.post(action="files", hash=HASHES[3], files=[1, 2, 3]); until(b, "передумали — скачаны все", lambda d: d[3]["state"] == "done" and len(d[3]["files"]) == 3, 60); ok("все целы", all(whole(x["path"], x["id"] - 1) for x in rows(b)[3]["files"]))
    b.post(action="files", hash=HASHES[3], files=[1, 2]); until(b, "готовый снят", lambda d: len(d[3]["files"]) == 2 and d[3]["state"] == "done"); time.sleep(1.5); ok("но остался на диске", any("clip" in x for x in b.files()), b.files())
    giver(b, 4); r = b.post(action="add", link=f"magnet:?xt=urn:btih:{HASHES[4]}&dn=Ждём"); ok("ссылка без описания принята", r[0] == 200 and rows(b)[4]["info"] is False and rows(b)[4]["title"] == "Ждём", r)
    until(b, "ищем описание", lambda d: d[4]["now"] == "info", 5); b.kill(); b.up(peers=False); giver(b, 4); until(b, "и после перезапуска", lambda d: d[4]["now"] == "info", 5)
    b.post("/torrents", action="add", link=f"http://127.0.0.1:{C.TRACK_PORT}/q4.torrent"); until(b, "описание пришло — качаются все файлы", lambda d: d[4]["info"] and len(d[4]["files"]) == 3 and d[4]["state"] == "done", 60)
    there = lambda i: b.post("/torrents", action="get", hash=HASHES[i])[0] == 200
    b.post("/torrents", action="add", link=f"http://127.0.0.1:{C.TRACK_PORT}/q5.torrent", save_to_db=False); was = there(5); b.post(action="cancel", hash=HASHES[5]); ok("передумали качать — раздача закрыта", was and not there(5))
    b.post("/torrents", action="add", link=f"http://127.0.0.1:{C.TRACK_PORT}/q5.torrent", save_to_db=True); b.post(action="cancel", hash=HASHES[5]); ok("сохранённая остаётся", there(5)); b.s.stop()


def seeds():
    """После загрузки раздаём не всех сразу."""
    b = Box(new("seeds"), "seeds = 1"); [giver(b, i) for i in range(3)]
    for i in range(3): add(b, i)
    until(b, "раздаётся одна, остальные ждут", lambda d: sorted(x["now"] for x in d.values()) == ["seed_waiting", "seed_waiting", "seeding"], 60)
    k = next(i for i, x in rows(b).items() if x["now"] == "seeding"); b.post(action="pause", hash=HASHES[k]); until(b, "её остановили — следующая", lambda d: d[k]["now"] == "paused" and sorted(x["now"] for x in d.values()) == ["paused", "seed_waiting", "seeding"], 5)
    b.post(action="resume", hash=HASHES[k]); time.sleep(2); ok("вернулась в ряд ждущих, качать не стала", sorted(x["state"] for x in rows(b).values()) == ["seed"] * 3, rows(b)); b.s.stop()


class Track(C.Track):
    peers = b""

    def do_GET(self):
        if not self.path.startswith(("/announce", "/twin", "/q")): return super().do_GET()
        d = C.benc({"announce": f"http://127.0.0.1:{C.TRACK_PORT}/announce", "info": MANY[int(self.path[2])]}) if self.path.startswith("/q") else TWIN if self.path.startswith("/twin") else C.benc({"interval": 60, "peers": Track.peers}); self.send_response(200); self.send_header("Content-Length", str(len(d))); self.end_headers(); self.wfile.write(d)


C.Track = Track
threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", C.TRACK_PORT), Track).serve_forever, daemon=True).start()
for f in [f for f in (refusals, choose, aliens, restart, unplugged, full, give, line, swap, seeds) if f.__name__ in sys.argv[3:] or not sys.argv[3:]]:
    print(f"— {f.__name__}: {(f.__doc__ or '').strip().splitlines()[0] if f.__doc__ else ''}", flush=True)
    try: f()
    except Exception as e: ok(f.__name__, False, repr(e))
print("ИТОГ:", "всё сошлось" if not bad else f"не сошлось {len(bad)}: {bad}"); sys.exit(bool(bad))

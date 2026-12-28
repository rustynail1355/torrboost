#!/usr/bin/env python3
"""Папка с раздачами на диске: сверка с TorrServer и то, чего в нём нет.

Запуск на стенде: ./fuse.sh bin/ts-152-stock bin/<сборка> [price]. Всё в контейнере без сети,
папки пропадают вместе с ним. Код 0 — расхождений нет.
"""
import errno, hashlib, http.server, json, os, random, stat, subprocess, sys, tempfile, threading, time
sys.path.insert(0, "/t")
import compare as C, mods as M

T = threading.Thread
PARTS = []; o = 0
for _, n in C.FILES: PARTS.append(C.DATA[o:o + n]); o += n
bad = 0


def ok(name, good, why=""):
    global bad
    bad += not good; print("да " if good else "НЕТ", name, "" if good else str(why)[:1500], flush=True)


def walk(d):
    out = {}
    for r, ds, fs in os.walk(d):
        ds.sort()
        for n in sorted(ds + fs): p = os.path.join(r, n); x = os.lstat(p); out[os.path.relpath(p, d)] = [stat.filemode(x.st_mode), x.st_size, x.st_uid]
    return out


def err(f):
    try: f(); return "вышло"
    except OSError as e: return e.errno


mounted = lambda d: any(l.split()[1] == d for l in open("/proc/mounts"))
sha = lambda p: hashlib.sha1(open(p, "rb").read()).hexdigest()


def scenario(s, d):
    out = {"пусто": walk(d)}; M.add(s); time.sleep(2.2); out["дерево"] = walk(d); files = {k: d + "/" + k for k, v in out["дерево"].items() if v[0][0] == "-"}
    for k, p in files.items(): out["чтение " + k] = sha(p) == hashlib.sha1(dict(zip([n for n, _ in C.FILES], PARTS))[os.path.basename(k)]).hexdigest()
    big = next(p for k, p in files.items() if "big" in k); data = PARTS[0]; r = random.Random(3); wrong = 0
    with open(big, "rb", buffering=0) as f:
        for _ in range(60): o = r.randrange(len(data)); n = r.randrange(1, 300000); f.seek(o); b = f.read(n); wrong += b != data[o:o + n]
        f.seek(len(data) - 10); out["хвост"] = f.read(100) == data[-10:]; out["за концом"] = f.read(10) == b""
    out["вразброс, ошибок"] = wrong; res = []; fd = os.open(big, os.O_RDONLY)
    def part(i): res.append(all(os.pread(fd, 65536, o) == data[o:o + 65536] for o in range(i * 65536, 20 << 20, 8 * 65536)))
    ts = [T(target=part, args=(i,)) for i in range(8)]; [t.start() for t in ts]; [t.join() for t in ts]; os.close(fd); out["восемь потоков из одного файла"] = res
    out["нет файла"] = err(lambda: os.stat(d + "/нет")); out["файл вместо папки"] = err(lambda: os.listdir(big))
    for k, f in {"запись": lambda: open(big, "r+b"), "создать": lambda: open(d + "/x", "w"), "удалить": lambda: os.unlink(big), "папка": lambda: os.mkdir(d + "/x"), "переименовать": lambda: os.rename(big, big + "x"), "права": lambda: os.chmod(big, 0o777)}.items(): out[k + " — отказ"] = err(f) != "вышло"
    M.post(s, "/torrents", {"action": "rem", "hash": C.HASH}); time.sleep(3); out["после удаления"] = walk(d); return out


def torrent(name, files):
    size = sum(n for n, _ in files); i = {"name": name, "piece length": C.PIECE, "files": [{"length": n, "path": p} for n, p in files], "pieces": b"a" * 20 * ((size + C.PIECE - 1) // C.PIECE)}
    return C.benc({"info": i})


def conf(root, path, on="no"): os.makedirs(root + "/cfg", exist_ok=True); open(root + "/cfg/torrserver.conf", "w").write(f"[modules]\nfuse = {on}\n[fuse]\npath = {path}\n")


def own(b, root):
    d, full = root + "/m/глубже", root + "/full"; os.makedirs(full); open(full + "/x", "w").write("1"); r_ = root + "/own"
    put = lambda **k: json.loads(M.post(s, "/modules", dict(action="set", id="fuse", **k))[2])
    log = lambda: open(r_ + "/out.log").read()
    conf(r_, full); s = C.Srv(b, 18096, 18296, r_)
    try:
        r = put(enabled=True); ok("непустая папка: отказ, файл цел", r["state"] == "failed" and "не пустая" in r["error"] and os.path.exists(full + "/x"), r)
        r = put(settings={"path": d}); ok("со страницы папку не задать", "error" in r and "torrserver.conf" in r["error"] and not os.path.exists(d), r)
        s.stop(); conf(r_, d); s = C.Srv(b, 18096, 18296, r_, keep=True); r = put(enabled=True)
        ok("папка создаётся и подключается на ходу", mounted(d) and r["state"] == "running", [r, log()[-500:]]); M.add(s); time.sleep(1.2)
        line = next(l for l in open("/proc/mounts") if l.split()[1] == d); ok("только чтение, без чужих прав", all(x in line.split()[3].split(",") for x in ("ro", "nosuid", "nodev", "allow_other")), line)
        big = next(os.path.join(r_x, f) for r_x, _, fs in os.walk(d) for f in fs if "big" in f)
        ok("другой пользователь тоже видит", subprocess.run(["head", "-c", "10", big], capture_output=True, user=1234, group=1234).stdout == C.DATA[:10])
        # Отдельной программой: ожидание страницы держит весь Python, а раздающий пир живёт в нём же.
        code = "import mmap, sys; f = open(sys.argv[1], 'rb'); sys.stdout.buffer.write(mmap.mmap(f.fileno(), 0, prot=mmap.PROT_READ)[7_000_000:7_100_000])"
        ok("файл отображается в память", subprocess.run([sys.executable, "-c", code, big], capture_output=True).stdout == C.DATA[7_000_000:7_100_000])
        x = os.statvfs(d); ok("df не падает, имена до 255", x.f_namemax == 255, x)
        # дурные имена
        t = torrent("..", [(9, ["..", "..", "etc", "passwd"]), (9, ["a\nb.mkv"]), (9, ["ж" * 300 + ".mkv"]), (9, ["dup.mkv"]), (9, ["dup.mkv"]), (9, ["dup.mkv", "x"]), (9, ["."])])
        M.post(s, "/torrent/upload", *[M.form([("t.torrent", t)], title="..", save="1")][0][:1], headers=M.form([("t.torrent", t)], title="..", save="1")[1]); time.sleep(1.2)
        w = walk(d); extra = [k for k, v in w.items() if v[0][0] == "-" and "Тест" not in k]; ok("дурные имена: семь файлов, все внутри", len(extra) == 7 and all(os.path.realpath(d + "/" + k).startswith(d) for k in extra), w)
        # раздача без пиров не вешает ни сервер, ни того, кто читает
        dead = d + "/" + extra[0]; p = subprocess.Popen(["cat", dead], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); time.sleep(1)
        a = time.time(); ok("пока один ждёт данных, остальные читают", p.poll() is None and sha(big) == hashlib.sha1(PARTS[0]).hexdigest()); p.kill()
        try: p.wait(5); gone = True
        except subprocess.TimeoutExpired: gone = False
        ok("ждущую программу можно убить", gone)
        p, q = (subprocess.Popen(["cat", dead], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) for _ in "12"); time.sleep(1); a = time.time(); q.kill(); q.wait(130); p.kill(); p.wait(130)
        ok("и вторую, открывшую тот же файл", time.time() - a < 3, time.time() - a)
        ps = [subprocess.Popen(["cat", d + "/" + k], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) for k in extra for _ in range(6)]; time.sleep(1); a = time.time(); subprocess.run(["sh", "-c", "echo 1 > /proc/sys/vm/drop_caches"], capture_output=True)
        ok("42 чтения без пиров не мешают живому", sha(big) == hashlib.sha1(PARTS[0]).hexdigest() and time.time() - a < 20, time.time() - a); [p.kill() for p in ps]; [p.wait(10) for p in ps]
        deep = torrent("Глубокая", [(9, ["a"] * 200000 + ["x.mkv"])]); body, h = M.form([("t.torrent", deep)], title="Глубокая", save="1"); r = M.post(s, "/torrent/upload", body, headers=h); time.sleep(1.2)
        rss = lambda: int(next(l for l in open(f"/proc/{s.p.pid}/status") if l.startswith("VmRSS")).split()[1]) >> 10
        a = rss(); n = sum(1 for k in walk(d) if "Глубокая" in k); ok("путь из 200 000 папок не ест память", n == 34 and rss() - a < 60, [n, a, rss(), r[0]])
        # раздача без описания
        M.post(s, "/torrents", {"action": "add", "link": "magnet:?xt=urn:btih:" + "ab" * 20, "title": "Ждёт"}); time.sleep(1.2); sets = json.loads(M.post(s, "/settings", {"action": "get"})[2]); w = d + "/other/Ждёт"
        ok("без описания видна как папка", os.path.isdir(w)); p = subprocess.Popen(["ls", w], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); time.sleep(.7); a = time.time()
        ok("в неё заходят — остальные не ждут", p.poll() is None and os.listdir(d) and time.time() - a < 1); M.post(s, "/torrents", {"action": "rem", "hash": "ab" * 20})
        try: ok("удалили — ожидание кончилось", p.wait(5) != 0)
        except subprocess.TimeoutExpired: p.kill(); ok("удалили — ожидание кончилось", False)
        # выключение
        p = subprocess.Popen(["cat", dead], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); f = open(big, "rb"); f.read(100000); time.sleep(.5); a = time.time(); r = put(enabled=False); ok("выключается при открытом файле", not mounted(d) and r["state"] == "off" and time.time() - a < 5, [r, time.time() - a])
        try: ok("читающий получает ошибку, а не зависает", p.wait(5) != 0)
        except subprocess.TimeoutExpired: p.kill(); ok("читающий получает ошибку, а не зависает", False)
        try: f.close()
        except OSError: pass
        fd = lambda: len(os.listdir(f"/proc/{s.p.pid}/fd")); th = lambda: int(next(l for l in open(f"/proc/{s.p.pid}/status") if l.startswith("Threads")).split()[1])
        time.sleep(1); a = fd(), th()
        for _ in range(20): put(enabled=True); os.listdir(d); open(big, "rb").read(10); put(enabled=False)
        time.sleep(1); ok("включение и выключение не копит файлы и потоки", fd() <= a[0] + 1 and th() <= a[1] + 1, [a, fd(), th()])
        # закрытые раздачи: список есть, раздачи не открыты
        put(enabled=True); s.stop(); ok("при остановке отключилась", not mounted(d)); s = C.Srv(b, 18096, 18296, r_, keep=True); time.sleep(.5); w = walk(d); st = [x["stat"] for x in json.loads(M.post(s, "/torrents", {"action": "list"})[2])]
        ok("обход папок не открывает раздачи", len(w) > 10 and set(st) == {5}, [len(w), st]); ok("чтение открывает", open(big, "rb").read(1000) == C.DATA[:1000])
        subprocess.run(["umount", d], check=True); time.sleep(.5); ok("отключили руками — сервер жив и сказал об этом", s.req("GET", "/echo")[0] == 200 and "отключили" in log()); put(enabled=False); r = put(enabled=True); ok("и подключает снова", mounted(d), r)
        f = open(big, "rb"); f.read(10); subprocess.run(["umount", "-l", d], check=True); subprocess.run(["mount", "-t", "tmpfs", "x", d], check=True); put(enabled=False); ok("чужую папку на том же месте не отключаем", mounted(d)); subprocess.run(["umount", d], check=True)
        try: f.close()
        except OSError: pass
        put(enabled=True)
        s.p.kill(); s.p.wait(); ok("убитый сервер оставил мёртвую папку", err(lambda: os.listdir(d)) == errno.ENOTCONN)
        os.symlink(root + "/m", root + "/link"); conf(r_, root + "/link/глубже/", "yes")  # путь через ссылку и со слешем в конце
        s = C.Srv(b, 18096, 18296, r_, keep=True); time.sleep(1); ok("после падения подключается снова", err(lambda: os.listdir(d)) == "вышло" and mounted(d))
    finally: s.stop()
    ok("в конце ничего не подключено", not any("torrserver" in l for l in open("/proc/mounts")))


def cpu(s):
    f = open(f"/proc/{s.p.pid}/stat").read().rsplit(")", 1)[1].split(); return (int(f[11]) + int(f[12])) / os.sysconf("SC_CLK_TCK")


def price(b, root, tag):
    d = root + "/p" + tag; s = C.Srv(b, 18097, 18297, root + "/ps" + tag, args=("-f", d)); out = {}
    try:
        M.add(s); time.sleep(1.5); big = next(os.path.join(r, f) for r, _, fs in os.walk(d) for f in fs if "big" in f); sha(big); gb = 10 * C.FILES[0][1] / 2**30
        for bs in ("4k", "64k", "1M"):
            a, t = cpu(s), time.time()
            for _ in range(10): subprocess.run(["dd", "if=" + big, "of=/dev/null", "bs=" + bs], check=True, capture_output=True)
            out[bs] = f"{round((cpu(s) - a) * 1000 / gb)} мс/ГБ, {round(gb / (time.time() - t), 2)} ГБ/с"
        for i in range(300): M.post(s, "/torrent/upload", M.form([("t.torrent", torrent(f"Р{i}", [(99, [f"{j}.mkv"]) for j in range(10)]))], save="1")[0], headers=M.form([("t.torrent", b"")])[1])
        time.sleep(3); n = 5; a, t = cpu(s), time.time()
        for _ in range(n): time.sleep(1.1); subprocess.run(["ls", "-l", d + "/other"], check=True, capture_output=True)
        out["ls -l на 300 раздач, мс"] = round((time.time() - t) * 1000 / n - 1100, 1); out["процессор, мс"] = round((cpu(s) - a) * 1000 / n, 1); return out
    finally: s.stop()


def main():
    a, b = map(os.path.abspath, sys.argv[1:3]); root = tempfile.mkdtemp(); C.SETS["ShowFSActiveTorr"] = False; res = []
    # Не root тоже должен читать папки внутри временной.
    os.chmod(root, 0o755)
    T(target=http.server.ThreadingHTTPServer(("127.0.0.1", C.TRACK_PORT), C.Track).serve_forever, daemon=True).start()
    for n, x in (("A", a), ("B", b)):
        d = root + "/mnt" + n; os.makedirs(d); s = C.Srv(x, 18096, 18296, root + "/" + n, args=("-f", d)); time.sleep(1)
        try: assert mounted(d), "не подключилась: " + open(root + "/" + n + "/out.log").read()[-800:]; res.append(scenario(s, d))
        finally: s.stop()
        res[-1]["отключилась при остановке"] = not mounted(d)
        if mounted(d): subprocess.run(["umount", "-l", d])
    # Здесь TorrServer ошибается сам: лишний байт в конце файла, чужие данные при чтении из нескольких потоков, `rm` «удаётся».
    right = lambda k, v: k.startswith("чтение ") and v is True or k == "хвост" and v or k == "вразброс, ошибок" and v == 0 or "восемь" in k and all(v) or "отказ" in k and v
    for k in res[0]: ok("как у TorrServer: " + k if res[0][k] == res[1][k] else "верно, а у TorrServer нет: " + k, res[0][k] == res[1][k] or right(k, res[1][k]), f"\n  A: {res[0][k]}\n  B: {res[1][k]}")
    own(b, root)
    if "price" in sys.argv: print("TorrServer", price(a, root, "A")); print("наш       ", price(b, root, "B"))
    print("расхождений и ошибок:", bad); sys.exit(bool(bad))


if __name__ == "__main__": main()

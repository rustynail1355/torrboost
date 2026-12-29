#!/usr/bin/env python3
"""Модуль transcode живьём: python3 transcode.py /t/bin/<сборка> [films seek evil limit convert door voice] [tools=<папка>]. Внутри образа с ffmpeg (tslite-gst),
запуск — ~/tslite/tr-live.sh; рядом нужны compare.py и mods.py."""
import base64, hashlib, http.client, http.server, json, os, re, shutil, signal, ssl, subprocess, sys, tempfile, threading, time
import compare as C, mods as M

FF, FP = shutil.which("ffmpeg"), shutil.which("ffprobe")  # ими готовим и проверяем файлы
D = tempfile.mkdtemp(); BAD = []
def ok(name, good, more=""):
    print(("ок   " if good else "ПЛОХО"), name, more if not good else "", flush=True)
    if not good: BAD.append(name)
def ff(*a): subprocess.run([FF, "-loglevel", "error", "-y", *a], check=True, cwd=D)

def films():
    open(D + "/a.srt", "w").write("1\n00:00:01,000 --> 00:00:03,000\nПривет\n\n2\n00:00:08,000 --> 00:00:09,000\nПока\n\n3\n00:00:41,000 --> 00:00:42,000\nПоздно\n")
    src = ["-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25:duration=60", "-f", "lavfi", "-i", "sine=440:duration=60"]
    x = ["-c:v", "libx264", "-preset", "ultrafast", "-bf", "2", "-g", "100"]
    ff(*src, "-i", "a.srt", "-map", "0", "-map", "1", "-map", "1", "-map", "2", "-metadata:s:a:1", "title=-i /etc/passwd", "-metadata:s:s:0", "title=x\"\nEVIL", "-attach", "a.srt", "-metadata:s:t", "mimetype=application/x-truetype-font", *x, "-c:a:0", "ac3", "-c:a:1", "aac", "-c:s", "ass", "main.mkv")
    ff("-i", "main.mkv", "-map", "0:v", "-map", "0:a:0", "-c", "copy", "main.mp4"); ff("-i", "main.mkv", "-map", "0:v", "-map", "0:a:0", "-c", "copy", "main.ts")
    ff(*src, "-c:v", "mpeg4", "-q:v", "5", "-c:a", "mp3", "old.avi")
    ff(*src, "-t", "30", "-vf", "format=yuv420p10le", "-c:v", "libx265", "-preset", "ultrafast", "-x265-params", "log-level=error:keyint=50:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc", "-c:a", "aac", "hdr.mkv")
    open(D + "/evil.mkv", "w").write("#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\nhttp://127.0.0.1:18200/t.torrent\n#EXTINF:6,\nfile:///etc/passwd\n#EXT-X-ENDLIST\n")
    torrent(D, ["main.mkv", "main.mp4", "main.ts", "old.avi", "hdr.mkv", "evil.mkv"], ["a.mkv", "b.mp4", "c.ts", "d.avi", "e.mkv", "f.mkv"])  # номера — по алфавиту

def torrent(d, files, names):
    for a, b in zip(files, names): os.rename(f"{d}/{a}", f"{d}/{b}")
    C.FILES = []; C.DATA = b""
    for n in names: b = open(d + "/" + n, "rb").read(); C.FILES.append((n, len(b))); C.DATA += b
    C.PIECES[:] = [C.DATA[i:i + C.PIECE] for i in range(0, len(C.DATA), C.PIECE)]
    C.INFO.update(name="G", files=[{"length": n, "path": f.split("/")} for f, n in C.FILES], pieces=b"".join(hashlib.sha1(p).digest() for p in C.PIECES))
    C.IH = hashlib.sha1(C.benc(C.INFO)).digest(); C.HASH = M.C.HASH = C.IH.hex(); C.TORRENT = C.benc({"announce": f"http://127.0.0.1:{C.TRACK_PORT}/announce", "info": C.INFO})

HITS = []
class Track(C.Track):
    def do_GET(self): HITS.append(self.path); super().do_GET()

def procs(name="ffmpeg"):
    n = 0
    for p in os.listdir("/proc"):
        try:
            if p.isdigit() and os.path.basename(open(f"/proc/{p}/cmdline", "rb").read().split(b"\0")[0].decode()) == name and "Z" not in open(f"/proc/{p}/stat").read().rsplit(")", 1)[1][:3]: n += 1
        except OSError: pass
    return n
def till(f, sec):
    t = time.time()
    while time.time() - t < sec:
        if f(): return round(time.time() - t, 2) or 0.01
        time.sleep(0.1)

def frames(b):
    open(D + "/x.mp4", "wb").write(b)
    p = subprocess.run([FP, "-v", "error", "-show_entries", "packet=stream_index,pts_time,flags", "-of", "json", D + "/x.mp4"], capture_output=True, text=True)
    k = json.loads(p.stdout or "{}").get("packets", []); v = [float(x["pts_time"]) for x in k if x["stream_index"] == 0]
    key = [x["flags"].startswith("K") for x in k if x["stream_index"] == 0]
    err = subprocess.run([FF, "-v", "error", "-i", D + "/x.mp4", "-f", "null", "-"], capture_output=True, text=True).stderr
    a = [float(x["pts_time"]) for x in k if x["stream_index"] == 1]
    return {"v": v, "a": a, "key": bool(key and key[0]), "err": p.stderr[:300] + err[:300]}

class T:
    def __init__(s, b, extra="", n="1"):
        s.d = f"{D}/s{n}"; os.makedirs(s.d + "/cfg", exist_ok=True)
        open(s.d + "/cfg/torrserver.conf", "w").write("[modules]\ntranscode = yes\n" + extra); s.s = C.Srv(b, 18096, 18296, s.d); M.add(s.s, "Г")
    def get(s, p, **k): return s.s.req("GET", p, **k)
    def open(s, i, q="", v=""):
        r = s.get(f"/gst/{C.HASH}/master.m3u8?index={i}{q}" + (f"&sid={v}" if v else "")); s.id = C.HASH + ("." + v if v else ""); s.master = r
        if r[0] != 200: return r
        s.list = s.get(r[2].decode().strip().splitlines()[-1])[2].decode(); s.init = s.get(f"/gst/{s.id}/init.mp4")[2]; s.segs = re.findall(r"seg/(\d+)", s.list); return r
    def seg(s, i, **k): return s.get(f"/gst/{s.id}/seg/{i}.m4s", **k)

def whole(t, name, i, dur, n, q=""):
    c = time.time(); r = t.open(i, q)
    if r[0] != 200: return ok(name, False, r)
    first = time.time() - c; laps = []; parts = []
    for k in t.segs: z = time.time(); parts.append(t.seg(k)); laps.append(round(time.time() - z, 2))
    took = time.time() - c
    ok(name + ": все куски 200", all(p[0] == 200 for p in parts), [p[0] for p in parts])
    f = frames(t.init + b"".join(p[2] for p in parts)); v = sorted(f["v"])
    ok(name + ": кадры", len(v) == n and not f["err"] and abs(v[0]) < 0.2 and abs(v[-1] - dur) < 0.3 and max(b - a for a, b in zip(v, v[1:])) < 0.09, (len(v), v[:2], v[-1:], f["err"]))
    ok(name + ": звук", f["a"] and abs(f["a"][-1] - dur) < 0.3 and max(b - a for a, b in zip(f["a"], f["a"][1:])) < 0.05, f["a"][:2] + f["a"][-1:])
    print(f"      кусков {len(parts)}, список {first:.2f} с, всего {took:.2f} с, самый долгий {max(laps)}, {laps};", re.search("#EXT-X-STREAM.*", r[2].decode())[0], flush=True)
    durs = [float(x) for x in re.findall(r"EXTINF:([\d.]+)", t.list)]; at = 0; wrong = []
    for k, (p, d) in enumerate(zip(parts, durs)):
        g = frames(t.init + p[2]); w = min(g["v"] or [-1])
        if abs(w - at) > 0.1 or not g["key"]: wrong.append((k, at, w, g["key"]))
        at += d
    print("      куски не со своего места или без ключевого кадра:", wrong[:5], len(wrong)); return wrong

VOICES = ["mka", "flac", "ac3", "eac3", "dts", "mp3", "m4a", "ogg", "wav", "aac", "thd"]
SHORT = ("ac3", "dts", "flac", "mka", "mp3", "wav", "ogg", "aac", "m4a", "eac3")
def voices(gap=4):
    """Фильм с гудком 440 Гц и озвучки: тишина и щелчок на первой секунде каждых четырёх, по нему виден сдвиг."""
    src = ["-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25:duration=60", "-f", "lavfi", "-i", "sine=440:duration=60", "-c:v", "libx264", "-preset", "ultrafast", "-g", "100"]
    ff(*src, "-c:a", "aac", "v1.mkv"); ff("-i", "v1.mkv", "-c", "copy", "v2.mkv"); names = ["S - 01.mkv", "S - 02.mkv"]; files = ["v1.mkv", "v2.mkv"]
    click = ["-f", "lavfi", "-i", f"aevalsrc='if(between(mod(t,{gap}),1,1.1),sin(2*PI*1000*t)*0.8,0)':s=48000:d=60", "-ac", "2"]
    for x in VOICES:
        kind = {"mka": ["-c:a", "aac"], "dts": ["-c:a", "dca", "-strict", "-2"], "m4a": ["-c:a", "aac"], "mp3": ["-q:a", "2"], "ogg": ["-c:a", "libvorbis"], "thd": ["-c:a", "truehd", "-strict", "-2", "-f", "truehd"]}.get(x, [])
        ff(*click, *kind, "w." + x); files.append("w." + x); names.append(f"Sound/{x}/S - 01.{x}")
    # Третья серия: озвучки на 20 секунд короче.
    ff("-i", "v1.mkv", "-c", "copy", "v3.mkv"); files.append("v3.mkv"); names.append("S - 03.mkv")
    for x in SHORT: ff("-i", "w.wav", "-t", "40", *(["-c:a", "aac"] if x in ("mka", "m4a") else ["-c:a", "dca", "-strict", "-2"] if x == "dts" else []), "s." + x); files.append("s." + x); names.append(f"Sound/{x}/S - 03.{x}")
    os.makedirs(D + "/Sound", exist_ok=True); [os.makedirs(f"{D}/Sound/{x}", exist_ok=True) for x in VOICES]; torrent(D, files, names)

def clicks(b):
    """Где в куске щелчки, в секундах фильма, и сколько в нём звука 440 Гц из самого фильма."""
    open(D + "/y.mp4", "wb").write(b); at = frames(b)["a"][:1]
    pcm = subprocess.run([FF, "-v", "error", "-i", D + "/y.mp4", "-map", "0:a", "-ac", "1", "-ar", "8000", "-f", "s16le", "-"], capture_output=True).stdout
    v = memoryview(pcm).cast("h"); loud = [i for i in range(0, len(v), 40) if max(map(abs, v[i:i + 40])) > 1500]
    return [round(at[0] + i / 8000, 3) for k, i in enumerate(loud) if not k or i - loud[k - 1] > 400] if at else [], len(loud) / max(1, len(v) / 40)

def voice(b):
    """Озвучка отдельным файлом так, как её включает Lampa: место в /audio, audio=1000+место, тот же зритель."""
    voices(); t = T(b, n="6"); r = t.get(f"/audio/{C.HASH}/1"); got = json.loads(r[2]) if r[0] == 200 else []
    ok("список озвучек", sorted(x["format"] for x in got) == sorted(VOICES), (r[0], [x["name"] for x in got]))
    for k, x in enumerate(got or [{"format": "нет списка"}]):
        if x["format"] == "thd": ok("озвучка thd: отказ, а не тишина", t.open(1, f"&audio={1000 + k}", v="lampa")[0] == 502); continue
        z = time.time(); r = t.open(1, f"&audio={1000 + k}", v="lampa"); first = time.time() - z; bad = []; laps = []
        for i in (0, 10, 3, 14) if r[0] == 200 else ():
            z = time.time(); g = t.seg(i); laps.append(round(time.time() - z, 2)); c, much = clicks(t.init + g[2]) if g[0] == 200 else ([], 0)
            if len(c) != 1 or abs(c[0] - (4 * i + 1)) > 0.05 or much > 0.1: bad.append((i, g[0], c, round(much, 2)))
        ok(f"озвучка {x['format']}: звук её и на своём месте", r[0] == 200 and not bad, (r[0], r[2][:200], bad)); print(f"      список {first:.2f} с, куски {laps}")
    r = t.open(1, "&audio=0", v="lampa"); ok("обратно на звук фильма", r[0] == 200 and clicks(t.init + t.seg(5)[2])[1] > 0.9)
    ok("нет такой озвучки, чужой серии — 404", (t.open(1, "&audio=1999")[0], t.open(2, "&audio=1000")[0]) == (404, 404))
    r = t.open(1, "&audio=1000", v="lampa2"); n = len(t.segs); parts = [t.seg(i)[2] for i in t.segs]; f = frames(t.init + b"".join(parts)); a = f["a"]
    ok("вся серия с озвучкой без дыр", n == 15 and len(f["v"]) == 1500 and not f["err"] and abs(a[-1] - 60) < 0.3 and max(y - x for x, y in zip(a, a[1:])) < 0.05, (n, len(f["v"]), a[-1:], f["err"]))
    n = 3; short = json.loads(t.get(f"/audio/{C.HASH}/{n}")[2])
    for k, x in enumerate(short):
        r = t.open(n, f"&audio={1000 + k}", v="lampa3"); bad = []
        for i in (13, 3, 9, 14):
            g = t.seg(i); f = frames(t.init + g[2]) if g[0] == 200 else {"v": []}
            if len(f["v"]) != 100: bad.append((i, g[0], len(f["v"]), g[2][:200] if g[0] != 200 else ""))
        ok(f"озвучка {x['format']} кончилась — видео идёт", r[0] == 200 and not bad, bad)
    ok("короткие озвучки все", len(short) == len(SHORT), short)
    t.s.stop(); ok("ffmpeg не остался", procs() == 0, procs())

def main():
    b = os.path.abspath(sys.argv[1]); parts = sys.argv[2:]
    # Серверу можно дать другие ffmpeg и ffprobe, например из образа: tools=<папка>.
    for x in [x for x in parts if x.startswith("tools=")]: parts.remove(x); os.environ["PATH"] = x[6:] + ":" + os.environ["PATH"]
    on = lambda n: not parts or n in parts
    threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", C.TRACK_PORT), Track).serve_forever, daemon=True).start()
    if on("voice"): voice(b)
    if parts == ["voice"]: print("плохо:", len(BAD), BAD); sys.exit(bool(BAD))
    films(); t = T(b)
    if on("films"):
        ok("mkv: куски с ключевых кадров", whole(t, "mkv", 1, 60, 1500) == [])
        r = t.master[2].decode(); ok("имя субтитров не ломает список", 'NAME="x\\" EVIL"' in r or 'NAME="x\\"EVIL"' in r, r)
        v = t.get(f"/gst/{t.id}/subs/0/10.vtt")[2].decode(); ok("субтитры из mkv", "Поздно" in v and "MPEGTS:" in v, v)
        whole(t, "mp4", 2, 60, 1500); whole(t, "ts", 3, 60, 1500)
        ok("avi без разрешения", t.open(4)[0] == 502)
    if on("seek"):
        t.open(1, v="s")
        for i in (12, 3, 13, 0, 14):
            c = time.time(); r = t.seg(i); c = time.time() - c; f = frames(t.init + r[2]); v = sorted(f["v"])
            ok(f"перемотка на {i}", r[0] == 200 and len(v) == 100 and abs(v[0] - 4 * i) < 0.1 and f["key"] and not f["err"], (r[0], len(v), v[:1], f["err"])); print(f"      {c:.2f} с")
        g = lambda h: (lambda r: (r[0], len(r[2]), r[1].get("content-range")))(t.seg(14, headers=h)); n = len(t.seg(14)[2])
        ok("часть куска", g({"Range": "bytes=0-99"}) == (206, 100, f"bytes 0-99/{n}") and g({"Range": f"bytes={n}-"})[0] == 416, g({"Range": "bytes=0-99"}))
        t.open(1, "&seconds=41", v="u"); ok("с середины", t.segs[0] == "10" and abs(sorted(frames(t.init + t.seg(10)[2])["v"])[0] - 40) < 0.1, t.segs)
        t.open(1, "&audio=1", v="w"); f = frames(t.init + t.seg(0)[2]); ok("вторая дорожка", len(f["a"]) > 100, len(f["a"]))
        ok("один ffmpeg на зрителя", procs() <= 4, procs())
        out = []; ths = [threading.Thread(target=lambda i=i: out.append((i, t.seg(i)[0]))) for i in (5, 6, 7)]; [x.start() for x in ths]; [x.join() for x in ths]; ok("куски просят сразу", all(c == 200 for _, c in out), out)
        ok("за концом 404, мусор 400", (t.seg(99)[0], t.seg("x")[0], t.seg("-1")[0]) == (404, 400, 400))
    if on("evil"):
        HITS.clear(); r = t.get(f"/gst/{C.HASH}/probe?index=6"); m = t.open(6); ok("плейлист под видом фильма", r[0] == 502 and m[0] == 502 and not HITS and b"root" not in r[2] + m[2], (r, m, HITS))
        for q in ("index=1&audio=0%20-i%20/etc/passwd", "index=1&seconds=-5", "index=1&sid=../../x", "index=-i", "index=1&audio=99999999999", "index=1%26x"):
            r = t.get(f"/gst/{C.HASH}/master.m3u8?{q}"); ok("запрос " + q, r[0] in (200, 502) and b"passwd" not in r[2].replace(b"NAME", b""), r[:1])
        ev = {"Origin": "http://evil.example"}; ok("чужой сайт не меняет настройки", t.s.req("POST", "/gst/settings", {"action": "def"}, ev)[0] == 403)
        cl = subprocess.run("cat /proc/[0-9]*/cmdline | tr '\\0' ' '", shell=True, capture_output=True, text=True).stdout; ok("чужих слов нет в ключах", "EVIL" not in cl and "/etc/passwd" not in cl)
    t.s.req("GET", "/gst/remove?hash=" + C.HASH)
    if on("limit"):
        M.add(t.s, "Г"); t.s.req("GET", "/gst/remove?hash=" + C.HASH)
        for v in "suw": t.get(f"/gst/remove?hash={C.HASH}.{v}")
        ok("удалённые остановлены", till(lambda: procs() == 0, 3), procs()); M.add(t.s, "Г")
        codes = [t.open(1, v=f"v{i}")[0] for i in range(5)]; ok("пятый зритель ждёт места", codes == [200] * 4 + [503] and procs() == 4, (codes, procs()))
        time.sleep(21); ok("простаивающий уступил", t.open(1, v="v9")[0] == 200 and procs() == 4, procs())
        x = till(lambda: procs() == 0, 75); ok("ушедшие остановлены", x, procs()); print("      через", x)
        ok("вернулся", t.seg(5)[0] == 200 and procs() == 1)
        M.post(t.s, "/torrents", {"action": "drop", "hash": C.HASH}); ok("раздачу закрыли", till(lambda: procs() == 0, 5), procs()); ok("heartbeat 404", t.get(f"/gst/{t.id}/heartbeat")[0] == 404)
        r = t.seg(6); ok("открылась снова", r[0] == 200, r[0])
        M.post(t.s, "/modules", {"action": "set", "id": "transcode", "enabled": False}); ok("выключен модуль", procs() == 0, procs()); ok("адреса нет", t.get("/gst/echo")[0] == 404)
        M.post(t.s, "/modules", {"action": "set", "id": "transcode", "enabled": True}); t.open(1); t.seg(0); n = procs(); c = time.time(); t.s.stop(); ok("сервер остановлен", n == 1 and procs() == 0 and time.time() - c < 6, (n, procs(), time.time() - c))
        t = T(b, n="2"); t.open(1); t.seg(0); n = procs(); t.s.p.send_signal(signal.SIGKILL); x = till(lambda: procs() == 0, 30); ok("kill -9", n == 1 and x, (n, procs())); print("      через", x); t.s.p.wait()
        ok("временных файлов нет", not [f for f in os.listdir("/tmp") if f.startswith("ts-") or "ffmpeg" in f], os.listdir("/tmp"))
    else: t.s.stop()
    if on("convert"):
        t = T(b, "[transcode]\nconvert = h264, avi, hdr\nfast = yes\nbitrate = 1500\ngpu = yes\n", n="3")
        ok("перекодирование: куски с ключевых кадров", [x for x in whole(t, "h264 в h264", 1, 60, 1500) if x[2] != -1] == []); whole(t, "avi", 4, 60, 1500)
        r = t.open(5); print("      hdr:", r[0], r[2][-300:]); 
        if r[0] == 200: whole(t, "hdr", 5, 30, 750)
        ok("HDR переведён в обычную картинку", b"avc1" in r[2] and b"VIDEO-RANGE=SDR" in r[2], r[2][-300:])
        t.open(1, v="q")
        for i in (8, 2, 9):
            f = frames(t.init + t.seg(i)[2]); v = sorted(f["v"]); ok(f"перемотка на {i} с перекодированием", len(v) == 150 and abs(v[0] - 6 * i) < 0.05 and f["key"], (len(v), v[:1], f["err"]))
        t.s.stop()
        t = T(b, "[transcode]\nkeep_audio = ac3\n", n="4")
        whole(t, "ac3 как есть", 1, 60, 1500); ok("звук назван", "ac-3" in t.master[2].decode(), t.master[2][-300:]); t.s.stop()
    if on("door"):
        # Пароль: просмотр имеющейся раздачи открыт, остальное закрыто. HTTPS: тот же просмотр, в списках нет http://.
        d = f"{D}/s5"; os.makedirs(d + "/cfg"); open(d + "/cfg/torrserver.conf", "w").write("[modules]\ntranscode = yes\npassword = yes\nhttps = yes\ndiscovery = no\n[password]\nuser = u\npassword = secret-1\n[https]\nport = 18443\n")
        s = C.Srv(b, 18096, 18296, d); me = {"Authorization": "Basic " + base64.b64encode(b"u:secret-1").decode()}; plain = s.req; ctx = ssl._create_unverified_context()
        def tls(m, p, body=None, headers=None, timeout=60):
            c = http.client.HTTPSConnection("127.0.0.1", 18443, context=ctx, timeout=timeout); h = dict(headers or {}); body = json.dumps(body) if isinstance(body, dict) else body
            c.request(m, p, body, h); r = c.getresponse(); x = r.read(); c.close(); return r.status, {k.lower(): v for k, v in r.getheaders()}, x
        class V(T):
            def __init__(s, get): s.go = get
            def get(s, p, **k): return s.go("GET", p, **k)
        H = "/gst/" + C.HASH; ok("пароль: чужой раздачи нет", tls("GET", H + "/master.m3u8?index=1")[0] == 401)
        s.req = lambda m, p, body=None, headers=None, timeout=60: tls(m, p, body, {**me, **(headers or {})}, timeout); M.add(s, "Г")
        for name, get in (("https", tls), ("http", plain)):
            t = V(get); r = t.open(1); f = frames(t.init + t.seg(0)[2]) if r[0] == 200 else {}
            ok(name + ": просмотр без пароля", r[0] == 200 and len(f["v"]) == 100 and not f["err"], r); ok(name + ": в списках нет http://", b"http:" not in r[2] and "http:" not in t.list, (r[2], t.list[:300]))
            ok(name + ": субтитры", "Привет" in t.get(f"/gst/{t.id}/subs/0/0.vtt")[2].decode()); ok(name + ": probe и heartbeat", [t.get(x)[0] for x in (H + "/probe?index=1", f"/gst/{t.id}/heartbeat")] == [200, 200])
            beat = t.get(f"/gst/{t.id}/heartbeat")[2]; ok(name + ": в heartbeat нет ключей трекеров", b'"Torrent"' in beat and b"torrs_hash" not in beat, beat[:300])
        for m, p, body in (("GET", "/gst/settings", None), ("POST", "/gst/settings", {"action": "def"}), ("GET", "/gst/echo", None), ("GET", "/gst/remove?hash=" + C.HASH, None), ("GET", "/gst/" + "a" * 40 + "/probe?index=1", None), ("GET", H + "/../settings", None), ("GET", "/gst/settings/x", None)):
            c = tls(m, p, body)[0]; ok(f"пароль закрывает {m} {p[:30]}", c in (400, 401) or ".." in p and c == 404, c)
        ok("с паролем", [s.req("GET", p)[0] for p in ("/gst/settings", "/gst/echo")] == [200, 200]); ok("неверный пароль", tls("GET", "/gst/settings", None, {"Authorization": "Basic eDp5"})[0] == 401); s.stop(); ok("ffmpeg не остался", procs() == 0, procs())
    print(open(f"{D}/s1/out.log").read()[-1500:] if BAD else ""); print("плохо:", len(BAD), BAD); sys.exit(bool(BAD))
main()

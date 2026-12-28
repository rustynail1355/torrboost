#!/usr/bin/env python3
"""Просмотр на странице в настоящем Chrome: перекодирование, звуковые дорожки, субтитры, перемотка, обрывы.

Запуск на стенде: ~/venv/bin/python <этот файл> <программа> [папка для снимков]
Сервер работает в контейнере с ffmpeg (tslite-gst), Chrome — в контейнере price-chrome:local: у сборки Chromium
из Playwright нет H.264 и AAC. Наружу ничего не открывается, порты только на 127.0.0.1.
"""
import hashlib, http.client, json, os, re, shutil, subprocess, sys, tempfile, threading, time
sys.path.insert(0, os.getcwd())
import compare as C
from playwright.sync_api import sync_playwright

PORT, PEERS, CDP = 18330, 18331, 18332
URL, bad, NAME = f"http://127.0.0.1:{PORT}", [], f"page-film-{os.getpid()}"
FF, CHROME = os.environ.get("IMG", "tslite-gst"), "price-chrome:local"


def ok(name, cond, extra=""):
    print("ок  " if cond else "НЕТ ", name, "" if cond else str(extra)[:700], flush=True)
    if not cond:
        bad.append(name)
        try: print("     раздача:", req("POST", "/torrents", {"action": "get", "hash": C.HASH})[1].decode()[:900], "\n", docker("top", NAME, "-eo", "pid,etimes,stat,args").stdout[:1500])
        except Exception as e: print("     сервер молчит:", e)


def docker(*a, **k): return subprocess.run(["docker", *a], capture_output=True, text=True, **k)


def films(d):
    """Каждую секунду цвет кадра другой не нужен: место проверяем по времени и по репликам."""
    open(d + "/a.srt", "w").write("".join(f"{i + 1}\n00:0{i // 6}:{i % 6}1,000 --> 00:0{i // 6}:{i % 6}8,000\nРеплика {i}\n\n" for i in range(18)))
    src = "-f lavfi -i testsrc2=size=640x360:rate=25:duration=180 -f lavfi -i sine=440:duration=180 -f lavfi -i sine=880:duration=180"
    x, two = "-c:v libx264 -preset ultrafast -bf 2 -g 100", "-metadata:s:a:0 language=rus -metadata:s:a:0 title=Дубляж -metadata:s:a:1 language=eng"
    run = [f"ffmpeg -loglevel error -y {src} -i a.srt -map 0 -map 1 -map 2 -map 3 {two} -metadata:s:s:0 language=rus -metadata:s:s:0 title='<b>Полные</b>' {x} -c:a:0 ac3 -ac:a:0 6 -c:a:1 dca -strict -2 -c:s srt '1 film.mkv'",
           f"ffmpeg -loglevel error -y {src} -t 60 -map 0 -map 1 {x} -c:a aac '2 plain.mp4'",
           f"ffmpeg -loglevel error -y {src} -t 60 -map 0 -map 1 -c:v mpeg2video -c:a mp2 '3 old.ts'",
           f"ffmpeg -loglevel error -y {src} -t 30 -map 0 -map 1 -c:v libx265 -preset ultrafast -x265-params log-level=error -c:a ac3 '4 hevc.mkv'", "cp a.srt '2 plain.rus.srt'",
           f"ffmpeg -loglevel error -y {src} -t 40 -map 0 -map 1 -af 'aselect=not(between(t\\,10\\,14))' {x} -c:a ac3 '5 gap.mkv'"]
    r = docker("run", "--rm", "--network", "none", "-u", f"{os.getuid()}:{os.getgid()}", "-v", f"{d}:/d", "-w", "/d", "--entrypoint", "sh", FF, "-ec", "\n".join(run)); assert r.returncode == 0, r.stderr
    names = sorted(n for n in os.listdir(d) if n[0].isdigit()); C.FILES = [(n, os.path.getsize(f"{d}/{n}")) for n in names]
    C.DATA = b"".join(open(f"{d}/{n}", "rb").read() for n in names); C.PIECES[:] = [C.DATA[i:i + C.PIECE] for i in range(0, len(C.DATA), C.PIECE)]
    C.INFO.update(name="Фильмы", files=[{"length": n, "path": [f]} for f, n in C.FILES], pieces=b"".join(hashlib.sha1(p).digest() for p in C.PIECES))
    C.IH = hashlib.sha1(C.benc(C.INFO)).digest(); C.HASH = C.IH.hex(); C.TORRENT = C.benc({"announce": "http://127.0.0.1:1/announce", "info": C.INFO})
    return {n: i + 1 for i, n in enumerate(names)}


def req(m, p, b=None, **h):
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=60); c.request(m, p, json.dumps(b) if isinstance(b, dict) else b, {"Content-Type": "application/json", **h}); r = c.getresponse(); d = r.read(); c.close(); return r.status, d


def till(f, sec=20):
    end = time.time() + sec
    while time.time() < end:
        try:
            if f(): return True
        except Exception: pass
        time.sleep(.2)
    return False


def server(binary, d, on=True, path=True):
    docker("rm", "-f", NAME); shutil.rmtree(d + "/cfg", ignore_errors=True); os.makedirs(d + "/cfg")
    open(d + "/cfg/torrserver.conf", "w").write(f"[modules]\ntranscode = {'yes' if on else 'no'}\n[server]\nport = {PORT}\n[peers]\nport = {PEERS}\ndht = no\nupnp = no\n")
    r = docker("run", "-d", "--init", "--name", NAME, "--cpus", "3", "-u", f"{os.getuid()}:{os.getgid()}", "-p", f"127.0.0.1:{PORT}:{PORT}", "-p", f"127.0.0.1:{PEERS}:{PEERS}",
               "-v", f"{binary}:/ts:ro", "-v", f"{d}/cfg:/cfg", *([] if path else ["-e", "PATH=/nowhere"]), "--entrypoint", "/ts", FF, "--path", "/cfg"); assert r.returncode == 0, r.stderr
    assert till(lambda: req("GET", "/echo")[0] == 200), docker("logs", NAME)
    req("POST", "/password", {"decline": True}); e = "xx"
    body = f"--{e}\r\nContent-Disposition: form-data; name=\"save\"\r\n\r\ntrue\r\n--{e}\r\nContent-Disposition: form-data; name=\"f\"; filename=\"t.torrent\"\r\n\r\n".encode() + C.TORRENT + f"\r\n--{e}--\r\n".encode()
    r = req("POST", "/torrent/upload", body, **{"Content-Type": f"multipart/form-data; boundary={e}"}); assert r[0] == 200 and C.HASH.encode() in r[1], r


def main():
    binary, shots = os.path.abspath(sys.argv[1]), sys.argv[2] if len(sys.argv) > 2 else None
    if shots: os.makedirs(shots, exist_ok=True)
    d = tempfile.mkdtemp(prefix="page-film-"); alive = [True]; chrome = NAME + "-chrome"
    try:
        ids = films(d); server(binary, d); threading.Thread(target=C.peer, args=(PEERS, lambda: alive[0]), daemon=True).start()
        r = docker("run", "-d", "--init", "--name", chrome, "--network", "host", "--shm-size", "1g", "--entrypoint", "google-chrome", CHROME, "--headless=new", "--no-sandbox", "--no-first-run", "--disable-gpu",
                   "--user-data-dir=/tmp/x", f"--remote-debugging-port={CDP}", "--remote-debugging-address=127.0.0.1", "about:blank"); assert r.returncode == 0, r.stderr
        with sync_playwright() as p:
            br = None
            for _ in range(50):
                try: br = p.chromium.connect_over_cdp(f"http://127.0.0.1:{CDP}"); break
                except Exception: time.sleep(.4)
            on(br, ids, shots); off(br, ids, shots, binary, d); br.close()
    finally:
        alive[0] = False
        if bad: print(docker("logs", "--tail", "40", NAME).stdout, docker("logs", "--tail", "40", NAME).stderr)
        docker("rm", "-f", NAME, chrome); shutil.rmtree(d, ignore_errors=True)
    print("не прошло:", len(bad), bad if bad else ""); return 1 if bad else 0


def tab(br, w=1200, h=800, **k):
    pg = br.new_context(viewport={"width": w, "height": h}, locale="ru-RU", **k).new_page(); pg.errs = []; pg.asked = []
    pg.on("pageerror", lambda e: pg.errs.append(str(e))); pg.on("console", lambda m: pg.errs.append(m.text) if m.type == "error" and not re.search("status of|ERR_FAILED|INCOMPLETE_CHUNKED|EMPTY_RESPONSE|CONNECTION_RE", m.text) else None)  # отказы в связи — это перезапуск сервера
    pg.on("request", lambda r: pg.asked.append(r.url.replace(URL, ""))); pg.set_default_timeout(15000); pg.goto(f"{URL}/#{C.HASH}"); pg.wait_for_selector(".f"); return pg


T = lambda pg: pg.evaluate("document.querySelector('#player video').currentTime")
CUES = "(()=>{const t=document.querySelector('#player video').textTracks[0];return t&&t.mode==='showing'?[...t.activeCues].map(c=>c.text).join('|'):''})()"
def goes(pg, at=0, sec=25): return till(lambda: T(pg) > at + 1 and not pg.evaluate("document.querySelector('#player video').paused"), sec)
def play(pg, i): pg.click(f"[data-a='play:{i}'] >> nth=-1")
def seek(pg, t): pg.evaluate(f"document.querySelector('#player video').currentTime={t}")
def shot(pg, shots, n):
    if shots: pg.screenshot(path=f"{shots}/{n}.png")


def on(br, ids, shots):
    film, pg = ids["1 film.mkv"], tab(br); t = time.time(); play(pg, film); ok("mkv идёт через перекодирование", goes(pg), pg.inner_text("#player")); print(f"       до второй секунды фильма: {time.time() - t:.1f} с")
    ok("длина фильма известна", abs(pg.evaluate("document.querySelector('#player video').duration") - 180) < 1); ok("сообщение убрано", not pg.is_visible("#perr") and not pg.is_visible("#pnote"))
    ok("звук есть", till(lambda: pg.evaluate("document.querySelector('#player video').webkitAudioDecodedByteCount") > 1000))
    l = pg.locator("#aud option").all_inner_texts(); ok("звуковые дорожки названы", l == ["Русский, Дубляж, AC3 5.1", "Английский, DTS 1.0"], l)
    l = pg.locator("#sub option").all_inner_texts(); ok("субтитры названы, разметка — текст", l == ["Выключены", "Русский, <b>Полные</b>"], l)
    pg.select_option("#sub", index=1); seek(pg, 4); ok("реплика на своём месте", till(lambda: pg.evaluate(CUES) == "Реплика 0"), pg.evaluate(CUES)); shot(pg, shots, "player-pc")
    for at in (124, 34, 154): 
        t = time.time(); seek(pg, at); ok(f"перемотка на {at} с", goes(pg, at) and T(pg) < at + 12, (T(pg), pg.inner_text("#player"))); print(f"       {time.time() - t:.1f} с")
        ok("и реплика та", till(lambda: pg.evaluate(CUES) == f"Реплика {int(T(pg)) // 10}" and int(T(pg)) % 10 in range(1, 8), 15), (T(pg), pg.evaluate(CUES)))
    for at in (10, 60, 90, 20, 100): seek(pg, at); pg.wait_for_timeout(60)
    ok("пять перемоток подряд", goes(pg, 100), T(pg)); seek(pg, 40); goes(pg, 40); pg.asked.clear(); was = T(pg); pg.select_option("#aud", "1")
    ok("другая дорожка: фильм с того же места", goes(pg, was) and any("audio=1" in u for u in pg.asked) and T(pg) < was + 25, (was, T(pg), pg.asked[:4]))
    ok("субтитры остались", till(lambda: pg.evaluate(CUES).startswith("Реплика")), pg.evaluate(CUES)); pg.select_option("#sub", ""); ok("субтитры выключаются", pg.evaluate(CUES) == "")
    pg.select_option("#sub", index=1); pg.evaluate("document.querySelector('#player video').textTracks[0].mode='disabled'"); ok("субтитры выключены в меню браузера: список это видит", till(lambda: pg.input_value("#sub") == "", 5) and not pg.errs, pg.errs)
    pg.evaluate("document.querySelector('#player video').pause()"); pg.wait_for_timeout(300); pg.select_option("#aud", "0"); pg.wait_for_timeout(4000); ok("на паузе надпись «Готовим» убрана", not pg.is_visible("#perr"), pg.inner_text("#player"))
    ok("пауза при смене дорожки сохраняется", pg.evaluate("document.querySelector('#player video').paused")); pg.evaluate("document.querySelector('#player video').play()")
    seek(pg, 176); ok("доходит до конца", till(lambda: pg.evaluate("document.querySelector('#player video').ended"), 25), T(pg)); seek(pg, 5); pg.evaluate("document.querySelector('#player video').play()"); ok("и снова с начала", goes(pg, 5), T(pg))
    ok("отметка на сервере", [x["file_index"] for x in json.loads(req("POST", "/viewed", {"action": "list", "hash": C.HASH})[1])] == [film])
    seek(pg, 60); goes(pg, 60); pg.route("**/seg/*", lambda r: r.abort()); seek(pg, 100); ok("связь пропала: сказано", till(lambda: pg.is_visible("#perr") and "прервался" in pg.inner_text("#perr"), 40), pg.inner_text("#player")); pg.unroute("**/seg/*"); ok("связь вернулась: идёт дальше сам", goes(pg, 100, 20) and not pg.is_visible("#perr"), (T(pg), pg.inner_text("#player")))
    # сервер забыл зрителя: страница представляется заново
    req("GET", f"/gst/settings"); docker("restart", "-t", "5", NAME); assert till(lambda: req("GET", "/echo")[0] == 200); pg.asked.clear(); seek(pg, 130); ok("после перезапуска сервера идёт дальше", goes(pg, 130, 40), (T(pg), pg.inner_text("#player")))
    pg.keyboard.press("Escape"); ok("закрылся", not pg.is_visible("#player")); pg.wait_for_timeout(1500); pg.asked.clear(); pg.wait_for_timeout(1500); ok("и ничего больше не качает", not any("/gst/" in u for u in pg.asked), pg.asked)
    pg.asked.clear(); play(pg, ids["2 plain.mp4"]); ok("понятный браузеру mp4 — без ffmpeg", goes(pg) and any("/stream/" in u for u in pg.asked) and not any("master" in u for u in pg.asked), pg.asked)
    ok("субтитры рядом с фильмом", till(lambda: pg.locator("#sub option").count() == 2), pg.inner_text("#player")); pg.select_option("#sub", index=1); seek(pg, 13); ok("и они видны", till(lambda: pg.evaluate(CUES) == "Реплика 1"), pg.evaluate(CUES)); pg.keyboard.press("Escape")
    play(pg, ids["3 old.ts"]); ok("негодный формат объяснён", till(lambda: pg.is_visible("#pnote") and pg.is_visible("#perr")), pg.inner_text("#player")); print("      ", pg.inner_text("#player").replace("\n", " / ")); shot(pg, shots, "player-bad"); pg.keyboard.press("Escape")
    play(pg, ids["4 hevc.mkv"]); ok("HEVC: идёт или объяснено", till(lambda: T(pg) > 1 or "VLC" in pg.inner_text("#player")), pg.inner_text("#player")); print("      ", pg.inner_text("#player").replace("\n", " / ")); shot(pg, shots, "player-hevc"); pg.keyboard.press("Escape")
    play(pg, ids["5 gap.mkv"]); goes(pg); seek(pg, 7); ok("разрыв в звуке не останавливает фильм", goes(pg, 16, 25), pg.evaluate("(()=>{const v=document.querySelector('#player video');return [v.currentTime,[...Array(v.buffered.length)].map((_,i)=>[v.buffered.start(i),v.buffered.end(i)])]})()")); pg.keyboard.press("Escape")
    ok("ошибок в консоли нет", not pg.errs, pg.errs); pg.context.close()
    pg = tab(br); pg.evaluate("delete window.AbortController"); play(pg, film); ok("браузер без AbortController: идёт", goes(pg), pg.inner_text("#player")); pg.context.close()
    pg = tab(br, 390, 780, has_touch=True, is_mobile=True, device_scale_factor=2); play(pg, film); ok("телефон: идёт", goes(pg)); pg.select_option("#sub", index=1); seek(pg, 13); till(lambda: pg.evaluate(CUES)); shot(pg, shots, "player-phone")
    ok("телефон: плеер не шире экрана, видео видно", pg.evaluate("document.querySelector('#player').scrollWidth<=innerWidth&&document.querySelector('#player video').getBoundingClientRect().height>250"), pg.evaluate("document.querySelector('#player video').getBoundingClientRect().height"))
    ok("телефон: под палец", not pg.evaluate("[...document.querySelectorAll('#player button,#player select')].filter(e=>e.getBoundingClientRect().height<43.5).length")); pg.context.close()


def off(br, ids, shots, binary, d):
    server(binary, d, on=False); pg = tab(br); play(pg, ids["1 film.mkv"]); ok("модуль выключен: сказано, что включить", till(lambda: "Перекодирование видео" in pg.inner_text("#player")), pg.inner_text("#player")); shot(pg, shots, "player-off")
    pg.click("[data-a=tcset]"); pg.wait_for_selector("#m-transcode"); ok("кнопка ведёт к модулю", not pg.is_visible("#player") and not pg.is_checked("#m-transcode")); pg.context.close()
    server(binary, d, path=False); pg = tab(br); play(pg, ids["1 film.mkv"]); ok("нет ffmpeg: сказано", till(lambda: "ffmpeg" in pg.inner_text("#player")), pg.inner_text("#player")); print("      ", pg.inner_text("#player").replace("\n", " / ")); shot(pg, shots, "player-noffmpeg"); pg.context.close()


if __name__ == "__main__": sys.exit(main())

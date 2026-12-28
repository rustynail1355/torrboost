"""Страница по http после включения redirect сама открывается по https, а от «no» и чужих строк остаётся на месте.
Запуск на стенде: ~/venv/bin/python <этот файл> bin/<сборка>"""
import os, shutil, sys, tempfile
sys.path.insert(0, os.getcwd())
import compare as C
from playwright.sync_api import sync_playwright
bad = 0
def ok(n, c, x=""):
    global bad; bad += not c; print("да " if c else "НЕТ", n, "" if c else x)
def put(pg, k, v): pg.fill("#ms-https-" + k, v); pg.keyboard.press("Tab")
for key in ("redirect", "only"):
    d = tempfile.mkdtemp(); os.makedirs(d + "/cfg"); open(d + "/cfg/torrserver.conf", "w").write("[modules]\nhttps = yes\ndiscovery = no\n[https]\nport = 18453\n")
    s = C.Srv(os.path.abspath(sys.argv[1]), 18452, 18454, d)
    try:
        with sync_playwright() as p:
            b = p.chromium.launch(); pg = b.new_context(ignore_https_errors=True).new_page()
            pg.goto("http://127.0.0.1:18452/#settings"); pg.wait_for_selector("#ms-https-" + key)
            put(pg, key, "no"); pg.wait_for_timeout(1500); ok(key + " = no: страница на месте", pg.url.startswith("http://"), pg.url)
            put(pg, key, "yes")
            try: pg.wait_for_url("https://127.0.0.1:18453/#settings", timeout=8000)
            except Exception as e: print(e)
            ok(key + " = yes: страница перешла на HTTPS", pg.url == "https://127.0.0.1:18453/#settings", pg.url)
            if pg.url.startswith("https"): pg.wait_for_selector("#ms-https-" + key); ok("настройки на месте", pg.input_value("#ms-https-" + key) == "yes")
            b.close()
    finally: s.stop(); shutil.rmtree(d)
print("не прошло:", bad); sys.exit(bad > 0)

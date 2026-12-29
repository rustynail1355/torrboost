#!/usr/bin/env python3
"""Языки страницы в настоящем браузере: page_lang.py <программа> [папка снимков].

На английской странице с ошибками в настройках не должно остаться ни одной русской буквы, свой перевод из папки lang виден
без пересборки, непереведённое в нём — по-английски, а разметка из него не исполняется."""
import json, os, re, subprocess, sys, tempfile, time, urllib.request
from playwright.sync_api import sync_playwright

PORT = 18397
AT = f"http://127.0.0.1:{PORT}"
bad = 0


def ok(what, yes, seen=""):
    global bad
    bad += not yes
    print("  да " if yes else "  НЕТ", what, "" if yes else seen)


def main():
    shots = sys.argv[2] if len(sys.argv) > 2 else ""
    if shots:
        os.makedirs(shots, exist_ok=True)
    d = tempfile.mkdtemp(prefix="pagelang-")
    os.mkdir(d + "/lang")
    open(d + "/torrserver.conf", "w").write(
        "[server]\nport = 70000\n[cache]\nsize = много\nplace = disk\n[nothing]\n[modules]\nsearch_torznab = yes\ntmdb = yes\ntelegram = yes\nhttps = yes\nwatch_folder = yes\n[https]\ncert = /нет\n[speed]\nuntil 5 min = 3 apples\n")
    open(d + "/lang/de.txt", "w").write(
        "# Notiz\n[language]\nname = Deutsch\n[page]\nsettings = Einstellungen\nadd = <img src=x onerror=window.pwned=1>\n[settings]\nserver.port = <b>Anschluss</b>\n")
    srv = subprocess.Popen([sys.argv[1], "--path", d, "--port", str(PORT)], stdout=open(d + "/log", "w"), stderr=subprocess.STDOUT)
    try:
        for _ in range(100):
            try:
                urllib.request.urlopen(AT + "/echo", timeout=1).read()
                break
            except OSError:
                time.sleep(0.1)
        ask = lambda lang: json.load(urllib.request.urlopen(urllib.request.Request(AT + "/conf", headers=lang), timeout=5))["problems"]
        plain, ru, en = ask({}), ask({"X-Lang": "ru"}), ask({"X-Lang": "en"})
        ok("без заголовка и с русским ошибки прежние", plain == ru and all(re.search("[а-я]", p) for p in ru), ru)
        print("\n".join(f"       {a}\n       {b}" for a, b in zip(ru, en)))
        ok("по-английски все", len(en) == len(ru) > 4 and not re.search("[а-я]{3}", " ".join(en).replace("много", "")), en)
        with sync_playwright() as p:
            br = p.chromium.launch()
            for lang, w in (("en", 1280), ("en", 390), ("ru", 1280), ("de", 1280)):
                pg = br.new_context(viewport={"width": w, "height": 900}, locale="en-US").new_page()
                errs = []
                pg.on("pageerror", lambda e: errs.append(str(e)))
                pg.goto(AT)
                pg.evaluate("l=>{localStorage.setItem('ts.lang',JSON.stringify(l));localStorage.setItem('ts.hints','true')}", lang)
                pg.goto(AT)
                pg.click("[data-a=set]")
                pg.wait_for_selector("[data-a^='grp:']")
                for a in pg.eval_on_selector_all("[data-a^='grp:'][aria-expanded=false]", "l=>l.map(e=>e.dataset.a)"):
                    pg.click(f"[data-a='{a}']")
                pg.wait_for_timeout(300)
                text = pg.inner_text("body") + " ".join(pg.eval_on_selector_all("[aria-label],[placeholder],[title]", "l=>l.map(e=>[e.ariaLabel,e.placeholder,e.title].join(' '))"))
                if lang != "ru":
                    left = [l for l in text.splitlines() if re.search("[а-яё]", l.replace("Русский", "").replace("много", "").replace("/нет", ""))]
                    ok(f"{lang}, {w}: русского на странице нет", not left, left[:9])
                ok(f"{lang}, {w}: нет пустых и undefined", "undefined" not in text and "{" not in text, re.findall(".{30}(?:undefined|[{]).{30}", text)[:3])
                ok(f"{lang}, {w}: ничего не шире экрана, ошибок сценария нет", pg.evaluate("document.documentElement.scrollWidth<=innerWidth") and not errs, errs)
                if lang == "en":
                    pg.fill("#o-peers-connections", "abc")
                    pg.keyboard.press("Tab")
                    pg.click("[data-a=save]")
                    pg.wait_for_selector(".s .err")
                    said = [t for t in pg.eval_on_selector_all(".s .err", "l=>l.map(e=>e.textContent)") if "default" in t or "Example" in t or "number" in t]
                    ok(f"{lang}, {w}: отказ при сохранении по-английски", said and not re.search("[а-я]", said[0]), said)
                    print("      ", said)
                if lang == "de":
                    ok("свой перевод виден, остальное по-английски", "Einstellungen" in text and "Torrents" in text and "Modules" in text)
                    ok("в списке языков он назван", "Deutsch" in pg.inner_text("#lang"))
                    ok("разметка из перевода не исполняется", not pg.evaluate("window.pwned") and pg.locator("header img,#add img,.s b").count() == 0)
                if shots:
                    pg.screenshot(path=f"{shots}/{lang}-{w}.png")
            br.close()
    finally:
        srv.terminate()
        srv.wait()
    print("ошибок:", bad)
    sys.exit(bool(bad))


main()

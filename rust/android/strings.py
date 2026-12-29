#!/usr/bin/env python3
"""Делает строки приложения из языковых файлов: strings.py <папка lang> <папка res> <адрес исходников>."""
import pathlib, re, sys
from xml.sax.saxutils import escape

lang, res, repo = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2]), sys.argv[3]
for f in sorted(lang.glob("*.txt")):
    if not re.fullmatch(r"[a-z]{2,3}(-[A-Za-z0-9]{2,4})?", f.stem):
        continue
    section, out = "", []
    for l in f.read_text("utf-8-sig").splitlines():
        l = l.strip()
        if l.startswith("["):
            section = l[1:-1].strip()
        elif section == "android" and "=" in l and not l.startswith("#"):
            k, v = (x.strip() for x in l.split("=", 1))
            if k == "about":
                v = v.replace("{1}", repo)
            if v:
                v = re.sub(r"\{(\d)\}", r"%\1$s", v.replace("%", "%%") if "{" in v else v)
                v = escape(v).replace("\\n", "\n").replace("\\", "\\\\").replace("\n", "\\n").replace("'", "\\'").replace('"', '\\"')
                out.append(f'    <string name="{k}">{v}</string>\n')
    a, _, b = f.stem.partition("-")
    # Язык без метки — запасной: им Android заменяет всё, чего нет в остальных.
    # Эти языки Android долго искал под прежними кодами.
    for name in [a] + {"id": ["in"], "he": ["iw"], "yi": ["ji"]}.get(a, []):
        to = res / ("values" if f.stem == "en" else f"values-b+{name}+{b}" if b else f"values-{name}")
        to.mkdir(parents=True, exist_ok=True)
        (to / "strings.xml").write_text('<?xml version="1.0" encoding="utf-8"?>\n<resources>\n' + "".join(out) + "</resources>\n", "utf-8")

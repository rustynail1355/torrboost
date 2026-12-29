"""Тексты страницы из lang/*.txt в том виде, в каком их получает app.js: то же, что `page` в crates/lang/src/file.rs."""
import pathlib


def page(lang):
    root, section = {}, ""
    for l in (pathlib.Path(__file__).resolve().parent.parent / f"lang/{lang}.txt").read_text(encoding="utf-8").splitlines():
        l = l.strip()
        if l.startswith("[") and l.endswith("]"): section = l[1:-1]
        k, eq, v = l.partition("=")
        k, v = k.strip(), v.strip().replace("\\n", "\n")
        if l.startswith("#") or not eq or not v: continue
        pair = {"modules": "m", "settings": "s", "firewall": "waf"}.get(section)
        if section == "language": root["_"] = v; continue
        if pair:
            name = k.removesuffix(".hint"); at = int(k != name); into = root.setdefault(pair, {})
        elif section == "groups" or section.split(".")[0] == "page":
            name, _, n = k.rpartition("."); at = int(n) - 1 if name and n.isdigit() else None
            if at is None: name = k
            group = "g" if section == "groups" else section.partition(".")[2]
            into = root.setdefault(group, {}) if group else root
        else: continue
        if at is None: into[name] = v; continue
        some = into.setdefault(name, [])
        some.extend([""] * (at + 1 - len(some))); some[at] = v
    return root

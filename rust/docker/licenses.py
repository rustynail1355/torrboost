#!/usr/bin/env python3
"""Лицензии чужого кода, который попал в программу, одним файлом: out/licenses/THIRD-PARTY.txt.

Запускает ./build.sh licenses внутри образа сборки. Список берём у cargo по всем нашим системам, тексты — из
самих библиотек. Библиотека без текста или с незнакомой лицензией останавливает сборку: её надо посмотреть глазами.
"""
import pathlib, re, subprocess, sys

TARGETS = sys.argv[1:]
# С чем GPL-3.0 совместима. У «A OR B» хватает одной, у «A AND B» нужны все.
GOOD = {"MIT", "MIT-0", "Apache-2.0", "ISC", "BSD-2-Clause", "BSD-3-Clause", "0BSD", "Zlib", "Unlicense", "CC0-1.0", "Unicode-3.0", "CDLA-Permissive-2.0"}
FILE = re.compile(r"(licen[sc]e|copying|notice|unlicense)", re.I)


def good(expr):
    words = re.sub(r"[A-Za-z0-9.\-]+", lambda m: m[0].lower() if m[0] in ("AND", "OR") else str(m[0] in GOOD), expr.replace("/", " OR "))
    return bool(eval(words, {"__builtins__": {}}))


def run(*cmd):
    return subprocess.run(cmd, check=True, capture_output=True, text=True).stdout


libs = {}
for target in TARGETS:
    for line in run("cargo", "tree", "--locked", "-p", "torrserver", "-e", "normal", "--target", target, "--prefix", "none", "-f", "{p}|{l}").splitlines():
        if not line.strip(): continue
        name, version = line.split("|")[0].split()[:2]
        if "(/" not in line: libs[f"{name}-{version[1:]}"] = line.split("|")[1].replace(" (*)", "").strip()
if len(libs) < 10: sys.exit(f"подозрительно мало библиотек: {len(libs)}")

root = pathlib.Path(run("rustc", "--print", "sysroot").strip()) / "share/doc/rust"
zig = pathlib.Path(run("python3", "-c", "import os, ziglang; print(os.path.dirname(ziglang.__file__))").strip())
parts = []  # (что, лицензия, [тексты])
for lib, lic in sorted(libs.items()):
    if not good(lic): sys.exit(f"{lib}: лицензия «{lic}» не из списка совместимых с GPL-3.0")
    where = next(iter(pathlib.Path("/src/.cargo-home/registry/src").glob(f"*/{lib}")), None)
    texts = [f for f in sorted(where.rglob("*")) if f.is_file() and FILE.match(f.name) and f.suffix in ("", ".txt", ".md")] if where else []
    if not texts: sys.exit(f"{lib}: нет текста лицензии")
    parts.append((lib, lic, texts))
other = [
    ("Rust standard library", "MIT OR Apache-2.0", [root / "licenses/MIT.txt", root / "licenses/Apache-2.0.txt"]),
    ("LLVM libunwind and compiler-rt (Linux, Android)", "Apache-2.0 WITH LLVM-exception", [root / "licenses/Apache-2.0.txt", root / "licenses/LLVM-exception.txt"]),
    ("GCC runtime library (Windows)", "GPL-3.0 WITH GCC-exception-3.1", [root / "licenses/GPL-3.0-or-later.txt", root / "licenses/GCC-exception-3.1.txt"]),
    ("musl libc (Linux)", "MIT", [zig / "lib/libc/musl/COPYRIGHT"]),
    ("Zig compiler runtime (Linux)", "MIT", [zig / "LICENSE"]),
    ("MinGW-w64 runtime (Windows)", "see text", [pathlib.Path("/usr/share/doc/mingw-w64-common/copyright")]),
    ("Swagger UI (api_docs page), Copyright SmartBear Software", "Apache-2.0", [root / "licenses/Apache-2.0.txt"]),
]
for name, _, texts in other:
    for f in texts:
        if not f.is_file(): sys.exit(f"{name}: нет файла {f}")

out = ["Third-party software in this program", "", "The server itself: GNU GPL 3.0, see LICENSE. Icons, DLNA descriptions and other data files come from TorrServer",
       "(https://github.com/YouROK/TorrServer, GNU GPL 3.0). The rest is listed here; numbers refer to the texts below.", ""]
seen, bodies = {}, []
for name, lic, texts in parts + other:
    nums = []
    for f in texts:
        body = f.read_text("utf-8", "replace").strip()
        if (key := " ".join(body.split())) not in seen:
            seen[key] = len(seen) + 1
            bodies.append(body)
        nums.append(seen[key])
    out.append(f"{name}: {lic} [{', '.join(map(str, nums))}]")
for i, body in enumerate(bodies, 1): out += ["", "=" * 100, f"[{i}]", "", body]
to = pathlib.Path("/src/out/licenses"); to.mkdir(parents=True, exist_ok=True)
(to / "THIRD-PARTY.txt").write_text("\n".join(out) + "\n", "utf-8")
print(f"лицензии: библиотек {len(libs)}, текстов {len(bodies)}, {(to / 'THIRD-PARTY.txt').stat().st_size} байт")

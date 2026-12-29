#!/bin/bash
# Значок рядом с часами, меню, автозапуск, запрет сна и выключение Windows — в Wine с невидимым экраном:
#   tests/tray/run.sh out/torrserver-windows-amd64.exe [menu|end|play|plain]
# Части идут рядом, каждая в своём контейнере без сети. Снимки экрана остаются в папке, которую назовёт сценарий.
# Нужны образы tslite-wine (Wine и Python) и torrserver-boost-build.
set -euo pipefail
exe=$(realpath "$1"); cd "$(dirname "$(realpath "$0")")"; out=$(mktemp -d /tmp/tray-XXXXXX); bad=0
docker build -q -t tslite-wine-x . >/dev/null
docker run --rm -u "$(id -u):$(id -g)" -v "$PWD":/s:ro -v "$out":/o torrserver-boost-build x86_64-w64-mingw32-gcc -O1 -o /o/drive.exe /s/drive.c -luser32
parts=${2:-menu end play plain}; declare -A pid
for p in $parts; do
  mkdir "$out/$p"; cp "$exe" "$out/$p/torrserver.exe"; cp "$out/drive.exe" tray.py "$out/$p/"
  timeout 280 docker run --rm --init --network none --cpus 2 -u "$(id -u):$(id -g)" -v "$out/$p":/t tslite-wine-x python3 /t/tray.py "$p" > "$out/$p.log" 2>&1 & pid[$p]=$!
done
for p in $parts; do wait "${pid[$p]}" || bad=1; echo "== $p"; cat "$out/$p.log"; rm -f "$out/$p"/*.exe; done
echo "снимки: $out"; exit $bad

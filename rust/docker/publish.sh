#!/bin/bash
# Выкладывает образы готового выпуска в реестр, чтобы их брали через docker pull:
#   docker/publish.sh <папка с файлами выпуска> <номер> <реестр, например ghcr.io/кто> [latest]
# Ничего не собирает: образы — из файлов, которые приложены к выпуску, после проверки подписи и сумм. Нужны вход в реестр
# (docker login), buildx, OpenSSL 3 и xxd. На GitHub запускается сам, когда опубликован выпуск: .github/workflows/docker.yml.
# Метки: 3.3.0 — под оба процессора, 3.3.0-amd64 и 3.3.0-arm64, 3.3.0-source — исходники; с latest ещё 3.3 и latest.
set -euo pipefail
D=$(realpath "$1") N=$2 TO=$3 LAST=${4:-}
KEYS=$(dirname "$(realpath "$0")")/../update-keys.txt
SOURCE=$(sed -n 's/^repository = "\(.*\)"/\1/p' "$(dirname "$(realpath "$0")")/../Cargo.toml")
die() { echo "$*" >&2; exit 1; }
[[ $N =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "номер выпуска: «$N»"
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT

# Строк подписи может быть несколько, по одной на ключ: годится любая с любым нашим ключом, как у кнопки обновления.
signed=
for key in $(sed 's/#.*//' "$KEYS"); do
  (printf 302a300506032b6570032100; echo "$key") | xxd -r -p | openssl pkey -pubin -inform DER -out "$W/pub"
  for sig in $(cat "$D/SHA256SUMS.sig"); do
    echo "$sig" | xxd -r -p > "$W/sig"
    ! openssl pkeyutl -verify -pubin -inkey "$W/pub" -rawin -in "$D/SHA256SUMS" -sigfile "$W/sig" >/dev/null 2>&1 || signed=1
  done
done
[ -n "$signed" ] || die "SHA256SUMS подписан не нашим ключом"
(cd "$D" && sha256sum --quiet --strict -c SHA256SUMS) || die "файлы не те, что в SHA256SUMS"
listed() { awk '{ sub(/^\*/, "", $2); print $2 }' "$D/SHA256SUMS" | grep -Fxq "$1"; }

# Имена файлов: новое и прежнее, как в кнопке обновления.
file() { local n; for n in torrboost torrserver-boost; do n=$n$1-$N-$2; if listed "$n"; then echo "$D/$n"; return; fi; done; die "в выпуске нет файла …$1-$N-$2"; }

# Исходники лежат рядом с программами, в том же месте: этого требует GPL 2, под которой BusyBox. Выкладываем их первыми.
mkdir "$W/src"; cp "$(file "" source.tar.gz)" "$W/src/"
for f in ffmpeg- x264- busybox- zlib_ rust-libraries; do
  ls "$D/$f"* >/dev/null 2>&1 || die "в выпуске нет исходников $f"
  for g in "$D/$f"*; do listed "${g##*/}" || die "${g##*/} нет в SHA256SUMS"; cp "$g" "$W/src/"; done
done

for kind in "" -mini; do
  repo=$TO/torrboost$kind; made=()
  printf 'FROM scratch\nLABEL org.opencontainers.image.title="TorrBoost: source code" org.opencontainers.image.version="%s" org.opencontainers.image.source="%s"\nCOPY . /\nCMD ["/"]\n' "$N" "$SOURCE" > "$W/Dockerfile"
  docker build -q --provenance=false -t "$repo:$N-source" -f "$W/Dockerfile" "$W/src" >/dev/null
  docker push -q "$repo:$N-source"
  for arch in amd64 arm64; do
    got=$(docker load -q < "$(file "$kind" "docker-$arch.tar.gz")" | sed -n 's/^Loaded image: //p')
    [ "$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.version"}} {{.Architecture}}' "$got")" = "$N $arch" ] || die "образ $got не для $N $arch"
    docker tag "$got" "$repo:$N-$arch"; docker push -q "$repo:$N-$arch"; made+=("$repo:$N-$arch")
  done
  tags=(-t "$repo:$N"); [ "$LAST" != latest ] || tags+=(-t "$repo:${N%.*}" -t "$repo:latest")
  docker buildx imagetools create "${tags[@]}" "${made[@]}"
  echo "$repo: ${tags[*]}"
done

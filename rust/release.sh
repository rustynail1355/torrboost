#!/bin/bash
# Готовит выпуск в out/release/ и никуда его не отправляет.
#   ./release.sh            всё; нужны чистая копия, метка v<номер> и адрес repository в Cargo.toml
#   ./release.sh --try      проба без метки: номер будет с -dev, чужие исходники не скачиваются
#   ./release.sh sources    только исходники чужих программ
# Программы, оба образа и приложение для Android берутся готовые, сборку не с этого коммита сценарий не примет:
# сначала ./build.sh, ./build.sh docker, ./build.sh mini и ./build.sh apk. TorrBoost Mini выходит образом и приложением для Android.
set -euo pipefail
cd "$(dirname "$(realpath "$0")")"
OUT=out/release
die() { echo "$*" >&2; exit 1; }

# GPL и LGPL требуют отдать исходники вместе с программами, одних ссылок на чужие сайты мало.
sources() {
  mkdir -p "$OUT/sources"
  docker run --rm --init -v "$PWD/$OUT/sources":/s -w /s torrserver-boost-build bash -euc '
    get() { [ -f "$1" ] || curl -sSfL --retry 5 -m 600 -o "$1" "$3"; echo "$2  $1" | sha256sum -c; }
    get ffmpeg-8.1.3.tar.xz 7138d28c96d9d3e3af4ee3d8cad72741f8ffb40da90c1112235dea3ecd3178a3 https://ffmpeg.org/releases/ffmpeg-8.1.3.tar.xz
    get x264-31e19f9.tar.gz 41606cb8e788a7f8c4514290646d4ba5c7bc68d9e1ccd1a73f446a90546913eb https://snapshot.debian.org/archive/debian/20240801T000000Z/pool/main/x/x264/x264_0.164.3108%2Bgit31e19f9.orig.tar.gz
    get busybox-1.37.0.tar.bz2 3311dff32e746499f4df0d5df04d7eb396382d7e108bb9250e7b519b837043a4 https://busybox.net/downloads/busybox-1.37.0.tar.bz2
    sed -i "s/^Types: deb$/Types: deb deb-src/" /etc/apt/sources.list.d/debian.sources; apt-get update -qq
    rm -f zlib_*; apt-get source -qq --download-only zlib; rm -f zlib_*.dsc zlib_*.debian.tar.* zlib_*.asc
    chown -R '"$(id -u):$(id -g)"' /s'
  # Та ли это zlib, что внутри программ: Debian мог её обновить.
  local z; z=$(grep -aoE 'inflate 1\.[0-9.]+' out/ffmpeg/ffmpeg-linux-amd64 | head -1 | cut -d' ' -f2)
  # Номер берём изнутри архива: в имени у Debian бывает и прежний, «1.3.dfsg+really1.3.1».
  [ -n "$z" ] && tar tf "$OUT"/sources/zlib_*.orig.tar.* "zlib-$z/zlib.h" >/dev/null 2>&1 || die "в ffmpeg zlib $z, а скачалась другая: $(ls "$OUT/sources" | grep zlib)"
}
if [ "${1:-}" = sources ]; then sources; exit; fi

try=; [ "${1:-}" != --try ] || try=1
num=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
repo=$(sed -n 's/^repository = "\(.*\)"/\1/p' Cargo.toml)
commit=$(git rev-parse HEAD)
[ -z "$(git status --porcelain)" ] || die "в копии есть незакоммиченное"
if [ -z "$try" ]; then
  [ "$(git describe --exact-match --tags 2>/dev/null)" = "v$num" ] || die "нет метки v$num на этом коммите; для пробы — ./release.sh --try"
  [ -n "$repo" ] || die "в Cargo.toml не вписан repository: по программе не найти исходники"
  ! grep -rn -- "$num-dev" docker/image || die "в описании образа осталась рабочая метка"
else num="$num-dev+${commit:0:8}"; fi
short=${num%%+*}
# Закрытый ключ подписи — вне копии кода, как у приложения для Android. Открытый вшит в программу.
key=${UPDATE_KEY:-$HOME/.config/torrserver-boost-update/key.pem}
public=$(openssl pkey -in "$key" -pubout -outform DER 2>/dev/null | tail -c 32 | od -An -v -tx1 | tr -d ' \n') || true
keys=$(sed 's/#.*//' update-keys.txt | xargs)
[ "$key" = - ] || [ -n "$public" ] || die "нет ключа подписи выпуска: $key"
[ "$key" = - ] || grep -qx "$public" update-keys.txt || die "ключ $key не из update-keys.txt: серверы такую подпись не примут"
for f in linux-amd64 linux-arm64 linux-armv7 windows-amd64.exe android-arm64; do
  [ -f "out/torrserver-$f" ] || die "нет out/torrserver-$f: сначала ./build.sh"
  # Номер вшит в программу. Чистый номер есть и в рабочей сборке, поэтому ищем и «-dev».
  grep -aqF "$num" "out/torrserver-$f" || die "out/torrserver-$f собрана не из $num"
  # Сборка для проверок ходит за новой версией на поддельный сервер.
  grep -aqF "$repo/releases" "out/torrserver-$f" && grep -aqF "$keys" "out/torrserver-$f" || die "out/torrserver-$f собрана для проверок: в ней другой адрес выпусков или ключ"
  [ -n "$try" ] || ! grep -aqF "$num-dev" "out/torrserver-$f" || die "out/torrserver-$f — рабочая сборка, соберите заново с метки"
done
for img in torrserver-boost torrserver-boost-mini; do for arch in amd64 arm64; do
  got=$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.version"}} {{index .Config.Labels "org.opencontainers.image.revision"}}' "$img:$short-$arch" 2>/dev/null || true)
  [ "$got" = "$num $commit" ] || die "образ $img:$short-$arch собран не с этого коммита («$got»): ./build.sh docker, ./build.sh mini"
done; done
# Номер и коммит build.sh кладёт в само приложение.
apk=out/torrserver-boost-mini-android.apk
[ -f "$apk" ] || die "нет $apk: ./build.sh apk"
got=$(python3 -c 'import sys, zipfile; print(zipfile.ZipFile(sys.argv[1]).read("assets/SOURCE.txt").decode())' "$apk")
[[ $got = "TorrBoost $num, commit $commit."* ]] || die "$apk собран не с этого коммита («$got»): ./build.sh apk"

# Прошлый выпуск убираем только теперь; скачанные исходники остаются, их сверит sources.
mkdir -p "$OUT/sources"; find "$OUT" -mindepth 1 -maxdepth 1 ! -name sources -exec rm -rf {} +
./build.sh licenses
echo "TorrBoost $num, commit $commit. Source code: ${repo:-not published yet}" > out/licenses/SOURCE.txt
for f in linux-amd64 linux-arm64 linux-armv7 windows-amd64 android-arm64; do
  name=torrserver-boost-$short-$f; dir=$OUT/$name; ext=; [[ $f != windows* ]] || ext=.exe
  mkdir "$dir"
  cp "out/torrserver-$f$ext" "$dir/torrserver$ext"
  cp ../LICENSE out/licenses/THIRD-PARTY.txt out/licenses/SOURCE.txt torrserver.conf.example torrserver.conf.ru.example "$dir/"
  [[ $f != linux* ]] || cp -p linux/install.sh "$dir/"
  # Инструкция и указатель для ИИ-помощника, которому дали эту папку.
  cp docs/manual.md docs/manual.ru.md "$dir/"; cp docs/llms.txt "$dir/AGENTS.md"
  # Рядом с программой папки rust нет: образец настроек лежит тут же, остальное — в репозитории.
  for r in README.md README.ru.md; do
    sed -e 's#\[rust/\(torrserver\.conf\.[a-z.]*example\)\](rust/#[\1](#' -e "s#](rust/#](${repo:-https://example.invalid}/blob/v${num%%-*}/rust/#g" "../$r" > "$dir/$r"
  done
  if [ -n "$ext" ]; then python3 -c 'import shutil, sys; shutil.make_archive(sys.argv[1], "zip", sys.argv[2], sys.argv[3])' "$dir" "$OUT" "$name"
  else tar -C "$OUT" --owner=0 --group=0 -czf "$dir.tar.gz" "$name"; fi
  rm -rf "$dir"
done
for img in torrserver-boost torrserver-boost-mini; do for arch in amd64 arm64; do docker save "$img:$short-$arch" | gzip > "$OUT/$img-$short-docker-$arch.tar.gz"; done; done
cp "$apk" "$OUT/torrserver-boost-mini-$short-android.apk"
# Отдельным файлом — для установки одной командой.
cp linux/install.sh "$OUT/"
# Исходники сервера без замороженного форка на Go и порядков стенда. VERSION заменяет git: из архива собирается та же версия.
git -C .. archive --prefix="torrserver-boost-$short/" --add-virtual-file="torrserver-boost-$short/rust/VERSION:$num $commit" \
  -o "$PWD/$OUT/torrserver-boost-$short-source.tar.gz" HEAD -- LICENSE AGENTS.md README.md README.ru.md .gitignore .github rust ':!rust/STAND.md'
# Библиотеки Rust, вшитые в программу: crates.io может быть недоступен.
docker run --rm --init -u "$(id -u):$(id -g)" -e HOME=/tmp -e CARGO_HOME=/src/.cargo-home -v "$PWD":/src -w /src torrserver-boost-build \
  sh -c 'rm -rf out/vendor && cargo vendor -q --locked --versioned-dirs out/vendor >/dev/null && tar -C out --owner=0 --group=0 -czf out/release/sources/rust-libraries.tar.gz vendor && rm -rf out/vendor'
[ -n "$try" ] || sources
# На странице выпуска папок нет, поэтому и в списке имена без папки.
(cd "$OUT" && { sums() { find . -maxdepth 1 -type f ! -name SHA256SUMS -printf '%f\n' | sort | xargs -d '\n' sha256sum; }; sums; cd sources && sums; } > SHA256SUMS)
# Подпись списка сумм: по ней сервер узнаёт наш выпуск, прежде чем обновить себя.
if [ "$key" = - ]; then
  echo "SHA256SUMS не подписан: подпишите запасным ключом, docs/update.md"
else
  openssl pkeyutl -sign -rawin -inkey "$key" -in "$OUT/SHA256SUMS" | od -An -v -tx1 | tr -d ' \n' > "$OUT/SHA256SUMS.sig"
  [ "$(wc -c < "$OUT/SHA256SUMS.sig")" = 128 ] || die "подпись не вышла"
  echo >> "$OUT/SHA256SUMS.sig"
fi
du -h "$OUT"/*.* "$OUT"/sources/* | sort -k2

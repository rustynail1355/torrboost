#!/bin/bash
# Всё одной командой, инструменты живут в Docker:
#   ./build.sh            проверки, тесты и программы под все системы -> out/
#   ./build.sh check      оформление, clippy, граница платформенного слоя
#   ./build.sh test       тесты в Linux x86-64, Linux ARM64 и Windows (Wine)
#   ./build.sh docker     образ сервера torrserver-boost под amd64 и arm64, только в этот Docker
#   ./build.sh mini       образ torrserver-boost-mini: сервер, веб-страница и пароль, без остальных модулей и ffmpeg
#   ./build.sh ffprobe    ffprobe для этого образа -> out/ffprobe/; docker собирает его сам, если нужно
#   ./build.sh ffmpeg     то же для ffmpeg -> out/ffmpeg/
#   ./build.sh licenses   лицензии чужих библиотек -> out/licenses/; docker делает это сам
#   ./build.sh apk        приложение TorrBoost Mini для Android и телевизоров -> out/torrserver-boost-mini-android.apk
#   ./build.sh apk-full   то же с полной версией -> out/torrserver-boost-android.apk
#   ./build.sh apk-key    ключ подписи для них, один раз; лежит вне копии кода, потеряете — обновлять приложение не выйдет
#   ./build.sh linux-amd64|linux-arm64|linux-armv7|windows-amd64|android-arm64
set -euo pipefail
cd "$(dirname "$(realpath "$0")")"
IMAGE=torrserver-boost-build
NAMES="linux-amd64 linux-arm64 linux-armv7 windows-amd64 android-arm64"

if [ "${1:-}" != --inside ]; then
  # Образ сборки помнит, из какого Dockerfile собран: после правки собирается заново, прежний удаляется.
  sum=$(sha256sum docker/Dockerfile | cut -c1-16)
  was=$(docker image inspect -f '{{.Id}} {{index .Config.Labels "dockerfile"}}' $IMAGE 2>/dev/null || true)
  if [ "${was#* }" != "$sum" ]; then
    docker build -q --label "dockerfile=$sum" -t $IMAGE docker
    # Только если прежний остался без имени и никем не занят.
    [ "$(docker image inspect -f '{{len .RepoTags}}' "${was% *}" 2>/dev/null)" != 0 ] || docker rmi "${was% *}" >/dev/null 2>&1 || true
  fi
  # На стенде полную сборку не начинаем, если места мало; на других машинах этого сценария нет.
  if [ "${1:-all}" = all ] && [ -f ~/tslite/clean.py ]; then python3 ~/tslite/clean.py --need 8; fi
  mkdir -p .cargo-home
  num=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
  # В архиве исходников git нет: номер и коммит положил туда release.sh.
  if [ -f VERSION ]; then read -r num commit < VERSION || [ -n "$commit" ]
  else
    commit=$(git rev-parse HEAD)
    # Чистый номер получает только сборка из метки v<номер>.
    [ "$(git describe --exact-match --tags 2>/dev/null)" = "v$num" ] || num="$num-dev+${commit:0:8}"
  fi
  # Тестам нужен IPv6 внутри контейнера; где его нет в самой системе, они его пропускают.
  six=; [ ! -d /proc/sys/net/ipv6 ] || six="--sysctl net.ipv6.conf.lo.disable_ipv6=0"
  # Без UTF-8 Wine не создаёт файлов с русскими именами.
  inside() { docker run --rm --init $six -e LC_ALL=C.UTF-8 --cpus "${CPUS:-6}" -u "$(id -u):$(id -g)" -e HOME=/tmp/home -e WINEDEBUG=-all -e CARGO_INCREMENTAL=0 -e CARGO_PROFILE_DEV_DEBUG=0 \
    -e CARGO_HOME=/src/.cargo-home -e TS_VERSION="$num" -e TS_UPDATE_SITE -e TS_UPDATE_KEYS -v "$PWD":/src -w /src $IMAGE ./build.sh --inside "$@"; }
  # ffprobe и ffmpeg собираются минут по десять, поэтому готовые лежат в общем кэше, папка названа по рецепту: после
  # правки рецепта или образа сборки программа собирается заново, а соседние копии кода берут готовую.
  tool() {
    local name=$1 keep sum img base=$IMAGE from="docker/Dockerfile docker/ffprobe/*"
    # У ffmpeg те же исходники, что у ffprobe, и ещё libx264.
    [ $name = ffprobe ] || from="docker/Dockerfile docker/ffprobe/Dockerfile docker/ffmpeg/*"
    sum=$(cat $from | sha256sum | cut -c1-16); keep=${XDG_CACHE_HOME:-$HOME/.cache}/torrserver-boost/$name-$sum
    rm -rf out/$name; mkdir -p out "${keep%/*}"
    if [ ! -d "$keep" ]; then
      # Имя основы — с нашим рецептом: общее могла бы переставить соседняя ветка.
      if [ $name = ffmpeg ]; then base=$IMAGE:src-$sum; docker build -q --build-arg BASE=$IMAGE -t $base docker/ffprobe >/dev/null; fi
      # По номеру, а не по имени: рядом может собирать другая ветка.
      img=$(docker build -q --build-arg BASE=$base -t $IMAGE:$name docker/$name)
      docker run --rm --init --network none --cpus "${CPUS:-6}" -u "$(id -u):$(id -g)" -e HOME=/tmp -v "$PWD":/src "$img" sh /src/docker/$name/build.sh amd64 arm64
      [ $name = ffprobe ] || docker rmi $base >/dev/null 2>&1 || true
      # В кэш — одним переименованием: недособранного там не бывает.
      cp -r out/$name "$keep.$$" && { mv -T "$keep.$$" "$keep" 2>/dev/null || rm -rf "$keep.$$"; }
    fi
    rm -rf out/$name; cp -r "$keep" out/$name
  }
  case ${1:-} in
    ffprobe|ffmpeg) tool "$1"; exit ;;
    apk|apk-full|apk-key)
      # Ключ один на все копии кода. Подпись другим ключом Android не примет как обновление.
      keys=$(realpath -m "${APK_KEYS:-$HOME/.config/torrserver-boost-apk}")
      # По номеру, а не по имени: рядом может собирать другая ветка.
      apk=$(docker build -q --build-arg BASE=$IMAGE docker/android)
      sign() { docker run --rm --init --network none -u "$(id -u):$(id -g)" -e HOME=/tmp -v "$PWD":/src -v "$keys":/key"$1" "$apk" "${@:2}"; }
      if [ "$1" = apk-key ]; then
        [ ! -e "$keys/apk.p12" ] && [ ! -e "$keys/password" ] || { echo "ключ уже есть: $keys" >&2; exit 1; }
        (umask 077; mkdir -p "$keys"; head -c 24 /dev/urandom | base64 | tr -d '/+=\n' > "$keys/password")
        sign "" keytool -genkeypair -keystore /key/apk.p12 -storetype PKCS12 -storepass:file /key/password -alias apk -keyalg RSA -keysize 4096 -validity 18250 -dname "CN=TorrBoost"
        chmod 600 "$keys/apk.p12"
        echo "ключ и пароль к нему: $keys. Сделайте копию обоих файлов"; exit
      fi
      [ -f "$keys/apk.p12" ] || { echo "нет ключа подписи: ./build.sh apk-key" >&2; exit 1; }
      kind=mini pre=mini-; [ "$1" = apk ] || { kind=full; pre=; }
      IMAGE=$apk inside ${pre}android-armv7 ${pre}android-arm64
      IMAGE=$apk inside licenses android-armv7 android-arm64; cp ../LICENSE out/licenses/
      repo=$(sed -n 's/^repository = "\(.*\)"/\1/p' Cargo.toml)
      echo "TorrBoost $num, commit $commit. Source code: ${repo:-not published yet}" > out/licenses/SOURCE.txt
      sign ":ro" /src/android/build.sh $kind "$num" "${repo:-not published yet}"; exit ;;
    docker|mini) ;;
    *) inside "${@:-all}"; exit ;;
  esac
  # Mini — те же исходники и тот же Dockerfile, другой набор признаков и другая его часть.
  name=torrserver-boost title="TorrBoost" stage=full progs="linux-amd64 linux-arm64"
  if [ "$1" = mini ]; then name=torrserver-boost-mini title="TorrBoost Mini" stage=mini progs="mini-linux-amd64 mini-linux-arm64"; mkdir -p out; docker/image/mini-conf.sh > out/torrserver-mini.conf; docker/image/mini-conf.sh ru > out/torrserver-mini.ru.conf; fi
  inside $progs
  inside licenses; cp ../LICENSE out/licenses/
  # Адрес исходников должен быть и в самом образе: из реестра его берут без страницы выпуска.
  repo=$(sed -n 's/^repository = "\(.*\)"/\1/p' Cargo.toml)
  echo "$title $num, commit $commit. Source code: ${repo:-not published yet}" > out/licenses/SOURCE.txt
  # Для Mini из ffmpeg нужен только текст GPL 2: под ней BusyBox.
  [ $stage = mini ] || tool ffprobe
  tool ffmpeg
  own=$(docker version -f '{{.Server.Arch}}')
  for arch in amd64 arm64; do
    # Метка без процессора — для своего: её и пишут в compose.yml.
    tags="-t $name:${num%%+*}-$arch"; [ $arch != "$own" ] || tags="$tags -t $name:${num%%+*}"
    docker build -q --load --target $stage --platform linux/$arch --build-arg "VERSION=$num" --build-arg "COMMIT=$commit" --build-arg "REPO=$repo" $tags -f docker/image/Dockerfile . >/dev/null
    size=$(docker image inspect -f '{{.Size}}' "$name:${num%%+*}-$arch")
    echo "$name:${num%%+*}-$arch: $num, $size байт"
  done
  exit
fi
shift; mkdir -p $HOME

target() {
  case $1 in
    linux-amd64) echo x86_64-unknown-linux-musl ;;
    linux-arm64) echo aarch64-unknown-linux-musl ;;
    linux-armv7) echo armv7-unknown-linux-musleabihf ;;
    windows-amd64) echo x86_64-pc-windows-gnu ;;
    android-arm64) echo aarch64-linux-android ;;
    android-armv7) echo armv7-linux-androideabi ;; # есть только в образе docker/android
    *) echo "не знаю системы $1, есть: $NAMES" >&2; return 1 ;;
  esac
}
NDK=/opt/android-ndk-r27c
BIN=$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin
export ANDROID_NDK=$NDK ANDROID_NDK_ROOT=$NDK
export CC_aarch64_linux_android=$BIN/aarch64-linux-android24-clang AR_aarch64_linux_android=$BIN/llvm-ar
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$BIN/aarch64-linux-android24-clang
# Android с большими страницами памяти программу с обычным выравниванием не запустит.
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384"
export CC_armv7_linux_androideabi=$BIN/armv7a-linux-androideabi24-clang AR_armv7_linux_androideabi=$BIN/llvm-ar
export CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER=$BIN/armv7a-linux-androideabi24-clang
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUNNER=qemu-aarch64-static
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=wine

# Под Android случайные числа для шифрования берём только у системы. Иначе aws-lc добавляет дрожание часов процессора, а если
# часы показались ей слишком ровными, роняет весь сервер при первом запросе по https: так было в эмуляторе.
# Код на C под Linux собирает Zig: у всех Linux одинаково и без зависимости от версии системы.
cargo_for() { local t=$1 c=$2; shift 2; case $t in *linux-musl*) cargo zigbuild --target "$t" "$@" ;; *android*) AWS_LC_SYS_NO_JITTER_ENTROPY=1 cargo "$c" --target "$t" "$@" ;; *) cargo "$c" --target "$t" "$@" ;; esac; }

build() {
  local t ext="" set=""; [[ $1 != mini-* ]] || set="--no-default-features --features mini"
  t=$(target "${1#mini-}"); [[ $1 = *windows* ]] && ext=.exe
  cargo_for "$t" build --locked --release -p torrserver $set -q
  mkdir -p out && cp "target/$t/release/torrserver$ext" "out/torrserver-$1$ext"
  echo "$1: $(stat -c %s "out/torrserver-$1$ext") байт"
}

OURS="-p ts-sys -p ts-allow -p ts-contract -p ts-conf -p ts-store -p ts-client -p ts-http -p ts-module -p ts-names -p ts-modules -p ts-feed -p ts-lan -p ts-lang -p ts-tree -p ts-mod-api-docs -p ts-mod-discovery -p ts-mod-dlna -p ts-mod-fuse -p ts-mod-https -p ts-mod-mcp -p ts-mod-mediainfo -p ts-mod-msx -p ts-mod-rutor -p ts-mod-subtitles -p ts-mod-telegram -p ts-mod-tmdb -p ts-mod-torznab -p ts-mod-transcode -p ts-mod-watch-folder -p ts-mod-webdav -p ts-engine -p torrserver"
check() {
  rustfmt --check --edition 2024 $(find crates -name '*.rs')
  cargo clippy -q --locked $OURS --all-targets -- -D warnings
  cargo clippy -q --locked -p torrserver --no-default-features --features mini -- -D warnings
  if grep -rnE 'cfg(!|_attr)?\(.*\b(unix|windows|target_[a-z]+)\b|\blibc::|std::os::' crates --include=*.rs | grep -vE '^crates/sys/'; then
    echo "код под одну систему — только в crates/sys" >&2; return 1
  fi
  # eprintln! проходит мимо файла журнала и падает, если экран закрыт. В тестах о пропуске сказать можно.
  if grep -rn 'eprintln!' crates --include=*.rs | grep -vE 'eprintln!\("пропущено|^[^:]+:[0-9]+: *//'; then
    echo "в журнал пишет только ts_sys::log!" >&2; return 1
  fi
  echo "проверки: чисто; платформенный слой: $(cat crates/sys/src/{,lan/,net/}{unix,windows}.rs | wc -l) строк из $(find crates -name '*.rs' | xargs cat | wc -l)"
}
tests() {
  echo "== Linux x86-64"; cargo test -q --locked $OURS
  echo "== Linux ARM64 (QEMU)"
  # zigbuild только собирает. Запускаем сами, каждый тест — из папки его части, как cargo test: иначе не найдёт файлов рядом.
  cargo zigbuild --tests --target aarch64-unknown-linux-musl $OURS --message-format=json 2>/dev/null | python3 -c '
import json, os, sys
for l in sys.stdin:
    m = json.loads(l)
    if m.get("executable") and m.get("profile", {}).get("test"): print(os.path.dirname(m["manifest_path"]), m["executable"], sep="\t")' | while IFS=$'\t' read -r d t; do (cd "$d" && qemu-aarch64-static "$t" -q); done
  echo "== Windows (Wine)"; cargo test -q --target x86_64-pc-windows-gnu $OURS
}

case ${1:-all} in
  all) check; tests; for n in $NAMES; do build "$n"; done ;;
  check) check ;;
  test) tests ;;
  licenses) shift; python3 docker/licenses.py $(for n in ${*:-$NAMES}; do target "$n"; done) ;;
  *) for n in "$@"; do build "$n"; done ;;
esac

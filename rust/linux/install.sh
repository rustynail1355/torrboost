#!/bin/sh
# TorrBoost on Linux without Docker: installs the program and a systemd service. Asks no questions.
#
#   sudo sh install.sh                    install the latest release or update to it
#   sudo sh install.sh --version 3.3.1    the same for the named release
#   sudo sh install.sh --local            from an unpacked archive: install the program next to this file, without internet
#   sudo sh install.sh rollback           bring back the previous program
#   sudo sh install.sh remove             remove the program and the service; settings and torrents stay
#
#   --port 8097       server port; for the first installation only, later it is changed in the settings
#   --fuse /folder    show torrents as a folder on this computer; needs the fuse3 package. Weakens the limits of the service
#   --lang en|ru      language of the messages, by default the language of the system
#
# The program is in /opt/torrserver-boost, settings and torrents in /var/lib/torrserver-boost, the service is torrserver-boost.
# The download is checked against SHA256SUMS of the release. If a new version does not start, the previous one comes back by itself.
#
# TorrBoost на Linux без Docker: ставит программу и службу systemd. Вопросов не задаёт.
#
#   sudo sh install.sh                    поставить последний выпуск или обновиться до него
#   sudo sh install.sh --version 3.3.1    то же для названного выпуска
#   sudo sh install.sh --local            из распакованного архива: поставить программу, которая лежит рядом, без интернета
#   sudo sh install.sh rollback           вернуть прежнюю программу
#   sudo sh install.sh remove             убрать программу и службу; настройки и раздачи остаются
#
#   --port 8097       порт сервера; только при первой установке, дальше он меняется в настройках
#   --fuse /папка     показать раздачи папкой на этом компьютере; нужен пакет fuse3. Ослабляет ограничения службы
#   --lang en|ru      язык сообщений, обычно как у системы
#
# Программа — /opt/torrserver-boost, настройки и раздачи — /var/lib/torrserver-boost, служба — torrserver-boost.
# Скачанное сверяется с SHA256SUMS выпуска. Новая версия не запустилась — прежняя возвращается сама.
set -eu

# Служба, её пользователь и папки носят прежнее имя программы, TorrServer Boost: у тех, кто её уже поставил, там настройки и раздачи.
NAME=torrserver-boost
APP=/opt/$NAME
DATA=/var/lib/$NAME
UNIT=/etc/systemd/system/$NAME.service
PREV=$APP/prev # что стояло до обновления: программа, служба, настройки
FUSE=$UNIT.d/fuse.conf
LOG="journalctl -u $NAME"
SITE=${BOOST_URL:-https://github.com/rustynail1355/torrboost/releases}

# >>> Тексты из lang/*.txt, раздел [install]. Правьте там, сюда их переносит LANG_FIX=1 cargo test -p ts-lang installer
LANGS='en ru'
text() { # имя строки; ответ — в $T
  case $lang/$1 in
    ru/back) T='Работает {1}. Настройки не менялись; их копия перед обновлением — {2}' ;;
    ru/badsum) T='скачанный файл не совпал с SHA256SUMS: оборвалась закачка или файл подменён' ;;
    ru/both_failed) T='новая версия не запустилась, прежняя тоже: смотрите {1}' ;;
    ru/busy_folder) T='папка {1} уже есть, и в ней что-то лежит. Перенесите это в другое место и повторите' ;;
    ru/error) T='ОШИБКА' ;;
    ru/finish_first) T='прошлая установка не закончилась: запустите её ещё раз' ;;
    ru/first_failed) T='сервер не запустился, причина выше; установка отменена. Если порт занят другой программой, повторите с --port 8097' ;;
    ru/folders) T='Настройки и раздачи: {1}, журнал: {2}' ;;
    ru/from_folder) T='Ставлю программу из папки {1}' ;;
    ru/fuse_failed) T='сервер работает, но папка {1} не подключилась: смотрите {2}' ;;
    ru/fuse_full) T='--fuse: папка {1} не пустая, нужна пустая или новая' ;;
    ru/fuse_link) T='--fuse: {1} — ссылка, нужна обычная папка' ;;
    ru/fuse_need) T='для --fuse нужен пакет fuse3' ;;
    ru/fuse_notdir) T='--fuse: {1} — не папка' ;;
    ru/fuse_path) T='--fuse: путь нужен без «..», «.» и лишних «/»' ;;
    ru/fuse_root) T='--fuse: {1} — папка в корне диска, укажите папку внутри неё' ;;
    ru/loading) T='Скачиваю {1}' ;;
    ru/local_none) T='--local: рядом с install.sh нет программы torrserver' ;;
    ru/local_version) T='--local и --version вместе не работают' ;;
    ru/manyprograms) T='в выпуске несколько программ для {1}' ;;
    ru/need_fuse) T='--fuse: нужен полный путь из латинских букв и цифр' ;;
    ru/need_lang) T='--lang: нужен один из языков: {1}' ;;
    ru/need_port) T='--port: нужно число от 1 до 65535' ;;
    ru/need_version) T='--version: нужен номер выпуска' ;;
    ru/new_failed) T='новая версия не запустилась, причина выше. Прежняя возвращена и работает' ;;
    ru/noarch) T='для процессора {1} готовой программы нет' ;;
    ru/nocurl) T='нужен curl или wget' ;;
    ru/noinside) T='в архиве нет программы' ;;
    ru/noload) T='программа не скачалась: {1}' ;;
    ru/noprev) T='прежней программы нет' ;;
    ru/noprogram) T='в выпуске нет программы для {1}' ;;
    ru/norun) T='программа не запускается на этой системе' ;;
    ru/nosums) T='список файлов выпуска не скачался: {1}' ;;
    ru/nosystemd) T='здесь нет systemd. Запустить программу можно и без службы: ./torrserver --path папка' ;;
    ru/nouser) T='пользователь {1} не создан' ;;
    ru/page) T='Страница и адрес для плеера: http://{1}:{2}' ;;
    ru/port_kept) T='Настройки уже есть, --port не действует' ;;
    ru/port_later) T='Сервер уже стоит, --port не действует: порт меняется в настройках' ;;
    ru/prev_failed) T='прежняя программа не запустилась, оставлена нынешняя: смотрите {1}' ;;
    ru/ready) T='Готово: {1}' ;;
    ru/ready_was) T='Готово: {1}, была {2}' ;;
    ru/removed) T='Программа и служба убраны. Настройки и раздачи остались в {1}, пользователь {2} тоже' ;;
    ru/root) T='нужны права root: запустите через sudo' ;;
    ru/running) T='установка уже идёт' ;;
    ru/same) T='Уже стоит: {1}' ;;
    ru/same_broken) T='эта версия уже стоит, но не работает: смотрите {1}' ;;
    ru/this_computer) T='адрес-этого-компьютера' ;;
    ru/unfinished) T='Прошлая установка не закончилась, возвращаю то, что было до неё' ;;
    ru/unknown) T='непонятно: {1}' ;;
    ru/usage.fuse) T='показать раздачи папкой на этом компьютере; нужен пакет fuse3' ;;
    ru/usage.install) T='поставить или обновить' ;;
    ru/usage.lang) T='язык этих сообщений: {1}' ;;
    ru/usage.local) T='поставить программу из этой папки, без интернета' ;;
    ru/usage.port) T='порт сервера, только при первой установке' ;;
    ru/usage.remove) T='убрать; настройки и раздачи остаются' ;;
    ru/usage.rollback) T='вернуть прежнюю программу' ;;
    ru/wrong) T='это не TorrBoost: {1}' ;;
    */back) T='Running {1}. Settings were not changed; their copy from before the update is {2}' ;;
    */badsum) T='the downloaded file does not match SHA256SUMS: the download was cut off or the file was replaced' ;;
    */both_failed) T='the new version did not start, and neither did the previous one: see {1}' ;;
    */busy_folder) T='the folder {1} already exists and has something in it. Move that somewhere else and try again' ;;
    */error) T='ERROR' ;;
    */finish_first) T='the last installation was not finished: run it again' ;;
    */first_failed) T='the server did not start, the reason is above; the installation was cancelled. If the port is taken by another program, try again with --port 8097' ;;
    */folders) T='Settings and torrents: {1}, log: {2}' ;;
    */from_folder) T='Installing the program from the folder {1}' ;;
    */fuse_failed) T='the server works, but the folder {1} was not mounted: see {2}' ;;
    */fuse_full) T='--fuse: the folder {1} is not empty, an empty or new one is needed' ;;
    */fuse_link) T='--fuse: {1} is a link, an ordinary folder is needed' ;;
    */fuse_need) T='--fuse needs the fuse3 package' ;;
    */fuse_notdir) T='--fuse: {1} is not a folder' ;;
    */fuse_path) T='--fuse: the path must not contain "..", "." or extra "/"' ;;
    */fuse_root) T='--fuse: {1} is a folder in the root of the disk, choose a folder inside it' ;;
    */loading) T='Downloading {1}' ;;
    */local_none) T='--local: there is no torrserver program next to install.sh' ;;
    */local_version) T='--local and --version do not work together' ;;
    */manyprograms) T='the release has several programs for {1}' ;;
    */need_fuse) T='--fuse: a full path of Latin letters and digits is needed' ;;
    */need_lang) T='--lang: use one of these languages: {1}' ;;
    */need_port) T='--port: a number from 1 to 65535 is needed' ;;
    */need_version) T='--version: a release number is needed' ;;
    */new_failed) T='the new version did not start, the reason is above. The previous one is back and running' ;;
    */noarch) T='there is no prebuilt program for the {1} processor' ;;
    */nocurl) T='curl or wget is needed' ;;
    */noinside) T='there is no program in the archive' ;;
    */noload) T='the program could not be downloaded: {1}' ;;
    */noprev) T='there is no previous program' ;;
    */noprogram) T='the release has no program for {1}' ;;
    */norun) T='the program does not run on this system' ;;
    */nosums) T='the list of release files could not be downloaded: {1}' ;;
    */nosystemd) T='there is no systemd here. The program can run without a service too: ./torrserver --path folder' ;;
    */nouser) T='the user {1} was not created' ;;
    */page) T='Web page and address for the player: http://{1}:{2}' ;;
    */port_kept) T='Settings already exist, --port has no effect' ;;
    */port_later) T='The server is already installed, --port has no effect: change the port in the settings' ;;
    */prev_failed) T='the previous program did not start, the current one is kept: see {1}' ;;
    */ready) T='Done: {1}' ;;
    */ready_was) T='Done: {1}, previously {2}' ;;
    */removed) T='The program and the service are removed. Settings and torrents are still in {1}, and the user {2} is kept too' ;;
    */root) T='root privileges are required: run it with sudo' ;;
    */running) T='an installation is already running' ;;
    */same) T='Already installed: {1}' ;;
    */same_broken) T='this version is already installed but does not work: see {1}' ;;
    */this_computer) T='address-of-this-computer' ;;
    */unfinished) T='The last installation was not finished, bringing back what was there before it' ;;
    */unknown) T='unknown option: {1}' ;;
    */usage.fuse) T='show torrents as a folder on this computer; needs the fuse3 package' ;;
    */usage.install) T='install or update' ;;
    */usage.lang) T='language of these messages: {1}' ;;
    */usage.local) T='install the program from this folder, without internet' ;;
    */usage.port) T='server port, for the first installation only' ;;
    */usage.remove) T='remove; settings and torrents stay' ;;
    */usage.rollback) T='bring back the previous program' ;;
    */wrong) T='this is not TorrBoost: {1}' ;;
    *) T=$1 ;;
  esac
}
# <<<

# Фраза на языке человека — в $T: имя строки, потом значения на места {1}, {2}.
fill() {
  local n=1
  text "$1"; shift
  while [ $# -gt 0 ]; do
    case $T in *"{$n}"*) T=${T%%"{$n}"*}$1${T#*"{$n}"} ;; esac
    n=$((n + 1)); shift
  done
}
say() { fill "$@"; printf '%s\n' "$T"; }
die() {
  local why
  fill "$@"; why=$T; text error
  printf '%s: %s\n' "$T" "$why" >&2; exit 1
}

# Язык: --lang, иначе как у системы (ru_RU.UTF-8), незнакомый — английский. Ключ ищем до разбора остальных: на нём же и ошибки.
pick_lang() {
  local want='' next='' a
  lang=en
  for a in "$@"; do
    [ -z "$next" ] || case " $LANGS " in *" $a "*) want=$a ;; esac
    next=''; [ "$a" != --lang ] || next=1
  done
  want=${want:-${LC_ALL:-${LC_MESSAGES:-${LANG:-}}}}
  want=${want%%[.@]*}
  case $want in *_*) want=${want%%_*}-${want#*_} ;; esac
  for a in $LANGS; do
    case $want in "$a") lang=$a; return ;; "$a"-*) lang=$a ;; esac
  done
}

# Всё ниже — в функциях, а вызов в последней строке: оборванная закачка самого сценария ничего не выполнит.

usage() {
  local me='sudo sh install.sh'
  fill usage.install; printf '%s\n    %s\n' "$me [--version 3.3.1]" "$T"
  fill usage.local; printf '%s\n    %s\n' "$me --local" "$T"
  fill usage.rollback; printf '%s\n    %s\n' "$me rollback" "$T"
  fill usage.remove; printf '%s\n    %s\n\n' "$me remove" "$T"
  fill usage.port; printf '  --port 8097            %s\n' "$T"
  fill usage.fuse; printf '  --fuse /srv/torrents   %s\n' "$T"
  fill usage.lang "$LANGS"; printf '  --lang ru              %s\n' "$T"
}

arch() {
  case $(uname -m) in
    x86_64 | amd64) echo amd64 ;;
    aarch64 | arm64) echo arm64 ;;
    armv7* | armv8l) echo armv7 ;;
    *) die noarch "$(uname -m)" ;;
  esac
}

get() { # адрес, файл
  local only=''
  case $1 in https:*) only='--proto =https' ;; esac
  # shellcheck disable=SC2086
  if command -v curl >/dev/null; then curl $only -fsSL --retry 3 --connect-timeout 20 -o "$2" "$1"
  elif command -v wget >/dev/null; then wget -q -T 30 -O "$2" "$1"
  else die nocurl; fi
}

# Кладёт проверенную программу в $tmp/new, образец настроек — в $tmp/conf.
fetch() {
  local from sums file want cpu
  if [ -n "$here" ]; then
    say from_folder "$here"
    cp "$here/torrserver" "$tmp/new"
    cp "$here/torrserver.conf.$lang.example" "$tmp/conf" 2>/dev/null || cp "$here/torrserver.conf.example" "$tmp/conf" 2>/dev/null || true
    return
  fi
  cpu=$(arch) || exit 1
  if [ -n "$version" ]; then from=$SITE/download/v$version; else from=$SITE/latest/download; fi
  get "$from/SHA256SUMS" "$tmp/sums" || die nosums "$from/SHA256SUMS"
  # Имена файлов: новое и прежнее, до смены имени программы. Есть оба — берём новое.
  for file in torrboost torrserver-boost; do
    sums=$(grep -E "^[0-9a-f]{64} [ *]$file-[0-9][0-9A-Za-z.-]*-linux-$cpu\.tar\.gz\$" "$tmp/sums") && break
  done
  [ -n "$sums" ] || die noprogram "linux-$cpu"
  [ "$(echo "$sums" | wc -l)" = 1 ] || die manyprograms "linux-$cpu"
  want=${sums%% *}; file=${sums##*[ *]}
  say loading "$file"
  get "$from/$file" "$tmp/a.tar.gz" || die noload "$from/$file"
  [ "$(sha256sum < "$tmp/a.tar.gz" | cut -d' ' -f1)" = "$want" ] || die badsum
  tar -xzOf "$tmp/a.tar.gz" "${file%.tar.gz}/torrserver" > "$tmp/new" || die noinside
  # Образец на языке человека; его нет — английский, он без метки. До 3.3.1 без метки лежал русский, и он был один.
  tar -xzOf "$tmp/a.tar.gz" "${file%.tar.gz}/torrserver.conf.$lang.example" > "$tmp/conf" 2>/dev/null ||
    tar -xzOf "$tmp/a.tar.gz" "${file%.tar.gz}/torrserver.conf.example" > "$tmp/conf" 2>/dev/null || rm -f "$tmp/conf"
}

# Пояснения внутри — сразу на двух языках: по этому файлу сценарий узнаёт, менялась ли служба.
unit() {
  cat <<X
# Made by install.sh, overwritten by updates. Your own changes: systemctl edit $NAME
# Создан install.sh, при обновлении перезаписывается. Свои правки — systemctl edit $NAME
[Unit]
Description=TorrBoost
Wants=network-online.target
After=network-online.target
# The disk or the network may appear late: keep trying. / Диск или сеть могут появиться не сразу: пробуем, сколько понадобится.
StartLimitIntervalSec=0

[Service]
User=$NAME
Group=$NAME
ExecStart=$APP/torrserver --path $DATA
StateDirectory=$NAME
StateDirectoryMode=0700
UMask=0077
Restart=on-failure
RestartSec=5
TimeoutStopSec=30
LimitNOFILE=65536
# Ports below 1024 are allowed, no other special rights. / Порты меньше 1024 разрешены, остальных особых прав нет.
AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
NoNewPrivileges=yes
# System folders are read-only, /home and /root are hidden. The cache and the folder with .torrent files can be in any
# other folder that belongs to the user $NAME.
# Системные папки — только чтение, /home и /root не видны. Кэш и папка с .torrent могут лежать в любой другой
# папке, если отдать её пользователю $NAME.
ProtectSystem=full
ProtectHome=yes
PrivateTmp=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictSUIDSGID=yes
RestrictRealtime=yes
RestrictNamespaces=yes
LockPersonality=yes
# The only device is the video card, for transcoding. / Из устройств — только видеокарта, для перекодирования.
DevicePolicy=closed
DeviceAllow=char-drm rw
DeviceAllow=char-nvidia* rw

[Install]
WantedBy=multi-user.target
X
}

# Папку подключает помощник fusermount с правами root, и видна она должна быть всей системе. Каждое из этих
# ограничений мешает либо одному, либо другому.
fuse_unit() {
  cat <<X
# Made by install.sh --fuse / Создан install.sh --fuse
[Service]
ExecStart=
ExecStart=$APP/torrserver --path $DATA --fusepath $fuse
CapabilityBoundingSet=~
NoNewPrivileges=no
ProtectSystem=no
ProtectHome=no
PrivateTmp=no
ProtectKernelTunables=no
ProtectKernelModules=no
ProtectControlGroups=no
RestrictSUIDSGID=no
RestrictRealtime=no
RestrictNamespaces=no
LockPersonality=no
DeviceAllow=/dev/fuse rw
X
}

# Работает ли служба: пять секунд подряд один и тот же процесс. Порт не спрашиваем: его могли сменить или закрыть.
alive() {
  local was='' now same=0 n=0
  while [ $n -lt 25 ]; do
    now=$(systemctl show -p MainPID --value $NAME)
    if [ "$now" != 0 ] && [ "$now" = "$was" ] && systemctl is-active -q $NAME; then same=$((same + 1)); else same=0; fi
    [ $same -lt 5 ] || return 0
    was=$now; n=$((n + 1)); sleep 1
  done
  return 1
}

port_now() {
  local p
  p=$(sed -n '/^\[server\]/,/^\[[^s]/s/^port *= *\([0-9][0-9]*\).*/\1/p' "$DATA/torrserver.conf" 2>/dev/null | head -1)
  echo "${p:-8090}"
}

# Папка настроек принадлежит службе, и вместо файла там может оказаться ссылка куда угодно. Поэтому root в ней
# ничего не читает и не пишет: всё делается от имени службы. Программу для вопроса о версии root тоже не запускает.
as_service() { runuser -u $NAME -- "$@"; }
version_of() { runuser -u nobody -- "$1" --version 2>/dev/null </dev/null; }

# Новая версия вправе переписать настройки по-своему, и прежняя их не прочтёт: копия делается до запуска.
# Базу поиска и кэш не копируем: они большие и восстановятся сами.
keep() {
  rm -rf "$PREV.new"; mkdir -m 700 "$PREV.new"
  # shellcheck disable=SC2016
  as_service sh -c 'cd "$1" && { find . -maxdepth 1 -type f -size -51200k -print0; for d in torrents ssl; do [ ! -d $d ] || printf "./%s\0" $d; done; } | tar --null -T - -cf -' sh "$DATA" > "$PREV.new/settings.tar"
  ln "$APP/torrserver" "$PREV.new/torrserver" 2>/dev/null || cp -p "$APP/torrserver" "$PREV.new/torrserver"
  [ ! -e "$UNIT" ] || cp "$UNIT" "$PREV.new/service"
  [ ! -e "$FUSE" ] || cp "$FUSE" "$PREV.new/fuse.conf"
  rm -rf "$PREV.older"; [ ! -e "$PREV" ] || mv "$PREV" "$PREV.older"
  mv "$PREV.new" "$PREV"
}

# Прежняя копия снова становится последней: копия неудачного обновления не нужна.
older_back() {
  rm -rf "$PREV"; [ ! -e "$PREV.older" ] || mv "$PREV.older" "$PREV"
}

# Полный возврат к тому, что было до обновления.
restore() {
  if [ -e "$PREV/torrserver" ]; then
    cp -p "$PREV/torrserver" "$APP/torrserver.tmp"; mv -f "$APP/torrserver.tmp" "$APP/torrserver"
    [ ! -e "$PREV/service" ] || cp "$PREV/service" "$UNIT"
    if [ -e "$PREV/fuse.conf" ]; then cp "$PREV/fuse.conf" "$FUSE"; else rm -f "$FUSE"; fi
    as_service tar -xf - -C "$DATA" < "$PREV/settings.tar"
  fi
  older_back
  rm -f "$APP/unfinished"
  systemctl daemon-reload
}

# Отменяет начатое; что именно, говорит stage. Вызывается и при ошибке, и по Ctrl+C.
undo() {
  local was=$stage
  stage=''
  case $was in
    first) [ -z "$made" ] || as_service rm -f "$DATA/torrserver.conf"; clean ;;
    stopped) systemctl start $NAME || true ;;
    swapped) systemctl stop $NAME || true; restore; systemctl start $NAME || true ;;
  esac
}

leave() {
  local code=$?
  trap '' HUP INT TERM; set +e
  [ -z "$tmp" ] || rm -rf "$tmp"
  undo
  exit $code
}

# Чужую папку службе не отдаём: только новую или пустую, и не из корня диска.
check_fuse() {
  command -v fusermount3 >/dev/null || command -v fusermount >/dev/null || die fuse_need
  case $fuse/ in *//* | */./* | */../*) die fuse_path ;; esac
  ! grep -qs -- "--fusepath $fuse\$" "$FUSE" || return 0
  [ ! -L "$fuse" ] || die fuse_link "$fuse"
  [ -e "$fuse" ] || return 0
  [ -d "$fuse" ] || die fuse_notdir "$fuse"
  case $fuse in /*/*) ;; *) die fuse_root "$fuse" ;; esac
  [ -z "$(ls -A "$fuse")" ] && ! mountpoint -q "$fuse" || die fuse_full "$fuse"
}

install_it() {
  local first=1 was='' new ip same='' n=0
  [ -z "$fuse" ] || check_fuse
  # Папку мы потом стираем целиком, поэтому чужую не берём. Недокачанное — наше.
  [ -e "$APP/torrserver" ] || [ -e "$APP/unfinished" ] || [ -z "$(ls -A "$APP" 2>/dev/null | grep -v '^\.new\.')" ] || die busy_folder "$APP"
  mkdir -p "$APP"
  trap leave EXIT; trap 'exit 1' HUP INT TERM
  # Прошлое обновление оборвали на полпути, например выключили компьютер: сначала возвращаем то, что работало.
  if [ -e "$APP/unfinished" ]; then
    say unfinished
    systemctl stop $NAME 2>/dev/null || true
    [ -e "$PREV" ] || [ -e "$PREV.older" ] || rm -f "$APP/torrserver"
    restore
  fi
  [ ! -x "$APP/torrserver" ] || first=
  # Рядом с программой: переименовать можно только в пределах одного диска.
  rm -rf "$APP"/.new.*
  tmp=$(mktemp -d "$APP/.new.XXXXXX"); chmod 711 "$tmp"
  fetch
  chmod 755 "$tmp/new"
  new=$(version_of "$tmp/new") || die norun
  case $new in "TorrBoost "* | "TorrServer Boost "*) ;; *) die wrong "$new" ;; esac
  new="TorrBoost ${new##* }" # --version пока отвечает прежним именем

  if ! id $NAME >/dev/null 2>&1; then
    useradd --system --user-group --home-dir "$DATA" --no-create-home --shell "$(command -v nologin || echo /bin/false)" $NAME || die nouser "$NAME"
  fi
  # Видеокарта для перекодирования; таких групп может и не быть.
  for g in video render; do ! getent group $g >/dev/null || usermod -aG $g $NAME; done

  if [ -n "$first" ]; then
    [ -d "$DATA" ] || { mkdir -m 700 "$DATA"; chown $NAME:$NAME "$DATA"; }
    stage=first; : > "$APP/unfinished"
    if ! as_service test -e "$DATA/torrserver.conf"; then
      # Образец с пояснениями: сам сервер без него обходится, и править человеку было бы нечего.
      [ -s "$tmp/conf" ] || printf '[server]\n#port = 8090\n' > "$tmp/conf"
      [ -z "$port" ] || sed -i "/^\[server\]/,/^#port/s/^#port *= 8090/port = $port/" "$tmp/conf"
      made=1
      # shellcheck disable=SC2016
      as_service sh -c 'umask 077; cat > "$1"' sh "$DATA/torrserver.conf" < "$tmp/conf"
    elif [ -n "$port" ]; then say port_kept; fi
  else
    [ -z "$port" ] || say port_later
    was=$(version_of "$APP/torrserver" || true); was=${was:+TorrBoost ${was##* }}
    if cmp -s "$tmp/new" "$APP/torrserver"; then
      same=1
      if unit | cmp -s - "$UNIT" && { [ -z "$fuse" ] || fuse_unit | cmp -s - "$FUSE"; }; then
        systemctl enable -q $NAME; systemctl start $NAME || true
        alive || die same_broken "$LOG"
        say same "$new"
        return
      fi
    fi
    stage=stopped; systemctl stop $NAME 2>/dev/null || true
    keep
    stage=swapped; : > "$APP/unfinished"
  fi

  mv -f "$tmp/new" "$APP/torrserver"
  unit > "$UNIT"; chmod 644 "$UNIT"
  if [ -n "$fuse" ]; then
    # Без этой строки папку видел бы только сам сервер.
    grep -qs '^user_allow_other' /etc/fuse.conf || echo user_allow_other >> /etc/fuse.conf
    if ! grep -qs -- "--fusepath $fuse\$" "$FUSE"; then mkdir -p "$fuse"; chown -h $NAME:$NAME "$fuse"; fi
    mkdir -p "$UNIT.d"; fuse_unit > "$FUSE"; chmod 644 "$FUSE"
  fi
  systemctl daemon-reload
  systemctl enable -q $NAME
  systemctl restart $NAME || true
  if ! alive; then
    journalctl -u $NAME -n 15 --no-pager -o cat >&2 || true
    undo
    [ -z "$first" ] || die first_failed
    alive || die both_failed "$LOG"
    die new_failed
  fi
  stage=''
  rm -f "$APP/unfinished"
  if [ -n "$same" ]; then older_back; else rm -rf "$PREV.older"; fi
  if [ -n "$was" ]; then say ready_was "$new" "$was"; else say ready "$new"; fi
  ip=$(hostname -I 2>/dev/null | cut -d' ' -f1 || true)
  fill this_computer
  say page "${ip:-$T}" "$(port_now)"
  say folders "$DATA" "$LOG"
  if [ -n "$fuse" ]; then
    while ! mountpoint -q "$fuse"; do
      n=$((n + 1)); [ $n -lt 10 ] || die fuse_failed "$fuse" "$LOG"
      sleep 1
    done
  fi
}

# Меняет программу местами с прежней: повторный возврат вернёт новую. Настройки и папка FUSE остаются как есть.
swap() {
  mv -f "$APP/torrserver" "$APP/torrserver.tmp"; mv -f "$PREV/torrserver" "$APP/torrserver"; mv -f "$APP/torrserver.tmp" "$PREV/torrserver"
  if [ -e "$PREV/service" ]; then cp "$UNIT" "$PREV/service.tmp"; cp "$PREV/service" "$UNIT"; mv -f "$PREV/service.tmp" "$PREV/service"; fi
  systemctl daemon-reload
}

rollback() {
  local now
  [ ! -e "$APP/unfinished" ] || die finish_first
  [ -x "$PREV/torrserver" ] || die noprev
  trap '' HUP INT TERM
  systemctl stop $NAME || true
  swap
  systemctl restart $NAME || true
  if ! alive; then
    systemctl stop $NAME || true
    swap
    systemctl restart $NAME || true
    die prev_failed "$LOG"
  fi
  now=$(version_of "$APP/torrserver" || true)
  say back "TorrBoost ${now##* }" "$PREV/settings.tar"
}

clean() {
  systemctl disable -q --now $NAME 2>/dev/null || true
  rm -f "$UNIT" "$FUSE"; rmdir "$UNIT.d" 2>/dev/null || true
  systemctl daemon-reload
  rm -rf "${APP:?}"
}

remove() {
  clean
  say removed "$DATA" "$NAME"
}

main() {
  local what=install
  version='' port='' fuse='' here='' tmp='' stage='' made='' near=''
  pick_lang "$@"
  while [ $# -gt 0 ]; do
    case $1 in
      install | rollback | remove) what=$1 ;;
      --version) version=${2:-}; version=${version#v}; case $version in '' | *[!0-9A-Za-z.-]*) die need_version ;; esac; shift ;;
      --port) port=${2:-}; case $port in '' | 0* | *[!0-9]* | ??????*) die need_port ;; esac
        [ "$port" -le 65535 ] || die need_port; shift ;;
      --local) near=1 ;;
      --lang) case " $LANGS " in *" ${2:-} "*) ;; *) die need_lang "$LANGS" ;; esac; shift ;;
      --fuse) fuse=${2:-}; case $fuse in /*[!A-Za-z0-9._/-]* | / | '' | [!/]*) die need_fuse ;; esac; shift ;;
      -h | --help) usage; exit ;;
      *) usage >&2; die unknown "$1" ;;
    esac
    shift
  done
  [ "$(id -u)" = 0 ] || die root
  [ -d /run/systemd/system ] || die nosystemd
  # Только по ключу: иначе из общей папки вроде /tmp поставилась бы программа, которую положил кто-то другой.
  if [ -n "$near" ]; then
    [ -z "$version" ] || die local_version
    here=$(cd "$(dirname "$0")" && pwd)
    [ -f "$here/torrserver" ] || die local_none
  fi
  # Две установки сразу испортили бы друг другу копии.
  exec 9>"/run/$NAME.lock"
  ! command -v flock >/dev/null || flock -n 9 || die running
  if [ $what = install ]; then install_it; else $what; fi
}

main "$@"

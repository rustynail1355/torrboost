#!/bin/sh
# TorrServer Boost на Linux без Docker: ставит программу и службу systemd. Вопросов не задаёт.
#
#   sudo sh install.sh                    поставить последний выпуск или обновиться до него
#   sudo sh install.sh --version 3.2.0    то же для названного выпуска
#   sudo sh install.sh --local            из распакованного архива: поставить программу, которая лежит рядом, без интернета
#   sudo sh install.sh rollback           вернуть прежнюю программу
#   sudo sh install.sh remove             убрать программу и службу; настройки и раздачи остаются
#
#   --port 8097       порт сервера; только при первой установке, дальше он меняется в настройках
#   --fuse /папка     показать раздачи папкой на этом компьютере; нужен пакет fuse3. Ослабляет ограничения службы
#
# Программа — /opt/torrserver-boost, настройки и раздачи — /var/lib/torrserver-boost, служба — torrserver-boost.
# Скачанное сверяется с SHA256SUMS выпуска. Новая версия не запустилась — прежняя возвращается сама.
set -eu

NAME=torrserver-boost
APP=/opt/$NAME
DATA=/var/lib/$NAME
UNIT=/etc/systemd/system/$NAME.service
PREV=$APP/prev # что стояло до обновления: программа, служба, настройки
FUSE=$UNIT.d/fuse.conf
SITE=${BOOST_URL:-https://github.com/rustynail1355/torrserver-boost/releases}

say() { echo "$*"; }
die() { echo "ОШИБКА: $*" >&2; exit 1; }

# Всё ниже — в функциях, а вызов в последней строке: оборванная закачка самого сценария ничего не выполнит.

usage() {
  cat <<'X'
sudo sh install.sh [--version 3.2.0] [--port 8097] [--fuse /папка]   поставить или обновить
sudo sh install.sh --local                                           поставить программу из этой папки, без интернета
sudo sh install.sh rollback                                          вернуть прежнюю программу
sudo sh install.sh remove                                            убрать; настройки и раздачи остаются
X
}

arch() {
  case $(uname -m) in
    x86_64 | amd64) echo amd64 ;;
    aarch64 | arm64) echo arm64 ;;
    armv7* | armv8l) echo armv7 ;;
    *) die "для процессора $(uname -m) готовой программы нет" ;;
  esac
}

get() { # адрес, файл
  local only=''
  case $1 in https:*) only='--proto =https' ;; esac
  # shellcheck disable=SC2086
  if command -v curl >/dev/null; then curl $only -fsSL --retry 3 --connect-timeout 20 -o "$2" "$1"
  elif command -v wget >/dev/null; then wget -q -T 30 -O "$2" "$1"
  else die "нужен curl или wget"; fi
}

# Кладёт проверенную программу в $tmp/new, образец настроек — в $tmp/conf.
fetch() {
  local from sums file want
  if [ -n "$here" ]; then
    say "Ставлю программу из папки $here"
    cp "$here/torrserver" "$tmp/new"
    cp "$here/torrserver.conf.example" "$tmp/conf" 2>/dev/null || true
    return
  fi
  if [ -n "$version" ]; then from=$SITE/download/v$version; else from=$SITE/latest/download; fi
  get "$from/SHA256SUMS" "$tmp/sums" || die "список файлов выпуска не скачался: $from/SHA256SUMS"
  sums=$(grep -E "^[0-9a-f]{64} [ *]$NAME-[0-9][0-9A-Za-z.-]*-linux-$(arch)\.tar\.gz\$" "$tmp/sums") || die "в выпуске нет программы для linux-$(arch)"
  [ "$(echo "$sums" | wc -l)" = 1 ] || die "в выпуске несколько программ для linux-$(arch)"
  want=${sums%% *}; file=${sums##*[ *]}
  say "Скачиваю $file"
  get "$from/$file" "$tmp/a.tar.gz" || die "программа не скачалась: $from/$file"
  [ "$(sha256sum < "$tmp/a.tar.gz" | cut -d' ' -f1)" = "$want" ] || die "скачанный файл не совпал с SHA256SUMS: оборвалась закачка или файл подменён"
  tar -xzOf "$tmp/a.tar.gz" "${file%.tar.gz}/torrserver" > "$tmp/new" || die "в архиве нет программы"
  tar -xzOf "$tmp/a.tar.gz" "${file%.tar.gz}/torrserver.conf.example" > "$tmp/conf" 2>/dev/null || rm -f "$tmp/conf"
}

unit() {
  cat <<X
# Создан install.sh, при обновлении перезаписывается. Свои правки — systemctl edit $NAME
[Unit]
Description=TorrServer Boost
Wants=network-online.target
After=network-online.target
# Диск или сеть могут появиться не сразу: пробуем, сколько понадобится.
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
# Порты меньше 1024 разрешены, остальных особых прав нет.
AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
NoNewPrivileges=yes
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
# Из устройств — только видеокарта, для перекодирования.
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
# Создан install.sh --fuse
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
  command -v fusermount3 >/dev/null || command -v fusermount >/dev/null || die "для --fuse нужен пакет fuse3"
  case $fuse/ in *//* | */./* | */../*) die "--fuse: путь нужен без «..», «.» и лишних «/»" ;; esac
  ! grep -qs -- "--fusepath $fuse\$" "$FUSE" || return 0
  [ ! -L "$fuse" ] || die "--fuse: $fuse — ссылка, нужна обычная папка"
  [ -e "$fuse" ] || return 0
  [ -d "$fuse" ] || die "--fuse: $fuse — не папка"
  case $fuse in /*/*) ;; *) die "--fuse: $fuse — папка в корне диска, укажите папку внутри неё" ;; esac
  [ -z "$(ls -A "$fuse")" ] && ! mountpoint -q "$fuse" || die "--fuse: папка $fuse не пустая, нужна пустая или новая"
}

install_it() {
  local first=1 was='' new ip same='' n=0
  [ -z "$fuse" ] || check_fuse
  # Папку мы потом стираем целиком, поэтому чужую не берём. Недокачанное — наше.
  [ -e "$APP/torrserver" ] || [ -e "$APP/unfinished" ] || [ -z "$(ls -A "$APP" 2>/dev/null | grep -v '^\.new\.')" ] || die "папка $APP уже есть, и в ней что-то лежит. Перенесите это в другое место и повторите"
  mkdir -p "$APP"
  trap leave EXIT; trap 'exit 1' HUP INT TERM
  # Прошлое обновление оборвали на полпути, например выключили компьютер: сначала возвращаем то, что работало.
  if [ -e "$APP/unfinished" ]; then
    say "Прошлая установка не закончилась, возвращаю то, что было до неё"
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
  new=$(version_of "$tmp/new") || die "программа не запускается на этой системе"
  case $new in "TorrServer Boost "*) ;; *) die "это не TorrServer Boost: $new" ;; esac

  if ! id $NAME >/dev/null 2>&1; then
    useradd --system --user-group --home-dir "$DATA" --no-create-home --shell "$(command -v nologin || echo /bin/false)" $NAME || die "пользователь $NAME не создан"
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
    elif [ -n "$port" ]; then say "Настройки уже есть, --port не действует"; fi
  else
    [ -z "$port" ] || say "Сервер уже стоит, --port не действует: порт меняется в настройках"
    was=$(version_of "$APP/torrserver" || true)
    if cmp -s "$tmp/new" "$APP/torrserver"; then
      same=1
      if unit | cmp -s - "$UNIT" && { [ -z "$fuse" ] || fuse_unit | cmp -s - "$FUSE"; }; then
        systemctl enable -q $NAME; systemctl start $NAME || true
        alive || die "эта версия уже стоит, но не работает: смотрите journalctl -u $NAME"
        say "Уже стоит: $new"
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
    [ -z "$first" ] || die "сервер не запустился, причина выше; установка отменена. Если порт занят другой программой, повторите с --port 8097"
    alive || die "новая версия не запустилась, прежняя тоже: смотрите journalctl -u $NAME"
    die "новая версия не запустилась, причина выше. Прежняя возвращена и работает"
  fi
  stage=''
  rm -f "$APP/unfinished"
  if [ -n "$same" ]; then older_back; else rm -rf "$PREV.older"; fi
  say "Готово: $new${was:+, была $was}"
  ip=$(hostname -I 2>/dev/null | cut -d' ' -f1 || true)
  say "Страница и адрес для плеера: http://${ip:-адрес-этого-компьютера}:$(port_now)"
  say "Настройки и раздачи: $DATA, журнал: journalctl -u $NAME"
  if [ -n "$fuse" ]; then
    while ! mountpoint -q "$fuse"; do
      n=$((n + 1)); [ $n -lt 10 ] || die "сервер работает, но папка $fuse не подключилась: смотрите journalctl -u $NAME"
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
  [ ! -e "$APP/unfinished" ] || die "прошлая установка не закончилась: запустите её ещё раз"
  [ -x "$PREV/torrserver" ] || die "прежней программы нет"
  trap '' HUP INT TERM
  systemctl stop $NAME || true
  swap
  systemctl restart $NAME || true
  if ! alive; then
    systemctl stop $NAME || true
    swap
    systemctl restart $NAME || true
    die "прежняя программа не запустилась, оставлена нынешняя: смотрите journalctl -u $NAME"
  fi
  say "Работает $(version_of "$APP/torrserver"). Настройки не менялись; их копия перед обновлением — $PREV/settings.tar"
}

clean() {
  systemctl disable -q --now $NAME 2>/dev/null || true
  rm -f "$UNIT" "$FUSE"; rmdir "$UNIT.d" 2>/dev/null || true
  systemctl daemon-reload
  rm -rf "${APP:?}"
}

remove() {
  clean
  say "Программа и служба убраны. Настройки и раздачи остались в $DATA, пользователь $NAME тоже"
}

main() {
  local what=install
  version='' port='' fuse='' here='' tmp='' stage='' made='' near=''
  while [ $# -gt 0 ]; do
    case $1 in
      install | rollback | remove) what=$1 ;;
      --version) version=${2:-}; version=${version#v}; case $version in '' | *[!0-9A-Za-z.-]*) die "--version: нужен номер выпуска" ;; esac; shift ;;
      --port) port=${2:-}; case $port in '' | 0* | *[!0-9]* | ??????*) die "--port: нужно число от 1 до 65535" ;; esac
        [ "$port" -le 65535 ] || die "--port: нужно число от 1 до 65535"; shift ;;
      --local) near=1 ;;
      --fuse) fuse=${2:-}; case $fuse in /*[!A-Za-z0-9._/-]* | / | '' | [!/]*) die "--fuse: нужен полный путь из латинских букв и цифр" ;; esac; shift ;;
      -h | --help) usage; exit ;;
      *) usage >&2; die "непонятно: $1" ;;
    esac
    shift
  done
  [ "$(id -u)" = 0 ] || die "нужны права root: запустите через sudo"
  [ -d /run/systemd/system ] || die "здесь нет systemd. Запустить программу можно и без службы: ./torrserver --path папка"
  # Только по ключу: иначе из общей папки вроде /tmp поставилась бы программа, которую положил кто-то другой.
  if [ -n "$near" ]; then
    [ -z "$version" ] || die "--local и --version вместе не работают"
    here=$(cd "$(dirname "$0")" && pwd)
    [ -f "$here/torrserver" ] || die "--local: рядом с install.sh нет программы torrserver"
  fi
  # Две установки сразу испортили бы друг другу копии.
  exec 9>"/run/$NAME.lock"
  ! command -v flock >/dev/null || flock -n 9 || die "установка уже идёт"
  if [ $what = install ]; then install_it; else $what; fi
}

main "$@"

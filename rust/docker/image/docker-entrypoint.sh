#!/bin/sh
# Переводит переменные TS_* образа TorrServer в ключи сервера. Переменная важнее строки в
# torrserver.conf; что не задано переменной, берётся из файла. Таблица — в README рядом.

conf=${TS_CONF_PATH:=/opt/ts/config}
export TS_CONF_PATH

stop() {
  echo "ОШИБКА: $1" >&2
  exit 1
}

# С ней docker stop ждал бы до конца срока и убивал бы сервер.
case $TS_DONTKILL in '' | 0) ;; *) echo "Переменная TS_DONTKILL не действует: сервер всегда останавливается по команде Docker" >&2 ;; esac

# Опечатка в имени переменной: сервер остался бы открытым, а человек думал бы, что закрыл его.
for name in $(env | sed -n 's/^\(TS_[A-Za-z0-9_]*\)=.*/\1/p'); do
  case $name in
    TS_CONF_PATH | TS_PORT | TS_IP | TS_ALLOW | TS_HTTPAUTH | TS_WEBDAV_ENABLE | TS_TORR_DIR | TS_FUSE_PATH | TS_RDB | TS_PROXYURL) ;;
    TS_LOG_PATH | TS_WEB_LOG_PATH | TS_TORR_ADDR | TS_PROXYMODE | TS_PUBLIC_IPV4_ADDR | TS_PUBLIC_IPV6_ADDR | TS_MAX_SIZE | TS_TELEGRAM_TOKEN) ;;
    TS_SSL_ENABLE | TS_SSL_PORT | TS_SSL_CERT_PATH | TS_SSL_KEY_PATH) ;;
    TS_FORCE_HTTPS_ENABLE | TS_HTTPS_ONLY_ENABLE | TS_HTTP_MEDIA_ENABLE | TS_SEARCH_WA_ENABLE | TS_DONTKILL) ;;
    *AUTH* | *PASS* | *ALOW* | *ALLOW*) stop "переменной $name нет, есть TS_HTTPAUTH (пароль) и TS_ALLOW (кого пускать). Исправьте имя или уберите её" ;;
    *SSL* | *HTTPS*) stop "переменной $name нет, HTTPS включает TS_SSL_ENABLE. Исправьте имя или уберите её" ;;
    *) echo "Переменной $name нет, проверьте имя" >&2 ;;
  esac
done

# TS_TELEGRAM_TOKEN и TS_PROXYURL сервер читает сам: ключ бота и пароль прокси не должны попасть в список процессов.
set -- --path "$conf"
[ -z "$TS_PORT" ] || set -- "$@" --port "$TS_PORT"
[ -z "$TS_IP" ] || set -- "$@" --ip "$TS_IP"
[ -z "$TS_ALLOW" ] || set -- "$@" --allow "$TS_ALLOW"
# Непонятное значение включает защиту: иначе сервер молча остался бы открытым.
on() { case $1 in '' | 0 | [nN]* | [fF]alse | FALSE | [oO]ff | OFF | [dD]isable* | нет | Нет) return 1 ;; esac; }
if on "$TS_HTTPAUTH"; then
  echo "Пароль включён переменной TS_HTTPAUTH" >&2
  set -- "$@" --httpauth
fi
if on "$TS_SSL_ENABLE"; then
  set -- "$@" --ssl
  [ -z "$TS_SSL_PORT" ] || set -- "$@" --sslport "$TS_SSL_PORT"
  [ -z "$TS_SSL_CERT_PATH" ] || set -- "$@" --sslcert "$TS_SSL_CERT_PATH"
  [ -z "$TS_SSL_KEY_PATH" ] || set -- "$@" --sslkey "$TS_SSL_KEY_PATH"
  ! on "$TS_HTTPS_ONLY_ENABLE" || set -- "$@" --https-only
  if on "$TS_FORCE_HTTPS_ENABLE"; then
    set -- "$@" --force-https
    # Это защиту ослабляет, поэтому понимаем только 1.
    case $TS_HTTP_MEDIA_ENABLE in 1) set -- "$@" --http-media ;; '' | 0) ;; *) echo "TS_HTTP_MEDIA_ENABLE: нужно 1, переменная не действует" >&2 ;; esac
  elif on "$TS_HTTP_MEDIA_ENABLE"; then
    echo "TS_HTTP_MEDIA_ENABLE не действует без TS_FORCE_HTTPS_ENABLE=1: видео и так идёт по обычному порту" >&2
  fi
else
  for name in TS_SSL_PORT TS_SSL_CERT_PATH TS_SSL_KEY_PATH TS_FORCE_HTTPS_ENABLE TS_HTTPS_ONLY_ENABLE TS_HTTP_MEDIA_ENABLE; do
    eval "val=\$$name"
    ! on "$val" || echo "Переменная $name не действует без TS_SSL_ENABLE=1" >&2
  done
fi
[ "$TS_WEBDAV_ENABLE" != 1 ] || set -- "$@" --webdav
[ -z "$TS_MAX_SIZE" ] || set -- "$@" --maxsize "$TS_MAX_SIZE"
[ -z "$TS_TORR_ADDR" ] || set -- "$@" --torrentaddr "$TS_TORR_ADDR"
[ -z "$TS_PUBLIC_IPV4_ADDR" ] || set -- "$@" --pubipv4 "$TS_PUBLIC_IPV4_ADDR"
[ -z "$TS_PUBLIC_IPV6_ADDR" ] || set -- "$@" --pubipv6 "$TS_PUBLIC_IPV6_ADDR"
[ -z "$TS_PROXYMODE" ] || set -- "$@" --proxymode "$TS_PROXYMODE"
# Это защиту ослабляет, поэтому понимаем только 1.
case $TS_SEARCH_WA_ENABLE in 1) set -- "$@" --searchwa ;; '' | 0) ;; *) echo "TS_SEARCH_WA_ENABLE: нужно 1, переменная не действует" >&2 ;; esac
[ -z "$TS_LOG_PATH" ] || set -- "$@" --logpath "$TS_LOG_PATH"
[ -z "$TS_WEB_LOG_PATH" ] || set -- "$@" --weblogpath "$TS_WEB_LOG_PATH"
# Папка с .torrent: пока переменной нет, модуль выключен, хотя в образе TorrServer она задана сразу.
if [ -n "$TS_TORR_DIR" ]; then
  mkdir -p "$TS_TORR_DIR"
  set -- "$@" --torrentsdir "$TS_TORR_DIR"
fi
[ -z "$TS_FUSE_PATH" ] || set -- "$@" --fusepath "$TS_FUSE_PATH"
case $TS_RDB in 1 | [yY]* | [tT]rue | TRUE | [oO]n | ON) rdb=1 ;; *) rdb= ;; esac
if [ -n "$rdb" ]; then
  set -- "$@" --rdb
else
  mkdir -p "$conf"
  # Первый запуск: файл со всеми настройками, пока выключенными. Остаётся вписать своё.
  # Проверяем записью: root без лишних прав (cap_drop) тоже может не иметь доступа, а test -w этого не видит.
  if (: >"$conf/.probe") 2>/dev/null; then
    rm -f "$conf/.probe"
    # Пояснения в нём — на языке из LANG, как у --help; без неё английские. Файл, который уже есть, не трогаем.
    case ${LC_ALL:-${LC_MESSAGES:-$LANG}} in [rR][uU] | [rR][uU][-_.@]*) sample=torrserver.conf.ru.example ;; *) sample=torrserver.conf.example ;; esac
    [ -e "$conf/torrserver.conf" ] || cp "/usr/share/torrserver/$sample" "$conf/torrserver.conf"
  else
    echo "ОШИБКА: пользователь $(id -u):$(id -g) не может писать в $conf, настройки не сохранятся. Поправьте владельца папки на своей машине: chown -R $(id -u):$(id -g) <папка>" >&2
  fi
fi

# exec: сигнал остановки получает сам сервер.
exec torrserver "$@"

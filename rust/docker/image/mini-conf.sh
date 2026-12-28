#!/bin/sh
# Образец настроек для Boost Mini: torrserver.conf.example без строк тех модулей, которых в нём нет.
cd "$(dirname "$0")/../.." && exec sed \
  -e '1s/TorrServer Boost/TorrServer Boost Mini/' \
  -e 's/keep_position, merge_playlist, viewed_days, /merge_playlist, /' \
  -e '/^#\(keep_position\|viewed_days\|open_search\) /d' \
  -e 's/ Модуль dlna показывает раздачи тоже без пароля\.//' \
  -e '/^\[modules\]/,/^$/{/^#/{/^#\(web\|password\) /!d}}' \
  -e '/^# .* Остальные модули/,/^# .* Пароль/{/ Пароль /!d}' \
  torrserver.conf.example

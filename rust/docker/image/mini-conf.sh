#!/bin/sh
# Образец настроек для TorrBoost Mini без строк тех модулей, которых в нём нет. С ключом ru — русский, иначе английский.
cd "$(dirname "$0")/../.." || exit
case $1 in
  ru) from=torrserver.conf.ru.example other='Остальные модули' password=Пароль open=' Модуль dlna показывает раздачи тоже без пароля\.' ;;
  *) from=torrserver.conf.example other='Other modules' password=Password open=' The dlna module also shows torrents without a password\.' ;;
esac
exec sed \
  -e '1s/TorrBoost/TorrBoost Mini/' \
  -e 's/keep_position, merge_playlist, viewed_days, /merge_playlist, /' \
  -e '/^#\(keep_position\|viewed_days\|open_search\) /d' \
  -e "s/$open//" \
  -e '/^\[modules\]/,/^$/{/^#/{/^#\(web\|password\) /!d}}' \
  -e "/^# .* $other/,/^# .* $password/{/ $password /!d}" \
  "$from"

#!/bin/sh
# Отвечает ли сервер. Порт спрашиваем у системы, а не у настроек: правка файла действует только
# после перезапуска. Кроме нашего порта там может быть порт для пиров, он на HTTP не ответит.

for at in $(netstat -ltnpW 2>/dev/null | awk '$NF ~ /^1\// { print $4 }' | sort -u); do
  port=${at##*:} ip=${at%:*}
  case $ip in 0.0.0.0 | ::) ip=127.0.0.1 ;; esac
  # Любой ответ HTTP — от живого сервера: и отказ по списку allow, и перевод на HTTPS. Поэтому nc, а не wget:
  # тот идёт за переводом, а шифрования сервера не знает.
  case $(printf 'GET /echo HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n' | nc -w 3 "$ip" "$port" 2>/dev/null | head -n 1) in HTTP/1.*) exit 0 ;; esac
done
echo "сервер не отвечает"
exit 1

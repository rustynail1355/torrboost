# Установка на Linux без Docker

Нужны systemd и процессор x86-64, ARM64 или ARMv7. Одна команда ставит последний выпуск, она же обновляет:

```sh
curl -fsSL https://github.com/rustynail1355/torrboost/releases/latest/download/install.sh | sudo sh
```

Без интернета: распакуйте архив выпуска для своего процессора и запустите в его папке `sudo sh install.sh --local`.

| Команда | Что делает |
|---|---|
| `sudo sh install.sh --version 3.3.0` | ставит названный выпуск |
| `sudo sh install.sh --port 8097` | первая установка на другом порту, если 8090 занят, например прежним TorrServer |
| `sudo sh install.sh --fuse /srv/torrents` | показывает раздачи папкой на этом компьютере, нужен пакет `fuse3`. Папка должна быть новой или пустой |
| `sudo sh install.sh --lang ru` | сообщения по-русски, `--lang en` — по-английски. Без ключа — на языке системы. Одной командой: `curl … \| sudo sh -s -- --lang ru` |
| `sudo sh install.sh rollback` | возвращает прежнюю программу |
| `sudo sh install.sh remove` | убирает программу и службу, настройки и раздачи остаются |

- Программа лежит в `/opt/torrserver-boost`, настройки и раздачи — в `/var/lib/torrserver-boost`. Служба `torrserver-boost` стартует вместе с системой и поднимается после падения. Журнал — `journalctl -u torrserver-boost`.
- Кнопка «Обновление» на странице при такой установке только подсказывает команду: программа принадлежит администратору, а не серверу.
- Скачанное сверяется с `SHA256SUMS` выпуска; не совпало или закачка оборвалась — установленный сервер не тронут. Перед обновлением настройки копируются в `/opt/torrserver-boost/prev/settings.tar`, без кэша и файлов больше 50 МБ. Новая версия не запустилась — прежняя и её настройки возвращаются сами; так же и при обрыве по Ctrl+C. Выключился компьютер — запустите установку ещё раз.
- Сервер работает от своего пользователя `torrserver-boost`. Системные папки ему видны только для чтения, `/home` и `/root` не видны совсем. Папку для кэша заведите в другом месте и отдайте ему: `sudo chown torrserver-boost /mnt/disk/cache`. В папку для файлов .torrent пишете и вы, поэтому ей нужна ваша группа: `sudo chown torrserver-boost:$(id -gn) /mnt/disk/torrents`, затем `sudo chmod 2775 /mnt/disk/torrents`. На дисках NTFS и exFAT владелец задаётся при подключении диска.
- Нужна папка в `/home` — `sudo systemctl edit torrserver-boost`, впишите `[Service]` и `ProtectHome=no`. Если ваша домашняя папка закрыта для других, пустите в неё службу: `sudo setfacl -m u:torrserver-boost:x /home/имя`.
- `--fuse` снимает большую часть этих запретов: иначе подключённую папку видел бы только сам сервер. В `/etc/fuse.conf` добавляется `user_allow_other`, при удалении строка остаётся. Вернуть запреты: удалить `/etc/systemd/system/torrserver-boost.service.d/fuse.conf` и выполнить `sudo systemctl daemon-reload`, потом `sudo systemctl restart torrserver-boost`.

Проверка сценария — `tests/install.py`, в контейнере с Debian 13.

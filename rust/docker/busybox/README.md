# BusyBox в образе Docker

BusyBox и `getconf` в образ приходят готовыми из официального `busybox:1.37-musl`; мы их не собираем. Лицензия BusyBox, GPL-2.0, требует отдать исходники и способ сборки тем, кому отдаём программу, поэтому рецепт этого образа лежит здесь без изменений.

| Файл | Откуда |
|---|---|
| `Dockerfile.builder.amd64` | [docker-library/busybox](https://github.com/docker-library/busybox), commit `8767d2837db77ae4e6a3444c3e4bf5c7f240b753`, `latest-1/musl/Dockerfile.builder`. Настройки сборки — внутри, `setConfs` и `unsetConfs` |
| `Dockerfile.builder.arm64` | то же, commit `fe3cdfb17e118bd901c26be42e44f4d59762dcef`; отличается только основой |
| `patches/` | правки к BusyBox оттуда же, папка `.patches`; в обоих commit одинаковые |
| `getconf.c` | [Alpine](https://github.com/alpinelinux/aports), commit `48b16204aeeda5bc1f87e49c6b8e23d9abb07c73`, `main/musl/getconf.c` |
| `LICENSE` | лицензия самого рецепта, Apache-2.0 |

Исходники BusyBox 1.37.0 прикладывает к выпуску `release.sh`: `sources/busybox-1.37.0.tar.bz2`.

Меняете основу в `docker/image/Dockerfile` — обновите и эту папку. Commit для каждого процессора записан в самом образе: `docker buildx imagetools inspect --raw busybox:<метка>`, строка `org.opencontainers.image.revision`.

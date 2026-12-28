#!/bin/sh
# Права на подключение папки есть только внутри контейнера, сети нет.
exec docker run --rm --name webdav-fuse --init --network none --cpus 2 --device /dev/fuse --cap-add SYS_ADMIN --security-opt apparmor=unconfined -e PYTHONDONTWRITEBYTECODE=1 \
  -v $HOME/tslite:/t:ro -w /t --tmpfs /tmp:size=1g,exec tslite-gst timeout 400 python3 fuse.py "$@"

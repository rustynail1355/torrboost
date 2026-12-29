#!/usr/bin/env python3
"""linux/install.sh в чистом Debian с systemd, в контейнере без сети.

Запуск на стенде из папки rust: python3 tests/install.py out/torrserver-linux-amd64
Поддельный выпуск раздаёт busybox внутри контейнера. Проверяем: установка одной командой через curl | sh, служба после
перезагрузки и после падения, обрыв закачки, чужая сумма, обновление и возврат, неудачное обновление, папка FUSE, удаление.
"""
import base64, hashlib, os, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
IMG, BOX, bad = "torrserver-boost-install-test", f"ts-install-{os.getpid()}", []
SITE, NAME = "http://127.0.0.1:81", "torrserver-boost"
SH = f"curl -fsSL {SITE}/latest/download/install.sh | BOOST_URL={SITE} sh"


def ok(name, cond, extra=""):
    print("ок  " if cond else "НЕТ ", name, "" if cond else str(extra)[-1500:], flush=True)
    if not cond: bad.append(name)


def run(cmd, wait=90):
    r = subprocess.run(["docker", "exec", BOX, "bash", "-c", cmd], capture_output=True, text=True, timeout=wait)
    return r.returncode, (r.stdout + r.stderr).strip()


def pid(): return run(f"systemctl show -p MainPID --value {NAME}")[1]


def echo(port=8090, secs=15):
    for _ in range(secs):
        r = run(f"curl -sf -m 2 127.0.0.1:{port}/echo")
        if r[0] == 0: return r[1]
        time.sleep(1)
    return ""


def release(tag, body, spoil=""):
    """Выпуск с программой `body` (файл в контейнере)."""
    d, pack = f"/www/download/v{tag}", f"{NAME}-{tag}-linux-amd64"
    cut = f"truncate -s 100000 {pack}.tar.gz" if spoil == "cut" else f"sed -i 's/^./0/;s/^0\\(.\\)/f\\1/' SHA256SUMS" if spoil == "sum" else "true"
    r = run(f"set -e; mkdir -p {d}/{pack}; cp {body} {d}/{pack}/torrserver; cp /src/torrserver.conf.example {d}/{pack}/; cd {d}; tar -czf {pack}.tar.gz {pack}; rm -r {pack}; cp /src/linux/install.sh .; "
            f"sha256sum *.tar.gz install.sh > SHA256SUMS; {cut}; mkdir -p /www/latest; ln -sfn {d} /www/latest/download")
    assert r[0] == 0, r


def main():
    binary = os.path.abspath(sys.argv[1])
    subprocess.run(["docker", "build", "-q", "-t", IMG, "-f", HERE + "/install.Dockerfile", HERE], check=True, stdout=subprocess.DEVNULL)
    # Прав ровно столько, чтобы запустились systemd и FUSE; хозяйские настройки ядра закрыты.
    subprocess.run(["docker", "run", "-d", "--name", BOX, "--network", "none", "--cgroupns", "private", "--security-opt", "writable-cgroups=true", "--security-opt", "apparmor=unconfined",
                    "--security-opt", "seccomp=unconfined", "--cap-add", "SYS_ADMIN", "--device", "/dev/fuse", "--tmpfs", "/run", "--tmpfs", "/tmp", "--cpus", "2", "--memory", "1g",
                    "-v", os.path.dirname(HERE) + ":/src:ro", "-v", binary + ":/ts:ro", IMG], check=True, stdout=subprocess.DEVNULL)
    try:
        for _ in range(30):
            if run("systemctl is-system-running")[1] in ("running", "degraded"): break
            time.sleep(1)
        web = "busybox httpd -p 127.0.0.1:81 -h /www"
        run("mkdir -p /www; " + web)
        release("9.0.0", "/ts")
        run(f"mkdir -p /opt/{NAME}/config; touch /opt/{NAME}/config/a"); r = run(SH); ok("чужое в папке программы: отказ, ничего не стёрто", r[0] != 0 and "уже есть" in r[1] and run(f"test -e /opt/{NAME}/config/a")[0] == 0, r); run(f"rm -r /opt/{NAME}")
        r = run(SH); ok("установка одной командой", r[0] == 0 and "Готово" in r[1], r); print("      ", r[1].replace("\n", "\n       "))
        ok("сервер отвечает", echo() != "")
        who = run(f"stat -c %U /proc/{pid()}; stat -c '%U %a' /var/lib/{NAME}")[1].split(); ok("не root, папка настроек закрыта", who == [NAME, NAME, "700"], who)
        ok("systemd не нашёл ошибок в службе", run(f"systemd-analyze verify {NAME}.service")[1] == "", run(f"systemd-analyze verify {NAME}.service"))
        print("      ", run(f"systemd-analyze security {NAME}.service | tail -1")[1])
        ok("в журнале нет отказов", "ОШИБКА" not in run(f"journalctl -u {NAME} -o cat --no-pager")[1], run(f"journalctl -u {NAME} -o cat --no-pager"))

        ok("образец настроек с пояснениями", run(f"grep -c . /var/lib/{NAME}/torrserver.conf")[1].isdigit() and int(run(f"grep -c . /var/lib/{NAME}/torrserver.conf")[1]) > 100)
        info = b"d6:lengthi5e4:name5:a.mkv12:piece lengthi16384e6:pieces20:" + b"x" * 20 + b"e"; h = hashlib.sha1(info).hexdigest()
        run(f"echo {base64.b64encode(b'd4:info' + info + b'e').decode()} | base64 -d > /a.torrent; curl -s -m 5 -F save=true -F file=@/a.torrent 127.0.0.1:8090/torrent/upload"); time.sleep(2)
        subprocess.run(["docker", "restart", "-t", "20", BOX], check=True, stdout=subprocess.DEVNULL)
        ok("после перезагрузки работает сам", echo(secs=30) != ""); run(web)
        ok("раздача на месте", h in run("""curl -s -d '{"action":"list"}' 127.0.0.1:8090/torrents""")[1])
        was = pid(); run(f"kill -9 {was}"); time.sleep(7); ok("поднялся после падения", echo() != "" and pid() not in ("0", was), pid())

        was = pid(); same = lambda: pid() == was and echo() != ""
        release("9.0.1", "/ts", "cut"); r = run(SH); ok("обрыв закачки: отказ, прежний сервер не тронут", r[0] != 0 and "SHA256SUMS" in r[1] and same(), r)
        release("9.0.2", "/ts", "sum"); r = run(SH); ok("чужая сумма: отказ, прежний сервер не тронут", r[0] != 0 and same(), r)
        ok("временных файлов не осталось", run(f"ls -A /opt/{NAME}")[1] == "torrserver", run(f"ls -A /opt/{NAME}"))
        release("9.0.2", "/ts"); r = run(SH); ok("та же версия: ничего не перезапущено", r[0] == 0 and "Уже стоит" in r[1] and same(), r)
        run(f"head -c 3000 /src/linux/install.sh | sh"); ok("оборванный сценарий ничего не делает", same())

        # Обновление: та же программа, но в конце файла метка.
        run("cp /ts /v3; echo новая >> /v3"); release("9.0.3", "/v3")
        r = run(SH); ok("обновление", r[0] == 0 and run(f"tail -c 11 /opt/{NAME}/torrserver")[1] == "новая" and echo() != "", r)
        ok("копия настроек сделана", h in run(f"tar -tf /opt/{NAME}/prev/settings.tar")[1], run(f"tar -tvf /opt/{NAME}/prev/settings.tar"))
        r = run(SH); ok("повтор не стирает прежнюю версию", r[0] == 0 and run(f"cmp /ts /opt/{NAME}/prev/torrserver")[0] == 0, r)
        r = run("sh /src/linux/install.sh rollback"); ok("возврат прежней", r[0] == 0 and run(f"cmp /ts /opt/{NAME}/torrserver")[0] == 0 and echo() != "", r)

        run(r"""printf '#!/bin/sh\n[ "$1" = --version ] && echo TorrServer Boost 9.0.4 && exit\necho сломана; echo мусор > /var/lib/torrserver-boost/torrserver.conf; exit 1\n' > /v4"""); release("9.0.4", "/v4")
        r = run(SH); ok("негодная версия: прежняя вернулась сама", r[0] != 0 and "Прежняя возвращена" in r[1] and run(f"cmp /ts /opt/{NAME}/torrserver")[0] == 0 and echo() != "", r)
        ok("и настройки прежние", "мусор" not in run(f"cat /var/lib/{NAME}/torrserver.conf")[1] and h in run("""curl -s -d '{"action":"list"}' 127.0.0.1:8090/torrents""")[1])

        ok("rollback после неё ведёт на рабочую", run(f"cmp /v3 /opt/{NAME}/prev/torrserver")[0] == 0, run(f"ls -lR /opt/{NAME}"))

        # Обрыв посреди проверки новой версии: по Ctrl+C и насмерть.
        for sig in "TERM", "KILL":
            r = run(SH.replace(" sh", " setsid sh") + f" >/dev/null 2>&1 & for i in $(seq 200); do cmp -s /v4 /opt/{NAME}/torrserver && break; sleep 0.1; done; cmp /v4 /opt/{NAME}/torrserver && busybox killall -{sig} sh; sleep 10")
            if sig == "KILL": release("9.0.5", "/ts"); r = run(SH); ok("после обрыва насмерть повтор всё возвращает", r[0] == 0 and "не закончилась" in r[1], r)
            ok(f"обрыв {sig}: прежняя работает", run(f"cmp /ts /opt/{NAME}/torrserver")[0] == 0 and echo() != "" and "мусор" not in run(f"cat /var/lib/{NAME}/torrserver.conf")[1] and run(f"ls -A /opt/{NAME}")[1].split() == ["prev", "torrserver"], run(f"ls -A /opt/{NAME}"))

        run("mkdir -p /srv/full /empty; touch /srv/full/a; ln -s /etc /srv/link")
        for d in "/etc", "/srv/full", "/srv/link", "/empty", "/srv/../etc", "//etc":
            r = run(f"stat -c %U /etc /srv/full /empty; " + SH.replace(" sh", f" sh -s -- --fuse {d}") + "; echo $?; stat -c %U /etc /srv/full /empty"); ok(f"--fuse {d}: отказ, владелец прежний", "ОШИБКА: --fuse" in r[1] and NAME not in r[1].split("ОШИБКА")[1].replace("/" + NAME, ""), r)
        r = run(SH.replace(" sh", " sh -s -- --fuse /srv/torrents")); ok("установка с папкой", r[0] == 0, r); time.sleep(2)
        ok("папка с раздачами видна всей системе", run("grep -c ' /srv/torrents ' /proc/self/mountinfo; ls /srv/torrents")[0] == 0, run(f"journalctl -u {NAME} -o cat --no-pager -n 20"))

        r = run("sh /src/linux/install.sh remove"); ok("удаление: настройки остались", r[0] == 0 and run(f"test -e /var/lib/{NAME}/torrserver.conf -a ! -e /opt/{NAME} -a ! -e /etc/systemd/system/{NAME}.service")[0] == 0 and echo(secs=1) == "", r)
        # Взломанная служба оставила ссылку: root по ней писать не должен.
        run(f"rm /var/lib/{NAME}/torrserver.conf; ln -s /etc/cron.d/x /var/lib/{NAME}/torrserver.conf"); r = run(SH.replace(" sh", " sh -s -- --port 8099")); ok("по ссылке из папки службы root не пишет", run("test -e /etc/cron.d/x")[0] != 0, r)
        run("sh /src/linux/install.sh remove; mkdir /arch; cp /ts /arch/torrserver; cp /src/linux/install.sh /src/torrserver.conf.example /arch/")
        run(f"rm -r /var/lib/{NAME}; busybox killall busybox"); r = run("cd /arch && sh install.sh --local --port 8097"); ok("из архива без сети, свой порт", r[0] == 0 and ":8097" in r[1] and echo(8097) != "", r)
        run("sh /arch/install.sh remove; busybox httpd -p 0.0.0.0:8090 -h /arch"); run(f"rm -r /var/lib/{NAME}")
        r = run("sh /arch/install.sh --local"); ok("порт занят: сказано, что делать", r[0] != 0 and "--port" in r[1] and "8090" in r[1], r)
        r = run("sh /arch/install.sh --local --port 8097"); ok("повтор с другим портом сразу помогает", r[0] == 0 and echo(8097) != "", r)
        r = run("sh /arch/install.sh --port 99999"); ok("негодный порт: отказ", r[0] != 0 and "65535" in r[1], r)
    finally:
        subprocess.run(["docker", "rm", "-f", BOX], stdout=subprocess.DEVNULL)
    print("не прошло:", len(bad), bad if bad else ""); return 1 if bad else 0


sys.exit(main())

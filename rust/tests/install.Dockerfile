# Чистый Debian с systemd: проверка linux/install.sh. Службы, которые правят систему хозяина, выключены.
FROM debian:trixie-slim
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends systemd systemd-sysv curl ca-certificates busybox fuse3 >/dev/null && rm -rf /var/lib/apt/lists/* \
  && systemctl mask systemd-sysctl systemd-udevd systemd-modules-load sys-kernel-debug.mount sys-kernel-tracing.mount sys-fs-fuse-connections.mount dev-hugepages.mount systemd-logind getty.target console-getty systemd-networkd systemd-resolved systemd-timesyncd
STOPSIGNAL SIGRTMIN+3
CMD ["/lib/systemd/systemd"]

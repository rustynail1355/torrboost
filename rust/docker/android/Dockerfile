# К общему образу сборки — 32-битный Android и то, из чего собирается приложение: Java и инструменты Google.
# Отдельно, чтобы остальным сборкам это не качать.
ARG BASE=torrserver-boost-build
FROM $BASE
RUN rustup target add armv7-linux-androideabi
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends default-jdk-headless zip >/dev/null
RUN mkdir -p /opt/android && cd /opt/android \
  && get() { curl -sSfLo f.zip https://dl.google.com/android/repository/$1.zip && echo "$2  f.zip" | sha256sum -c && unzip -q f.zip -d x && mv x/* $3 && rm -r f.zip x; } \
  && get build-tools_r36_linux 5d9ac77fb6ff43d9da518a337b4fcf8f9097113df531d99ccefe80ef7ce8250b tools \
  && get platform-36_r02 37607369a28c5b640b3a7998868d45898ebcb777565a0e85f9acf36f29631d2e platform

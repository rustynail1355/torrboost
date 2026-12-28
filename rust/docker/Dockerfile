# Все инструменты сборки под все системы. Zig собирает код на C под Linux ARM, NDK — под Android,
# Wine и QEMU запускают те же тесты в программах для Windows и ARM.
FROM rust:1-trixie
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends cmake clang unzip python3-pip qemu-user-static mingw-w64 nasm >/dev/null && pip install -q --break-system-packages ziglang==0.13.0 cargo-zigbuild
RUN rustup target add aarch64-unknown-linux-musl armv7-unknown-linux-musleabihf aarch64-linux-android x86_64-pc-windows-gnu
RUN curl -sfo /n.zip https://dl.google.com/android/repository/android-ndk-r27c-linux.zip && unzip -q /n.zip -d /opt && rm /n.zip
RUN rustup target add x86_64-unknown-linux-musl && rustup component add clippy rustfmt
RUN apt-get install -y -qq --no-install-recommends wine wine64 >/dev/null

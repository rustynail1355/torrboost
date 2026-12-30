#!/bin/bash
# Собирает APK из готовых программ out/torrserver-*android-*. Запускает ./build.sh apk внутри образа docker/android.
#   android/build.sh ВИД НОМЕР ИСХОДНИКИ    ВИД — mini или full
# Приложение маленькое и без чужих библиотек, поэтому без Gradle: ресурсы, Java, архив, подпись.
set -euo pipefail
export LC_ALL=C.UTF-8
kind=$1 num=$2 repo=$3
cd /src/android
T=/opt/android/tools JAR=/opt/android/platform/android.jar W=$(mktemp -d)
id=io.github.rustynail1355.torrserver name="TorrBoost" pre=
if [ "$kind" = mini ]; then id=$id.mini name="TorrBoost Mini" pre=mini-; fi
out=/src/out/torrserver-boost-${pre}android.apk
rm -f "$out"
# Номер для Android — целое, которое только растёт: рабочая сборка 3.0.1 — 300010, выпуск — 300011.
IFS=. read -r a b c <<< "${num%%[-+]*}"; code=$(((a * 10000 + b * 100 + c) * 10)); [[ $num = *-dev* ]] || code=$((code + 1))

mkdir -p "$W"/{res/values,gen,classes,dex,apk/assets,apk/lib/armeabi-v7a,apk/lib/arm64-v8a}
cp -r res/. "$W/res/"
echo "<resources><string name=\"app_name\">$name</string></resources>" > "$W/res/values/name.xml"
python3 -I strings.py ../lang "$W/res" "$repo"
$T/aapt2 compile --dir "$W/res" -o "$W/res.zip"
$T/aapt2 link -I $JAR --manifest AndroidManifest.xml --rename-manifest-package "$id" --min-sdk-version 24 --target-sdk-version 36 \
  --version-code "$code" --version-name "$num" --java "$W/gen" -o "$W/app.apk" "$W/res.zip"
javac -nowarn -Xlint:-options --release 11 -cp $JAR -d "$W/classes" $(find src "$W/gen" -name '*.java')
javac -d "$W/test" src/Port.java test/PortTest.java && java -ea -cp "$W/test" io.github.rustynail1355.torrserver.PortTest
$T/d8 --release --min-api 24 --lib $JAR --output "$W/dex" $(find "$W/classes" -name '*.class')

cp "$W/dex/classes.dex" "$W/apk/"
# Имя lib*.so обязательно: другие программы Android из APK не распакует, а запускать разрешает только распакованное.
cp "/src/out/torrserver-${pre}android-armv7" "$W/apk/lib/armeabi-v7a/libtorrserver.so"
cp "/src/out/torrserver-${pre}android-arm64" "$W/apk/lib/arm64-v8a/libtorrserver.so"
cp /src/out/licenses/{LICENSE,THIRD-PARTY.txt,SOURCE.txt} "$W/apk/assets/"
if [ "$kind" = mini ]; then
  sh /src/docker/image/mini-conf.sh > "$W/apk/assets/torrserver.conf"; sh /src/docker/image/mini-conf.sh ru > "$W/apk/assets/torrserver.ru.conf"
else
  cp /src/torrserver.conf.example "$W/apk/assets/torrserver.conf"; cp /src/torrserver.conf.ru.example "$W/apk/assets/torrserver.ru.conf"
fi
(cd "$W/apk" && zip -q -9 -r "$W/app.apk" .)
$T/zipalign -f 4 "$W/app.apk" "$W/aligned.apk"
$T/apksigner sign --ks /key/apk.p12 --ks-pass file:/key/password --v4-signing-enabled false --out "$W/signed.apk" "$W/aligned.apk"
$T/apksigner verify --min-sdk-version 24 "$W/signed.apk"
cp "$W/signed.apk" "$out"
echo "${out##*/}: $id $num ($code), $(stat -c %s "$out") байт"
rm -rf "$W"

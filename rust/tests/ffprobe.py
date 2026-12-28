#!/usr/bin/env python3
"""Сверка нашего маленького ffprobe с тем, что в образе TorrServer: одни файлы, одни ключи, ответы целиком.

  tests/ffprobe.py [программа] [образ TorrServer]     из папки rust, обычно out/ffprobe/ffprobe-linux-amd64
  ARM=1 tests/ffprobe.py out/ffprobe/ffprobe-linux-arm64     то же через QEMU из образа сборки

Файлы делает ffmpeg из образа TorrServer: mkv, mp4, ts, m2ts, avi и другие с разным звуком, субтитрами, обложками,
главами и HDR; субтитры PGS и сжатые заголовки mkv собраны здесь, их ffmpeg не пишет. Сети нет. Код 0 — расхождений нет.
"""
import json, os, shutil, struct, subprocess, sys, tempfile, zlib

OURS = os.path.realpath(sys.argv[1] if len(sys.argv) > 1 else "out/ffprobe/ffprobe-linux-amd64")
TS = sys.argv[2] if len(sys.argv) > 2 else "ghcr.io/yourok/torrserver:MatriX.152"
ARM = os.environ.get("ARM") == "1"
# Как спрашивает модуль mediainfo.
ASK = "-loglevel fatal -print_format json -show_format -show_streams -show_chapters"
root = tempfile.mkdtemp(prefix="tslite-ffprobe-"); os.mkdir(root + "/f")


def el(i, d): return bytes.fromhex(i) + struct.pack(">Q", 1 << 56 | len(d)) + d
def num(i, n): return el(i, n.to_bytes(4, "big"))


def zipped():
    """mkv, где заголовок кодека и сами субтитры сжаты zlib: так долго писала mkvmerge."""
    head = b"[Script Info]\nScriptType: v4.00+\n\n[Events]\nFormat: Layer, Start, End, Style, Text\n"
    how = el("6d80", el("6240", num("5031", 0) + num("5032", 3) + num("5033", 0) + el("5034", num("4254", 0))))
    track = num("d7", 1) + num("73c5", 1) + num("83", 17) + el("86", b"S_TEXT/ASS") + el("22b59c", b"rus") + el("63a2", zlib.compress(head)) + how
    block = el("a0", el("a1", b"\x81\0\0\0" + zlib.compress("0,0,Default,,0,0,0,,привет".encode())) + num("9b", 2000))
    ebml = num("4286", 1) + num("42f7", 1) + num("42f2", 4) + num("42f3", 8) + el("4282", b"matroska") + num("4287", 4) + num("4285", 2)
    seg = el("1549a966", num("2ad7b1", 1000000) + el("4d80", b"t") + el("5741", b"t")) + el("1654ae6b", el("ae", track)) + el("1f43b675", num("e7", 0) + block)
    return el("1a45dfa3", ebml) + el("18538067", seg)


def pgs():
    """Субтитры Blu-ray: две надписи с картинкой 8×2."""
    out = b""
    for n in range(4):
        t, show = 90000 * (n + 1), n % 2 == 0
        parts = [(0x16, struct.pack(">HHBHBBBB", 1920, 1080, 16, n, 128 if show else 0, 0, 0, int(show)) + (struct.pack(">HBBHH", 0, 0, 0, 100, 900) if show else b"")),
                 (0x17, struct.pack(">BBHHHH", 1, 0, 100, 900, 8, 2))]
        if show:
            rle = b"\x00\x88\x01\x00\x00" * 2
            parts += [(0x14, bytes([0, 0, 1, 235, 128, 128, 255])), (0x15, struct.pack(">HBB", 0, 0, 0xC0) + (len(rle) + 4).to_bytes(3, "big") + struct.pack(">HH", 8, 2) + rle)]
        for kind, d in parts + [(0x80, b"")]: out += b"PG" + struct.pack(">IIBH", t, 0, kind, len(d)) + d
    return out


MAKE = r"""
cd /f; no=0
f() { ffmpeg -nostdin -loglevel error -y "$@" || { echo "НЕ СДЕЛАН: $*"; no=1; }; }
V='-f lavfi -i testsrc2=s=640x360:r=25:d=6'; P='-f lavfi -i testsrc2=s=720x576:r=25:d=6'
A='-f lavfi -i sine=d=6:r=48000'; S='-f lavfi -i anoisesrc=d=6:r=48000:a=0.1,pan=5.1|c0=c0|c1=c0|c2=c0|c3=c0|c4=c0|c5=c0'
X='-c:v libx264 -preset ultrafast'
f -f lavfi -i testsrc2=s=300x400:d=1 -frames:v 1 cover.png; f -i cover.png cover.jpg; f -i cover.png -c:v libwebp cover.webp; f -i cover.png cover.gif; f -i cover.png cover.bmp
printf '1\n00:00:01,000 --> 00:00:03,000\nпривет\n\n2\n00:00:04,000 --> 00:00:05,000\nпока\n' >s.srt; f -i s.srt s.ass; f -i s.srt s.vtt; f -i s.srt -c:s ttml s.ttml
printf '1\n00:00:01,000 --> 00:00:03,000\n\317\360\350\342\345\362\n' >cp1251.srt
printf ';FFMETADATA1\ntitle=Фильм\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=3000\ntitle=Начало\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=3000\nEND=6000\ntitle=Конец\n' >ch.txt
f $V $S $A -i s.srt -i s.ass -i pgs.sup -i ch.txt -map 0 -map 1 -map 2 -map 3 -map 4 -map 5 -map_metadata 6 $X -c:a:0 ac3 -c:a:1 aac -c:s copy -metadata:s:a:0 language=rus -metadata:s:a:0 title=Дубляж -metadata:s:a:1 language=eng -metadata:s:s:0 language=rus -disposition:s:0 forced film.mkv
f -i film.mkv -map 0 -c copy -attach cover.png -metadata:s:t:0 mimetype=image/png -metadata:s:t:0 filename=cover.png png.mkv
f -i film.mkv -map 0 -c copy -attach cover.jpg -metadata:s:t:0 mimetype=image/jpeg -metadata:s:t:0 filename=cover.jpg jpg.mkv
f -i film.mkv -map 0 -c copy -attach cover.webp -metadata:s:t:0 mimetype=image/webp -metadata:s:t:0 filename=cover.webp webp.mkv
f -i film.mkv -map 0 -c copy -attach s.srt -metadata:s:t:0 mimetype=application/x-truetype-font -metadata:s:t:0 filename=font.ttf font.mkv
H='hdr10=1:repeat-headers=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400:log-level=none'
f $V $S -c:v libx265 -preset ultrafast -pix_fmt yuv420p10le -x265-params "$H" -c:a eac3 hdr.mkv; f -i hdr.mkv -c copy -tag:v hvc1 hdr.mp4; f -i hdr.mkv -c copy hdr.ts
for c in dca truehd flac libopus libvorbis libmp3lame mp2 aac eac3 ac3 pcm_s24le wavpack alac opus; do f $V $S -map 0 -map 1 $X -strict -2 -ac $(case $c in libmp3lame|mp2|opus) echo 2;; *) echo 6;; esac) -c:a $c a-$c.mkv; done
f $V $A -i s.srt -map 0 -map 1 -map 2 $X -c:a aac -c:s mov_text -metadata title=Фильм mov.mp4; f -i mov.mp4 -map 0 -c copy -movflags +faststart fast.mp4; f -i mov.mp4 -map 0 -c copy -movflags frag_keyframe+empty_moov frag.mp4
f -i mov.mp4 -i cover.png -map 0:v -map 0:a -map 1 -c copy -disposition:v:1 attached_pic png.mp4; f -i mov.mp4 -i cover.jpg -map 0:v -map 0:a -map 1 -c copy -disposition:v:1 attached_pic jpg.mp4
f $V $S $X -c:a ac3 ac3.mp4; f $V $A -display_rotation 90 -i mov.mp4 -map 2:v -c copy rotate.mp4; f $V $A -c:v prores_ks -c:a pcm_s16le -timecode 01:00:00:00 prores.mov; f $V $A -c:v mjpeg -pix_fmt yuvj420p -c:a pcm_s16le mjpeg.mov
f $V $S $A -map 0 -map 1 -map 2 $X -c:a:0 ac3 -c:a:1 mp2 -metadata:s:a:0 language=rus -metadata service_name=Канал tv.ts; f $P $A -map 0 -map 1 -c:v mpeg2video -flags +ildct+ilme -top 1 -c:a mp2 mpeg2.ts
f -i film.mkv -i pgs.sup -map 0:v -map 1:s -map 0:a:1 -c:v libx264 -preset ultrafast -c:s dvbsub -s 720x576 -c:a aac dvb.ts
for c in ac3 eac3 dca truehd pcm_bluray; do f $V $S -i pgs.sup -map 0 -map 1 -map 2 $X -strict -2 -c:a $c -c:s copy -mpegts_m2ts_mode 1 bd-$c.m2ts; done
f $V $A -c:v libxvid -c:a libmp3lame xvid.avi; f $V $S -c:v mpeg4 -bf 2 -vtag DIVX -c:a ac3 divx.avi; f $V $A -c:v msmpeg4 -c:a libmp3lame div3.avi; f $V $A $X -c:a pcm_s16le h264.avi; f $V $S -c:v mpeg4 -c:a dca -strict -2 dts.avi
f $P $S -i pgs.sup -map 0 -map 1 -map 2 -c:v mpeg2video -aspect 16:9 -c:a ac3 -c:s dvdsub -f vob dvd.vob; f $P $A -c:v mpeg1video -c:a mp2 one.mpg
f $V $A -c:v libvpx -c:a libvorbis vp8.webm; f $V $A -c:v libvpx-vp9 -deadline realtime -c:a libopus vp9.webm; f $V $A -c:v libvpx-vp9 -deadline realtime -pix_fmt yuv420p10le -profile:v 2 -c:a libopus vp9-10.mkv
f $V $A -c:v libsvtav1 -preset 12 -c:a libopus av1.mkv; f $V $A -c:v libsvtav1 -preset 12 -pix_fmt yuv420p10le -color_primaries bt2020 -color_trc smpte2084 -colorspace bt2020nc -c:a libopus av1-10.mp4; f $V $A -c:v libaom-av1 -cpu-used 8 -usage realtime -c:a aac av1-aom.mkv
f $V $A -c:v wmv2 -c:a wmav2 wmv.wmv; f $V $A -c:v flv1 -c:a libmp3lame -ar 44100 flv.flv; f $V $A $X -c:a aac h264.flv; f $V $A -c:v rv20 -c:a ac3 rv.rm; f $V $A -c:v libtheora -c:a libvorbis theora.ogv; f $V $A -c:v mpeg2video -c:a pcm_s16le -ar 48000 mxf.mxf
f $V $A -vf setfield=tff,format=yuv420p $X -flags +ildct+ilme -x264opts tff=1 -c:a aac inter.mkv; f $V $X -pix_fmt yuv444p10le hi444.mkv; f $V $X hevc0.h264; f $V -c:v libx265 -preset ultrafast -x265-params log-level=none raw.hevc
f $S -c:a flac m.flac; f $A -i cover.jpg -map 0 -map 1 -c:v copy -c:a libmp3lame -metadata title=Песня -metadata artist=Кто m.mp3; f $A -i cover.png -map 0 -map 1 -c:v copy -disposition:v attached_pic -c:a alac m.m4a; f $S -c:a ac3 m.ac3; f $S -c:a dca -strict -2 m.dts; f $S -c:a truehd -strict -2 m.thd; f $A -c:a libopus m.opus; f $A -c:a libvorbis m.ogg; f $A m.wav; f $A -c:a wmav2 m.wma; f $S -c:a eac3 m.eac3; f $A -c:a wavpack m.wv; f $A -c:a aac m.aac; f $A -c:a tta m.tta; f $A -c:a pcm_s16be m.aiff
head -c 300000 film.mkv >cut.mkv; head -c 200000 mov.mp4 >cut.mp4; tail -c +100001 tv.ts >mid.ts; head -c 100000 /dev/urandom >junk.mkv; : >empty.mkv; head -c 300000 xvid.avi >cut.avi; printf 'просто текст\n' >a.nfo
exit $no
"""
PROBE = r"""cd /f; mkdir -p /out/$1; for n in *; do timeout 60 $2 %s /f/$n >/out/$1/$n 2>/dev/null; echo $? >/out/$1/$n.code; done""" % ASK


def box(image, *cmd, arg=()):
    return subprocess.run(["docker", "run", "--rm", "--init", "--network", "none", "--cpus", "4", "-u", f"{os.getuid()}:{os.getgid()}", "-e", "HOME=/tmp", "-e", "SVT_LOG=1",
                           "-v", root + "/f:/f", "-v", root + "/out:/out", *arg, "--entrypoint", "sh", image, "-c", *cmd]).returncode


bad = 0
try:
    os.mkdir(root + "/out")
    open(root + "/f/zip.mkv", "wb").write(zipped()); open(root + "/f/pgs.sup", "wb").write(pgs())
    if box(TS, MAKE): bad += 1; print("ОШИБ сделаны не все файлы", flush=True)
    box(TS, PROBE, "sh", "A", "ffprobe")
    ours = ["-v", OURS + ":/ours:ro"]
    if ARM: box("torrserver-boost-build", PROBE, "sh", "B", "qemu-aarch64-static /ours", arg=ours)
    else: box(TS, PROBE, "sh", "B", "/ours", arg=ours)
    names = sorted(os.listdir(root + "/f")); full = 0
    for n in names:
        (a, ca), (b, cb) = ((open(f"{root}/out/{s}/{n}", "rb").read(), open(f"{root}/out/{s}/{n}.code").read().strip()) for s in "AB")
        full += ca == "0"
        if (a, ca) == (b, cb): continue
        bad += 1; print("РАЗН", n, f"коды {ca} и {cb}")
        try: a, b = (json.dumps(json.loads(x), indent=1, ensure_ascii=False).splitlines() for x in (a, b))
        except ValueError: print("   ", a[:200], b[:200]); continue
        for x in __import__("difflib").unified_diff(a, b, "TorrServer", "наш", n=0, lineterm=""): print("   ", x)
    print(f"файлов {len(names)}, разобрал TorrServer {full}, расхождений {bad}")
    if full < 80: bad += 1; print("ОШИБ разобрано слишком мало: проверка ничего не доказывает")
finally:
    if os.environ.get("KEEP"): print(root)
    else: shutil.rmtree(root, ignore_errors=True)
sys.exit(bool(bad))

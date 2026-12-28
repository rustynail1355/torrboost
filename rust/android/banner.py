"""Рисует значок и баннер для домашнего экрана телевизора. Нужен, только если их меняют: python3 android/banner.py"""
import pathlib
from PIL import Image, ImageDraw, ImageFont

RES = pathlib.Path(__file__).parent / "res"
FONT = "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"
GREEN, K = "#006b47", 4  # рисуем вчетверо крупнее и уменьшаем: края выходят гладкими


def save(im, size, path):
    path.parent.mkdir(parents=True, exist_ok=True)
    im.resize(size, Image.LANCZOS).save(path, optimize=True)


icon = Image.new("RGBA", (192 * K, 192 * K))
d = ImageDraw.Draw(icon)
d.rounded_rectangle((0, 0, 192 * K - 1, 192 * K - 1), 41 * K, GREEN)
d.polygon([(x * K, y * K) for x, y in ((75, 55), (75, 137), (137, 96))], "white")
save(icon, (192, 192), RES / "drawable-xxxhdpi/icon.png")

banner = Image.new("RGB", (320 * K, 180 * K), GREEN)
d = ImageDraw.Draw(banner)
d.polygon([(x * K, y * K) for x, y in ((28, 62), (28, 118), (72, 90))], "white")
font = ImageFont.truetype(FONT, 32 * K)
d.text((92 * K, 88 * K), "TorrServer", "white", font, "ls")
d.text((92 * K, 126 * K), "Boost", "white", font, "ls")
save(banner, (320, 180), RES / "drawable-xhdpi/banner.png")

"""生成应用图标：assets/icon.png (1024) 与 assets/icon.ico。需要 Pillow。

    python3 assets/make_icon.py
"""
from pathlib import Path
from PIL import Image, ImageDraw, ImageFilter

S = 1024
HERE = Path(__file__).parent


def lerp(a, b, t):
    return tuple(round(x + (y - x) * t) for x, y in zip(a, b))


def main():
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))

    # macOS 图标网格：内容 824px，圆角约 185px
    m, r = 100, 185
    bg = Image.new("RGBA", (S, S))
    top, bottom = (246, 238, 218), (226, 205, 160)
    for y in range(S):
        ImageDraw.Draw(bg).line([(0, y), (S, y)], fill=lerp(top, bottom, y / S) + (255,))
    mask = Image.new("L", (S, S), 0)
    ImageDraw.Draw(mask).rounded_rectangle([m, m, S - m, S - m], r, fill=255)
    shadow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    ImageDraw.Draw(shadow).rounded_rectangle([m, m + 12, S - m, S - m + 12], r, fill=(0, 0, 0, 70))
    img.alpha_composite(shadow.filter(ImageFilter.GaussianBlur(18)))
    img.paste(bg, (0, 0), mask)

    d = ImageDraw.Draw(img)
    cx, top_y, bot_y = S // 2, 330, 720
    ink = (92, 70, 48, 255)
    page = (255, 252, 244, 255)
    edge = (200, 180, 140, 255)

    # 书页下方的阴影与厚度
    d.polygon([(cx, bot_y + 26), (232, bot_y - 4), (232, bot_y + 18), (cx, bot_y + 48), (S - 232, bot_y + 18), (S - 232, bot_y - 4)], fill=edge)
    # 左右两页（中间向下凹）
    left = [(cx, top_y + 30), (250, top_y - 10), (250, bot_y - 20), (cx, bot_y + 20)]
    right = [(cx, top_y + 30), (S - 250, top_y - 10), (S - 250, bot_y - 20), (cx, bot_y + 20)]
    d.polygon(left, fill=page, outline=ink, width=10)
    d.polygon(right, fill=page, outline=ink, width=10)
    d.line([(cx, top_y + 30), (cx, bot_y + 20)], fill=ink, width=10)

    # 文字行
    for i in range(6):
        t = 0.16 + i * 0.13
        y0 = top_y + (bot_y - top_y) * t
        for side in (-1, 1):
            x_in, x_out = cx + side * 40, cx + side * 225
            dip_in, dip_out = 30 * (1 - t) + 20 * t, -10 * (1 - t) - 20 * t
            if side == 1 and i == 5:
                x_out = cx + side * 150  # 段落最后一行短一点
            d.line([(x_in, y0 + dip_in), (x_out, y0 + dip_out)], fill=(120, 100, 80, 200), width=14)

    # 红色书签
    bx = S - 330
    d.polygon([(bx, top_y - 6), (bx + 56, top_y - 12), (bx + 56, top_y + 190), (bx + 28, top_y + 160), (bx, top_y + 196)], fill=(196, 64, 52, 255))

    img.save(HERE / "icon.png")
    img.save(HERE / "icon.ico", sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)])
    print("wrote", HERE / "icon.png", HERE / "icon.ico")


if __name__ == "__main__":
    main()

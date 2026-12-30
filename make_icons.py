"""从 SVG 源文件生成 RealConnect 的 PNG 与 Windows 多尺寸图标。"""

from pathlib import Path
import subprocess
import tempfile

from PIL import Image


def main():
    base = Path(__file__).resolve().parent
    icons = base / "src-tauri" / "icons"
    icons.mkdir(parents=True, exist_ok=True)

    # 使用项目已有的 Tauri CLI 渲染 SVG，避免维护两套图标绘制逻辑。
    with tempfile.TemporaryDirectory(prefix="realconnect-icon-") as output:
        subprocess.run(
            [
                "node",
                str(base / "node_modules" / "@tauri-apps" / "cli" / "tauri.js"),
                "icon",
                str(base / "ui" / "icon.svg"),
                "--png",
                "1024",
                "--output",
                output,
            ],
            cwd=base,
            check=True,
        )
        with Image.open(Path(output) / "1024x1024.png") as rendered:
            master = rendered.convert("RGBA")

    master.save(base / "ui" / "icon-src.png")
    master.save(icons / "icon.png")
    for name, size in [
        ("32x32.png", 32),
        ("128x128.png", 128),
        ("128x128@2x.png", 256),
        ("icon-512.png", 512),
    ]:
        master.resize((size, size), Image.Resampling.LANCZOS).save(icons / name)

    master.resize((256, 256), Image.Resampling.LANCZOS).save(
        icons / "icon.ico",
        sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
    )
    print("Icons written to", icons)


if __name__ == "__main__":
    main()

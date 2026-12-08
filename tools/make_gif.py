"""Turn the frames written by `cargo run --example record_demo` into docs/demo.gif and docs/thumb.png.

    python tools/make_gif.py <frames dir> [thumb frame number]

Frames are timed from frames.txt (name, seconds); runs of identical frames are merged, so the GIF
holds still while nothing changes. Needs Pillow.
"""
import sys
from pathlib import Path

from PIL import Image, ImageChops

ROOT = Path(__file__).resolve().parent.parent
WIDTH = 760  # the README column


def main(src: Path, thumb: int | None) -> None:
    rows = [l.split() for l in (src / "frames.txt").read_text().splitlines() if l.strip()]
    frames, times = [], []
    for name, t in rows:
        im = Image.open(src / name).convert("RGB")
        if im.width > WIDTH:
            im = im.resize((WIDTH, round(im.height * WIDTH / im.width)), Image.LANCZOS)
        frames.append(im)
        times.append(float(t))
    # durations from the capture times; the last frame holds for 2.5 s before the loop
    durs = [max(20, round((b - a) * 1000)) for a, b in zip(times, times[1:])] + [2500]
    out, outd = [], []
    for im, d in zip(frames, durs):
        if out and ImageChops.difference(out[-1], im).getbbox() is None:
            outd[-1] += d
        else:
            out.append(im)
            outd.append(d)
    pal = [im.quantize(colors=128, method=Image.Quantize.MEDIANCUT, dither=Image.Dither.NONE) for im in out]
    docs = ROOT / "docs"
    docs.mkdir(exist_ok=True)
    pal[0].save(docs / "demo.gif", save_all=True, append_images=pal[1:], duration=outd, loop=0, optimize=True, disposal=1)
    # the screenshot: the frame asked for, else the last
    Image.open(src / rows[thumb if thumb is not None else -1][0]).convert("RGB").save(docs / "thumb.png", optimize=True)
    print(f"{len(out)} distinct frames of {len(frames)}, {(docs / 'demo.gif').stat().st_size} bytes")


if __name__ == "__main__":
    main(Path(sys.argv[1]), int(sys.argv[2]) if len(sys.argv) > 2 else None)

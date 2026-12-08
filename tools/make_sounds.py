"""Synthesize barchat's notification sounds (no samples from anywhere else): short sine chimes with
a soft attack and an exponential decay, 16-bit mono 22050 Hz WAV.

    python tools/make_sounds.py        -> rust/assets/*.wav, one per kind of notification
"""
import math
import struct
import wave
from pathlib import Path

RATE = 22050
OUT = Path(__file__).resolve().parent.parent / "rust" / "assets"


def chime(notes, gap=0.09, length=0.35, volume=0.35):
    total = int(RATE * (gap * (len(notes) - 1) + length))
    buf = [0.0] * total
    for i, f in enumerate(notes):
        start = int(RATE * gap * i)
        for n in range(int(RATE * length)):
            t = n / RATE
            env = min(1.0, t / 0.006) * math.exp(-t * 9.0)
            s = math.sin(2 * math.pi * f * t) + 0.25 * math.sin(2 * math.pi * 2 * f * t)
            if start + n < total:
                buf[start + n] += volume * env * s / 1.25
    peak = max(1e-9, max(abs(x) for x in buf))
    scale = min(1.0, 0.9 / peak)
    return b"".join(struct.pack("<h", int(32767 * x * scale)) for x in buf)


def write(name, frames):
    OUT.mkdir(parents=True, exist_ok=True)
    tmp = OUT / (name + ".tmp")
    with wave.open(str(tmp), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(frames)
    tmp.replace(OUT / name)


if __name__ == "__main__":
    write("pm.wav", chime([659.25, 987.77]))            # E5 -> B5: a private message
    write("mention.wav", chime([783.99, 783.99, 1046.5], gap=0.07))  # G5 G5 C6: your name was said
    write("friend_request.wav", chime([1046.5, 1318.5, 1046.5, 1318.5], gap=0.08))  # C6 E6 C6 E6: a knock
    write("friend_online.wav", chime([523.25, 659.25, 783.99], volume=0.25))  # C5 E5 G5 up: a friend logged in
    write("friend_offline.wav", chime([783.99, 659.25, 523.25], volume=0.25))  # G5 E5 C5 down: went offline
    write("friend_playing.wav", chime([440.0, 880.0], gap=0.12, volume=0.25))  # A4 -> A5: started playing
    write("friend_status.wav", chime([587.33], length=0.3, volume=0.2))  # D5 alone: any other change
    print("wrote", OUT)

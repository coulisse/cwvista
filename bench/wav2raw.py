#!/usr/bin/env python3
"""WAV (float32 or int16, mono) -> raw S16_LE mono at the given rate, on stdout or file."""
import struct, sys, numpy as np
from scipy.signal import resample_poly
from math import gcd
src, rate, dst = sys.argv[1], int(sys.argv[2]), sys.argv[3]
d = open(src, "rb").read()
pos, fmt = 12, None
while pos + 8 <= len(d):
    cid, size = d[pos:pos+4], struct.unpack("<I", d[pos+4:pos+8])[0]
    body = d[pos+8:pos+8+size]
    if cid == b"fmt ": fmt = struct.unpack("<HHIIHH", body[:16])
    if cid == b"data": data = body; break
    pos += 8 + size + (size & 1)
tag, ch, sr, _, _, bits = fmt
a = np.frombuffer(data, "<f4" if tag == 3 else "<i2").astype(np.float64)
if tag != 3: a /= 32768
g = gcd(rate, sr)
a = resample_poly(a, rate // g, sr // g)
a = a / max(abs(a).max(), 1e-9) * 0.5
open(dst, "wb").write((a * 32767).astype("<i2").tobytes())
print(src, "tag", tag, "sr", sr, "->", len(a) / rate, "s", file=sys.stderr)

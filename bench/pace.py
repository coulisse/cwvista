#!/usr/bin/env python3
"""Feed a raw S16_LE 8000 Hz file to stdout at real-time speed (SPEED env = multiplier)."""
import sys, time, os
speed = float(os.environ.get("SPEED", "1"))
data = open(sys.argv[1], "rb").read()
step = 1600  # 100 ms
t0 = time.time()
for i in range(0, len(data), step):
    sys.stdout.buffer.write(data[i:i+step]); sys.stdout.buffer.flush()
    wait = t0 + (i + step) / 16000 / speed - time.time()
    if wait > 0: time.sleep(wait)

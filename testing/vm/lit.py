#!/usr/bin/env python3
# lit.py FILE.ppm — prints the fraction of pixels whose grey level is above 12% (a binary P6 from grim)
import sys

data = open(sys.argv[1], "rb").read()
fields, pos = [], 0
while len(fields) < 4:
    while data[pos : pos + 1].isspace():
        pos += 1
    if data[pos : pos + 1] == b"#":
        pos = data.index(b"\n", pos)
        continue
    end = pos
    while not data[end : end + 1].isspace():
        end += 1
    fields.append(data[pos:end])
    pos = end
pos += 1
if fields[0] != b"P6" or int(fields[3]) != 255:
    sys.exit("lit.py: not an 8-bit P6 ppm")
w, h = int(fields[1]), int(fields[2])
px = data[pos : pos + w * h * 3]
if w * h == 0 or len(px) != w * h * 3:
    sys.exit("lit.py: truncated ppm")
lit = sum(1 for i in range(0, len(px), 3) if 0.299 * px[i] + 0.587 * px[i + 1] + 0.114 * px[i + 2] > 0.12 * 255)
print(f"{lit / (w * h):.6f}")

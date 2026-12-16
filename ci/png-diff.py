#!/usr/bin/env python3
"""Compare two 8-bit RGBA PNGs of the same size, channel by channel (standard library only).

  ci/png-diff.py REFERENCE ACTUAL [--max-mean M] [--max-over-fraction F] [--over N]

Prints one line: the largest channel difference, the mean absolute difference over RGB, and the share of
pixels with a channel more than N levels (default 8) away. Exits 1 when the mean is above M or that share
is above F, and 2 when a file is not such a PNG or the sizes differ. Alpha is not compared.
"""
import struct
import sys
import zlib


def read(path):
    data = open(path, "rb").read()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError(f"{path}: not a PNG")
    at, idat, head = 8, b"", None
    while at < len(data):
        size, kind = struct.unpack(">I4s", data[at : at + 8])
        body = data[at + 8 : at + 8 + size]
        if kind == b"IHDR":
            head = struct.unpack(">IIBBBBB", body)
        elif kind == b"IDAT":
            idat += body
        at += 12 + size
    width, height, depth, colour, _, _, interlace = head
    if (depth, colour, interlace) != (8, 6, 0):
        raise ValueError(f"{path}: expected 8-bit RGBA, not interlaced")
    raw, stride, rows, prev = zlib.decompress(idat), width * 4, [], bytearray(width * 4)
    for y in range(height):
        kind = raw[y * (stride + 1)]
        row = bytearray(raw[y * (stride + 1) + 1 : (y + 1) * (stride + 1)])
        for x in range(stride):
            left = row[x - 4] if x >= 4 else 0
            up = prev[x]
            corner = prev[x - 4] if x >= 4 else 0
            if kind == 1:
                row[x] = (row[x] + left) & 255
            elif kind == 2:
                row[x] = (row[x] + up) & 255
            elif kind == 3:
                row[x] = (row[x] + (left + up) // 2) & 255
            elif kind == 4:
                p = left + up - corner
                a, b, c = abs(p - left), abs(p - up), abs(p - corner)
                row[x] = (row[x] + (left if a <= b and a <= c else up if b <= c else corner)) & 255
        rows.append(row)
        prev = row
    return width, height, b"".join(rows)


def main(argv):
    limits = {"--max-mean": None, "--max-over-fraction": None, "--over": 8.0}
    paths = []
    args = iter(argv)
    for arg in args:
        if arg in limits:
            limits[arg] = float(next(args))
        else:
            paths.append(arg)
    if len(paths) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    try:
        (w, h, want), (w2, h2, have) = read(paths[0]), read(paths[1])
    except (OSError, ValueError, zlib.error, struct.error, TypeError, StopIteration) as error:
        print(error, file=sys.stderr)
        return 2
    if (w, h) != (w2, h2):
        print(f"sizes differ: {w}x{h} and {w2}x{h2}", file=sys.stderr)
        return 2
    largest = total = over = 0
    for at in range(0, len(want), 4):
        worst = max(abs(want[at + c] - have[at + c]) for c in range(3))
        total += sum(abs(want[at + c] - have[at + c]) for c in range(3))
        largest = max(largest, worst)
        over += worst > limits["--over"]
    pixels = w * h
    mean, share = total / (pixels * 3), over / pixels
    print(f"max={largest} mean={mean:.3f} over{int(limits['--over'])}={share * 100:.2f}% ({over} of {pixels} px)")
    failed = (limits["--max-mean"] is not None and mean > limits["--max-mean"]) or (
        limits["--max-over-fraction"] is not None and share > limits["--max-over-fraction"]
    )
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

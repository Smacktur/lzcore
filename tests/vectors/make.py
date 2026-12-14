#!/usr/bin/env python3
"""Writes the test vector inputs, archives and SHA256SUMS.

The inputs are synthetic and deterministic. Archives are written by the lzcore binary given as the first argument;
regenerate them only when the format changes on purpose.
"""
import hashlib, os, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))


def rng(seed):
    x = seed
    while True:
        x ^= (x << 13) & 0xFFFFFFFFFFFFFFFF
        x ^= x >> 7
        x ^= (x << 17) & 0xFFFFFFFFFFFFFFFF
        yield x


def service_log(n, seed):
    r = rng(seed)
    t = 1_700_000_000
    levels = [b"INFO", b"INFO", b"INFO", b"WARN", b"ERROR"]
    out = []
    for _ in range(n):
        k = next(r)
        t += k % 3
        h, m, s = t // 3600 % 24, t // 60 % 60, t % 60
        ts = b"2023-11-14 %02d:%02d:%02d,%03d" % (h, m, s, k % 1000)
        lvl = levels[k % 5]
        node = b"10.0.%d.%d" % (k >> 8 & 3, k >> 12 & 31)
        blk = b"blk_%d" % (k >> 20 & 0xFFFFFFFF)
        kind = k >> 40 & 3
        if kind == 0:
            msg = b"Receiving block %s src: /%s:50010 dest: /%s:50010" % (blk, node, node)
        elif kind == 1:
            msg = b"PacketResponder %d for block %s terminating" % (k >> 50 & 3, blk)
        elif kind == 2:
            msg = b"Served block %s to /%s in %d ms" % (blk, node, k >> 33 & 1023)
        else:
            msg = b'{"user": "u%d", "path": "/api/v1/items/%d", "status": %d}' % (k >> 30 & 255, k >> 22 & 9999, 200 + (k >> 52 & 3) * 100)
        out.append(b"%s %s [worker-%d] %s\n" % (ts, lvl, k >> 60, msg))
    return b"".join(out)


# name -> (input bytes, compress flags)
VECTORS = {
    "empty": (b"", []),
    "one-line": (b"no newline at the end", []),
    "service": (service_log(3000, 1), []),
    "service-blocks": (service_log(3000, 2), ["--block", "0.05"]),
    "service-raw": (service_log(1000, 3), ["--raw"]),
    "service-max": (service_log(1000, 4), ["--max"]),
    "binary": (bytes(x & 255 for x, _ in zip(rng(5), range(4096))), []),
}


def main():
    lz = sys.argv[1]
    sums = []
    for name, (data, flags) in VECTORS.items():
        src = os.path.join(HERE, name + ".in")
        arc = os.path.join(HERE, name + ".lzc")
        open(src, "wb").write(data)
        subprocess.run([lz, "compress", *flags, "-t", "2", src, arc], check=True)
        open(os.path.join(HERE, name + ".flags"), "w").write(" ".join(flags) + "\n")
        for p in (src, arc):
            sums.append("%s  %s\n" % (hashlib.sha256(open(p, "rb").read()).hexdigest(), os.path.basename(p)))
    open(os.path.join(HERE, "SHA256SUMS"), "w").write("".join(sums))


if __name__ == "__main__":
    main()

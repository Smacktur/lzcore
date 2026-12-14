#!/usr/bin/env python3
"""Ratio, speed and memory of lzcore and general-purpose compressors on whole files.

Usage: python3 bench/ratio.py --lzcore PATH [--data DIR] [--name NAME] [--threads N]
                              [--tools lzcore,zstd19,...] [--tmp DIR] [System or file ...]

Every output is decompressed and compared byte for byte with the input. Rows are written to
results/NAME.json as they finish; a rerun skips rows that are already there and passed.
"""
import argparse, hashlib, json, math, os, platform, re, shutil, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
LOGHUB = ['Android', 'Apache', 'BGL', 'Hadoop', 'HDFS', 'HealthApp', 'HPC', 'Linux', 'Mac', 'OpenSSH',
          'OpenStack', 'Proxifier', 'Spark', 'Zookeeper']
BROTLI_MAX = 1 << 30  # brotli -q 11 runs at about 1 MB/s; larger files are skipped

# key: (label, compress argv, decompress argv); {lz} {src} {dst} {out} {th} are filled in.
# None as dst/out in argv means stdout goes to that file.
TOOLS = {
    'lzcore': ('lzcore', ['{lz}', 'c', '{src}', '{dst}', '-t', '{th}'], ['{lz}', 'd', '{dst}', '{out}', '-t', '{th}']),
    'lzcore_max': ('lzcore --max', ['{lz}', 'c', '{src}', '{dst}', '-t', '{th}', '--max'],
                   ['{lz}', 'd', '{dst}', '{out}', '-t', '{th}']),
    'zstd19': ('zstd -19 --long=27', ['zstd', '-q', '-19', '--long=27', '-T{th}', '-c', '{src}'],
               ['zstd', '-q', '-d', '--long=27', '-c', '{dst}']),
    'zstd3': ('zstd -3', ['zstd', '-q', '-3', '-T{th}', '-c', '{src}'], ['zstd', '-q', '-d', '-c', '{dst}']),
    'xz': ('xz -9e', ['xz', '-9e', '-T{th}', '-c', '{src}'], ['xz', '-d', '-T{th}', '-c', '{dst}']),
    'brotli': ('brotli -q 11 -w 24', ['brotli', '-q', '11', '-w', '24', '-c', '{src}'], ['brotli', '-d', '-c', '{dst}']),
}


def sh(cmd):
    try:
        return subprocess.run(cmd, shell=True, capture_output=True, text=True).stdout.strip()
    except OSError:
        return ''


def machine(threads):
    if sys.platform == 'darwin':
        cpu = sh('sysctl -n machdep.cpu.brand_string')
        mem = int(sh('sysctl -n hw.memsize') or 0) >> 30
    else:
        cpu = next((l.split(':', 1)[1].strip() for l in open('/proc/cpuinfo') if l.startswith('model name')), '')
        mem = next((int(l.split()[1]) >> 20 for l in open('/proc/meminfo') if l.startswith('MemTotal')), 0)
    return dict(cpu=cpu, cores=os.cpu_count(), mem_gb=mem, os=platform.platform(), threads=threads)


def versions(lz):
    v = dict(lzcore=sh(f"'{lz}' --version").replace('lzcore ', '', 1))
    commit = sh(f"git -C '{os.path.dirname(os.path.realpath(lz))}' rev-parse --short HEAD 2>/dev/null")
    if commit:
        dirty = sh(f"git -C '{os.path.dirname(os.path.realpath(lz))}' status --porcelain -uno 2>/dev/null")
        v['lzcore_commit'] = commit + ('-dirty' if dirty else '')
    m = re.search(r'v\d+\.\d+\.\d+', sh('zstd --version'))
    v['zstd'] = m.group(0) if m else None
    v['xz'] = (sh('xz --version').splitlines() or [None])[0]
    v['brotli'] = sh('brotli --version') or None
    return v


TIME = (['/usr/bin/time', '-l'] if sys.platform == 'darwin' else ['/usr/bin/time', '-v']) \
    if os.path.exists('/usr/bin/time') else []


def peak_mb(stderr):
    for l in stderr.splitlines():
        if 'maximum resident set size' in l:      # macOS: bytes
            return int(l.split()[0]) >> 20
        if 'Maximum resident set size' in l:      # GNU time: KB
            return int(l.split()[-1]) >> 10
    return None


def timed(argv, stdout_path=None):
    t = time.perf_counter()
    if stdout_path:
        with open(stdout_path, 'wb') as o:
            r = subprocess.run(TIME + argv, stdout=o, stderr=subprocess.PIPE, text=False)
    else:
        r = subprocess.run(TIME + argv, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    dt = time.perf_counter() - t
    err = r.stderr.decode(errors='replace')
    return dt, r.returncode, err, peak_mb(err)


def same(a, b):
    if os.path.getsize(a) != os.path.getsize(b):
        return False
    with open(a, 'rb') as fa, open(b, 'rb') as fb:
        while True:
            x, y = fa.read(1 << 24), fb.read(1 << 24)
            if x != y:
                return False
            if not x:
                return True


def sha256(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for b in iter(lambda: f.read(1 << 24), b''):
            h.update(b)
    return h.hexdigest()


def measure(key, src, lz, th, tmp):
    label, c, d = TOOLS[key]
    dst, out = os.path.join(tmp, 'archive'), os.path.join(tmp, 'restored')
    fill = lambda argv: [x.format(lz=lz, src=src, dst=dst, out=out, th=th) for x in argv]
    to_file = 'lzcore' not in key
    try:
        enc, rc, err, rss_c = timed(fill(c), dst if to_file else None)
        if rc:
            return dict(tool=label, ok=False, error=err[-300:])
        size = os.path.getsize(dst)
        digest = sha256(dst) if 'lzcore' in key else None
        dec, rc, err, rss_d = timed(fill(d), out if to_file else None)
        ok = rc == 0 and same(src, out)
        row = dict(tool=label, size=size, enc_s=round(enc, 3), dec_s=round(dec, 3),
                   rss_c_mb=rss_c, rss_d_mb=rss_d, ok=ok)
        if digest:
            row['sha256'] = digest
        return row
    finally:
        for p in (dst, out):
            if os.path.exists(p):
                os.remove(p)


def inputs(args):
    out = []
    for x in args.files or LOGHUB:
        p = x if os.path.isfile(x) else os.path.join(args.data, x, f'{x}.log')
        name = x if not os.path.isfile(x) else os.path.splitext(os.path.basename(x))[0]
        out.append((name, os.path.realpath(p)))
    return out


def tsv_rows(path):
    """Rows of competitors/denum_logshrink.sh output in the json row shape."""
    out = []
    for line in open(path):
        s, tool, mode, raw, size, secs, rss, chk = line.rstrip('\n').split('\t')
        if tool == 'Denum':
            tool = 'Denum (100k lines)' if mode == 'chunk 100000' else 'Denum (whole file)'
        out.append(dict(file=s, raw=int(raw), tool=tool, size=int(size), enc_s=float(secs or 0) or None, dec_s=None,
                        rss_c_mb=int(rss) >> 10 if rss else None, rss_d_mb=None,
                        ok=None if chk == 'not checked' else chk.startswith('lossless'), check=chk))
    return out


def geo(xs):
    return math.exp(sum(map(math.log, xs)) / len(xs)) if xs else None


def write_md(res, path):
    rows, m, v = res['rows'], res['machine'], res['versions']
    tools = [t for t in [TOOLS[k][0] for k in TOOLS] if any(r['tool'] == t for r in rows)]
    files = sorted({r['file'] for r in rows}, key=lambda f: next(r['raw'] for r in rows if r['file'] == f))
    get = {(r['file'], r['tool']): r for r in rows if r.get('ok')}
    L = [f"# Compression ratio on whole files", '',
         f"{m['cpu']}, {m['cores']} cores, {m['mem_gb']} GB, {m['os']}. Threads: {m['threads']} "
         f"(brotli single thread). lzcore {v.get('lzcore')}"
         + (f" ({v['lzcore_commit']})" if v.get('lzcore_commit') else '')
         + f"; zstd {v.get('zstd')}; {v.get('xz')}; {v.get('brotli')}.", '',
         'Ratio = input size / output size. Every output was decompressed and compared byte for byte.', '',
         '| File | MB | ' + ' | '.join(f'`{t}`' for t in tools) + ' |',
         '|---|---:|' + '---:|' * len(tools)]
    for f in files:
        raw = next(r['raw'] for r in rows if r['file'] == f)
        cells = [f"{raw / get[f, t]['size']:.2f}" if (f, t) in get else '-' for t in tools]
        L.append(f'| {f} | {raw / 1e6:.1f} | ' + ' | '.join(cells) + ' |')
    common = [f for f in files if all((f, t) in get for t in tools)]
    if common:
        cells = [f"{geo([get[f, t]['raw'] / get[f, t]['size'] for f in common]):.2f}" for t in tools]
        L.append(f'| geometric mean ({len(common)} files) | | ' + ' | '.join(cells) + ' |')
    L += ['', 'Speed in MB/s of input (wall time), geometric mean over the files each tool ran on; '
          'peak RSS is the largest over those files.', '',
          '| Tool | Files | Compress MB/s | Decompress MB/s | Peak RSS compress, MB | Peak RSS decompress, MB |',
          '|---|---:|---:|---:|---:|---:|']
    for t in tools:
        rs = [r for r in get.values() if r['tool'] == t]
        c = geo([r['raw'] / 1e6 / max(r['enc_s'], 1e-3) for r in rs])
        d = geo([r['raw'] / 1e6 / max(r['dec_s'], 1e-3) for r in rs])
        rc = max((r['rss_c_mb'] or 0 for r in rs), default=0) or '-'
        rd = max((r['rss_d_mb'] or 0 for r in rs), default=0) or '-'
        L.append(f'| `{t}` | {len(rs)} | {c:.1f} | {d:.1f} | {rc} | {rd} |')
    bad = [f"{r['file']} {r['tool']}" for r in rows if not r.get('ok')]
    if bad:
        L += ['', 'Failed or not lossless: ' + ', '.join(bad) + '.']
    open(path, 'w').write('\n'.join(L) + '\n')


def main():
    ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    ap.add_argument('files', nargs='*', help='Loghub system names under --data, or paths (default: 14 Loghub systems)')
    ap.add_argument('--lzcore', required=True)
    ap.add_argument('--data', default=os.path.join(HERE, 'data'))
    ap.add_argument('--name', default='ratio')
    ap.add_argument('--results', default=os.path.join(HERE, 'results'))
    ap.add_argument('--threads', type=int, default=min(8, os.cpu_count() or 1))
    ap.add_argument('--tools', default=','.join(TOOLS))
    ap.add_argument('--tmp', default=None, help='scratch directory for archives (needs 2x the largest file)')
    a = ap.parse_args()
    lz = os.path.abspath(a.lzcore)
    keys = [k for k in a.tools.split(',') if k]
    for k in keys:
        if k not in TOOLS:
            sys.exit(f'unknown tool {k}; known: {",".join(TOOLS)}')
    os.makedirs(a.results, exist_ok=True)
    path = os.path.join(a.results, a.name)
    res = json.load(open(path + '.json')) if os.path.exists(path + '.json') else {}
    res.setdefault('machine', machine(a.threads))
    res.setdefault('versions', versions(lz))
    res.setdefault('date', time.strftime('%Y-%m-%d'))
    res.setdefault('rows', [])
    done = {(r['file'], r['tool']) for r in res['rows'] if r.get('ok')}
    tmp = tempfile.mkdtemp(dir=a.tmp)
    try:
        for name, src in inputs(a):
            if not os.path.exists(src):
                print('missing', src, file=sys.stderr)
                continue
            raw = os.path.getsize(src)
            for k in keys:
                label, argv = TOOLS[k][0], TOOLS[k][1]
                if (name, label) in done:
                    continue
                if 'lzcore' not in k and not shutil.which(argv[0]):
                    print(f'skip {label}: not installed', file=sys.stderr)
                    continue
                if k == 'brotli' and raw > BROTLI_MAX:
                    continue
                row = dict(file=name, raw=raw, **measure(k, src, lz, a.threads, tmp))
                res['rows'] = [r for r in res['rows'] if (r['file'], r['tool']) != (name, label)] + [row]
                json.dump(res, open(path + '.json', 'w'), indent=1)
                print(f"{name:12s} {label:20s} {row.get('size', 0):>12} ratio {raw / max(row.get('size', 1), 1):8.2f} "
                      f"c {row.get('enc_s')} s d {row.get('dec_s')} s ok {row['ok']}", flush=True)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    write_md(res, path + '.md')


if __name__ == '__main__':
    main()

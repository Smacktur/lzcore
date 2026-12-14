#!/usr/bin/env python3
"""CLP 0.14.1 on whole files, in docker: size, compression and extraction time, byte-for-byte check.

Usage: python3 bench/competitors/clp/clp_bench.py [--data DIR] [--name clp] [--level 19] [--jobs 2] [System ...]
Needs: docker build -t lzcore-bench-clp:0.14.1 bench/competitors/clp

Writes results/NAME.json in the row shape of bench/ratio.py (tool "CLP -19"), resumable.
size = everything CLP writes to its output directory; size_data = the same without metadata.db (SQLite,
mostly empty pages on small inputs). Times are measured inside the container.
"""
import argparse, json, os, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))
BENCH = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, BENCH)
from ratio import LOGHUB, machine  # noqa: E402

IMAGE = 'lzcore-bench-clp:0.14.1'
INNER = r'''
set -e
cd /tmp
s=$(date +%s.%N)
clp c --compression-level "$LEVEL" --remove-path-prefix /in out "/in/$F" >/dev/null 2>&1
e=$(date +%s.%N)
clp x out rest >/dev/null 2>&1
x=$(date +%s.%N)
total=$(find out -type f -printf "%s\n" | awk '{s+=$1} END {print s}')
meta=$(find out -type f -name "metadata.db" -printf "%s\n" | awk '{s+=$1} END {print s+0}')
ok=false; cmp -s "/in/$F" "rest/$F" && ok=true
echo "{\"total\": $total, \"meta\": $meta, \"enc_s\": $(python3 -c "print($e - $s)"), \"dec_s\": $(python3 -c "print($x - $e)"), \"ok\": $ok}"
'''


def run(name, src, level):
    d, f = os.path.dirname(src), os.path.basename(src)
    r = subprocess.run(['docker', 'run', '--rm', '-e', f'F={f}', '-e', f'LEVEL={level}', '-v', f'{d}:/in:ro',
                        IMAGE, 'bash', '-c', INNER], capture_output=True, text=True)
    raw = os.path.getsize(src)
    try:
        j = json.loads(r.stdout.strip().splitlines()[-1])
    except (IndexError, ValueError):
        return dict(file=name, raw=raw, tool=f'CLP -{level}', ok=False, error=r.stderr[-300:])
    return dict(file=name, raw=raw, tool=f'CLP -{level}', size=j['total'], size_data=j['total'] - j['meta'],
                enc_s=round(j['enc_s'], 3), dec_s=round(j['dec_s'], 3), rss_c_mb=None, rss_d_mb=None, ok=j['ok'])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('files', nargs='*')
    ap.add_argument('--data', default=os.path.join(BENCH, 'data'))
    ap.add_argument('--name', default='clp')
    ap.add_argument('--results', default=os.path.join(BENCH, 'results'))
    ap.add_argument('--level', type=int, default=19)
    ap.add_argument('--jobs', type=int, default=2)
    a = ap.parse_args()
    os.makedirs(a.results, exist_ok=True)
    path = os.path.join(a.results, a.name + '.json')
    res = json.load(open(path)) if os.path.exists(path) else {}
    res.setdefault('machine', machine(1))
    res.setdefault('versions', dict(clp='0.14.1'))
    res.setdefault('date', time.strftime('%Y-%m-%d'))
    res.setdefault('rows', [])
    tool = f'CLP -{a.level}'
    done = {r['file'] for r in res['rows'] if r.get('ok') and r['tool'] == tool}
    # docker can not follow symlinks out of the mounted directory
    work = [(n, os.path.realpath(os.path.join(a.data, n, f'{n}.log'))) for n in (a.files or LOGHUB) if n not in done]
    work = [w for w in work if os.path.exists(w[1])]
    with ThreadPoolExecutor(a.jobs) as ex:
        for row in ex.map(lambda w: run(w[0], w[1], a.level), sorted(work, key=lambda w: -os.path.getsize(w[1]))):
            res['rows'] = [r for r in res['rows'] if (r['file'], r['tool']) != (row['file'], tool)] + [row]
            json.dump(res, open(path, 'w'), indent=1)
            print(f"{row['file']:12s} {row.get('size', 0):>12} ratio {row['raw'] / max(row.get('size', 1), 1):7.2f} "
                  f"c {row.get('enc_s')} s ok {row['ok']}", flush=True)


if __name__ == '__main__':
    main()

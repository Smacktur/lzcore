#!/usr/bin/env python3
"""Search head to head: lzcore grep, CLP clg (docker), zstd -dc | rg.

Usage: python3 bench/competitors/search.py --lzcore PATH [--data DIR] [--work DIR] [--runs 2] [--threads N]
                                           [--no-clp] [--loggrep FILE.jsonl ...] [--out results/search.json]

Builds the archives in --work if they are missing (lzcore default settings, zstd -19, CLP level 19), then runs
every query with every tool. Times are wall seconds, best of --runs, warm cache; CLP times include `docker run`
(reported once as docker_noop_s). Every count is checked against rg on the raw file: `rg -F -c` for plain
queries, `rg -F` plus a time filter in Python for windows. --loggrep merges the JSON lines of
competitors/loggrep/loggrep_bench.py.
"""
import argparse, calendar, datetime, json, os, shutil, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
BENCH = os.path.dirname(HERE)
sys.path.insert(0, BENCH)
from ratio import machine, versions  # noqa: E402

CLP_IMAGE = 'lzcore-bench-clp:0.14.1'
# time field of each file: "hdfs" = "yyMMdd HHmmss" in fields 1-2, "epoch2" = epoch seconds in field 2
FILES = {'HDFS': 'hdfs', 'BGL': 'epoch2', 'Thunderbird1G': 'epoch2'}
QUERIES = [
    ('HDFS', 'rare id', 'blk_-64624406329182544 ', None, None),
    ('HDFS', 'word', 'WARN', None, None),
    ('HDFS', '1 hour', '', '2008-11-10 10:00:00', '2008-11-10 10:59:59'),
    ('HDFS', 'id + 1 hour', 'blk_-64624406329182544 ', '2008-11-11 04:00:00', '2008-11-11 05:00:00'),
    ('BGL', 'rare id', 'core.24535', None, None),
    ('BGL', 'word', 'FATAL', None, None),
    ('BGL', '1 hour', '', '2005-07-03 20:00:00', '2005-07-03 20:59:59'),
    ('BGL', 'id + 1 hour', 'core.24535', '2005-06-30 00:00:00', '2005-06-30 01:00:00'),
    ('Thunderbird1G', 'rare id', 'ntpd[2259]', None, None),
    ('Thunderbird1G', 'word', 'error', None, None),
    ('Thunderbird1G', '1 hour', '', '2005-11-14 02:00:00', '2005-11-14 02:59:59'),
    ('Thunderbird1G', 'id + 1 hour', 'ntpd[2259]', '2005-11-09 20:00:00', '2005-11-09 21:00:00'),
]


def run(cmd, shell=False):
    t = time.perf_counter()
    r = subprocess.run(cmd, shell=shell, capture_output=True)
    return time.perf_counter() - t, r


def best(fn, runs):
    out = None
    for _ in range(runs):
        t, n = fn()
        if t is not None and (out is None or t < out[0]):
            out = (t, n)
    return out


def epoch(s, fmt='%Y-%m-%d %H:%M:%S'):
    return calendar.timegm(datetime.datetime.strptime(s, fmt).timetuple())


def truth(raw, kind, pattern, lo, hi):
    if lo is None:
        r = subprocess.run(['rg', '--no-config', '-a', '-F', '-c', '--', pattern, raw], capture_output=True)
        return int(r.stdout or 0)
    lo, hi = epoch(lo), epoch(hi)
    n = 0
    p = subprocess.Popen(['rg', '--no-config', '-a', '-F', '--no-line-number', '--', pattern, raw],
                         stdout=subprocess.PIPE)
    for line in p.stdout:
        x = line.split(b' ', 3)
        try:
            t = int(x[1]) if kind == 'epoch2' else epoch((x[0] + x[1]).decode(), '%y%m%d%H%M%S')
        except (ValueError, IndexError):
            continue
        n += lo <= t <= hi
    p.wait()
    return n


def dir_size(d):
    return sum(os.path.getsize(os.path.join(r, f)) for r, _, fs in os.walk(d) for f in fs)


def build(name, raw, work, lz, th, clp):
    sizes = {}
    a = os.path.join(work, name + '.lzc')
    if not os.path.exists(a):
        subprocess.run([lz, 'c', raw, a + '.part', '-t', str(th)], check=True)
        os.replace(a + '.part', a)
    sizes['lzcore'] = os.path.getsize(a)
    z = os.path.join(work, name + '.zst')
    if not os.path.exists(z):
        subprocess.run(['zstd', '-q', '-19', f'-T{th}', raw, '-o', z + '.part'], check=True)
        os.replace(z + '.part', z)
    sizes['zstd_rg'] = os.path.getsize(z)
    if clp:
        c = os.path.join(work, name + '.clp')
        if not os.path.isdir(os.path.join(c, 'arch')):
            shutil.rmtree(c, ignore_errors=True)
            os.makedirs(c)
            subprocess.run(['docker', 'run', '--rm', '-v', f'{os.path.dirname(raw)}:/in:ro', '-v', f'{c}:/a', CLP_IMAGE,
                            'clp', 'c', '--compression-level', '19', '--remove-path-prefix', '/in', '/a/arch',
                            '/in/' + os.path.basename(raw)], check=True, capture_output=True)
        sizes['clp'] = dir_size(os.path.join(c, 'arch'))
    return sizes


def q_lz(lz, th, arc, pattern, lo, hi):
    cmd = [lz, 'grep', arc, pattern, '-t', str(th)]
    if lo:
        cmd += ['--from', lo, '--to', hi]
    t, r = run(cmd)
    return t, r.stdout.count(b'\n')


def q_clp(c, pattern, lo, hi):
    cmd = ['docker', 'run', '--rm', '-v', f'{c}:/a:ro', CLP_IMAGE, 'clg', '/a/arch', pattern or '*']
    if lo:
        cmd += ['--tge', str(epoch(lo) * 1000), '--tle', str(epoch(hi) * 1000 + 999)]
    t, r = run(cmd)
    return t, r.stdout.count(b'\n')


def q_zst(z, pattern, lo, hi):
    if lo:
        return None, None
    t, r = run(['sh', '-c', 'zstd -q -dc "$1" | rg --no-config -a -F -c -- "$2"', 'sh', z, pattern])
    return t, int(r.stdout or 0)


def merge_loggrep(res, paths):
    rows = {(q['file'], q['pattern']): q for q in res['queries'] if q['window'] == [None, None]}
    for p in paths:
        for line in open(p):
            j = json.loads(line)
            if j['kind'] == 'compress':
                res['archives'].append(dict(file=j['name'], raw=j['raw_bytes'], tool='loggrep', size=j['archive_bytes'],
                                            enc_s=j['wall_s'], block_mb=j['block_mb'], threads=j['threads']))
                continue
            cell = dict(s=round(j['wall_s'], 3), lines=j['count'], ok=j.get('match_rg'))
            q = rows.get((j['name'], j['query']))
            if q is None:
                q = dict(file=j['name'], query='loggrep: ' + j['query'], pattern=j['query'], window=[None, None],
                         truth=j.get('rg_count'), results={})
                res['queries'].append(q)
            q['results']['loggrep'] = cell


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--lzcore', required=True)
    ap.add_argument('--data', default=os.path.join(BENCH, 'data'))
    ap.add_argument('--work', default=os.path.join(BENCH, 'work', 'search'))
    ap.add_argument('--out', default=os.path.join(BENCH, 'results', 'search.json'))
    ap.add_argument('--runs', type=int, default=2)
    ap.add_argument('--threads', type=int, default=os.cpu_count())
    ap.add_argument('--no-clp', action='store_true')
    ap.add_argument('--loggrep', nargs='*', default=[])
    a = ap.parse_args()
    lz = os.path.abspath(a.lzcore)
    os.makedirs(a.work, exist_ok=True)
    os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
    work = os.path.realpath(a.work)
    res = dict(machine=machine(a.threads), versions=dict(versions(lz), clp=None if a.no_clp else '0.14.1'),
               date=time.strftime('%Y-%m-%d'), runs=a.runs, archives=[], queries=[])
    clp = not a.no_clp
    if clp:
        res['docker_noop_s'] = round(best(lambda: (run(['docker', 'run', '--rm', CLP_IMAGE, 'true'])[0], 0), a.runs)[0], 3)
    for name, kind in FILES.items():
        raw = os.path.realpath(os.path.join(a.data, name, f'{name}.log'))
        if not os.path.exists(raw):
            print('missing', raw, file=sys.stderr)
            continue
        sizes = build(name, raw, work, lz, a.threads, clp)
        n = os.path.getsize(raw)
        res['archives'] += [dict(file=name, raw=n, tool=t, size=s) for t, s in sizes.items()]
        for f, label, pattern, lo, hi in QUERIES:
            if f != name:
                continue
            q = dict(file=name, query=label, pattern=pattern, window=[lo, hi], truth=truth(raw, kind, pattern, lo, hi),
                     results={})
            fns = {'lzcore': lambda: q_lz(lz, a.threads, os.path.join(work, name + '.lzc'), pattern, lo, hi),
                   'zstd_rg': lambda: q_zst(os.path.join(work, name + '.zst'), pattern, lo, hi)}
            if clp:
                fns['clp'] = lambda: q_clp(os.path.join(work, name + '.clp'), pattern, lo, hi)
            for tool, fn in fns.items():
                b = best(fn, a.runs)
                if b:
                    q['results'][tool] = dict(s=round(b[0], 3), lines=b[1], ok=b[1] == q['truth'])
            res['queries'].append(q)
            print(json.dumps(q), flush=True)
    merge_loggrep(res, a.loggrep)
    json.dump(res, open(a.out, 'w'), indent=1)


if __name__ == '__main__':
    main()

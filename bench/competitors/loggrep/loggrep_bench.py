"""LogGrep (EuroSys'23) on whole log files: compression ratio, compression time, query latency.

Usage:
  python3 bench/competitors/loggrep/loggrep_bench.py --name HDFS --input /abs/HDFS.log \
      [--threads 4] [--block-mb 64] [--runs 2] [--no-rg] [--skip-compress] -q "error and blk_8846" -q WARN ...
Needs:  docker image lzcore-bench-loggrep:a9478ff   (docker build -t lzcore-bench-loggrep:a9478ff bench/competitors/loggrep)
        rg on the host (for the match-count check)
Prints JSON lines: one "compress" record, then one "query" record per query.

What it does, the way the authors' largeTest.py does it:
  1. split the file on line boundaries into ceil(size / 64 MiB) equal blocks (split -n l/N), not timed.
     Equal blocks, not 64 MiB + tail: thulr_cmdline segfaults on a tiny tail block (seen: 11 lines);
  2. compress every block with `THULR -I <block> -O <block>.zip -P T -Z zip`, `--threads` blocks at a time
     (the authors use 4), timed as wall time of the whole step; also reports the sum of per-block times;
  3. archive size = sum of all output files;
     thulr_cmdline prints its timing block twice (after loading and after searching): the last one is used.
  4. each query: `thulr_cmdline <dir> "<query>"`, one warm-up run, then best of `--runs` wall times
     (measured inside the container, without docker start-up). Also reports LogGrep's own
     LogMetaTime + SearchTotalTime, which is what the paper calls query latency.
     thulr_cmdline counts every match but prints at most 200 lines (MAX_MATERIAL_SIZE).
  5. match count checked against rg on the raw file: "A and B" -> rg -F A | rg -cF B.
Blocks and archives live in the docker volume `loggrep-work` (native Linux fs, not the macOS bind mount).
"""
import argparse, json, os, re, subprocess, sys

IMAGE = 'lzcore-bench-loggrep:a9478ff'
VOLUME = 'loggrep-work'

COMPRESS = r'''
set -e
W=/work/$NAME; rm -rf $W; mkdir -p $W/blocks $W/zip
sz=$(stat -c %s /in/$F); n=$(( (sz + BLOCK_MB*1048576 - 1) / (BLOCK_MB*1048576) ))
cd $W/blocks && split -n l/$n -d -a 4 --additional-suffix=.log /in/$F ''
nblocks=$(ls $W/blocks | wc -l)
cd /LogGrep/compression
one() { s=$(date +%s.%N); ./THULR -I $W/blocks/$1 -O $W/zip/$1.zip -P T -Z zip >/dev/null 2>&1 || echo "FAIL $1" >&2; e=$(date +%s.%N); echo "$s $e" > $W/zip/../t_$1; }
export -f one; export W
s=$(date +%s.%N)
ls $W/blocks | xargs -P $THREADS -I{} bash -c 'one {}'
e=$(date +%s.%N)
accum=$(cat $W/t_* | awk '{s+=$2-$1} END {printf "%.3f", s}')
rm -f $W/t_*
size=$(find $W/zip -type f -printf "%s\n" | awk '{s+=$1} END {print s}')
nzip=$(ls $W/zip | wc -l)
echo "{\"wall_s\": $(awk "BEGIN{printf \"%.3f\", $e-$s}"), \"accum_s\": $accum, \"archive_bytes\": $size, \"blocks\": $nblocks, \"zips\": $nzip}"
'''

QUERY = r'''
cd /LogGrep/cmdline_loggrep
for i in $(seq 0 $RUNS); do
  s=$(date +%s.%N); ./thulr_cmdline /work/$NAME/zip "$Q" > /tmp/out.txt 2>&1; rc=$?; e=$(date +%s.%N)
  echo "RUN $i $rc $(awk "BEGIN{printf \"%.4f\", $e-$s}") $(awk '/^LogMetaTime:/{v=$2} END{print v}' /tmp/out.txt) $(awk '/^SearchTotalTime:/{v=$2} END{print v}' /tmp/out.txt) $(awk '/^SearchTotalEntriesNum:/{v=$2} END{print v}' /tmp/out.txt) $(grep -ac . /tmp/out.txt)"
done
'''


def docker(args_env, script, in_dir=None):
    cmd = ['docker', 'run', '--rm', '-v', f'{VOLUME}:/work']
    if in_dir:
        cmd += ['-v', f'{in_dir}:/in:ro']
    for k, v in args_env.items():
        cmd += ['-e', f'{k}={v}']
    cmd += [IMAGE, 'bash', '-c', script]
    p = subprocess.run(cmd, capture_output=True, text=True)
    if p.returncode != 0:
        sys.exit(f'docker failed: {p.stderr[-2000:]}')
    return p.stdout, p.stderr


def rg_count(path, query):
    """LogGrep 'A and B' -> lines containing every term (fixed strings, case-sensitive)."""
    if re.search(r'\s(or|OR|not|NOT)\s', query):
        return None
    terms = [t.strip() for t in re.split(r'\s+and\s+', query)]
    procs, prev = [], None
    for i, t in enumerate(terms):
        last = i == len(terms) - 1
        args = ['rg', '--no-config', '-a', '-F'] + (['-c'] if last else []) + ['--', t] + ([path] if i == 0 else [])
        p = subprocess.Popen(args, stdin=prev.stdout if prev else None, stdout=subprocess.PIPE)
        if prev:
            prev.stdout.close()
        procs.append(p)
        prev = p
    out = prev.communicate()[0].decode().strip()
    for p in procs:
        p.wait()
    return int(out or 0)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--name', required=True)
    ap.add_argument('--input', required=True)
    ap.add_argument('--threads', type=int, default=4)
    ap.add_argument('--block-mb', type=int, default=64)
    ap.add_argument('--runs', type=int, default=2)
    ap.add_argument('-q', '--query', action='append', default=[])
    ap.add_argument('--no-rg', action='store_true')
    ap.add_argument('--skip-compress', action='store_true', help='reuse the archive already in the volume')
    a = ap.parse_args()
    path = os.path.realpath(a.input)
    raw = os.path.getsize(path)

    if not a.skip_compress:
        out, err = docker(dict(NAME=a.name, F=os.path.basename(path), BLOCK_MB=a.block_mb, THREADS=a.threads),
                          COMPRESS, os.path.dirname(path))
        r = json.loads(out.strip().splitlines()[-1])
        r.update(kind='compress', name=a.name, raw_bytes=raw, threads=a.threads, block_mb=a.block_mb,
                 ratio=round(raw / r['archive_bytes'], 2), mbs=round(raw / r['wall_s'] / 1e6, 2),
                 failures=[l for l in err.splitlines() if l.startswith('FAIL')])
        print(json.dumps(r), flush=True)

    for q in a.query:
        out, _ = docker(dict(NAME=a.name, Q=q, RUNS=a.runs), QUERY)
        runs = []
        for line in out.splitlines():
            if line.startswith('RUN '):
                f = line.split()
                runs.append(dict(i=int(f[1]), rc=int(f[2]), wall=float(f[3]),
                                 meta=float(f[4]) if len(f) > 4 and f[4] else None,
                                 search=float(f[5]) if len(f) > 5 and f[5] else None,
                                 count=int(f[6]) if len(f) > 6 and f[6] else None,
                                 out_lines=int(f[7]) if len(f) > 7 else None))
        timed = [r for r in runs if r['i'] > 0] or runs
        best = min(timed, key=lambda r: r['wall'])
        rec = dict(kind='query', name=a.name, query=q, count=best['count'], wall_s=best['wall'],
                   loggrep_latency_s=round((best['meta'] or 0) + (best['search'] or 0), 4),
                   rc=best['rc'], all_walls=[r['wall'] for r in runs],
                   counts=sorted({r['count'] for r in runs}, key=str))
        if not a.no_rg:
            rec['rg_count'] = rg_count(path, q)
            rec['match_rg'] = rec['rg_count'] == rec['count']
        print(json.dumps(rec), flush=True)


if __name__ == '__main__':
    main()

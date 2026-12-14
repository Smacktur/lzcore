#!/usr/bin/env python3
"""SVG figures from the results json of ratio.py, clp_bench.py, denum_logshrink (imported) and search.py.

Usage: python3 bench/plot.py [--ratio A.json B.json ...] [--speed A.json] [--search S.json]
                             [--published bench/published.json] [--out bench/figures]

--ratio files (json, or the .tsv of competitors/denum_logshrink.sh) are merged for the per-system figure.
--speed files (default: the first --ratio file) must come from one machine; they feed the ratio-speed figure.
"""
import argparse, json, math, os, sys

import matplotlib
matplotlib.use('Agg')
import matplotlib.pyplot as plt  # noqa: E402
from matplotlib.ticker import FuncFormatter  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from ratio import tsv_rows  # noqa: E402
LAB = os.path.join(HERE, 'results', 'lab')
INK, INK2, GRID, SURFACE = '#0b0b0b', '#52514e', '#e4e3df', '#fcfcfb'
COLORS = {'lzcore': '#2a78d6', 'lzcore --max': '#6250d6', 'best': '#eb6834', 'zstd -19 --long=27': '#1baf7a',
          'zstd -3': '#008300', 'xz -9e': '#eda100', 'brotli -q 11 -w 24': '#e87ba4', 'CLP -19': '#e34948',
          'clp': '#e34948', 'zstd_rg': '#1baf7a', 'loggrep': '#e87ba4'}
SEARCH_NAMES = {'lzcore': 'lzcore grep', 'clp': 'CLP clg', 'zstd_rg': 'zstd -dc | rg', 'loggrep': 'LogGrep'}
GENERAL = ('lzcore', 'zstd', 'xz', 'brotli')

plt.rcParams.update({'font.size': 9, 'axes.edgecolor': INK2, 'axes.labelcolor': INK, 'xtick.color': INK2,
                     'ytick.color': INK2, 'axes.spines.top': False, 'axes.spines.right': False,
                     'figure.facecolor': SURFACE, 'axes.facecolor': SURFACE, 'svg.fonttype': 'none',
                     'legend.frameon': False})


PLAIN = FuncFormatter(lambda v, _: f'{v:g}')


def geo(xs):
    return math.exp(sum(map(math.log, xs)) / len(xs))


def rows(paths):
    out = []
    for p in paths:
        rs = tsv_rows(p) if p.endswith('.tsv') else json.load(open(p))['rows']
        out += [r for r in rs if r.get('size') and r.get('ok') is not False]
    return out


def is_log_specific(tool):
    return not tool.startswith(GENERAL)


def fig_ratio(rs, published, path):
    best = {}  # system -> (ratio, label)
    for t in published['tools']:
        if t['mode'] != 'whole file' or t['tool'].startswith('7za'):
            continue
        for s, v in t['ratio'].items():
            if v > best.get(s, (0, ''))[0]:
                best[s] = (v, t['tool'] + ' (paper)')
    for r in rs:
        if is_log_specific(r['tool']):
            v = r['raw'] / r['size']
            if v > best.get(r['file'], (0, ''))[0]:
                best[r['file']] = (v, r['tool'] + ' (measured)')
    lz = {r['file']: r['raw'] / r['size'] for r in rs if r['tool'] == 'lzcore'}
    zs = {r['file']: r['raw'] / r['size'] for r in rs if r['tool'] == 'zstd -19 --long=27'}
    systems = sorted((s for s in lz if s in best), key=lambda s: lz[s])
    if not systems:
        return False
    h = 0.27
    fig, ax = plt.subplots(figsize=(7, 0.42 * len(systems) + 1.2))
    for i, s in enumerate(systems):
        ax.barh(i + h, lz[s], h * 0.9, color=COLORS['lzcore'], label='lzcore' if i == 0 else None)
        ax.barh(i, best[s][0], h * 0.9, color=COLORS['best'],
                label='best log-specific compressor' if i == 0 else None)
        ax.text(best[s][0], i, ' ' + best[s][1], va='center', fontsize=7, color=INK2)
        if s in zs:
            ax.barh(i - h, zs[s], h * 0.9, color=COLORS['zstd -19 --long=27'],
                    label='zstd -19 --long=27' if i == 0 else None)
    ax.set_yticks(range(len(systems)))
    ax.set_yticklabels(systems)
    ax.set_xlabel('compression ratio (original size / compressed size)')
    ax.grid(axis='x', color=GRID, linewidth=0.6)
    ax.set_axisbelow(True)
    ax.legend(loc='lower right', fontsize=8)
    ax.set_xlim(0, max(max(lz.values()), max(v for v, _ in best.values())) * 1.25)
    fig.tight_layout()
    fig.savefig(path)
    plt.close(fig)
    return True


def fig_speed(rs, path):
    tools = sorted({r['tool'] for r in rs if r.get('enc_s')})
    by = {(r['file'], r['tool']): r for r in rs if r.get('enc_s')}
    files = sorted({f for f, _ in by})
    # drop tools that miss more than half of the files, then keep the files every remaining tool ran on
    tools = [t for t in tools if sum((f, t) in by for f in files) * 2 > len(files)]
    common = [f for f in files if all((f, t) in by for t in tools)]
    if not common or not tools:
        return False
    fig, ax = plt.subplots(figsize=(6.4, 4.2))
    pts = []
    for t in tools:
        rr = [by[f, t] for f in common]
        pts.append((t, geo([r['raw'] / 1e6 / r['enc_s'] for r in rr]), geo([r['raw'] / r['size'] for r in rr])))
    ax.set_xscale('log')
    ax.set_xlim(min(p[1] for p in pts) / 2, max(p[1] for p in pts) * 4)
    ax.set_ylim(0, max(p[2] for p in pts) * 1.15)
    # labels alternate below and above the points, in order of speed
    for i, (t, x, y) in enumerate(sorted(pts, key=lambda p: p[1])):
        ax.scatter([x], [y], s=40, color=COLORS.get(t, INK2), edgecolor=SURFACE, linewidth=1.5, zorder=3)
        ax.annotate(t, (x, y), xytext=(0, (-14, 8, -26, 20)[i % 4]), textcoords='offset points', ha='center',
                    fontsize=8, color=INK)
    ax.xaxis.set_major_formatter(PLAIN)
    ax.set_xlabel(f'compression speed, MB/s of input (geometric mean over {len(common)} Loghub files, log scale)')
    ax.set_ylabel('compression ratio (geometric mean)')
    ax.grid(color=GRID, linewidth=0.6)
    ax.set_axisbelow(True)
    fig.tight_layout()
    fig.savefig(path)
    plt.close(fig)
    return True


def fig_search(res, path):
    size = {(a['file'], a['tool']): a['size'] for a in res['archives']}
    files = sorted({a['file'] for a in res['archives']})
    marks = dict(zip(files, 'osD^v'))
    panels = [('word', 'common word'), ('rare id', 'rare value')]
    fig, axes = plt.subplots(1, 2, figsize=(8.4, 3.8), sharex=True, sharey=True)
    seen = set()
    for ax, (qname, label) in zip(axes, panels):
        for q in res['queries']:
            if q['query'] != qname:
                continue
            for tool, cell in q['results'].items():
                if (q['file'], tool) not in size or not cell.get('ok'):
                    continue
                seen.add(tool)
                ax.scatter(size[q['file'], tool] / 1e6, max(cell['s'], 1e-3), marker=marks[q['file']], s=44,
                           color=COLORS.get(tool, INK2), edgecolor=SURFACE, linewidth=1.2, zorder=3)
        ax.set_xscale('log')
        ax.set_yscale('log')
        ax.xaxis.set_major_formatter(PLAIN)
        ax.yaxis.set_major_formatter(PLAIN)
        ax.margins(x=0.12, y=0.12)
        ax.set_xlabel('archive size, MB (log scale)')
        ax.text(0.02, 0.98, f'query: {label}', transform=ax.transAxes, va='top', fontsize=8, color=INK2)
        ax.grid(color=GRID, linewidth=0.6, which='major')
        ax.set_axisbelow(True)
    axes[0].set_ylabel('query latency, s (wall, best of runs, log scale)')
    handles = [plt.Line2D([], [], marker=marks[f], linestyle='', color=INK2, label=f) for f in files]
    tools = [plt.Line2D([], [], marker='o', linestyle='', color=COLORS.get(t, INK2), label=SEARCH_NAMES.get(t, t))
             for t in SEARCH_NAMES if t in seen]
    axes[0].legend(handles=tools, loc='lower left', fontsize=7)
    axes[1].legend(handles=handles, loc='lower left', fontsize=7)
    note = 'Counts checked against rg; only queries a tool answered correctly are shown.'
    if res.get('docker_noop_s') is not None:
        note += f" CLP latency includes docker start-up ({res['docker_noop_s']} s)."
    fig.text(0.01, 0.01, note, fontsize=7, color=INK2)
    fig.tight_layout(rect=(0, 0.04, 1, 1))
    fig.savefig(path)
    plt.close(fig)
    return True


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--ratio', nargs='*', default=[os.path.join(LAB, 'ratio_arm.json'),
                                                    os.path.join(LAB, 'competitors_x86.json')])
    ap.add_argument('--speed', nargs='*', default=None)
    ap.add_argument('--search', default=os.path.join(LAB, 'search_arm.json'))
    ap.add_argument('--published', default=os.path.join(HERE, 'published.json'))
    ap.add_argument('--out', default=os.path.join(HERE, 'figures'))
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    pub = json.load(open(a.published))
    done = []
    if a.ratio and fig_ratio(rows(a.ratio), pub, os.path.join(a.out, 'ratio_per_system.svg')):
        done.append('ratio_per_system.svg')
    speed = a.speed or a.ratio[:1]
    if speed and fig_speed(rows(speed), os.path.join(a.out, 'ratio_vs_speed.svg')):
        done.append('ratio_vs_speed.svg')
    if a.search and os.path.exists(a.search) and fig_search(json.load(open(a.search)),
                                                            os.path.join(a.out, 'search_latency.svg')):
        done.append('search_latency.svg')
    print('wrote', ', '.join(done) or 'nothing')


if __name__ == '__main__':
    main()

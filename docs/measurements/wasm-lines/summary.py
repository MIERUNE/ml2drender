"""Summarize the version-specific Rust symbols from the 3064bac replay."""
import collections
import csv
import json
import statistics
from pathlib import Path


def samples(path):
    data = json.loads(path.read_text())
    nodes = {n['id']: n for n in data['nodes']}
    parent = {c: i for i, n in nodes.items() for c in n.get('children', [])}
    for i, node in nodes.items():
        count = node.get('hitCount', 0)
        if not count:
            continue
        stack = []
        while i:
            stack.append(nodes[i]['callFrame']['functionName'])
            i = parent.get(i)
        for visit in ('firstRender', 'revisitRender'):
            if visit in stack and 'renderer_render' in stack:
                yield visit, stack, count


def profile(path):
    totals = collections.defaultdict(collections.Counter)
    for visit, stack, n in samples(path):
        row = totals[visit]
        row['samples'] += n
        leaf = stack[0]
        if '8Bytecode3run' in leaf:
            row['VM self'] += n
        if path.name.startswith('main'):
            if any(f.endswith('4line9draw_line') for f in stack):
                row['line'] += n
                if leaf.endswith('4line9draw_line'):
                    row['draw_line self'] += n
                if '2x48triangle' in leaf and leaf.startswith('_RNC'):
                    row['row callback self'] += n
            continue
        if not any('4line12draw_feature' in f and '2x48triangle' not in f for f in stack):
            continue
        row['draw_feature'] += n
        if not any('2x48triangle' in f and '4line12draw_feature' in f for f in stack):
            continue
        row['SIMD triangles'] += n
        if '4Line5shade' in leaf:
            stage = 'shade'
        elif '2x45blend' in leaf:
            stage = 'blend'
        elif '5Setup4runs' in leaf or '12narrow_masks' in leaf:
            stage = 'scan'
            if '12narrow_masks' in leaf:
                row['narrow within scan'] += n
        elif '14triangle_setup' in leaf:
            stage = 'setup'
        elif leaf.startswith('_RNC') and '2x48triangle' in leaf:
            stage = 'row work'
        else:
            stage = 'other triangle'
        row[stage] += n
    return totals


for mode in ('main', 'split', 'attr'):
    runs = [profile(Path(f'{mode}{i}.cpuprofile')) for i in range(1, 4)]
    for visit in ('firstRender', 'revisitRender'):
        rows = [run[visit] for run in runs]
        assert all(row['samples'] and row['line' if mode == 'main' else 'SIMD triangles'] for row in rows)
        print(mode, visit, sum(row['samples'] for row in rows))
        for name in sorted(set().union(*rows) - {'samples'}):
            values = [100 * row[name] / row['samples'] for row in rows]
            print(f'  {name:18} {statistics.median(values):5.2f} ({min(values):.2f}-{max(values):.2f})')

with open('histogram.csv') as f:
    raw = [list(map(int, line)) for line in csv.reader(f)]
assert len(raw) == 32
for visit in (0, 1):
    rows = [r[3:] for r in raw if r[0] == visit]
    assert all(len(r) == 23 for r in rows)
    assert len(rows) == 16
    counts = [sum(col) for col in zip(*rows)]
    active = sum(counts[5:9])
    assert active == counts[9] + counts[10]
    useful = sum(i * counts[4+i] for i in range(1, 5))
    print('visit', visit, counts)
    print('lane occupancy %', round(100 * useful / (4 * active), 2))
    print('active groups %, 1-4 lanes, fill, blend', [round(100 * x / active, 2) for x in counts[5:11]])
    assert sum(counts[15:18]) == counts[1]
    assert sum(counts[19:23]) == counts[3]
    print('triangle width %, 1-4, 5-8, 9+', [round(100 * x / counts[1], 2) for x in counts[15:18]])
    print('span length %, 1, 2, 3, 4+', [round(100 * x / counts[3], 2) for x in counts[19:23]])
    print('spans <= 2 pixels %', round(100 * sum(counts[19:21]) / counts[3], 2))

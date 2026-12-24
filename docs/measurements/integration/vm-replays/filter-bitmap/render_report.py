import csv
from statistics import median

for engine in ("wasm", "native"):
    runs = []
    for i in range(1, 4):
        with open(f"render-{engine}{i}.csv") as f:
            rows = {(s, int(r), int(m)): tuple(map(int, times)) for s, r, m, *times in csv.reader(f)}
            assert len(rows) == 64
            runs.append(rows)
    for style in ("americana", "liberty"):
        for p, phase in enumerate(("first", "repeat", "remaining", "remaining-repeat")[:len(next(iter(runs[0].values())))]):
            for mode in range(4):
                times, changes = [], []
                for run in runs:
                    values = [run[style, r, mode][p] for r in range(4, 12)]
                    times.append(median(values) / 1e6)
                    changes.append(median(100 * (run[style, r, mode][p] / run[style, r, 0][p] - 1)
                                          for r in range(4, 12)))
                print(engine, style, phase, mode, round(median(times), 3), round(median(changes), 2),
                      [round(x, 2) for x in changes])

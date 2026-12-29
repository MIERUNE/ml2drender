"""Compare two persistent renderers on the same filter inputs."""
import csv
import filecmp
from pathlib import Path
from statistics import median, quantiles
import subprocess
import sys
import tempfile


def start(work, engine, name, assets):
    exe = work / name
    if engine == "native":
        command = [exe]
    else:
        command = ["node", "--no-liftoff", "--no-wasm-lazy-compilation",
                   work / "replay.mjs", exe.with_suffix(".wasm")]
    directory = Path(tempfile.mkdtemp(dir=work))
    worker = subprocess.Popen([*command, assets, "1"], cwd=directory, text=True,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    return worker, directory / "out.bin"


def run(work, assets, engine, out):
    workers, files = zip(*(start(work, engine, name, assets) for name in ("original", "lookup")))
    try:
        for worker in workers:
            if worker.stdout.readline().strip() != "ready":
                raise RuntimeError("renderer initialization failed")
        # RGBA frames followed by batch counts, list lengths and feature indices.
        if files[0].stat().st_size != 21 * 512 * 512 * 4 + 4 * (117 + 7878 + 8594):
            raise ValueError("unexpected renderer output length")
        if not filecmp.cmp(*files, shallow=False):
            raise ValueError(f"{engine} pixels or matches differ")
        print(engine, "identical RGBA frames and match lists", flush=True)
        for request, label in [(0, "bind14"), (16, "bind15"), (21, "warm")]:
            rows = []
            for i in range(46):
                values = [0., 0.]
                for k in (i % 2, 1 - i % 2):
                    worker = workers[k]
                    print(request, file=worker.stdin, flush=True)
                    values[k] = float(worker.stdout.readline())
                    if values[k] <= 0:
                        raise ValueError("invalid duration")
                if i >= 6:
                    out.writerow([engine, label, i, *values])
                    rows.append(values)
            changes = [100 * (new / old - 1) for old, new in rows]
            print(engine, label, [round(median(column), 4) for column in zip(*rows)], "ms",
                  [round(d, 2) for d in quantiles(changes, method="inclusive")], "%",
                  sum(d < 0 for d in changes), "of", len(changes), "faster", flush=True)
    finally:
        for worker in workers:
            worker.stdin.close()
        statuses = [worker.wait() for worker in workers]
        if any(statuses):
            raise RuntimeError(f"{engine} worker exit codes {statuses}")


if __name__ == "__main__":
    work, assets = [Path(arg).resolve() for arg in sys.argv[1:]]
    with (work / "timing.csv").open("x", newline="") as output:
        writer = csv.writer(output, lineterminator="\n")
        writer.writerow(["engine", "workload", "round", "original_ms", "lookup_ms"])
        for target in ("native", "wasm"):
            run(work, assets, target, writer)

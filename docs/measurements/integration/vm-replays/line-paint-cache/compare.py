"""Compare two persistent renderers on identical local inputs."""
import csv
import filecmp
from pathlib import Path
from statistics import median
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "cold-bind"))
from paired import start


def compare(work, assets, engine, writer):
    workers, files = zip(*(start(work, engine, name, assets) for name in ("six", "seven")))
    try:
        for worker in workers:
            if worker.stdout.readline().strip() != "ready":
                raise RuntimeError("renderer initialization failed")
        # All 21 RGBA frames, then 5 numbers and premultiplied RGBA per line.
        if files[0].stat().st_size != 21 * 512 * 512 * 4 + 16913 * 9 * 8:
            raise ValueError("unexpected renderer output length")
        if not filecmp.cmp(*files, shallow=False):
            raise ValueError(f"{engine} pixels or line paint differ")
        print(engine, "identical pixels and line paint", flush=True)
        for label, iterations in [("paint", 8), ("frames", 0)]:
            changes = []
            for i in range(36):
                values = [0.0, 0.0]
                for index in (i % 2, 1 - i % 2):
                    worker = workers[index]
                    print(iterations, file=worker.stdin, flush=True)
                    values[index] = float(worker.stdout.readline())
                    if values[index] <= 0:
                        raise ValueError("invalid duration")
                if i >= 6:
                    writer.writerow([engine, label, i, *values])
                    changes.append(100 * (values[1] / values[0] - 1))
            print(engine, label, f"{median(changes):+.2f}%", sum(d < 0 for d in changes),
                  "of", len(changes), "faster", flush=True)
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
        writer.writerow(["engine", "workload", "round", "six_ms", "seven_ms"])
        for target in ("native", "wasm"):
            compare(work, assets, target, writer)

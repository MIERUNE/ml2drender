"""Summarize the two Tokyo WebGPU variants from run.ts --repeat --runs 3."""

import csv
import json
import sys
from pathlib import Path


def rows(prefix):
    for engine, limit in (("gpu", 8), ("gpu16", 16)):
        for run in range(3):
            data = json.loads(Path(f"{prefix}.tokyo.{engine}.{run}").read_text())
            traces = data["traces"]
            evicted = set()
            for index, leg in enumerate(("cold", "drag", "zoomIn", "zoomOut", "returnZoom", "secondOut")):
                frames = traces[f"leg{index}" if index else "cold"]
                measured = data["measured"][leg]
                requested = [tile for f in frames for tile in f["requested"]]
                decoded = [tile for f in frames for tile in f["decoded"]]
                dropped = [tile for f in frames for tile in f["evicted"]]
                # Compare across settled movements. Events within a bitmap have no ordering.
                reloaded = [tile for tile in requested if tile in evicted]
                evicted.difference_update(decoded)
                evicted.update(dropped)
                if index < 3:
                    continue
                if len(requested) != measured["requests"] or measured["inputs"] != 60:
                    raise ValueError(f"Inconsistent replay for {engine} {run} {leg}")
                first_request = next((i for i, f in enumerate(frames) if f["requested"]), len(frames))
                first_decode = next((i for i, f in enumerate(frames) if f["decoded"]), len(frames))
                waiting = frames[first_request:first_decode]
                yield {
                    "limit": limit, "run": run, "leg": leg,
                    "input_p95_ms": round(measured["p95"], 1),
                    "positions": measured["positions"],
                    "build_p95_ms": round(measured["build"], 1),
                    "completion_p95_ms": round(measured["idle"], 1),
                    "requests": len(requested),
                    "requested_xyz": " ".join(requested),
                    "decoded_xyz": " ".join(decoded),
                    "evicted_xyz": " ".join(sorted(dropped)),
                    "reloaded_xyz": " ".join(reloaded),
                    "bitmaps": len(frames),
                    "predecode_bitmaps": len(waiting),
                    "predecode_payload_bytes": sum(f["samples"]["bytes"] for f in waiting),
                    "bucket_stores": sum(sum(f["buckets"].values()) for f in frames),
                    "mesh_rebuilds": sum(f["rebuilds"] for f in frames),
                    **{f"{key}_ms": round(sum(f[key] for f in frames), 1)
                       for key in ("decode", "shapes", "mesh", "symbols", "frame")},
                    "payload_bytes": sum(f["samples"]["bytes"] for f in frames),
                    "buffer_writes": sum(f["writes"] for f in frames),
                    "buffer_bytes": sum(f["bufferBytes"] for f in frames),
                    "texture_writes": sum(f["textures"] for f in frames),
                    "peak_retained_bytes": max(f["retained"] for f in frames),
                    "peak_wasm_bytes": max(f["memory"] for f in frames),
                }


if __name__ == "__main__":
    results = list(rows(sys.argv[1]))
    writer = csv.DictWriter(sys.stdout, fieldnames=results[0].keys(), lineterminator="\n")
    writer.writeheader()
    writer.writerows(results)

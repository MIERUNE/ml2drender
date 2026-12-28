"""Run with the native wheel installed. Compare warm batches and event loop responsiveness."""

import asyncio
import statistics
import time

import ml2drender

POINTS = [
    {
        "type": "Feature",
        "properties": {},
        "geometry": {"type": "Point", "coordinates": [x * 0.02 - 1.5, y * 0.02 - 0.99]},
    }
    for y in range(100)
    for x in range(150)
]
STYLE = {
    "version": 8,
    "sources": {
        "p": {
            "type": "geojson",
            "data": {"type": "FeatureCollection", "features": POINTS},
        }
    },
    "layers": [
        {
            "id": "p",
            "source": "p",
            "type": "circle",
            "paint": {"circle-radius": 2.5, "circle-color": "#200cd9"},
        }
    ],
}
VIEWS = [
    ml2drender.View(((i % 8 - 4) * 0.003, i * 0.002), 8, 768, 512) for i in range(16)
]


async def measure(renderer):
    async def draw():
        return [
            image.data
            for image in await asyncio.gather(*(renderer.render_view(v) for v in VIEWS))
        ]

    async def heartbeat():
        last = time.perf_counter()
        largest = 0
        while not done:
            await asyncio.sleep(0.001)
            now = time.perf_counter()
            largest = max(largest, now - last)
            last = now
        return largest

    done = False
    timer = asyncio.create_task(heartbeat())
    await asyncio.sleep(0)
    start = time.perf_counter()
    pixels = await draw()
    elapsed = time.perf_counter() - start
    done = True
    return pixels, elapsed * 1000, (await timer) * 1000


async def main():
    reference = None
    print("max_workers   median batch (ms)   median longest heartbeat gap (ms)")
    for workers in (0, 1, 2, 4):
        renderer = ml2drender.MapRenderer(STYLE, max_workers=workers)
        warm, _, _ = await measure(renderer)
        if reference is None:
            reference = warm
        times, gaps = [], []
        for _ in range(5):
            pixels, duration, gap = await measure(renderer)
            if pixels != reference:
                raise ValueError(f"RGBA mismatch with {workers} workers")
            times.append(duration)
            gaps.append(gap)
        print(
            f"{workers:11} {statistics.median(times):19.2f} {statistics.median(gaps):35.2f}"
        )


if __name__ == "__main__":
    asyncio.run(main())

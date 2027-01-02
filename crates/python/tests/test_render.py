"""python -m unittest discover crates/python/tests (with the wheel installed)."""

import asyncio
import base64
import copy
import json
import math
import unittest
import zlib
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Barrier, BrokenBarrierError, Event, Lock, Thread, get_ident
from unittest.mock import patch

import httpx
import ml2drender

STYLE = {
    "version": 8,
    "sources": {"points": {"type": "geojson", "data": "test://points.geojson"}},
    "layers": [
        {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
        {"id": "points", "type": "circle", "source": "points", "paint": {"circle-color": "#ff0000"}},
    ],
}

POINTS = json.dumps(
    {
        "type": "FeatureCollection",
        "features": [
            {"type": "Feature", "properties": {}, "geometry": {"type": "Point", "coordinates": [140.0, 37.0]}}
        ],
    }
).encode()


async def load(url):
    return POINTS if url == "test://points.geojson" else None


async def render(style, view, load=None):
    return (await ml2drender.MapRenderer(style, load).render_view(view)).data


def tile(z, x, y, tile_size=256):
    return ml2drender.Tile(z, x, y, tile_size)


async def render_tile(style, tile, load=None):
    return (await ml2drender.MapRenderer(style, load).render_tile(tile)).data


def png_rows(png):
    """The color type and the filtered rows, whatever the chunks."""
    data, at = b"", 8
    while at < len(png):
        size = int.from_bytes(png[at : at + 4])
        if png[at + 4 : at + 8] == b"IDAT":
            data += png[at + 8 : at + 8 + size]
        at += size + 12
    return png[25], zlib.decompress(data)


def two_sources(first, second):
    style = copy.deepcopy(STYLE)
    style["sources"]["points"]["data"] = first
    style["sources"]["other"] = {"type": "geojson", "data": second}
    style["layers"].append({**style["layers"][1], "id": "other", "source": "other"})
    return style


class RenderTest(unittest.IsolatedAsyncioTestCase):
    async def test_pitch(self):
        renderer = ml2drender.MapRenderer(STYLE, load)
        view = ml2drender.View((140, 36), 4, 96, 96)
        flat = (await renderer.render_view(view)).data
        tilted = (await renderer.render_view(ml2drender.View((140, 36), 4, 96, 96, pitch=85))).data
        self.assertNotEqual(flat, tilted)
        self.assertEqual(flat, (await renderer.render_view(view)).data)
        for pitch in (-1, 86, math.nan):
            with self.assertRaisesRegex(ValueError, "pitch"):
                await renderer.render_view(ml2drender.View((140, 36), 4, 96, 96, pitch=pitch))

    async def test_xyz_latitude_rounding(self):
        # A one-ULP change in center latitude can change the rectangle's antialiasing.
        fixture = Path(__file__).resolve().parents[2] / "core/tests/tile-rounding.json"
        renderer = ml2drender.MapRenderer(json.loads(fixture.read_text()))
        lat = math.degrees(math.atan(math.sinh(math.pi * (1 - 2 * 5375.5 / 16384))))
        image = await renderer.render_tile(tile(14, 8802, 5375, 512))
        view = await renderer.render_view(ml2drender.View((13.414306640625, lat), 14, 512, 512))
        self.assertEqual(image.data[(256 * 512 + 256) * 4 + 3], 255)
        self.assertEqual(image.data, view.data)

    async def test_binding_state(self):
        path = Path(__file__).resolve().parents[2] / "core/tests/binding-state.json"
        case = json.loads(path.read_text())
        renderer = ml2drender.MapRenderer(case["style"])
        view = ml2drender.View(**case["view"])
        base = await renderer.render_view(view)
        image = await renderer.render_view(
            view,
            global_state=case["globalState"],
            feature_state=[ml2drender.FeatureState(**entry) for entry in case["featureState"]],
        )
        # The math library may round differently.
        expected = base64.b64decode(case["rgba"])
        self.assertLessEqual(max(abs(a - b) for a, b in zip(image.data, expected, strict=True)), 4)
        self.assertNotEqual(image.data, base.data)
        self.assertEqual((await renderer.render_view(view)).data, base.data)

    async def test_close_during_load(self):
        started, finish = asyncio.Event(), asyncio.Event()

        async def load(url):
            started.set()
            await finish.wait()
            return POINTS

        renderer = ml2drender.MapRenderer(STYLE, load_resource=load)
        tile = ml2drender.Tile(0, 0, 0, tile_size=32)
        pending = asyncio.create_task(renderer.render_tile(tile))
        await asyncio.wait_for(started.wait(), 5)
        renderer.close()
        finish.set()
        self.assertTrue((await pending).data)
        self.assertFalse(renderer._pool._idle)
        with self.assertRaisesRegex(RuntimeError, "closed"):
            await renderer.render_tile(tile)

    async def test_shared_cameras(self):
        renderer = ml2drender.MapRenderer(STYLE, load)
        cases = Path(__file__).resolve().parents[2] / "core/tests/camera-cases.json"
        for case in json.loads(cases.read_text()):
            with self.subTest(bbox=case["bbox"]):
                box = ml2drender.LngLatBox(tuple(case["bbox"]), case["size"], pixel_ratio=1.5, margin=2)
                view = ml2drender.View(
                    tuple(case["center"]), case["zoom"], case["width"], case["height"], pixel_ratio=1.5, margin=2
                )
                self.assertEqual(box.pixels, view.pixels)
                self.assertEqual((await renderer.render(box)).data, (await renderer.render_view(view)).data)
        for request in [tile(0, 1, 0), tile(0, 2**32, 0), tile(0, 0, 0, 2**32)]:
            with self.subTest(request=request), self.assertRaises(ValueError):
                await renderer.render_tile(request)
        self.assertEqual(ml2drender.ProjectedBox((0, 0, 2, 1), 5, pixel_ratio=1.5).pixels, (8, 5))

    async def test_shared_pixels(self):
        # Drawn by packages/ml2drender-node/tests/parity.ts. The math library may round differently.
        path = Path(__file__).resolve().parents[2] / "core/tests/binding-pixels.json"
        shared = json.loads(path.read_text())
        camera = shared["view"]
        view = ml2drender.View(
            tuple(camera["center"]),
            camera["zoom"],
            camera["width"],
            camera["height"],
            bearing=camera["bearing"],
            pixel_ratio=camera["pixelRatio"],
        )
        grid = shared["tileMatrixSet"]
        renderer = ml2drender.MapRenderer(shared["style"])
        matrix_set = ml2drender.TileMatrixSet(tuple(grid["origin"]), grid["extentAtZoom0"])
        projected = renderer.projected(ml2drender.Crs(shared["projjson"], matrix_set))
        for name, drawn in (("mercator", renderer), ("projected", projected)):
            with self.subTest(name=name):
                data = (await drawn.render_view(view)).data
                expected = base64.b64decode(shared[name])
                self.assertEqual(len(data), len(expected))
                self.assertLessEqual(max(abs(a - b) for a, b in zip(data, expected, strict=True)), 4)

    async def test_box_sizes(self):
        # Sides of exactly n.5 px, which the platform's math library must not decide.
        renderer = ml2drender.MapRenderer(STYLE, load)
        ellipsoid = {"semi_major_axis": 6378137, "inverse_flattening": 298.257223563}
        longlat = renderer.projected(ml2drender.Crs({"type": "GeographicCRS", "datum": {"ellipsoid": ellipsoid}}))
        cases = Path(__file__).resolve().parents[2] / "core/tests/box-sizes.json"
        for case in json.loads(cases.read_text()):
            with self.subTest(case=case):
                projected = case.get("projected", False)
                make_box = ml2drender.ProjectedBox if projected else ml2drender.LngLatBox
                box = make_box(tuple(case["bbox"]), case["size"])
                self.assertEqual(box.pixels, (case["width"], case["height"]))
                image = await (longlat if projected else renderer).render(box)
                self.assertEqual((image.width, image.height), box.pixels)

    async def test_pixels_before_rendering(self):
        renderer = ml2drender.MapRenderer(STYLE, load)
        view = ml2drender.View((140, 37), 3, 11, 7, bearing=30, pixel_ratio=1.5, margin=3)
        tile = ml2drender.Tile(1, 0, 0, tile_size=13, pixel_ratio=1.5, margin=4)
        box = ml2drender.LngLatBox((170, -10, -170, 10), 31, pixel_ratio=1.5, margin=2)
        for request, draw, expected in [
            (view, renderer.render_view, (17, 11)),
            (tile, renderer.render_tile, (20, 20)),
            (box, renderer.render, (47, 47)),
        ]:
            with self.subTest(request=request):
                self.assertEqual(request.pixels, expected)
                image = await draw(request)
                self.assertEqual((image.width, image.height), expected)
                self.assertEqual(len(image.data), 4 * expected[0] * expected[1])

    def test_pixels_invalid_sizes(self):
        for request in [
            ml2drender.View((0, 0), 1, 0, 1),
            ml2drender.Tile(0, 0, 0, pixel_ratio=math.nan),
            ml2drender.LngLatBox((10, 0, 10, 1), 128),
            ml2drender.ProjectedBox((0, 0, math.inf, 1), 128),
            ml2drender.ProjectedBox((-1e308, 0, 1e308, 1), 128),
            ml2drender.ProjectedBox((0, 0, 1, 0), 128),
            ml2drender.ProjectedBox((0, 0, 1, 1), 0),
        ]:
            with self.subTest(request=request), self.assertRaises(ValueError):
                _ = request.pixels

    async def test_attributions_belong_to_each_image(self):
        style = two_sources("test://points.geojson", "test://points.geojson")
        html = "<b>© 地図</b>"
        for source in style["sources"].values():
            source["attribution"] = html
        style["layers"][-1]["minzoom"] = 2
        renderer = ml2drender.MapRenderer(style, load)
        near, far = await asyncio.gather(renderer.render_tile(tile(4, 1, 1)), renderer.render_tile(tile(1, 0, 0)))
        points = ml2drender.Attribution("points", html)
        self.assertEqual(near.attributions, (points, ml2drender.Attribution("other", html)))
        self.assertEqual(far.attributions, (points,))

    async def test_render_encoded(self):
        renderer = ml2drender.MapRenderer(STYLE, load)
        tile = ml2drender.Tile(5, 28, 12, 32)
        view = ml2drender.View((140, 37), 5, 32, 24)
        self.assertEqual(await renderer.render_encoded(tile, "png"), await (await renderer.render_tile(tile)).to_png())
        image = await renderer.render_view(view)
        self.assertEqual(await renderer.render_encoded(view, {"jpeg": 79.5}), await image.to_jpeg(80))
        self.assertEqual(await renderer.render_encoded(view, {"webp": 79.5}), await image.to_webp(80))
        with self.assertRaises(ValueError):
            await renderer.render_encoded(tile, {"webp": math.nan})
        ellipsoid = {"semi_major_axis": 6378137, "inverse_flattening": 298.257223563}
        crs = renderer.projected(ml2drender.Crs({"type": "GeographicCRS", "datum": {"ellipsoid": ellipsoid}}))
        box = ml2drender.ProjectedBox((130, 32, 150, 42), 64)
        self.assertEqual(await crs.render_encoded(box, "webp"), await (await crs.render(box)).to_webp())
        with self.assertRaises(ValueError):
            await renderer.render_encoded(tile, {"jpeg": math.nan})

    async def test_large_pictures_are_encoded_while_drawn(self):
        for ttl in (0, 300):
            renderer = ml2drender.MapRenderer(STYLE, load, cache_ttl=ttl)
            view = ml2drender.View((140, 37), 5, 1500, 2000)
            image = await renderer.render_view(view)
            png = await renderer.render_encoded(view, "png")
            # Only the chunks differ.
            self.assertEqual(png_rows(png), png_rows(await image.to_png()))
            self.assertGreater(png.count(b"IDAT"), 1)
            self.assertEqual(await renderer.render_encoded(view, {"webp": 79.5}), await image.to_webp(80))
            self.assertEqual(await renderer.render_encoded(view, "webp"), await image.to_webp())
            self.assertEqual((await renderer.render_view(view)).data, image.data)

    async def test_render_tile(self):
        renderer = ml2drender.MapRenderer(STYLE, load)
        image = await renderer.render_tile(ml2drender.Tile(5, 28, 12, pixel_ratio=2))
        self.assertEqual((image.width, image.height, len(image.data)), (512, 512, 512 * 512 * 4))
        pixels = {bytes(image.data[i : i + 4]) for i in range(0, len(image.data), 4)}
        self.assertIn(bytes([255, 255, 255, 255]), pixels)  # background
        self.assertIn(bytes([255, 0, 0, 255]), pixels)  # the circle
        self.assertEqual((await image.to_png())[:4], b"\x89PNG")
        self.assertEqual((await image.to_webp())[12:16], b"VP8L")
        self.assertEqual((await image.to_webp(0))[12:16], b"VP8 ")
        self.assertEqual(await image.to_webp(101), await image.to_webp(100))
        with self.assertRaises(ValueError):
            await image.to_webp(math.nan)
        self.assertEqual((await image.to_jpeg(90))[:2], b"\xff\xd8")
        self.assertEqual(await image.to_jpeg(1000), await image.to_jpeg(100))
        with self.assertRaises(ValueError):
            await image.to_jpeg(math.nan)
        for bad in [ml2drender.Tile(31, 0, 0), ml2drender.Tile(2, 4, 0), ml2drender.Tile(2, 0, 0, 0)]:
            with self.subTest(tile=bad), self.assertRaises(ValueError):
                await renderer.render_tile(bad)
        # A longitude/latitude box: the point is in the middle of 130..150 E, 32..42 N.
        box = await renderer.render(ml2drender.LngLatBox((130, 32, 150, 42), 64))
        self.assertEqual(box.width, 64)
        self.assertEqual(box.data[((box.height // 2) * 64 + 32) * 4 :][:4], bytes([255, 0, 0, 255]))
        with self.assertRaises(ValueError):
            await renderer.render(ml2drender.LngLatBox((130, 32, 150, 32), 64))

    async def test_tiles_join(self):
        # Tiles place labels so that they join: an icon crossing the right border of tile 2/1/1 (at 0 E) is placed
        # before one 12 px inside the tile, which it hides, while a view of the same area places the inner one.
        red = {
            "version": 8,
            "sources": {},
            "layers": [{"id": "b", "type": "background", "paint": {"background-color": "#f00"}}],
        }
        sprite = await (await ml2drender.MapRenderer(red).render_view(ml2drender.View((0, 0), 0, 16, 16))).to_png()

        def icon(lng):
            return {"type": "Feature", "properties": {}, "geometry": {"type": "Point", "coordinates": [lng, 40]}}

        async def sprites(url):
            if url.endswith(".json"):
                return json.dumps({"dot": {"x": 0, "y": 0, "width": 16, "height": 16, "pixelRatio": 1}}).encode()
            return sprite if url.endswith(".png") else None

        icons = ml2drender.MapRenderer(
            {
                "version": 8,
                "sprite": "test://sprite",
                "sources": {
                    "g": {
                        "type": "geojson",
                        "data": {"type": "FeatureCollection", "features": [icon(-12 * 90 / 256), icon(0)]},
                    }
                },
                "layers": [
                    {"id": "bg", "type": "background", "paint": {"background-color": "#fff"}},
                    {"id": "s", "type": "symbol", "source": "g", "layout": {"icon-image": "dot"}},
                ],
            },
            sprites,
        )

        def reds(image):
            return sum(1 for v in image.data[1::4] if v < 128)

        tile_lat = math.degrees(math.atan(math.sinh(math.pi * (1 - 2 * 1.5 / 4))))
        self.assertEqual(reds(await icons.render_tile(ml2drender.Tile(2, 1, 1))), 8 * 16)
        self.assertEqual(reds(await icons.render_view(ml2drender.View((-45, tile_lat), 1, 256, 256))), 16 * 16)

    async def test_cache_ttl(self):
        loaded = []

        async def counting(url):
            loaded.append(url)
            return await load(url)

        view = ml2drender.View((140.0, 37.0), 4.0, 64, 32)
        for ttl, loads in [(0, 2), (math.inf, 1)]:
            loaded.clear()
            renderer = ml2drender.MapRenderer(STYLE, counting, cache_ttl=ttl)
            first = await renderer.render_view(view)
            self.assertEqual((await renderer.render_view(view)).data, first.data)
            self.assertEqual(len(loaded), loads)
        with self.assertRaises(ValueError):
            ml2drender.MapRenderer(STYLE, cache_ttl=-1)

    @unittest.skipUnless(hasattr(asyncio, "eager_task_factory"), "requires Python 3.12")
    async def test_eager_cached_load(self):
        loop = asyncio.get_running_loop()
        previous = loop.get_task_factory()
        view = ml2drender.View((140, 37), 4, 64, 32)
        expected = await render(STYLE, view, load)
        try:
            loop.set_task_factory(asyncio.eager_task_factory)
            for limit in (0, 2):
                renderer = ml2drender.MapRenderer(STYLE, load, max_workers=limit)
                images = await asyncio.gather(renderer.render_view(view), renderer.render_view(view))
                for image in images:
                    self.assertEqual(image.data, expected)
        finally:
            loop.set_task_factory(previous)

    async def test_http_client_created_only_for_missing_resources(self):
        renderer = ml2drender.MapRenderer({"version": 8, "sources": {}, "layers": []})
        with patch.object(httpx, "AsyncClient", side_effect=AssertionError("no resource requests")):
            for _ in range(2):
                await renderer.render_tile(tile(1, 0, 0))

    async def test_failed_native_provide_discards_core(self):
        create = ml2drender._native.Renderer
        renderer = ml2drender.MapRenderer(STYLE, load)
        view = ml2drender.View((140, 37), 4, 64, 32)
        expected = await render(STYLE, view, load)
        with patch.object(ml2drender._native, "Renderer", side_effect=create) as factory:
            with (
                patch.object(create, "provide", side_effect=RuntimeError("failed to provide")),
                self.assertRaisesRegex(RuntimeError, "failed to provide"),
            ):
                await renderer.render_view(view)
            self.assertEqual((await renderer.render_view(view)).data, expected)
            self.assertEqual(factory.call_count, 2)

    async def test_a_failed_draw_leaves_overlapping_ones_running(self):
        for max_workers in (0, 1, 2):
            with self.subTest(max_workers=max_workers):
                await self._fail_between_draws(max_workers)

    async def _fail_between_draws(self, max_workers):
        projjson = {"type": "ProjectedCRS", "conversion": {"method": {"name": "unknown"}}}
        loading = asyncio.Event()
        failed = asyncio.Event()

        async def slow(url):
            loading.set()
            await failed.wait()
            return await load(url)

        renderer = ml2drender.MapRenderer(STYLE, slow, max_workers=max_workers)

        async def fail():
            await loading.wait()
            with self.assertRaisesRegex(RuntimeError, "PROJJSON"):
                await renderer.projected(ml2drender.Crs(projjson)).render(ml2drender.ProjectedBox((0, 0, 1, 1), 8))
            failed.set()

        view = ml2drender.View((140, 37), 3, 8, 8)
        first, _, second = await asyncio.gather(renderer.render_view(view), fail(), renderer.render_view(view))
        self.assertEqual(first.data, second.data)
        self.assertEqual(first.data, (await renderer.render_view(view)).data)

    async def test_tiles_of_one_url_do_not_wait_for_another_draw(self):
        for max_workers in (0, 1, 2):
            with self.subTest(max_workers=max_workers):
                await self._draw_tiles_of_one_url(max_workers)

    async def _draw_tiles_of_one_url(self, max_workers):
        style = {
            "version": 8,
            "sources": {
                "same": {"type": "vector", "tiles": ["test://same"]},
                "own": {"type": "vector", "tiles": ["test://{z}/{x}/{y}"]},
            },
            "layers": [{"id": s, "type": "fill", "source": s, "source-layer": "a"} for s in ("same", "own")],
        }
        waiting = asyncio.Event()
        proceed = asyncio.Event()

        async def slow(url):
            if url == "test://1/0/0":
                waiting.set()
                await proceed.wait()

        renderer = ml2drender.MapRenderer(style, slow, max_workers=max_workers)
        first = asyncio.create_task(renderer.render_tile(ml2drender.Tile(1, 0, 0, tile_size=512)))
        await waiting.wait()
        try:
            await asyncio.wait_for(renderer.render_tile(ml2drender.Tile(1, 1, 1, tile_size=512)), 5)
        finally:
            proceed.set()
            await first

    async def test_idle_core_moves_between_threads(self):
        style = copy.deepcopy(STYLE)
        style["sources"]["points"]["attribution"] = "© points"
        style["state"] = {"bg": {"default": "#ffffff"}}
        style["layers"][0]["paint"]["background-color"] = ["global-state", "bg"]
        view = ml2drender.View((140, 37), 4, 64, 32)
        loaded = []

        async def counting(url):
            loaded.append(url)
            return await load(url)

        for ttl, count in [(math.inf, 1), (0, 3)]:
            loaded.clear()
            renderer = ml2drender.MapRenderer(style, counting, cache_ttl=ttl)
            first = await renderer.render_view(view)
            changed = await asyncio.to_thread(asyncio.run, renderer.render_view(view, global_state={"bg": "#112233"}))
            self.assertEqual(changed.data[:4], bytes([17, 34, 51, 255]))
            self.assertEqual(changed.attributions, (ml2drender.Attribution("points", "© points"),))
            self.assertEqual(await renderer.render_view(view), first)
            self.assertEqual(len(loaded), count)

    async def test_cancelling_one_loop_leaves_the_other_running(self):
        main = asyncio.get_running_loop()
        started = asyncio.Event()
        waiting = Event()
        release = Event()

        async def gated(url):
            if asyncio.get_running_loop() is main:
                started.set()
                await asyncio.Event().wait()
            waiting.set()
            if not await asyncio.to_thread(release.wait, 5):
                raise TimeoutError("worker was never released")
            return await load(url)

        view = ml2drender.View((140, 37), 4, 64, 32)
        renderer = ml2drender.MapRenderer(STYLE, gated)
        first = asyncio.create_task(renderer.render_view(view))
        await asyncio.wait_for(started.wait(), 5)
        second = asyncio.create_task(asyncio.to_thread(asyncio.run, renderer.render_view(view)))
        try:
            self.assertTrue(await asyncio.to_thread(waiting.wait, 5))
            first.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await first
        finally:
            release.set()
        self.assertEqual((await second).data, await render(STYLE, view, load))

    async def test_cache_tiles(self):
        # Tiles 2/x/0 are overzoomed from 1/0/0 (x < 2) or 1/1/0 (x = 2).
        style = {
            "version": 8,
            "sources": {"v": {"type": "vector", "url": "metadata"}},
            "layers": [{"id": "f", "type": "fill", "source": "v", "source-layer": "l"}],
        }
        metadata = json.dumps({"tiles": ["t/{z}/{x}/{y}"], "maxzoom": 1}).encode()
        loaded = []

        async def counting(url):
            loaded.append(url)
            return metadata if url == "metadata" else bytes([26, 5, 10, 1, 108, 120, 2])

        for limit in (0, 2):
            for tiles, parent_loads in [("none", 3), ("parent", 2), ("lru", 1)]:
                loaded.clear()
                renderer = ml2drender.MapRenderer(style, counting, cache_tiles=tiles, max_workers=limit)
                await asyncio.gather(*(renderer.render_tile(tile(2, x, 0, 512)) for x in (0, 1)))
                self.assertEqual(loaded, ["metadata", "t/1/0/0"])
                for x in (1, 2, 0):
                    await renderer.render_tile(tile(2, x, 0, 512))
                with self.subTest(cache_tiles=tiles, max_workers=limit):
                    self.assertEqual(loaded.count("metadata"), 1)
                    self.assertEqual(loaded.count("t/1/0/0"), parent_loads)
                    self.assertEqual(loaded.count("t/1/1/0"), 1)
        with self.assertRaises(TypeError):
            ml2drender.MapRenderer(STYLE, cache_tiles="all")

    async def test_line_breaking(self):
        def varint(n):
            return bytes([n]) if n < 128 else bytes([n & 127 | 128]) + varint(n >> 7)

        def field(tag, data):
            return bytes([tag]) + varint(len(data)) + data

        def glyph(c):
            # A solid 12 px box.
            return field(
                26, b"\x08" + varint(ord(c)) + field(18, b"\xff" * 324) + bytes([24, 12, 32, 12, 40, 0, 48, 0, 56, 14])
            )

        async def load(url):
            stack = field(10, b"T") + field(18, b"0") + b"".join(map(glyph, sorted(set("12/โรงพยาบาลรามาธิบดี"))))
            return field(10, stack)

        style = {
            "version": 8,
            "glyphs": "{fontstack}/{range}",
            "sources": {"p": {"type": "geojson", "data": {"type": "Point", "coordinates": [0, 0]}}},
            "layers": [
                {
                    "id": "l",
                    "type": "symbol",
                    "source": "p",
                    "layout": {"text-font": ["T"]},
                }
            ],
        }

        async def rows(text="1111/2222", width=3, **options):
            labeled = copy.deepcopy(style)
            labeled["layers"][0]["layout"].update({"text-field": text, "text-max-width": width})
            renderer = ml2drender.MapRenderer(labeled, load, **options)
            image = await renderer.render_view(ml2drender.View((0, 0), 0, 160, 80))
            return sum(any(image.data[y * 640 : (y + 1) * 640]) for y in range(80))

        # GL JS breaks after a slash. UAX #14 does not before a digit.
        unicode = await rows()
        self.assertGreater(unicode, 0)
        self.assertEqual(unicode, await rows(line_breaking="unicode"))
        self.assertGreater(await rows(line_breaking="gl-js"), unicode + 10)
        # Thai puts no spaces between words, so the package has a dictionary.
        for mode in ("unicode", "gl-js"):
            word = await rows("โรงพยาบาล", 6, line_breaking=mode)
            self.assertGreater(word, 0)
            self.assertGreater(await rows("โรงพยาบาลรามาธิบดี", 6, line_breaking=mode), word + 10)
        with self.assertRaises(TypeError):
            ml2drender.MapRenderer(STYLE, line_breaking="icu")

    async def test_unreadable_resources(self):
        async def html(url):
            return b"<!doctype html>"

        async def missing(url):
            return None

        failure = ml2drender.ResourceFailure(
            "test://points.geojson",
            "geojson",
            "Could not read GeoJSON test://points.geojson: the response is an HTML or XML document",
        )
        view = ml2drender.View((140.0, 37.0), 4.0, 64, 32)
        expected = await render(STYLE, view, missing)
        self.assertEqual(await render(STYLE, view, html), expected)  # Silent by default.
        for workers in (0, 1):
            failures = []
            renderer = ml2drender.MapRenderer(STYLE, html, max_workers=workers, on_resource_error=failures.append)
            images = await asyncio.gather(renderer.render_view(view), renderer.render_view(view))
            self.assertEqual([i.data for i in images], [expected] * 2)
            self.assertEqual(failures, [failure])

            failures.clear()
            await ml2drender.MapRenderer(
                STYLE, missing, max_workers=workers, on_resource_error=failures.append
            ).render_view(view)
            self.assertEqual(failures, [])

            def reject(failure):
                raise LookupError(failure.message)

            strict = ml2drender.MapRenderer(STYLE, html, max_workers=workers, on_resource_error=reject)
            with self.assertRaisesRegex(LookupError, "HTML or XML"):
                await strict.render_view(view)

    async def test_reuse(self):
        loaded = []

        async def counting(url):
            loaded.append(url)
            return await load(url)

        renderer = ml2drender.MapRenderer(STYLE, counting)
        view = ml2drender.View((140.0, 37.0), 4.0, 64, 32)
        west = ml2drender.View((120.0, 37.0), 4.0, 64, 32)
        first = (await renderer.render_view(view)).data
        # Overlapping renders of one renderer reuse what was loaded.
        moved, again = (i.data for i in await asyncio.gather(renderer.render_view(west), renderer.render_view(view)))
        self.assertEqual(again, first)
        self.assertEqual(first[(16 * 64 + 32) * 4 :][:4], bytes([255, 0, 0, 255]))
        self.assertEqual(moved[(16 * 64 + 32) * 4 :][:4], bytes([255, 255, 255, 255]))
        self.assertEqual(loaded, ["test://points.geojson"])

    async def test_source_filters(self):
        style = copy.deepcopy(STYLE)
        style["sources"]["points"]["data"] = {
            "type": "Feature",
            "properties": {"start": 1900},
            "geometry": {"type": "Point", "coordinates": [140, 37]},
        }
        style["layers"][1]["filter"] = ["has", "start"]
        started = {"points": ["<=", ["get", "start"], ["global-state", "year"]]}
        view = ml2drender.View((140, 37), 3, 8, 8)
        plain = ml2drender.MapRenderer(style)
        with_point = (await plain.render_view(view)).data
        renderer = ml2drender.MapRenderer(style, source_filters=started)
        for year, drawn in ((1899, False), (1900, True)):
            image = await renderer.render_view(view, global_state={"year": year})
            self.assertEqual(image.data == with_point, drawn)
        # Alternate years on both warm workers. A filter must follow the draw's state.
        style["sources"]["points"]["attribution"] = "© points"
        threaded = ml2drender.MapRenderer(style, source_filters=started, max_workers=2)
        years = (1899, 1900, 1900, 1899)
        images = await asyncio.gather(*(threaded.render_view(view, global_state={"year": year}) for year in years))
        for year, image in zip(years, images, strict=True):
            self.assertEqual(image.data == with_point, year >= 1900)
            self.assertEqual(image.attributions, (ml2drender.Attribution("points", "© points"),))
        with self.assertRaises(TypeError):
            ml2drender.MapRenderer(style, source_filters=["has", "start"])
        with self.assertRaises(RuntimeError):
            await ml2drender.MapRenderer(style, source_filters={"points": ["unknown"]}).render_view(view)

    async def test_projected(self):
        # Longitude/latitude: the point is in the middle of 130..150 E, 32..42 N.
        longlat = {
            "type": "GeographicCRS",
            "datum": {"ellipsoid": {"semi_major_axis": 6378137, "inverse_flattening": 298.257223563}},
        }
        renderer = ml2drender.MapRenderer(STYLE, load)
        crs = renderer.projected(ml2drender.Crs(longlat))
        with self.assertRaisesRegex(ValueError, "pitch"):
            await crs.render_view(ml2drender.View((140, 37), 4, 96, 96, pitch=1))
        box = ml2drender.ProjectedBox((130, 32, 150, 42), 64, pixel_ratio=2)

        def at(image, x, y):
            return tuple(image.data[(y * image.width + x) * 4 :][:4])

        # Round the short side to 3 CSS pixels first, then 4.5 device pixels to 5.
        for bounds, expected in [((0, 0, 2, 1), (8, 5)), ((0, 0, 1, 100), (2, 8))]:
            small = ml2drender.ProjectedBox(bounds, 5, pixel_ratio=1.5, margin=2)
            self.assertEqual(small.pixels, expected)
            result = await crs.render(small)
            self.assertEqual((result.width, result.height), expected)
            self.assertEqual(len(result.data), 4 * expected[0] * expected[1])

        for bounds in [(0, 0, math.nan, 1), (0, 0, math.inf, 1), (-1e308, 0, 1e308, 1), (0, 0, 0, 0), (1, 0, 0, 1)]:
            with self.subTest(bounds=bounds), self.assertRaises(ValueError):
                await crs.render(ml2drender.ProjectedBox(bounds, 64))

        red, white = (255, 0, 0, 255), (255, 255, 255, 255)
        image = await crs.render(box)
        self.assertEqual((image.width, image.height, len(image.data)), (128, 64, 128 * 64 * 4))
        self.assertEqual((at(image, 64, 32), at(image, 0, 0)), (red, white))
        # With the box 3.125 degrees further east, the circle (10 pixels in radius) is 20 pixels
        # left of the middle.
        east = (133.125, 32, 153.125, 42)
        image = await crs.render(ml2drender.ProjectedBox(east, 64, pixel_ratio=2))
        self.assertEqual((at(image, 44, 32), at(image, 64, 32)), (red, white))
        # An image of another aspect ratio stretches the box, not the circle (10 pixels in radius).
        tall = ml2drender.ProjectedBox((130, 32, 150, 42), width=64, height=128)
        image = await crs.render(tall)
        self.assertEqual((image.width, image.height), (64, 128))
        self.assertEqual(tall.pixels, (64, 128))
        self.assertEqual((at(image, 32, 64), at(image, 32, 76), at(image, 44, 64)), (red, white, white))
        for size in ({}, {"width": 64}, {"size": 64, "width": 64, "height": 64}):
            with self.assertRaises((TypeError, ValueError)):
                await crs.render(ml2drender.ProjectedBox((130, 32, 150, 42), **size))
        # An unsupported CRS raises, and Mercator views still draw afterwards.
        bonne = {"type": "ProjectedCRS", "conversion": {"method": {"name": "Bonne"}}}
        with self.assertRaises(RuntimeError):
            await renderer.projected(ml2drender.Crs(bonne)).render(ml2drender.ProjectedBox((0, 0, 1, 1), 64))
        with self.assertRaises(TypeError):  # PROJJSON is a dict, not a PROJ string
            renderer.projected(ml2drender.Crs("+proj=longlat"))
        with self.assertRaises(TypeError):  # tiles and cameras need a grid
            await crs.render_tile(ml2drender.Tile(0, 0, 0))
        # On a grid whose tile 0/0/0 is 80 degrees wide from 90 E 62 N, tile 2/2/1 is
        # 130..150 E, 22..42 N, and at zoom -1 a 64 x 32 view is the first box.
        grid = renderer.projected(ml2drender.Crs(longlat, ml2drender.TileMatrixSet((90, 62), 80), name="longlat"))
        tile = await grid.render_tile(ml2drender.Tile(2, 2, 1, tile_size=64))
        # Tiles place labels as tiles; a circle is no label, so the box draws the same.
        self.assertEqual(tile.data, (await crs.render(ml2drender.ProjectedBox((130, 22, 150, 42), 64))).data)
        camera = ml2drender.View((140.0, 37.0), -1.0, 64, 32, pixel_ratio=2)
        self.assertEqual((await grid.render_view(camera)).data, (await crs.render(box)).data)
        # Turned 90 degrees around the center of the box further east, east is up, so the circle
        # is below the middle.
        turned = ml2drender.View((143.125, 37.0), -1.0, 64, 32, bearing=90, pixel_ratio=2)
        image = await grid.render_view(turned)
        self.assertEqual((at(image, 64, 52), at(image, 64, 32), at(image, 44, 32)), (red, white, white))
        with self.assertRaises(ValueError):
            await grid.render_tile(ml2drender.Tile(2, 4, 1))
        # The same tile as an OGC TileMatrixSet's level, latitude first.
        level = {"cellSize": 20 / 64, "pointOfOrigin": [62, 90], "tileWidth": 64, "tileHeight": 64}
        ogc = {"orderedAxes": ["Lat", "Lon"], "tileMatrices": [{**level, "matrixWidth": 4, "matrixHeight": 4}]}
        ogc_tile = await renderer.projected(ml2drender.Crs(longlat, ogc)).render_tile(ml2drender.Tile(0, 2, 1, 64))
        self.assertEqual(ogc_tile.data, tile.data)
        ogc["tileMatrices"][0]["tileHeight"] = 32
        rectangular = renderer.projected(ml2drender.Crs(longlat, ogc))
        request = ml2drender.Tile(0, 2, 1, 65, pixel_ratio=1.5, margin=1)
        self.assertEqual(rectangular.tile_pixels(request), (98, 50))
        result = await rectangular.render_tile(request)
        self.assertEqual((result.width, result.height), (98, 50))
        with self.assertRaises(TypeError):
            crs.tile_pixels(request)
        with self.assertRaises(ValueError):
            rectangular.tile_pixels(ml2drender.Tile(0, 4, 0))
        mercator = await renderer.render_view(ml2drender.View((140.0, 37.0), 4.0, 64, 32))
        self.assertEqual(mercator.data[(16 * 64 + 32) * 4 :][:4], bytes(red))
        # A center the CRS has no point for.
        ortho = {
            "type": "ProjectedCRS",
            "base_crs": {"type": "GeographicCRS", "datum": longlat["datum"]},
            "conversion": {
                "method": {"name": "Orthographic"},
                "parameters": [
                    {"name": "Latitude of natural origin", "value": 0, "unit": "degree"},
                    {"name": "Longitude of natural origin", "value": 0, "unit": "degree"},
                ],
            },
        }
        far_side = renderer.projected(ml2drender.Crs(ortho, ml2drender.TileMatrixSet((-6.4e6, 6.4e6), 12.8e6)))
        with self.assertRaises(ValueError):
            await far_side.render_view(ml2drender.View((180.0, 0.0), 0.0, 64, 64))
        for zoom in (1100, -1100.0, 80.0):
            with self.subTest(zoom=zoom), self.assertRaises(ValueError):
                await far_side.render_view(ml2drender.View((10.0, 0.0), zoom, 64, 64))
        # Source tiles in the grid, and the style GL JS draws them with.
        source = ml2drender.SourceTile("points", 2, 2, 1)
        mvt = await grid.get_tile(source)
        self.assertIsInstance(mvt, bytes)
        self.assertGreater(len(mvt), 0)
        threaded = ml2drender.MapRenderer(STYLE, load, max_workers=2).projected(grid.crs)
        exported, drawn = await asyncio.gather(
            threaded.get_tile(source), threaded.render_tile(ml2drender.Tile(2, 2, 1, tile_size=64))
        )
        self.assertEqual(exported, mvt)
        self.assertEqual(drawn.data, tile.data)
        with self.assertRaises(TypeError):
            await grid.get_tile(ml2drender.SourceTile("", 2, 2, 1))
        style = grid.to_style(lambda source: f"https://example.com/{source}/{{z}}/{{x}}/{{y}}.pbf")
        self.assertEqual(style["projection"], {"type": "longlat"})
        self.assertEqual(
            style["sources"], {"points": {"type": "vector", "tiles": ["https://example.com/points/{z}/{x}/{y}.pbf"]}}
        )
        self.assertEqual(style["layers"][1]["source-layer"], "points")
        self.assertNotIn("source-layer", STYLE["layers"][1])
        with self.assertRaises(TypeError):  # to_style needs the name GL JS knows the CRS by
            crs.to_style(lambda source: "")

    async def test_extrusion_and_unknown_layer_skipped(self):
        box = [[[130, 30], [150, 30], [150, 45], [130, 45], [130, 30]]]
        style = {
            "version": 8,
            "sources": {
                "box": {
                    "type": "geojson",
                    "data": {"type": "Feature", "properties": {}, "geometry": {"type": "Polygon", "coordinates": box}},
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                {
                    "id": "box",
                    "type": "fill-extrusion",
                    "source": "box",
                    "paint": {"fill-extrusion-color": "#0000ff", "fill-extrusion-height": 10},
                },
                {"id": "future", "type": "unknown"},
            ],
        }
        view = ml2drender.View((140.0, 37.0), 4.0, 64, 32)
        rgba = await render(style, view)
        # Both unsupported layers leave the white background intact.
        self.assertEqual(tuple(rgba[(16 * 64 + 32) * 4 :][:4]), (255, 255, 255, 255))

    async def test_custom_missing(self):
        view = ml2drender.View((140.0, 37.0), 4.0, 64, 32)

        async def missing(url):
            return None

        self.assertEqual(await render(STYLE, view, load=missing), bytes([255]) * (64 * 32 * 4))

    async def test_errors(self):
        with self.assertRaises(TypeError):  # a JSON string is not a style
            ml2drender.MapRenderer(json.dumps(STYLE))

        async def broken(url):
            raise OSError("offline")

        with self.assertRaises(OSError):
            await render_tile(STYLE, tile(5, 28, 12), broken)

    async def test_concurrent_custom_loads(self):
        started = set()
        ready = asyncio.Event()

        async def concurrent(url):
            started.add(url)
            if len(started) == 2:
                ready.set()
            await ready.wait()
            return POINTS

        style = two_sources("test://first", "test://second")
        rgba = await asyncio.wait_for(render_tile(style, tile(0, 0, 0, 32), concurrent), timeout=2)
        self.assertEqual(started, {"test://first", "test://second"})
        self.assertEqual(len(rgba), 32 * 32 * 4)

    async def test_overlapping_renders(self):
        # The renders of two tiles fetch at once (each tile's load waits for the other's), and a tile they both
        # need is fetched once.
        loaded = []
        both = asyncio.Event()

        async def gated(url):
            loaded.append(url)
            if {"test://1/0/0", "test://1/1/0"} <= set(loaded):
                both.set()
            await both.wait()

        style = copy.deepcopy(STYLE)
        style["sources"]["points"] = {"type": "vector", "tiles": ["test://{z}/{x}/{y}"]}
        style["layers"] = [{**STYLE["layers"][1], "source-layer": "points"}]
        renderer = ml2drender.MapRenderer(style, gated)
        tiles = [ml2drender.Tile(1, 0, 0, 512), ml2drender.Tile(1, 1, 0, 512), ml2drender.Tile(1, 0, 0, 512, 2.0)]
        await asyncio.wait_for(asyncio.gather(*(renderer.render_tile(t) for t in tiles)), timeout=2)
        self.assertEqual(len(loaded), len(set(loaded)))

    async def test_a_stalled_render_keeps_only_its_own_tiles(self):
        # Including one shared with a render that finished since, but not those of every later render.
        stalled = asyncio.Event()
        loads = Counter()

        async def load(url):
            loads[url] += 1
            if url == "test://3/1/3":
                await stalled.wait()

        style = copy.deepcopy(STYLE)
        style["sources"]["points"] = {"type": "vector", "tiles": ["test://{z}/{x}/{y}"]}
        style["layers"] = [{**STYLE["layers"][1], "source-layer": "points"}]
        renderer = ml2drender.MapRenderer(style, load)
        view = ml2drender.View(center=(-135, 21.9), zoom=3, width=500, height=300)
        slow = asyncio.create_task(renderer.render_view(view))
        await asyncio.sleep(0)
        for x, y in [(0, 3), *((2 + i % 6, i // 6) for i in range(24)), (2, 0)]:
            await renderer.render_tile(ml2drender.Tile(3, x, y, 512))
        self.assertEqual(loads["test://3/2/0"], 2)
        self.assertFalse(slow.done())
        stalled.set()
        await asyncio.wait_for(slow, timeout=2)
        self.assertEqual(loads["test://3/0/3"], 1)

    async def test_failure_cancels_other_loads(self):
        started = asyncio.Event()
        finished = asyncio.Event()
        error = OSError("offline")

        async def failing(url):
            if url == "test://fail":
                await started.wait()
                raise error
            try:
                started.set()
                await asyncio.Event().wait()
            finally:
                finished.set()

        # Whichever of the two loads comes first.
        for order in [("test://fail", "test://pending"), ("test://pending", "test://fail")]:
            started.clear()
            finished.clear()
            with self.assertRaises(OSError) as raised:
                await asyncio.wait_for(render_tile(two_sources(*order), tile(0, 0, 0, 32), failing), timeout=2)
            self.assertIs(raised.exception, error)
            self.assertTrue(finished.is_set())

    async def test_cancellation_waits_for_load_cleanup(self):
        started = asyncio.Event()
        finished = asyncio.Event()

        async def pending(url):
            try:
                started.set()
                await asyncio.Event().wait()
            finally:
                await asyncio.sleep(0)
                finished.set()

        task = asyncio.create_task(render_tile(STYLE, tile(0, 0, 0, 32), pending))
        await asyncio.wait_for(started.wait(), timeout=2)
        task.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await task
        self.assertTrue(finished.is_set())


class WorkerTest(unittest.IsolatedAsyncioTestCase):
    def test_worker_limit(self):
        for invalid in (-1, True, 1.5, "2", None):
            with self.subTest(value=invalid), self.assertRaisesRegex(ValueError, "max_workers"):
                ml2drender.MapRenderer(STYLE, max_workers=invalid)

    async def test_parallel_draws_keep_state_and_respect_limit(self):
        loop = asyncio.get_running_loop()
        owner = get_ident()
        both = asyncio.Event()
        release = Event()
        cores = set()
        lock = Lock()
        render = ml2drender._native.Renderer.render

        def gated(core, oldest):
            self.assertNotEqual(get_ident(), owner)
            with lock:
                cores.add(core)
                if len(cores) == 2:
                    loop.call_soon_threadsafe(both.set)
            self.assertTrue(release.wait(5))
            return render(core, oldest)

        style = copy.deepcopy(STYLE)
        style["state"] = {"bg": {"default": "#ffffff"}}
        style["layers"][0]["paint"]["background-color"] = ["global-state", "bg"]
        style["sources"]["points"]["attribution"] = "points"
        renderer = ml2drender.MapRenderer(style, load, max_workers=2)
        view = ml2drender.View((140, 37), 4, 64, 32)
        states = [{"bg": f"#{i:02x}00ff"} for i in range(8)]
        with patch.object(ml2drender._native.Renderer, "render", gated):
            draws = asyncio.gather(*(renderer.render_view(view, global_state=s) for s in states))
            try:
                await asyncio.wait_for(both.wait(), 5)
            finally:
                release.set()
            images = await draws
        self.assertEqual(len(cores), 2)
        inline = ml2drender.MapRenderer(style, load)
        for state, image in zip(states, images, strict=True):
            expected = await inline.render_view(view, global_state=state)
            self.assertEqual(image.data, expected.data)
            self.assertEqual(image.attributions, expected.attributions)

    async def test_cancel_during_draw_waits_for_core(self):
        loop = asyncio.get_running_loop()
        entered = asyncio.Event()
        release = Event()
        render = ml2drender._native.Renderer.render

        def gated(core, oldest):
            loop.call_soon_threadsafe(entered.set)
            self.assertTrue(release.wait(5))
            return render(core, oldest)

        renderer = ml2drender.MapRenderer(STYLE, load, max_workers=1)
        request = tile(5, 28, 12)
        with patch.object(ml2drender._native.Renderer, "render", gated):
            draw = asyncio.create_task(renderer.render_tile(request))
            try:
                await asyncio.wait_for(entered.wait(), 5)
                for _ in range(2):
                    draw.cancel()
                    await asyncio.sleep(0)
                    self.assertFalse(draw.done())
                retry = asyncio.create_task(renderer.render_tile(request))
                await asyncio.sleep(0)
            finally:
                release.set()
            with self.assertRaises(asyncio.CancelledError):
                await draw
            image = await retry
        self.assertEqual(image.data, await render_tile(STYLE, request, load))

    async def test_fast_load_reaches_an_already_running_draw(self):
        loop = asyncio.get_running_loop()
        entered = asyncio.Event()
        release = Event()
        calls = []
        needs = ml2drender._native.Renderer.needs

        async def immediate(url):
            calls.append(url)
            return await load(url)

        def gated(core):
            if not entered.is_set():
                loop.call_soon_threadsafe(entered.set)
                self.assertTrue(release.wait(5))
            return needs(core)

        renderer = ml2drender.MapRenderer(STYLE, immediate, max_workers=2)
        view = ml2drender.View((140, 37), 4, 64, 32)
        with patch.object(ml2drender._native.Renderer, "needs", gated):
            first = asyncio.create_task(renderer.render_view(view))
            try:
                await asyncio.wait_for(entered.wait(), 5)
                second = await asyncio.wait_for(renderer.render_view(view), 5)
            finally:
                release.set()
            self.assertEqual(await first, second)
        self.assertEqual(calls, ["test://points.geojson"])
        # Both cores now have the same decoded data, even after the download is gone.
        again = await asyncio.gather(renderer.render_view(view), renderer.render_view(view))
        self.assertEqual(again, [second, second])
        self.assertEqual(len(calls), 1)

    async def test_workers_share_download_until_last_waiter(self):
        loop = asyncio.get_running_loop()
        both = asyncio.Event()
        release = asyncio.Event()
        calls = []

        async def gated(url):
            self.assertIs(asyncio.get_running_loop(), loop)
            calls.append(url)
            if {"test://tiles/1/0/0", "test://tiles/1/1/0"} <= set(calls):
                both.set()
            await release.wait()

        # Each view needs a different tile and the same overzoomed parent.
        style = copy.deepcopy(STYLE)
        style["sources"] = {
            name: {"type": "vector", "tiles": ["test://" + name + "/{z}/{x}/{y}"], "maxzoom": z}
            for name, z in (("shared", 0), ("tiles", 1))
        }
        style["layers"] = [
            {**STYLE["layers"][1], "id": name, "source": name, "source-layer": "points"} for name in style["sources"]
        ]
        renderer = ml2drender.MapRenderer(style, gated, cache_ttl=0, max_workers=2)
        first, second = [asyncio.create_task(renderer.render_tile(tile(1, x, 0, 512))) for x in (0, 1)]
        try:
            await asyncio.wait_for(both.wait(), 5)
            first.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await first
        finally:
            release.set()
        await second
        self.assertCountEqual(calls, ["test://shared/0/0/0", "test://tiles/1/0/0", "test://tiles/1/1/0"])
        await renderer.render_tile(tile(1, 1, 0, 512))
        self.assertEqual(calls.count("test://shared/0/0/0"), 2)


class HttpRenderTest(unittest.IsolatedAsyncioTestCase):
    @classmethod
    def setUpClass(cls):
        cls.requests = []

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                cls.requests.append(self.path)
                if self.path == "/points.geojson":
                    data = POINTS
                elif self.path.startswith("/parallel/"):
                    try:
                        cls.barrier.wait()
                    except BrokenBarrierError:
                        self.send_error(500, "requests did not overlap")
                        return
                    data = POINTS
                elif self.path == "/redirect":
                    self.send_response(302)
                    self.send_header("Location", "/points.geojson")
                    self.end_headers()
                    return
                elif self.path == "/source.json":
                    data = json.dumps(
                        {"tiles": [f"{cls.base}/tiles/{{z}}/{{x}}/{{y}}.pbf"], "minzoom": 0, "maxzoom": 0}
                    ).encode()
                elif self.path == "/tiles/0/0/0.pbf":
                    data = b""  # An empty MVT is a valid empty tile.
                elif self.path == "/offline":
                    self.close_connection = True
                    return
                else:
                    self.send_error(403 if self.path == "/forbidden" else 500 if self.path == "/error" else 404)
                    return
                self.send_response(200)
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, *args):
                pass

        cls.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        cls.base = f"http://127.0.0.1:{cls.server.server_port}"
        cls.thread = Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()
        cls.thread.join()

    async def asyncSetUp(self):
        self.view = ml2drender.View((140.0, 37.0), 4.0, 64, 32)
        self.expected = await render(STYLE, self.view, load)
        self.empty = bytes([255]) * (64 * 32 * 4)

    def style(self, path):
        return {**STYLE, "sources": {"points": {"type": "geojson", "data": self.base + path}}}

    async def test_default_http(self):
        self.assertEqual(await render(self.style("/points.geojson"), self.view), self.expected)
        self.assertEqual(await render(self.style("/points.geojson"), self.view, load=None), self.expected)
        self.assertEqual(await render(self.style("/redirect"), self.view), self.expected)

    async def test_missing(self):
        self.assertEqual(await render(self.style("/missing"), self.view), self.empty)

    async def test_http_errors(self):
        for path, status in [("/forbidden", 403), ("/error", 500)]:
            with self.subTest(status=status), self.assertRaises(httpx.HTTPStatusError) as raised:
                await render(self.style(path), self.view)
            self.assertEqual(raised.exception.response.status_code, status)

    async def test_network_error(self):
        with self.assertRaises(httpx.RequestError):
            await render(self.style("/offline"), self.view)

    async def test_staged_resources(self):
        style = copy.deepcopy(STYLE)
        style["sources"]["points"] = {"type": "vector", "url": self.base + "/source.json"}
        style["layers"][1]["source-layer"] = "points"
        self.assertEqual(await render(style, self.view), self.empty)
        self.assertIn("/source.json", self.requests)
        self.assertIn("/tiles/0/0/0.pbf", self.requests)
        style["sources"]["points"] = {
            "type": "vector",
            "tiles": [self.base + "/missing/{z}/{x}/{y}.pbf"],
            "maxzoom": 0,
        }
        self.assertEqual(await render(style, self.view), self.empty)

    async def test_http_loads_are_shared_only_within_each_loop(self):
        type(self).barrier = Barrier(2, timeout=5)
        path = "/parallel/loops"
        renderer = ml2drender.MapRenderer(self.style(path))

        async def pair():
            return await asyncio.gather(renderer.render_view(self.view), renderer.render_view(self.view))

        local, worker = await asyncio.gather(pair(), asyncio.to_thread(asyncio.run, pair()))
        self.assertEqual([image.data for image in local + worker], [self.expected] * 4)
        self.assertEqual(self.requests.count(path), 2)

    async def test_default_http_loads_overlap(self):
        type(self).barrier = Barrier(2, timeout=2)
        style = two_sources(self.base + "/parallel/first", self.base + "/parallel/second")

        async def points(url):
            return POINTS

        expected = await render(style, self.view, points)
        self.assertEqual(await asyncio.wait_for(render(style, self.view), timeout=4), expected)


class TestStateOverrides(unittest.IsolatedAsyncioTestCase):
    async def test_global_and_feature_state(self):
        style = {
            "version": 8,
            "state": {"bg": {"default": "#000000"}},
            "sources": {
                "g": {
                    "type": "geojson",
                    "data": {
                        "type": "Feature",
                        "id": 1,
                        "geometry": {"type": "Point", "coordinates": [0, 0]},
                        "properties": {},
                    },
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": ["global-state", "bg"]}},
                {
                    "id": "pt",
                    "type": "circle",
                    "source": "g",
                    "paint": {
                        "circle-radius": 6,
                        "circle-color": ["coalesce", ["feature-state", "color"], "#ffffff"],
                    },
                },
            ],
        }
        view = ml2drender.View(center=(0, 0), zoom=0, width=32, height=32)
        renderer = ml2drender.MapRenderer(style)

        def px(img, x, y):
            i = (y * img.width + x) * 4
            return tuple(img.data[i : i + 4])

        base = await renderer.render_view(view)
        self.assertEqual(px(base, 0, 0), (0, 0, 0, 255))
        self.assertEqual(px(base, 16, 16), (255, 255, 255, 255))

        overridden = await renderer.render_view(
            view,
            global_state={"bg": "#112233"},
            feature_state=[ml2drender.FeatureState(source="g", id=1, state={"color": "#ff0000"})],
        )
        self.assertEqual(px(overridden, 0, 0), (0x11, 0x22, 0x33, 255))
        self.assertEqual(px(overridden, 16, 16), (255, 0, 0, 255))

        # Subsequent render without overrides restores defaults.
        self.assertEqual((await renderer.render_view(view)).data, base.data)

        with self.assertRaises(TypeError):
            await renderer.render_view(view, global_state=["bad"])  # type: ignore[arg-type]
        with self.assertRaises(ValueError):
            await renderer.render_view(
                view, feature_state=[ml2drender.FeatureState(source="g", id=float("nan"), state={})]
            )

    async def test_fetch_error_and_cancellation_preserve_cached_tiles(self):
        calls: list[str] = []
        fail_next = False
        cancel_gate = asyncio.Event()
        started = asyncio.Event()

        async def loader(url: str):
            calls.append(url)
            if url == "test://1/1/0":
                if fail_next:
                    raise OSError("transient 500")
                started.set()
                await cancel_gate.wait()

        style = copy.deepcopy(STYLE)
        style["sources"]["points"] = {"type": "vector", "tiles": ["test://{z}/{x}/{y}"]}
        style["layers"] = [{**STYLE["layers"][1], "source-layer": "points"}]
        renderer = ml2drender.MapRenderer(style, loader)

        # Warm tile 1/0/0 into the live renderer cache.
        await renderer.render_tile(tile(1, 0, 0, 512))
        self.assertEqual(calls, ["test://1/0/0"])

        # A transient loader error on tile 1/1/0 must not evict tile 1/0/0.
        fail_next = True
        with self.assertRaises(OSError):
            await renderer.render_tile(tile(1, 1, 0, 512))
        await renderer.render_tile(tile(1, 0, 0, 512))
        self.assertEqual(calls, ["test://1/0/0", "test://1/1/0"])

        # Cancelling tile 1/1/0 mid-flight must not evict tile 1/0/0 either.
        fail_next = False
        task = asyncio.create_task(renderer.render_tile(tile(1, 1, 0, 512)))
        await asyncio.wait_for(started.wait(), timeout=2)
        task.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await task
        await renderer.render_tile(tile(1, 0, 0, 512))
        self.assertEqual(calls, ["test://1/0/0", "test://1/1/0", "test://1/1/0"])

    async def test_to_style_resolves_ref_layers_and_optional_sources(self):
        datum = {
            "type": "GeodeticReferenceFrame",
            "name": "WGS 84",
            "ellipsoid": {"name": "WGS 84", "semi_major_axis": 6378137, "inverse_flattening": 298.257223563},
        }
        longlat = {"type": "GeographicCRS", "name": "WGS 84", "datum": datum}
        style = {
            "version": 8,
            "sources": {
                "pts": {"type": "geojson", "data": {"type": "FeatureCollection", "features": []}},
                "vid": {
                    "type": "video",
                    "urls": ["https://example.com/v.mp4"],
                    "coordinates": [[0, 1], [1, 1], [1, 0], [0, 0]],
                },
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#fff"}},
                {"id": "parent", "type": "circle", "source": "pts", "paint": {"circle-color": "#f00"}},
                {"id": "child", "ref": "parent", "paint": {"circle-color": "#00f"}},
                {"id": "vid-parent", "type": "raster", "source": "vid"},
                {"id": "vid-child", "ref": "vid-parent", "paint": {"raster-opacity": 0.5}},
            ],
        }
        out = (
            ml2drender.MapRenderer(style)
            .projected(ml2drender.Crs(longlat, name="longlat"))
            .to_style(lambda src: f"https://example.com/{src}/{{z}}/{{x}}/{{y}}.pbf")
        )
        ids = [layer["id"] for layer in out["layers"]]
        self.assertEqual(ids, ["bg", "parent", "child"])
        self.assertEqual(out["layers"][2]["source"], "pts")
        self.assertEqual(out["layers"][2]["source-layer"], "pts")
        self.assertNotIn("ref", out["layers"][2])
        self.assertEqual(out["layers"][2]["paint"], {"circle-color": "#00f"})

        no_sources = {"version": 8, "layers": [{"id": "bg", "type": "background"}]}
        out_empty = (
            ml2drender.MapRenderer(no_sources)
            .projected(ml2drender.Crs(longlat, name="longlat"))
            .to_style(lambda src: src)
        )
        self.assertEqual(out_empty["sources"], {})

    async def test_compiled_style_reused_across_renderers_and_threads(self):
        style = copy.deepcopy(STYLE)
        style["sources"]["points"]["data"] = {
            "type": "Feature",
            "properties": {"start": 1900},
            "geometry": {"type": "Point", "coordinates": [140, 37]},
        }
        started = {"points": ["<=", ["get", "start"], ["global-state", "year"]]}
        view = ml2drender.View((140, 37), 3, 32, 32)
        expected_1900 = (
            await ml2drender.MapRenderer(style, source_filters=started).render_view(view, global_state={"year": 1900})
        ).data
        expected_1899 = (
            await ml2drender.MapRenderer(style, source_filters=started).render_view(view, global_state={"year": 1899})
        ).data
        self.assertNotEqual(expected_1900, expected_1899)

        compiled = ml2drender.CompiledStyle(style, source_filters=started)
        # Mutating the input dict after compilation does not affect the compiled snapshot.
        style["layers"][0]["paint"]["background-color"] = "#000000"

        with self.assertRaisesRegex(TypeError, "source_filters"):
            ml2drender.MapRenderer(compiled, source_filters=started)
        with self.assertRaises(TypeError):
            ml2drender.CompiledStyle({"version": 8})
        with self.assertRaises(TypeError):
            ml2drender.CompiledStyle(STYLE, source_filters=["not", "a", "mapping"])
        with self.assertRaises(RuntimeError):
            ml2drender.CompiledStyle(STYLE, source_filters={"points": ["unknown"]})

        # Separate renderers with ttl=0 and multi-worker pools share one compiled style across threads.
        def draw_in_thread(year: int) -> bytes:
            async def run() -> bytes:
                r = ml2drender.MapRenderer(compiled, cache_ttl=0, max_workers=2)
                imgs = await asyncio.gather(
                    r.render_view(view, global_state={"year": year}),
                    r.render_view(view, global_state={"year": year}),
                )
                self.assertEqual(imgs[0].data, imgs[1].data)
                return imgs[0].data

            return asyncio.run(run())

        years = [1900, 1899, 1900, 1899]
        results: list[bytes | None] = [None] * len(years)
        threads = [
            Thread(target=lambda i=i, y=y: results.__setitem__(i, draw_in_thread(y))) for i, y in enumerate(years)
        ]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        for y, data in zip(years, results, strict=True):
            self.assertEqual(data, expected_1900 if y == 1900 else expected_1899)

        # ProjectedRenderer.to_style still works from a CompiledStyle snapshot without source_filters leaking.
        datum = {
            "type": "GeodeticReferenceFrame",
            "name": "WGS 84",
            "ellipsoid": {"name": "WGS 84", "semi_major_axis": 6378137, "inverse_flattening": 298.257223563},
        }
        longlat = {"type": "GeographicCRS", "name": "WGS 84", "datum": datum}
        out = (
            ml2drender.MapRenderer(compiled)
            .projected(ml2drender.Crs(longlat, name="longlat"))
            .to_style(lambda src: f"https://example.com/{src}/{{z}}/{{x}}/{{y}}.pbf")
        )
        self.assertEqual(out["layers"][0]["paint"]["background-color"], "#ffffff")
        self.assertNotIn("ml2drender:source-filters", out)


if __name__ == "__main__":
    unittest.main()

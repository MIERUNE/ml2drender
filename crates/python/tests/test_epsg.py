import unittest

from ml2drender import Crs, MapRenderer, ProjectedBox, Tile, TileMatrixSet


class EpsgTest(unittest.IsolatedAsyncioTestCase):
    def test_catalog(self):
        codes = Crs.epsg_codes()
        self.assertEqual(codes, sorted(set(codes)))
        self.assertIn(6677, codes)
        for code in codes:
            crs = Crs.epsg(code)
            self.assertEqual(crs.name, f"EPSG:{code}")
            self.assertEqual(crs.projjson["id"], {"authority": "EPSG", "code": code})
        Crs.epsg(6677).projjson["id"].clear()
        self.assertEqual(Crs.epsg(6677).projjson["id"]["code"], 6677)
        for invalid in (True, 1.5, None):
            with self.assertRaises(TypeError):
                Crs.epsg(invalid)
        for missing in (-1, 0, 999999, 2**64):
            with self.assertRaises(ValueError):
                Crs.epsg(missing)

    async def test_utm_tile_and_box(self):
        renderer = MapRenderer(
            {
                "version": 8,
                "sources": {"g": {"type": "geojson", "data": {"type": "Point", "coordinates": [141, 0]}}},
                "layers": [{"id": "point", "type": "circle", "source": "g"}],
            }
        )
        utm = renderer.projected(Crs.epsg(32654))
        x, y = utm.project((141, 0))
        self.assertAlmostEqual(x, 500000)
        self.assertAlmostEqual(y, 0)
        lng, lat = utm.unproject((x, y))
        self.assertAlmostEqual(lng, 141)
        self.assertAlmostEqual(lat, 0)
        self.assertIsNone(utm.unproject((1e10, 0)))
        with self.assertRaises(ValueError):
            utm.project((float("inf"), 0))
        with self.assertRaises(ValueError):
            utm.unproject((0, float("nan")))
        image = await utm.render(ProjectedBox((468000, -32000, 532000, 32000), 64))
        self.assertEqual(image.data[(32 * 64 + 32) * 4 + 3], 255)
        self.assertEqual(image.data[3], 0)
        grid = TileMatrixSet((468000, 32000), 64000)
        tiled = renderer.projected(Crs.epsg(32654, tile_matrix_set=grid))
        tile = await tiled.render_tile(Tile(0, 0, 0, tile_size=64))
        self.assertEqual(tile.data, image.data)
        renderer.close()
        renderer.close()
        self.assertTrue(await tile.to_png())
        with self.assertRaisesRegex(RuntimeError, "closed"):
            await tiled.render_tile(Tile(0, 0, 0))

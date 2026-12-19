"""MapLibre style 2D renderer with asynchronous HTTP resource fetching.

The API is that of the JavaScript packages (``@ml2drender/wasm`` and ``@ml2drender/node``), with
Python names; this module is a port of their ``api.ts``.
"""

import asyncio
import copy
import functools
import json
import math
import time
from collections.abc import Awaitable, Callable, Sequence
from contextlib import AsyncExitStack
from dataclasses import dataclass
from typing import Any, NamedTuple

import httpx

from . import _native

__all__ = [
    "Crs",
    "FeatureState",
    "LngLatBox",
    "MapRenderer",
    "ProjectedBox",
    "ProjectedRenderer",
    "RenderedImage",
    "SourceTile",
    "Tile",
    "TileMatrixSet",
    "View",
]

Loader = Callable[[str], Awaitable[bytes | None]]


@dataclass(frozen=True)
class View:
    """A camera, of Web Mercator (:meth:`MapRenderer.render_view`) or of a CRS (:meth:`ProjectedRenderer.render_view`).

    ``center`` is (lng, lat) in degrees of the image center. ``zoom`` is the MapLibre GL JS zoom: the world (in a
    CRS: tile 0/0/0 of its grid) is ``512 * 2**zoom`` CSS pixels wide. ``bearing`` is degrees clockwise from north (in
    a CRS: from its y axis) of the direction that is up. The image is ``width`` x ``height`` CSS pixels (positive
    integers), times ``pixel_ratio`` in pixels. ``margin`` CSS pixels are drawn around it and cropped, so that labels
    near the edge are placed as in a larger map.
    """

    center: tuple[float, float]
    zoom: float
    width: int
    height: int
    bearing: float = 0.0
    pixel_ratio: float = 1.0
    margin: int = 0


@dataclass(frozen=True)
class Tile:
    """An XYZ tile: ``z`` in 0..=30, ``x`` from the west and ``y`` from the north in 0..2**z, ``tile_size`` CSS
    pixels square (in a CRS: wide). ``pixel_ratio`` and ``margin`` are those of :class:`View`."""

    z: int
    x: int
    y: int
    tile_size: int = 256
    pixel_ratio: float = 1.0
    margin: int = 0


@dataclass(frozen=True)
class LngLatBox:
    """A longitude/latitude box in Web Mercator. The image has the box's aspect ratio, ``size`` CSS pixels on its
    long side, at the zoom that fits the box into it.

    ``bbox`` is (west, south, east, north) in degrees; ``west > east`` crosses the antimeridian. Latitudes are
    clamped to Web Mercator's ±85.0511°. ``pixel_ratio`` and ``margin`` are those of :class:`View`.
    """

    bbox: tuple[float, float, float, float]
    size: int
    pixel_ratio: float = 1.0
    margin: int = 0


@dataclass(frozen=True)
class ProjectedBox:
    """A box of a CRS (see :meth:`MapRenderer.projected`).

    ``bbox`` is (min x, min y, max x, max y) in CRS units (degrees for longlat), easting/longitude first whatever
    the CRS's axis order, with the CRS's y axis up. The image has the box's aspect ratio and ``size`` CSS pixels on
    its long side. ``pixel_ratio`` and ``margin`` are those of :class:`View`. For a rotated view, use
    :meth:`ProjectedRenderer.render_view`.

    Vector layers are drawn with projected vertices; raster, hillshade and color-relief are rendered in Web
    Mercator and warped.
    """

    bbox: tuple[float, float, float, float]
    size: int
    pixel_ratio: float = 1.0
    margin: int = 0


class TileMatrixSet(NamedTuple):
    """MapLibre GL JS's ``TileMatrixSet`` (``addProjection``).

    Tile 0/0/0 is the square of side ``extent_at_zoom0`` whose top-left corner is ``origin`` (min x, max y), in CRS
    units. Each zoom splits every tile in four; x grows east, y south.

    Use it when the tiles are shown by MapLibre GL JS, with the grid given to its ``addProjection``. For a published
    grid (a TileMatrixSet registry, an OGC API - Tiles server, a national grid), or one this form cannot describe
    (scales not halved at each level, tiles not square or not 2^z x 2^z, a fixed list of levels), pass an OGC 2D
    TileMatrixSet (2.0) as a dict instead, whose ``tileMatrices`` are the zoom levels (``cellSize``,
    ``pointOfOrigin`` in the CRS's axis order, ``cornerOfOrigin``, ``tileWidth``, ``tileHeight``, ``matrixWidth``
    and ``matrixHeight`` are read; ``variableMatrixWidths`` are not supported). A ``TileMatrixSet`` is the OGC set
    whose level z has 512 x 512 px tiles, ``cellSize`` = ``extent_at_zoom0 / 512 / 2**z`` and 2^z x 2^z tiles.
    """

    origin: tuple[float, float]
    extent_at_zoom0: float


@dataclass(frozen=True)
class Crs:
    """A CRS, with MapLibre GL JS's tile grid and name for it: what ``addProjection`` registers.

    ``projjson`` is the PROJJSON (a dict) of a geographic or projected CRS (or of a bound or compound CRS of one).
    Supported methods: Transverse Mercator, Mercator, Pseudo Mercator, Lambert Conic Conformal, Albers Equal Area,
    Equidistant Conic, Polar and Oblique Stereographic, Hotine Oblique Mercator, Krovak (North Orientated),
    Cassini-Soldner, American Polyconic, Lambert Azimuthal Equal Area, Azimuthal Equidistant, Lambert Cylindrical
    Equal Area, Equidistant Cylindrical, Orthographic, Equal Earth, Mollweide, Robinson, Sinusoidal, Natural Earth,
    Winkel Tripel, Miller Cylindrical and PROJ's Geostationary Satellite, without datum shifts.

    ``tile_matrix_set`` is the CRS's tile grid, which a CRS does not have by itself: a :class:`TileMatrixSet` or an
    OGC 2D TileMatrixSet dict. Required by ``render_tile``, ``get_tile`` and ``render_view`` (whose zoom is the
    grid's); ``render`` of a box works without it. ``name`` is the name GL JS knows the CRS by (``addProjection``'s
    ``name``, ``projection.type`` of ``to_style``'s style); required by ``to_style`` only.
    """

    projjson: dict[str, Any]
    tile_matrix_set: TileMatrixSet | dict[str, Any] | None = None
    name: str | None = None


@dataclass(frozen=True)
class FeatureState:
    """A ``["feature-state", ...]`` override for one feature during a render.

    ``source`` is a source id in the style; ``source_layer`` is the source layer name for vector sources (omit for
    GeoJSON sources); ``id`` is a string or finite number (matched by its string form as in MapLibre GL JS);
    ``state`` is a dict of state properties for ``["feature-state", key]``.
    """

    source: str
    id: str | int | float
    state: dict[str, Any]
    source_layer: str | None = None


@dataclass(frozen=True)
class SourceTile:
    """A source of the style in tile ``z/x/y`` of a CRS's grid (see :meth:`ProjectedRenderer.get_tile`).

    ``source`` is a vector, GeoJSON, raster, raster-dem or image source of the style. ``z`` is a zoom level of the
    grid (an index of an OGC set's ``tileMatrices``); ``x`` counts from the grid's west edge, ``y`` from its north
    edge (south for ``cornerOfOrigin: "bottomLeft"``).
    """

    source: str
    z: int
    x: int
    y: int


@dataclass(frozen=True)
class RenderedImage:
    """A rendered image: ``width`` x ``height`` pixels (CSS pixels times ``pixel_ratio``) of non-premultiplied RGBA8
    ``data``, row by row. The encoders run on a thread without the GIL."""

    width: int
    height: int
    data: bytes

    async def to_png(self) -> bytes:
        """Lossless RGBA8 PNG."""
        return await asyncio.to_thread(_native.encode_png, self.data, self.width, self.height)

    async def to_webp(self) -> bytes:
        """Lossless WebP."""
        return await asyncio.to_thread(_native.encode_webp, self.data, self.width, self.height)

    async def to_jpeg(self, quality: float) -> bytes:
        """JPEG of ``quality`` (1–100, rounded and clamped), flattened over black."""
        if not math.isfinite(quality):
            raise ValueError("quality must be finite")
        quality = min(100, max(1, _round(quality)))
        return await asyncio.to_thread(_native.encode_jpeg, self.data, self.width, self.height, quality)


class _CoreView(NamedTuple):
    """A Mercator camera, checked, as ``_native.Renderer.set_view`` takes it; ``tiled`` for a tile of the grid."""

    lng: float
    lat: float
    zoom: float
    bearing: float
    width: int
    height: int
    pixel_ratio: float
    margin: int
    tiled: bool


class _CoreBox(NamedTuple):
    """A box of a CRS (PROJJSON text) turned around its center by ``bearing``, checked, as
    ``_native.Renderer.set_projected_view`` takes it."""

    projjson: str
    bbox: tuple[float, float, float, float]
    bearing: float
    width: int
    height: int
    pixel_ratio: float
    margin: int
    tiled: bool


class _CoreState(NamedTuple):
    """Serialized per-render state overrides (None restores defaults / clears)."""

    global_state: str | None
    feature_state: str | None


def _core_state(
    global_state: dict[str, Any] | None,
    feature_state: Sequence[FeatureState] | None,
) -> _CoreState:
    global_json: str | None = None
    if global_state is not None:
        if not isinstance(global_state, dict):
            raise TypeError("global_state must be a dict")
        global_json = json.dumps(global_state)
    feature_json: str | None = None
    if feature_state is not None:
        if isinstance(feature_state, (str, bytes)) or not isinstance(feature_state, Sequence):
            raise TypeError("feature_state must be a sequence of FeatureState")
        entries = []
        for entry in feature_state:
            if not isinstance(entry, FeatureState):
                raise TypeError("feature_state entries must be FeatureState")
            if not isinstance(entry.source, str) or not entry.source:
                raise TypeError("feature_state.source must be a non-empty string")
            if entry.source_layer is not None and not isinstance(entry.source_layer, str):
                raise TypeError("feature_state.source_layer must be a string")
            if isinstance(entry.id, bool) or not (
                isinstance(entry.id, str) or (isinstance(entry.id, (int, float)) and math.isfinite(entry.id))
            ):
                raise ValueError("feature_state.id must be a string or finite number")
            if not isinstance(entry.state, dict):
                raise TypeError("feature_state.state must be a dict")
            item: dict[str, Any] = {"source": entry.source, "id": entry.id, "state": entry.state}
            if entry.source_layer is not None:
                item["sourceLayer"] = entry.source_layer
            entries.append(item)
        feature_json = json.dumps(entries)
    return _CoreState(global_json, feature_json)


_MAX_LAT = 85.0511287798066
_UINT32 = 0xFFFFFFFF


def _round(value: float) -> int:
    """JavaScript's ``Math.round`` (halves up, as the core rounds sizes), not Python's (halves to even)."""
    return math.floor(value + 0.5)


def _int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _nonnegative(value: float, name: str) -> float:
    if not math.isfinite(value) or value < 0:
        raise ValueError(f"{name} must be a finite, non-negative number")
    return value


def _margin(value: int) -> int:
    if not _int(value) or not 0 <= value <= _UINT32:
        raise ValueError("margin must be a uint32 integer")
    return value


def _size(width: int, height: int, pixel_ratio: float) -> tuple[int, int, float]:
    for name, value in (("width", width), ("height", height)):
        if not _int(value) or not 1 <= value <= _UINT32:
            raise ValueError(f"{name} must be a positive uint32 integer")
    if not math.isfinite(pixel_ratio) or pixel_ratio <= 0:
        raise ValueError("pixel_ratio must be finite and positive")
    return width, height, pixel_ratio


def _core_view(view: View, tiled: bool) -> _CoreView:
    lng, lat = view.center
    for name, value in (("lng", lng), ("lat", lat), ("zoom", view.zoom), ("bearing", view.bearing)):
        if not math.isfinite(value):
            raise ValueError(f"{name} must be finite")
    width, height, pixel_ratio = _size(view.width, view.height, view.pixel_ratio)
    return _CoreView(lng, lat, view.zoom, view.bearing, width, height, pixel_ratio, _margin(view.margin), tiled)


def _core_box(
    projjson: str,
    bbox: tuple[float, float, float, float],
    width: int,
    height: int,
    pixel_ratio: float,
    margin: int,
    bearing: float = 0.0,
    tiled: bool = False,
) -> _CoreBox:
    margin = _margin(margin)
    width, height, pixel_ratio = _size(width, height, pixel_ratio)
    if not all(math.isfinite(v) for v in (*bbox, bearing)):
        raise ValueError("bbox and bearing must be finite")
    return _CoreBox(projjson, tuple(bbox), bearing, width, height, pixel_ratio, margin, tiled)


def _tile_view(tile: Tile) -> View:
    z, x, y = tile.z, tile.x, tile.y
    if not _int(z) or not 0 <= z <= 30:
        raise ValueError("z must be an integer in 0..=30")
    n = 2**z
    if not _int(x) or not _int(y) or not (0 <= x < n and 0 <= y < n):
        raise ValueError("x and y must be integers in 0..2^z")
    if not _int(tile.tile_size) or tile.tile_size < 1:
        raise ValueError("tile_size must be a positive integer")
    lat = math.degrees(math.atan(math.sinh(math.pi * (1 - 2 * (y + 0.5) / n))))
    return View(
        center=((x + 0.5) / n * 360 - 180, lat),
        # MapLibre's zoom puts the world in 512 CSS pixels at zoom 0.
        zoom=z + math.log2(tile.tile_size / 512),
        width=tile.tile_size,
        height=tile.tile_size,
        pixel_ratio=tile.pixel_ratio,
        margin=tile.margin,
    )


def _fit_size(dx: float, dy: float, size: int) -> tuple[int, int, float]:
    """Width and height of a ``dx`` x ``dy`` box with ``size`` on the long side (at least 1 on the short one), and
    the scale."""
    if not _int(size) or not 1 <= size <= _UINT32:
        raise ValueError("size must be a positive uint32 integer")
    long = max(dx, dy)
    scale = size / long if long > 0 else math.nan
    # A side that is not finite is left for `_size` to reject.
    width, height = (max(1, _round(d * scale)) if math.isfinite(d * scale) else d * scale for d in (dx, dy))
    return width, height, scale


def _fit_lng_lat(box: LngLatBox) -> View:
    west, south, east, north = box.bbox
    if east < west:
        east += 360
    south, north = (max(-_MAX_LAT, min(_MAX_LAT, lat)) for lat in (south, north))
    if not (east > west and north > south):
        raise ValueError("bbox must be (west, south, east, north) with a non-empty area")

    def my(lat: float) -> float:
        # Web Mercator y in world units (0 at the north edge, 1 at the south edge).
        return (1 - math.log(math.tan(math.pi / 4 + lat * math.pi / 360)) / math.pi) / 2

    y0, y1 = my(north), my(south)
    width, height, scale = _fit_size((east - west) / 360, y1 - y0, box.size)
    lng = (west + east) / 2
    return View(
        center=(lng - 360 if lng > 180 else lng, math.degrees(math.atan(math.sinh(math.pi * (1 - (y0 + y1)))))),
        # `scale` is CSS pixels per world.
        zoom=math.log2(scale / 512),
        width=width,
        height=height,
        pixel_ratio=box.pixel_ratio,
        margin=box.margin,
    )


async def _fetch(client: httpx.AsyncClient, url: str) -> bytes | None:
    response = await client.get(url)
    if response.status_code == 404:
        return None
    response.raise_for_status()
    return response.content


class MapRenderer:
    """Render a MapLibre style (the style JSON as a dict) as static 2D RGBA images.

    ``load_resource`` is an async ``load_resource(url)`` returning bytes, or None for a missing resource (HTTP 404);
    its exceptions propagate out of the render. By default resources are fetched with HTTPX, one
    ``httpx.AsyncClient`` per render with redirects enabled; HTTP and network errors other than 404 propagate. URLs
    are passed through as written in the style; use absolute URLs.

    Decoded resources (tiles and their layer geometry, sprites, glyphs) are kept and reused by later renders; the
    first render ``cache_ttl`` seconds or more after they started being kept drops them. 0 disables reuse (and
    drops each layer bucket once drawn, lowering peak memory), ``math.inf`` never expires. Fetched bytes are not
    cached.

    Raises ``TypeError`` if ``style`` is not a JSON-serializable dict with a ``layers`` list. Renders of one
    renderer take turns. Not thread-safe: use it from one thread. Requires asyncio. Decoding and drawing run
    synchronously on the calling thread; the asynchronous API covers resource I/O and encoding.
    """

    def __init__(
        self,
        style: dict[str, Any],
        load_resource: Loader | None = None,
        cache_ttl: float = 300.0,
    ) -> None:
        if not isinstance(style, dict) or not isinstance(style.get("layers"), list):
            raise TypeError("style must be a dict with a layers list")
        if cache_ttl != math.inf:
            _nonnegative(cache_ttl, "cache_ttl")
        self._style_json = json.dumps(style)
        # A snapshot, for `to_style`.
        self._style = copy.deepcopy(style)
        self._load = load_resource
        self._ttl = cache_ttl
        # The reused core and when it was made (none with a TTL of 0).
        self._core: tuple[_native.Renderer, float] | None = None
        # The native renderer has one view: renders of one renderer take turns.
        self._lock = asyncio.Lock()

    async def render_view(
        self,
        view: View,
        *,
        global_state: dict[str, Any] | None = None,
        feature_state: Sequence[FeatureState] | None = None,
    ) -> RenderedImage:
        """Fetch required resources and return a new RGBA image of a Web Mercator camera."""
        return await self._draw(_core_view(view, False), _core_state(global_state, feature_state))

    async def render_tile(
        self,
        tile: Tile,
        *,
        global_state: dict[str, Any] | None = None,
        feature_state: Sequence[FeatureState] | None = None,
    ) -> RenderedImage:
        """:meth:`render_view` of an XYZ tile of the Web Mercator grid, with labels placed so that tiles rendered
        separately join (like MapLibre Native's tile mode).

        A point label crossing the tile's border is drawn whole in both tiles or in neither: point labels crossing
        a tile border are placed first, from the vector tiles' buffers, the same way in both tiles;
        ``symbol-placement: line`` labels and ``symbol-avoid-edges`` labels stay inside the tile, and
        ``line-center`` labels may be cut at the border. No ``margin`` is needed: a tile then needs only the vector
        tiles under it, as long as their buffers hold the point labels reaching into it. Labels near the border may
        therefore differ from :meth:`render_view` of the same area, which places them for that image alone, as GL
        JS does.
        """
        return await self._draw(_core_view(_tile_view(tile), True), _core_state(global_state, feature_state))

    async def render(
        self,
        box: LngLatBox,
        *,
        global_state: dict[str, Any] | None = None,
        feature_state: Sequence[FeatureState] | None = None,
    ) -> RenderedImage:
        """:meth:`render_view` of a longitude/latitude box, ``box.size`` CSS pixels on the long side."""
        return await self.render_view(_fit_lng_lat(box), global_state=global_state, feature_state=feature_state)

    def projected(self, crs: Crs) -> "ProjectedRenderer":
        """This renderer drawing in ``crs``, on its tile grid. Resources loaded for one CRS serve the others, and Web
        Mercator views, too. Raises ``TypeError`` if ``crs.projjson`` is not a dict."""
        return ProjectedRenderer(self, crs)

    async def _draw(self, view: _CoreView | _CoreBox, state: _CoreState) -> RenderedImage:
        data = await self._run(view, None, state)
        width, height = (_round(side * view.pixel_ratio) for side in (view.width, view.height))
        return RenderedImage(width, height, data)

    async def _run(
        self,
        view: _CoreView | _CoreBox,
        source: str | None,
        state: _CoreState | None = None,
    ) -> bytes:
        async with self._lock, AsyncExitStack() as stack:
            native = self._acquire()
            try:
                if isinstance(view, _CoreBox):
                    native.set_projected_view(*view)
                else:
                    native.set_view(*view)
                if state is not None:
                    native.set_global_state(state.global_state)
                    native.set_feature_states(state.feature_state)
                native.set_export_source(source)
                load = self._load
                if load is None:
                    client = await stack.enter_async_context(httpx.AsyncClient(follow_redirects=True))
                    load = functools.partial(_fetch, client)

                async def provide(url: str) -> None:
                    native.provide(url, await load(url))

                # Each batch reveals the next: sources, then tiles, then glyph ranges or raster parents.
                round = 0
                while urls := native.needs():
                    if round >= 32:
                        raise RuntimeError("resource requests did not settle")
                    tasks = [asyncio.create_task(provide(url)) for url in urls]
                    try:
                        await asyncio.gather(*tasks)
                    finally:
                        # gather alone leaves siblings running when one load fails.
                        for task in tasks:
                            task.cancel()
                        await asyncio.gather(*tasks, return_exceptions=True)
                    round += 1
                return native.export_tile() if source is not None else native.render()
            except BaseException:
                # A core whose call failed may be inconsistent: the next render gets a new one.
                if self._core is not None and self._core[0] is native:
                    self._core = None
                raise

    def _acquire(self) -> _native.Renderer:
        """The current core, replaced once older than the cache TTL. With a TTL of 0, each render gets its own."""
        now = time.monotonic()
        if self._core is not None and now - self._core[1] < self._ttl:
            return self._core[0]
        native = _native.Renderer(self._style_json)
        if self._ttl == 0:
            # A core that is not reused drops buckets as soon as they are drawn.
            native.set_keep_buckets(False)
            self._core = None
        else:
            self._core = (native, now)
        return native


class ProjectedRenderer:
    """A :class:`MapRenderer` drawing in a CRS (see :meth:`MapRenderer.projected`)."""

    def __init__(self, renderer: MapRenderer, crs: Crs) -> None:
        if not isinstance(crs.projjson, dict):
            raise TypeError("crs.projjson must be a PROJJSON dict")
        self.crs = crs
        self._renderer = renderer
        self._projjson = json.dumps(crs.projjson)
        grid = crs.tile_matrix_set
        if isinstance(grid, TileMatrixSet):
            grid = {"origin": list(grid.origin), "extentAtZoom0": grid.extent_at_zoom0}
        self._grid = None if grid is None else json.dumps(grid)

    def _tile(self, z: int, x: int, y: int) -> tuple[tuple[float, float, float, float], float, float]:
        """Tile z/x/y of the grid (0/0/0 for the grid's scale only): its box, aspect and units per CSS pixel."""
        if self._grid is None:
            raise TypeError("crs.tile_matrix_set is required for tiles and cameras")
        if not all(_int(v) and 0 <= v <= _UINT32 for v in (z, x, y)):
            raise ValueError("z, x and y must be non-negative integers")
        try:
            return _native.tile_matrix(self._projjson, self._grid, z, x, y)
        except RuntimeError as error:
            raise ValueError(str(error)) from None

    async def render(
        self,
        box: ProjectedBox,
        *,
        global_state: dict[str, Any] | None = None,
        feature_state: Sequence[FeatureState] | None = None,
    ) -> RenderedImage:
        """Fetch required resources and return a new RGBA image of ``box.bbox`` (CRS units). Raises
        ``RuntimeError`` for a CRS the renderer does not support."""
        min_x, min_y, max_x, max_y = box.bbox
        width, height, _ = _fit_size(max_x - min_x, max_y - min_y, box.size)
        return await self._renderer._draw(
            _core_box(self._projjson, box.bbox, width, height, box.pixel_ratio, box.margin),
            _core_state(global_state, feature_state),
        )

    async def render_tile(
        self,
        tile: Tile,
        *,
        global_state: dict[str, Any] | None = None,
        feature_state: Sequence[FeatureState] | None = None,
    ) -> RenderedImage:
        """:meth:`render` of tile ``z/x/y`` of the CRS's grid, ``tile_size`` CSS pixels wide and as high as the
        grid's tiles are (square in a :class:`TileMatrixSet`). Zoom levels and ranges of ``z``, ``x`` and ``y`` are
        the grid's. Labels are placed so that tiles rendered separately join, as in :meth:`MapRenderer.render_tile`.
        Raises ``TypeError`` without a ``tile_matrix_set`` and ``ValueError`` for a tile not of the grid."""
        if not _int(tile.tile_size) or tile.tile_size < 1:
            raise ValueError("tile_size must be a positive integer")
        bbox, aspect, _ = self._tile(tile.z, tile.x, tile.y)
        height = max(1, _round(tile.tile_size * aspect))
        view = _core_box(self._projjson, bbox, tile.tile_size, height, tile.pixel_ratio, tile.margin, tiled=True)
        return await self._renderer._draw(view, _core_state(global_state, feature_state))

    async def render_view(
        self,
        view: View,
        *,
        global_state: dict[str, Any] | None = None,
        feature_state: Sequence[FeatureState] | None = None,
    ) -> RenderedImage:
        """:meth:`render` of MapLibre GL JS's camera in the CRS (registered with ``addProjection``): ``center`` in
        degrees, a tile of the grid's first level (tile 0/0/0 of a :class:`TileMatrixSet`) 512 CSS pixels wide at
        zoom 0, turned around ``center`` by ``bearing``. Raises ``TypeError`` without a ``tile_matrix_set`` and
        ``ValueError`` for a center outside the CRS."""
        lng, lat = view.center
        if not all(math.isfinite(v) for v in (lng, lat, view.zoom, view.bearing)):
            raise ValueError("center, zoom and bearing must be finite")
        x, y = _native.project(self._projjson, lng, lat)
        if not (math.isfinite(x) and math.isfinite(y)):
            raise ValueError("center is outside the CRS")
        # CRS units per CSS pixel.
        unit = self._tile(0, 0, 0)[2] / 2**view.zoom
        w, h = view.width / 2 * unit, view.height / 2 * unit
        # The box at bearing 0, which the core turns around its center.
        box = _core_box(
            self._projjson,
            (x - w, y - h, x + w, y + h),
            view.width,
            view.height,
            view.pixel_ratio,
            view.margin,
            bearing=view.bearing,
        )
        return await self._renderer._draw(box, _core_state(global_state, feature_state))

    async def get_tile(self, tile: SourceTile) -> bytes:
        """Fetch the data of ``tile.source`` and return it in tile ``z/x/y`` of the CRS's grid, for MapLibre GL JS
        to draw the style in the CRS from (see :meth:`to_style`), not a picture of the map:

        - vector / GeoJSON: a vector tile (MVT, extent 4096). Layers, features and properties are kept as they are
          (a GeoJSON source's layer is named after the source).
        - raster / image: a 512 px PNG of the source as a raster layer with default paint draws it.
        - raster-dem: a 512 px PNG of its elevations in the ``terrarium`` encoding.

        Source data is fetched at the zoom of the tile drawn at 512 CSS pixels.
        """
        if not isinstance(tile.source, str) or not tile.source:
            raise TypeError("source must be a source id")
        box = _core_box(self._projjson, self._tile(tile.z, tile.x, tile.y)[0], 512, 512, 1.0, 0)
        return await self._renderer._run(box, tile.source)

    def to_style(self, tiles: Callable[[str], str]) -> dict[str, Any]:
        """The style for MapLibre GL JS to draw in the CRS (registered with ``addProjection`` as ``crs.name``) from
        tiles of :meth:`get_tile`, whose URL templates (``{z}/{x}/{y}`` of the CRS's grid) ``tiles(source)`` gives
        for each source: vector and GeoJSON sources become vector sources (layers of a GeoJSON source read the layer
        named after it), raster and image sources raster sources, raster-dem sources terrarium ones, all of 512 px
        tiles. Layers of other sources (video) are left out. The style is the one given to :class:`MapRenderer`."""
        name = self.crs.name
        if not isinstance(name, str) or not name:
            raise TypeError("crs.name is required for to_style")
        style = self._renderer._style
        sources: dict[str, Any] = {}
        for source_id, source in style["sources"].items():
            common: dict[str, Any] = {"tiles": [tiles(source_id)]}
            if source.get("attribution"):
                common["attribution"] = source["attribution"]
            kind = source["type"]
            if kind in ("vector", "geojson"):
                sources[source_id] = {"type": "vector", **common}
            elif kind in ("raster", "image"):
                sources[source_id] = {"type": "raster", "tileSize": 512, **common}
            elif kind == "raster-dem":
                sources[source_id] = {"type": "raster-dem", "tileSize": 512, "encoding": "terrarium", **common}
        layers = []
        for layer in style["layers"]:
            source = layer.get("source")
            if not isinstance(source, str):
                layers.append(layer)
            elif source in sources:
                geojson = style["sources"][source]["type"] == "geojson"
                layers.append({**layer, "source-layer": source} if geojson else layer)
        return copy.deepcopy({**style, "projection": {"type": name}, "sources": sources, "layers": layers})

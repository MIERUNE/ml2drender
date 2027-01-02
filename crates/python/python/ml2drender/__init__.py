"""MapLibre style 2D renderer with asynchronous HTTP resource fetching.

The API is that of the JavaScript packages (``@ml2d/render`` and ``@ml2d/render-node``), with
Python names; this module is a port of their ``api.ts``.
"""

import asyncio
import copy
import json
import math
from collections.abc import Awaitable, Callable, Mapping, Sequence
from dataclasses import dataclass, field
from functools import partial
from typing import Any, Literal, NamedTuple, TypedDict

from . import _native
from ._workers import Loader as Loader
from ._workers import OnResourceError, ResourceFailure, TileRetention, _CoreBox, _CoreState, _CoreView
from ._workers import RenderPool as _RenderPool

__all__ = [
    "Attribution",
    "CompiledStyle",
    "Crs",
    "FeatureState",
    "ImageFormat",
    "LngLatBox",
    "MapRenderer",
    "ProjectedBox",
    "ProjectedRenderer",
    "RenderedImage",
    "ResourceFailure",
    "SourceTile",
    "Tile",
    "TileMatrixSet",
    "TileRetention",
    "View",
]


@dataclass(frozen=True)
class View:
    """A camera, of Web Mercator (:meth:`MapRenderer.render_view`) or of a CRS (:meth:`ProjectedRenderer.render_view`).

    ``center`` is (lng, lat) in degrees of the image center. ``zoom`` is the MapLibre GL JS zoom: the world (in a
    CRS: tile 0/0/0 of its grid) is ``512 * 2**zoom`` CSS pixels wide. ``bearing`` is degrees clockwise from north (in
    a CRS: from its y axis) of the direction that is up. The image is ``width`` x ``height`` CSS pixels (positive
    integers), times ``pixel_ratio`` in pixels. ``margin`` CSS pixels are drawn around it and cropped, so that labels
    near the edge are placed as in a larger map. ``pitch`` tilts a still image from 0 to 85 degrees.
    Projected views require zero pitch.
    """

    center: tuple[float, float]
    zoom: float
    width: int
    height: int
    bearing: float = 0.0
    pixel_ratio: float = 1.0
    margin: int = 0
    pitch: float = 0.0

    @property
    def pixels(self) -> tuple[int, int]:
        """Output (width, height) in device pixels after cropping the margin."""
        return _pixels(*_size(self.width, self.height, self.pixel_ratio))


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

    @property
    def pixels(self) -> tuple[int, int]:
        """Output (width, height) on a square grid, in device pixels after cropping the margin.
        For a non-square grid use :meth:`ProjectedRenderer.tile_pixels`."""
        return _pixels(*_size(self.tile_size, self.tile_size, self.pixel_ratio))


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

    @property
    def pixels(self) -> tuple[int, int]:
        """Output (width, height) in device pixels after fitting in Web Mercator and cropping the margin."""
        return _fit_lng_lat(self).pixels


@dataclass(frozen=True)
class ProjectedBox:
    """A box of a CRS (see :meth:`MapRenderer.projected`).

    ``bbox`` is (min x, min y, max x, max y) in CRS units (degrees for longlat), easting/longitude first whatever
    the CRS's axis order, with the CRS's y axis up. The image has the box's aspect ratio and ``size`` CSS pixels on
    its long side, or is ``width`` x ``height`` CSS pixels (give one or the other). If the aspect ratio of the
    latter is not the box's, CRS units are scaled differently in x and y: shapes stretch, while line widths,
    circles, labels, icons and patterns do not. The style's zoom is that of the geometric mean of the two scales.
    ``pixel_ratio`` and ``margin`` are those of :class:`View`. For a rotated view, use
    :meth:`ProjectedRenderer.render_view`.

    Vector layers are drawn with projected vertices; raster, hillshade and color-relief are rendered in Web
    Mercator and warped.
    """

    bbox: tuple[float, float, float, float]
    size: int | None = None
    pixel_ratio: float = 1.0
    margin: int = 0
    width: int | None = field(default=None, kw_only=True)
    height: int | None = field(default=None, kw_only=True)

    def _css_size(self) -> tuple[int, int]:
        if (self.size is None) == (self.width is None and self.height is None):
            raise TypeError("a box takes either size, or width and height")
        if self.size is None:
            width, height, _ = _size(self.width, self.height, 1.0)
            return width, height
        min_x, min_y, max_x, max_y = self.bbox
        dx, dy = max_x - min_x, max_y - min_y
        if not (dx > 0 and dy > 0 and math.isfinite(dx) and math.isfinite(dy)):
            raise ValueError("bbox must be (min_x, min_y, max_x, max_y) with a finite, non-empty area")
        return _native.fit_size(dx, dy, _long_side(self.size))

    @property
    def pixels(self) -> tuple[int, int]:
        """Output (width, height) in device pixels after fitting in CRS units and cropping the margin."""
        min_x, min_y, max_x, max_y = self.bbox
        if not (max_x > min_x and max_y > min_y):
            raise ValueError("bbox must be (min_x, min_y, max_x, max_y) with a non-empty area")
        width, height = self._css_size()
        return _pixels(*_size(width, height, self.pixel_ratio))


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
    Equidistant Conic, Polar and Oblique Stereographic, Hotine Oblique Mercator, Krovak, Colombia Urban,
    Cassini-Soldner, American Polyconic, Lambert Azimuthal Equal Area, Azimuthal Equidistant, Lambert Cylindrical Equal
    Area, Equidistant Cylindrical, Orthographic, Equal Earth, Mollweide, Robinson, Sinusoidal, Natural Earth, Winkel
    Tripel, Aitoff, Hammer, Eckert IV and VI, Gnomonic, Vertical Perspective (spherical), Miller Cylindrical and PROJ's
    Geostationary Satellite, without datum shifts. Coordinates are east and north: negate those of a CRS that counts to
    the west or south.

    ``tile_matrix_set`` is the CRS's tile grid, which a CRS does not have by itself: a :class:`TileMatrixSet` or an
    OGC 2D TileMatrixSet dict. Required by ``render_tile``, ``get_tile`` and ``render_view`` (whose zoom is the
    grid's); ``render`` of a box works without it. ``name`` is the name GL JS knows the CRS by (``addProjection``'s
    ``name``, ``projection.type`` of ``to_style``'s style); required by ``to_style`` only.
    """

    projjson: dict[str, Any]
    tile_matrix_set: TileMatrixSet | dict[str, Any] | None = None
    name: str | None = None

    @staticmethod
    def epsg_codes() -> list[int]:
        """Available numeric EPSG codes in ascending order."""
        return _native.epsg_codes()

    @classmethod
    def epsg(cls, code: int, tile_matrix_set: TileMatrixSet | dict[str, Any] | None = None) -> "Crs":
        """Resolve a numeric code offline, with a fresh PROJJSON dict and a name such as ``EPSG:6677``.

        Raises ``ValueError`` for codes outside the catalog. Supply a grid for tiles and cameras.
        """
        if isinstance(code, bool) or not isinstance(code, int):
            raise TypeError("expected an integer EPSG code")
        definition = _native.epsg(code) if 0 < code <= 0xFFFF_FFFF else None
        if definition is None:
            raise ValueError(f"EPSG:{code} is not in the offline catalog")
        return cls(json.loads(definition), tile_matrix_set, f"EPSG:{code}")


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
class Attribution:
    """A source ID and its original, unsanitized attribution HTML from the style or TileJSON."""

    source: str
    html: str


@dataclass(frozen=True)
class RenderedImage:
    """A rendered image: ``width`` x ``height`` pixels (CSS pixels times ``pixel_ratio``) of non-premultiplied RGBA8
    ``data``, row by row. The encoders run on a thread without the GIL."""

    width: int
    height: int
    data: bytes
    attributions: tuple[Attribution, ...] = ()
    """One credit per attributed source in first visible layer order, independent of pixel coverage."""

    async def to_png(self) -> bytes:
        """Lossless PNG. Opaque images use RGB."""
        return await asyncio.to_thread(_native.encode_png, self.data, self.width, self.height)

    async def to_webp(self, quality: float | None = None) -> bytes:
        """Lossless WebP by default. A quality (0–100) selects lossy color with lossless alpha."""
        if quality is not None:
            if not math.isfinite(quality):
                raise ValueError("quality must be finite")
            quality = min(100, max(0, _round(quality)))
        return await asyncio.to_thread(_native.encode_webp, self.data, self.width, self.height, quality)

    async def to_jpeg(self, quality: float) -> bytes:
        """JPEG of ``quality`` (1–100, rounded and clamped), flattened over black."""
        if not math.isfinite(quality):
            raise ValueError("quality must be finite")
        quality = min(100, max(1, _round(quality)))
        return await asyncio.to_thread(_native.encode_jpeg, self.data, self.width, self.height, quality)


class _Jpeg(TypedDict):
    jpeg: float


class _Webp(TypedDict):
    webp: float


ImageFormat = Literal["png", "webp"] | _Jpeg | _Webp


def _encoder(format: ImageFormat) -> Callable[[RenderedImage], Awaitable[bytes]]:
    if format == "png":
        return RenderedImage.to_png
    if format == "webp":
        return RenderedImage.to_webp
    if not isinstance(format, dict) or ("webp" in format) == ("jpeg" in format):
        raise TypeError("expected png, webp, {'webp': quality} or {'jpeg': quality}")
    if "webp" in format:
        quality = format["webp"]
        encode = RenderedImage.to_webp
    else:
        quality = format["jpeg"]
        encode = RenderedImage.to_jpeg
    if not math.isfinite(quality):
        raise ValueError("quality must be finite")
    return partial(encode, quality=quality)


async def _render_encoded(
    renderer: "MapRenderer | ProjectedRenderer",
    target: Tile | View | LngLatBox | ProjectedBox,
    format: ImageFormat,
    global_state: dict[str, Any] | None,
    feature_state: Sequence[FeatureState] | None,
) -> bytes:
    encode = _encoder(format)
    map_renderer = renderer if isinstance(renderer, MapRenderer) else renderer._renderer
    view = renderer._target(target)
    state = _core_state(global_state, feature_state)
    drawn = await map_renderer._pool.run(view, None, state, _still(format))
    if drawn.encoded:
        return drawn.data
    return await encode(RenderedImage(*_pixels(view.width, view.height, view.pixel_ratio), drawn.data))


def _still(format: ImageFormat) -> int | None:
    """The quality of formats that can be written while the map is drawn. PNG has none, which the core takes as above
    100."""
    if format == "png":
        return 101
    if isinstance(format, dict) and "webp" in format:
        return min(100, max(0, _round(format["webp"])))
    return None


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


def _pixels(width: int, height: int, pixel_ratio: float) -> tuple[int, int]:
    """Apply the pixel ratio to the already rounded CSS dimensions, excluding the cropped margin."""
    return _round(width * pixel_ratio), _round(height * pixel_ratio)


def _core_view(view: View, tiled: bool) -> _CoreView:
    lng, lat = view.center
    for name, value in (("lng", lng), ("lat", lat), ("zoom", view.zoom), ("bearing", view.bearing)):
        if not math.isfinite(value):
            raise ValueError(f"{name} must be finite")
    width, height, pixel_ratio = _size(view.width, view.height, view.pixel_ratio)
    if not 0 <= view.pitch <= 85:
        raise ValueError("pitch must be between 0 and 85")
    return _CoreView(
        lng, lat, view.zoom, view.bearing, width, height, pixel_ratio, _margin(view.margin), tiled, view.pitch
    )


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
    if not _int(tile.tile_size) or tile.tile_size < 1:
        raise ValueError("tile_size must be a positive integer")
    if tile.tile_size > _UINT32:
        raise ValueError("width must be a positive uint32 integer")
    camera = (
        _native.tile_camera(z, x, y, tile.tile_size) if all(_int(v) and 0 <= v <= _UINT32 for v in (x, y)) else None
    )
    if camera is None:
        raise ValueError("x and y must be integers in 0..2^z")
    return _camera_view(camera, tile.pixel_ratio, tile.margin)


def _long_side(size: int) -> int:
    if not _int(size) or not 1 <= size <= _UINT32:
        raise ValueError("size must be a positive uint32 integer")
    return size


def _fit_lng_lat(box: LngLatBox) -> View:
    camera = _native.fit_lng_lat(box.bbox, _long_side(box.size))
    if camera is None:
        raise ValueError("bbox must be (west, south, east, north) with a non-empty area")
    return _camera_view(camera, box.pixel_ratio, box.margin)


def _camera_view(camera: tuple[float, float, float, int, int], pixel_ratio: float, margin: int) -> View:
    lng, y, zoom, width, height = camera
    lat = math.degrees(math.atan(math.sinh(math.pi * (1 - 2 * y))))
    return View((lng, lat), zoom, width, height, pixel_ratio=pixel_ratio, margin=margin)


def _prepare_style_json(style: dict[str, Any], source_filters: Mapping[str, Any] | None) -> str:
    if not isinstance(style, dict) or not isinstance(style.get("layers"), list):
        raise TypeError("style must be a dict with a layers list")
    if source_filters is not None and not isinstance(source_filters, Mapping):
        raise TypeError("source_filters must be a mapping of filters by source ID")
    filters = {"ml2drender:source-filters": dict(source_filters)} if source_filters else {}
    return json.dumps(style | filters)


class CompiledStyle:
    """A MapLibre style parsed and compiled once for reuse across renderers and threads.

    Pass a :class:`CompiledStyle` to :class:`MapRenderer` in place of a ``dict`` to skip recompiling the style
    across renderers, workers, and cache expirations while keeping each renderer's decoded tiles, sprites, and
    glyphs independent. Safe to share across threads and event loops.

    Raises ``TypeError`` if ``style`` is not a JSON-serializable dict with a ``layers`` list or ``source_filters``
    is not a mapping, and ``RuntimeError`` if the style or a source filter cannot be compiled.
    """

    def __init__(
        self,
        style: dict[str, Any],
        *,
        source_filters: Mapping[str, Any] | None = None,
    ) -> None:
        self._native = _native.CompiledStyle(_prepare_style_json(style, source_filters))
        self._style = copy.deepcopy(style)  # Snapshot for ProjectedRenderer.to_style, without renderer options.


class MapRenderer:
    """Render a MapLibre style (the style JSON as a dict) as static 2D RGBA images.

    ``load_resource`` is an async ``load_resource(url)`` returning bytes, or None for a missing resource (HTTP 404);
    its exceptions propagate out of the render. By default resources are fetched with HTTPX, one
    ``httpx.AsyncClient`` shared by renders on the same event loop, with redirects enabled; HTTP and network errors other
    than 404 propagate. URLs are passed through as written in the style; use absolute URLs.

    Decoded resources (tiles and their layer geometry, sprites, glyphs) are kept and reused by later renders; the
    first render ``cache_ttl`` seconds or more after they started being kept drops them. 0 disables reuse (and
    drops each layer bucket once drawn, lowering peak memory), ``math.inf`` never expires. Only overlapping
    draws can share fetched bytes.

    ``cache_tiles`` is the tile retention when the last overlapping render finishes: ``"lru"`` (default) keeps the
    tile cache, ``"parent"`` keeps at most one overzoom vector parent per source, ``"none"`` drops all tiles. The
    last two release layer buckets and keep the style, TileJSON, sprites and glyphs until ``cache_ttl`` expires.
    With ``cache_ttl=0`` everything is dropped, whatever ``cache_tiles`` is.

    ``source_filters`` are filters of vector and GeoJSON sources by source ID. A feature must pass both the source
    filter and the layer filter. Each filter is evaluated independently. To change the source filter's value between
    renders, read ``global-state`` and pass ``global_state`` (a default can be declared in the style's ``state``):
    this rebuilds the layers of the source, but does not load or decode tiles again. A filter is an expression, or
    one in the older syntax; ``pitch``, ``bearing``, ``distance-from-center`` and ``feature-state`` are not available.
    Clusters are filtered like other features, once made. IDs the style does not have are ignored.
    :meth:`ProjectedRenderer.get_tile` and :meth:`ProjectedRenderer.to_style` leave the data and the style as they
    are.

    ``on_resource_error`` is called on the event loop with a :class:`ResourceFailure` for each downloaded resource that
    could not be read. The map is still drawn, as if the resource were empty or missing. Raise to fail the renders that
    wait for it. It is not called for None (HTTP 404) or for downloads that failed. With ``max_workers`` above 1, each
    worker reads its resources and reports them itself.

    ``line_breaking`` is where labels may break into lines. ``"unicode"`` (default) follows the Unicode line breaking
    algorithm (UAX #14) and keeps a number with the ideograph after it. ``"gl-js"`` matches MapLibre GL JS.

    Raises ``TypeError`` if ``style`` is not a JSON-serializable dict with a ``layers`` list. Renders of one
    renderer can overlap on the same asyncio event loop and share in-flight resource requests.

    Native work releases the GIL. By default (``max_workers=0``) it runs on the calling thread. Set
    ``max_workers=1`` to keep the event loop responsive or use a larger integer to draw in parallel.
    The limit applies per renderer per loop, using the loop's default executor. Each worker keeps
    its own decoded resources. Cancellation waits for a running native operation to finish.

    Concurrent event loops use independent cores and HTTP clients. Idle cores can be reused on any
    thread. A custom loader runs on the calling event loop and must support all calling loops.
    """

    def __init__(
        self,
        style: dict[str, Any] | CompiledStyle,
        load_resource: Loader | None = None,
        cache_ttl: float = 300.0,
        *,
        cache_tiles: TileRetention = "lru",
        source_filters: Mapping[str, Any] | None = None,
        max_workers: int = 0,
        on_resource_error: OnResourceError | None = None,
        line_breaking: Literal["unicode", "gl-js"] = "unicode",
    ) -> None:
        if cache_ttl != math.inf:
            _nonnegative(cache_ttl, "cache_ttl")
        if cache_tiles not in ("lru", "parent", "none"):
            raise TypeError("cache_tiles must be 'lru', 'parent' or 'none'")
        if line_breaking not in ("unicode", "gl-js"):
            raise TypeError("line_breaking must be 'unicode' or 'gl-js'")
        if not _int(max_workers) or max_workers < 0:
            raise ValueError("max_workers must be a non-negative integer")
        if isinstance(style, CompiledStyle):
            if source_filters is not None:
                raise TypeError("pass source_filters to CompiledStyle instead of MapRenderer")
            pool_style: str | _native.CompiledStyle = style._native
            snapshot = style._style
        else:
            pool_style = _prepare_style_json(style, source_filters)
            snapshot = copy.deepcopy(style)  # Snapshot for to_style, without renderer options.
        self._pool = _RenderPool(
            pool_style,
            load_resource,
            cache_ttl,
            cache_tiles,
            max_workers,
            on_resource_error,
            line_breaking == "gl-js",
        )
        self._style = snapshot

    def close(self) -> None:
        """Release cached cores and reject new draws. Pending draws may finish. Safe to repeat."""
        self._pool.close()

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

    async def render_encoded(
        self,
        target: Tile | View | LngLatBox,
        format: ImageFormat,
        *,
        global_state: dict[str, Any] | None = None,
        feature_state: Sequence[FeatureState] | None = None,
    ) -> bytes:
        """Draw a tile, camera or box to PNG, WebP or JPEG bytes."""
        return await _render_encoded(self, target, format, global_state, feature_state)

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

    def _target(self, target: Tile | View | LngLatBox | ProjectedBox) -> _CoreView:
        match target:
            case Tile():
                return _core_view(_tile_view(target), True)
            case View():
                return _core_view(target, False)
            case LngLatBox():
                return _core_view(_fit_lng_lat(target), False)
        raise TypeError("expected a tile, view or box in the renderer's CRS")

    async def _draw(self, view: _CoreView | _CoreBox, state: _CoreState) -> RenderedImage:
        data, attributions, _ = await self._pool.run(view, None, state)
        width, height = _pixels(view.width, view.height, view.pixel_ratio)
        return RenderedImage(width, height, data, tuple(Attribution(*entry) for entry in attributions))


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
        self._unit_at_zoom_zero: float | None = None

    def project(self, lng_lat: tuple[float, float]) -> tuple[float, float] | None:
        """Convert longitude and latitude in degrees to CRS units, or None outside the domain."""
        lng, lat = lng_lat
        if not (math.isfinite(lng) and math.isfinite(lat)):
            raise ValueError("lng and lat must be finite")
        x, y = _native.project(self._projjson, lng, lat)
        return (x, y) if math.isfinite(x) and math.isfinite(y) else None

    def unproject(self, xy: tuple[float, float]) -> tuple[float, float] | None:
        """Convert CRS units to longitude and latitude in degrees, or None without an inverse."""
        x, y = xy
        if not (math.isfinite(x) and math.isfinite(y)):
            raise ValueError("x and y must be finite")
        return _native.unproject(self._projjson, x, y)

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

    async def render_encoded(
        self,
        target: Tile | View | ProjectedBox,
        format: ImageFormat,
        *,
        global_state: dict[str, Any] | None = None,
        feature_state: Sequence[FeatureState] | None = None,
    ) -> bytes:
        """Draw a tile, camera or box to PNG, WebP or JPEG bytes."""
        return await _render_encoded(self, target, format, global_state, feature_state)

    async def render(
        self,
        box: ProjectedBox,
        *,
        global_state: dict[str, Any] | None = None,
        feature_state: Sequence[FeatureState] | None = None,
    ) -> RenderedImage:
        """Fetch required resources and return a new RGBA image of ``box.bbox`` (CRS units). Raises
        ``RuntimeError`` for a CRS the renderer does not support."""
        return await self._renderer._draw(self._core_box(box), _core_state(global_state, feature_state))

    def _target(self, target: Tile | View | LngLatBox | ProjectedBox) -> _CoreBox:
        match target:
            case Tile():
                return self._tile_box(target)
            case View():
                return self._view_box(target)
            case ProjectedBox():
                return self._core_box(target)
        raise TypeError("expected a tile, view or box in the renderer's CRS")

    def _core_box(self, box: ProjectedBox) -> _CoreBox:
        width, height = box._css_size()
        return _core_box(self._projjson, box.bbox, width, height, box.pixel_ratio, box.margin)

    def _tile_box(self, tile: Tile) -> _CoreBox:
        if not _int(tile.tile_size) or tile.tile_size < 1:
            raise ValueError("tile_size must be a positive integer")
        bbox, aspect, _ = self._tile(tile.z, tile.x, tile.y)
        height = max(1, _round(tile.tile_size * aspect))
        return _core_box(self._projjson, bbox, tile.tile_size, height, tile.pixel_ratio, tile.margin, tiled=True)

    def tile_pixels(self, tile: Tile) -> tuple[int, int]:
        """Output (width, height) in device pixels for this grid, including non-square OGC tiles.
        Uses the same grid and tile checks as :meth:`render_tile` without fetching resources or drawing."""
        view = self._tile_box(tile)
        return _pixels(view.width, view.height, view.pixel_ratio)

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
        view = self._tile_box(tile)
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
        ``ValueError`` for a center outside the CRS or a zoom that produces an empty or non-finite box."""
        return await self._renderer._draw(self._view_box(view), _core_state(global_state, feature_state))

    def _view_box(self, view: View) -> _CoreBox:
        lng, lat = view.center
        if view.pitch != 0:
            raise ValueError("projected views require pitch 0")
        if not all(math.isfinite(v) for v in (lng, lat, view.zoom, view.bearing)):
            raise ValueError("center, zoom and bearing must be finite")
        x, y = _native.project(self._projjson, lng, lat)
        if not (math.isfinite(x) and math.isfinite(y)):
            raise ValueError("center is outside the CRS")
        # CRS units per CSS pixel.
        if self._unit_at_zoom_zero is None:
            self._unit_at_zoom_zero = self._tile(0, 0, 0)[2]
        _size(view.width, view.height, view.pixel_ratio)
        bbox = _native.camera_bbox(x, y, view.zoom, self._unit_at_zoom_zero, view.width, view.height)
        # At extreme zooms the two projected edges can round to the same coordinate.
        if bbox[0] >= bbox[2] or bbox[1] >= bbox[3]:
            raise ValueError("zoom is out of range")
        return _core_box(
            self._projjson,
            bbox,
            view.width,
            view.height,
            view.pixel_ratio,
            view.margin,
            bearing=view.bearing,
        )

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
        data = (await self._renderer._pool.run(box, tile.source)).data
        return data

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
        given_sources = style.get("sources") or {}
        sources: dict[str, Any] = {}
        for source_id, source in given_sources.items():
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
        raw_layers = style.get("layers") or []
        by_id = {
            layer["id"]: layer for layer in raw_layers if isinstance(layer, dict) and isinstance(layer.get("id"), str)
        }
        inherited = ("type", "source", "source-layer", "filter", "layout", "minzoom", "maxzoom")
        layers = []
        for layer in raw_layers:
            if isinstance(layer, dict) and isinstance(layer.get("ref"), str):
                parent = by_id.get(layer["ref"])
                if parent is not None and "ref" not in parent:
                    resolved = {k: v for k, v in layer.items() if k != "ref"}
                    for key in inherited:
                        if key in parent:
                            resolved[key] = parent[key]
                    layer = resolved
            source = layer.get("source")
            if not isinstance(source, str):
                layers.append(layer)
            elif source in sources:
                geojson = given_sources[source]["type"] == "geojson"
                layers.append({**layer, "source-layer": source} if geojson else layer)
        return copy.deepcopy({**style, "projection": {"type": name}, "sources": sources, "layers": layers})

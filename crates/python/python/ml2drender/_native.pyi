"""Sans-IO bindings of the ml2drender core, as the JavaScript packages' backends use it. Not a public API.

The renderer asks for the resources it needs (TileJSON, GeoJSON, sprites, tiles, glyph ranges) and the host loads
them; the package's ``MapRenderer`` drives it.
"""

class CompiledStyle:
    """A parsed and compiled style (JSON string), immutable and shareable across renderers and threads.

    Raises ``RuntimeError`` on an invalid style.
    """

    def __init__(self, style: str) -> None: ...

class Renderer:
    """A style (JSON string or :class:`CompiledStyle`) fixed at creation, drawn for a view once the resources it
    needs are provided.

    Raises ``RuntimeError`` on an invalid style. Calls must be exclusive. Only move the core between loops when idle.
    """

    def __init__(self, style: str | CompiledStyle) -> None: ...
    def set_view(
        self,
        lng: float,
        lat: float,
        zoom: float,
        bearing: float,
        width: int,
        height: int,
        pixel_ratio: float,
        margin: int,
        tiled: bool,
        pitch: float,
    ) -> None:
        """Point the renderer at a Web Mercator camera, keeping the resources and tiles it has. ``tiled`` places
        labels so that tiles of the grid join."""
    def set_projected_view(
        self,
        projjson: str,
        bbox: tuple[float, float, float, float],
        bearing: float,
        width: int,
        height: int,
        pixel_ratio: float,
        margin: int,
        tiled: bool,
    ) -> None:
        """Point the renderer at ``bbox`` of the CRS ``projjson`` (PROJJSON text) turned around its center by
        ``bearing``, keeping the resources and tiles it has. Raises ``RuntimeError`` for a CRS the renderer does
        not support."""
    def set_export_source(self, source: str | None) -> None:
        """The source :meth:`export_tile` returns; None for none."""
    def set_global_state(self, json: str | None) -> None:
        """Runtime ``["global-state", ...]`` overrides as a JSON object; None restores style defaults."""
    def set_feature_states(self, json: str | None) -> None:
        """Runtime ``["feature-state", ...]`` overrides as a JSON array of entries; None clears them."""
    def set_keep_buckets(self, keep: bool) -> None:
        """Whether layer buckets are kept after they are drawn."""
    def set_gl_js_line_breaks(self, enabled: bool) -> None:
        """Break labels into lines like GL JS instead of by UAX #14."""
    def trim_tiles(self, keep_parent: bool) -> None:
        """Drop tiles and layer buckets, keeping the style, sources, sprites and glyphs; with ``keep_parent``, each
        source keeps one vector tile sliced for the current view. Call only when no render is in progress."""
    def set_ticket(self, ticket: int) -> None:
        """For renders overlapping on one renderer, each with an increasing ticket set before each of its calls:
        tiles needed or provided from now on are kept for render ``ticket``."""
    def end_ticket(self, ticket: int) -> None:
        """The render of ``ticket`` is over: tiles only it needed may go."""
    def attributions(self) -> list[tuple[str, str]]:
        """Source IDs and raw attribution HTML for the current view."""
    def needs(self) -> list[str]:
        """URLs still needed before :meth:`render`.

        Resources come in stages, each found from the last (style sources, then tiles, then glyph ranges), so repeat
        :meth:`needs` and :meth:`provide` until this is empty.
        """
    def provide(self, url: str, data: bytes | None) -> list[tuple[str, str, str]]:
        """The bytes of ``url``, or None for a missing resource (like HTTP 404: a missing vector tile is empty, a
        missing raster tile is replaced by its parent). Returns the URL, kind and message of each resource that could
        not be read."""
    def render(self, oldest: int) -> bytes:
        """Non-premultiplied RGBA8 pixels of the view, row by row, keeping the tiles of renders with tickets from
        ``oldest`` on (the oldest in progress; 0 for none). Raises ``RuntimeError`` while resources are still
        needed."""
    def render_still(self, oldest: int, quality: int) -> tuple[bytes, bool]:
        """Like :meth:`render`, for a PNG, or a lossy WebP if ``quality`` is at most 100. A large picture is encoded
        while it is drawn and comes as the finished file with True. The others are pixels, with False."""
    def export_tile(self, oldest: int) -> bytes:
        """The export source's data in the view's box (an MVT or a PNG), keeping tiles like :meth:`render`."""

def tile_camera(z: int, x: int, y: int, size: int) -> tuple[float, float, float, int, int] | None:
    """Longitude, normalized Mercator y, zoom and CSS dimensions of an XYZ tile."""

def fit_lng_lat(bbox: tuple[float, float, float, float], size: int) -> tuple[float, float, float, int, int] | None:
    """Same values as tile_camera for a geographic box, or None for an empty extent."""

def fit_size(dx: float, dy: float, size: int) -> tuple[int, int]:
    """CSS dimensions of a projected extent with size on the longer side."""

def camera_bbox(
    x: float, y: float, zoom: float, unit: float, width: int, height: int
) -> tuple[float, float, float, float]:
    """Unrotated projected bounds around a CRS point."""

def epsg(code: int) -> str | None:
    """PROJJSON for a code in the offline catalog."""

def epsg_codes() -> list[int]:
    """Available numeric EPSG codes in ascending order."""

def tile_matrix(
    projjson: str, grid: str, z: int, x: int, y: int
) -> tuple[tuple[float, float, float, float], float, float]:
    """Tile ``z/x/y`` of the grid ``grid`` (JSON) of the CRS ``projjson`` (PROJJSON text): its box, its height over
    its width, and the grid's CRS units per CSS pixel of a camera at zoom 0. Raises ``RuntimeError`` for a grid it
    does not read or a tile not of it."""

def project(projjson: str, lng: float, lat: float) -> tuple[float, float]:
    """``(lng, lat)`` in the CRS ``projjson``; NaN where the CRS has no point. Raises ``RuntimeError`` for an
    unsupported CRS."""

def unproject(projjson: str, x: float, y: float) -> tuple[float, float] | None:
    """Longitude and latitude in degrees, or None outside the inverse domain."""

def encode_png(rgba: bytes, width: int, height: int) -> bytes:
    """Lossless PNG of RGBA8 pixels, without the GIL."""

def encode_webp(rgba: bytes, width: int, height: int, quality: int | None = None) -> bytes:
    """WebP without the GIL. Omit quality for lossless color."""

def encode_jpeg(rgba: bytes, width: int, height: int, quality: int) -> bytes:
    """JPEG of RGBA8 pixels at ``quality`` (1–100), flattened over black, without the GIL."""

// The public API of @ml2drender/wasm and @ml2drender/node: its types, and `BaseMapRenderer`, which both packages'
// `MapRenderer` extend with `init`. One file, so that the two packages cannot drift apart; each runs the core on
// its own `Backend` (WASM, or the Node-API addon).
import type { FilterSpecification, LayerSpecification, SourceSpecification, StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import { planStructure, stringifyCapturedStyle, type SourceAdd, type SourceUpdate, type StateEdit, type StyleEdit } from './snapshot.ts';
import type { ImageSet } from './images.ts';

/** A camera, of Web Mercator (`MapRenderer.renderView`) or of a CRS (`ProjectedRenderer.renderView`). */
export interface View {
  /** Longitude and latitude of the image center, in degrees. */
  center: [lng: number, lat: number];
  /** MapLibre GL JS zoom: the world (in a CRS: tile 0/0/0 of its grid) is 512 × 2^zoom CSS pixels wide. */
  zoom: number;
  /** Degrees clockwise from north (in a CRS: from its y axis) of the direction that is up. Default: 0. */
  bearing?: number;
  /** Positive integer CSS pixels. */
  width: number;
  /** Positive integer CSS pixels. */
  height: number;
  /** Output pixels per CSS pixel. Default: 1. */
  pixelRatio?: number;
  /** Non-negative integer CSS pixels of extra coverage, cropped from the output. Default: 0. */
  margin?: number;
}

/** A view whose fields and center tuple can both be read from an immutable snapshot. */
export type ReadonlyView = Readonly<Omit<View, 'center'>> & { readonly center: readonly [lng: number, lat: number] };

/** An XYZ tile of the Web Mercator grid (`tileSize` CSS pixels square). */
export interface Tile {
  /** Zoom level: an integer in 0..=30. */
  z: number;
  /** Column, from the west: an integer in 0..2^z. */
  x: number;
  /** Row, from the north: an integer in 0..2^z. */
  y: number;
  /** CSS pixels. Default: 256. */
  tileSize?: number;
  /** Output pixels per CSS pixel. Default: 1. */
  pixelRatio?: number;
  /** Non-negative integer CSS pixels of extra coverage, cropped from the output. Default: 0. */
  margin?: number;
}

/**
 * A longitude/latitude box in Web Mercator. The image has the box's aspect ratio, `size` on its long side,
 * at the zoom that fits the box into it.
 */
export interface LngLatBox {
  /** Degrees; `west > east` crosses the antimeridian. Latitudes are clamped to Web Mercator's ±85.0511°. */
  bbox: [west: number, south: number, east: number, north: number];
  /** Positive integer CSS pixels of the image's long side. */
  size: number;
  /** Output pixels per CSS pixel. Default: 1. */
  pixelRatio?: number;
  /** Non-negative integer CSS pixels of extra coverage, cropped from the output. Default: 0. */
  margin?: number;
}

/**
 * A CRS, with MapLibre GL JS's tile grid and name for it: what `addProjection` registers, with the CRS as PROJJSON.
 */
export interface Crs {
  /**
   * The name GL JS knows the CRS by (`addProjection`'s `name`, `projection.type` of `toStyle`'s style). Required by
   * `toStyle` only.
   */
  name?: string;
  /**
   * PROJJSON of a geographic or projected CRS (or of a bound or compound CRS of one). Supported methods: Transverse
   * Mercator, Mercator, Pseudo Mercator, Lambert Conic Conformal, Albers Equal Area, Equidistant Conic, Polar and
   * Oblique Stereographic, Hotine Oblique Mercator, Krovak, Colombia Urban, Cassini-Soldner, American Polyconic,
   * Lambert Azimuthal Equal Area, Azimuthal Equidistant, Lambert Cylindrical Equal Area, Equidistant Cylindrical,
   * Orthographic, Equal Earth, Mollweide, Robinson, Sinusoidal, Natural Earth, Winkel Tripel, Aitoff, Hammer, Eckert IV
   * and VI, Gnomonic, Vertical Perspective (spherical), Miller Cylindrical and PROJ's Geostationary Satellite, without
   * datum shifts. Coordinates are east and north: negate those of a CRS that counts to the west or south.
   */
  projjson: object;
  /**
   * The CRS's tile grid, which a CRS does not have by itself. Required by `renderTile`, `getTile` and `renderView`
   * (whose zoom is the grid's); `render` of a box works without it.
   */
  tileMatrixSet?: TileMatrixSet;
}

/**
 * A box of a projected CRS (see `MapRenderer.projected`). Vector layers (background, fill, line, circle, heatmap,
 * symbol) are drawn in it with projected vertices; raster, hillshade and color-relief are rendered in Web Mercator
 * and warped.
 */
export type ProjectedBox = ProjectedArea & (
  | {
    /** Positive integer CSS pixels of the image's long side; the image has the box's aspect ratio. */
    size: number;
    width?: undefined;
    height?: undefined;
  }
  | {
    size?: undefined;
    /**
     * Positive integer CSS pixels of the image. If its aspect ratio is not the box's, CRS units are scaled
     * differently in x and y: shapes stretch, while line widths, circles, labels, icons and patterns do not. The style's
     * zoom is that of the geometric mean of the two scales.
     */
    width: number;
    height: number;
  }
);

/** What a {@link ProjectedBox} covers, without the size of its image. */
export interface ProjectedArea {
  /**
   * In CRS units (degrees for longlat), always easting/longitude first whatever the CRS's axis order; the CRS's y
   * axis is up. For a rotated view, use `renderView`.
   */
  bbox: [minX: number, minY: number, maxX: number, maxY: number];
  /** Output pixels per CSS pixel. Default: 1. */
  pixelRatio?: number;
  /** Non-negative integer CSS pixels of extra coverage, cropped from the output. Default: 0. */
  margin?: number;
}

/**
 * The tile grid of a CRS, which a CRS does not have by itself: MapLibre GL JS's (`addProjection`), or an OGC 2D
 * TileMatrixSet.
 *
 * Which to use:
 * - {@link QuadTileMatrixSet} when the tiles are shown by MapLibre GL JS: pass the `tileMatrixSet` given to its
 *   `addProjection` (GL JS takes only this form, so it is the one for `getTile` tiles GL JS reads). Its zoom levels
 *   have no limit.
 * - {@link OgcTileMatrixSet} for a published grid (a TileMatrixSet registry, an OGC API - Tiles server, a national
 *   grid) and for grids GL JS's form cannot describe: levels whose scales are not halved each time, tiles that are
 *   not square or not 2^z × 2^z, a fixed list of levels.
 *
 * Any GL JS grid is also the OGC set whose level z has 512 × 512 px tiles, `cellSize` = `extentAtZoom0 / 512 / 2^z`
 * and 2^z × 2^z tiles from `origin`; the two render the same tiles.
 */
export type TileMatrixSet = QuadTileMatrixSet | OgcTileMatrixSet;

/**
 * MapLibre GL JS's `TileMatrixSet` (`addProjection`): tile 0/0/0 is the square of side `extentAtZoom0` whose
 * top-left corner is `origin`, and each zoom splits every tile in four; x grows east, y south.
 */
export interface QuadTileMatrixSet {
  /** CRS coordinates of the top-left corner of tile 0/0/0: [min x, max y]. */
  origin: [number, number];
  /** Width (= height) of tile 0/0/0 in CRS units. */
  extentAtZoom0: number;
}

/**
 * An OGC 2D TileMatrixSet (2.0, JSON): a matrix of tiles for each zoom level, `z` its index in `tileMatrices`. Its
 * other members (`id`, `crs`, `scaleDenominator`…) may be there and are not read.
 */
export interface OgcTileMatrixSet {
  /**
   * The CRS's axes in order. When the first is Lat, Lon, N or E (or their long names), it gives the order of each
   * `pointOfOrigin`; otherwise the PROJJSON's axes do.
   */
  orderedAxes?: string[];
  /** The zoom levels, from the coarsest. */
  tileMatrices: TileMatrix[];
}

/** A zoom level of an {@link OgcTileMatrixSet}. `variableMatrixWidths` are not supported. */
export interface TileMatrix {
  /** CRS units per pixel. */
  cellSize: number;
  /** The corner rows and columns count from, in the CRS's axis order. */
  pointOfOrigin: [number, number];
  /** Rows count down from the top-left corner (default) or up from the bottom-left one. */
  cornerOfOrigin?: 'topLeft' | 'bottomLeft';
  /** Pixels across a tile. */
  tileWidth: number;
  /** Pixels down a tile. */
  tileHeight: number;
  /** Tiles across the matrix. */
  matrixWidth: number;
  /** Tiles down the matrix. */
  matrixHeight: number;
}

/** A source of the style in a tile of a CRS's grid (see `ProjectedRenderer.getTile`). */
export interface SourceTile {
  /** A vector, GeoJSON, raster, raster-dem or image source of the style. */
  source: string;
  /** Zoom level of the CRS's grid: an integer in 0..=30 of GL JS's grid, an index of an OGC set's `tileMatrices`. */
  z: number;
  /** Column, from the grid's west edge: an integer below 2^z (GL JS's grid) or the level's `matrixWidth`. */
  x: number;
  /** Row, from the grid's north edge (south for `cornerOfOrigin: "bottomLeft"`): below 2^z or `matrixHeight`. */
  y: number;
}

/** A `["feature-state", ...]` override for one feature during a render. */
export interface FeatureState {
  /** Source id in the style. */
  source: string;
  /** Source layer name, for vector sources; omit for GeoJSON sources. */
  sourceLayer?: string;
  /** Feature id (string or finite number, matched by `String(id)` as in MapLibre GL JS). */
  id: string | number;
  /** Key-value state properties for `["feature-state", key]`. */
  state: Record<string, unknown>;
}

/** Static output. Use 'webp' for lossless WebP. Lossy quality is rounded and clamped to 0–100 for WebP and 1–100 for JPEG. */
export type ImageFormat = 'png' | 'webp' | { webp: number } | { jpeg: number };

function webp(quality: number): ImageFormat {
  if (!Number.isFinite(quality)) throw new RangeError('quality must be finite');
  return { webp: Math.min(100, Math.max(0, Math.round(quality))) };
}

function jpeg(quality: number): ImageFormat {
  if (!Number.isFinite(quality)) throw new RangeError('quality must be finite');
  return { jpeg: Math.min(100, Math.max(1, Math.round(quality))) };
}

/** Per-render state overrides (`["global-state", ...]` and `["feature-state", ...]`) and cancellation. */
export interface RenderOptions {
  /** Values for `["global-state", key]`; omitted keys fall back to the style's `state` defaults. */
  globalState?: Record<string, unknown>;
  /** Values for `["feature-state", key]` on matching features. */
  featureState?: readonly FeatureState[];
  /** Abort in-flight resource fetches and skip rendering if aborted before drawing starts. */
  signal?: AbortSignal;
}

/** One atomic layer mutation passed to `MapRenderer.editLayers`.
 * @deprecated See `MapRenderer.editLayers`. */
export type LayerEdit =
  | { type: 'paint'; id: string; property: string; value: unknown }
  | { type: 'layout'; id: string; property: string; value: unknown }
  | { type: 'filter'; id: string; filter: unknown }
  | { type: 'zoom-range'; id: string; min?: number | null; max?: number | null };

/** A `MapRenderer` drawing in a CRS (see `MapRenderer.projected`). */
export interface ProjectedRenderer {
  /** Draw a tile, camera or box in this CRS and return an owned copy of the encoded file. */
  renderEncoded(target: Tile | View | ProjectedBox, format: ImageFormat, options?: RenderOptions): Promise<Uint8Array<ArrayBuffer>>;
  /** The CRS given to `MapRenderer.projected`. */
  readonly crs: Crs;
  /** Fetch required resources and return a new RGBA image of `box.bbox` (CRS units). */
  render(box: ProjectedBox, options?: RenderOptions): Promise<RenderedImage>;
  /**
   * `render` of tile `z/x/y` of the CRS's grid, `tileSize` CSS pixels (default 256) wide and as high as the grid's
   * tiles are (square in GL JS's grid). Zoom levels and ranges of `z`, `x` and `y` are the grid's. Labels are placed
   * so that tiles rendered separately join, as in {@link MapRenderer.renderTile}.
   */
  renderTile(tile: Tile, options?: RenderOptions): Promise<RenderedImage>;
  /**
   * `render` of MapLibre GL JS's camera in the CRS (registered with `addProjection`): `center` in degrees, a tile
   * of the grid's first level (tile 0/0/0 of GL JS's) 512 CSS pixels wide at zoom 0, turned around `center` by
   * `bearing`.
   */
  renderView(view: View, options?: RenderOptions): Promise<RenderedImage>;
  /**
   * Project `[lng, lat]` (degrees) into CRS units (`[x, y]`), or `null` where the CRS has no point
   * (e.g. the far side of an orthographic or geostationary view).
   */
  project(lngLat: readonly [lng: number, lat: number]): [x: number, y: number] | null;
  /**
   * Unproject CRS units `[x, y]` into `[lng, lat]` (degrees), or `null` where the inverse has no point.
   */
  unproject(xy: readonly [x: number, y: number]): [lng: number, lat: number] | null;
  /**
   * Fetch the data of `tile.source` and return it in tile `z/x/y` of the CRS's grid, for MapLibre GL JS to draw the
   * style in the CRS from (see `toStyle`), not a picture of the map:
   * - vector / GeoJSON: a vector tile (MVT, extent 4096). Layers, features and properties are kept as they are (a
   *   GeoJSON source's layer is named after the source).
   * - raster / image: a 512 px PNG of the source as a raster layer with default paint draws it.
   * - raster-dem: a 512 px PNG of its elevations in the `terrarium` encoding.
   *
   * Source data is fetched at the zoom of the tile drawn at 512 CSS pixels.
   */
  getTile(tile: SourceTile, options?: { signal?: AbortSignal }): Promise<Uint8Array<ArrayBuffer>>;
  /**
   * The style for MapLibre GL JS to draw in the CRS (registered with `addProjection` as `crs.name`) from tiles of
   * `getTile`, whose URL templates (`{z}/{x}/{y}` of the CRS's grid) `tiles` gives for each source: vector and
   * GeoJSON sources become vector sources (layers of a GeoJSON source read the layer named after it), raster and
   * image sources raster sources, raster-dem sources terrarium ones, all of 512 px tiles. Layers of other sources
   * (video) are left out. The style includes successful edits since `init` or the last `setStyle`.
   */
  toStyle(options: { tiles: (source: string) => string }): StyleSpecification;
}


/** A single source's attribution for a rendered image. */
export interface Attribution {
  /** Source ID within the base style or overlay. */
  readonly source: string;
  /** Original, unsanitized HTML from the style or TileJSON. */
  readonly html: string;
  /** Overlay scope, omitted for base style sources. */
  readonly scope?: string;
}

/**
 * A rendered RGBA image, with encoders. They run inside WASM (`@ml2drender/wasm`) or on libuv's thread pool
 * (`@ml2drender/node`); don't modify `data` until they resolve.
 */
export interface RenderedImage {
  /** One credit per attributed source in first visible layer order, independent of pixel coverage. */
  readonly attributions: readonly Attribution[];
  /** Pixels: CSS pixels × `pixelRatio`. */
  width: number;
  /** Pixels: CSS pixels × `pixelRatio`. */
  height: number;
  /** Row-major, 8-bit RGBA pixels. */
  data: Uint8ClampedArray<ArrayBuffer>;
  /** Whether this frame was drawn with missing resources (progressive mode with `onInvalidate`). */
  readonly isLoading: boolean;
  /** Whether this frame needs another render to advance symbol or raster fades. */
  readonly isFading: boolean;
  /** Encode `data` as a lossless PNG. Opaque images use RGB. */
  toPng(): Promise<Uint8Array<ArrayBuffer>>;
  /** Encode lossless WebP by default. A quality (0–100) selects lossy color with lossless alpha. */
  toWebp(quality?: number): Promise<Uint8Array<ArrayBuffer>>;
  /** Encode `data` as an owned JPEG of `quality` (1–100), flattened over black. */
  toJpeg(quality: number): Promise<Uint8Array<ArrayBuffer>>;
}

export type { StyleSpecification };

/** Tile retention when the last overlapping render finishes; see `InitOptions.cache.tiles`. */
export type TileRetention = 'lru' | 'parent' | 'none';

/** A resource that arrived but could not be read, such as an HTML page served instead of a tile. */
export interface ResourceFailure {
  readonly url: string;
  readonly kind: 'vector' | 'raster' | 'raster-dem' | 'tilejson' | 'geojson' | 'image' | 'sprite' | 'glyphs';
  /** What was wrong, with the URL. */
  readonly message: string;
}

/** The default `onResourceError` of a session. */
export function warnFailure({ message }: ResourceFailure): void {
  console.warn(message);
}

/** Options of `MapRenderer.init`. */
export interface InitOptions {
  /** Load complete resource bytes, or null for a missing resource (HTTP 404). Other failures must reject. */
  loadResource?: (url: string, signal?: AbortSignal) => Promise<Uint8Array<ArrayBuffer> | ArrayBuffer | null>;
  /**
   * Decoded resources (tiles and their layer geometry, sprites, glyphs) are kept inside the
   * renderer and reused by later renders; the first render ttlMs or more after they started
   * being kept drops them. With 0, overlapping renders share resources in bounded batches
   * (`@ml2drender/wasm`; `@ml2drender/node` renders one at a time, each with its own).
   * The last render in each batch releases them, except for glyphs in `cache.shared`.
   * Infinity never expires. Default: 5 minutes.
   * A Wasm session, or a renderer with onInvalidate, keeps drawing expired tiles, images and source
   * documents while it downloads them again, then asks for a redraw. Its sprites and glyphs do not expire.
   * With 0, a render also drops each layer bucket once drawn, which lowers its peak memory
   * (e.g. on Cloudflare Workers, whose 128 MB includes WASM memory, which never shrinks).
   * For byte reuse across draws, rely on the HTTP cache or cache in `loadResource`.
   */
  /**
   * Filters of vector and GeoJSON sources by source ID. A feature must pass both the source filter and the layer filter.
   * The two are evaluated independently, including after `setStyle` and layer edits.
   * To change it between renders, read `global-state` and pass `globalState` (a default can be declared in the
   * style's `state`): this rebuilds the layers of the source, but does not load or decode tiles again.
   *
   * A filter is an expression, or one in the older syntax. `pitch`, `bearing`, `distance-from-center` and
   * `feature-state` are not available. Clusters are filtered like other features, once made. IDs the style does not
   * have are ignored. `getTile` and `toStyle` leave the data and the style as they are.
   */
  sourceFilters?: Readonly<Record<string, FilterSpecification>>;
  /**
   * Where labels may break into lines. `'unicode'` (default) follows the Unicode line breaking algorithm (UAX #14),
   * and also keeps a number with the ideograph after it, as in 3丁目. `'gl-js'` matches MapLibre GL JS, which can
   * start a line with a small kana or a closing bracket. Labels can break, and collide, differently between the two.
   */
  lineBreaking?: 'unicode' | 'gl-js';
  /**
   * Receive each downloaded resource that could not be read. The map is still drawn, as if the resource were
   * empty or missing. Throw to fail the renders that wait for it instead. Not called for `null` (HTTP 404), nor
   * for a download that failed, which rejects the render or goes to `onError`.
   * `MapRenderer` ignores such resources by default. A session defaults to `console.warn`.
   */
  onResourceError?: (failure: ResourceFailure) => void;
  cache?: {
    /** Milliseconds; 0 or `Infinity` included. Default: 300 000 (5 minutes). */
    ttlMs?: number;
    /**
     * `@ml2drender/wasm` only. Reuse compiled styles across resource expiration. Defaults to false unless an explicit Wasm cache enables it.
     * Each Wasm instance retains up to four styles within an estimated 32 MiB
     * budget for JSON keys, compiled data and inline GeoJSON indexes. Larger
     * styles still render without reuse. With zero TTL, renderers of the same
     * Wasm module share the cache. Downloaded resources still follow ttlMs.
     */
    reuseStyle?: boolean;
    /**
     * Tile retention when the last overlapping render finishes. Default: 'lru'.
     * 'parent' keeps at most one overzoom vector parent per source. 'none' drops all tiles.
     * Both release layer buckets and reuse the style, TileJSON, sprites and glyphs until
     * the TTL expires. With ttlMs: 0 fetched resources are discarded, regardless of this setting.
     */
    tiles?: TileRetention;
    /** Current time in milliseconds, for resource ages and retry delays. Must not decrease.
     * Unrelated to a render's `nowMs`. Default: `performance.now`. */
    clock?: () => number;
  };
}

/** A Mercator camera, checked and with its defaults filled in; `tiled` for a tile of the grid (the core's `View::tiled`). */
export interface CoreView {
  lng: number;
  lat: number;
  zoom: number;
  bearing: number;
  width: number;
  height: number;
  pixelRatio: number;
  margin: number;
  tiled: boolean;
}

/** A box of a CRS (PROJJSON text) turned around its center by `bearing`, checked and with its defaults filled in. */
export interface CoreBox {
  projjson: string;
  bbox: [minX: number, minY: number, maxX: number, maxY: number];
  bearing: number;
  width: number;
  height: number;
  pixelRatio: number;
  margin: number;
  tiled: boolean;
}

/** Direct renders own JSON strings. Sessions have already captured immutable inputs. */
export interface CoreState {
  globalState: string | null;
  featureState: string | readonly FeatureState[] | null;
}

/** A session captures the camera together with the pixels, before backend reuse. */
export interface FrameOptions {
  nowMs?: number;
  panOrigin?: ReadonlyView;
  /** Private to the worker proxy. A flag belongs to one refresh only. */
  interrupt?: Int32Array;
}

export const interruptedFrame = Symbol('interrupted frame');

/** Serializable camera for a drawn frame, including the output box for an explicit CRS. */
export type CameraState = StyleCameraState | CoreBox;

export interface StyleCameraState {
  readonly lng: number;
  readonly lat: number;
  /** After the renderer's zoom limits. */
  readonly zoom: number;
  readonly bearing: number;
  readonly width: number;
  readonly height: number;
  readonly pixelRatio: number;
  /** Globe weight in (0, 1], 0 for Web Mercator or -1 for the `identity` projection. */
  readonly weight: number;
}

export interface ScreenCamera {
  /** Conversion on the output plane, only for an explicit CRS. */
  readonly coordinates?: Pick<ProjectionMath, 'forward' | 'inverse'>;
  readonly state: CameraState;
  project(lng: number, lat: number): [x: number, y: number] | null;
  unproject(x: number, y: number): [lng: number, lat: number] | null;
}

/** Detached from the live renderer. The session owns it until retirement. */
export interface FeatureIndex {
  query(request: string): string;
  dispose(): void;
}

/** Result of one backend render, with its own per-frame progressive/fade status. */
export interface RenderResult {
  attributions: readonly Attribution[];
  bytes: Uint8Array<ArrayBuffer>;
  isLoading: boolean;
  isFading: boolean;
  camera?: ScreenCamera;
  index?: FeatureIndex;
}

type Camera = [lng: number, worldY: number, zoom: number, width: number, height: number];

/** Numeric camera operations. These do not mutate the renderer or access its resource cache. */
export interface CameraMath {
  tileCamera(z: number, x: number, y: number, size: number): Camera | null;
  fitLngLat(west: number, south: number, east: number, north: number, size: number): Camera | null;
  fitSize(dx: number, dy: number, size: number): [width: number, height: number];
  cameraBbox(x: number, y: number, zoom: number, unit: number, width: number, height: number): CoreBox['bbox'];
}

/** CRS coordinate transforms and tile matrix math. */
export interface ProjectionMath {
  /**
   * Tile z/x/y of the grid `grid` (JSON) of the CRS `projjson` (PROJJSON text): its box, its height over its width,
   * and the grid's CRS units per CSS pixel of a camera at zoom 0. Throws a `RangeError` for a grid the core does
   * not read or a tile not of it.
   */
  tileMatrix(projjson: string, grid: string, z: number, x: number, y: number): { bbox: ProjectedBox['bbox']; aspect: number; unit: number };
  /** `[lng, lat]` in the CRS `projjson` (PROJJSON text); NaN where the CRS has no point. Throws for an unsupported CRS. */
  forward(projjson: string, lng: number, lat: number): [x: number, y: number];
  /** CRS `[x, y]` to `[lng, lat]` (degrees) in `projjson`; `null` where the inverse has no point. Throws for an unsupported CRS. */
  inverse(projjson: string, x: number, y: number): [lng: number, lat: number] | null;
}

/** Style and overlay validation operations. */
export interface StyleValidator {
  /** Validate a local overlay before structural changes reach the renderer. */
  validateOverlay(json: string): void;
  /** Reject a complete style with any invalid declaration. `setStyle` skips those. */
  validateStyle(json: string): void;
  /** Check and materialize the unmodified initial base, or return false for separate validation. */
  initializeValidated?(): boolean;
}

/** Image encoding of rendered RGBA pixels. */
export interface ImageEncoder {
  encode(rgba: Uint8Array<ArrayBuffer>, width: number, height: number, format: ImageFormat): Promise<Uint8Array<ArrayBuffer>>;
}

/** Style, edit, and image mutations on a live renderer backend. */
export interface StyleMutator {
  /** The initial declarations and successful edits for this style. */
  readonly snapshot: StyleSnapshot;
  /** Apply synchronously so a session can publish the revision in the same turn. */
  setStyle(styleJson: string, snapshot: StyleSnapshot): void;
  /** For `prepareStyle`. */
  readonly sourceFilters?: string;
  /** Apply a direct edit array or a revisioned session patch atomically. */
  editLayers(editsJson: string, captured?: readonly StyleEdit[]): void;
  /** Materialize and validate a fresh lazy core without applying an empty edit batch. */
  prepare?(): void;
  /** Apply a session's captured image set atomically and retain it for cache expiry. */
  setImages(images: ImageSet | undefined): void;
}

/** Rendering, tile export, and lifecycle operations on a backend. */
export interface RenderDriver {
  /** Encode the draw in place on backends where reading RGBA back is expensive. */
  renderEncoded?(view: CoreView | CoreBox, format: ImageFormat, state: CoreState, signal?: AbortSignal): Promise<Uint8Array<ArrayBuffer>>;
  /** The view's RGBA pixels, after loading the resources it needs. */
  render(view: CoreView | CoreBox, state?: CoreState, signal?: AbortSignal, frame?: FrameOptions): Promise<RenderResult>;
  /** `source`'s data in the box (see `ProjectedRenderer.getTile`), after loading the resources it needs. */
  exportTile(box: CoreBox, source: string, signal?: AbortSignal): Promise<Uint8Array<ArrayBuffer>>;
  /** A draw waiting on resources does not delay a later draw on the same backend. */
  readonly concurrentDraws?: boolean;
  /** Direct callers share the native renderer's queue. A session owns its idle backend exclusively. */
  enqueueWrite?(write: () => void): Promise<void>;
  /** Whether a crash made this backend unusable. Every further call fails, except `dispose()`. */
  readonly crashed?: boolean;
  /** Stop discovering resources for the previous camera until the new revision draws. */
  pauseDiscovery?(): void;
  /** Clear failure backoff for failed background downloads and return whether any can be retried. */
  retryFailed?(): boolean;
  /** Release the underlying core immediately (or once active renders settle). Idempotent. */
  dispose(): void;
}

/** What a package runs the core on. Its errors reach the caller as they are. */
export interface Backend extends CameraMath, ProjectionMath, StyleValidator, ImageEncoder, StyleMutator, RenderDriver {}

const DEFAULT_TTL_MS = 5 * 60 * 1000;

/** `options.cache.tiles`, checked, or its default. */
export function cacheTiles(options: InitOptions): TileRetention {
  const tiles = options.cache?.tiles ?? 'lru';
  if (tiles !== 'lru' && tiles !== 'parent' && tiles !== 'none') {
    throw new TypeError("cache.tiles must be 'lru', 'parent' or 'none'");
  }
  return tiles;
}

/** Whether `options.lineBreaking` asks for GL JS's rules. */
export function glJsLineBreaks({ lineBreaking = 'unicode' }: Pick<InitOptions, 'lineBreaking'>): boolean {
  if (lineBreaking !== 'gl-js' && lineBreaking !== 'unicode') {
    throw new TypeError("lineBreaking must be 'unicode' or 'gl-js'");
  }
  return lineBreaking === 'gl-js';
}

/** `options.cache.ttlMs`, checked, or its default. */
export function cacheTtl(options: InitOptions): number {
  const ttlMs = options.cache?.ttlMs ?? DEFAULT_TTL_MS;
  if (ttlMs !== Infinity) nonnegative(ttlMs, 'cache.ttlMs');
  return ttlMs;
}

/** `options.cache.clock` or its default. */
export function cacheClock(options: InitOptions): () => number {
  return options.cache?.clock ?? (() => performance.now());
}

/** Return the signal's abort reason, or a standard `AbortError` DOMException. */
export function abortReason(signal: AbortSignal): unknown {
  return signal.reason !== undefined ? signal.reason : new DOMException('The operation was aborted.', 'AbortError');
}

/** Throw immediately if `signal` has already been aborted. */
export function throwIfAborted(signal?: AbortSignal): void {
  if (signal?.aborted) throw abortReason(signal);
}

export async function fetchResource(url: string, signal?: AbortSignal): Promise<Uint8Array<ArrayBuffer> | null> {
  const response = await fetch(url, signal ? { signal } : undefined);
  if (!response.ok) {
    await response.body?.cancel();
    if (response.status === 404) return null;
    throw new Error(`Resource fetch failed: HTTP ${response.status} ${url}`);
  }
  return new Uint8Array(await response.arrayBuffer());
}

/** What a loader returned, as bytes. Plain JavaScript callers have no type check. */
export function resourceBytes(value: unknown, url: string): Uint8Array<ArrayBuffer> | null {
  if (value === null || value instanceof Uint8Array) return value as Uint8Array<ArrayBuffer> | null;
  // Also buffers of another realm, such as a test environment's.
  const tag = Object.prototype.toString.call(value).slice(8, -1);
  if (tag === 'ArrayBuffer') return new Uint8Array(value as ArrayBuffer);
  if (tag === 'Uint8Array') {
    const { buffer, byteOffset, byteLength } = value as Uint8Array<ArrayBuffer>;
    return new Uint8Array(buffer, byteOffset, byteLength);
  }
  throw new TypeError(`loadResource must resolve to a Uint8Array, an ArrayBuffer or null, not ${tag} (${url})`);
}

/** `InitOptions.sourceFilters` as the member of the style that the core reads them from. */
export function sourceFiltersJson({ sourceFilters }: Pick<InitOptions, 'sourceFilters'>): string | undefined {
  if (sourceFilters === undefined) return undefined;
  if (sourceFilters === null || typeof sourceFilters !== 'object' || Array.isArray(sourceFilters)) {
    throw new TypeError('sourceFilters must be an object');
  }
  return `"ml2drender:source-filters":${JSON.stringify(sourceFilters)}`;
}

/** Capture the style once, before adding renderer-only source filters. */
export function prepareStyle(style: StyleSpecification, sourceFilters?: string, mode?: 'session' | 'composed'): [string, StyleSnapshot] {
  if (!style || typeof style !== 'object' || !Array.isArray(style.layers)) {
    throw new Error('Style must contain a layers array');
  }
  const json = mode ? stringifyCapturedStyle(style) : JSON.stringify(style);
  const snapshot = new StyleSnapshot(style, mode === 'composed', json);
  return [sourceFilters ? `${json.slice(0, -1)},${sourceFilters}}` : json, snapshot];
}

export function coreView(view: ReadonlyView, tiled: boolean): CoreView {
  const [lng, lat] = view.center;
  const bearing = view.bearing ?? 0;
  for (const [name, value] of Object.entries({ lng, lat, zoom: view.zoom, bearing })) {
    if (!Number.isFinite(value)) throw new RangeError(`${name} must be finite`);
  }
  const [width, height, pixelRatio] = sizeArgs(view);
  return { lng, lat, zoom: view.zoom, bearing, width, height, pixelRatio, margin: marginArg(view.margin), tiled };
}

/** A box turned around its center by `bearing` degrees (`renderView`), at `width` x `height` CSS pixels. */
type SizedBox = ProjectedArea & { bearing?: number; width: number; height: number; tiled?: boolean };

export function coreBox(projjson: string, view: SizedBox): CoreBox {
  const margin = marginArg(view.margin);
  const [width, height, pixelRatio] = sizeArgs(view);
  const bearing = view.bearing ?? 0;
  if (![...view.bbox, bearing].every(Number.isFinite)) throw new RangeError('bbox and bearing must be finite');
  return { projjson, bbox: view.bbox, bearing, width, height, pixelRatio, margin, tiled: view.tiled ?? false };
}

function sizeArgs({ width, height, pixelRatio = 1 }: { width: number; height: number; pixelRatio?: number }): [number, number, number] {
  for (const [name, value] of [['width', width], ['height', height]] as const) {
    if (!Number.isInteger(value) || value < 1 || value > 0xffffffff) throw new RangeError(`${name} must be a positive uint32 integer`);
  }
  if (!Number.isFinite(pixelRatio) || pixelRatio <= 0) throw new RangeError('pixelRatio must be finite and positive');
  return [width, height, pixelRatio];
}

/** A grid binds a CRS and its zoom scale to one backend, across camera changes. */
export function projectedGrid(backend: CameraMath & ProjectionMath, crs: Crs) {
  if (!crs.projjson || typeof crs.projjson !== 'object') throw new TypeError('crs.projjson must be a PROJJSON object');
  const projjson = JSON.stringify(crs.projjson);
  const grid = crs.tileMatrixSet && JSON.stringify(crs.tileMatrixSet);
  let unitAtZoomZero: number | undefined;
  // Tile z/x/y of the grid (0/0/0 for the grid's scale only).
  const tile = ({ z, x, y }: { z: number; x: number; y: number }) => {
    if (!grid) throw new TypeError('crs.tileMatrixSet is required for tiles and cameras');
    if (![z, x, y].every(isUint32)) throw new RangeError('z, x and y must be non-negative integers');
    return backend.tileMatrix(projjson, grid, z, x, y);
  };
  const cameraBox = ({ center: [lng, lat], zoom, bearing = 0, width, height, pixelRatio, margin }: View): SizedBox => {
    if (![lng, lat, zoom, bearing].every(Number.isFinite)) throw new RangeError('center, zoom and bearing must be finite');
    const [x, y] = backend.forward(projjson, lng, lat);
    if (!Number.isFinite(x) || !Number.isFinite(y)) throw new RangeError('center is outside the CRS');
    unitAtZoomZero ??= tile({ z: 0, x: 0, y: 0 }).unit;
    const bbox = backend.cameraBbox(x, y, zoom, unitAtZoomZero, width, height);
    return { bbox, bearing, width, height, pixelRatio, margin };
  };
  return { projjson, tile, cameraBox };
}

function cameraView([lng, worldY, zoom, width, height]: Camera, { pixelRatio, margin }: Tile | LngLatBox): View {
  return { center: [lng, mercatorLat(worldY)], zoom, width, height, pixelRatio, margin };
}

function isUint32(value: number): boolean {
  return Number.isInteger(value) && value >= 0 && value <= 0xffffffff;
}

function tileView(backend: CameraMath, tile: Tile): View {
  const { z, x, y, tileSize = 256 } = tile;
  if (!Number.isInteger(z) || z < 0 || z > 30) throw new RangeError('z must be an integer in 0..=30');
  if (!Number.isInteger(tileSize) || tileSize < 1) throw new RangeError('tileSize must be a positive integer');
  if (tileSize > 0xffffffff) throw new RangeError('width must be a positive uint32 integer');
  const camera = [x, y].every(isUint32) ? backend.tileCamera(z, x, y, tileSize) : null;
  if (!camera) throw new RangeError('x and y must be integers in 0..2^z');
  return cameraView(camera, tile);
}

const MAX_LAT = 85.0511287798066;

// Web Mercator y in world units (0 at the north edge, 1 at the south edge).
export function mercatorY(latitude: number): number {
  const lat = Math.max(-MAX_LAT, Math.min(MAX_LAT, latitude));
  return (1 - Math.log(Math.tan(Math.PI / 4 + (lat * Math.PI) / 360)) / Math.PI) / 2;
}

export function mercatorLat(y: number): number {
  return Math.atan(Math.sinh(Math.PI * (1 - 2 * y))) * 180 / Math.PI;
}

/** Width and height of a CRS box with `size` on the long side. Invalid extents must not reach the core, whose
 * integer dimensions would hide them. */
function fitProjected(backend: CameraMath, [minX, minY, maxX, maxY]: CoreBox['bbox'], size: number): [width: number, height: number] {
  const [dx, dy] = [maxX - minX, maxY - minY];
  if (!(dx > 0 && dy > 0 && Number.isFinite(dx) && Number.isFinite(dy))) {
    throw new RangeError('bbox must be [minX, minY, maxX, maxY] with a finite, non-empty area');
  }
  return backend.fitSize(dx, dy, longSide(size));
}

function longSide(size: number): number {
  if (!isUint32(size) || size === 0) throw new RangeError('size must be a positive uint32 integer');
  return size;
}

function marginArg(value = 0): number {
  const margin = nonnegative(value, 'margin');
  if (!Number.isInteger(margin) || margin > 0xffffffff) throw new RangeError('margin must be a uint32 integer');
  return margin;
}

type StateInput = Pick<RenderOptions, 'globalState'> & { featureState?: readonly FeatureState[] };

export function validateState(options?: StateInput): void {
  if (options?.globalState !== undefined) {
    if (options.globalState === null || typeof options.globalState !== 'object' || Array.isArray(options.globalState)) {
      throw new TypeError('globalState must be an object');
    }
  }
  if (options?.featureState !== undefined) {
    if (!Array.isArray(options.featureState)) {
      throw new TypeError('featureState must be an array');
    }
    for (const entry of options.featureState) {
      if (!entry || typeof entry !== 'object' || Array.isArray(entry)) {
        throw new TypeError('featureState entries must be objects');
      }
      if (typeof entry.source !== 'string' || !entry.source) {
        throw new TypeError('featureState.source must be a non-empty string');
      }
      if (entry.sourceLayer !== undefined && typeof entry.sourceLayer !== 'string') {
        throw new TypeError('featureState.sourceLayer must be a string');
      }
      if (typeof entry.id !== 'string' && !(typeof entry.id === 'number' && Number.isFinite(entry.id))) {
        throw new RangeError('featureState.id must be a string or finite number');
      }
      if (entry.state === null || typeof entry.state !== 'object' || Array.isArray(entry.state)) {
        throw new TypeError('featureState.state must be an object');
      }
    }
  }
}

export function coreState(options?: StateInput, mode: 'direct' | 'captured' = 'direct'): CoreState {
  validateState(options);
  return {
    globalState: options?.globalState === undefined ? null : JSON.stringify(options.globalState),
    featureState: options?.featureState === undefined ? null
      : mode === 'captured' ? options.featureState : JSON.stringify(options.featureState),
  };
}

function nonnegative(value: number, name: string): number {
  if (!Number.isFinite(value) || value < 0) throw new RangeError(`${name} must be a finite, non-negative number`);
  return value;
}

export function serializeLayerEdits(edits: readonly LayerEdit[]): string {
  return JSON.stringify(normalizeEdits(edits, false));
}

export function serializeStylePatch(edits: readonly StyleEdit[], baseRevision: number): string {
  return JSON.stringify({ baseRevision, revision: baseRevision + 1, edits: normalizeEdits(edits, true) });
}

function normalizeEdits(edits: readonly StyleEdit[], session: boolean) {
  if (!Array.isArray(edits)) throw new TypeError('edits must be an array');
  return edits.map((edit) => {
    if (!edit || typeof edit !== 'object' || Array.isArray(edit)) {
      throw new TypeError('each layer edit must be an object');
    }
    if (edit.type === 'set-state-default' || edit.type === 'remove-state-declaration') {
      if (!session || typeof edit.key !== 'string' || (edit.type === 'set-state-default' && edit.value === undefined)) {
        throw new TypeError('Invalid state declaration edit');
      }
      return edit;
    }
    if (typeof edit.id !== 'string' || !edit.id) {
      throw new TypeError('layer edit id must be a non-empty string');
    }
    if (session && edit.type === 'update-source-data' && edit.diff) {
      return { type: 'update-geojson', id: edit.id, ...edit.diff };
    }
    if (session && (edit.type === 'move-layer' || edit.type === 'update-source-data'
      || edit.type === 'add-layer' || edit.type === 'remove-layer'
      || edit.type === 'add-source' || edit.type === 'remove-source')) return edit;
    if (edit.type === 'paint' || edit.type === 'layout') {
      if (typeof edit.property !== 'string' || !edit.property) {
        throw new TypeError(`${edit.type} edit property must be a non-empty string`);
      }
      return { type: edit.type, id: edit.id, property: edit.property, value: edit.value === undefined ? null : edit.value };
    }
    if (edit.type === 'filter') {
      return { type: 'filter' as const, id: edit.id, filter: edit.filter === undefined ? null : edit.filter };
    }
    if (edit.type === 'zoom-range') {
      for (const [name, bound] of [['min', edit.min], ['max', edit.max]] as const) {
        if (bound !== undefined && bound !== null && (typeof bound !== 'number' || !Number.isFinite(bound))) {
          throw new RangeError(`zoom-range ${name} must be a finite number or null`);
        }
      }
      return { type: 'zoom-range' as const, id: edit.id, min: edit.min ?? null, max: edit.max ?? null };
    }
    throw new TypeError(`unknown layer edit type: ${String((edit as { type?: unknown }).type)}`);
  });
}

function applyEditsToStyleSnapshot(style: StyleSpecification, edits: Iterable<LayerEdit>): void {
  const layers = new Map(style.layers.map(layer => [layer.id, layer]));
  for (const edit of edits) {
    const layer = layers.get(edit.id) as Record<string, unknown> | undefined;
    if (!layer) continue;
    if (edit.type === 'paint' || edit.type === 'layout') {
      const bucket = (layer[edit.type] && typeof layer[edit.type] === 'object' ? layer[edit.type] : (layer[edit.type] = {})) as Record<string, unknown>;
      if (edit.value === null || edit.value === undefined) delete bucket[edit.property];
      else bucket[edit.property] = structuredClone(edit.value);
    } else if (edit.type === 'filter') {
      if (edit.filter === null || edit.filter === undefined) delete layer.filter;
      else layer.filter = structuredClone(edit.filter);
    } else if (edit.type === 'zoom-range') {
      if (edit.min === null || edit.min === undefined) delete layer.minzoom;
      else layer.minzoom = edit.min;
      if (edit.max === null || edit.max === undefined) delete layer.maxzoom;
      else layer.maxzoom = edit.max;
    }
  }
}

// Match LayerEditor: freeze direct references before applying any edits.
// Only the fields present on the original parent override the child. Paint is local.
function resolveLayerRefs(layers: LayerSpecification[]): LayerSpecification[] {
  if (!layers.some(layer => 'ref' in layer)) return layers;
  const byId = new Map(layers.map(layer => [layer.id, layer]));
  const inherited = new Set(['type', 'source', 'source-layer', 'filter', 'layout', 'minzoom', 'maxzoom']);
  return layers.map(layer => {
    if (!('ref' in layer) || typeof layer.ref !== 'string') return layer;
    const parent = byId.get(layer.ref);
    if (!parent || 'ref' in parent) return layer;
    const resolved: Record<string, unknown> = { ...layer };
    delete resolved.ref;
    for (const [key, value] of Object.entries(parent)) {
      if (inherited.has(key)) resolved[key] = value;
    }
    // toStyle edits layout objects in place. A child must own its copy.
    return structuredClone(resolved) as LayerSpecification;
  });
}

function restoresOriginal(layer: LayerSpecification, edit: LayerEdit): boolean {
  if (edit.type === 'zoom-range') {
    return (layer.minzoom ?? null) === edit.min && (layer.maxzoom ?? null) === edit.max;
  }
  const original = edit.type === 'filter'
    ? ('filter' in layer ? layer.filter : undefined)
    : (layer[edit.type] as Record<string, unknown> | undefined)?.[edit.property];
  const value = edit.type === 'filter' ? edit.filter : edit.value;
  if (original === undefined || original === null) return value === undefined || value === null;
  if (typeof original !== 'object' || typeof value !== 'object' || value === null) return original === value;
  return JSON.stringify(original) === JSON.stringify(value);
}

/** Keep one successful write per field since setStyle, shared by replay and toStyle(). */
export class StyleSnapshot {
  #captured: StyleSpecification | string;
  readonly glyphs: string | undefined;
  readonly baseLayerCount: number;

  // A static render usually needs just the glyph URL and layer count. Materialize
  // the original JSON once if an edit, TileJSON lookup or toStyle needs it.
  get #base(): StyleSpecification {
    if (typeof this.#captured === 'string') this.#captured = JSON.parse(this.#captured) as StyleSpecification;
    return this.#captured;
  }

  readonly #edits = new Map<string, LayerEdit>();
  readonly #sources = new Map<string, SourceUpdate>();
  readonly #inserted = new Set<string>();
  readonly #addedSources = new Map<string, SourceAdd>();
  #originalSources?: Set<string>;
  #tileDocuments?: Set<string>;
  readonly #defaults = new Map<string, StateEdit>();
  #layers?: Map<string, LayerSpecification>;
  #replay?: string;
  #originalOrder?: string[];
  #revision = 0;

  get revision(): number { return this.#revision; }

  // Only a TileJSON response can unlock tile requests during a custom glyph batch.
  isTileDocument(url: string): boolean {
    if (!this.#tileDocuments) {
      this.#tileDocuments = new Set();
      for (const source of Object.values(this.#base.sources ?? {})) {
        if ((source?.type === 'vector' || source?.type === 'raster' || source?.type === 'raster-dem') && source.url) {
          this.#tileDocuments.add(source.url);
        }
      }
    }
    return this.#tileDocuments.has(url);
  }

  /** A snapshot containing request-local overlays must never enter the style cache. */
  readonly composed: boolean;

  constructor(style: StyleSpecification, composed = false, json?: string) {
    this.composed = composed;
    this.glyphs = style.glyphs;
    this.baseLayerCount = style.layers.length;
    this.#captured = captureProjectionStyle(style, json);
  }

  /** Sessions own immutable captures, so a large data update needs no second
   * JSON parse. For caller-owned direct edits use the submitted JSON. */
  record(json: string, captured?: readonly StyleEdit[]): readonly StyleEdit[] {
    if (json === '[]') return [];
    const patch = captured ? { revision: this.#revision + 1, edits: captured }
      : JSON.parse(json) as LayerEdit[] | { revision: number; edits: StyleEdit[] };
    const edits = Array.isArray(patch) ? patch : patch.edits;
    if (!Array.isArray(patch)) this.#revision = patch.revision;
    for (const edit of edits) {
      if (edit.type === 'set-state-default' || edit.type === 'remove-state-declaration') {
        const original = this.#base.state;
        const declared = original && Object.hasOwn(original, edit.key);
        // Keys introduced and later removed need no tombstone on a fresh core.
        if (edit.type === 'remove-state-declaration' && !declared) this.#defaults.delete(edit.key);
        else this.#defaults.set(edit.key, edit);
        continue;
      }
      if (edit.type === 'add-source' || edit.type === 'remove-source') {
        const sources = this.#base.sources;
        this.#tileDocuments = undefined;
        this.#originalSources ??= new Set(Object.keys(sources));
        this.#sources.delete(edit.id);
        if (edit.type === 'remove-source') {
          delete sources[edit.id];
          this.#addedSources.delete(edit.id);
        } else {
          this.#addedSources.set(edit.id, edit);
          const value = edit.source.type === 'geojson' && typeof edit.source.data !== 'string'
            ? { ...edit.source, data: { type: 'FeatureCollection', features: [] } } : edit.source;
          Object.defineProperty(sources, edit.id, { value, writable: true, enumerable: true, configurable: true });
        }
        continue;
      }
      if (edit.type === 'update-source-data') {
        const added = this.#addedSources.get(edit.id);
        if (added?.source.type === 'geojson') {
          const data = edit.data as typeof added.source.data;
          this.#addedSources.set(edit.id, { ...added, source: { ...added.source, data } });
        } else this.#sources.set(edit.id, { type: edit.type, id: edit.id, data: edit.data });
        continue;
      }
      if (edit.type === 'move-layer' || edit.type === 'add-layer' || edit.type === 'remove-layer') {
        const layers = this.#base.layers;
        this.#originalOrder ??= layers.map(layer => layer.id);
        const layer = edit.type === 'add-layer' ? edit.layer : layers.splice(layers.findIndex(l => l.id === edit.id), 1)[0];
        if (edit.type === 'remove-layer') {
          this.#inserted.delete(edit.id);
          this.#layers?.delete(edit.id);
          for (const [key, old] of this.#edits) if (old.id === edit.id) this.#edits.delete(key);
          continue;
        }
        if (edit.type === 'add-layer') {
          this.#inserted.add(edit.id);
          this.#layers?.set(edit.id, layer);
        }
        const at = edit.before === null ? layers.length : layers.findIndex(l => l.id === edit.before);
        layers.splice(at, 0, layer);
        continue;
      }
      const key = JSON.stringify([edit.id, edit.type, 'property' in edit ? edit.property : null]);
      this.#layers ??= new Map(resolveLayerRefs(this.#base.layers).map(layer => [layer.id, layer]));
      const layer = this.#layers.get(edit.id);
      if (layer && restoresOriginal(layer, edit)) this.#edits.delete(key);
      else this.#edits.set(key, edit);
    }
    this.#replay = undefined;
    return edits;
  }

  /** Serialize lazily. A zero-TTL renderer can reuse the same batch across draws. */
  get replay(): string | undefined {
    if (this.#replay) return this.#replay;
    if (!this.#revision && !this.#edits.size) return undefined;
    const edits: StyleEdit[] = [];
    for (const id of this.#originalSources ?? []) {
      if (this.#addedSources.has(id) || !Object.hasOwn(this.#base.sources, id)) edits.push({ type: 'remove-source', id });
    }
    for (const edit of this.#addedSources.values()) edits.push(edit);
    for (const edit of this.#sources.values()) edits.push(edit);
    for (const edit of this.#defaults.values()) edits.push(edit);
    if (this.#originalOrder) {
      for (const edit of planStructure(this.#originalOrder, this.#base.layers, this.#inserted)!) edits.push(edit);
    }
    for (const edit of this.#edits.values()) edits.push(edit);
    // A new handle starts at zero, including after a round trip to the base style.
    return this.#replay = JSON.stringify(this.#revision ? { baseRevision: 0, revision: this.#revision, edits } : edits);
  }

  toStyle(name: string, tiles: (source: string) => string): StyleSpecification {
    const result = projectedStyle(this.#base, name, tiles);
    if (this.#defaults.size) {
      const state = Object.assign(Object.create(null), result.state);
      for (const edit of this.#defaults.values()) {
        if (edit.type === 'remove-state-declaration') delete state[edit.key];
        else state[edit.key] = { default: structuredClone(edit.value) };
      }
      result.state = state;
    }
    if (this.#edits.size) applyEditsToStyleSnapshot(result, this.#edits.values());
    return result;
  }
}

/**
 * Render a MapLibre Style as a static 2D RGBA image: what `MapRenderer` of `@ml2drender/wasm` and of
 * `@ml2drender/node` do, on their own backends.
 */
export abstract class BaseMapRenderer {
  readonly #backend: Backend;

  protected constructor(backend: Backend) {
    this.#backend = backend;
  }

  /**
   * Release the underlying renderer and its cached resources immediately (or as soon as any
   * in-flight render finishes). Safe to call more than once.
   */
  dispose(): void {
    this.#backend.dispose();
  }

  /**
   * Replace the style while keeping compatible cached tiles, sprites and glyphs.
   * Throws without altering the current style if the new style is invalid.
   * @deprecated Create a renderer per style. To change the style of a map on screen, use `createMapSession`.
   */
  async setStyle(style: StyleSpecification): Promise<void> {
    const [json, snapshot] = prepareStyle(style, this.#backend.sourceFilters);
    await this.#write(() => this.#backend.setStyle(json, snapshot));
  }

  /**
   * Apply a batch of layer edits atomically, reusing cached tiles and unaffected layer buckets.
   * Throws without altering the current style if any edit is invalid.
   * @deprecated To draw variants of a style, read `global-state` in it and pass `globalState` to each render, or create another renderer.
   * To change the style of a map on screen, use `createMapSession`.
   */
  async editLayers(edits: readonly LayerEdit[]): Promise<void> {
    const json = serializeLayerEdits(edits);
    await this.#write(() => this.#backend.editLayers(json));
  }

  #write(write: () => void): void | Promise<void> {
    return this.#backend.enqueueWrite ? this.#backend.enqueueWrite(write) : write();
  }

  /** Set a layer paint property (`null` restores the default).
   * @deprecated See {@link editLayers}. */
  async setPaintProperty(id: string, property: string, value: unknown): Promise<void> {
    await this.editLayers([{ type: 'paint', id, property, value }]);
  }

  /** Set a layer layout property (`null` restores the default).
   * @deprecated See {@link editLayers}. */
  async setLayoutProperty(id: string, property: string, value: unknown): Promise<void> {
    await this.editLayers([{ type: 'layout', id, property, value }]);
  }

  /** Replace a layer filter (`null` removes it).
   * @deprecated See {@link editLayers}. */
  async setFilter(id: string, filter: unknown): Promise<void> {
    await this.editLayers([{ type: 'filter', id, filter }]);
  }

  /** Set inclusive `min` and exclusive `max` zoom bounds on a layer (`null` removes that bound).
   * @deprecated See {@link editLayers}. */
  async setLayerZoomRange(id: string, min: number | null, max: number | null): Promise<void> {
    await this.editLayers([{ type: 'zoom-range', id, min, max }]);
  }

  /** Fetch required resources and return a new RGBA image of a Web Mercator camera. */
  async renderView(view: View, options?: RenderOptions): Promise<RenderedImage> {
    return this.#draw(coreView(view, false), coreState(options), options?.signal);
  }

  /**
   * `renderView` of an XYZ tile of the Web Mercator grid, with labels placed so that tiles rendered separately join
   * (like MapLibre Native's tile mode): a point label crossing the tile's border is drawn whole in both tiles or in
   * neither. Point labels crossing a tile border are placed first, from the vector tiles' buffers, the same way in
   * both tiles; `symbol-placement: line` labels and `symbol-avoid-edges` labels stay inside the tile, and
   * `line-center` labels may be cut at the border. No `margin` is needed: a tile then needs only the vector tiles
   * under it, as long as their buffers (e.g. Planetiler's per-layer `buffer`) hold the point labels reaching into it.
   * Labels near the border may therefore differ from `renderView` of the same area, which places them for that image
   * alone, as GL JS does.
   */
  async renderTile(tile: Tile, options?: RenderOptions): Promise<RenderedImage> {
    return this.#draw(coreView(tileView(this.#backend, tile), true), coreState(options), options?.signal);
  }

  /** `renderView` of a longitude/latitude box, `box.size` CSS pixels on the long side. */
  async render(box: LngLatBox, options?: RenderOptions): Promise<RenderedImage> {
    return this.renderView(this.#boxView(box), options);
  }

  #boxView(box: LngLatBox): View {
    const [west, south, east, north] = box.bbox;
    const camera = this.#backend.fitLngLat(west, south, east, north, longSide(box.size));
    if (!camera) throw new RangeError('bbox must be [west, south, east, north] with a non-empty area');
    return cameraView(camera, box);
  }

  /** Draw a tile, camera or longitude/latitude box directly to PNG, WebP or JPEG bytes. */
  async renderEncoded(target: Tile | View | LngLatBox, format: ImageFormat, options?: RenderOptions): Promise<Uint8Array<ArrayBuffer>> {
    const view = 'z' in target ? coreView(tileView(this.#backend, target), true)
      : coreView('bbox' in target ? this.#boxView(target) : target, false);
    return this.#encode(view, format, options);
  }

  async #encode(view: CoreView | CoreBox, format: ImageFormat, options?: RenderOptions) {
    if (format !== 'png' && format !== 'webp') {
      if (!format || typeof format !== 'object' || ('webp' in format) === ('jpeg' in format)) {
        throw new TypeError('expected png, webp, { webp: quality } or { jpeg: quality }');
      }
      format = 'webp' in format ? webp(format.webp) : jpeg(format.jpeg);
    }
    const state = coreState(options);
    if (this.#backend.renderEncoded) return this.#backend.renderEncoded(view, format, state, options?.signal);
    const { bytes } = await this.#backend.render(view, state, options?.signal);
    const { width, height } = pixelSize(view);
    return this.#backend.encode(bytes, width, height, format);
  }

  /** This renderer drawing in `crs`, on its tile grid. Resources fetched for one CRS serve the others too. */
  projected(crs: Crs): ProjectedRenderer {
    const backend = this.#backend;
    const { projjson, tile, cameraBox } = projectedGrid(backend, crs);
    const boxView = (box: ProjectedBox): SizedBox => {
      const { bbox, pixelRatio, margin } = box;
      if ((box.size === undefined) === (box.width === undefined && box.height === undefined)) {
        throw new TypeError('a box takes either size, or width and height');
      }
      const [width, height] = box.size === undefined ? [box.width, box.height] : fitProjected(backend, bbox, box.size);
      return { bbox, width, height, pixelRatio, margin };
    };
    const tileBox = ({ tileSize = 256, pixelRatio, margin, ...zxy }: Tile): SizedBox => {
      if (!Number.isInteger(tileSize) || tileSize < 1) throw new RangeError('tileSize must be a positive integer');
      const { bbox, aspect } = tile(zxy);
      return { bbox, width: tileSize, height: Math.max(1, Math.round(tileSize * aspect)), pixelRatio, margin, tiled: true };
    };
    const render = (view: SizedBox, options?: RenderOptions) => this.#draw(coreBox(projjson, view), coreState(options), options?.signal);
    return {
      crs,
      render: async (box, options) => render(boxView(box), options),
      renderTile: async (target, options) => render(tileBox(target), options),
      renderView: async (view, options) => render(cameraBox(view), options),
      renderEncoded: async (target, format, options) => {
        const view = 'z' in target ? tileBox(target) : 'bbox' in target ? boxView(target) : cameraBox(target);
        return this.#encode(coreBox(projjson, view), format, options);
      },
      project: ([lng, lat]) => {
        if (!Number.isFinite(lng) || !Number.isFinite(lat)) throw new RangeError('lng and lat must be finite');
        const [x, y] = backend.forward(projjson, lng, lat);
        return Number.isFinite(x) && Number.isFinite(y) ? [x, y] : null;
      },
      unproject: ([x, y]) => {
        if (!Number.isFinite(x) || !Number.isFinite(y)) throw new RangeError('x and y must be finite');
        return backend.inverse(projjson, x, y);
      },
      getTile: async (sourceTile, options) => {
        if (typeof sourceTile.source !== 'string' || !sourceTile.source) throw new TypeError('source must be a source id');
        const box = coreBox(projjson, { bbox: tile(sourceTile).bbox, width: 512, height: 512 });
        return backend.exportTile(box, sourceTile.source, options?.signal);
      },
      toStyle: ({ tiles }) => backend.snapshot.toStyle(crs.name ?? '', tiles),
    };
  }

  async #draw(view: CoreView | CoreBox, state: CoreState, signal?: AbortSignal): Promise<RenderedImage> {
    return renderedImage(this.#backend, view, await this.#backend.render(view, state, signal));
  }
}

export function pixelSize(view: CoreView | CoreBox) {
  return { width: Math.round(view.width * view.pixelRatio), height: Math.round(view.height * view.pixelRatio) };
}

export function renderedImage(backend: ImageEncoder, view: CoreView | CoreBox, result: RenderResult): RenderedImage {
  const { bytes, isLoading, isFading } = result;
  const { width, height } = pixelSize(view);
  const data = new Uint8ClampedArray(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  return {
    width, height, data, isLoading, isFading, attributions: result.attributions,
    toPng: async () => backend.encode(bytes, width, height, 'png'),
    toWebp: async quality => backend.encode(bytes, width, height, quality === undefined ? 'webp' : webp(quality)),
    toJpeg: async (quality) => backend.encode(bytes, width, height, jpeg(quality)),
  };
}

/**
 * Snapshot the subset of a style needed by `projectedStyle` (`toStyle()`).
 * Inline GeoJSON `data` objects are replaced with an empty FeatureCollection
 * before `structuredClone` because `projectedStyle` turns GeoJSON sources into
 * vector tile sources and never reads `source.data`.
 */
function captureProjectionStyle(style: StyleSpecification, json?: string): StyleSpecification | string {
  if (!style || typeof style !== 'object' || !style.sources || typeof style.sources !== 'object') {
    return structuredClone(style);
  }
  let stripped = false;
  const sources: Record<string, SourceSpecification> = Object.create(null);
  for (const [id, source] of Object.entries(style.sources)) {
    if (source && source.type === 'geojson' && typeof source.data !== 'string') {
      sources[id] = { ...source, data: { type: 'FeatureCollection', features: [] } };
      stripped = true;
    } else {
      sources[id] = source;
    }
  }
  if (stripped) return structuredClone({ ...style, sources });
  return json ?? structuredClone(style);
}

/** Build the style for reprojected sources without instantiating a renderer. */
export function projectedStyle(style: StyleSpecification, name: string, tiles: (source: string) => string): StyleSpecification {
  if (typeof name !== 'string' || !name) throw new TypeError('crs.name is required for toStyle');
  const sources: Record<string, SourceSpecification> = {};
  for (const [id, source] of Object.entries(style.sources)) {
    const common = { tiles: [tiles(id)], ...('attribution' in source && source.attribution ? { attribution: source.attribution } : {}) };
    if (source.type === 'vector' || source.type === 'geojson') sources[id] = { type: 'vector', ...common };
    else if (source.type === 'raster' || source.type === 'image') sources[id] = { type: 'raster', tileSize: 512, ...common };
    else if (source.type === 'raster-dem') sources[id] = { type: 'raster-dem', tileSize: 512, encoding: 'terrarium', ...common };
  }
  const layers = resolveLayerRefs(style.layers).flatMap((layer): LayerSpecification[] => {
    if (!('source' in layer) || typeof layer.source !== 'string') return [layer];
    if (!sources[layer.source]) return [];
    return [style.sources[layer.source].type === 'geojson' ? { ...layer, 'source-layer': layer.source } as LayerSpecification : layer];
  });
  return structuredClone({ ...style, projection: { type: name }, sources, layers });
}

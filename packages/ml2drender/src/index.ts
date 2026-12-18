import type { LayerSpecification, SourceSpecification, StyleSpecification } from '@maplibre/maplibre-gl-style-spec';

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
   * Oblique Stereographic, Hotine Oblique Mercator, Krovak (North Orientated), Cassini-Soldner, American Polyconic,
   * Lambert Azimuthal Equal Area, Azimuthal Equidistant, Lambert Cylindrical Equal Area, Equidistant Cylindrical,
   * Orthographic, Equal Earth, Mollweide, Robinson, Sinusoidal, Natural Earth, Winkel Tripel, Miller Cylindrical and
   * PROJ's Geostationary Satellite, without datum shifts.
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
export interface ProjectedBox {
  /**
   * In CRS units (degrees for longlat), always easting/longitude first whatever the CRS's axis order; the CRS's y
   * axis is up. For a rotated view, use `renderView`.
   */
  bbox: [minX: number, minY: number, maxX: number, maxY: number];
  /** Positive integer CSS pixels of the image's long side; the image has the box's aspect ratio. */
  size: number;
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

/** A `MapRenderer` drawing in a CRS (see `MapRenderer.projected`). */
export interface ProjectedRenderer {
  /** The CRS given to `MapRenderer.projected`. */
  readonly crs: Crs;
  /** Fetch required resources and return a new RGBA image of `box.bbox` (CRS units). */
  render(box: ProjectedBox): Promise<RenderedImage>;
  /**
   * `render` of tile `z/x/y` of the CRS's grid, `tileSize` CSS pixels (default 256) wide and as high as the grid's
   * tiles are (square in GL JS's grid). Zoom levels and ranges of `z`, `x` and `y` are the grid's. Labels are placed
   * so that tiles rendered separately join, as in {@link MapRenderer.renderTile}.
   */
  renderTile(tile: Tile): Promise<RenderedImage>;
  /**
   * `render` of MapLibre GL JS's camera in the CRS (registered with `addProjection`): `center` in degrees, a tile
   * of the grid's first level (tile 0/0/0 of GL JS's) 512 CSS pixels wide at zoom 0, turned around `center` by
   * `bearing`.
   */
  renderView(view: View): Promise<RenderedImage>;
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
  getTile(tile: SourceTile): Promise<Uint8Array<ArrayBuffer>>;
  /**
   * The style for MapLibre GL JS to draw in the CRS (registered with `addProjection` as `crs.name`) from tiles of
   * `getTile`, whose URL templates (`{z}/{x}/{y}` of the CRS's grid) `tiles` gives for each source: vector and
   * GeoJSON sources become vector sources (layers of a GeoJSON source read the layer named after it), raster and
   * image sources raster sources, raster-dem sources terrarium ones, all of 512 px tiles. Layers of other sources
   * (video) are left out. The style is the one given to `init`.
   */
  toStyle(options: { tiles: (source: string) => string }): StyleSpecification;
}

/** A rendered RGBA image, with encoders that run inside WASM. */
export interface RenderedImage {
  /** Pixels: CSS pixels × `pixelRatio`. */
  width: number;
  /** Pixels: CSS pixels × `pixelRatio`. */
  height: number;
  /** Row-major, 8-bit RGBA pixels. */
  data: Uint8ClampedArray<ArrayBuffer>;
  /** Encode `data` inside WASM as an owned, lossless RGBA8 PNG. */
  toPng(): Uint8Array<ArrayBuffer>;
  /** Encode `data` inside WASM as an owned, lossless WebP. */
  toWebp(): Uint8Array<ArrayBuffer>;
  /** Encode `data` inside WASM as an owned JPEG of `quality` (1–100), flattened over black. */
  toJpeg(quality: number): Uint8Array<ArrayBuffer>;
}

export type { StyleSpecification };

/** Tile retention when the last overlapping render finishes; see `InitOptions.cache.tiles`. */
export type TileRetention = 'lru' | 'parent' | 'none';

/** Options of `MapRenderer.init`. */
export interface InitOptions {
  /** Load complete resource bytes, or null for a missing resource (HTTP 404). Other failures must reject. */
  loadResource?: (url: string) => Promise<Uint8Array<ArrayBuffer> | null>;
  /** Precompiled WASM (required on Cloudflare Workers). Defaults to the bundled asset in browsers. */
  wasm?: WebAssembly.Module;
  /**
   * Decoded resources (tiles and their layer geometry, sprites, glyphs) are kept inside the
   * renderer and reused by later renders; the first render ttlMs or more after they started
   * being kept drops them. With 0, overlapping renders share resources in bounded batches.
   * The last render in each batch releases them.
   * Infinity never expires. Default: 5 minutes.
   * With 0, a render also drops each layer bucket once drawn, which lowers its peak memory
   * (e.g. on Cloudflare Workers, whose 128 MB includes WASM memory, which never shrinks).
   * Fetched bytes are not cached: rely on the HTTP cache, or cache in `loadResource`.
   */
  cache?: {
    /** Milliseconds; 0 or `Infinity` included. Default: 300 000 (5 minutes). */
    ttlMs?: number;
    /**
     * Reuse compiled styles across resource expiration. Default is false.
     * With zero TTL, renderers of the same WASM module share the last four
     * style JSON snapshots and their compiled data, including inline GeoJSON.
     * Downloaded resources still follow ttlMs.
     */
    reuseStyle?: boolean;
    /**
     * Tile retention when the last overlapping render finishes. Default: 'lru'.
     * 'parent' keeps at most one overzoom vector parent per source. 'none' drops all tiles.
     * Both release layer buckets and reuse the style, TileJSON, sprites and glyphs until
     * the TTL expires. With ttlMs: 0 fetched resources are discarded, regardless of this setting.
     */
    tiles?: TileRetention;
  };
}

interface WasmExports {
  memory: WebAssembly.Memory;
  alloc(len: number): number;
  dealloc(ptr: number, len: number): void;
  out_ptr(): number;
  out_len(): number;
  style_compile(ptr: number, len: number): number;
  style_free(handle: number): void;
  renderer_from_style(style: number, ...view: ViewArgs): number;
  renderer_new(stylePtr: number, styleLen: number, ...view: ViewArgs): number;
  renderer_set_view(handle: number, ...view: ViewArgs): void;
  renderer_set_projected_view(handle: number, projjsonPtr: number, projjsonLen: number, minX: number, minY: number, maxX: number, maxY: number, bearing: number, width: number, height: number, pixelRatio: number, margin: number, tiled: number): number;
  renderer_set_ticket(handle: number, ticket: number): void;
  renderer_trim_tiles(handle: number, keepParent: number): void;
  renderer_set_keep_buckets(handle: number, keep: number): void;
  renderer_needs(handle: number): number;
  renderer_provide(handle: number, urlPtr: number, urlLen: number, dataPtr: number, dataLen: number, found: number): void;
  renderer_render(handle: number, oldest: number): number;
  renderer_set_export_source(handle: number, ptr: number, len: number): number;
  renderer_export_tile(handle: number, oldest: number): number;
  encode_png(ptr: number, len: number, width: number, height: number): number;
  encode_webp(ptr: number, len: number, width: number, height: number): number;
  encode_jpeg(ptr: number, len: number, width: number, height: number, quality: number): number;
  renderer_free(handle: number): void;
  projection_new(ptr: number, len: number): number;
  projection_forward(handle: number, lng: number, lat: number): number;
  projection_free(handle: number): void;
  tile_matrix(projjsonPtr: number, projjsonLen: number, gridPtr: number, gridLen: number, z: number, x: number, y: number): number;
  xy_ptr(): number;
}

/** `tiled`: 1 for a tile of a grid, whose labels are placed so that the tiles join (the core's `View::tiled`). */
type ViewArgs = [lng: number, lat: number, zoom: number, bearing: number, width: number, height: number, pixelRatio: number, margin: number, tiled: number];

/** A WASM renderer shared by overlapping renders; freed once retired and idle. */
interface Core {
  handle: number;
  createdAt: number;
  active: number;
  retired: boolean;
  uses: number;
  pending: Requests;
}

type Requests = Map<string, { request: Promise<void>; waiters: Map<Core, number> }>;
// Bound the lifetime of a zero-TTL core even under continuous traffic.
const OVERLAP_RENDERS = 16;

const encoder = new TextEncoder();
const decoder = new TextDecoder();
const DEFAULT_TTL_MS = 5 * 60 * 1000;

async function fetchResource(url: string): Promise<Uint8Array<ArrayBuffer> | null> {
  const response = await fetch(url);
  if (!response.ok) {
    await response.body?.cancel();
    if (response.status === 404) return null;
    throw new Error(`Resource fetch failed: HTTP ${response.status} ${url}`);
  }
  return new Uint8Array(await response.arrayBuffer());
}

/** The bundled module, compiled once. */
let bundled: Promise<WebAssembly.Module> | undefined;

async function loadWasm(module: WebAssembly.Module | undefined): Promise<WasmExports> {
  if (!module) {
    // Vite bundles this asset for browsers. Workers supply their imported module and
    // never fetch or compile WASM at runtime. Fetched directly: `loadResource` serves the style.
    if (!bundled) {
      const url = new URL('../wasm/ml2drender_wasm.wasm', import.meta.url).href;
      bundled = fetchResource(url).then((bytes) => {
        if (bytes === null) throw new Error(`WASM not found: ${url}`);
        return WebAssembly.compile(bytes);
      });
      // A failed load is retried by the next call.
      bundled.catch(() => { bundled = undefined; });
    }
    module = await bundled;
  }
  const instance = await WebAssembly.instantiate(module);
  return instance.exports as unknown as WasmExports;
}

/** Copied output buffer of the last call. */
function output(w: WasmExports): Uint8Array<ArrayBuffer> {
  return new Uint8Array(w.memory.buffer, w.out_ptr(), w.out_len()).slice();
}

function withBytes<T>(w: WasmExports, bytes: Uint8Array, call: (ptr: number, len: number) => T): T {
  const ptr = w.alloc(bytes.length);
  new Uint8Array(w.memory.buffer, ptr, bytes.length).set(bytes);
  try {
    return call(ptr, bytes.length);
  } catch (error) {
    // A trap may have left the allocator unusable, even in an outer withBytes.
    if (error instanceof WebAssembly.RuntimeError) brokenInstances.add(w);
    throw error;
  } finally {
    if (!brokenInstances.has(w)) w.dealloc(ptr, bytes.length);
  }
}

// Shared renderers have no retained resources. Only their compiled styles can
// survive a render. Keys are the exact JSON snapshots, including property order.
const STYLE_LIMIT = 4;
const styles = new WeakMap<WasmExports, Map<string, number>>();

function compileHandle(w: WasmExports, json: string): number {
  const handle = withBytes(w, encoder.encode(json), (ptr, len) => w.style_compile(ptr, len));
  if (!handle) throw new Error(decoder.decode(output(w)));
  return handle;
}

// Look up the handle immediately before renderer_from_style, with no await in
// between. A MapRenderer can outlive any number of evictions.
function cachedStyle(w: WasmExports, json: string): number {
  let cache = styles.get(w);
  if (!cache) {
    cache = new Map();
    styles.set(w, cache);
  }
  let handle = cache.get(json);
  if (handle !== undefined) {
    cache.delete(json);
  } else {
    if (cache.size >= STYLE_LIMIT) {
      const [key, old] = cache.entries().next().value!;
      cache.delete(key);
      w.style_free(old);
    }
    handle = compileHandle(w, json);
  }
  cache.set(json, handle);
  return handle;
}

/**
 * One WASM instance per module (the bundled one under `undefined`), shared by renderers that keep
 * nothing between renders (`ttlMs` 0): memory freed by one render is reused by the next. (WASM memory never shrinks, and an instance per renderer holds its own until collected;
 * on Cloudflare Workers all of it counts towards the isolate's 128 MB.) A renderer that keeps
 * resources gets its own instance, which goes with it.
 */
const instances = new Map<WebAssembly.Module | undefined, Promise<WasmExports>>();
/** Instances a trap (Rust panic or out of memory) left in an unknown state. */
const brokenInstances = new WeakSet<WasmExports>();

function sharedWasm(module: WebAssembly.Module | undefined): Promise<WasmExports> {
  let instance = instances.get(module);
  if (!instance) {
    const loading = loadWasm(module);
    instances.set(module, loading);
    // A failed load is retried by the next call.
    loading.catch(() => { if (instances.get(module) === loading) instances.delete(module); });
    instance = loading;
  }
  return instance;
}

/** Later loads get a new instance. */
function discardInstance(module: WebAssembly.Module | undefined, instance: Promise<WasmExports>, w: WasmExports) {
  brokenInstances.add(w);
  styles.delete(w);
  if (instances.get(module) === instance) instances.delete(module);
}

function viewArgs(view: View, tiled = false): ViewArgs {
  const [lng, lat] = view.center;
  for (const [name, value] of Object.entries({ lng, lat, zoom: view.zoom, bearing: view.bearing ?? 0 })) {
    if (!Number.isFinite(value)) throw new RangeError(`${name} must be finite`);
  }
  return [lng, lat, view.zoom, view.bearing ?? 0, ...sizeArgs(view), marginArg(view.margin), Number(tiled)];
}

/** Width and height (positive uint32 integers) and a finite, positive pixel ratio. */
function sizeArgs({ width, height, pixelRatio = 1 }: { width: number; height: number; pixelRatio?: number }): [number, number, number] {
  for (const [name, value] of [['width', width], ['height', height]] as const) {
    if (!Number.isInteger(value) || value < 1 || value > 0xffffffff) throw new RangeError(`${name} must be a positive uint32 integer`);
  }
  if (!Number.isFinite(pixelRatio) || pixelRatio <= 0) throw new RangeError('pixelRatio must be finite and positive');
  return [width, height, pixelRatio];
}

function tileView({ z, x, y, tileSize = 256, pixelRatio, margin }: Tile): View {
  const n = 2 ** z;
  if (!Number.isInteger(z) || z < 0 || z > 30) throw new RangeError('z must be an integer in 0..=30');
  if (!Number.isInteger(x) || !Number.isInteger(y) || x < 0 || y < 0 || x >= n || y >= n) throw new RangeError('x and y must be integers in 0..2^z');
  if (!Number.isInteger(tileSize) || tileSize < 1) throw new RangeError('tileSize must be a positive integer');
  return {
    center: [((x + 0.5) / n) * 360 - 180, Math.atan(Math.sinh(Math.PI * (1 - (2 * (y + 0.5)) / n))) * 180 / Math.PI],
    // MapLibre's zoom puts the world in 512 CSS pixels at zoom 0.
    zoom: z + Math.log2(tileSize / 512),
    width: tileSize,
    height: tileSize,
    pixelRatio,
    margin,
  };
}

const MAX_LAT = 85.0511287798066;

function fitLngLat({ bbox: [west, south, east, north], size, pixelRatio, margin }: LngLatBox): View {
  if (east < west) east += 360;
  [south, north] = [south, north].map((lat) => Math.max(-MAX_LAT, Math.min(MAX_LAT, lat)));
  if (!(east > west && north > south)) throw new RangeError('bbox must be [west, south, east, north] with a non-empty area');
  // Web Mercator y in world units (0 at the north edge, 1 at the south edge).
  const my = (lat: number) => (1 - Math.log(Math.tan(Math.PI / 4 + (lat * Math.PI) / 360)) / Math.PI) / 2;
  const [y0, y1] = [my(north), my(south)];
  const [dx, dy] = [(east - west) / 360, y1 - y0];
  const [width, height, scale] = fitSize(dx, dy, size);
  const lng = (west + east) / 2;
  return {
    center: [lng > 180 ? lng - 360 : lng, Math.atan(Math.sinh(Math.PI * (1 - (y0 + y1)))) * 180 / Math.PI],
    // `scale` is CSS pixels per world.
    zoom: Math.log2(scale / 512),
    width,
    height,
    pixelRatio,
    margin,
  };
}

/** Width and height of a `dx` x `dy` box with `size` on the long side (at least 1 on the short one), and the scale. */
function fitSize(dx: number, dy: number, size: number): [width: number, height: number, scale: number] {
  if (!Number.isInteger(size) || size < 1 || size > 0xffffffff) throw new RangeError('size must be a positive uint32 integer');
  const scale = size / Math.max(dx, dy);
  return [Math.max(1, Math.round(dx * scale)), Math.max(1, Math.round(dy * scale)), scale];
}

/** A `ProjectedBox` of a size in CSS pixels. */
/** A box turned around its center by `bearing` degrees (`renderView`), at `width` x `height` CSS pixels. */
type SizedBox = Omit<ProjectedBox, 'size'> & { bearing?: number; width: number; height: number; tiled?: boolean };

function marginArg(value = 0): number {
  const margin = nonnegative(value, 'margin');
  if (!Number.isInteger(margin) || margin > 0xffffffff) throw new RangeError('margin must be a uint32 integer');
  return margin;
}

function nonnegative(value: number, name: string): number {
  if (!Number.isFinite(value) || value < 0) throw new RangeError(`${name} must be a finite, non-negative number`);
  return value;
}

function prepareStyle(style: StyleSpecification): string {
  if (!style || typeof style !== 'object' || !Array.isArray(style.layers)) {
    throw new Error('Style must contain a layers array');
  }
  return JSON.stringify(style);
}

/**
 * Render a MapLibre Style as a static 2D RGBA image.
 *
 * @example
 * ```ts
 * const renderer = await MapRenderer.init(style);
 * const image = await renderer.renderTile({ z: 5, x: 28, y: 12 });
 * const png = image.toPng();
 * ```
 */
export class MapRenderer {
  /** The core accepting new renders. */
  private core?: Core;
  /** A trap (Rust panic or out of memory) left the WASM instance in an unknown state. */
  private broken?: unknown;
  /** Downloads shared across overlapping zero-TTL batches. */
  private readonly pending: Requests = new Map();
  /** Tickets of the renders in progress: WASM keeps the tiles they need (`renderer_set_ticket`). */
  private readonly tickets = new Set<number>();
  private lastTicket = 0;

  private readonly module: WebAssembly.Module | undefined;
  private readonly instance: Promise<WasmExports>;
  private readonly wasm: WasmExports;
  private readonly style: string | Uint8Array;
  /** The style as given, for `toStyle`. */
  private readonly original: StyleSpecification;
  private readonly loadResource: NonNullable<InitOptions['loadResource']>;
  private readonly ttlMs: number;
  private readonly tiles: TileRetention;

  private constructor(
    module: WebAssembly.Module | undefined,
    instance: Promise<WasmExports>,
    wasm: WasmExports,
    style: string | Uint8Array,
    original: StyleSpecification,
    loadResource: NonNullable<InitOptions['loadResource']>,
    ttlMs: number,
    tiles: TileRetention,
  ) {
    this.module = module;
    this.instance = instance;
    this.wasm = wasm;
    this.style = style;
    this.original = original;
    this.loadResource = loadResource;
    this.ttlMs = ttlMs;
    this.tiles = tiles;
  }

  /** Snapshot a style object and load the renderer. Resource URLs are passed to `loadResource` as written. */
  static async init(style: StyleSpecification, options: InitOptions = {}): Promise<MapRenderer> {
    const ttlMs = options.cache?.ttlMs ?? DEFAULT_TTL_MS;
    if (ttlMs !== Infinity) nonnegative(ttlMs, 'cache.ttlMs');
    const tiles = options.cache?.tiles ?? 'lru';
    if (tiles !== 'lru' && tiles !== 'parent' && tiles !== 'none') {
      throw new TypeError("cache.tiles must be 'lru', 'parent' or 'none'");
    }
    const loadResource = options.loadResource ?? fetchResource;
    const prepared = prepareStyle(style);
    const input = options.cache?.reuseStyle ? prepared : encoder.encode(prepared);
    const original = structuredClone(style);
    const instance = ttlMs === 0 ? sharedWasm(options.wasm) : loadWasm(options.wasm);
    return new MapRenderer(options.wasm, instance, await instance, input, original, loadResource, ttlMs, tiles);
  }

  /** Fetch required resources and return a new RGBA image of a Web Mercator camera. */
  async renderView(view: View): Promise<RenderedImage> {
    return this.drawView(view, false);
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
  async renderTile(tile: Tile): Promise<RenderedImage> {
    return this.drawView(tileView(tile), true);
  }

  /** `renderView` of a longitude/latitude box, `box.size` CSS pixels on the long side. */
  async render(box: LngLatBox): Promise<RenderedImage> {
    return this.renderView(fitLngLat(box));
  }

  /** This renderer drawing in `crs`, on its tile grid. Resources fetched for one CRS serve the others too. */
  projected(crs: Crs): ProjectedRenderer {
    if (!crs.projjson || typeof crs.projjson !== 'object') throw new TypeError('crs.projjson must be a PROJJSON object');
    const projjson = encoder.encode(JSON.stringify(crs.projjson));
    const grid = crs.tileMatrixSet && encoder.encode(JSON.stringify(crs.tileMatrixSet));
    // Tile z/x/y of the grid (0/0/0 for the grid's scale only).
    const tile = ({ z, x, y }: { z: number; x: number; y: number }) => {
      if (!grid) throw new TypeError('crs.tileMatrixSet is required for tiles and cameras');
      if (![z, x, y].every((v) => Number.isInteger(v) && v >= 0 && v < 2 ** 32)) throw new RangeError('z, x and y must be non-negative integers');
      return this.tileMatrix(projjson, grid, z, x, y);
    };
    const render = async (view: SizedBox) => this.draw(view, ...this.projectedArgs(projjson, view));
    return {
      crs,
      render: async ({ bbox, size, pixelRatio, margin }) => {
        const [minX, minY, maxX, maxY] = bbox;
        const [width, height] = fitSize(maxX - minX, maxY - minY, size);
        return render({ bbox, width, height, pixelRatio, margin });
      },
      renderTile: async ({ tileSize = 256, pixelRatio, margin, ...zxy }) => {
        if (!Number.isInteger(tileSize) || tileSize < 1) throw new RangeError('tileSize must be a positive integer');
        const { bbox, aspect } = tile(zxy);
        return render({ bbox, width: tileSize, height: Math.max(1, Math.round(tileSize * aspect)), pixelRatio, margin, tiled: true });
      },
      renderView: async ({ center: [lng, lat], zoom, bearing = 0, width, height, pixelRatio, margin }) => {
        if (![lng, lat, zoom, bearing].every(Number.isFinite)) throw new RangeError('center, zoom and bearing must be finite');
        const [x, y] = this.forward(projjson, lng, lat);
        if (!Number.isFinite(x) || !Number.isFinite(y)) throw new RangeError('center is outside the CRS');
        // CRS units per CSS pixel.
        const unit = tile({ z: 0, x: 0, y: 0 }).unit / 2 ** zoom;
        const [w, h] = [(width / 2) * unit, (height / 2) * unit];
        // The box at bearing 0, which the core turns around its center.
        return render({ bbox: [x - w, y - h, x + w, y + h], bearing, width, height, pixelRatio, margin });
      },
      getTile: async (sourceTile) => {
        if (typeof sourceTile.source !== 'string' || !sourceTile.source) throw new TypeError('source must be a source id');
        const view = { bbox: tile(sourceTile).bbox, width: 512, height: 512 };
        return this.run(...this.projectedArgs(projjson, view), encoder.encode(sourceTile.source), this.wasm.renderer_export_tile);
      },
      toStyle: ({ tiles }) => {
        if (typeof crs.name !== 'string' || !crs.name) throw new TypeError('crs.name is required for toStyle');
        const style = this.original;
        const sources: Record<string, SourceSpecification> = {};
        for (const [id, source] of Object.entries(style.sources)) {
          const common = { tiles: [tiles(id)], ...('attribution' in source && source.attribution ? { attribution: source.attribution } : {}) };
          if (source.type === 'vector' || source.type === 'geojson') sources[id] = { type: 'vector', ...common };
          else if (source.type === 'raster' || source.type === 'image') sources[id] = { type: 'raster', tileSize: 512, ...common };
          else if (source.type === 'raster-dem') sources[id] = { type: 'raster-dem', tileSize: 512, encoding: 'terrarium', ...common };
        }
        const layers = style.layers.flatMap((layer): LayerSpecification[] => {
          if (!('source' in layer) || typeof layer.source !== 'string') return [layer];
          if (!sources[layer.source]) return [];
          return [style.sources[layer.source].type === 'geojson' ? { ...layer, 'source-layer': layer.source } as LayerSpecification : layer];
        });
        return structuredClone({ ...style, projection: { type: crs.name }, sources, layers });
      },
    };
  }

  /**
   * Tile z/x/y of the grid `grid` (encoded JSON) of the CRS `projjson` (encoded): its box, its height over its width,
   * and the grid's CRS units per CSS pixel of a camera at zoom 0. Throws for a grid the core does not read or a tile
   * not of it.
   */
  private tileMatrix(projjson: Uint8Array, grid: Uint8Array, z: number, x: number, y: number) {
    this.assertUsable();
    const w = this.wasm;
    const ok = this.withBytes(projjson, (pp, pl) => this.withBytes(grid, (gp, gl) => w.tile_matrix(pp, pl, gp, gl, z, x, y)));
    if (!ok) throw new RangeError(decoder.decode(this.output()));
    const [minX, minY, maxX, maxY, aspect, unit] = new Float64Array(w.memory.buffer, w.xy_ptr(), 6);
    return { bbox: [minX, minY, maxX, maxY] as ProjectedBox['bbox'], aspect, unit };
  }

  /** `[lng, lat]` in the CRS `projjson` (encoded); NaN where the CRS has no point. */
  private forward(projjson: Uint8Array, lng: number, lat: number): number[] {
    this.assertUsable();
    const w = this.wasm;
    const handle = this.withBytes(projjson, (ptr, len) => w.projection_new(ptr, len));
    if (!handle) throw new Error(decoder.decode(this.output()));
    w.projection_forward(handle, lng, lat);
    const xy = [...new Float64Array(w.memory.buffer, w.xy_ptr(), 2)];
    w.projection_free(handle);
    return xy;
  }

  private assertUsable() {
    if (this.broken || brokenInstances.has(this.wasm)) {
      throw new Error('The renderer crashed earlier; create a new one', { cause: this.broken });
    }
  }

  /** The core arguments and `setView` of a view of the CRS `projjson` (encoded), turned around its center by `bearing`. */
  private projectedArgs(projjson: Uint8Array, view: SizedBox): [ViewArgs, (handle: number) => void] {
    const margin = marginArg(view.margin);
    const size = sizeArgs(view);
    const bearing = view.bearing ?? 0;
    if (![...view.bbox, bearing].every(Number.isFinite)) throw new RangeError('bbox and bearing must be finite');
    // The initial camera is replaced before the first `needs`.
    const tiled = Number(view.tiled ?? false);
    return [[0, 0, 0, 0, ...size, 0, tiled], (handle) => {
      const ok = this.withBytes(projjson, (ptr, len) =>
        this.wasm.renderer_set_projected_view(handle, ptr, len, ...view.bbox, bearing, ...size, margin, tiled));
      if (!ok) throw new Error(decoder.decode(this.output()));
    }];
  }

  /** `draw` of a Web Mercator view, `tiled` if a tile of the grid. */
  private async drawView(view: View, tiled: boolean): Promise<RenderedImage> {
    const args = viewArgs(view, tiled);
    return this.draw(view, args, (handle) => this.wasm.renderer_set_view(handle, ...args));
  }

  /** The fetch-and-render loop of images; `setView` points a core at the view. */
  private async draw(view: View | SizedBox, args: ViewArgs, setView: (handle: number) => void): Promise<RenderedImage> {
    const w = this.wasm;
    const bytes = await this.run(args, setView, new Uint8Array(), w.renderer_render);
    const width = Math.round(view.width * (view.pixelRatio ?? 1));
    const height = Math.round(view.height * (view.pixelRatio ?? 1));
    const data = new Uint8ClampedArray(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const encode = (format: (ptr: number, len: number, width: number, height: number) => number) => () => {
      if (!this.withBytes(bytes, (ptr, len) => format(ptr, len, width, height))) {
        throw new Error(decoder.decode(this.output()));
      }
      return this.output();
    };
    return {
      width, height, data, toPng: encode(w.encode_png), toWebp: encode(w.encode_webp),
      toJpeg: (quality) => {
        if (!Number.isFinite(quality)) throw new RangeError('quality must be finite');
        const q = Math.min(100, Math.max(1, Math.round(quality)));
        return encode((ptr, len, width, height) => w.encode_jpeg(ptr, len, width, height, q))();
      },
    };
  }

  /**
   * The fetch loop of the view `setView` points a core at, for the export source `source` (empty: none), then
   * `finish(handle, oldest)`'s output.
   */
  private async run(
    args: ViewArgs,
    setView: (handle: number) => void,
    source: Uint8Array,
    finish: (handle: number, oldest: number) => number,
  ): Promise<Uint8Array<ArrayBuffer>> {
    try {
      return await this.runOnce(args, setView, source, finish);
    } catch (error) {
      if (error instanceof WebAssembly.RuntimeError) {
        this.broken = error;
        discardInstance(this.module, this.instance, this.wasm);
      }
      throw error;
    }
  }

  private async runOnce(
    args: ViewArgs,
    setView: (handle: number) => void,
    source: Uint8Array,
    finish: (handle: number, oldest: number) => number,
  ): Promise<Uint8Array<ArrayBuffer>> {
    const w = this.wasm;
    const core = this.acquire(args);
    const ticket = ++this.lastTicket;
    this.tickets.add(ticket);
    try {
      // Other renders may move the camera while this one awaits resources.
      for (let round = 0; ; round++) {
        this.assertUsable();
        setView(core.handle);
        if (!this.withBytes(source, (ptr, len) => w.renderer_set_export_source(core.handle, ptr, len))) {
          throw new Error(decoder.decode(this.output()));
        }
        w.renderer_set_ticket(core.handle, ticket);
        const count = w.renderer_needs(core.handle);
        if (count === 0) break;
        if (round >= 32) throw new Error('Resource requests did not settle');
        const urls = decoder.decode(this.output()).split('\n');
        await Promise.all(urls.map((url) => this.fetch(core, url, ticket)));
      }
      // Tickets increase, so the first in the set is the oldest in progress.
      const oldest = this.tickets.values().next().value!;
      if (!finish(core.handle, oldest)) throw new Error(decoder.decode(this.output()));
      // Own the bytes before another render can overwrite or grow WASM memory.
      return this.output();
    } catch (error) {
      // Mark the instance before release tries to trim tiles or free the core.
      if (error instanceof WebAssembly.RuntimeError) brokenInstances.add(w);
      throw error;
    } finally {
      this.tickets.delete(ticket);
      if (!brokenInstances.has(w)) this.release(core);
    }
  }

  // Share the download, but deliver it once per core with that core's newest ticket.
  // Overlapping renders have separate cores only across a TTL or `OVERLAP_RENDERS` boundary.
  private fetch(core: Core, url: string, ticket: number): Promise<void> {
    const shared = core.pending.get(url);
    if (shared) {
      shared.waiters.set(core, Math.max(shared.waiters.get(core) ?? 0, ticket));
      return shared.request;
    }
    const w = this.wasm;
    const waiters = new Map([[core, ticket]]);
    const entry = { waiters, request: Promise.resolve() };
    entry.request = this.loadResource(url).then((bytes) => {
      if (brokenInstances.has(w)) return;
      withBytes(w, encoder.encode(url), (urlPtr, urlLen) =>
        withBytes(w, bytes ?? new Uint8Array(), (dataPtr, dataLen) => {
          for (const [target, latest] of waiters) {
            // A sibling request may have failed and released this core.
            if (target.active === 0 && target.retired) continue;
            w.renderer_set_ticket(target.handle, latest);
            w.renderer_provide(target.handle, urlPtr, urlLen, dataPtr, dataLen, bytes === null ? 0 : 1);
          }
        }));
    }).finally(() => {
      if (core.pending.get(url) === entry) core.pending.delete(url);
    });
    core.pending.set(url, entry);
    return entry.request;
  }

  /**
   * The current WASM renderer, replaced once older than the cache TTL. With a TTL of 0, renders
   * that overlap share one (up to `OVERLAP_RENDERS`), freed when the last of them ends.
   */
  private acquire(args: ViewArgs): Core {
    this.assertUsable();
    const now = performance.now();
    const zero = this.ttlMs === 0;
    if (this.core && (zero ? this.core.uses >= OVERLAP_RENDERS : now - this.core.createdAt >= this.ttlMs)) {
      this.core.retired = true;
      if (this.core.active === 0) this.wasm.renderer_free(this.core.handle);
      this.core = undefined;
    }
    let core = this.core;
    if (!core) {
      const handle = typeof this.style === 'string'
        ? this.wasm.renderer_from_style(cachedStyle(this.wasm, this.style), ...args)
        : this.withBytes(this.style, (ptr, len) => this.wasm.renderer_new(ptr, len, ...args));
      if (!handle) throw new Error(decoder.decode(this.output()));
      // A core that is not reused drops buckets as soon as they are drawn.
      if (this.ttlMs === 0) this.wasm.renderer_set_keep_buckets(handle, 0);
      // Expiring a positive TTL starts a new generation of requests. Zero-TTL
      // batches may still share downloads with an earlier, active batch.
      core = { handle, createdAt: now, active: 0, retired: false, uses: 0, pending: zero ? this.pending : new Map() };
      this.core = core;
    }
    core.active++;
    core.uses++;
    return core;
  }

  private release(core: Core) {
    core.active--;
    if (core.active !== 0) return;
    if (this.ttlMs === 0 && !core.retired) {
      core.retired = true;
      if (this.core === core) this.core = undefined;
    }
    if (core.retired) this.wasm.renderer_free(core.handle);
    else if (this.tiles !== 'lru') this.wasm.renderer_trim_tiles(core.handle, this.tiles === 'parent' ? 1 : 0);
  }

  private output(): Uint8Array<ArrayBuffer> {
    return output(this.wasm);
  }

  private withBytes<T>(bytes: Uint8Array, call: (ptr: number, len: number) => T): T {
    return withBytes(this.wasm, bytes, call);
  }
}

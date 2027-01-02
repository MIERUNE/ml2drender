// C-ABI of ml2drender for Apple platforms (crates/apple/src/lib.rs): the sans-IO renderer the Swift
// package drives. A renderer is used from one thread at a time.
#pragma once
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef struct Ml2dRenderer Ml2dRenderer;
typedef struct Ml2dCompiledStyle Ml2dCompiledStyle;

// Owned bytes; free with ml2d_bytes_free. A null ptr is an error: see ml2d_last_error.
typedef struct {
  uint8_t *ptr;
  size_t len;
} Ml2dBytes;

// The last error on this thread; valid until the next error on it.
const char *ml2d_last_error(void);
void ml2d_bytes_free(Ml2dBytes bytes);

// Offline PROJJSON for one EPSG code. The code list is borrowed for the lifetime of the library.
Ml2dBytes ml2d_epsg(uint32_t code);
typedef struct {
  const uint32_t *ptr;
  size_t len;
} Ml2dEpsgCodes;
Ml2dEpsgCodes ml2d_epsg_codes(void);

// A parsed and compiled style (JSON text), immutable and safe to share across threads, or NULL on error.
Ml2dCompiledStyle *ml2d_style_compile(const uint8_t *style, size_t len);
void ml2d_style_free(Ml2dCompiledStyle *s);

// A renderer of the style (JSON text), or NULL on error. Set a view before needs.
Ml2dRenderer *ml2d_renderer_new(const uint8_t *style, size_t len);
// A renderer initialized from a compiled style (which may be freed independently of live renderers), or NULL on error.
Ml2dRenderer *ml2d_renderer_from_style(const Ml2dCompiledStyle *s);
void ml2d_renderer_free(Ml2dRenderer *r);

// Set tilt in degrees before setting a view. Returns false outside 0 through 85.
bool ml2d_renderer_set_pitch(Ml2dRenderer *r, double pitch);
// A Web Mercator camera, keeping the resources the renderer has; tiled for a tile of the grid.
void ml2d_renderer_set_view(Ml2dRenderer *r, double lng, double lat, double zoom, double bearing, uint32_t width,
                            uint32_t height, double pixel_ratio, uint32_t margin, bool tiled);
// A box of the CRS projjson (PROJJSON text) turned around its center by bearing. False on error.
bool ml2d_renderer_set_projected_view(Ml2dRenderer *r, const uint8_t *projjson, size_t projjson_len, double min_x,
                                      double min_y, double max_x, double max_y, double bearing, uint32_t width,
                                      uint32_t height, double pixel_ratio, uint32_t margin, bool tiled);
// The source ml2d_renderer_export_tile returns; empty for none. False on error.
bool ml2d_renderer_set_export_source(Ml2dRenderer *r, const uint8_t *source, size_t len);
// Global JSON object and feature-state JSON array. Zero length clears the respective state.
bool ml2d_renderer_set_state(Ml2dRenderer *r, const uint8_t *global, size_t global_len,
                             const uint8_t *features, size_t features_len);
void ml2d_renderer_set_keep_buckets(Ml2dRenderer *r, bool keep);
// Break labels into lines like GL JS instead of by UAX #14.
void ml2d_renderer_set_gl_js_line_breaks(Ml2dRenderer *r, bool enabled);
// Drop tiles and layer buckets, keeping the style, sources, sprites and glyphs; with keep_parent, each source keeps
// one vector tile sliced for the current view. Call only when no render is in progress.
void ml2d_renderer_trim_tiles(Ml2dRenderer *r, bool keep_parent);

// For overlapping renders: tiles needed or provided from now on are kept for render ticket (increasing per render;
// set it before each call of the render).
void ml2d_renderer_set_ticket(Ml2dRenderer *r, uint64_t ticket);

// The render of ticket is over: tiles only it needed may go.
void ml2d_renderer_end_ticket(Ml2dRenderer *r, uint64_t ticket);

// JSON array of source IDs and attribution HTML for the current view.
Ml2dBytes ml2d_renderer_attributions(const Ml2dRenderer *r);
// URLs still needed, newline-separated; empty when ready.
Ml2dBytes ml2d_renderer_needs(Ml2dRenderer *r);
// Bytes of a URL from needs; found = false for a missing resource (like HTTP 404).
void ml2d_renderer_provide(Ml2dRenderer *r, const uint8_t *url, size_t url_len, const uint8_t *data, size_t data_len,
                           bool found);
// Provided resources that could not be read since the last call: a JSON array of {url, kind, message}; empty for none.
Ml2dBytes ml2d_renderer_take_failures(Ml2dRenderer *r);
// RGBA8 (straight alpha), row by row, keeping the tiles of renders with tickets from oldest on (the oldest in
// progress; 0: none). Call when needs is empty.
Ml2dBytes ml2d_renderer_render(Ml2dRenderer *r, uint64_t oldest);
// The export source's tile, keeping tiles like ml2d_renderer_render. Call when needs is empty.
Ml2dBytes ml2d_renderer_export_tile(Ml2dRenderer *r, uint64_t oldest);

// Longitude in degrees, normalized Mercator y and CSS dimensions. A zero width indicates an invalid tile or box.
typedef struct {
    double lng, y, zoom;
    uint32_t width, height;
} Ml2dCamera;
Ml2dCamera ml2d_tile_camera(uint32_t z, uint32_t x, uint32_t y, uint32_t size);
Ml2dCamera ml2d_fit_lng_lat(double west, double south, double east, double north, uint32_t size);
void ml2d_fit_size(double dx, double dy, uint32_t size, uint32_t out[2]);
void ml2d_camera_bbox(double x, double y, double zoom, double unit, uint32_t width, uint32_t height, double out[4]);

// Tile z/x/y of the grid (JSON text) of the CRS projjson into out[6]: min x, min y, max x, max y, height over
// width, CRS units per CSS pixel at zoom 0. False on error.
bool ml2d_tile_matrix(const uint8_t *projjson, size_t projjson_len, const uint8_t *grid, size_t grid_len, uint32_t z,
                      uint32_t x, uint32_t y, double *out);
// (lng, lat) in degrees in the CRS projjson into out[2]; NaN where the CRS has no point. False for an unsupported CRS.
bool ml2d_project(const uint8_t *projjson, size_t len, double lng, double lat, double *out);

// CRS coordinates to longitude and latitude in degrees. NaN where the inverse has no point.
bool ml2d_unproject(const uint8_t *projjson, size_t len, double x, double y, double *out);

Ml2dBytes ml2d_encode_png(const uint8_t *rgba, size_t len, uint32_t width, uint32_t height);
Ml2dBytes ml2d_encode_webp(const uint8_t *rgba, size_t len, uint32_t width, uint32_t height);
// Lossy color at quality 0-100 with lossless alpha.
Ml2dBytes ml2d_encode_webp_lossy(const uint8_t *rgba, size_t len, uint32_t width, uint32_t height, uint8_t quality);
// quality 1-100; flattened over black.
Ml2dBytes ml2d_encode_jpeg(const uint8_t *rgba, size_t len, uint32_t width, uint32_t height, uint8_t quality);

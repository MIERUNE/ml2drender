# Tokyo in a terminal

Run from the repository root in a terminal with Japanese and emoji fonts. The style embeds all its data. The lines and locations form an illustrative sketch of central Tokyo and are unsuitable for navigation.

```sh
cargo run --release --locked -p ml2drender-cli -- term examples/terminal/tokyo.json
```

Drag to pan and use the wheel to zoom. Press `b` to cycle through Braille, ASCII and smooth geometry, `l` to toggle labels, `m` to toggle monochrome and `q` to quit. A MapLibre expression maps the feature’s `kind` to 🚅 for Shinkansen stations, 🚉 for other railway stations, 🚇 for subway stations and 🌳 for parks. The terminal controls emoji appearance. ASCII mode preserves Unicode labels.

Edit the transport layers in [tokyo.json](tokyo.json) to change the palette. Each layer selects a GeoJSON `route` value and sets its own `line-color` and `line-width`.

| Layer | Route | Color | Width (px) |
| --- | --- | --- | ---: |
| roads | road | Warm sepia `#c9893e` | 1 |
| subways | subway | Violet `#e05afa` | 1.5 |
| expressways | motorway | Bright green `#38dc5c` | 3 |
| railways | rail | Cyan `#43d9ff` | 2 |

The example uses illustrative POIs. The `amenities` layer reads `subclass` first, then falls back to `class` for 🏣 post offices, 👮 police boxes, 🏨 hotels, 🏪 convenience stores, ☕ cafés, 🏦 banks, 🏥 hospitals, 🏫 schools, 📚 libraries, 🚏 bus stops, 🅿️ parking and 🍴 restaurants. Zoom 11 shows icons alone. Zoom 12 adds names. Station labels take priority when space is tight.

For a single frame, run the built binary with a fixed viewport.

```sh
target/release/ml2drender term examples/terminal/tokyo.json --once --size 120x42 --color 256
```

The default `--color auto` checks `NO_COLOR`, `COLORTERM` and `TERM`. Override it with `truecolor`, `256`, `16` or `mono`. For indexed palettes, try `--dither ordered` to approximate intermediate shades on blank background cells. It can substantially increase output traffic. Dithering defaults to off.

In vector Braille mode, TrueColor and 256-color terminals use the upper half block (`▀`) to smooth filled areas such as coastlines. Each half samples neighboring dots. Lines and markers keep their Braille detail. The 16-color and monochrome modes retain dot masks for boundaries.

All palettes default to `braille`. The optional `--mode smooth` samples a 4×8 grid per cell and diffuses coverage errors within each Braille character. Both modes use only Braille dots for strokes. It blends the foreground toward the background on partially covered strokes. Actual glyph shapes depend on the terminal font. Labels are placed afterwards.

Smooth mode uses four times as many samples for the vector surface and stroke buffers and can emit more color changes. Use `--mode braille` for lower output traffic. Hybrid and RGBA backends use ordinary Braille when smooth mode is selected. The separate `--dither ordered` option affects indexed background colors.

Labels are wrapped and placed in whole cells, following the style's anchors, offsets and collision rules. One em corresponds to one terminal row. Text along lines is drawn horizontally. Font metrics and emoji widths vary between terminals.

## Live vector tiles

[omt.json](omt.json) starts at Tokyo Station and loads vector tiles from OpenFreeMap, terrain tiles from [© Mapterhorn](https://mapterhorn.com/attribution) and ocean depth polygons from [VersaTiles](https://docs.versatiles.org/basics/tilesets.html#bathymetry) with `curl`. Panning and zooming can request tiles from these providers. Press `R` after a failed download to retry resources still needed by the current view. HTTP 404 and 204 responses remain cached as missing. In `--once` mode a download error stops the command. Use the embedded sketch above for offline use.

```sh
target/release/ml2drender term examples/terminal/omt.json
```

To change providers, set `sources.omt.url` to an OpenMapTiles-compatible TileJSON endpoint, or replace `url` with a `tiles` array of XYZ vector tile templates. Update the attribution too. The style uses the [OpenMapTiles schema](https://openmaptiles.org/docs/schema/) layers `boundary`, `building`, `landuse`, `transportation`, `water`, `park`, `place`, `poi`, `landcover`, `mountain_peak` and `aerodrome_label`. Station names may repeat when the data contains separate station features. The style does not infer Shinkansen service from station names.

[OpenFreeMap](https://openfreemap.org/) © [OpenMapTiles](https://openmaptiles.org/) · Data from [OpenStreetMap](https://www.openstreetmap.org/copyright). Retain these credits when sharing output. The terminal view does not display source attribution automatically.

Land use and land cover provide background colors. Forests, grassland, farmland, wetlands, sand, rock and ice remain visible inside park boundaries. Building footprints appear at z14 and outlines at z17. Roads and railways draw above these surfaces. Motorways appear bright green below z5, sepia from z5 up to z6, and bright green again at z6 and above. The terminal omits a whole label if a later opaque background or solid fill covers the center of any of its cells. Holes and rectangular clips leave room for labels. Translucent fills do not tint the text.

### Globe view

```sh
target/release/ml2drender term examples/terminal/omt.json --globe
```

`--globe` starts at zoom 0 unless you pass `--zoom`. Use `--center 10,49` to center Europe. Press `g` to switch between Globe and Mercator while keeping the center, zoom, bearing and label visibility. Zoom out to see the curvature. The status bar shows `globe (flat)` when a globe style transitions to Mercator at high zoom. Pressing `g` there also changes the projection you will see after zooming out.

Both projections prefer Vector. A single hillshade layer above backgrounds and fills can supply the shaded base. When a layer actually draws raster imagery, color relief, heatmaps, other hillshade arrangements, patterns, line gradients, dashes or an offscreen group, the CLI uses Hybrid for that frame. Layers with no loaded tiles, matching features or opacity do not trigger it. This also applies to `--backend vector`. The status bar and `--stats` show the effective backend. Hybrid uses the CPU image without its symbol text for the entire base and adds readable terminal labels. Choose `--backend rgba` for the CPU image alone. The CLI leaves the style file untouched.

### Boundaries and place names

Land borders draw below transport lines. Pink marks national borders (level 2), lavender marks regional boundaries (levels 3–4) from z5, and muted violet marks local boundaries (levels 6–8) from z9. Maritime boundaries are hidden and disputed national borders are dimmed. Administrative levels vary by country and the provider may omit boundaries at lower zooms.

Country names take priority through z6. State and prefecture names appear at z5–9, cities, towns and villages at z5–14, and ward or neighborhood labels at z10–14. The style prefers Japanese names and falls back to local names. Label placement depends on available space and the place classes in the tiles.

### Try these views

| Landmark | Extra CLI arguments |
| --- | --- |
| European borders and country names | `--center 10,49 --zoom 3` |
| Prefectures in central Japan | `--center 138,36 --zoom 6` |
| Tokyo wards | `--center 139.73,35.68 --zoom 11` |
| Towns and villages near Lake Kawaguchi | `--center 138.7,35.5 --zoom 10` |
| Forests around Mount Takao | `--center 139.243,35.625 --zoom 12` |
| ⛰️ Mount Fuji and nearby summits | `--center 138.7274,35.3606 --zoom 11` |
| ✈️ Tokyo International Airport | `--center 139.78,35.55 --zoom 11` |
| ⛳ Golf courses in Saitama | `--center 139.393,35.9 --zoom 12` |

Airports use short codes at low zooms. Summit elevations are in meters when available. Summits use ⛰️ by default. Only providers that explicitly supply `volcano:status=active` on a `volcano` feature get 🌋. Golf flags mark the interior of each mapped polygon, so a course split across tiles can have several flags.

The POI layer adds attractions and outdoor facilities at z11, public services and shops at z13, and food, transport and everyday services at z15. Names appear at z16. Coverage depends on the provider's subclass tags and the space available for labels.

## Ocean depth

Explore the Japan Trench off the Pacific coast of Japan.

```sh
target/release/ml2drender term examples/terminal/omt.json --globe --center 141,36 --zoom 5 --color truecolor
```

The `ocean-depth` layer shades depth bands from teal to deep navy using `min_depth` in metres below sea level. Water shallower than 25 m keeps the base water color. Depth bands fade out between z10 and z12. Coastlines may differ between datasets. Use this view for illustration only.

Bathymetry derived by [OpenDEM](https://opendem.info/) from the [GEBCO 2021 Grid](https://www.gebco.net/data_and_products/historical_data_sets/#gebco_2021) and [Natural Earth](https://www.naturalearthdata.com/), distributed by [VersaTiles](https://versatiles.org/sources/).

## Terrain shading

`omt.json` shades the land by default, below water, buildings, roads and labels. Try it around Mount Fuji. Add `--globe` for the globe view.

```sh
target/release/ml2drender term examples/terminal/omt.json --center 138.727,35.36 --zoom 9 --color truecolor
```

The style fetches 512 px Terrarium WebP elevation tiles from [© Mapterhorn](https://mapterhorn.com/attribution) up to z12. For other styles, `--hillshade` inserts Mapterhorn shading before the first line, circle or symbol only if the style has no hillshade layer. Roads and borders keep their Braille dots, and labels stay selectable as text. TrueColor shows the most detail but sends more data to the terminal.

## Missing labels

Ask why a label does or does not show on a map with glyphs:

```sh
target/release/ml2drender explain https://tiles.openfreemap.org/styles/liberty "Yokohama" --center 139.7,35.6 --zoom 9
```

The answer lists each symbol layer that could draw a feature with this label or name. It says whether the label shows, which label or icon is in its way, or whether the filter, the zoom range or a missing glyph keeps it out. Set the image size with `--size 1024x768` (default: 512x512).

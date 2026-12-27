# Area configuration

Each map is defined by one file: `areas/<slug>.json`. No per-area code is needed. Four complete examples live in `areas/`:

- `white_sands.json` — desert, very low relief, 5 m contours
- `kilauea.json` — volcanic caldera, 20 m contours, many layers
- `stone_mountain.json` — granite dome, 10 m contours, pruned dense layers
- `monte_capanne.json` — Copernicus DEM, coastal sea clamp, 20 m contours

## Minimal shape

```json
{
  "name": "Example Landnav",
  "layout": "Example Landnav",
  "project": "example_landnav.rgis",
  "brand": { "mode": "public" },
  "crs": "EPSG:32613",
  "zone": 13,
  "center": { "e": 384500, "n": 3628500, "lon": -106.233431168, "lat": 32.788376063 },
  "corner_labels": ["32°50′31.0″ N  106°17′15.3″ W", "32°50′34.8″ N  106°10′50.7″ W", "32°44′01.4″ N  106°17′09.7″ W", "32°44′05.2″ N  106°10′45.6″ W"],
  "mgrs_square": "13S CS",
  "title": "EXAMPLE, NEW MEXICO",
  "subtitle": "DETAIL SHEET  •  1:50,000  •  5 m CONTOURS",
  "layers": [
    ["Relief", "dem_wgs84.tif"],
    ["Intermediate Contours", "contours5.gpkg"],
    ["Index Contours", "contours25.gpkg"]
  ],
  "relief": { "shadow": 0.18, "ambient": 0.5 },
  "label_profile": "cartographic",
  "labels": { "Index Contours": {} },
  "contour_note": "CONTOUR INTERVAL 5 METERS",
  "utm_note": "WGS 84 / UTM 13N / 1 km GRID",
  "vertical_note": "VERTICAL: NAVD88 / 3DEP 10 m DEM",
  "declination": {
    "asset": "declination_example.png",
    "gm_text": "G-M ANGLE 8.1° E  •  MAGNETIC NORTH 7.5° E OF TRUE",
    "decl": 7.46,
    "conv": -0.665671,
    "gm": 8.1,
    "year": 2026,
    "epoch": 2026.0
  },
  "credit": "ILLUSTRATIVE MAP — NOT FOR NAVIGATION  •  Terrain: {terrain}  •  Features: OpenStreetMap",
  "prep": {
    "bbox": [-106.304, 32.72, -106.163, 32.857],
    "dem": { "kind": "auto" },
    "units": "meters",
    "interval": 5,
    "index_levels": [1200, 1225],
    "osm": "core_api",
    "split_queries": true,
    "military_extra": []
  }
}
```

See `src/config.rs` for validation rules and defaults.

## Core fields

| Field | Meaning |
|---|---|
| `name`, `layout`, `project` | Display name, RustGIS layout name, and output `.rgis` filename. |
| `sheet_profile` | `"detail"` (default; 240 × 320 mm page, 200 × 240 mm frame = 10 × 12 km at 1:50,000) or `"full"` (480 × 640 mm page, 440 × 560 mm frame = 22 × 28 km at 1:50,000). A full-profile config needs a matching larger `prep.bbox` and recomputed corners. |
| `crs`, `zone` | UTM CRS (`EPSG:326xx` north / `EPSG:327xx` south) and numeric zone 1–60. Validation checks hemisphere, standard UTM zone for `center.lon` (including Norway/Svalbard rules), and that `center.e/n` matches `center.lon/lat` within 1 m. |
| `center` | `{e, n, lon, lat}` UTM and geographic coordinates of the frame centre. Use a whole-kilometre E/N plus **+500 m east and +500 m north**. |
| `corner_labels` | Four DMS strings for NW, NE, SW, SE corners at `E ± 5000 m`, `N ± 6000 m` for detail (full profile uses its own frame). Validation rejects strings more than 0.3″ from the projected frame corners. |
| `mgrs_square` | MGRS zone/band + 100 km square letters, e.g. `13S CS`. Validated against the center coordinate; the grid-reference box shows the center's actual 100 m MGRS reference. |
| `title`, `subtitle` | Map collar heading and subtitle. |
| `layers` | Ordered `[display name, filename]` pairs from bottom to top. First layer must be `Relief` (`dem_wgs84.tif`). Every layer must have data or be removed. |
| `relief` | `shadow` and `ambient` for the Eisenlohr/shaded-relief symbology; transparency stays 100 (no hillshade on standard sheets). |
| `style`, `style_order` | Optional per-layer overrides of the standard layer styles. |
| `label_profile` | Shared label defaults: `"classic"` (default; byte-compatible legacy stream) or `"cartographic"` (richer profile used by the four example configs; see below). Shared values live in `src/label_profiles.json`. |
| `labels` | Ordered mapping of layer name to label settings (`Index Contours`, `Streams`, `Water`, `Trails`, `Main Roads`, `Local Roads`, `Places`, `Peaks`, `Ancient Sites`, etc.). Only listed layers are labelled. Per-layer overrides accept style keys (`size`, `color`, `bold`, `italic`, `halo`, `haloColor`, `haloWidth`, `font`, `spacing`, `stretch`, `background`, `wrapChar`, `wrapLength`, `lineAlign`) and placement keys (`placement`, `repeat`, `lineOffset`, `offset`, `overrun`, `otherPositions`, `stack`, `minSize`, `fit`, `abbreviations`, `weight`, `obstacleWeight`, `clearance`, `removeDuplicates`, `callout`, `guide`). |
| `label_classes` | Optional per-layer label classes: `{"<layer>": [{"name": "...", "where": "SQL where clause", ...style/placement overrides}]}`. Each layer must appear in `labels`; when classes are present the default class is hidden. Example target: `Main Roads` split into `Route shields` for `ref` and `Road names` for `name`. |
| `legend`, `grid_box`, `page_color`, `title_size`, `title_color`, `title_x`, `title_w` | Optional collar/page overrides (`grid_box` overrides `{x, y, w, h}` of the grid-reference box). |
| `inset` | Optional inset map frame (`{x, y, w, h, scale, lon, lat, title}`). |
| `contour_note`, `utm_note`, `vertical_note` | Collar strings emitted on the sheet. `vertical_note` supports `{vertical_datum}`, `{terrain}`, `{terrain_upper}`, and `{dem_resolution}`; a literal note is validated against the packaged DEM source (including fallbacks) and must name the correct vertical datum and source. |
| `brand` | `{"mode": "public" \| "client" \| "none", "text": "..."}`. Mode selects the standard imprint; `text` overrides it (≤120 chars); `none` is white-label. |
| `declination` | `{asset, gm_text, decl, conv, gm, year, epoch}`. `epoch` is the decimal WMM year (defaults to `year`), `decl` is WMM2025 magnetic declination (east positive), `conv` is CRS grid convergence (east positive), and `gm = decl - conv`. Values are validated against WMM2025 + terrio-crs to 0.005°/0.001° and `gm_text` must show the computed one-decimal values. |
| `credit` | Collar credit line. Use `"Terrain: {terrain}"` so the build fills the source actually packaged (`USGS 3DEP`, `Copernicus GLO-30`, `SRTM 30 m`). |
| `basemap` | Optional RustGIS basemap params; `{"name": "blank"}` on coastal sheets to avoid a generalized world coastline. |
| `extends` | Optional slug of another config in `areas/` to inherit from via deep merge (cycles are rejected). |
| `data_area` | Optional existing `data/<slug>/` area to reuse inputs from; slug must match `^[a-z0-9][a-z0-9_-]*$`. |
| `prototype` | `true` skips the area in audits/fixture checks. |
| `scale` | Optional layout scale; default `50000`. |

## Framing and declination

The pipeline now computes and validates these values locally; use the coordinates as the source of truth:

- `center.lon/lat` and the project CRS determine the UTM zone, the MGRS square, the grid-reference example, and grid convergence (via `terrio-crs`).
- `declination.epoch` (decimal year; defaults to `declination.year`) selects the WMM2025 evaluation date (`world_magnetic_model`), offline.
- `landnav declination --area <slug>` derives `decl`, `conv` and `gm` from those values and renders SVG/PNG into `assets/declination/`; config validation fails if stored values or `gm_text` disagree.

To cross-check against the NOAA/BGS service:

```bash
curl -s 'https://geomag.bgs.ac.uk/web_service/GMModels/wmm/2025?latitude=32.788376063&longitude=-106.233431168&format=json&year=2026.0'
```

Set `epoch: 2026.0` explicitly when the sheet is intended to represent the WMM 2026.0 epoch (or another decimal year such as `2026.5`); `year` is only the printed year label.

## Preparation (`prep`)

`prep` creates `data/<area>/`:

- `dem_wgs84.tif` — the packaged DEM window (NAD83 3DEP is warped to WGS 84; Copernicus/SRTM are WGS 84)
- `dem_source.json` — source record for `auto`, `copernicus`, and URL-less `srtm` kinds
- `contours*.gpkg` — intermediate and index contours (filenames taken from the `layers` entries)
- `os_*.json` — raw OSM cache; `*.geojson` — vector layers consumed by `build`
- `census_housing.geojson` — optional themed housing layer when `prep.census_grid` is true

Fields:

| Field | Meaning |
|---|---|
| `prep.bbox` | `[west, south, east, north]` in degrees; cover the frame with a small margin. |
| `prep.dem` | DEM source config (see below). |
| `prep.units` | `"meters"` or `"feet"`; feet scales the contour source before contouring. |
| `prep.interval` | Intermediate contour interval in `prep.units`. |
| `prep.index_levels` | Optional explicit elevations (in `prep.units`) for heavier index contours. When omitted, levels are generated at `prep.index_interval` (default `5 × prep.interval`) across the DEM range. |
| `prep.index_interval` | Optional spacing for auto-generated index levels (in `prep.units`); default `5 × prep.interval`. Ignored when `prep.index_levels` is present. |
| `prep.osm` | `"core_api"` (recommended; tiled OSM API with retry/cache), `"overpass"`, or `"overpass+core_api"` fallback. |
| `prep.split_queries` | Whether to split grouped Overpass tag queries. |
| `prep.railway` | Include `railway` in line queries (default true). |
| `prep.veg_tags` | Optional override of vegetation tag list (default `landuse=forest`, `natural=wood`, `landuse=grass`, `landuse=meadow`, `leisure=park`). |
| `prep.sites` | Fetch `historic=archaeological_site` and `natural=cave_entrance` features. |
| `prep.military_extra` | Extra tag-value substrings to filter like military features. |
| `prep.census_grid` | Optional `true`/`false` flag (default false). Prepares the U.S. Census Bureau 2026 Statistical Grid housing layer; requires a `["Census Housing", "census_housing.geojson"]` entry in `layers`. |

### DEM sources

| `prep.dem.kind` | Source | Heights |
|---|---|---|
| `usgs_single` / `usgs_tiles` | USGS 3DEP 1/3 arc-second (`url` / `tiles`), NAD83 → WGS 84 | NAVD88 |
| `srtm` + `url` | one SRTM `.hgt.gz` | EGM96 |
| `srtm` (no `url`) | SRTM 1" tiles from AWS skadi derived from bbox | EGM96 |
| `copernicus` | Copernicus GLO-30 COGs (optional SRTM fallback) | EGM2008 |
| `auto` or omitted | USGS 3DEP `current` tiles if bbox centre is in US, else Copernicus, then SRTM | per source |

`prep.dem.resampling` optionally overrides the horizontal NAD83 → WGS 84 warp kernel (any terrio resampling name: `nearest`, `bilinear`, `cubic`, `cubicspline`, `lanczos`, ...); the default is `bilinear` so the 3DEP DEM and derived contours are not quantised onto the shifted grid. `fallback: false` makes the first source mandatory. `sea: "clamp"` sets values below 0 m and nodata to 0 m (default for Copernicus and SRTM-faced fallbacks; default keep for 3DEP and explicit legacy kinds). Use `sea: "keep"` for genuinely below-sea-level land. SRTM and Copernicus are surface models (canopy/roofs, not bare earth); state that in `vertical_note` and post copy where relevant. `vertical_note` is validated against the actually packaged source (`dem_source.json`), so a fallback cannot leave a stale 3DEP/NAVD88 note on a Copernicus sheet.

### Optional thematic layers

Thematic layers are opt-in and coexist with the standard land-nav stack. The first is the **U.S. Census Bureau 2026 Statistical Grid** (1 km × 1 km equal-area Albers cells; housing-unit and group-quarters address counts, not population):

```json
"layers": [
  ["Relief", "dem_wgs84.tif"],
  ["Vegetation", "forest.geojson"],
  ["Water", "water.geojson"],
  ["Census Housing", "census_housing.geojson"],
  ["Intermediate Contours", "contours10.gpkg"],
  ...
],
"prep": {
  "bbox": [-84.214, 33.74, -84.071, 33.875],
  "census_grid": true,
  ...
}
```

Place the layer after `Water` and before contours/roads/labels so line work draws over the 75%-transparent fill; placing it last covers the land-nav detail. Run `landnav census-grid <slug>` to generate just this layer, or let `landnav prep <slug>` include it when the flag is true. The regional GeoPackage zip, extracted `.gpkg`, and ACLF text file are cached under `data/_cache/census_grid/` (override with `LANDNAV_CENSUS_CACHE` or `--cache-dir`). Prep picks `AK`, `AS`, `CONUS`, `GUCNMI`, `HIMOI` or `PRUSVI` from `prep.bbox`, applies the GeoPackage spatial-index filter to the bbox before joining/reprojecting, filters cells to the exact map frame, skips the trailing ACLF `TOTAL` summary row, and writes a WGS 84 GeoJSON with fields `GRID_ID`, `TOTAL_HOUSING`, `TOTAL_GROUP_QUARTERS`, `HU_CLASS`, `AREALAND`, `AREAWATER`, `STATEUSPS_LIST`, `STATEFP_LIST`, `CENTLAT`, `CENTLON`.

Default style for the `Census Housing` layer is a graduated fill on `TOTAL_HOUSING` with manual breaks `0, 10, 50, 150` (`HU_CLASS`: `0`, `1-10`, `11-50`, `51-150`, `151+`), `Ember` ramp, transparency 75, and 0.08 pt brown outline. Override `style["Census Housing"]` or `legend` as needed; a five-class legend plus other layers can crowd the default 88 × 40 mm legend. Census grid data is public domain (U.S. Census Bureau); cells are not clipped to the coast or borders, and housing-unit address counts are not population counts. Cite the source in the sheet credit or post and keep the illustrative / not-for-navigation disclaimer.

## Layers and OSM derivations

`prep` derives GeoJSON filenames by convention:

- `roads_major.geojson`, `roads_local.geojson`, `trails.geojson`, `streams.geojson`, `railway.geojson`
- `forest.geojson` (from `veg`), `water.geojson`, `buildings.geojson`, `places.geojson`, `peaks.geojson`, `sites.geojson`

Configured `layers` entries are emitted with these filenames; remove layers with zero features from `layers`, `labels`, and `legend` overrides rather than drawing empty layers. `military=*` features and `prep.military_extra` matches are filtered when deriving vectors.

## Label profiles and route shields

Shared label defaults live in `src/label_profiles.json` so the `"classic"` and
`"cartographic"` profiles stay in one table. `"classic"` remains the default for
backward-compatible command streams; the four example configs use
`"label_profile": "cartographic"`.

The cartographic profile enables:

- blue italic hydrography (`Streams`, `Water`), curved/parallel line labels,
  and paper-coloured halos sized per layer (`0.7–1.3 pt`) instead of one
  universal halo;
- collision priorities (`weight`), feature-geometry blocking (`obstacleWeight`),
  label clearance, duplicate suppression (`removeDuplicates`), multi-position
  placement (`otherPositions`), polygon stacking (`stack`) and minimum size;
- label classes (`label_classes`) for mixed layers: `Main Roads` renders a
  compact paper-filled rounded route marker containing `ref` in `Route shields`
  and the red curved road name in `Road names`; `Water` polygons can use a
  `Water bodies` class so rivers/sloughs are labelled only by the line layer.

Distances in `labels.placement` (`repeat`, `overrun`, `clearance`,
`removeDuplicates`) are in **map points**, not ground metres. At 1:50,000,
1 pt = 0.3528 mm ≈ 17.6 m on the ground; the 10 × 12 km frame is about
567 × 680 pt. Keep line-label repeats around 240–360 pt (4–6 km) and duplicate
suppression around 200–320 pt (3.5–5.6 km) so long rivers and highways are
labelled a few times, not every kilometre. Use `ref`/`name` SQL in `where` only
on layers whose prepared fields contain those attributes; if a layer has no
`ref` field, omit the shield class.

## Full-sheet profile

Set `"sheet_profile": "full"` for a 480 × 640 mm press sheet (22 × 28 km at 1:50,000) and set `prep.bbox` accordingly. The full profile adds the interior two-digit 1 km grid ladder; detail crops omit it. Recompute `corner_labels` from the full frame's corners.

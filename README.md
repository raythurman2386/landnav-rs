# landnav-rs

![LANDNAV MAPS — Army-style land navigation sheets built from public data](assets/brand/landnav-banner.png)

A config-driven **Rust** pipeline for building topographic land-navigation map sheets from public geospatial data.

It combines USGS 3DEP / Copernicus GLO-30 / SRTM terrain, OpenStreetMap vectors, contour generation, a 1 km MGRS grid, a collared map layout, and a prong declination diagram. One JSON file per area describes the sheet; the pipeline prepares the data, emits the cartography command stream, builds a portable project, and audits the result.

This is a standalone reference implementation of the map-generation core. Publishing, storefront, and video/social workflows are intentionally not included.

| White Sands, NM | Kīlauea, HI |
|---|---|
| ![White Sands National Park sheet](docs/images/white-sands.jpg) | ![Kilauea Volcano sheet](docs/images/kilauea.jpg) |
| **Stone Mountain, GA** | **Monte Capanne, Elba, Italy** |
| ![Stone Mountain sheet](docs/images/stone-mountain.jpg) | ![Monte Capanne sheet](docs/images/monte-capanne.jpg) |

*All sample sheets are illustrative, not official maps, and not for navigation.*

## What it is (and is not)

**Rust-native, not a from-scratch renderer.** The pipeline logic, DEM/OSM preparation, raster/vector operations, config validation, command generation, and audits are Rust. Raster and vector work uses [`terrio`](https://crates.io/crates/terrio), so **GDAL, PROJ, and Python are not required for this crate**.

Two pieces remain external tools:

- **RustGIS CLI** (`rustgis-cli`) creates/loads the map project and renders layout exports.
- **ImageMagick 7** (`magick`) converts the generated declination-diagram SVG to PNG.

If you do not have `rustgis-cli` on your `PATH`, `prep`, `declination`, `fixture`, and `verify-pipeline --commands` still work, but `build` (creating a `.rgis` project), `verify`, and project audits/exports cannot run. See [Requirements](#requirements).

## Features

- **One config per map**: `areas/<slug>.json` defines the frame, UTM zone, MGRS square, contours, layers, labels, declination, credit, and data-prep options.
- **Automatic DEM selection**: USGS 3DEP inside the US, Copernicus GLO-30 outside, with SRTM fallback; explicit legacy `usgs_single`, `usgs_tiles`, and `srtm` URL kinds are supported too.
- **OSM vector prep**: tiled OSM core API fetching with retry/caching (`prep.osm: "core_api"`), or cached Overpass responses; filters `military=*` features and derives roads, trails, streams, water, vegetation, buildings, places, peaks, and sites as GeoJSON.
- **Contours in Rust**: strip-wise terrio contour extraction into GeoPackages at configurable intervals; index levels are explicit or auto-generated across the DEM range; optional feet conversion.
- **Cartographic standards**: 1:50,000 detail (10 × 12 km) or 480 × 640 mm full-sheet profile, measured 1 km grid, corner DMS labels, graticule ticks, legend, scale bar, grid-reference box, spot elevations, and prong declination diagram.
- **Cartographic labels**: shared `"classic"`/`"cartographic"` profiles (`src/label_profiles.json`), per-layer halos, curved/parallel line placement, collision priorities, duplicate suppression, italic blue hydrography, and `label_classes` for route shields and road names. All four sample configs use `"label_profile": "cartographic"` with route-shield classes.
- **Deterministic builds**: emits the RustGIS command stream from shared standards plus area config; golden command fixtures catch regressions.
- **Audit tooling**: validates saved projects against the cartographic checklist; `materialize` exports a committed project back to offline prep fixtures.
- **ArcGIS helper**: fetch an ArcGIS FeatureServer/MapServer layer to GeoJSON for a bounding box.
- **Optional thematic layers**: `prep.census_grid` (or `landnav census-grid <slug>`) adds the U.S. Census Bureau 2026 Statistical Grid housing layer (`census_housing.geojson`) with housing-unit and group-quarters address counts. It downloads/caches the regional GeoPackage and ACLF files, filters cells through the GeoPackage spatial index to the map frame before joining and reprojecting, and writes a WGS 84 GeoJSON with a `HU_CLASS` field. Off by default, so existing sheets and command fixtures are unchanged; place the layer beneath contours/roads in `layers` for a legible overlay.

## Requirements

- Rust toolchain with `cargo` (developed with Rust 1.100, edition 2024)
- `rustgis-cli` on `PATH`
- ImageMagick 7 (`magick`) on `PATH` (for declination PNG generation)
- Network access for `prep` (unless using pre-populated data caches):
  - USGS 3DEP: `prd-tnm.s3.amazonaws.com`
  - Copernicus GLO-30: `copernicus-dem-30m.s3.amazonaws.com`
  - SRTM/skadi: `s3.amazonaws.com/elevation-tiles-prod/skadi`
  - OSM API: `api.openstreetmap.org` (and Overpass endpoints when using Overpass)
  - U.S. Census Statistical Grid (only when `prep.census_grid` is enabled): `www2.census.gov`

No Python or GDAL installation is required.

## Build

```bash
cargo build --release
# binary: target/release/landnav
```

`terrio = "0.15.0"` is used with `terrio-crs 0.5.0`. `flatgeobuf` is still held at `=6.0.0` because flatgeobuf 6.1.0 changed a `PackedRTree::build` signature used by terrio 0.15.0. `Cargo.lock` is committed.

## Quick start

The repository ships four example configs and their committed declination artwork:

- `white_sands` — White Sands National Park, NM (USGS 3DEP, 5 m contours)
- `kilauea` — Kīlauea, Hawaiʻi (USGS 3DEP, 20 m contours)
- `stone_mountain` — Stone Mountain, GA (USGS 3DEP, 10 m contours)
- `monte_capanne` — Monte Capanne, Elba, Italy (Copernicus GLO-30, sea clamp, 20 m contours)

Check the committed command fixtures offline (projection math now runs in-process via `terrio-crs`, so `rustgis-cli` is not needed for this check):

```bash
./target/release/landnav verify-pipeline --commands
```

Prepare, build, and inspect one sheet:

```bash
# 1. Download/window the DEM, generate contours, fetch OSM and turn it into GeoJSON.
./target/release/landnav prep kilauea

# 2. Emit the RustGIS command stream and create projects/kilauea_landnav.rgis.
./target/release/landnav build kilauea

# 3. Audit the saved project.
./target/release/landnav verify kilauea

# 4. Export a layout preview (RustGIS CLI; create maps/ first).
mkdir -p maps
rustgis-cli run --project projects/kilauea_landnav.rgis \
  --cmd 'layout.export={"layout":"Kilauea Landnav","path":"maps/kilauea_full.png","dpi":300}'
```

`prep` writes downloaded/derived inputs under `data/<area>/`, `build` writes the portable project under `projects/`, and `maps/` is left for your own exports. Those generated directories are gitignored in this repo.

### Exports

`rustgis-cli` can export the layout as a raster PNG or as vector SVG/PDF, including a georeferenced PDF when desired:

```bash
# Vector SVG
rustgis-cli run --project projects/kilauea_landnav.rgis \
  --cmd 'layout.export={"layout":"Kilauea Landnav","path":"maps/kilauea_full.svg","dpi":300}'
# Vector / georeferenced PDF
rustgis-cli run --project projects/kilauea_landnav.rgis \
  --cmd 'layout.export={"layout":"Kilauea Landnav","path":"maps/kilauea_full.pdf","dpi":300,"georeference":true}'
```

`layout.export` accepts `*.png`, `*.svg`, and `*.pdf`; PDF map frames carry coordinates by default (`georeference: true`) and layers can be kept as PDF layers. The sheets remain illustrative and not for navigation.

## Commands

| Command | Purpose |
|---|---|
| `landnav prep <slug> [--data-dir DIR] [--skip-osm]` | Prepare DEM, contours, OSM caches, and derived GeoJSON for an area. |
| `landnav build <slug> [--data-dir DIR] [--project FILE] [--cmds-out FILE] [--dry-run]` | Emit RustGIS commands; build a portable `.rgis` project unless `--dry-run`. |
| `landnav declination [--area SLUG]... [--out DIR]` | Generate prong declination SVG + PNG from area configs. Default output: `assets/declination/`. |
| `landnav verify [slug ...]` | Audit saved projects in `projects/` against the cartographic checklist. |
| `landnav verify-pipeline --commands` | Diff every area's normalized RustGIS command stream against `tests/fixtures/<slug>_commands.txt`. |
| `landnav verify-pipeline --area SLUG --project FILE [--reference FILE]` | Audit a rebuilt project and structurally diff it against a reference project. |
| `landnav fixture <slug> [--out FILE]` | Regenerate a golden command fixture for an area. |
| `landnav materialize <slug> <project> <target>` | Export a saved project's embedded vectors (and DEM) to an offline input directory for rebuild verification. |
| `landnav fetch-arcgis <URL> <W> <S> <E> <N> <OUT>` | Fetch an ArcGIS FeatureServer/MapServer layer as GeoJSON for a bbox (negative coordinates accepted directly). |
| `landnav census-grid <slug> [--data-dir DIR] [--cache-dir DIR]` | Prepare the optional U.S. Census Statistical Grid housing layer (`census_housing.geojson`) for an area. |

The binary locates the repository root from `LANDNAV_REPO_ROOT` if set, otherwise by walking up from the current directory or executable path to find `areas/`, `tests/fixtures/`, and `Cargo.toml`, falling back to its build-time checkout path.

## Example data flow

```text
areas/<slug>.json
       │
       ├─ prep (terrio) ──► data/<area>/
       │                      dem_wgs84.tif + dem_source.json
       │                      contours*.gpkg
       │                      os_*.json caches → *.geojson
       │                      census_housing.geojson (optional, prep.census_grid)
       │
       ├─ declination (SVG + magick) ──► assets/declination/declination_<slug>.{svg,png}
       │
       ├─ build ──► RustGIS command stream ──► rustgis-cli ──► projects/<project>.rgis
       │                                                          (portable: vectors embedded,
       │                                                           DEM path relative, sources stripped)
       │
       └─ verify / verify-pipeline ──► checklist audit + golden command/fixture comparison
```

The project file is portable: vectors are embedded, absolute source paths are stripped, and the Relief raster path is relative to the packaged `data/<area>/dem_wgs84.tif`. `materialize` can recover an offline input directory from a committed project.

## Configuration

Each area is one JSON file. See [`docs/CONFIG.md`](docs/CONFIG.md) for the full field reference, DEM source behavior, framing rules, declination math, and layer conventions. The four files in [`areas/`](areas/) are complete working examples.

Key concepts:

- **Frame**: default detail profile is a 240 × 320 mm page with a 200 × 240 mm frame = 10 × 12 km at 1:50,000. Set `prep.bbox` to cover the frame plus preparation margin.
- **Center rule**: choose a whole-kilometre UTM centre, then offset +500 m east and +500 m north so grid lines cross the neatline instead of coinciding with it.
- **Geodetic validation**: config load checks WMM2025 declination/epoch, CRS grid convergence, MGRS square, center coordinates, and corner DMS labels (0.3″); slugs and `data_area` are restricted to safe lowercase identifiers.
- **Labels**: only layers listed in `labels` receive labels; `labels` keys must exist in `layers`, and a layer with no default label style needs a complete override. New sheets use `"label_profile": "cartographic"`; `label_classes` splits mixed layers (e.g. `Main Roads` route shields vs road names). See [`docs/CONFIG.md`](docs/CONFIG.md#label-profiles-and-route-shields).
- **Empty layers**: remove any layer whose prep output has zero features from `layers`, `labels`, and `legend` overrides.
- **Thematic layers**: `prep.census_grid: true` requires a `["Census Housing", "census_housing.geojson"]` entry in `layers`; place it below contours/roads/labels so the 75%-transparent cell fill does not cover land-nav line work. The layer carries `TOTAL_HOUSING`, `TOTAL_GROUP_QUARTERS`, `AREALAND`, `AREAWATER`, state fields and `HU_CLASS` (classes `0`, `1-10`, `11-50`, `51-150`, `151+`). See [`docs/CONFIG.md`](docs/CONFIG.md#optional-thematic-layers).
- **Terrain credit**: write `"Terrain: {terrain}"` in `credit` and the build resolves `USGS 3DEP`, `Copernicus GLO-30`, or `SRTM 30 m` from `dem_source.json`. Copernicus sheets also emit the required licence notice automatically.
- **Images and artwork**: `declination.asset` is resolved from `assets/declination/` first, then `data/<area>/`. `declination` regenerates SVG/PNG from the center, project CRS, WMM2025 declination at `declination.epoch` (defaults to `year`), and grid convergence computed via `terrio-crs`; config values and collar text are validated against those calculations.

## Verification

```bash
cargo test
cargo clippy --all-targets
cargo fmt --check
./target/release/landnav verify-pipeline --commands
```

The crate has unit tests for config/repo-root discovery, shipped-config validation (WMM2025 declination, CRS convergence, MGRS/UTM, center coordinates, corner DMS, label profiles/classes, slug safety), label profile/class command emission and classic compatibility, CLI argument parsing (including negative bboxes), DEM tile selection/resampling and sea-mode rules, tile snapping, strip-wise/auto-index contouring, projection/graticule/MGRS helpers, float formatting, JSON/repr compatibility, atomic writes, SHA-1, OSM cache validation, and Census grid region/class/ACLF/frame-overlap logic. An integration test ([`tests/label_render.rs`](tests/label_render.rs)) also verifies that feature labels render at 1:50,000 and 1:24,000 when `rustgis-cli` and prepared `data/kilauea/` inputs are available (skipped automatically otherwise; set `LANDNAV_REQUIRE_RENDER=1` to require it or `LANDNAV_RENDER_OUT=<dir>` to keep the exported PNGs). `verify-pipeline --commands` checks the four example sheets; once a sheet is prepped/built, `landnav verify [slug]` runs the full project audit (grid, CRS, legend, collar, embedded vectors, DEM path, DMS corners, ticks, imprint, Copernicus notice, vertical-datum note).

## Design notes

- **Rust core**: config validation (including WMM2025 declination/convergence and MGRS/UTM checks), DEM source chain, terrio raster operations (bilinear NAD83→WGS 84 warp by default, window/mosaic/scale/strip-wise contours/sea clamp), OSM API XML parsing and tiling, GeoJSON derivation, declination SVG generation, in-process `terrio-crs` projections for graticule ticks, cartographic command emission, project portabilization, project audit, materialization, and ArcGIS fetching.
- **Compatibility formatting**: utility helpers reproduce Python-style truthiness, `repr`/JSON formatting and float formatting where used by legacy configs/fixtures, keeping generated command streams deterministic.
- **Raster/vector engine**: `terrio` handles GeoTIFF/COG, VRT/mosaic, warping, and GeoPackage contours/vectors directly in Rust; output is pixel/feature-matching with the reference pipeline though container bytes differ from GDAL-written files.
- **External binaries**: `rustgis-cli` is the map engine (project save/load, layout export); `magick` is used only for declination SVG → PNG.

Known limitations:

- `build` (project creation) and project audits/exports require `rustgis-cli`; `verify-pipeline --commands` and `declination` do not (the latter needs `magick` for PNG).
- terrio 0.15.0 is pre-1.0; keep the `flatgeobuf = "=6.0.0"` pin until terrio updates its flatgeobuf requirement.
- The full release binary is large because terrio links raster/vector codecs; `cargo build --release` output is around 120–130 MB.
- This repo does not include publishing/storefront/video/social tooling or a GUI.
- All maps are illustrative; they are not official military/government products and are not for navigation.

## Licences and attribution

- **Code**: MIT — see [`LICENSE`](LICENSE).
- **Sample map data**: USGS 3DEP (public domain), Copernicus GLO-30 (Art. 6(b) notice in sheet collar; see the licence notice on the Monte Capanne sample), SRTM (NASA/USGS, public domain), © OpenStreetMap contributors (ODbL 1.0), NOAA/BGS World Magnetic Model 2025 declination, and — when the optional layer is enabled — U.S. Census Bureau 2026 Statistical Grid data (public domain; housing-unit address counts, not population).
- **Brand assets**: the shared LANDNAV MAPS logo, emblem mark, and banner live in [`assets/brand/`](assets/brand/README.md).
- **RustGIS / terrio**: see their respective licences and documentation. `world_magnetic_model` (MIT OR Apache-2.0) supplies WMM2025 declination and `mgrs-convert` (MIT OR Apache-2.0) supplies MGRS squares/references locally.
- Sample area configs and map thumbnails are public-data portfolio examples; replace the `brand` block and credit/attribution text for your own maps. You are responsible for complying with all source-data licences and for the accuracy/use of any map you publish.

*Illustrative only — not an official map, not for navigation.*

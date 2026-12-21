---
id: rust-geospatial
name: Rust and geospatial correctness
paths:
  - "src/**"
  - "tests/**"
---

`landnav-rs` is a deterministic, config-driven topographic map pipeline in Rust 2024 built on `terrio` / `terrio-crs` (no GDAL, PROJ, or Python runtime). Focus review on correctness and regressions rather than formatting or clippy style nits already enforced in CI.

Check especially:

- **Geodesy and coordinate math:** UTM/MGRS grid references, NAD83↔WGS 84 warps, WMM2025 declination and epoch handling, grid convergence, DMS corner formatting, contour intervals/unit conversion, and sea-clamp rules. Flag hard-coded constants that can drift from `areas/*.json`, `docs/CONFIG.md`, or the computed values.
- **Determinism:** RustGIS command streams and golden fixtures in `tests/fixtures/<slug>_commands.txt` must stay stable for unchanged configs. Flag non-deterministic map/set iteration, float formatting drift, or command-stream changes without matching fixture and test updates.
- **Pinned compatibility:** Keep `flatgeobuf = "=6.0.0"` and other exact pins (`mgrs-convert`, `world_magnetic_model`) unless the PR explains a `terrio` compatibility change. Do not add runtime requirements on GDAL, PROJ, or Python.
- **Error handling and I/O:** Production paths should return contextual `anyhow` errors, not `unwrap`/`expect`/`panic!`. Check download/cache/retry behavior, partial writes, path handling, archive extraction, and cleanup on failure.
- **Security:** Treat remote DEM/OSM/Census/ArcGIS/GeoPackage inputs as untrusted; check validation, path traversal, zip bombs/unbounded memory, and command injection when invoking `rustgis-cli` or `magick`.
- **Tests:** Behavior changes should include/update focused unit or integration tests, including boundary coordinates, malformed inputs, and failure paths. Existing CLI and golden-fixture tests must still pass.

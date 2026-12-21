---
id: maps-and-docs
name: Area configs, docs, and CI
paths:
  - "areas/**"
  - "docs/**"
  - "README.md"
  - ".github/**"
---

Review area configs, documentation, and workflows for consistency with the pipeline and project rules.

Check especially:

- **Area configs (`areas/*.json`):** Keep keys aligned with the schema in `docs/CONFIG.md` and validation in `src/config.rs`. Verify the whole-kilometre UTM centre plus the +500 m east/north offset rule, `prep.bbox` covering the frame and preparation margin, layer/label/legend consistency, and removal of empty layers from all three places. A `prep.census_grid: true` config needs the `["Census Housing", "census_housing.geojson"]` layer before contours/roads, a `Terrain: {terrain}` credit, and correct declination asset/epoch values.
- **Documentation:** User-facing behavior, CLI flags, generated paths, and config examples in `README.md` and `docs/CONFIG.md` should match the implementation. Keep the "illustrative, not for navigation" disclaimer and data-source attribution/licence notices accurate.
- **CI (`.github/workflows/*.yml`):** Preserve the Rust format, clippy (`-D warnings`), and test gates; flag unpinned or unsafe workflow patterns, missing permissions, or shell injection risks.

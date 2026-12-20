//! Config-driven topographic land navigation map sheet pipeline.
//!
//! The crate owns config loading/validation, DEM and OSM preparation, prong
//! declination artwork, RustGIS project command generation, and project
//! verification. It uses `terrio` for raster/vector work and invokes
//! `rustgis-cli` for the cartography engine. Declination PNG conversion uses
//! ImageMagick (`magick`).

pub mod arcgis;
pub mod build;
pub mod cartography;
pub mod census;
pub mod config;
pub mod declination;
pub mod defaults;
pub mod dem;
pub mod geodesy;
pub mod materialize;
pub mod osm;
pub mod prep;
pub(crate) mod util;
pub mod verify;

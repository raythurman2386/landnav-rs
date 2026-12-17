//! Optional thematic layer: U.S. Census Bureau 2026 Statistical Grid.
//!
//! Downloads the public regional spatial GeoPackage and ACLF address-count file,
//! filters the grid cells to the map's frame before joining and reprojecting, and
//! writes a WGS 84 GeoJSON layer with a `HU_CLASS` field for styling.
//!
//! Source: https://www.census.gov/geographies/grids.html

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value};
use terrio::VectorOpenOptions;
use terrio::crs::{SpatialRef, Transformer};
use terrio::vector::{Coord, Feature, FieldValue, Geometry, Layer, Schema};

use crate::util::py_json_dumps;
use crate::{config, defaults};

pub const LAYER_NAME: &str = "Census Housing";
pub const OUTPUT_FILENAME: &str = "census_housing.geojson";
/// Upper bounds for the five housing-unit classes: 0, 1-10, 11-50, 51-150, 151+.
pub const CLASS_BREAKS: [i64; 4] = [0, 10, 50, 150];

const ACLF_VINTAGE: &str = "112026";
const SPATIAL_BASE: &str = "https://www2.census.gov/geo/grids/2026/spatial";
const DATA_BASE: &str = "https://www2.census.gov/geo/grids/2026/data";
const USER_AGENT: &str = "landnav-rs/0.1";

/// The six 2026 Census Statistical Grid regional files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    Ak,
    As,
    Conus,
    Gucnmi,
    Himoi,
    Prusvi,
}

impl Region {
    pub fn code(self) -> &'static str {
        match self {
            Self::Ak => "ak",
            Self::As => "as",
            Self::Conus => "conus",
            Self::Gucnmi => "gucnmi",
            Self::Himoi => "himoi",
            Self::Prusvi => "prusvi",
        }
    }

    pub fn aclf_code(self) -> &'static str {
        match self {
            Self::Ak => "AK",
            Self::As => "AS",
            Self::Conus => "CONUS",
            Self::Gucnmi => "GUCNMI",
            Self::Himoi => "HIMOI",
            Self::Prusvi => "PRUSVI",
        }
    }

    fn spatial_url(self) -> String {
        format!("{SPATIAL_BASE}/{}_2026_grid_gpkg.zip", self.code())
    }

    fn aclf_url(self) -> String {
        format!(
            "{DATA_BASE}/{}_Grid_ACLF_{ACLF_VINTAGE}.txt",
            self.aclf_code()
        )
    }
}

impl std::fmt::Display for Region {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

/// Pick the regional file that covers a `[west, south, east, north]` bbox.
pub fn region_for_bbox(w: f64, s: f64, e: f64, n: f64) -> Result<Region> {
    if [w, s, e, n].iter().any(|v| !v.is_finite()) {
        bail!("census grid: bbox must be finite");
    }
    if w > e || s > n {
        bail!("census grid: bbox must be [west, south, east, north]");
    }
    let lon = (w + e) / 2.0;
    let lat = (s + n) / 2.0;
    let region = if lat < 0.0 && lat > -18.0 && lon > -173.0 && lon < -165.0 {
        Some(Region::As)
    } else if lat > 12.0 && lat < 22.0 && lon > 143.0 && lon < 148.0 {
        Some(Region::Gucnmi)
    } else if lat > 16.5 && lat < 19.5 && lon > -69.0 && lon < -64.0 {
        Some(Region::Prusvi)
    } else if lat >= 50.0 && (lon <= -125.0 || lon >= 150.0) {
        Some(Region::Ak)
    } else if (14.0..=31.0).contains(&lat) && (-179.0..=-150.0).contains(&lon) {
        Some(Region::Himoi)
    } else if (23.0..=50.5).contains(&lat) && (-126.0..=-65.0).contains(&lon) {
        Some(Region::Conus)
    } else {
        None
    };
    region.ok_or_else(|| {
        anyhow!(
            "census grid: bbox center ({lon:.4}, {lat:.4}) is outside the 2026 Census Statistical Grid regions (AK, AS, CONUS, GUCNMI, HIMOI, PRUSVI)"
        )
    })
}

fn prep_bbox(cfg: &Value) -> Result<[f64; 4]> {
    let bbox = cfg
        .get("prep")
        .and_then(|p| p.get("bbox"))
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("prep.bbox missing"))?;
    if bbox.len() != 4 {
        bail!("prep.bbox must have 4 numbers");
    }
    let mut out = [0.0; 4];
    for (i, v) in bbox.iter().enumerate() {
        out[i] = v
            .as_f64()
            .ok_or_else(|| anyhow!("prep.bbox entries must be numbers"))?;
    }
    Ok(out)
}

fn layer_filename(cfg: &Value) -> Result<String> {
    let layers = cfg
        .get("layers")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("config missing layers"))?;
    for pair in layers {
        if let Some(arr) = pair.as_array()
            && arr.len() >= 2
            && arr[0].as_str() == Some(LAYER_NAME)
            && let Some(name) = arr[1].as_str()
        {
            return Ok(name.to_string());
        }
    }
    bail!("prep.census_grid requires [\"{LAYER_NAME}\", \"{OUTPUT_FILENAME}\"] in layers")
}

fn cache_dir(override_dir: Option<&Path>) -> PathBuf {
    if let Some(p) = override_dir {
        return p.to_path_buf();
    }
    if let Some(p) = std::env::var_os("LANDNAV_CENSUS_CACHE").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    config::repo_root()
        .join("data")
        .join("_cache")
        .join("census_grid")
}

fn download(url: &str, dest: &Path) -> Result<()> {
    if dest
        .metadata()
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
    {
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating census cache {}", parent.display()))?;
    }
    let file_name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("invalid census cache path {}", dest.display()))?;
    let part = dest.with_file_name(format!("{file_name}.part"));
    println!("census grid: downloading {url}");
    let response = ureq::get(url)
        .timeout(Duration::from_secs(3600))
        .set("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| anyhow!("census grid download failed for {url}: {e}"))?;
    let expected = response
        .header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok());
    let mut reader = response.into_reader();
    let mut writer = BufWriter::new(
        File::create(&part).with_context(|| format!("creating {}", part.display()))?,
    );
    let mut buf = [0u8; 1 << 16];
    let mut copied = 0u64;
    loop {
        let n = reader
            .read(&mut buf)
            .with_context(|| format!("reading {url}"))?;
        if n == 0 {
            break;
        }
        writer
            .write_all(&buf[..n])
            .with_context(|| format!("writing {}", part.display()))?;
        copied += n as u64;
    }
    writer.flush()?;
    drop(writer);
    if let Some(expected) = expected
        && copied != expected
    {
        let _ = fs::remove_file(&part);
        bail!("census grid download incomplete for {url}: got {copied} of {expected} bytes");
    }
    fs::rename(&part, dest)
        .with_context(|| format!("finalizing census cache {}", dest.display()))?;
    println!(
        "census grid: saved {} ({:.1} MB)",
        dest.display(),
        copied as f64 / (1024.0 * 1024.0)
    );
    Ok(())
}

fn ensure_spatial_gpkg(region: Region, cache: &Path) -> Result<PathBuf> {
    let zip_path = cache.join(format!("{}_2026_grid_gpkg.zip", region.code()));
    let gpkg_path = cache.join(format!("{}_2026_grid.gpkg", region.code()));
    if gpkg_path
        .metadata()
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
    {
        return Ok(gpkg_path);
    }
    download(&region.spatial_url(), &zip_path)?;
    let file = File::open(&zip_path).with_context(|| format!("opening {}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .with_context(|| format!("reading zip {}", zip_path.display()))?;
    let mut member = None;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .with_context(|| format!("reading zip entry {} of {}", i, zip_path.display()))?;
        let name = entry
            .name()
            .with_context(|| format!("reading entry name in {}", zip_path.display()))?
            .to_ascii_lowercase();
        if name.ends_with(".gpkg") && !name.contains("__macosx") {
            member = Some(i);
            break;
        }
    }
    let Some(index) = member else {
        bail!("census grid zip {} contains no .gpkg", zip_path.display());
    };
    let part_name = format!(
        "{}.part",
        gpkg_path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow!("invalid census GPKG path {}", gpkg_path.display()))?
    );
    let part = gpkg_path.with_file_name(part_name);
    let result = (|| -> Result<()> {
        let mut entry = archive
            .by_index(index)
            .with_context(|| format!("reading GPKG from {}", zip_path.display()))?;
        let mut out = BufWriter::new(
            File::create(&part).with_context(|| format!("creating {}", part.display()))?,
        );
        std::io::copy(&mut entry, &mut out)
            .with_context(|| format!("extracting {}", part.display()))?;
        out.flush()?;
        drop(out);
        fs::rename(&part, &gpkg_path)
            .with_context(|| format!("finalizing {}", gpkg_path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result?;
    println!(
        "census grid: extracted {} ({:.1} MB)",
        gpkg_path.display(),
        gpkg_path
            .metadata()
            .map(|m| m.len() as f64 / (1024.0 * 1024.0))
            .unwrap_or(0.0)
    );
    Ok(gpkg_path)
}

fn ensure_aclf(region: Region, cache: &Path) -> Result<PathBuf> {
    let path = cache.join(format!(
        "{}_Grid_ACLF_{ACLF_VINTAGE}.txt",
        region.aclf_code()
    ));
    download(&region.aclf_url(), &path)?;
    Ok(path)
}

fn spatial_filter_bbox(src: &SpatialRef, bbox: [f64; 4]) -> Result<(f64, f64, f64, f64)> {
    let wgs84 = SpatialRef::parse("EPSG:4326")?;
    let t = Transformer::new(&wgs84, src)?;
    let [w, s, e, n] = bbox;
    let (x0, y0, x1, y1) = t
        .transform_bounds_densified((w, s, e, n), 16)
        .context("transforming prep.bbox to the Census grid CRS")?;
    // The GeoPackage R-tree stores single-precision boxes; pad a little.
    let pad = 100.0;
    Ok((x0 - pad, y0 - pad, x1 + pad, y1 + pad))
}

fn frame_rect(cfg: &Value) -> Result<[f64; 4]> {
    let center = cfg
        .get("center")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("config missing center"))?;
    let ce = center
        .get("e")
        .and_then(Value::as_f64)
        .ok_or_else(|| anyhow!("center.e missing"))?;
    let cn = center
        .get("n")
        .and_then(Value::as_f64)
        .ok_or_else(|| anyhow!("center.n missing"))?;
    let geom = defaults::geometry_for(cfg);
    let frame = geom
        .get("frame")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("geometry missing frame"))?;
    let w_mm = frame
        .get("w")
        .and_then(Value::as_f64)
        .ok_or_else(|| anyhow!("frame.w missing"))?;
    let h_mm = frame
        .get("h")
        .and_then(Value::as_f64)
        .ok_or_else(|| anyhow!("frame.h missing"))?;
    let scale = cfg
        .get("scale")
        .and_then(Value::as_f64)
        .unwrap_or(defaults::SCALE);
    let half_w = w_mm * scale / 2000.0;
    let half_h = h_mm * scale / 2000.0;
    Ok([ce - half_w, cn - half_h, ce + half_w, cn + half_h])
}

/// The housing class label for the fixed five-class scheme.
pub fn housing_class(total_housing: i64) -> &'static str {
    if total_housing <= CLASS_BREAKS[0] {
        "0"
    } else if total_housing <= CLASS_BREAKS[1] {
        "1-10"
    } else if total_housing <= CLASS_BREAKS[2] {
        "11-50"
    } else if total_housing <= CLASS_BREAKS[3] {
        "51-150"
    } else {
        "151+"
    }
}

// ------------------------------------------------------------------ geometry

fn point_in_rect(x: f64, y: f64, r: [f64; 4]) -> bool {
    let eps = 1e-9;
    x >= r[0] - eps && x <= r[2] + eps && y >= r[1] - eps && y <= r[3] + eps
}

fn orient(a: &Coord, b: &Coord, c: &Coord) -> f64 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

fn on_segment(a: &Coord, b: &Coord, p: &Coord) -> bool {
    let eps = 1e-9;
    p.x >= a.x.min(b.x) - eps
        && p.x <= a.x.max(b.x) + eps
        && p.y >= a.y.min(b.y) - eps
        && p.y <= a.y.max(b.y) + eps
}

fn segments_intersect(a: &Coord, b: &Coord, c: &Coord, d: &Coord) -> bool {
    let eps = 1e-9;
    let o1 = orient(a, b, c);
    let o2 = orient(a, b, d);
    let o3 = orient(c, d, a);
    let o4 = orient(c, d, b);
    if ((o1 > eps && o2 < -eps) || (o1 < -eps && o2 > eps))
        && ((o3 > eps && o4 < -eps) || (o3 < -eps && o4 > eps))
    {
        return true;
    }
    (o1.abs() <= eps && on_segment(a, b, c))
        || (o2.abs() <= eps && on_segment(a, b, d))
        || (o3.abs() <= eps && on_segment(c, d, a))
        || (o4.abs() <= eps && on_segment(c, d, b))
}

fn point_in_ring(x: f64, y: f64, ring: &[Coord]) -> bool {
    let mut inside = false;
    let n = ring.len();
    if n < 3 {
        return false;
    }
    let mut j = n - 1;
    for i in 0..n {
        let a = &ring[j];
        let b = &ring[i];
        if ((a.y > y) != (b.y > y)) && (x < (b.x - a.x) * (y - a.y) / (b.y - a.y) + a.x) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn ring_overlaps_rect(ring: &[Coord], rect: [f64; 4]) -> bool {
    if ring.len() < 3 {
        return false;
    }
    if ring.iter().any(|c| point_in_rect(c.x, c.y, rect)) {
        return true;
    }
    let corners = [
        Coord::xy(rect[0], rect[1]),
        Coord::xy(rect[2], rect[1]),
        Coord::xy(rect[2], rect[3]),
        Coord::xy(rect[0], rect[3]),
    ];
    if corners.iter().any(|c| point_in_ring(c.x, c.y, ring)) {
        return true;
    }
    for i in 0..ring.len() {
        let a = &ring[i];
        let b = &ring[(i + 1) % ring.len()];
        for j in 0..4 {
            if segments_intersect(a, b, &corners[j], &corners[(j + 1) % 4]) {
                return true;
            }
        }
    }
    false
}

fn geometry_overlaps_rect(g: &Geometry, rect: [f64; 4]) -> bool {
    let linear = g.to_linear();
    match &linear {
        Geometry::Polygon { exterior, .. } => ring_overlaps_rect(&exterior.0, rect),
        Geometry::MultiPolygon(polys) => polys
            .iter()
            .any(|(exterior, _)| ring_overlaps_rect(&exterior.0, rect)),
        Geometry::GeometryCollection(gs) => gs.iter().any(|g| geometry_overlaps_rect(g, rect)),
        _ => false,
    }
}

fn coord_json(c: &Coord) -> Value {
    Value::Array(vec![Value::from(c.x), Value::from(c.y)])
}

fn ring_coords_json(ring: &[Coord]) -> Value {
    let mut out: Vec<Value> = ring.iter().map(coord_json).collect();
    if let (Some(first), Some(last)) = (ring.first(), ring.last())
        && (first.x != last.x || first.y != last.y)
    {
        out.push(coord_json(first));
    }
    Value::Array(out)
}

fn geometry_json(g: &Geometry) -> Result<Value> {
    let linear = g.to_linear();
    let mut obj = Map::new();
    match linear {
        Geometry::Polygon {
            exterior,
            interiors,
        } => {
            obj.insert("type".into(), Value::String("Polygon".into()));
            let mut rings = vec![ring_coords_json(&exterior.0)];
            rings.extend(interiors.iter().map(|r| ring_coords_json(&r.0)));
            obj.insert("coordinates".into(), Value::Array(rings));
        }
        Geometry::MultiPolygon(polys) => {
            obj.insert("type".into(), Value::String("MultiPolygon".into()));
            let mut out = Vec::with_capacity(polys.len());
            for (exterior, interiors) in polys {
                let mut rings = vec![ring_coords_json(&exterior.0)];
                rings.extend(interiors.iter().map(|r| ring_coords_json(&r.0)));
                out.push(Value::Array(rings));
            }
            obj.insert("coordinates".into(), Value::Array(out));
        }
        _ => bail!("census grid cell has unsupported geometry"),
    }
    Ok(Value::Object(obj))
}

fn value_f64(v: &FieldValue) -> Option<f64> {
    match v {
        FieldValue::Float(f) => Some(*f),
        FieldValue::Integer(i) => Some(*i as f64),
        FieldValue::Text(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn value_string(v: &FieldValue) -> Option<String> {
    match v {
        FieldValue::Text(s) | FieldValue::Date(s) | FieldValue::DateTime(s) => Some(s.clone()),
        FieldValue::Integer(i) => Some(i.to_string()),
        FieldValue::Float(f) => Some(f.to_string()),
        _ => None,
    }
}

fn feature_str(f: &Feature, schema: &Schema, name: &str) -> Option<String> {
    f.get(schema, name).ok().and_then(value_string)
}

fn feature_f64(f: &Feature, schema: &Schema, name: &str) -> Option<f64> {
    f.get(schema, name).ok().and_then(value_f64)
}

// ------------------------------------------------------------------ ACLF join

#[derive(Debug, Clone)]
pub struct AclfRow {
    pub grid_id: String,
    pub total_housing: i64,
    pub total_group_quarters: i64,
    pub state_usps_list: String,
    pub state_fp_list: String,
    pub arealand: i64,
    pub areawater: i64,
}

fn parse_aclf_reader<R: BufRead>(
    mut reader: R,
    wanted: &HashSet<String>,
) -> Result<HashMap<String, AclfRow>> {
    let mut header_line = String::new();
    if reader.read_line(&mut header_line)? == 0 {
        bail!("census ACLF file is empty");
    }
    let header: Vec<&str> = header_line
        .trim_end_matches(['\r', '\n'])
        .split('|')
        .collect();
    let col = |name: &str| -> Result<usize> {
        header
            .iter()
            .position(|h| *h == name)
            .ok_or_else(|| anyhow!("census ACLF header missing {name}"))
    };
    let i_id = col("GRID_ID")?;
    let i_housing = col("TOTAL_HOUSING")?;
    let i_gq = col("TOTAL_GROUP_QUARTERS")?;
    let i_usps = col("STATEUSPS_LIST")?;
    let i_fp = col("STATEFP_LIST")?;
    let i_land = col("AREALAND")?;
    let i_water = col("AREAWATER")?;
    let need = [i_id, i_housing, i_gq, i_usps, i_fp, i_land, i_water]
        .into_iter()
        .max()
        .unwrap_or(0);
    let mut rows = HashMap::new();
    let mut line = String::new();
    let mut line_no = 1usize;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        line_no += 1;
        let text = line.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            continue;
        }
        let fields: Vec<&str> = text.split('|').collect();
        if fields.len() <= need {
            bail!(
                "census ACLF line {line_no} has {} fields, expected at least {}",
                fields.len(),
                need + 1
            );
        }
        let gid = fields[i_id].trim();
        // The ACLF ends with a summary row whose GRID_ID is TOTAL; never join it.
        if gid == "TOTAL" || !wanted.contains(gid) {
            continue;
        }
        let int = |v: &str, name: &str| -> Result<i64> {
            v.trim()
                .parse::<i64>()
                .with_context(|| format!("census ACLF line {line_no}: bad {name} {:?}", v))
        };
        rows.insert(
            gid.to_string(),
            AclfRow {
                grid_id: gid.to_string(),
                total_housing: int(fields[i_housing], "TOTAL_HOUSING")?,
                total_group_quarters: int(fields[i_gq], "TOTAL_GROUP_QUARTERS")?,
                state_usps_list: fields[i_usps].trim().to_string(),
                state_fp_list: fields[i_fp].trim().to_string(),
                arealand: int(fields[i_land], "AREALAND")?,
                areawater: int(fields[i_water], "AREAWATER")?,
            },
        );
    }
    Ok(rows)
}

fn read_aclf(path: &Path, wanted: &HashSet<String>) -> Result<HashMap<String, AclfRow>> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let reader = BufReader::with_capacity(1 << 20, file);
    parse_aclf_reader(reader, wanted).with_context(|| format!("reading {}", path.display()))
}

// ------------------------------------------------------------------ entry point

/// Prepare the optional Census Housing layer for an area.
///
/// `cache_override` overrides the shared Census download cache (useful for tests);
/// otherwise `LANDNAV_CENSUS_CACHE` or `data/_cache/census_grid` is used.
pub fn prepare(cfg: &Value, data_dir: &Path, cache_override: Option<&Path>) -> Result<()> {
    let filename = layer_filename(cfg)?;
    let out_path = data_dir.join(&filename);
    let bbox = prep_bbox(cfg)?;
    let region = region_for_bbox(bbox[0], bbox[1], bbox[2], bbox[3])?;
    let cache = cache_dir(cache_override);
    let gpkg = ensure_spatial_gpkg(region, &cache)?;
    let aclf_path = ensure_aclf(region, &cache)?;

    let gpkg_str = gpkg
        .to_str()
        .ok_or_else(|| anyhow!("non-UTF-8 Census GPKG path: {}", gpkg.display()))?;

    // Read only the layer metadata first to learn the regional Albers CRS.
    let probe = terrio::open_vector(
        gpkg_str,
        &VectorOpenOptions {
            max_features: Some(0),
            ..Default::default()
        },
    )
    .map_err(|e| anyhow!("opening Census grid {}: {e}", gpkg.display()))?;
    let probe_layer = probe
        .layers
        .first()
        .ok_or_else(|| anyhow!("Census grid {} has no layers", gpkg.display()))?;
    let src_srs = SpatialRef::from_layer(probe_layer);
    if src_srs.is_unknown() {
        bail!("Census grid layer '{}' has no usable CRS", probe_layer.name);
    }

    // Spatial-index filter in the source CRS before reprojection or joining.
    let filter = spatial_filter_bbox(&src_srs, bbox)?;
    let dataset = terrio::open_vector(
        gpkg_str,
        &VectorOpenOptions {
            spatial_filter: Some(filter),
            ..Default::default()
        },
    )
    .map_err(|e| anyhow!("reading Census grid cells from {}: {e}", gpkg.display()))?;
    let layer = dataset
        .layers
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("Census grid {} has no layers", gpkg.display()))?;
    if layer.schema.field_index("GRID_ID").is_none() {
        bail!("Census grid layer '{}' missing GRID_ID", layer.name);
    }

    let target_srs = SpatialRef::parse(
        cfg.get("crs")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("config crs missing"))?,
    )?;
    let projected = terrio::vector::reproject_layer(&layer, &target_srs)
        .map_err(|e| anyhow!("reprojecting Census grid to map CRS: {e}"))?;
    let rect = frame_rect(cfg)?;
    let schema = &projected.schema;

    let mut selected: Vec<Feature> = Vec::new();
    for f in &projected.features {
        let Some(geom) = f.geometry.as_ref() else {
            continue;
        };
        if geometry_overlaps_rect(geom, rect) {
            selected.push(f.clone());
        }
    }
    if selected.is_empty() {
        bail!(
            "census grid {region}: no cells overlap the map frame; check prep.bbox and center",
            region = region.code()
        );
    }
    selected.sort_by(|a, b| {
        feature_str(a, schema, "GRID_ID")
            .unwrap_or_default()
            .cmp(&feature_str(b, schema, "GRID_ID").unwrap_or_default())
    });

    // Join only the grid ids that actually intersect the frame.
    let wanted: HashSet<String> = selected
        .iter()
        .filter_map(|f| feature_str(f, schema, "GRID_ID"))
        .collect();
    let aclf = read_aclf(&aclf_path, &wanted)?;
    let missing = wanted.iter().filter(|id| !aclf.contains_key(*id)).count();
    if missing > 0 {
        eprintln!("census grid {region}: warning: {missing} cells missing from ACLF; skipped");
    }

    // Reproject the selected cells to WGS 84 for GeoJSON output.
    let mut out_layer = Layer::new(LAYER_NAME);
    out_layer.schema = projected.schema.clone();
    out_layer.crs = projected.crs.clone();
    out_layer.features = selected;
    let wgs84 = SpatialRef::parse("EPSG:4326")?;
    let out_layer = terrio::vector::reproject_layer(&out_layer, &wgs84)
        .map_err(|e| anyhow!("reprojecting Census grid to WGS 84: {e}"))?;
    let schema = &out_layer.schema;

    let mut features: Vec<Value> = Vec::new();
    let mut total_housing = 0i64;
    let mut total_gq = 0i64;
    let mut nonzero = 0usize;
    let mut max_housing = 0i64;
    for f in &out_layer.features {
        let Some(gid) = feature_str(f, schema, "GRID_ID") else {
            continue;
        };
        let Some(row) = aclf.get(&gid) else {
            continue;
        };
        let Some(geom) = f.geometry.as_ref() else {
            continue;
        };
        let centlat = feature_f64(f, schema, "CENTLAT").unwrap_or(f64::NAN);
        let centlon = feature_f64(f, schema, "CENTLON").unwrap_or(f64::NAN);
        let mut props = Map::new();
        props.insert("GRID_ID".into(), Value::String(row.grid_id.clone()));
        props.insert("TOTAL_HOUSING".into(), Value::from(row.total_housing));
        props.insert(
            "TOTAL_GROUP_QUARTERS".into(),
            Value::from(row.total_group_quarters),
        );
        props.insert(
            "HU_CLASS".into(),
            Value::String(housing_class(row.total_housing).to_string()),
        );
        props.insert("AREALAND".into(), Value::from(row.arealand));
        props.insert("AREAWATER".into(), Value::from(row.areawater));
        props.insert(
            "STATEUSPS_LIST".into(),
            Value::String(row.state_usps_list.clone()),
        );
        props.insert(
            "STATEFP_LIST".into(),
            Value::String(row.state_fp_list.clone()),
        );
        if centlat.is_finite() {
            props.insert(
                "CENTLAT".into(),
                Value::Number(serde_json::Number::from_f64(centlat).unwrap()),
            );
        }
        if centlon.is_finite() {
            props.insert(
                "CENTLON".into(),
                Value::Number(serde_json::Number::from_f64(centlon).unwrap()),
            );
        }
        let mut feat = Map::new();
        feat.insert("type".into(), Value::String("Feature".into()));
        feat.insert("properties".into(), Value::Object(props));
        feat.insert("geometry".into(), geometry_json(geom)?);
        features.push(Value::Object(feat));
        total_housing += row.total_housing;
        total_gq += row.total_group_quarters;
        if row.total_housing > 0 {
            nonzero += 1;
        }
        max_housing = max_housing.max(row.total_housing);
    }

    let cell_count = features.len();
    let mut root = Map::new();
    root.insert("type".into(), Value::String("FeatureCollection".into()));
    root.insert("name".into(), Value::String(LAYER_NAME.into()));
    root.insert("features".into(), Value::Array(features));
    let text = py_json_dumps(&Value::Object(root), false);
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(&out_path, text).with_context(|| format!("writing {}", out_path.display()))?;
    println!(
        "census grid {region}: {cells} cells ({nonzero} with housing, {total_housing} units, {total_gq} group-quarters, max {max_housing}) -> {filename}",
        region = region.code(),
        cells = cell_count,
    );
    Ok(())
}

/// CLI subcommand: prepare the Census layer for an area regardless of the prep flag.
pub fn prepare_area(
    slug: &str,
    data_override: Option<&Path>,
    cache_override: Option<&Path>,
) -> Result<()> {
    let cfg = config::load(slug)?;
    let d = config::data_dir(&cfg, data_override);
    fs::create_dir_all(&d).with_context(|| format!("creating {}", d.display()))?;
    prepare(&cfg, &d, cache_override)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn regions_cover_the_six_census_files() {
        assert_eq!(
            region_for_bbox(-84.214, 33.74, -84.071, 33.875).unwrap(),
            Region::Conus
        );
        assert_eq!(
            region_for_bbox(-155.326, 19.349, -155.198, 19.484).unwrap(),
            Region::Himoi
        );
        assert_eq!(
            region_for_bbox(-149.9, 61.1, -149.7, 61.3).unwrap(),
            Region::Ak
        );
        assert_eq!(
            region_for_bbox(-170.8, -14.4, -170.6, -14.2).unwrap(),
            Region::As
        );
        assert_eq!(
            region_for_bbox(144.6, 13.4, 144.8, 13.6).unwrap(),
            Region::Gucnmi
        );
        assert_eq!(
            region_for_bbox(-66.2, 18.4, -66.0, 18.6).unwrap(),
            Region::Prusvi
        );
        assert!(region_for_bbox(2.0, 48.0, 3.0, 49.0).is_err());
    }

    #[test]
    fn housing_classes_use_fixed_breaks() {
        assert_eq!(housing_class(0), "0");
        assert_eq!(housing_class(1), "1-10");
        assert_eq!(housing_class(10), "1-10");
        assert_eq!(housing_class(11), "11-50");
        assert_eq!(housing_class(50), "11-50");
        assert_eq!(housing_class(51), "51-150");
        assert_eq!(housing_class(150), "51-150");
        assert_eq!(housing_class(151), "151+");
        assert_eq!(housing_class(1608), "151+");
    }

    #[test]
    fn aclf_join_skips_total_and_other_cells() {
        let text = "GRID_ID|TOTAL_HOUSING|TOTAL_GROUP_QUARTERS|STATEUSPS_LIST|STATEFP_LIST|AREALAND|AREAWATER\nCN_1|61|0|GA|13|907814|92186\nCN_2|0|0|GA|13|100|2\nTOTAL|149679360|246731||||\n";
        let wanted: HashSet<String> = ["CN_1"].into_iter().map(str::to_string).collect();
        let rows = parse_aclf_reader(Cursor::new(text), &wanted).unwrap();
        assert_eq!(rows.len(), 1);
        let row = rows.get("CN_1").unwrap();
        assert_eq!(row.total_housing, 61);
        assert_eq!(row.arealand, 907814);
        assert_eq!(row.state_usps_list, "GA");
        assert!(!rows.contains_key("TOTAL"));
    }

    #[test]
    fn frame_overlap_handles_rotated_cells() {
        let rect = [759500.0, 3738500.0, 769500.0, 3750500.0];
        let inside = Geometry::polygon(
            vec![
                Coord::xy(763776.0, 3738193.0),
                Coord::xy(764779.0, 3738097.0),
                Coord::xy(764877.0, 3739086.0),
                Coord::xy(763874.0, 3739181.0),
            ],
            vec![],
        );
        assert!(geometry_overlaps_rect(&inside, rect));
        let outside = Geometry::polygon(
            vec![
                Coord::xy(770000.0, 3738000.0),
                Coord::xy(771000.0, 3738000.0),
                Coord::xy(771000.0, 3739000.0),
                Coord::xy(770000.0, 3739000.0),
            ],
            vec![],
        );
        assert!(!geometry_overlaps_rect(&outside, rect));
    }
}

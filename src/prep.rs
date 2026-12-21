//! Prepare DEM + OSM data for any area in `areas/<slug>.json`.
//!
//! DEM source selection lives in `src/dem.rs`; OSM API parsing/caching lives in
//! `src/osm.rs`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value};
use terrio::RasterWriteOptions;
use terrio::ops::contour::{ContourOptions, contour_lazy};
use terrio::ops::translate::{Scale, TranslateOptions, translate};

use crate::util::{py_json_dumps, py_str, truthy};
use crate::{census, config, dem, osm};

const ENDPOINTS: [&str; 3] = [
    "https://overpass-api.de/api/interpreter",
    "https://overpass.kumi.systems/api/interpreter",
    "https://overpass.private.coffee/api/interpreter",
];

const VEG_TAGS: [&str; 5] = [
    "landuse=forest",
    "natural=wood",
    "landuse=grass",
    "landuse=meadow",
    "leisure=park",
];

// ------------------------------------------------------------------ helpers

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

// ------------------------------------------------------------------ DEM + contours

fn prepare_dem(cfg: &Value, d: &Path) -> Result<PathBuf> {
    let p = cfg
        .get("prep")
        .ok_or_else(|| anyhow!("config missing prep"))?;
    let dem_value = p
        .get("dem")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let bbox = prep_bbox(cfg)?;
    let wgs = d.join("dem_wgs84.tif");

    if dem::is_legacy(&dem_value) {
        dem::prepare_legacy_dem(&dem_value, bbox, d)?;
        match std::fs::remove_file(d.join("dem_source.json")) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        if dem::sea_mode(&dem_value, None)? == "clamp" {
            dem::clamp_sea(&wgs)?;
            println!("DEM: sea clamp applied (prep.dem.sea = clamp)");
        }
    } else {
        dem::prepare(&dem_value, bbox, d)?;
    }

    let mut contour_src = wgs.clone();
    let units = p.get("units").and_then(Value::as_str).unwrap_or("");
    if units == "feet" {
        contour_src = d.join("dem_ft.tif");
        write_feet(&wgs, &contour_src)?;
    }

    write_contours(cfg, &contour_src, d)?;
    Ok(contour_src)
}

fn write_feet(src: &Path, dst: &Path) -> Result<()> {
    let src = src
        .to_str()
        .ok_or_else(|| anyhow!("non-UTF-8 DEM path: {}", src.display()))?;
    let dst = dst
        .to_str()
        .ok_or_else(|| anyhow!("non-UTF-8 DEM path: {}", dst.display()))?;
    let ds = terrio::open_raster(src)?;
    let options = TranslateOptions {
        scale: Some(Scale {
            src: Some((0.0, 1000.0)),
            dst: Some((0.0, 3280.839895013)),
        }),
        ..Default::default()
    };
    let out = translate(&ds, &options)?;
    let write_options = RasterWriteOptions {
        compression: Some("DEFLATE".into()),
        ..Default::default()
    };
    terrio::write_raster_dataset(&out, dst, &write_options)?;
    println!("terrio translate feet scale ... ok");
    Ok(())
}

fn write_contours(cfg: &Value, contour_src: &Path, d: &Path) -> Result<()> {
    let p = cfg
        .get("prep")
        .ok_or_else(|| anyhow!("config missing prep"))?;
    let mut names: HashMap<String, String> = HashMap::new();
    if let Some(layers) = cfg.get("layers").and_then(Value::as_array) {
        for pair in layers {
            if let Some(arr) = pair.as_array()
                && arr.len() == 2
                && let (Some(name), Some(filename)) = (arr[0].as_str(), arr[1].as_str())
            {
                names.insert(name.to_string(), filename.to_string());
            }
        }
    }
    let inter_name = names
        .get("Intermediate Contours")
        .ok_or_else(|| anyhow!("layers missing Intermediate Contours"))?;
    let index_name = names
        .get("Index Contours")
        .ok_or_else(|| anyhow!("layers missing Index Contours"))?;

    let interval = p
        .get("interval")
        .and_then(Value::as_f64)
        .ok_or_else(|| anyhow!("prep.interval missing"))?;
    if !(interval.is_finite() && interval > 0.0) {
        bail!("prep.interval must be a positive number");
    }

    let contour_src_str = contour_src
        .to_str()
        .ok_or_else(|| anyhow!("non-UTF-8 contour source path"))?;
    let index_levels: Vec<f64> = if let Some(levels) = p.get("index_levels") {
        levels
            .as_array()
            .ok_or_else(|| anyhow!("prep.index_levels must be an array of numbers"))?
            .iter()
            .map(|v| {
                v.as_f64()
                    .ok_or_else(|| anyhow!("prep.index_levels entries must be numbers"))
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        let index_interval = match p.get("index_interval") {
            Some(v) => v
                .as_f64()
                .ok_or_else(|| anyhow!("prep.index_interval must be a number"))?,
            None => interval * 5.0,
        };
        let mut lazy = terrio::open_raster_lazy(contour_src_str)?;
        let (min, max) = exact_min_max_band(&mut lazy, 1)?
            .ok_or_else(|| anyhow!("DEM has no valid elevation values for index contours"))?;
        let levels = auto_index_levels(min, max, index_interval)?;
        if levels.is_empty() {
            bail!(
                "no index contour levels between {min:.3} and {max:.3} at index_interval {index_interval}"
            );
        }
        levels
    };

    let mut inter_lazy = terrio::open_raster_lazy(contour_src_str)?;
    let inter_path = d.join(inter_name);
    let inter_str = inter_path
        .to_str()
        .ok_or_else(|| anyhow!("non-UTF-8 contour output path"))?;
    let inter_layer = contour_lazy(
        &mut inter_lazy,
        &ContourOptions {
            interval: Some(interval),
            field_name: "ELEV".into(),
            ..Default::default()
        },
    )?;
    terrio::write_vector(&[inter_layer], inter_str, &Default::default())?;
    println!("terrio contour intermediate ... ok");

    let mut index_lazy = terrio::open_raster_lazy(contour_src_str)?;
    let index_path = d.join(index_name);
    let index_str = index_path
        .to_str()
        .ok_or_else(|| anyhow!("non-UTF-8 contour output path"))?;
    let index_layer = contour_lazy(
        &mut index_lazy,
        &ContourOptions {
            levels: index_levels,
            field_name: "ELEV".into(),
            ..Default::default()
        },
    )?;
    terrio::write_vector(&[index_layer], index_str, &Default::default())?;
    println!("terrio contour index ... ok");
    Ok(())
}

/// Cap on auto-generated index levels. Matches terrio's contour level limit and
/// rejects tiny `index_interval` values before allocating the level list.
const MAX_AUTO_INDEX_LEVELS: usize = 100_000;

/// Exact min/max of finite, non-nodata pixels in `band`, scanned in bounded
/// windows so auto index levels cover the whole DEM rather than a sample.
fn exact_min_max_band(lazy: &mut terrio::LazyRaster, band: usize) -> Result<Option<(f64, f64)>> {
    let (width, height) = (lazy.width(), lazy.height());
    if width == 0 || height == 0 {
        return Ok(None);
    }
    let row_bytes = width
        .saturating_mul(lazy.band_data_type(band).size_bytes())
        .max(1);
    let strip_rows = (8 << 20) / row_bytes;
    let strip_rows = strip_rows.max(1);
    let nodata = lazy.band_nodata(band);
    let options = terrio::WindowOptions {
        bands: vec![band],
        ..Default::default()
    };
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    let mut found = false;
    for y in (0..height).step_by(strip_rows) {
        let rows = strip_rows.min(height - y);
        let window = terrio::Window::new(0, y, width, rows);
        let ds = lazy.read_window(window, &options)?;
        for value in ds.raster.data.iter_f64() {
            if !value.is_finite() {
                continue;
            }
            if nodata.is_some_and(|nd| value == nd) {
                continue;
            }
            min = min.min(value);
            max = max.max(value);
            found = true;
        }
    }
    Ok(found.then_some((min, max)))
}

/// Index contour levels at multiples of `step` spanning `[min, max]`.
fn auto_index_levels(min: f64, max: f64, step: f64) -> Result<Vec<f64>> {
    if !(min.is_finite() && max.is_finite() && step.is_finite() && step > 0.0) || max < min {
        return Ok(Vec::new());
    }
    let first_f = (min / step - 1e-9).ceil();
    let last_f = (max / step + 1e-9).floor();
    if !first_f.is_finite() || !last_f.is_finite() || last_f < first_f {
        return Ok(Vec::new());
    }
    let count = last_f - first_f + 1.0;
    if !count.is_finite() || count > MAX_AUTO_INDEX_LEVELS as f64 {
        bail!(
            "automatic index contour levels would produce {} levels at index_interval {step}; \
             limit is {MAX_AUTO_INDEX_LEVELS} (set prep.index_levels explicitly or use a larger prep.index_interval)",
            if count.is_finite() {
                format!("{count:.0}")
            } else {
                "too many".to_string()
            }
        );
    }
    if first_f < i64::MIN as f64 || last_f > i64::MAX as f64 {
        bail!(
            "automatic index contour levels for range {min}..{max} at index_interval {step} are out of supported range"
        );
    }
    let first = first_f as i64;
    let last = last_f as i64;
    if last < first {
        return Ok(Vec::new());
    }
    Ok((first..=last).map(|k| k as f64 * step).collect())
}

// ------------------------------------------------------------------ Overpass

fn fetch_overpass(name: &str, groups: &[String], d: &Path) -> Result<()> {
    let cached = d.join(format!("os_{}.json", name));
    if osm::cache_ok(&cached) {
        println!("overpass {}: using cache", name);
        return Ok(());
    }
    let mut elements: Vec<Value> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    for (i, group) in groups.iter().enumerate() {
        let out = if name == "sites" {
            "out center geom;"
        } else {
            "out geom;"
        };
        let q = format!("[out:json][timeout:240];({});{}", group, out);
        let q_hash = osm::sha1_hex(q.as_bytes());
        let tag = &q_hash[..10];
        let part = d.join(format!("os_{}_{}_{}.json", name, i, tag));
        let data: Value;
        if osm::cache_ok(&part) {
            let text = std::fs::read_to_string(&part)
                .with_context(|| format!("reading {}", part.display()))?;
            data = serde_json::from_str(&text)
                .with_context(|| format!("parsing {}", part.display()))?;
        } else {
            let mut fetched: Option<Value> = None;
            for ep in ENDPOINTS {
                for attempt in 0..2 {
                    match overpass_request(ep, &q) {
                        Ok(reply) => {
                            fetched = Some(reply);
                            break;
                        }
                        Err(ex) => {
                            let msg = ex.to_string();
                            let trunc: String = msg.chars().take(80).collect();
                            println!("overpass {} part {} retry: {}", name, i, trunc);
                            std::thread::sleep(Duration::from_secs(3 * (attempt + 1)));
                        }
                    }
                }
                if fetched.as_ref().is_some_and(truthy) {
                    break;
                }
            }
            match fetched {
                Some(v) if truthy(&v) => {
                    let text = py_json_dumps(&v, true);
                    std::fs::write(&part, text)
                        .with_context(|| format!("writing {}", part.display()))?;
                    data = v;
                }
                _ => bail!("Overpass failed for {} part {}", name, i),
            }
        }
        let els = data
            .get("elements")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("overpass response missing elements array"))?;
        for el in els {
            let typ = el
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("element missing type"))?
                .to_string();
            let id = el.get("id").ok_or_else(|| anyhow!("element missing id"))?;
            let id_key = if let Some(n) = id.as_i64() {
                n.to_string()
            } else if let Some(n) = id.as_u64() {
                n.to_string()
            } else {
                id.to_string()
            };
            if seen.insert((typ, id_key)) {
                elements.push(el.clone());
            }
        }
    }

    let mut root = Map::new();
    root.insert("elements".into(), Value::Array(elements.clone()));
    let text = py_json_dumps(&Value::Object(root), true);
    std::fs::write(&cached, text).with_context(|| format!("writing {}", cached.display()))?;
    println!("overpass {}: {} elements", name, elements.len());
    Ok(())
}

fn overpass_request(ep: &str, q: &str) -> Result<Value> {
    let body = format!("data={}", osm::urlencode_plus(q));
    let resp = ureq::post(ep)
        .timeout(Duration::from_secs(280))
        .set("User-Agent", "landnav-rs/0.1")
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_string(&body)
        .map_err(|e| anyhow!("{}", e))?;
    let text = resp.into_string().map_err(|e| anyhow!("{}", e))?;
    let reply: Value = serde_json::from_str(&text).map_err(|e| anyhow!("{}", e))?;
    if let Some(remark) = reply.get("remark")
        && truthy(remark)
    {
        bail!("Overpass: {}", py_str(remark));
    }
    Ok(reply)
}

fn osm_groups(cfg: &Value, bbox: &str) -> Result<Vec<(String, Vec<String>)>> {
    let p = cfg
        .get("prep")
        .ok_or_else(|| anyhow!("config missing prep"))?;
    let split = p.get("split_queries").map(truthy).unwrap_or(false);

    let w = |spec: &str| -> String {
        let (k, v) = match spec.split_once('=') {
            Some((k, v)) => (k, v),
            None => (spec, ""),
        };
        let val = if v.is_empty() {
            String::new()
        } else {
            format!("=\"{}\"", v)
        };
        format!("way[\"{}\"{}]({})", k, val, bbox)
    };
    let n = |spec: &str| -> String {
        let (k, v) = match spec.split_once('=') {
            Some((k, v)) => (k, v),
            None => (spec, ""),
        };
        let val = if v.is_empty() {
            String::new()
        } else {
            format!("=\"{}\"", v)
        };
        format!("node[\"{}\"{}]({})", k, val, bbox)
    };
    let group =
        |parts: Vec<String>| -> Vec<String> { if split { parts } else { vec![parts.join(";")] } };

    let mut lines: Vec<&str> = vec!["highway", "waterway"];
    let railway = p.get("railway").map(truthy).unwrap_or(true);
    if railway {
        lines.push("railway");
    }
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    out.push(("lines".into(), group(lines.iter().map(|t| w(t)).collect())));
    out.push(("water".into(), vec![w("natural=water")]));
    let veg_tags: Vec<String> = match p.get("veg_tags") {
        None | Some(Value::Null) => VEG_TAGS.iter().map(|s| s.to_string()).collect(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| py_str(v)))
            .collect(),
        Some(v) => vec![py_str(v)],
    };
    out.push(("veg".into(), group(veg_tags.iter().map(|t| w(t)).collect())));
    out.push(("buildings".into(), vec![w("building")]));
    out.push(("places".into(), vec![n("place")]));
    out.push(("peaks".into(), vec![n("natural=peak")]));
    if p.get("sites").map(truthy).unwrap_or(false) {
        out.push((
            "sites".into(),
            vec![
                w("historic=archaeological_site"),
                n("historic=archaeological_site"),
                n("natural=cave_entrance"),
            ],
        ));
    }
    Ok(out)
}

fn fetch_osm(cfg: &Value, d: &Path) -> Result<()> {
    let p = cfg
        .get("prep")
        .ok_or_else(|| anyhow!("config missing prep"))?;
    let [w, s, e, n] = prep_bbox(cfg)?;
    let mode = p.get("osm").and_then(Value::as_str).unwrap_or("");
    if mode == "core_api" {
        osm::fill_caches(d, w, s, e, n)?;
        return Ok(());
    }
    let bbox = format!("{},{},{},{}", s, w, n, e);
    let groups = osm_groups(cfg, &bbox)?;
    let mut overpass_error: Option<String> = None;
    for (name, gs) in &groups {
        if !gs.is_empty()
            && !osm::cache_ok(&d.join(format!("os_{}.json", name)))
            && let Err(ex) = fetch_overpass(name, gs, d)
        {
            if mode != "overpass+core_api" {
                return Err(ex);
            }
            let msg = ex.to_string();
            let trunc: String = msg.chars().take(100).collect();
            println!("Overpass unavailable ({}); trying OSM API fallback", trunc);
            overpass_error = Some(msg);
            break;
        }
    }
    if mode == "overpass+core_api"
        && let Err(ex) = osm::fill_caches(d, w, s, e, n)
    {
        let msg = ex.to_string();
        if let Some(oe) = overpass_error {
            bail!(
                "both Overpass and the OSM core API failed for this area: {} / {}",
                oe,
                msg
            );
        }
        let trunc: String = msg.chars().take(100).collect();
        println!("OSM API fallback unavailable: {}", trunc);
    }
    Ok(())
}

// ------------------------------------------------------------------ Vectorize

fn elems(d: &Path, name: &str) -> Result<Vec<Value>> {
    let path = d.join(format!("os_{}.json", name));
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let value: Value =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(value
        .get("elements")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

fn tags_map(e: &Value) -> Map<String, Value> {
    e.get("tags")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn is_military(tags: &Map<String, Value>, extra: &[String]) -> bool {
    tags.iter().any(|(k, v)| {
        if k.starts_with("military") {
            return true;
        }
        let s = py_str(v).to_lowercase();
        s.contains("barracks") || extra.iter().any(|x| s.contains(x))
    })
}

fn ways(d: &Path, name: &str, extra: &[String]) -> Result<Vec<Value>> {
    let all = elems(d, name)?;
    Ok(all
        .into_iter()
        .filter(|e| {
            e.get("type").and_then(Value::as_str) == Some("way")
                && e.get("geometry").is_some_and(truthy)
                && !is_military(&tags_map(e), extra)
        })
        .collect())
}

fn py_tags(e: &Value) -> Value {
    let mut t = tags_map(e);
    let id = e.get("id").cloned().unwrap_or(Value::Null);
    t.insert("osm_id".into(), id);
    Value::Object(t)
}

fn make_feature(geom: &str, coords: Value, props: Value) -> Value {
    let mut geometry = Map::new();
    geometry.insert("type".into(), Value::String(geom.to_string()));
    geometry.insert("coordinates".into(), coords);
    let mut feature = Map::new();
    feature.insert("type".into(), Value::String("Feature".into()));
    feature.insert("properties".into(), props);
    feature.insert("geometry".into(), Value::Object(geometry));
    Value::Object(feature)
}

fn coord_pair(q: &Value) -> Value {
    let lon = q.get("lon").cloned().unwrap_or(Value::Null);
    let lat = q.get("lat").cloned().unwrap_or(Value::Null);
    Value::Array(vec![lon, lat])
}

fn line_feature(e: &Value) -> Value {
    let coords: Vec<Value> = e
        .get("geometry")
        .and_then(Value::as_array)
        .map(|g| g.iter().map(coord_pair).collect())
        .unwrap_or_default();
    make_feature("LineString", Value::Array(coords), py_tags(e))
}

fn value_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if let (Some(xf), Some(yf)) = (x.as_f64(), y.as_f64()) {
                xf == yf
            } else {
                x == y
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(a, b)| value_eq(a, b))
        }
        _ => a == b,
    }
}

fn poly_feature(e: &Value) -> Value {
    let mut coords: Vec<Value> = e
        .get("geometry")
        .and_then(Value::as_array)
        .map(|g| g.iter().map(coord_pair).collect())
        .unwrap_or_default();
    if !coords.is_empty() && !value_eq(&coords[0], &coords[coords.len() - 1]) {
        let first = coords[0].clone();
        coords.push(first);
    }
    make_feature(
        "Polygon",
        Value::Array(vec![Value::Array(coords)]),
        py_tags(e),
    )
}

fn num_value(v: f64) -> Value {
    serde_json::Number::from_f64(v)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn point_feature(e: &Value) -> Value {
    if e.get("geometry").is_some_and(truthy) {
        let pts = e
            .get("geometry")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let n = pts.len() as f64;
        let mut sx = 0.0;
        let mut sy = 0.0;
        for q in &pts {
            sx += q.get("lon").and_then(Value::as_f64).unwrap_or(0.0);
            sy += q.get("lat").and_then(Value::as_f64).unwrap_or(0.0);
        }
        return make_feature(
            "Point",
            Value::Array(vec![num_value(sx / n), num_value(sy / n)]),
            py_tags(e),
        );
    }
    let center = e
        .get("center")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty());
    let lon = match e.get("lon") {
        Some(v) if !v.is_null() => v.clone(),
        _ => center
            .and_then(|c| c.get("lon"))
            .cloned()
            .unwrap_or(Value::Null),
    };
    let lat = match e.get("lat") {
        Some(v) if !v.is_null() => v.clone(),
        _ => center
            .and_then(|c| c.get("lat"))
            .cloned()
            .unwrap_or(Value::Null),
    };
    make_feature("Point", Value::Array(vec![lon, lat]), py_tags(e))
}

fn save(d: &Path, name: &str, feats: Vec<Value>) -> Result<()> {
    let mut root = Map::new();
    root.insert("type".into(), Value::String("FeatureCollection".into()));
    root.insert("name".into(), Value::String(name.to_string()));
    root.insert("features".into(), Value::Array(feats.clone()));
    let text = py_json_dumps(&Value::Object(root), false);
    let path = d.join(format!("{}.geojson", name));
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    println!("{}: {} features", name, feats.len());
    Ok(())
}

fn highway_in(e: &Value, set: &HashSet<&str>) -> bool {
    tags_map(e)
        .get("highway")
        .and_then(Value::as_str)
        .is_some_and(|v| set.contains(v))
}

fn tag_truthy(e: &Value, key: &str) -> bool {
    tags_map(e).get(key).is_some_and(truthy)
}

fn vectorize(cfg: &Value, d: &Path) -> Result<()> {
    let p = cfg
        .get("prep")
        .ok_or_else(|| anyhow!("config missing prep"))?;
    let extra: Vec<String> = p
        .get("military_extra")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| py_str(v)))
                .collect()
        })
        .unwrap_or_default();

    let hw = ways(d, "lines", &extra)?;
    let major: HashSet<&str> = ["motorway", "trunk", "primary", "secondary"]
        .into_iter()
        .collect();
    save(
        d,
        "roads_major",
        hw.iter()
            .filter(|e| highway_in(e, &major))
            .map(line_feature)
            .collect(),
    )?;
    let local: HashSet<&str> = [
        "tertiary",
        "residential",
        "unclassified",
        "living_street",
        "service",
    ]
    .into_iter()
    .collect();
    save(
        d,
        "roads_local",
        hw.iter()
            .filter(|e| highway_in(e, &local))
            .map(line_feature)
            .collect(),
    )?;
    let trails: HashSet<&str> = ["path", "footway", "bridleway", "track", "steps"]
        .into_iter()
        .collect();
    save(
        d,
        "trails",
        hw.iter()
            .filter(|e| highway_in(e, &trails))
            .map(line_feature)
            .collect(),
    )?;
    let line_ways = ways(d, "lines", &extra)?;
    save(
        d,
        "streams",
        line_ways
            .iter()
            .filter(|e| tag_truthy(e, "waterway"))
            .map(line_feature)
            .collect(),
    )?;
    save(
        d,
        "railway",
        hw.iter()
            .filter(|e| tag_truthy(e, "railway"))
            .map(line_feature)
            .collect(),
    )?;

    for name in ["veg", "water", "buildings", "places", "peaks", "sites"] {
        let fn_name = if name == "veg" { "forest" } else { name };
        if !d.join(format!("os_{}.json", name)).exists() {
            continue;
        }
        let mut els: Vec<Value> = elems(d, name)?
            .into_iter()
            .filter(|e| {
                (e.get("geometry").is_some_and(truthy)
                    || e.get("type").and_then(Value::as_str) == Some("node"))
                    && !is_military(&tags_map(e), &extra)
            })
            .collect();
        let use_point = matches!(name, "places" | "peaks" | "sites");
        if matches!(name, "places" | "peaks") {
            els.retain(|e| e.get("type").and_then(Value::as_str) == Some("node"));
        }
        let feats: Vec<Value> = if use_point {
            els.iter().map(point_feature).collect()
        } else {
            els.iter().map(poly_feature).collect()
        };
        save(d, fn_name, feats)?;
    }
    Ok(())
}

// ------------------------------------------------------------------ Entry point

/// Marker left in a data directory while `prep` runs. If prep fails partway
/// through, the marker stays so `build` refuses the mixed dataset until a
/// subsequent prep succeeds.
pub const PREP_INCOMPLETE_MARKER: &str = ".prep-incomplete";

pub fn prep(slug: &str, data_override: Option<&Path>, skip_osm: bool) -> Result<()> {
    let cfg = config::load(slug)?;
    let d = config::data_dir(&cfg, data_override);
    std::fs::create_dir_all(&d).with_context(|| format!("creating {}", d.display()))?;
    let marker = d.join(PREP_INCOMPLETE_MARKER);
    std::fs::write(
        &marker,
        "prep did not complete; re-run `landnav prep` before building\n",
    )
    .with_context(|| format!("writing {}", marker.display()))?;
    prepare_dem(&cfg, &d)?;
    if !skip_osm {
        fetch_osm(&cfg, &d)?;
    }
    vectorize(&cfg, &d)?;
    if cfg
        .get("prep")
        .and_then(|p| p.get("census_grid"))
        .map(truthy)
        .unwrap_or(false)
    {
        census::prepare(&cfg, &d, None)?;
    }
    std::fs::remove_file(&marker).with_context(|| format!("removing {}", marker.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{auto_index_levels, exact_min_max_band};
    use terrio::crs::SpatialRef;
    use terrio::ops::Resampling;
    use terrio::ops::contour::{ContourOptions, contour, contour_lazy};
    use terrio::ops::create::{CreateOptions, create_raster};
    use terrio::ops::warp::{WarpOptions, warp};
    use terrio::raster::{DataType, RasterData};
    use terrio::vector::{Coord, Geometry};

    #[test]
    fn auto_index_levels_covers_dem_range() {
        assert_eq!(
            auto_index_levels(237.0, 512.0, 50.0).unwrap(),
            vec![250.0, 300.0, 350.0, 400.0, 450.0, 500.0]
        );
        assert_eq!(auto_index_levels(100.0, 100.0, 50.0).unwrap(), vec![100.0]);
        assert!(auto_index_levels(101.0, 120.0, 50.0).unwrap().is_empty());
        assert!(auto_index_levels(0.0, 100.0, 0.0).unwrap().is_empty());
        let err = auto_index_levels(0.0, 1000.0, 0.000001)
            .unwrap_err()
            .to_string();
        assert!(err.contains("too many") || err.contains("limit"), "{err}");
    }

    #[test]
    fn exact_min_max_scans_every_pixel_and_skips_nan() {
        let mut ds = synthetic_cone_dem();
        if let RasterData::F64(values) = &mut ds.raster.data {
            values[0] = f64::NAN;
        }
        let expected = match &ds.raster.data {
            RasterData::F64(values) => values
                .iter()
                .copied()
                .filter(|v| v.is_finite())
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
                    (lo.min(v), hi.max(v))
                }),
            _ => unreachable!(),
        };
        let dir = std::env::temp_dir().join(format!(
            "landnav-exact-minmax-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dem.tif");
        terrio::write_raster_dataset(&ds, path.to_str().unwrap(), &Default::default()).unwrap();
        let mut lazy = terrio::open_raster_lazy(path.to_str().unwrap()).unwrap();
        let got = exact_min_max_band(&mut lazy, 1).unwrap().unwrap();
        assert!((got.0 - expected.0).abs() < 1e-9, "{got:?} vs {expected:?}");
        assert!((got.1 - expected.1).abs() < 1e-9, "{got:?} vs {expected:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn synthetic_cone_dem() -> terrio::RasterDataset {
        let cols = 48usize;
        let rows = 48usize;
        let bbox = [-106.26, 32.74, -106.20, 32.80];
        let mut ds = create_raster(
            None,
            &CreateOptions {
                size: Some((cols, rows)),
                data_type: Some(DataType::F64),
                crs: Some(SpatialRef::from_epsg(4326).unwrap()),
                bbox: Some(bbox),
                ..Default::default()
            },
        )
        .unwrap();
        let lon_c = (bbox[0] + bbox[2]) / 2.0;
        let lat_c = (bbox[1] + bbox[3]) / 2.0;
        let m_per_deg_lat = 111_195.0;
        let m_per_deg_lon = 111_195.0 * lat_c.to_radians().cos();
        let radius_m = 1800.0;
        if let RasterData::F64(values) = &mut ds.raster.data {
            for row in 0..rows {
                let lat = bbox[3] - (row as f64 + 0.5) * (bbox[3] - bbox[1]) / rows as f64;
                for col in 0..cols {
                    let lon = bbox[0] + (col as f64 + 0.5) * (bbox[2] - bbox[0]) / cols as f64;
                    let dx = (lon - lon_c) * m_per_deg_lon;
                    let dy = (lat - lat_c) * m_per_deg_lat;
                    let d = (dx * dx + dy * dy).sqrt();
                    values[row * cols + col] = 1000.0 + 400.0 * (1.0 - d / radius_m).max(0.0);
                }
            }
        }
        ds
    }

    fn line_strings(layer: &terrio::vector::Layer) -> Vec<Vec<(f64, f64)>> {
        let mut out = Vec::new();
        for f in &layer.features {
            match f.geometry.as_ref() {
                Some(Geometry::LineString(coords)) => {
                    out.push(coords.iter().map(|c: &Coord| (c.x, c.y)).collect());
                }
                Some(Geometry::MultiLineString(lines)) => {
                    for line in lines {
                        out.push(line.iter().map(|c| (c.x, c.y)).collect());
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn segment_distance(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
        let (px, py) = p;
        let (ax, ay) = a;
        let (bx, by) = b;
        let dx = bx - ax;
        let dy = by - ay;
        let len2 = dx * dx + dy * dy;
        if len2 == 0.0 {
            return ((px - ax).powi(2) + (py - ay).powi(2)).sqrt();
        }
        let t = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
        let cx = ax + t * dx;
        let cy = ay + t * dy;
        ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
    }

    fn max_distance_to_lines(points: &[(f64, f64)], lines: &[Vec<(f64, f64)>]) -> f64 {
        let mut worst = 0.0f64;
        for &p in points {
            let mut best = f64::INFINITY;
            for line in lines {
                for seg in line.windows(2) {
                    best = best.min(segment_distance(p, seg[0], seg[1]));
                }
            }
            worst = worst.max(best);
        }
        worst
    }

    #[test]
    fn contour_lazy_matches_contour_and_projected_geometry_is_close() {
        let ds = synthetic_cone_dem();
        let levels = vec![1050.0, 1100.0, 1150.0, 1200.0, 1250.0];
        let opts = ContourOptions {
            levels: levels.clone(),
            field_name: "ELEV".into(),
            ..Default::default()
        };
        let direct = contour(&ds, &opts).unwrap();
        assert!(!direct.features.is_empty());

        let dir = std::env::temp_dir().join(format!(
            "landnav-contour-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dem.tif");
        terrio::write_raster_dataset(&ds, path.to_str().unwrap(), &Default::default()).unwrap();
        let mut lazy = terrio::open_raster_lazy(path.to_str().unwrap()).unwrap();
        let (min, max) = lazy.approx_min_max(1).unwrap().unwrap();
        assert!(
            min >= 999.0 && max <= 1401.0 && max - min > 200.0,
            "approx range {min}..{max}"
        );
        let lazy_layer = contour_lazy(&mut lazy, &opts).unwrap();
        assert_eq!(lazy_layer.features.len(), direct.features.len());

        // Contour the same terrain in the projected CRS and compare to the
        // geographic contours reprojected to that CRS.
        let utm = SpatialRef::from_epsg(32613).unwrap();
        let warped = warp(
            &[&ds],
            &WarpOptions {
                src_srs: Some(SpatialRef::from_epsg(4326).unwrap()),
                dst_srs: Some(utm.clone()),
                resampling: Resampling::Bilinear,
                ..Default::default()
            },
        )
        .unwrap();
        let projected = contour(&warped, &opts).unwrap();
        let geo_in_utm = terrio::vector::reproject_layer(&direct, &utm).unwrap();
        let a_lines = line_strings(&geo_in_utm);
        let b_lines = line_strings(&projected);
        let a: Vec<_> = a_lines.iter().flatten().copied().collect();
        let b: Vec<_> = b_lines.iter().flatten().copied().collect();
        assert!(!a.is_empty() && !b.is_empty());
        let a_to_b = max_distance_to_lines(&a, &b_lines);
        let b_to_a = max_distance_to_lines(&b, &a_lines);
        let max_distance = a_to_b.max(b_to_a);
        // The geographic-contour and projected-contour geometries should
        // trace the same terrain well inside a single ~116 m DEM cell.
        assert!(
            max_distance < 25.0,
            "max geographic-vs-projected contour offset {max_distance:.2} m (a->b {a_to_b:.2}, b->a {b_to_a:.2})"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

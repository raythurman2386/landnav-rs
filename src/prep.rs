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
use terrio::ops::contour::{ContourOptions, contour};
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
    let index_levels: Vec<f64> = p
        .get("index_levels")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("prep.index_levels missing"))?
        .iter()
        .map(|v| {
            v.as_f64()
                .ok_or_else(|| anyhow!("prep.index_levels entries must be numbers"))
        })
        .collect::<Result<Vec<_>>>()?;

    let contour_src_str = contour_src
        .to_str()
        .ok_or_else(|| anyhow!("non-UTF-8 contour source path"))?;
    let ds = terrio::open_raster(contour_src_str)?;

    let inter_path = d.join(inter_name);
    let inter_str = inter_path
        .to_str()
        .ok_or_else(|| anyhow!("non-UTF-8 contour output path"))?;
    let inter_layer = contour(
        &ds,
        &ContourOptions {
            interval: Some(interval),
            field_name: "ELEV".into(),
            ..Default::default()
        },
    )?;
    terrio::write_vector(&[inter_layer], inter_str, &Default::default())?;
    println!("terrio contour intermediate ... ok");

    let index_path = d.join(index_name);
    let index_str = index_path
        .to_str()
        .ok_or_else(|| anyhow!("non-UTF-8 contour output path"))?;
    let index_layer = contour(
        &ds,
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

pub fn prep(slug: &str, data_override: Option<&Path>, skip_osm: bool) -> Result<()> {
    let cfg = config::load(slug)?;
    let d = config::data_dir(&cfg, data_override);
    std::fs::create_dir_all(&d).with_context(|| format!("creating {}", d.display()))?;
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
    Ok(())
}

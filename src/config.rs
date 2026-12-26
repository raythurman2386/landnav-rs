use crate::geodesy;
use crate::util::{py_repr, py_repr_strings, py_str, truthy};
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

fn looks_like_repo_root(path: &Path) -> bool {
    path.join("areas").is_dir()
        && path.join("tests").join("fixtures").is_dir()
        && path.join("Cargo.toml").is_file()
}

fn find_repo_root_upwards(start: &Path) -> Option<PathBuf> {
    let dir = if start.is_file() {
        start.parent()?
    } else {
        start
    };
    dir.ancestors()
        .find(|candidate| looks_like_repo_root(candidate))
        .map(Path::to_path_buf)
}

fn resolve_repo_root() -> PathBuf {
    if let Some(root) = std::env::var_os("LANDNAV_REPO_ROOT").filter(|v| !v.is_empty()) {
        return PathBuf::from(root);
    }
    if let Some(cwd) = std::env::current_dir().ok()
        && let Some(root) = find_repo_root_upwards(&cwd)
    {
        return root;
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(root) = find_repo_root_upwards(&exe)
    {
        return root;
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn repo_root() -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(resolve_repo_root).clone()
}

pub fn assets_dir() -> PathBuf {
    repo_root().join("assets")
}

pub fn declination_dir() -> PathBuf {
    assets_dir().join("declination")
}

pub fn areas_dir() -> PathBuf {
    repo_root().join("areas")
}

pub fn all_slugs() -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(areas_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json") {
                p.file_stem().and_then(|s| s.to_str()).map(str::to_string)
            } else {
                None
            }
        })
        .collect();
    out.sort();
    out
}

pub fn deep_merge(base: Value, override_value: Value) -> Value {
    match (base, override_value) {
        (Value::Object(mut a), Value::Object(b)) => {
            for (k, v) in b {
                if let Some(existing) = a.get_mut(&k) {
                    if existing.is_object() && v.is_object() {
                        let old = std::mem::replace(existing, Value::Null);
                        *existing = deep_merge(old, v);
                    } else {
                        *existing = v;
                    }
                } else {
                    a.insert(k, v);
                }
            }
            Value::Object(a)
        }
        (_, v) => v,
    }
}

const REQUIRED: [&str; 15] = [
    "name",
    "layout",
    "project",
    "crs",
    "zone",
    "center",
    "corner_labels",
    "mgrs_square",
    "title",
    "subtitle",
    "layers",
    "relief",
    "declination",
    "credit",
    "prep",
];

const SHEET_PROFILES: [&str; 2] = ["detail", "full"];
const BRAND_MODES: [&str; 3] = ["public", "client", "none"];

fn config_defaults() -> Value {
    json!({
        "page_color": "#FAF7EF",
        "title_size": 17,
        "title_color": "#1B1B1B",
        "title_x": null,
        "title_w": null,
        "style_order": null,
        "style": {},
        "labels": {},
        "label_profile": "classic",
        "label_classes": {},
        "legend": {},
        "contour_note": null,
        "vertical_note": null,
        "adventure": null,
        "variant": "landnav",
        "basemap": null,
        "brand": {"mode": "public"},
        "storefront": {"public": false},
        "prototype": false,
        "sheet_profile": "detail",
    })
}

fn is_number(v: &Value) -> bool {
    matches!(v, Value::Number(_))
}

fn is_valid_slug(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn check_slug_str(value: &str, field: &str) -> Result<()> {
    if !is_valid_slug(value) {
        bail!("invalid {field} {value:?}: must match ^[a-z0-9][a-z0-9_-]*$");
    }
    Ok(())
}

fn dms_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(\d+)°(\d+)′([\d.]+)″\s*([NSEW])").expect("valid DMS regex"))
}

fn parse_dms_latlon(text: &str) -> Option<(f64, f64)> {
    let mut lat = None;
    let mut lon = None;
    for caps in dms_re().captures_iter(text) {
        let deg: f64 = caps[1].parse().ok()?;
        let min: f64 = caps[2].parse().ok()?;
        let sec: f64 = caps[3].parse().ok()?;
        let hemi = caps[4].chars().next()?;
        let value = deg + min / 60.0 + sec / 3600.0;
        match hemi {
            'N' => lat = Some(value),
            'S' => lat = Some(-value),
            'E' => lon = Some(value),
            'W' => lon = Some(-value),
            _ => return None,
        }
    }
    Some((lat?, lon?))
}

fn check_center<'a>(cfg: &'a Value, slug: &str) -> Result<&'a Map<String, Value>> {
    let center = cfg.get("center").and_then(Value::as_object);
    let Some(center) = center else {
        bail!("{slug}: center needs e, n, lon, lat");
    };
    if !["e", "n", "lon", "lat"]
        .iter()
        .all(|k| center.contains_key(*k))
    {
        bail!("{slug}: center needs e, n, lon, lat");
    }
    if !["e", "n", "lon", "lat"]
        .iter()
        .all(|k| center.get(*k).map(is_number).unwrap_or(false))
    {
        bail!("{slug}: center e, n, lon and lat must be numbers");
    }
    Ok(center)
}

fn check_crs(cfg: &Value, slug: &str, center: &Map<String, Value>) -> Result<()> {
    let zone_val = cfg.get("zone").cloned().unwrap_or(Value::Null);
    let zone = zone_val.as_i64();
    let Some(zone) = zone.filter(|z| (1..=60).contains(z)) else {
        bail!(
            "{slug}: zone {} must be an integer 1-60",
            py_repr(&zone_val)
        );
    };
    let lat = center.get("lat").and_then(Value::as_f64).unwrap_or(0.0);
    let lon = center.get("lon").and_then(Value::as_f64).unwrap_or(0.0);
    let some_zone = geodesy::utm_zone(lon, lat).map_err(|e| anyhow::anyhow!("{slug}: {e}"))?;
    let Some(actual_zone) = some_zone else {
        bail!("{slug}: center {lat},{lon} is outside UTM coverage; use a supported CRS");
    };
    if actual_zone as i64 != zone {
        bail!(
            "{slug}: zone {zone} does not contain center lon {lon} (standard UTM zone {actual_zone})"
        );
    }
    let hemi = if lat < 0.0 { 327 } else { 326 };
    let expected = format!("EPSG:{hemi}{zone:02}");
    let crs = cfg.get("crs").cloned().unwrap_or(Value::Null);
    if crs.as_str() != Some(expected.as_str()) {
        bail!("{slug}: crs {} != {expected} for zone {zone}", py_str(&crs));
    }

    let east = center.get("e").and_then(Value::as_f64).unwrap_or(0.0);
    let north = center.get("n").and_then(Value::as_f64).unwrap_or(0.0);
    let (calc_e, calc_n) = geodesy::lonlat_to_projected(lon, lat, &expected)
        .map_err(|e| anyhow::anyhow!("{slug}: {e}"))?;
    if (calc_e - east).abs() > 1.0 || (calc_n - north).abs() > 1.0 {
        bail!(
            "{slug}: center e,n ({east}, {north}) does not match lon/lat ({lon}, {lat}) -> ({calc_e:.3}, {calc_n:.3}) in {expected}"
        );
    }

    let mgrs = cfg
        .get("mgrs_square")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("{slug}: mgrs_square must be a non-empty string"))?;
    let expected_mgrs =
        geodesy::mgrs_square(lat, lon).map_err(|e| anyhow::anyhow!("{slug}: {e}"))?;
    if geodesy::normalize_mgrs_square(mgrs) != expected_mgrs {
        bail!("{slug}: mgrs_square {mgrs:?} does not match center ({expected_mgrs:?})");
    }
    Ok(())
}

fn check_layers(cfg: &Value, slug: &str) -> Result<Vec<String>> {
    let Some(layers) = cfg.get("layers").and_then(Value::as_array) else {
        bail!("{slug}: layers must be [display name, filename] pairs");
    };
    let valid = !layers.is_empty()
        && layers.iter().all(|pair| {
            let Some(pair) = pair.as_array() else {
                return false;
            };
            pair.len() == 2
                && pair
                    .iter()
                    .all(|v| v.as_str().map(|s| !s.trim().is_empty()).unwrap_or(false))
        });
    if !valid {
        bail!("{slug}: layers must be [display name, filename] pairs");
    }
    let names: Vec<String> = layers
        .iter()
        .map(|pair| pair[0].as_str().unwrap_or("").to_string())
        .collect();
    let unique: HashSet<&str> = names.iter().map(String::as_str).collect();
    if unique.len() != names.len() {
        bail!("{slug}: layer names must be unique");
    }
    if names.first().map(String::as_str) != Some("Relief") {
        bail!("{slug}: first layer must be Relief");
    }
    Ok(names)
}

fn check_look(cfg: &Value, slug: &str, names: &[String]) -> Result<()> {
    let labels = cfg.get("labels");
    let Some(labels) = labels.and_then(Value::as_object) else {
        bail!("{slug}: labels must be an object");
    };
    let unknown: Vec<String> = labels
        .keys()
        .filter(|name| !names.iter().any(|n| n == *name))
        .cloned()
        .collect();
    if !unknown.is_empty() {
        bail!(
            "{slug}: labels for layers not in the stack: {}",
            py_repr_strings(&unknown)
        );
    }

    let profile = cfg
        .get("label_profile")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !crate::defaults::LABEL_PROFILE_NAMES.contains(&profile) {
        bail!(
            "{slug}: label_profile {} not one of {:?}",
            py_repr(&cfg.get("label_profile").cloned().unwrap_or(Value::Null)),
            crate::defaults::LABEL_PROFILE_NAMES
        );
    }
    let Some(classes) = cfg.get("label_classes").and_then(Value::as_object) else {
        bail!("{slug}: label_classes must be an object");
    };
    for (layer, items) in classes {
        if !labels.contains_key(layer) {
            bail!("{slug}: label_classes layer {layer:?} is not in labels");
        }
        let Some(items) = items.as_array().filter(|a| !a.is_empty()) else {
            bail!("{slug}: label_classes[{layer:?}] must be a non-empty list");
        };
        for (i, item) in items.iter().enumerate() {
            let Some(item) = item.as_object() else {
                bail!("{slug}: label_classes[{layer:?}][{i}] must be an object");
            };
            let name_ok = item
                .get("name")
                .and_then(Value::as_str)
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            if !name_ok {
                bail!("{slug}: label_classes[{layer:?}][{i}].name is required");
            }
            if let Some(wherev) = item.get("where") {
                let ok = wherev
                    .as_str()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
                if !ok {
                    bail!("{slug}: label_classes[{layer:?}][{i}].where must be a non-empty string");
                }
            }
        }
    }

    let corners = cfg.get("corner_labels");
    let Some(corners) = corners.and_then(Value::as_array) else {
        bail!("{slug}: needs 4 corner labels (NW, NE, SW, SE)");
    };
    if corners.len() != 4 {
        bail!("{slug}: needs 4 corner labels (NW, NE, SW, SE)");
    }
    if !corners
        .iter()
        .all(|text| text.as_str().map(|s| !s.trim().is_empty()).unwrap_or(false))
    {
        bail!("{slug}: corner labels must be non-empty strings");
    }

    let scale = cfg.get("scale").cloned().unwrap_or_else(|| json!(50000));
    if !is_number(&scale) || scale.as_f64().map(|x| x > 0.0) != Some(true) {
        bail!(
            "{slug}: scale {} must be a positive number",
            py_repr(&scale)
        );
    }
    Ok(())
}

/// Verify the four collar DMS labels (NW, NE, SW, SE) against the frame
/// corners projected from the center and CRS (within 0.3 arc-second).
fn check_corner_labels(cfg: &Value, slug: &str) -> Result<()> {
    let labels = cfg
        .get("corner_labels")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let center = cfg
        .get("center")
        .and_then(Value::as_object)
        .with_context(|| format!("{slug}: center missing"))?;
    let num = |key: &str| -> Result<f64> {
        center
            .get(key)
            .and_then(Value::as_f64)
            .with_context(|| format!("{slug}: center.{key} must be a number"))
    };
    let ce = num("e")?;
    let cn = num("n")?;
    let crs = cfg
        .get("crs")
        .and_then(Value::as_str)
        .with_context(|| format!("{slug}: crs missing"))?;
    let geom = crate::defaults::geometry_for(cfg);
    let frame = geom
        .get("frame_geo")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_f64).collect::<Vec<_>>())
        .unwrap_or_default();
    let (fw, fh) = match frame.as_slice() {
        [_, _, w, h] => (*w, *h),
        _ => bail!("{slug}: frame_geo missing in defaults"),
    };
    let scale = cfg
        .get("scale")
        .and_then(Value::as_f64)
        .unwrap_or(crate::defaults::SCALE);
    let m_per_mm = scale / 1000.0;
    let half_e = fw / 2.0 * m_per_mm;
    let half_n = fh / 2.0 * m_per_mm;
    let corners = [
        (ce - half_e, cn + half_n),
        (ce + half_e, cn + half_n),
        (ce - half_e, cn - half_n),
        (ce + half_e, cn - half_n),
    ];
    for (i, label) in labels.iter().enumerate() {
        let Some(text) = label.as_str() else {
            bail!("{slug}: corner_labels[{i}] must be a string");
        };
        let Some((cfg_lat, cfg_lon)) = parse_dms_latlon(text) else {
            bail!("{slug}: corner_labels[{i}] {text:?} is not a DMS lat/lon string");
        };
        let (e, n) = corners[i];
        let (exp_lon, exp_lat) = geodesy::projected_to_lonlat(e, n, crs)
            .map_err(|e| anyhow::anyhow!("{slug}: corner {i} projection: {e}"))?;
        let dlat = (cfg_lat - exp_lat) * 3600.0;
        let dlon = (cfg_lon - exp_lon) * 3600.0;
        let deviation = dlat.abs().max(dlon.abs());
        if deviation > 0.3 {
            bail!(
                "{slug}: corner_labels[{i}] {text:?} is {deviation:.2}″ from computed ({exp_lat:.6}, {exp_lon:.6})"
            );
        }
    }
    Ok(())
}

fn check_declination(cfg: &Value, slug: &str) -> Result<()> {
    let decl = cfg.get("declination").and_then(Value::as_object);
    let Some(decl) = decl else {
        bail!("{slug}: declination.asset is required");
    };
    if !decl.get("asset").map(truthy).unwrap_or(false) {
        bail!("{slug}: declination.asset is required");
    }
    let ok_text = decl
        .get("gm_text")
        .and_then(Value::as_str)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !ok_text {
        bail!("{slug}: declination.gm_text is required (the collar prints it verbatim)");
    }

    for key in ["year", "epoch"] {
        if let Some(v) = decl.get(key)
            && !is_number(v)
        {
            bail!(
                "{slug}: declination.{key} must be a number, got {}",
                py_repr(v)
            );
        }
    }
    if !decl.get("year").is_some_and(is_number) {
        bail!("{slug}: declination.year is required for validation and artwork generation");
    }
    let epoch = crate::declination::config_epoch(&Value::Object(decl.clone()))
        .ok_or_else(|| anyhow::anyhow!("{slug}: declination.year is required"))?;
    let center = cfg
        .get("center")
        .and_then(Value::as_object)
        .with_context(|| format!("{slug}: center missing"))?;
    let num = |key: &str| -> Result<f64> {
        center
            .get(key)
            .and_then(Value::as_f64)
            .with_context(|| format!("{slug}: center.{key} must be a number"))
    };
    let crs = cfg
        .get("crs")
        .and_then(Value::as_str)
        .with_context(|| format!("{slug}: crs missing"))?;
    let derived =
        crate::declination::derive(num("lon")?, num("lat")?, num("e")?, num("n")?, crs, epoch)
            .map_err(|e| anyhow::anyhow!("{slug}: {e}"))?;

    for (key, expected, tol) in [
        ("decl", derived.decl, 0.005),
        ("conv", derived.conv, 0.001),
        ("gm", derived.decl - derived.conv, 0.051),
    ] {
        if let Some(v) = decl.get(key).filter(|v| !v.is_null()) {
            let Some(got) = v.as_f64() else {
                bail!(
                    "{slug}: declination.{key} must be a number, got {}",
                    py_repr(v)
                );
            };
            if (got - expected).abs() > tol {
                bail!(
                    "{slug}: declination.{key} {got} != computed {expected:.6} (epoch {epoch}, WMM2025 + CRS convergence)"
                );
            }
        }
    }

    let gm_text = decl.get("gm_text").and_then(Value::as_str).unwrap_or("");
    let gm_str = crate::declination::one_decimal_with_dir(derived.gm);
    let decl_str = crate::declination::one_decimal_with_dir(derived.decl);
    if !gm_text.contains(&gm_str) || !gm_text.contains(&decl_str) {
        bail!(
            "{slug}: declination.gm_text {gm_text:?} does not show computed values {gm_str} / {decl_str} (epoch {epoch})"
        );
    }
    Ok(())
}

fn check_prototype(cfg: &Value, slug: &str) -> Result<()> {
    if !matches!(cfg.get("prototype"), Some(Value::Bool(_))) {
        bail!("{slug}: prototype must be true or false");
    }
    Ok(())
}

fn check_sheet_profile(cfg: &Value, slug: &str) -> Result<()> {
    let profile = cfg.get("sheet_profile").cloned().unwrap_or(Value::Null);
    let ok = profile
        .as_str()
        .map(|p| SHEET_PROFILES.contains(&p))
        .unwrap_or(false);
    if !ok {
        bail!(
            "{slug}: sheet_profile {} not one of ('detail', 'full')",
            py_repr(&profile)
        );
    }
    Ok(())
}

fn check_storefront(cfg: &Value, slug: &str) -> Result<()> {
    let storefront = cfg.get("storefront").and_then(Value::as_object);
    let Some(storefront) = storefront else {
        bail!("{slug}: storefront must be an object with a public flag");
    };
    if !matches!(storefront.get("public"), Some(Value::Bool(_))) {
        bail!("{slug}: storefront.public must be true or false");
    }
    Ok(())
}

fn check_prep(cfg: &Value, slug: &str, names: &[String]) -> Result<()> {
    let Some(prep) = cfg.get("prep").and_then(Value::as_object) else {
        bail!("{slug}: prep must be an object");
    };
    let Some(flag) = prep.get("census_grid") else {
        return Ok(());
    };
    let Some(enabled) = flag.as_bool() else {
        bail!("{slug}: prep.census_grid must be true or false");
    };
    if enabled && !names.iter().any(|n| n == "Census Housing") {
        bail!(
            "{slug}: prep.census_grid requires a [\"Census Housing\", \"census_housing.geojson\"] layer"
        );
    }
    Ok(())
}

fn check_brand(cfg: &Value, slug: &str) -> Result<()> {
    let brand = cfg.get("brand").and_then(Value::as_object);
    let Some(brand) = brand else {
        bail!("{slug}: brand must be an object with a mode");
    };
    let mode = brand
        .get("mode")
        .cloned()
        .unwrap_or_else(|| json!("public"));
    let ok_mode = mode
        .as_str()
        .map(|m| BRAND_MODES.contains(&m))
        .unwrap_or(false);
    if !ok_mode {
        bail!(
            "{slug}: brand.mode {} not one of ('public', 'client', 'none')",
            py_repr(&mode)
        );
    }
    let text = brand.get("text").cloned().unwrap_or(Value::Null);
    if !text.is_null() {
        let ok_text = text.as_str().map(|s| !s.trim().is_empty()).unwrap_or(false);
        if !ok_text {
            bail!("{slug}: brand.text must be a non-empty string when set");
        }
    }
    if let Some(text) = text.as_str() {
        let len = text.chars().count();
        if len > 120 {
            bail!(
                "{slug}: brand.text is {len} chars; keep it under 120 so it fits the lower-right collar (about 106 mm)"
            );
        }
    }
    Ok(())
}

fn validate(cfg: &Value, slug: &str) -> Result<Value> {
    check_slug_str(slug, "slug")?;
    let Some(map) = cfg.as_object() else {
        bail!(
            "areas/{slug}.json missing keys: {}",
            py_repr_strings(&REQUIRED.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        );
    };
    let missing: Vec<String> = REQUIRED
        .iter()
        .filter(|k| !map.contains_key(**k))
        .map(|k| (*k).to_string())
        .collect();
    if !missing.is_empty() {
        bail!(
            "areas/{slug}.json missing keys: {}",
            py_repr_strings(&missing)
        );
    }
    if let Some(data_area) = map.get("data_area").filter(|v| !v.is_null()) {
        let Some(s) = data_area.as_str() else {
            bail!("{slug}: data_area must be a string");
        };
        check_slug_str(s, &format!("{slug}: data_area"))?;
    }
    let center = check_center(cfg, slug)?;
    check_crs(cfg, slug, center)?;
    let names = check_layers(cfg, slug)?;
    check_look(cfg, slug, &names)?;
    check_corner_labels(cfg, slug)?;
    check_declination(cfg, slug)?;
    check_prototype(cfg, slug)?;
    check_sheet_profile(cfg, slug)?;
    check_storefront(cfg, slug)?;
    check_prep(cfg, slug, &names)?;
    check_brand(cfg, slug)?;
    Ok(cfg.clone())
}

fn area_raw(slug: &str, chain: &[String]) -> Result<Value> {
    check_slug_str(slug, "slug")?;
    if chain.iter().any(|s| s == slug) {
        let mut parts = chain.to_vec();
        parts.push(slug.to_string());
        bail!("extends cycle: {}", parts.join(" -> "));
    }
    let path = areas_dir().join(format!("{slug}.json"));
    if !path.exists() {
        bail!("No such file or directory: '{}'", path.display());
    }
    let text = std::fs::read_to_string(&path)?;
    let parsed: Value = serde_json::from_str(&text)?;
    let Some(mut raw) = parsed.as_object().cloned() else {
        bail!("{slug}: area config must be a JSON object");
    };
    let extends = raw.remove("extends");
    let mut result = Value::Object(raw);
    if let Some(ext) = extends
        && truthy(&ext)
    {
        let Some(ext_slug) = ext.as_str() else {
            bail!("{slug}: extends must be a string");
        };
        check_slug_str(ext_slug, &format!("{slug}: extends"))?;
        let mut next_chain = chain.to_vec();
        next_chain.push(slug.to_string());
        let parent = area_raw(ext_slug, &next_chain)?;
        result = deep_merge(parent, result);
    }
    Ok(result)
}

pub fn load(slug: &str) -> Result<Value> {
    let raw = area_raw(slug, &[])?;
    let mut cfg = deep_merge(config_defaults(), raw);
    if let Some(map) = cfg.as_object_mut() {
        map.insert("slug".to_string(), Value::String(slug.to_string()));
    }
    validate(&cfg, slug)
}

fn resolve_path(p: &Path) -> PathBuf {
    if let Ok(c) = p.canonicalize() {
        return c;
    }
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(p))
            .unwrap_or_else(|_| p.to_path_buf())
    };
    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

pub fn data_dir(cfg: &Value, override_dir: Option<&Path>) -> PathBuf {
    if let Some(p) = override_dir {
        return resolve_path(p);
    }
    let area = cfg
        .get("data_area")
        .and_then(Value::as_str)
        .or_else(|| cfg.get("slug").and_then(Value::as_str))
        .unwrap_or("");
    repo_root().join("data").join(area)
}

pub fn asset_path(cfg: &Value, name: &str) -> PathBuf {
    let candidates = [declination_dir(), data_dir(cfg, None)];
    for base in candidates {
        let p = base.join(name);
        if p.exists() {
            return p;
        }
    }
    declination_dir().join(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_root_markers_resolve_from_manifest_and_file() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        assert!(looks_like_repo_root(&root));
        assert_eq!(find_repo_root_upwards(&root), Some(root.clone()));
        assert_eq!(find_repo_root_upwards(&root.join("Cargo.toml")), Some(root));
    }

    #[test]
    fn shipped_configs_validate() {
        for slug in all_slugs() {
            load(&slug).unwrap_or_else(|e| panic!("{slug}: {e}"));
        }
    }

    #[test]
    fn validation_catches_bad_mgrs_and_collar_values() {
        let mut cfg = load("white_sands").unwrap();
        cfg["mgrs_square"] = json!("13S CT");
        assert!(validate(&cfg, "white_sands").is_err());
        let mut cfg = load("white_sands").unwrap();
        cfg["declination"]["gm_text"] = json!("G-M ANGLE 9.9° E  •  MAGNETIC NORTH 7.5° E OF TRUE");
        assert!(validate(&cfg, "white_sands").is_err());
        let mut cfg = load("white_sands").unwrap();
        cfg["declination"]["decl"] = json!(8.5);
        assert!(validate(&cfg, "white_sands").is_err());
        let mut cfg = load("white_sands").unwrap();
        cfg["zone"] = json!(12);
        cfg["crs"] = json!("EPSG:32612");
        assert!(validate(&cfg, "white_sands").is_err());
        let mut cfg = load("white_sands").unwrap();
        cfg["mgrs_square"] = json!("13ÉS");
        assert!(validate(&cfg, "white_sands").is_err());
    }

    #[test]
    fn label_profile_and_classes_validate() {
        let mut cfg = load("white_sands").unwrap();
        cfg["label_profile"] = json!("fancy");
        assert!(validate(&cfg, "white_sands").is_err());

        let mut cfg = load("white_sands").unwrap();
        cfg["label_classes"] = json!({"Main Roads": [{"where": "1=1"}]});
        let err = validate(&cfg, "white_sands").unwrap_err().to_string();
        assert!(err.contains("name is required"), "{err}");

        let mut cfg = load("white_sands").unwrap();
        cfg["label_classes"] = json!({"Not A Layer": [{"name": "x"}]});
        let err = validate(&cfg, "white_sands").unwrap_err().to_string();
        assert!(err.contains("not in labels"), "{err}");

        let mut cfg = load("white_sands").unwrap();
        cfg["label_classes"] = json!({"Main Roads": []});
        assert!(validate(&cfg, "white_sands").is_err());
    }

    #[test]
    fn slug_and_corner_validation_reject_corruption() {
        for bad in [
            "",
            "../etc/passwd",
            "foo/bar",
            "foo\\bar",
            "-leading",
            "_leading",
            "UpperCase",
            "has.dot",
            "has space",
        ] {
            assert!(!is_valid_slug(bad), "expected {bad:?} invalid");
            assert!(load(bad).is_err(), "load({bad:?}) should fail");
        }
        for good in ["white_sands", "area-1", "0test"] {
            assert!(is_valid_slug(good), "expected {good:?} valid");
        }
        let mut cfg = load("white_sands").unwrap();
        cfg["data_area"] = json!("../secrets");
        let err = validate(&cfg, "white_sands").unwrap_err().to_string();
        assert!(err.contains("data_area"), "{err}");
        assert!(check_slug_str("../other", "test: extends").is_err());

        let mut cfg = load("white_sands").unwrap();
        cfg["corner_labels"][0] = json!("0°00′00.0″ N  0°00′00.0″ W");
        let err = validate(&cfg, "white_sands").unwrap_err().to_string();
        assert!(err.contains("corner_labels[0]"), "{err}");
        let mut cfg = load("white_sands").unwrap();
        cfg["corner_labels"][1] = json!("not DMS");
        let err = validate(&cfg, "white_sands").unwrap_err().to_string();
        assert!(err.contains("not a DMS"), "{err}");
    }

    #[test]
    fn declination_requires_year() {
        for strip_values in [false, true] {
            let mut cfg = load("white_sands").unwrap();
            let decl = cfg["declination"].as_object_mut().unwrap();
            decl.remove("year");
            if strip_values {
                for key in ["decl", "conv", "gm", "epoch"] {
                    decl.remove(key);
                }
            }
            let err = validate(&cfg, "white_sands").unwrap_err().to_string();
            assert!(err.contains("declination.year"), "{err}");
        }
    }
}

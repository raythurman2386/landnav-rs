use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Result, anyhow, bail};
use base64::Engine as _;
use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::util::{atomic_write, py_repr_strings, py_str, truthy};
use crate::{build, config, defaults, dem};

fn contains_nonempty(haystack: &str, needle: &str) -> bool {
    !needle.is_empty() && haystack.contains(needle)
}

fn two_digit_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A\d{2}\z").expect("valid regex"))
}

fn corner_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[NSEW]\z").expect("valid regex"))
}

fn is_graticule_tick(e: &Value, gx: f64, gy: f64, gw: f64, gh: f64) -> bool {
    let Some(line) = e
        .get("kind")
        .and_then(Value::as_object)
        .and_then(|k| k.get("Line"))
    else {
        return false;
    };
    let width_ok = line.get("width").map(|w| num_eq(w, 0.4)).unwrap_or(false);
    if !width_ok {
        return false;
    }
    let (Some(x), Some(y), Some(w), Some(h)) = (
        e.get("x").and_then(Value::as_f64),
        e.get("y").and_then(Value::as_f64),
        e.get("w").and_then(Value::as_f64),
        e.get("h").and_then(Value::as_f64),
    ) else {
        return false;
    };
    if w < h {
        // Vertical ticks sit on top (y == gy) or bottom (y == gy + gh - 1.8)
        // neatline edges with x strictly inside the frame span.
        let on_top_or_bottom = (y - gy).abs() < 0.01 || (y - (gy + gh - 1.8)).abs() < 0.01;
        on_top_or_bottom && x > gx && x < gx + gw && (h - 1.8).abs() < 0.1
    } else if w > h {
        // Horizontal ticks sit on left (x == gx) or right (x == gx + gw - 1.8)
        // neatline edges with y strictly inside the frame span.
        let on_left_or_right = (x - gx).abs() < 0.01 || (x - (gx + gw - 1.8)).abs() < 0.01;
        on_left_or_right && y > gy && y < gy + gh && (w - 1.8).abs() < 0.1
    } else {
        false
    }
}

fn min_graticule_ticks(scale: f64) -> usize {
    ((16.0 * (scale / defaults::SCALE)).floor() as usize).clamp(4, 16)
}

fn structural_diff_keys(a: &Value, b: &Value) -> Vec<String> {
    let mut diffs = Vec::new();
    if let (Some(ao), Some(bo)) = (a.as_object(), b.as_object()) {
        let mut keys: Vec<&String> = ao.keys().collect();
        for k in bo.keys() {
            if !ao.contains_key(k) {
                keys.push(k);
            }
        }
        for k in keys {
            let equal = match (ao.get(k), bo.get(k)) {
                (Some(av), Some(bv)) => json_eq(av, bv),
                _ => false,
            };
            if !equal {
                diffs.push(k.clone());
            }
        }
    }
    diffs
}

fn num_eq(v: &Value, target: f64) -> bool {
    match v {
        Value::Number(n) => n.as_f64().map(|x| x == target).unwrap_or(false),
        _ => false,
    }
}

fn contains_str(v: &Value, needle: &str) -> bool {
    match v {
        Value::Array(a) => a.iter().any(|x| x.as_str() == Some(needle)),
        Value::String(s) => s.contains(needle),
        Value::Object(o) => o.contains_key(needle),
        _ => false,
    }
}

fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => {
            if let (Some(xi), Some(yi)) = (x.as_i64(), y.as_i64()) {
                return xi == yi;
            }
            if let (Some(xu), Some(yu)) = (x.as_u64(), y.as_u64()) {
                return xu == yu;
            }
            match (x.as_f64(), y.as_f64()) {
                (Some(xf), Some(yf)) => xf == yf,
                _ => false,
            }
        }
        (Value::Array(xa), Value::Array(ya)) => {
            xa.len() == ya.len() && xa.iter().zip(ya.iter()).all(|(x, y)| json_eq(x, y))
        }
        (Value::Object(xo), Value::Object(yo)) => {
            xo.len() == yo.len()
                && xo
                    .iter()
                    .all(|(k, v)| yo.get(k).map(|yv| json_eq(v, yv)).unwrap_or(false))
        }
        _ => false,
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

fn check(label: &str, ok: bool, detail: &str) -> bool {
    let verdict = if ok { "PASS" } else { "FAIL" };
    if detail.is_empty() {
        println!("  {verdict}  {label}");
    } else {
        println!("  {verdict}  {label}  [{detail}]");
    }
    ok
}

pub fn read_project(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path)?;
    if text.starts_with("version https://git-lfs.github.com/spec/") {
        bail!("Git LFS pointer, not a project (run: git lfs pull)");
    }
    let d = serde_json::from_str(&text)?;
    Ok(d)
}

struct SheetParts<'a> {
    cfg: Value,
    els: &'a [Value],
    frame: &'a Value,
    layers: &'a [Value],
    relief: &'a Value,
}

fn sheet_parts<'a>(d: &'a Value, layout_name: &str, slug: &str) -> Result<SheetParts<'a>> {
    let cfg = config::load(slug)?;
    let layouts = d
        .get("layouts")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let lay = layouts
        .iter()
        .find(|x| x.get("name").and_then(Value::as_str) == Some(layout_name))
        .ok_or_else(|| anyhow!("layout missing"))?;
    let els = lay
        .get("elements")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let frame = els
        .iter()
        .find(|e| {
            e.get("kind")
                .and_then(Value::as_object)
                .map(|k| k.contains_key("MapFrame"))
                .unwrap_or(false)
        })
        .ok_or_else(|| anyhow!("no map frame"))?;
    let maps = d
        .get("maps")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if maps.is_empty() {
        bail!("no map");
    }
    let layers = maps[0]
        .get("layers")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| anyhow!("map has no layers"))?;
    let relief_name = cfg
        .get("layers")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("config has no layers"))?
        .to_string();
    let relief = layers
        .iter()
        .find(|l| l.get("name").and_then(Value::as_str) == Some(relief_name.as_str()))
        .ok_or_else(|| anyhow!("{relief_name} layer missing"))?;
    Ok(SheetParts {
        cfg,
        els,
        frame,
        layers,
        relief,
    })
}

pub fn audit(
    name: &str,
    path: &Path,
    layout_name: &str,
    crs: &str,
    slug: &str,
    _dem_area: Option<&str>,
    scale: f64,
) -> Result<bool> {
    println!("\n== {} ({})", name, path.display());
    if !path.exists() {
        return Ok(check("project exists", false, ""));
    }
    let d = match read_project(path) {
        Ok(d) => d,
        Err(exc) => return Ok(check("project readable", false, &exc.to_string())),
    };
    let parts = match sheet_parts(&d, layout_name, slug) {
        Ok(p) => p,
        Err(exc) => return Ok(check("project structure", false, &exc.to_string())),
    };
    let SheetParts {
        cfg,
        els,
        frame,
        layers,
        relief,
    } = parts;

    let map_frame = frame.get("kind").and_then(|k| k.get("MapFrame"));
    let grid = map_frame.and_then(|m| m.get("grid"));
    let grid_val = grid.unwrap_or(&Value::Null);

    let mut texts: Vec<String> = Vec::new();
    for e in els {
        if let Some(kind) = e.get("kind").and_then(Value::as_object)
            && let Some(text_kind) = kind.get("Text")
        {
            texts.push(
                text_kind
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            );
        }
    }
    let all_text = texts.join("\n");

    let relief_name = cfg
        .get("layers")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .unwrap_or("");

    let dem_path = relief
        .get("raster")
        .and_then(|r| r.get("path"))
        .and_then(Value::as_str);
    let data = project_data_dir(&cfg, path, dem_path);
    let (dem_detail, dem_relative, resolved_exists) = match dem_path.filter(|p| !p.is_empty()) {
        Some(p) => {
            let is_rel = !Path::new(p).is_absolute();
            let joined = path.parent().unwrap_or_else(|| Path::new("")).join(p);
            (p, is_rel, joined.exists())
        }
        None => ("", false, false),
    };

    let mut results: Vec<bool> = Vec::new();

    let frame_scale = map_frame.and_then(|m| m.get("scale"));
    let scale_ok = frame_scale.map(|v| num_eq(v, scale)).unwrap_or(false);
    let scale_detail = frame_scale.map(py_str).unwrap_or_default();
    results.push(check("frame scale", scale_ok, &scale_detail));

    let color_ok = grid_val
        .get("color")
        .and_then(Value::as_array)
        .map(|arr| arr.len() >= 3 && (0..3).all(|i| num_eq(&arr[i], 27.0)))
        .unwrap_or(false);
    let grid_ok = color_ok
        && grid_val
            .get("step")
            .map(|v| num_eq(v, 1000.0))
            .unwrap_or(false);
    results.push(check("black 1 km grid", grid_ok, ""));

    let measured_ok = grid_val.get("kind").and_then(Value::as_str) == Some("measured")
        && grid_val.get("short").map(truthy).unwrap_or(false)
        && grid_val.get("labels").map(truthy).unwrap_or(false);
    results.push(check("measured, short, labelled", measured_ok, ""));

    let mgrs_off = !grid_val.get("mgrs").map(truthy).unwrap_or(false);
    results.push(check("MGRS off", mgrs_off, ""));

    let edges_ok = ["top", "bottom", "left", "right"].iter().all(|k| {
        grid_val
            .get("edges")
            .and_then(|e| e.get(*k))
            .map(truthy)
            .unwrap_or(false)
    });
    results.push(check("4 labelled edges", edges_ok, ""));

    let grid_crs_ok = grid_val.get("crs").and_then(Value::as_str) == Some(crs);
    let grid_crs_detail = grid_val
        .get("crs")
        .filter(|v| !v.is_null())
        .map(py_str)
        .unwrap_or_default();
    results.push(check("grid CRS", grid_crs_ok, &grid_crs_detail));

    results.push(check(
        "no GZD SQUARE in body",
        !all_text.contains("GZD SQUARE"),
        "",
    ));

    let hillshade_off = relief
        .get("transparency")
        .map(|v| num_eq(v, 100.0))
        .unwrap_or(false);
    results.push(check("hillshade off", hillshade_off, ""));

    let has_picture = els.iter().any(|e| {
        e.get("kind")
            .and_then(Value::as_object)
            .map(|k| k.contains_key("Picture"))
            .unwrap_or(false)
    });
    results.push(check("picture element", has_picture, ""));

    let grid_box_text = all_text.contains("READ RIGHT, THEN UP") && all_text.contains("SQUARE ID");
    results.push(check("grid-box instructions", grid_box_text, ""));

    let gm_text = cfg
        .get("declination")
        .and_then(|d| d.get("gm_text"))
        .and_then(Value::as_str)
        .unwrap_or("");
    results.push(check(
        "G-M text",
        contains_nonempty(&all_text, gm_text),
        gm_text,
    ));

    let lower_text = all_text.to_lowercase();
    results.push(check(
        "no datum warning text",
        !lower_text.contains("datum transformation"),
        "",
    ));

    let vector_sources_ok = layers.iter().all(|l| {
        let ds_source_none = match l.get("dataset") {
            None | Some(Value::Null) => true,
            Some(Value::Object(m)) => matches!(m.get("source"), None | Some(Value::Null)),
            Some(_) => true,
        };
        let layer_source_not_string = !matches!(l.get("source"), Some(Value::String(_)));
        ds_source_none && layer_source_not_string
    });
    results.push(check("vector sources embedded", vector_sources_ok, ""));

    let packaged_dem_ok = !dem_detail.is_empty()
        && dem_relative
        && dem_detail.ends_with("dem_wgs84.tif")
        && resolved_exists;
    results.push(check("packaged DEM path", packaged_dem_ok, dem_detail));

    let empty: Vec<String> = layers
        .iter()
        .filter_map(|l| {
            let n = l.get("name").and_then(Value::as_str)?;
            if n == relief_name {
                return None;
            }
            let has_features = l
                .get("dataset")
                .and_then(|d| d.get("features"))
                .map(truthy)
                .unwrap_or(false);
            if has_features {
                None
            } else {
                Some(n.to_string())
            }
        })
        .collect();
    results.push(check(
        "vector layers carry data",
        empty.is_empty(),
        &empty.join(", "),
    ));

    let legend = els.iter().find(|e| {
        e.get("kind")
            .and_then(Value::as_object)
            .map(|k| k.contains_key("Legend"))
            .unwrap_or(false)
    });
    let leg = legend
        .and_then(|e| e.get("kind"))
        .and_then(|k| k.get("Legend"));
    results.push(check("legend element", legend.is_some(), ""));

    let has_places = layers
        .iter()
        .any(|l| l.get("name").and_then(Value::as_str) == Some("Places"));
    if has_places {
        let excludes_places = leg
            .and_then(|g| g.get("exclude"))
            .map(|v| contains_str(v, "Places"))
            .unwrap_or(false);
        results.push(check("legend excludes Places", excludes_places, ""));
    }

    let has_peaks = layers
        .iter()
        .any(|l| l.get("name").and_then(Value::as_str) == Some("Peaks"));
    if has_peaks {
        let label_ok = leg
            .and_then(|g| g.get("labels"))
            .and_then(|l| l.get("Peaks"))
            .and_then(Value::as_str)
            == Some("Spot elevation");
        results.push(check("spot-elevation legend label", label_ok, ""));
    }

    let two_digits = texts.iter().filter(|t| two_digit_re().is_match(t)).count();
    let profile = cfg
        .get("sheet_profile")
        .and_then(Value::as_str)
        .unwrap_or("detail");
    let two_detail = format!("{two_digits} two-digit text elements");
    if profile == "full" {
        results.push(check(
            "interior grid ladder (full sheet)",
            two_digits >= 16,
            &two_detail,
        ));
    } else {
        results.push(check(
            "no interior grid ladder (detail crop)",
            two_digits == 0,
            &two_detail,
        ));
    }

    let corners = texts
        .iter()
        .filter(|t| t.contains('′') && t.contains('″') && corner_re().is_match(t))
        .count();
    let corner_labels = cfg
        .get("corner_labels")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let missing = corner_labels
        .iter()
        .filter(|c| match c.as_str() {
            Some(s) => !texts.iter().any(|t| t == s),
            None => true,
        })
        .count();
    results.push(check(
        "four corner DMS labels",
        corners == 4 && missing == 0,
        &format!("{corners} found, {missing} expected labels missing"),
    ));

    let geom = defaults::geometry_for(&cfg);
    let frame_geom = geom.get("frame");
    let gx = frame_geom
        .and_then(|f| f.get("x"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let gy = frame_geom
        .and_then(|f| f.get("y"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let gw = frame_geom
        .and_then(|f| f.get("w"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let gh = frame_geom
        .and_then(|f| f.get("h"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let ticks = els
        .iter()
        .filter(|e| is_graticule_tick(e, gx, gy, gw, gh))
        .count();
    let min_ticks = min_graticule_ticks(scale);
    results.push(check(
        "graticule neatline ticks",
        ticks >= min_ticks,
        &ticks.to_string(),
    ));

    let brand = cfg.get("brand").unwrap_or(&Value::Null);
    let mode = brand
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("public");
    if mode == "none" {
        let mut leaked: Vec<String> = Vec::new();
        if let Some(t) = brand.get("text").and_then(Value::as_str)
            && !t.is_empty()
            && all_text.contains(t)
        {
            leaked.push(t.to_string());
        }
        for m in ["public", "client"] {
            if let Some(t) = defaults::brand_text(m)
                && !t.is_empty()
                && all_text.contains(t)
            {
                leaked.push(t.to_string());
            }
        }
        let detail = if leaked.is_empty() {
            String::new()
        } else {
            format!("found {}", py_repr_strings(&leaked))
        };
        results.push(check(
            "no imprint (white-label)",
            leaked.is_empty(),
            &detail,
        ));
    } else {
        let brand_override = brand
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let text = brand_override
            .or_else(|| defaults::brand_text(mode))
            .unwrap_or("");
        results.push(check(
            &format!("imprint ({mode})"),
            contains_nonempty(&all_text, text),
            text,
        ));
    }

    if dem::terrain_family_for_audit(&cfg, &data)? == "copernicus" {
        results.push(check(
            "Copernicus licence notice",
            all_text.contains(defaults::COPERNICUS_NOTICE),
            "",
        ));
    }
    if let Some(note) = build::resolved_vertical_note(&cfg, &data)? {
        results.push(check(
            "vertical datum note",
            contains_nonempty(&all_text, &note),
            &note,
        ));
    }

    Ok(results.iter().all(|&x| x))
}

/// Directory holding the DEM metadata for a project. The packaged relief path
/// is relative to the project file and points at the data directory `build`
/// used, including a `--data-dir` override; fall back to the default directory
/// when the project has no relief raster path.
fn project_data_dir(cfg: &Value, project: &Path, dem_path: Option<&str>) -> PathBuf {
    if let Some(p) = dem_path.filter(|p| !p.is_empty()) {
        let joined = project.parent().unwrap_or_else(|| Path::new("")).join(p);
        if let Some(dir) = joined.parent().filter(|d| !d.as_os_str().is_empty()) {
            return config::data_dir(cfg, Some(dir));
        }
    }
    config::data_dir(cfg, None)
}

fn cfg_str<'a>(cfg: &'a Value, key: &str) -> Option<&'a str> {
    cfg.get(key).and_then(Value::as_str)
}

struct SheetRow {
    name: String,
    path: PathBuf,
    layout: String,
    crs: String,
    slug: String,
    dem_area: Option<String>,
    scale: f64,
}

pub fn verify_sheets(areas: &[String]) -> Result<bool> {
    let only: HashSet<&str> = areas.iter().map(String::as_str).collect();
    let slugs = config::all_slugs();
    if !only.is_empty() {
        let unknown: Vec<String> = only
            .iter()
            .filter(|slug| !slugs.iter().any(|s| s == **slug))
            .map(|s| (*s).to_string())
            .collect();
        if !unknown.is_empty() {
            let mut sorted = unknown;
            sorted.sort();
            bail!("unknown area slug(s): {}", sorted.join(", "));
        }
    }
    let mut rows: Vec<SheetRow> = Vec::new();
    for slug in slugs {
        if !only.is_empty() && !only.contains(slug.as_str()) {
            continue;
        }
        let cfg = config::load(&slug)?;
        if cfg.get("prototype").map(truthy).unwrap_or(false) {
            println!("\n== {slug}: prototype, not audited");
            continue;
        }
        let name = cfg_str(&cfg, "name").unwrap_or("").to_string();
        let project = cfg_str(&cfg, "project").unwrap_or("");
        let path = config::repo_root().join("projects").join(project);
        let layout = cfg_str(&cfg, "layout").unwrap_or("").to_string();
        let crs = cfg_str(&cfg, "crs").unwrap_or("").to_string();
        let dem_area = match cfg.get("data_area") {
            Some(v) => v.as_str().map(str::to_string),
            None => Some(slug.clone()),
        };
        let scale = cfg.get("scale").and_then(Value::as_f64).unwrap_or(50000.0);
        rows.push(SheetRow {
            name,
            path,
            layout,
            crs,
            slug,
            dem_area,
            scale,
        });
    }

    let mut results: Vec<bool> = Vec::with_capacity(rows.len());
    for row in &rows {
        let ok = match audit(
            &row.name,
            &row.path,
            &row.layout,
            &row.crs,
            &row.slug,
            row.dem_area.as_deref(),
            row.scale,
        ) {
            Ok(ok) => ok,
            Err(exc) => {
                println!("  FAIL  audit error: {exc}");
                false
            }
        };
        results.push(ok);
    }
    let passed = results.iter().filter(|&&b| b).count();
    println!("\n{}/{} sheets passed", passed, results.len());
    Ok(!results.is_empty() && results.iter().all(|&b| b))
}

fn format_range_unified(start: usize, stop: usize) -> String {
    let mut beginning = start + 1;
    let length = stop - start;
    if length == 1 {
        return beginning.to_string();
    }
    if length == 0 {
        beginning -= 1;
    }
    format!("{beginning},{length}")
}

fn unified_diff(old: &[String], new: &[String]) -> Vec<String> {
    #[derive(Clone, Copy)]
    enum Op {
        Eq,
        Del(usize),
        Ins(usize),
    }

    let n = old.len();
    let m = new.len();
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in 1..=n {
        for j in 1..=m {
            dp[i][j] = if old[i - 1] == new[j - 1] {
                dp[i - 1][j - 1] + 1
            } else {
                dp[i - 1][j].max(dp[i][j - 1])
            };
        }
    }
    let mut rev: Vec<Op> = Vec::new();
    let (mut i, mut j) = (n, m);
    while i > 0 || j > 0 {
        if i > 0 && j > 0 && old[i - 1] == new[j - 1] {
            rev.push(Op::Eq);
            i -= 1;
            j -= 1;
        } else if j > 0 && (i == 0 || dp[i][j - 1] >= dp[i - 1][j]) {
            rev.push(Op::Ins(j - 1));
            j -= 1;
        } else {
            rev.push(Op::Del(i - 1));
            i -= 1;
        }
    }
    rev.reverse();
    let ops = rev;

    let mut hunks: Vec<String> = Vec::new();
    let mut idx = 0usize;
    let mut old_pos = 0usize;
    let mut new_pos = 0usize;
    while idx < ops.len() {
        match ops[idx] {
            Op::Eq => {
                old_pos += 1;
                new_pos += 1;
                idx += 1;
            }
            _ => {
                let start_old = old_pos;
                let start_new = new_pos;
                let mut end = idx;
                let mut old_len = 0usize;
                let mut new_len = 0usize;
                while end < ops.len() {
                    match ops[end] {
                        Op::Eq => break,
                        Op::Del(_) => {
                            old_len += 1;
                            end += 1;
                        }
                        Op::Ins(_) => {
                            new_len += 1;
                            end += 1;
                        }
                    }
                }
                let header = format!(
                    "@@ -{} +{} @@",
                    format_range_unified(start_old, start_old + old_len),
                    format_range_unified(start_new, start_new + new_len)
                );
                hunks.push(header);
                for op in &ops[idx..end] {
                    match *op {
                        Op::Del(oi) => hunks.push(format!("-{}", old[oi])),
                        Op::Ins(ni) => hunks.push(format!("+{}", new[ni])),
                        Op::Eq => {}
                    }
                }
                old_pos += old_len;
                new_pos += new_len;
                idx = end;
            }
        }
    }
    if hunks.is_empty() {
        return Vec::new();
    }
    let mut out = vec!["---".to_string(), "+++".to_string()];
    out.extend(hunks);
    out
}

pub fn verify_pipeline_commands() -> Result<bool> {
    let mut ok = true;
    let fixtures = config::repo_root().join("tests").join("fixtures");
    for slug in config::all_slugs() {
        let cfg = config::load(&slug)?;
        if cfg.get("prototype").map(truthy).unwrap_or(false) {
            println!("  SKIP  {slug}: prototype, no golden fixture");
            continue;
        }
        let data = config::data_dir(&cfg, None);
        let cmds = build::build(&slug, None, None, None, true)?;
        let cmds = build::normalize_commands(&cmds, &cfg, &data);
        let fixture_path = fixtures.join(format!("{slug}_commands.txt"));
        if !fixture_path.exists() {
            let rel = fixture_path
                .strip_prefix(config::repo_root())
                .unwrap_or(&fixture_path);
            println!("  FAIL  {slug}: missing golden fixture {}", rel.display());
            ok = false;
            continue;
        }
        let text = std::fs::read_to_string(&fixture_path)?;
        let fixture: Vec<String> = text.lines().map(str::to_string).collect();
        let good = cmds == fixture;
        ok &= good;
        if good {
            println!("  PASS  {slug}: {} commands", cmds.len());
        } else {
            println!(
                "  FAIL  {slug}: {} commands (fixture has {})",
                cmds.len(),
                fixture.len()
            );
            for line in unified_diff(&fixture, &cmds).into_iter().take(40) {
                println!("{line}");
            }
        }
    }
    println!("\ncommands: {}", if ok { "all match" } else { "MISMATCH" });
    Ok(ok)
}

pub fn summarize(d: &Value, layout_name: Option<&str>) -> Result<Value> {
    let layouts = d
        .get("layouts")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let named: Vec<&Value> = layouts
        .iter()
        .filter(|x| truthy(x.get("name").unwrap_or(&Value::Null)))
        .collect();
    if named.is_empty() {
        bail!("project has no named layout");
    }
    let lay = named
        .iter()
        .copied()
        .find(|x| {
            layout_name
                .map(|ln| x.get("name").and_then(Value::as_str) == Some(ln))
                .unwrap_or(false)
        })
        .unwrap_or(named[0]);
    let maps = d
        .get("maps")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if maps.is_empty() {
        bail!("project has no map");
    }

    let mut elements: Vec<Value> = Vec::new();
    let lay_elements = lay
        .get("elements")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    for original in lay_elements {
        let mut e = original.clone();
        let kind = e
            .get_mut("kind")
            .and_then(Value::as_object_mut)
            .and_then(|k| k.values_mut().next())
            .ok_or_else(|| anyhow!("layout element has no kind"))?;
        if let Some(kind_map) = kind.as_object_mut() {
            if kind_map.contains_key("image") {
                let image = kind_map.remove("image").unwrap_or(Value::Null);
                let b64 = image
                    .as_str()
                    .ok_or_else(|| anyhow!("image is not a string"))?;
                let cleaned: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(cleaned.as_bytes())
                    .or_else(|_| {
                        base64::engine::general_purpose::STANDARD_NO_PAD
                            .decode(cleaned.trim_end_matches('=').as_bytes())
                    })
                    .map_err(|err| anyhow!("invalid base64 image: {err}"))?;
                let mut hasher = Sha256::new();
                hasher.update(&decoded);
                let digest = format!("{:x}", hasher.finalize());
                kind_map.insert("image_sha256".to_string(), Value::String(digest));
            }
            let _ = kind_map.remove("source");
        }
        elements.push(e);
    }

    let map0_layers = maps[0]
        .get("layers")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let empty_value = Value::Object(Map::new());
    let mut layer_order: Vec<Value> = Vec::new();
    let mut layers_out: Vec<Value> = Vec::new();
    for l in map0_layers {
        let name = l.get("name").cloned().unwrap_or(Value::Null);
        layer_order.push(name.clone());

        let ds_owned = l.get("dataset").cloned().unwrap_or(Value::Null);
        let ds = if truthy(&ds_owned) {
            &ds_owned
        } else {
            &empty_value
        };
        let labels_owned = l.get("labels").cloned().unwrap_or(Value::Null);
        let labels = if truthy(&labels_owned) {
            &labels_owned
        } else {
            &empty_value
        };
        let labels_field = if labels.get("enabled").map(truthy).unwrap_or(false) {
            labels_owned.clone()
        } else {
            Value::Null
        };

        let raster_path = l
            .get("raster")
            .and_then(|r| r.get("path"))
            .cloned()
            .unwrap_or(Value::Null);
        let feature_count = ds
            .get("features")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        let mut fields: Vec<String> = ds
            .get("fields")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|f| f.get("name").and_then(Value::as_str).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        fields.sort();

        let mut obj = Map::new();
        obj.insert("name".to_string(), name);
        obj.insert(
            "transparency".to_string(),
            l.get("transparency").cloned().unwrap_or(Value::Null),
        );
        obj.insert(
            "reference_scale".to_string(),
            l.get("reference_scale").cloned().unwrap_or(Value::Null),
        );
        obj.insert(
            "renderer".to_string(),
            l.get("renderer").cloned().unwrap_or(Value::Null),
        );
        obj.insert(
            "line_strokes".to_string(),
            l.get("line_strokes").cloned().unwrap_or(Value::Null),
        );
        obj.insert("labels".to_string(), labels_field);
        obj.insert("raster_path".to_string(), raster_path);
        obj.insert(
            "dataset_source".to_string(),
            ds.get("source").cloned().unwrap_or(Value::Null),
        );
        obj.insert(
            "geometry_type".to_string(),
            ds.get("geometry_type").cloned().unwrap_or(Value::Null),
        );
        obj.insert("feature_count".to_string(), Value::from(feature_count));
        obj.insert(
            "fields".to_string(),
            Value::Array(fields.into_iter().map(Value::String).collect()),
        );
        layers_out.push(Value::Object(obj));
    }

    let layout_names: Vec<Value> = layouts
        .iter()
        .map(|x| x.get("name").cloned().unwrap_or(Value::Null))
        .collect();

    let mut out = Map::new();
    out.insert(
        "crs".to_string(),
        d.get("coordinate_system").cloned().unwrap_or(Value::Null),
    );
    out.insert("layer_order".to_string(), Value::Array(layer_order));
    out.insert("layers".to_string(), Value::Array(layers_out));
    out.insert("layout_names".to_string(), Value::Array(layout_names));
    out.insert("elements".to_string(), Value::Array(elements));
    Ok(Value::Object(out))
}

pub fn verify_pipeline_project(
    area: &str,
    project: &Path,
    reference: Option<&Path>,
) -> Result<bool> {
    let cfg = config::load(area)?;
    let name = cfg_str(&cfg, "name").unwrap_or("");
    let layout = cfg_str(&cfg, "layout").unwrap_or("");
    let crs = cfg_str(&cfg, "crs").unwrap_or("");
    let dem_area = match cfg.get("data_area") {
        Some(v) => v.as_str().map(str::to_string),
        None => Some(area.to_string()),
    };
    let scale = cfg.get("scale").and_then(Value::as_f64).unwrap_or(50000.0);
    let mut good = audit(name, project, layout, crs, area, dem_area.as_deref(), scale)?;
    if let Some(reference) = reference {
        let summaries = (|| -> Result<(Value, Value)> {
            let d_new = read_project(project)?;
            let a = summarize(&d_new, Some(layout))?;
            let d_ref = read_project(reference)?;
            let b = summarize(&d_ref, Some(layout))?;
            Ok((a, b))
        })();
        match summaries {
            Err(exc) => {
                println!("\nstructural diff unavailable: {exc}");
                return Ok(false);
            }
            Ok((a, b)) => {
                let diffs = structural_diff_keys(&a, &b);
                let status = if diffs.is_empty() {
                    "identical".to_string()
                } else {
                    format!("differ in {}", py_repr_strings(&diffs))
                };
                println!("\nstructural diff vs {}: {}", reference.display(), status);
                if !diffs.is_empty() {
                    if let (Some(ao), Some(bo)) = (a.as_object(), b.as_object()) {
                        for k in &diffs {
                            let av = ao.get(k).unwrap_or(&Value::Null);
                            let bv = bo.get(k).unwrap_or(&Value::Null);
                            let astr = truncate_chars(&py_str(av), 160);
                            let bstr = truncate_chars(&py_str(bv), 160);
                            println!("  {k}: new={astr}  ref={bstr}");
                        }
                    }
                    good = false;
                }
            }
        }
    }
    Ok(good)
}

pub fn write_fixture(area: &str, out: Option<&Path>) -> Result<()> {
    let cfg = config::load(area)?;
    let cmds = build::build(area, None, None, None, true)?;
    let data = config::data_dir(&cfg, None);
    let normalized = build::normalize_commands(&cmds, &cfg, &data);
    let path = match out {
        Some(p) => p.to_path_buf(),
        None => config::repo_root()
            .join("tests")
            .join("fixtures")
            .join(format!("{area}_commands.txt")),
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let content = if normalized.is_empty() {
        String::new()
    } else {
        format!("{}\n", normalized.join("\n"))
    };
    atomic_write(&path, content)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn project_data_dir_follows_override_relief_path() {
        let cfg = json!({"slug": "white_sands", "data_area": "white_sands"});
        let base = std::env::temp_dir().join(format!(
            "landnav-verify-data-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let override_dir = base.join("override");
        let project = base.join("projects").join("sheet.rgis");
        std::fs::create_dir_all(&override_dir).unwrap();
        std::fs::create_dir_all(project.parent().unwrap()).unwrap();
        let got = project_data_dir(&cfg, &project, Some("../override/dem_wgs84.tif"));
        assert_eq!(got, config::data_dir(&cfg, Some(&override_dir)));
        let fallback = project_data_dir(&cfg, &project, None);
        assert_eq!(fallback, config::data_dir(&cfg, None));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn tick_filter_excludes_grid_box_and_scales_for_24k() {
        let v_div =
            json!({"x": 44.0, "y": 296.0, "w": 0.01, "h": 17.0, "kind": {"Line": {"width": 0.4}}});
        let h_div =
            json!({"x": 20.0, "y": 304.5, "w": 48.0, "h": 0.01, "kind": {"Line": {"width": 0.4}}});
        assert!(!is_graticule_tick(&v_div, 20.0, 22.0, 200.0, 240.0));
        assert!(!is_graticule_tick(&h_div, 20.0, 22.0, 200.0, 240.0));

        let top_tick =
            json!({"x": 80.0, "y": 22.0, "w": 0.01, "h": 1.8, "kind": {"Line": {"width": 0.4}}});
        let left_tick =
            json!({"x": 20.0, "y": 100.0, "w": 1.8, "h": 0.01, "kind": {"Line": {"width": 0.4}}});
        assert!(is_graticule_tick(&top_tick, 20.0, 22.0, 200.0, 240.0));
        assert!(is_graticule_tick(&left_tick, 20.0, 22.0, 200.0, 240.0));

        assert_eq!(min_graticule_ticks(50_000.0), 16);
        assert_eq!(min_graticule_ticks(25_000.0), 8);
        assert_eq!(min_graticule_ticks(24_000.0), 7);
        assert!(!contains_nonempty("some collar text", ""));
        assert!(contains_nonempty("G-M ANGLE 5.0° W", "G-M ANGLE 5.0° W"));
        let a = json!({"x": 1});
        let b = json!({"x": 1, "y": 2});
        assert_eq!(structural_diff_keys(&a, &b), vec!["y".to_string()]);
        assert_eq!(structural_diff_keys(&b, &a), vec!["y".to_string()]);
    }
}

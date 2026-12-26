//! Build any landnav sheet from ``areas/<slug>.json``.
//!
//! The RustGIS command stream is assembled from the shared standards in
//! `defaults` plus the area config; no per-area branching lives here.
use crate::cartography::{self, EmitFn, Kwargs, PyNum};
use crate::config;
use crate::defaults;
use crate::dem;
use crate::util::{atomic_write, py_json_dumps, py_repr_strings, truthy};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

fn s(v: &str) -> Value {
    Value::String(v.to_string())
}

fn obj(pairs: Vec<(&str, Value)>) -> Kwargs {
    let mut m = Kwargs::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    m
}

fn merge_into(dst: &mut Kwargs, src: &Kwargs) {
    for (k, v) in src {
        dst.insert(k.clone(), v.clone());
    }
}

fn value_obj(v: &Value) -> Kwargs {
    v.as_object().cloned().unwrap_or_default()
}

fn field(v: &Value, key: &str) -> Value {
    v.get(key).cloned().unwrap_or(Value::Null)
}

fn field_obj(v: &Value, key: &str) -> Kwargs {
    v.get(key).map(value_obj).unwrap_or_default()
}

/// Python int + int / float + int semantics, preserving the JSON number type.
fn py_add_int(v: &Value, n: i64) -> Value {
    match v {
        Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                Value::from(i + n)
            } else if let Some(u) = num.as_u64() {
                Value::from(u as i64 + n)
            } else if let Some(f) = num.as_f64() {
                Value::from(f + n as f64)
            } else {
                Value::from(n)
            }
        }
        _ => Value::from(n),
    }
}

/// Python int/float + float semantics (result is always a float).
fn py_add_float(v: &Value, f: f64) -> Value {
    Value::from(v.as_f64().unwrap_or(0.0) + f)
}

fn scale_value(cfg: &Value) -> Value {
    cfg.get("scale")
        .cloned()
        .unwrap_or_else(|| Value::from(defaults::SCALE as i64))
}

// ---------------------------------------------------------------- project

pub fn emit_project(c: &mut EmitFn<'_>, cfg: &Value, d: &Path) {
    c("project.new", obj(vec![("name", field(cfg, "name"))]));

    c(
        "project.coordinateSystem",
        obj(vec![
            ("crs", field(cfg, "crs")),
            ("fromFirstLayer", Value::Bool(false)),
        ]),
    );

    if let Some(basemap) = cfg.get("basemap")
        && truthy(basemap)
        && let Some(map) = basemap.as_object()
    {
        c("map.basemap", map.clone());
    }

    let layers: Vec<Value> = cfg
        .get("layers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for pair in &layers {
        if let Some(arr) = pair.as_array()
            && arr.len() >= 2
        {
            let filename = arr[1].as_str().unwrap_or("");
            let path = d.join(filename);
            c(
                "layer.addData",
                obj(vec![
                    ("path", Value::String(path.to_string_lossy().into_owned())),
                    ("name", arr[0].clone()),
                ]),
            );
        }
    }

    let scale = scale_value(cfg);
    let relief_name = layers
        .first()
        .and_then(|p| p.get(0))
        .cloned()
        .unwrap_or_else(|| s("Relief"));
    let relief_cfg = cfg.get("relief").cloned().unwrap_or(Value::Null);
    let shadow = relief_cfg
        .get("shadow")
        .cloned()
        .unwrap_or_else(|| Value::from(0.18));
    let ambient = relief_cfg
        .get("ambient")
        .cloned()
        .unwrap_or_else(|| Value::from(0.5));
    let relief = defaults::relief_defaults();
    c(
        "raster.symbology",
        obj(vec![
            ("layer", relief_name.clone()),
            ("type", field(&relief, "type")),
            ("ramp", field(&relief, "ramp")),
            ("shadow", shadow),
            ("ambient", ambient),
            ("balanced", field(&relief, "balanced")),
            ("grey", field(&relief, "grey")),
        ]),
    );
    c(
        "layer.transparency",
        obj(vec![
            ("layer", relief_name),
            ("value", field(&relief, "transparency")),
        ]),
    );

    let style_order: Vec<Value> = match cfg.get("style_order") {
        Some(v) if truthy(v) => v.as_array().cloned().unwrap_or_default(),
        _ => layers
            .iter()
            .skip(1)
            .filter_map(|p| p.get(0).cloned())
            .collect(),
    };
    let style_defaults = defaults::style_defaults();
    let style_cfg = field_obj(cfg, "style");
    for name_val in style_order {
        let name = name_val.as_str().unwrap_or("");
        let overrides = style_cfg
            .get(name)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let base = style_defaults
            .get(name)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut commands: Vec<(String, Kwargs)> = Vec::new();
        for (cmd, kw) in &base {
            commands.push((cmd.clone(), kw.as_object().cloned().unwrap_or_default()));
        }
        for (cmd, kw) in &overrides {
            if !base.contains_key(cmd) {
                commands.push((cmd.clone(), kw.as_object().cloned().unwrap_or_default()));
            }
        }
        for (cmd, kw) in commands {
            let mut merged = kw;
            if let Some(ov) = overrides.get(&cmd).and_then(Value::as_object) {
                for (k, v) in ov {
                    if k != "layer" {
                        merged.insert(k.clone(), v.clone());
                    }
                }
            }
            let mut m = Kwargs::new();
            m.insert("layer".into(), name_val.clone());
            merge_into(&mut m, &merged);
            c(&cmd, m);
        }
    }

    for pair in layers.iter().skip(2) {
        if let Some(name) = pair.get(0).cloned() {
            c(
                "layer.referenceScale",
                obj(vec![("layer", name), ("scale", scale.clone())]),
            );
        }
    }

    let labels = field_obj(cfg, "labels");
    let profile_name = cfg
        .get("label_profile")
        .and_then(Value::as_str)
        .unwrap_or("classic");
    let profile = defaults::label_profile(profile_name);
    let profile_halo = profile.get("halo").cloned().unwrap_or_else(|| json!({}));
    let profile_labels = profile.get("labels").cloned().unwrap_or_else(|| json!({}));
    let label_classes = cfg
        .get("label_classes")
        .cloned()
        .unwrap_or_else(|| json!({}));
    for (layer, spec) in &labels {
        let label_defaults = profile_labels
            .get(layer)
            .cloned()
            .unwrap_or_else(|| json!({}));
        let mut st = value_obj(&label_defaults);
        if let Some(over) = spec.as_object() {
            for (k, v) in over {
                st.insert(k.clone(), v.clone());
            }
        }
        c(
            "labels.enable",
            obj(vec![("layer", s(layer)), ("on", Value::Bool(true))]),
        );
        let mut field_kw = Kwargs::new();
        field_kw.insert("layer".into(), s(layer));
        field_kw.insert(
            "field".into(),
            st.get("field").cloned().unwrap_or(Value::Null),
        );
        c("labels.field", field_kw);
        emit_label_style(c, layer, &st, &profile_halo, None);
        emit_label_placement(c, layer, &st, None);
        // RustGIS draws labels only where scale denominator <= min ("out
        // beyond") and >= max ("in beyond"). min 70000 with no max keeps
        // labels visible at 1:70,000 and more zoomed-in scales, including
        // 1:50,000 and 1:24,000.
        c(
            "labels.scaleRange",
            obj(vec![
                ("layer", s(layer)),
                ("min", Value::from(70000i64)),
                ("max", Value::Null),
            ]),
        );
        if let Some(items) = label_classes.get(layer).and_then(Value::as_array) {
            for item in items {
                let item_obj = item.as_object().cloned().unwrap_or_default();
                let cls = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mut cst = st.clone();
                for (k, v) in &item_obj {
                    cst.insert(k.clone(), v.clone());
                }
                let mut add = Kwargs::new();
                add.insert("layer".into(), s(layer));
                add.insert("name".into(), s(&cls));
                if let Some(wherev) = item.get("where").filter(|v| truthy(v)) {
                    add.insert("where".into(), wherev.clone());
                }
                c("labels.class.add", add);
                let mut fkw = Kwargs::new();
                fkw.insert("layer".into(), s(layer));
                fkw.insert("class".into(), s(&cls));
                fkw.insert(
                    "field".into(),
                    cst.get("field").cloned().unwrap_or(Value::Null),
                );
                c("labels.field", fkw);
                emit_label_style(c, layer, &cst, &profile_halo, Some(&cls));
                emit_label_placement(c, layer, &cst, Some(&cls));
                c(
                    "labels.scaleRange",
                    obj(vec![
                        ("layer", s(layer)),
                        ("class", s(&cls)),
                        ("min", Value::from(70000i64)),
                        ("max", Value::Null),
                    ]),
                );
            }
        }
        if label_classes
            .get(layer)
            .and_then(Value::as_array)
            .map(|a| !a.is_empty())
            .unwrap_or(false)
        {
            c(
                "labels.class.update",
                obj(vec![("layer", s(layer)), ("visible", Value::Bool(false))]),
            );
        }
    }
}

const LABEL_STYLE_KEYS: [&str; 7] = [
    "font",
    "spacing",
    "stretch",
    "background",
    "wrapChar",
    "wrapLength",
    "lineAlign",
];
const LABEL_PLACEMENT_KEYS: [&str; 13] = [
    "offset",
    "overrun",
    "otherPositions",
    "stack",
    "minSize",
    "fit",
    "abbreviations",
    "weight",
    "obstacleWeight",
    "clearance",
    "removeDuplicates",
    "callout",
    "guide",
];

fn emit_label_style(
    c: &mut EmitFn<'_>,
    layer: &str,
    st: &Kwargs,
    profile_halo: &Value,
    cls: Option<&str>,
) {
    let mut style = Kwargs::new();
    style.insert("layer".into(), s(layer));
    if let Some(cls) = cls {
        style.insert("class".into(), s(cls));
    }
    style.insert(
        "size".into(),
        st.get("size").cloned().unwrap_or(Value::Null),
    );
    style.insert(
        "color".into(),
        st.get("color").cloned().unwrap_or(Value::Null),
    );
    style.insert(
        "halo".into(),
        st.get("halo")
            .cloned()
            .unwrap_or_else(|| field(profile_halo, "halo")),
    );
    style.insert(
        "haloColor".into(),
        st.get("haloColor")
            .cloned()
            .unwrap_or_else(|| field(profile_halo, "haloColor")),
    );
    style.insert(
        "haloWidth".into(),
        st.get("haloWidth")
            .cloned()
            .unwrap_or_else(|| field(profile_halo, "haloWidth")),
    );
    if st.get("bold").map(truthy).unwrap_or(false) {
        style.insert("bold".into(), Value::Bool(true));
    }
    if st.get("italic").map(truthy).unwrap_or(false) {
        style.insert("italic".into(), Value::Bool(true));
    }
    for key in LABEL_STYLE_KEYS {
        if let Some(v) = st.get(key).filter(|v| !v.is_null()) {
            if key == "font" && !truthy(v) {
                continue;
            }
            style.insert(key.to_string(), v.clone());
        }
    }
    c("labels.style", style);
}

fn emit_label_placement(c: &mut EmitFn<'_>, layer: &str, st: &Kwargs, cls: Option<&str>) {
    let extra: Vec<&str> = LABEL_PLACEMENT_KEYS
        .iter()
        .copied()
        .filter(|k| st.get(*k).map(|v| !v.is_null()).unwrap_or(false))
        .collect();
    let has_repeat = st.get("repeat").map(truthy).unwrap_or(false);
    let has_line_offset = st.get("lineOffset").map(|v| !v.is_null()).unwrap_or(false);
    if !st.get("placement").map(truthy).unwrap_or(false)
        && extra.is_empty()
        && !has_repeat
        && !has_line_offset
    {
        return;
    }
    let mut placement = Kwargs::new();
    placement.insert("layer".into(), s(layer));
    if let Some(cls) = cls {
        placement.insert("class".into(), s(cls));
    }
    if let Some(position) = st.get("placement").filter(|v| truthy(v)) {
        placement.insert("position".into(), position.clone());
    }
    if has_repeat {
        placement.insert(
            "repeat".into(),
            st.get("repeat").cloned().unwrap_or(Value::Null),
        );
        let line_offset = if has_line_offset {
            st.get("lineOffset").cloned().unwrap_or(Value::Null)
        } else {
            Value::from(1i64)
        };
        placement.insert("lineOffset".into(), line_offset);
    } else if has_line_offset {
        placement.insert(
            "lineOffset".into(),
            st.get("lineOffset").cloned().unwrap_or(Value::Null),
        );
    }
    for key in LABEL_PLACEMENT_KEYS {
        if let Some(v) = st.get(key).filter(|v| !v.is_null()) {
            placement.insert(key.to_string(), v.clone());
        }
    }
    c("labels.placement", placement);
}

pub fn emit_layout(c: &mut EmitFn<'_>, cfg: &Value, d: &Path) -> Result<()> {
    let lay_val = field(cfg, "layout");
    let lay = lay_val.as_str().unwrap_or("").to_string();
    let geom = defaults::geometry_for(cfg);
    let center = cfg.get("center").cloned().unwrap_or(Value::Null);
    let ce_val = field(&center, "e");
    let cn_val = field(&center, "n");
    let lon_val = field(&center, "lon");
    let lat_val = field(&center, "lat");
    let ce_num = PyNum::from_value(&ce_val);
    let cn_num = PyNum::from_value(&cn_val);
    let crs = field(cfg, "crs");
    let crs_str = crs.as_str().unwrap_or("").to_string();
    let scale = scale_value(cfg);
    let scale_f64 = scale.as_f64().unwrap_or(defaults::SCALE);

    // layout.new: name then the page geometry keys
    {
        let mut m = Kwargs::new();
        m.insert("name".into(), lay_val.clone());
        merge_into(&mut m, &field_obj(&geom, "page"));
        c("layout.new", m);
    }
    c(
        "layout.page",
        obj(vec![
            ("layout", lay_val.clone()),
            ("color", field(cfg, "page_color")),
        ]),
    );
    {
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        merge_into(&mut m, &field_obj(&geom, "frame"));
        c("layout.addFrame", m);
    }
    c(
        "layout.update",
        obj(vec![
            ("layout", lay_val.clone()),
            ("element", Value::from(1i64)),
            ("scale", scale.clone()),
            (
                "center",
                Value::Array(vec![lon_val.clone(), lat_val.clone()]),
            ),
        ]),
    );

    let inset = cfg.get("inset").cloned().unwrap_or(Value::Null);
    let has_inset = truthy(&inset);
    if has_inset {
        let ins = value_obj(&inset);
        c(
            "layout.addFrame",
            obj(vec![
                ("layout", lay_val.clone()),
                ("x", ins.get("x").cloned().unwrap_or(Value::Null)),
                ("y", ins.get("y").cloned().unwrap_or(Value::Null)),
                ("w", ins.get("w").cloned().unwrap_or(Value::Null)),
                ("h", ins.get("h").cloned().unwrap_or(Value::Null)),
            ]),
        );
        c(
            "layout.update",
            obj(vec![
                ("layout", lay_val.clone()),
                ("element", Value::from(2i64)),
                ("scale", ins.get("scale").cloned().unwrap_or(Value::Null)),
                (
                    "center",
                    Value::Array(vec![
                        ins.get("lon").cloned().unwrap_or(Value::Null),
                        ins.get("lat").cloned().unwrap_or(Value::Null),
                    ]),
                ),
            ]),
        );
    }

    // grid element: std.GRID with crs replaced
    {
        let mut grid = defaults::grid_defaults();
        if let Some(gm) = grid.as_object_mut() {
            gm.insert("crs".into(), crs.clone());
        }
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        merge_into(&mut m, &value_obj(&grid));
        c("layout.addElement", m);
    }
    {
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        merge_into(&mut m, &field_obj(&geom, "neataline"));
        c("layout.addElement", m);
    }

    if has_inset {
        let ins = value_obj(&inset);
        c(
            "layout.addElement",
            obj(vec![
                ("layout", lay_val.clone()),
                ("kind", s("rectangle")),
                ("x", ins.get("x").cloned().unwrap_or(Value::Null)),
                ("y", ins.get("y").cloned().unwrap_or(Value::Null)),
                ("w", ins.get("w").cloned().unwrap_or(Value::Null)),
                ("h", ins.get("h").cloned().unwrap_or(Value::Null)),
                ("fill", s("#FFFFFF00")),
                ("outline", s("#222222")),
                ("width", Value::from(0.8)),
            ]),
        );
        let y_val = ins.get("y").cloned().unwrap_or(Value::Null);
        c(
            "layout.addElement",
            obj(vec![
                ("layout", lay_val.clone()),
                ("kind", s("text")),
                ("text", ins.get("title").cloned().unwrap_or(Value::Null)),
                ("x", ins.get("x").cloned().unwrap_or(Value::Null)),
                ("y", py_add_int(&y_val, -6)),
                ("w", ins.get("w").cloned().unwrap_or(Value::Null)),
                ("h", Value::from(5i64)),
                ("size", Value::from(6i64)),
                ("bold", Value::Bool(true)),
                ("align", s("center")),
                ("color", s("#1B1B1B")),
                (
                    "background",
                    Value::Object(obj(vec![("fill", s("#FFFFFF"))])),
                ),
            ]),
        );
    }

    let frame_geo = geom.get("frame_geo").and_then(parse_f64_array4);
    let frame_center = geom.get("frame_center").and_then(parse_f64_array2);
    cartography::add_graticule_ticks(
        &mut *c,
        &lay,
        ce_num,
        cn_num,
        &crs_str,
        scale_f64 / 1000.0,
        frame_geo,
        frame_center,
    )?;
    let corners = cfg
        .get("corner_labels")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    cartography::add_corner_labels(&mut *c, &lay, &corners, geom.get("corner_positions"))?;
    let sheet_profile = cfg
        .get("sheet_profile")
        .and_then(Value::as_str)
        .unwrap_or("detail");
    if sheet_profile == "full" {
        cartography::add_grid_ladder(
            &mut *c,
            &lay,
            ce_num,
            cn_num,
            scale_f64 / 1000.0,
            frame_geo,
            frame_center,
        );
    }

    let title_x = match cfg.get("title_x") {
        Some(v) if !v.is_null() => v.clone(),
        _ => field(&geom, "title_x"),
    };
    let title_w = match cfg.get("title_w") {
        Some(v) if !v.is_null() => v.clone(),
        _ => field(&geom, "title_w"),
    };
    c(
        "layout.addElement",
        obj(vec![
            ("layout", lay_val.clone()),
            ("kind", s("text")),
            ("text", field(cfg, "title")),
            ("x", title_x),
            ("y", Value::from(5i64)),
            ("w", title_w),
            ("h", Value::from(11i64)),
            ("size", field(cfg, "title_size")),
            ("bold", Value::Bool(true)),
            ("align", s("center")),
            ("font", s("serif")),
            ("color", field(cfg, "title_color")),
        ]),
    );
    {
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        m.insert("kind".into(), s("text"));
        m.insert("text".into(), field(cfg, "subtitle"));
        merge_into(&mut m, &field_obj(&geom, "subtitle"));
        m.insert("align".into(), s("center"));
        m.insert("color".into(), s("#333333"));
        c("layout.addElement", m);
    }

    if let Some(adv) = cfg.get("adventure")
        && truthy(adv)
    {
        if let Some(tunnels) = adv.get("tunnels").and_then(Value::as_array) {
            for tunnel in tunnels {
                if let Some(a) = tunnel.as_array()
                    && a.len() >= 5
                {
                    c(
                        "layout.addElement",
                        obj(vec![
                            ("layout", lay_val.clone()),
                            ("kind", s("line")),
                            ("x", a[0].clone()),
                            ("y", a[1].clone()),
                            ("w", a[2].clone()),
                            ("h", a[3].clone()),
                            ("dir", a[4].clone()),
                            ("color", s("#8B0000")),
                            ("width", Value::from(0.9)),
                            (
                                "dash",
                                Value::Array(vec![Value::from(2i64), Value::from(1i64)]),
                            ),
                        ]),
                    );
                }
            }
        }
        if let Some(marks) = adv.get("marks").and_then(Value::as_array) {
            for mark in marks {
                if let Some(a) = mark.as_array()
                    && a.len() >= 4
                {
                    let x = &a[0];
                    let y = &a[1];
                    c(
                        "layout.addElement",
                        obj(vec![
                            ("layout", lay_val.clone()),
                            ("kind", s("text")),
                            ("text", a[2].clone()),
                            ("x", x.clone()),
                            ("y", y.clone()),
                            ("w", Value::from(8i64)),
                            ("h", Value::from(8i64)),
                            ("size", Value::from(12i64)),
                            ("bold", Value::Bool(true)),
                            ("color", s("#8B0000")),
                        ]),
                    );
                    c(
                        "layout.addElement",
                        obj(vec![
                            ("layout", lay_val.clone()),
                            ("kind", s("text")),
                            ("text", a[3].clone()),
                            ("x", py_add_int(x, 8)),
                            ("y", py_add_int(y, 1)),
                            ("w", Value::from(56i64)),
                            ("h", Value::from(4i64)),
                            ("size", Value::from(6.5)),
                            ("bold", Value::Bool(true)),
                            ("color", s("#6B0000")),
                        ]),
                    );
                }
            }
        }
        c(
            "layout.addElement",
            obj(vec![
                ("layout", lay_val.clone()),
                ("kind", s("text")),
                ("text", field(adv, "warning")),
                ("x", Value::from(20i64)),
                ("y", Value::from(25i64)),
                ("w", Value::from(200i64)),
                ("h", Value::from(4i64)),
                ("size", Value::from(6i64)),
                ("bold", Value::Bool(true)),
                ("align", s("center")),
                ("color", s("#8B0000")),
            ]),
        );
    }

    let notes = field_obj(&geom, "notes");
    {
        let mut legend = field_obj(&geom, "legend");
        if let Some(cl) = cfg.get("legend").and_then(Value::as_object) {
            merge_into(&mut legend, cl);
        }
        legend.insert("fit".into(), s(defaults::LEGEND_FIT));
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        m.insert("kind".into(), s("legend"));
        merge_into(&mut m, &legend);
        c("layout.addElement", m);
    }
    {
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        m.insert("kind".into(), s("scaleBar"));
        merge_into(&mut m, &field_obj(&geom, "scale_bar"));
        c("layout.addElement", m);
    }
    if let Some(note) = cfg.get("contour_note")
        && truthy(note)
    {
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        m.insert("kind".into(), s("text"));
        m.insert("text".into(), note.clone());
        merge_into(
            &mut m,
            &notes.get("contour_note").map(value_obj).unwrap_or_default(),
        );
        c("layout.addElement", m);
    }
    {
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        m.insert("kind".into(), s("text"));
        m.insert("text".into(), field(cfg, "utm_note"));
        merge_into(
            &mut m,
            &notes.get("utm_note").map(value_obj).unwrap_or_default(),
        );
        c("layout.addElement", m);
    }
    if let Some(note) = resolved_vertical_note(cfg, d)? {
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        m.insert("kind".into(), s("text"));
        m.insert("text".into(), Value::String(note));
        merge_into(
            &mut m,
            &notes
                .get("vertical_note")
                .map(value_obj)
                .unwrap_or_default(),
        );
        c("layout.addElement", m);
    }

    let mut box_map = field_obj(&geom, "grid_box");
    if let Some(gb) = cfg.get("grid_box").and_then(Value::as_object) {
        merge_into(&mut box_map, gb);
    }
    let bx = box_map.get("x").cloned().unwrap_or(Value::Null);
    let by = box_map.get("y").cloned().unwrap_or(Value::Null);
    let bw = box_map.get("w").cloned().unwrap_or(Value::Null);
    let bh = box_map.get("h").cloned().unwrap_or(Value::Null);
    {
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        m.insert("kind".into(), s("rectangle"));
        merge_into(&mut m, &box_map);
        m.insert("fill".into(), s("#FFFFFF00"));
        m.insert("outline".into(), s("#222222"));
        m.insert("width".into(), Value::from(0.6));
        c("layout.addElement", m);
    }
    c(
        "layout.addElement",
        obj(vec![
            ("layout", lay_val.clone()),
            ("kind", s("line")),
            ("x", py_add_int(&bx, 24)),
            ("y", by.clone()),
            ("w", Value::from(0.01)),
            ("h", bh.clone()),
            ("dir", s("vertical")),
            ("color", s("#222222")),
            ("width", Value::from(0.4)),
        ]),
    );
    c(
        "layout.addElement",
        obj(vec![
            ("layout", lay_val.clone()),
            ("kind", s("line")),
            ("x", bx.clone()),
            ("y", py_add_float(&by, 8.5)),
            ("w", bw.clone()),
            ("h", Value::from(0.01)),
            ("dir", s("horizontal")),
            ("color", s("#222222")),
            ("width", Value::from(0.4)),
        ]),
    );
    c(
        "layout.addElement",
        obj(vec![
            ("layout", lay_val.clone()),
            ("kind", s("text")),
            ("text", field(cfg, "mgrs_square")),
            ("x", bx.clone()),
            ("y", py_add_int(&by, 1)),
            ("w", bw.clone()),
            ("h", Value::from(5i64)),
            ("size", Value::from(8i64)),
            ("bold", Value::Bool(true)),
            ("align", s("center")),
            ("color", s("#1B1B1B")),
        ]),
    );
    let mgrs_ref = crate::geodesy::mgrs_grid_reference(
        cfg.get("center")
            .and_then(|c| c.get("lat"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        cfg.get("center")
            .and_then(|c| c.get("lon"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
    )?;
    let gzd_text = format!(
        "100 000 m SQUARE ID / GZD\nEXAMPLE: READ RIGHT, THEN UP\n{}",
        mgrs_ref
    );
    c(
        "layout.addElement",
        obj(vec![
            ("layout", lay_val.clone()),
            ("kind", s("text")),
            ("text", Value::String(gzd_text)),
            ("x", bx.clone()),
            ("y", py_add_int(&by, 7)),
            ("w", bw.clone()),
            ("h", Value::from(7i64)),
            ("size", Value::from(5i64)),
            ("align", s("center")),
            ("color", s("#444444")),
        ]),
    );

    let decl = cfg.get("declination").cloned().unwrap_or(Value::Null);
    let asset = decl.get("asset").and_then(Value::as_str).unwrap_or("");
    let asset_path = config::asset_path(cfg, asset);
    {
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        m.insert("kind".into(), s("picture"));
        m.insert(
            "path".into(),
            Value::String(asset_path.to_string_lossy().into_owned()),
        );
        merge_into(&mut m, &field_obj(&geom, "decl_box"));
        c("layout.addElement", m);
    }
    {
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        m.insert("kind".into(), s("text"));
        m.insert("text".into(), field(&decl, "gm_text"));
        merge_into(
            &mut m,
            &notes.get("gm_text").map(value_obj).unwrap_or_default(),
        );
        c("layout.addElement", m);
    }
    {
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        m.insert("kind".into(), s("text"));
        m.insert("text".into(), s("SHEET 1 OF 1  •  EDITION 1"));
        merge_into(
            &mut m,
            &notes.get("sheet_label").map(value_obj).unwrap_or_default(),
        );
        c("layout.addElement", m);
    }
    {
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        m.insert("kind".into(), s("text"));
        m.insert("text".into(), Value::String(terrain_credit(cfg, d)?));
        merge_into(&mut m, &field_obj(&geom, "credit"));
        c("layout.addElement", m);
    }
    if dem::terrain_family(cfg, d)? == "copernicus" {
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        m.insert("kind".into(), s("text"));
        m.insert(
            "text".into(),
            Value::String(defaults::COPERNICUS_NOTICE.to_string()),
        );
        merge_into(&mut m, &field_obj(&geom, "dem_notice"));
        c("layout.addElement", m);
    }

    let brand = field_obj(cfg, "brand");
    let mode = brand
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("public");
    if mode != "none" {
        let brand_text_val = brand.get("text").cloned().unwrap_or(Value::Null);
        let text = if truthy(&brand_text_val) {
            brand_text_val
        } else {
            match defaults::brand_text(mode) {
                Some(t) => s(t),
                None => bail!("unknown brand mode: {}", mode),
            }
        };
        let style = defaults::brand_style(mode)
            .ok_or_else(|| anyhow::anyhow!("unknown brand mode: {mode}"))?;
        let mut merged = field_obj(&geom, "brand_box");
        merge_into(&mut merged, &value_obj(&style));
        let mut m = Kwargs::new();
        m.insert("layout".into(), lay_val.clone());
        m.insert("kind".into(), s("text"));
        m.insert("text".into(), text);
        merge_into(&mut m, &merged);
        c("layout.addElement", m);
    }
    Ok(())
}

/// Resolve and validate the collar vertical note against the DEM actually
/// packaged in `dem_source.json` (not the originally planned source).
///
/// Supports `{vertical_datum}`, `{terrain}`, `{terrain_upper}`, and
/// `{dem_resolution}` tokens. A literal note must name the correct datum and
/// source and must not name a different one (e.g. after a DEM fallback).
pub fn resolved_vertical_note(cfg: &Value, d: &Path) -> Result<Option<String>> {
    let Some(note) = cfg.get("vertical_note").and_then(Value::as_str) else {
        return Ok(None);
    };
    if note.trim().is_empty() {
        return Ok(None);
    }
    let fam = dem::terrain_family(cfg, d)?;
    let datum = dem::vertical_datum(&fam);
    let terrain = dem::terrain_credit(&fam);
    let res = dem::dem_resolution_label(&fam);
    let resolved = note
        .replace("{vertical_datum}", datum)
        .replace("{terrain}", terrain)
        .replace("{terrain_upper}", &terrain.to_uppercase())
        .replace("{dem_resolution}", res);
    let upper = resolved.to_uppercase();
    let slug = cfg.get("slug").and_then(Value::as_str).unwrap_or("");

    if !upper.contains(datum) {
        bail!(
            "{slug}: vertical_note {resolved:?} must name the packaged DEM datum {datum} (family {fam})"
        );
    }
    let datum_markers = [
        ("NAVD88", "usgs"),
        ("EGM2008", "copernicus"),
        ("EGM96", "srtm"),
    ];
    for (marker, marker_fam) in datum_markers {
        if upper.contains(marker) && marker_fam != fam {
            bail!(
                "{slug}: vertical_note {resolved:?} names datum {marker} but packaged DEM is {fam} ({datum})"
            );
        }
    }
    let source_markers = [
        ("3DEP", "usgs"),
        ("GLO-30", "copernicus"),
        ("COPERNICUS", "copernicus"),
        ("SRTM", "srtm"),
    ];
    for (marker, marker_fam) in source_markers {
        if upper.contains(marker) && marker_fam != fam {
            bail!(
                "{slug}: vertical_note {resolved:?} names source {marker} but packaged DEM is {fam} ({terrain})"
            );
        }
    }
    let source_ok = match fam.as_str() {
        "usgs" => upper.contains("3DEP") || upper.contains("USGS 3DEP"),
        "copernicus" => upper.contains("COPERNICUS") || upper.contains("GLO-30"),
        "srtm" => upper.contains("SRTM"),
        _ => true,
    };
    if !source_ok {
        bail!(
            "{slug}: vertical_note {resolved:?} must name the packaged DEM source {terrain} (family {fam})"
        );
    }
    Ok(Some(resolved))
}

pub fn terrain_credit(cfg: &Value, d: &Path) -> Result<String> {
    let fam = dem::terrain_family(cfg, d)?;
    let template = cfg.get("credit").and_then(Value::as_str).unwrap_or("");
    let credit = template.replace("{terrain}", dem::terrain_credit(&fam));
    let names: [(&str, &[&str]); 3] = [
        ("copernicus", &["Copernicus"]),
        ("srtm", &["SRTM"]),
        ("usgs", &["3DEP"]),
    ];
    let mut wrong: Vec<String> = Vec::new();
    for (f, ns) in names {
        if f != fam {
            for n in ns {
                if credit.contains(n) {
                    wrong.push((*n).to_string());
                }
            }
        }
    }
    if !wrong.is_empty() {
        let slug = cfg.get("slug").and_then(Value::as_str).unwrap_or("");
        bail!(
            "{}: credit names {} but the packaged DEM is {}; use 'Terrain: {{terrain}}' or fix prep.dem",
            slug,
            py_repr_strings(&wrong),
            dem::terrain_credit(&fam)
        );
    }
    Ok(credit)
}

/// Remove absolute file-path `source` keys from the saved project.
pub fn strip_sources(node: &mut Value) {
    match node {
        Value::Object(map) => {
            let keys: Vec<String> = map.keys().cloned().collect();
            for key in keys {
                let remove = key == "source"
                    && matches!(
                        map.get(&key),
                        Some(Value::String(_) | Value::Array(_) | Value::Object(_))
                    );
                if remove {
                    map.shift_remove(&key);
                } else if let Some(v) = map.get_mut(&key) {
                    strip_sources(v);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_sources(item);
            }
        }
        _ => {}
    }
}

/// Embed vectors, drop file-path sources, point Relief at the packaged DEM.
pub fn portabilize(project: &Path, cfg: &Value, d: &Path) -> Result<()> {
    let text = fs::read_to_string(project)
        .with_context(|| format!("failed to read {}", project.display()))?;
    let mut data: Value = serde_json::from_str(&text)
        .with_context(|| format!("invalid project JSON {}", project.display()))?;
    let dem = d.join("dem_wgs84.tif");
    let parent = project.parent().unwrap_or_else(|| Path::new("."));
    let raster = relpath_posix(&dem, parent);
    let relief_name = cfg
        .get("layers")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|p| p.get(0))
        .and_then(Value::as_str)
        .unwrap_or("Relief")
        .to_string();

    if let Some(maps) = data.get_mut("maps").and_then(Value::as_array_mut)
        && let Some(map0) = maps.get_mut(0)
        && let Some(layers) = map0.get_mut("layers").and_then(Value::as_array_mut)
    {
        for layer in layers {
            if let Some(lobj) = layer.as_object_mut() {
                if let Some(ds) = lobj.get_mut("dataset")
                    && let Some(dobj) = ds.as_object_mut()
                    && dobj.contains_key("source")
                {
                    dobj.insert("source".into(), Value::Null);
                }
                if matches!(lobj.get("source"), Some(Value::String(_))) {
                    lobj.shift_remove("source");
                }
                let is_relief =
                    lobj.get("name").and_then(Value::as_str) == Some(relief_name.as_str());
                if is_relief {
                    if !lobj.contains_key("raster") {
                        lobj.insert("raster".into(), Value::Object(Kwargs::new()));
                    }
                    if let Some(raster_obj) = lobj.get_mut("raster").and_then(Value::as_object_mut)
                    {
                        raster_obj.insert("path".into(), Value::String(raster.clone()));
                    }
                }
            }
        }
    }

    strip_sources(&mut data);
    let out = py_json_dumps(&data, false);
    atomic_write(project, out).with_context(|| format!("failed to write {}", project.display()))?;
    Ok(())
}

// ---------------------------------------------------------------- normalize

pub fn normalize_commands(cmds: &[String], _cfg: &Value, data: &Path) -> Vec<String> {
    let base = data.to_string_lossy().into_owned();
    let declination = config::declination_dir();
    let declination_str = declination.to_string_lossy().into_owned();
    let mut out = Vec::with_capacity(cmds.len());
    for cmd in cmds {
        let mut s = cmd.replace(&base, "<DATA>");
        s = s.replace(&declination_str, "<DECLINATION>");
        if s.starts_with("project.save=") {
            let payload = s.split_once('=').map(|(_, rest)| rest).unwrap_or("");
            let saved = serde_json::from_str::<Value>(payload)
                .ok()
                .and_then(|v| v.get("path").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_default();
            let name = Path::new(&saved)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            s = format!("project.save={{\"path\":\"<PROJECT>/{}\"}}", name);
        }
        out.push(s);
    }
    out
}

// ---------------------------------------------------------------- build

pub fn build(
    slug: &str,
    data: Option<&Path>,
    project: Option<&Path>,
    cmds_out: Option<&Path>,
    dry_run: bool,
) -> Result<Vec<String>> {
    let cfg = config::load(slug)?;
    let d = config::data_dir(&cfg, data);
    let marker = d.join(crate::prep::PREP_INCOMPLETE_MARKER);
    if marker.exists() {
        bail!(
            "{}: previous prep did not complete; re-run `landnav prep {slug}` before building",
            marker.display()
        );
    }
    let out = match project {
        Some(p) => resolve_path(p),
        None => config::repo_root()
            .join("projects")
            .join(cfg.get("project").and_then(Value::as_str).unwrap_or("")),
    };

    let mut cmds: Vec<String> = Vec::new();
    {
        let mut emitter = |cmd: &str, kw: Kwargs| {
            let json = py_json_dumps(&Value::Object(kw), false);
            cmds.push(format!("{}={}", cmd, json));
        };
        emit_project(&mut emitter, &cfg, &d);
        emit_layout(&mut emitter, &cfg, &d)?;
        emitter(
            "project.save",
            obj(vec![(
                "path",
                Value::String(out.to_string_lossy().into_owned()),
            )]),
        );
    }

    if let Some(path) = cmds_out {
        fs::write(path, format!("{}\n", cmds.join("\n")))
            .with_context(|| format!("failed to write {}", path.display()))?;
    }
    if dry_run {
        return Ok(cmds);
    }

    let mut command = Command::new("rustgis-cli");
    command.arg("run");
    for c in &cmds {
        command.arg("--cmd").arg(c);
    }
    command.arg("--save").arg(&out);
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let output = command.output().context("failed to run rustgis-cli")?;
    let code = output.status.code().unwrap_or(-1);
    println!("exit {} commands {}", code, cmds.len());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    println!("{}", tail_chars(&combined, 3000));
    if code != 0 {
        bail!("rustgis-cli failed for {}", slug);
    }
    portabilize(&out, &cfg, &d)?;
    println!("saved {}", out.display());
    Ok(cmds)
}

fn tail_chars(text: &str, n: usize) -> String {
    let count = text.chars().count();
    if count <= n {
        text.to_string()
    } else {
        text.chars().skip(count - n).collect()
    }
}

fn parse_f64_array4(v: &Value) -> Option<[f64; 4]> {
    let a = v.as_array()?;
    if a.len() < 4 {
        return None;
    }
    Some([
        a[0].as_f64()?,
        a[1].as_f64()?,
        a[2].as_f64()?,
        a[3].as_f64()?,
    ])
}

fn parse_f64_array2(v: &Value) -> Option<[f64; 2]> {
    let a = v.as_array()?;
    if a.len() < 2 {
        return None;
    }
    Some([a[0].as_f64()?, a[1].as_f64()?])
}

fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn resolve_path(p: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(p) {
        return canon;
    }
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(p)
    };
    let comps: Vec<Component> = abs.components().collect();
    let mut idx = comps.len();
    loop {
        let prefix: PathBuf = comps[..idx].iter().collect();
        if let Ok(canon) = fs::canonicalize(&prefix) {
            let mut out = canon;
            for comp in &comps[idx..] {
                match comp {
                    Component::Normal(part) => out.push(part),
                    Component::ParentDir => {
                        out.pop();
                    }
                    Component::CurDir => {}
                    other => out.push(other.as_os_str()),
                }
            }
            return lexical_clean(&out);
        }
        if idx == 0 {
            break;
        }
        idx -= 1;
    }
    lexical_clean(&abs)
}

/// Relative path with POSIX separators, like `os.path.relpath(...).as_posix()`.
fn relpath_posix(target: &Path, start: &Path) -> String {
    let t = lexical_clean(&absolutize(target));
    let s = lexical_clean(&absolutize(start));
    let t_parts: Vec<String> = t
        .components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let s_parts: Vec<String> = s
        .components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let t_root = t.components().next().map(|c| c.as_os_str().to_os_string());
    let s_root = s.components().next().map(|c| c.as_os_str().to_os_string());
    if t_root != s_root {
        return t.to_string_lossy().replace('\\', "/");
    }
    let mut common = 0;
    while common < t_parts.len() && common < s_parts.len() && t_parts[common] == s_parts[common] {
        common += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..s_parts.len() {
        parts.push("..".to_string());
    }
    for part in &t_parts[common..] {
        parts.push(part.clone());
    }
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

fn absolutize(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dem_dir(tag: &str, family: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "landnav-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("dem_source.json"),
            serde_json::to_string(&json!({"family": family})).unwrap(),
        )
        .unwrap();
        dir
    }

    #[test]
    fn vertical_note_rejects_fallback_mismatch_and_tokens_resolve() {
        let cfg = json!({
            "slug": "test",
            "vertical_note": "VERTICAL: NAVD88 / 3DEP 10 m DEM",
            "prep": {"bbox": [-106.233431168, 32.788376063, -106.1, 32.9], "dem": {"kind": "copernicus"}}
        });
        let dir = temp_dem_dir("vertical-a", "copernicus");
        assert!(resolved_vertical_note(&cfg, &dir).is_err());
        let token_cfg = json!({
            "slug": "test",
            "vertical_note": "VERTICAL: {vertical_datum} / {terrain} {dem_resolution} DEM",
            "prep": {"bbox": [-106.233431168, 32.788376063, -106.1, 32.9], "dem": {"kind": "copernicus"}}
        });
        let out = resolved_vertical_note(&token_cfg, &dir).unwrap().unwrap();
        assert_eq!(out, "VERTICAL: EGM2008 / Copernicus GLO-30 30 m DEM");
        let good = json!({
            "slug": "test",
            "vertical_note": "VERTICAL: EGM2008 / COPERNICUS GLO-30 SURFACE MODEL",
            "prep": {"bbox": [-106.233431168, 32.788376063, -106.1, 32.9], "dem": {"kind": "copernicus"}}
        });
        assert!(resolved_vertical_note(&good, &dir).unwrap().is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn build_refuses_an_incomplete_prep_directory() {
        let dir = std::env::temp_dir().join(format!(
            "landnav-incomplete-prep-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(crate::prep::PREP_INCOMPLETE_MARKER), b"failed").unwrap();
        let err = build("white_sands", Some(&dir), None, None, true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("prep"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn emit_project_commands(cfg: &Value) -> Vec<String> {
        let mut cmds: Vec<String> = Vec::new();
        let mut emit = |cmd: &str, kw: Kwargs| {
            let v = Value::Object(kw);
            cmds.push(format!("{cmd}={}", py_json_dumps(&v, false)));
        };
        emit_project(&mut emit, cfg, Path::new("/tmp/data"));
        cmds
    }

    #[test]
    fn cartographic_profile_emits_new_label_features_and_classes() {
        let cmds = emit_project_commands(&config::load("white_sands").unwrap());
        let joined = cmds.join("\n");
        assert!(joined.contains("\"position\":\"curved\""));
        assert!(joined.contains("\"otherPositions\":true"));
        assert!(joined.contains("\"removeDuplicates\":"));
        assert!(joined.contains("\"obstacleWeight\":"));
        assert!(
            joined
                .contains("labels.class.add={\"layer\":\"Main Roads\",\"name\":\"Route shields\"")
        );
        assert!(joined.contains("\"class\":\"Route shields\",\"field\":\"ref\""));
        assert!(joined.contains("\"background\":"));
        assert!(
            joined.contains("labels.class.update={\"layer\":\"Main Roads\",\"visible\":false}")
        );

        let stone = emit_project_commands(&config::load("stone_mountain").unwrap()).join("\n");
        assert!(stone.contains("\"italic\":true"), "missing italic: {stone}");
        assert!(stone.contains("labels.class.add={\"layer\":\"Water\",\"name\":\"Water bodies\""));
        assert!(stone.contains("\"layer\":\"Water\",\"class\":\"Water bodies\""));
    }

    #[test]
    fn classic_profile_keeps_legacy_command_stream() {
        let mut cfg = config::load("white_sands").unwrap();
        cfg["label_profile"] = json!("classic");
        let obj = cfg.as_object_mut().unwrap();
        obj.remove("label_classes");
        let cmds = emit_project_commands(&cfg);
        let joined = cmds.join("\n");
        assert!(!joined.contains("\"italic\":true"));
        assert!(!joined.contains("\"obstacleWeight\":"));
        assert!(!joined.contains("labels.class."));
    }

    #[test]
    fn explicit_placement_keys_are_emitted_for_classic() {
        let mut cfg = config::load("white_sands").unwrap();
        cfg["label_profile"] = json!("classic");
        cfg.as_object_mut().unwrap().remove("label_classes");
        cfg["labels"]["Main Roads"] = json!({"removeDuplicates": 350});
        let joined = emit_project_commands(&cfg).join("\n");
        assert!(
            joined.contains("labels.placement={\"layer\":\"Main Roads\",\"removeDuplicates\":350}")
        );
    }
}

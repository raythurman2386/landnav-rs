//! Shared cartographic surround helpers for 1:50,000 land navigation sheets.
use anyhow::{Result, bail};
use serde_json::{Map, Value};
use std::process::Command;

pub const FRAME_X: f64 = 20.0;
pub const FRAME_Y: f64 = 22.0;
pub const FRAME_W: f64 = 200.0;
pub const FRAME_H: f64 = 240.0;
pub const CENTRE_X: f64 = 120.0;
pub const CENTRE_Y: f64 = 142.0;
pub const INK: &str = "#1B1B1B";
pub const HALO: &str = "#FFFFFF";

pub type Kwargs = Map<String, Value>;
pub type EmitFn<'a> = dyn FnMut(&str, Kwargs) + 'a;

/// A JSON number that preserves integer vs float type.
#[derive(Clone, Copy, Debug)]
pub enum PyNum {
    Int(i64),
    Float(f64),
}

impl PyNum {
    pub fn from_value(v: &Value) -> Self {
        match v {
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    PyNum::Int(i)
                } else if let Some(u) = n.as_u64() {
                    PyNum::Int(u as i64)
                } else {
                    PyNum::Float(n.as_f64().unwrap_or(0.0))
                }
            }
            _ => PyNum::Float(0.0),
        }
    }

    pub fn as_f64(self) -> f64 {
        match self {
            PyNum::Int(i) => i as f64,
            PyNum::Float(f) => f,
        }
    }

    pub fn py_str(self) -> String {
        match self {
            PyNum::Int(i) => i.to_string(),
            PyNum::Float(f) => py_float_str(f),
        }
    }
}

/// Format a float like Python's `str`/`repr` for the ranges this pipeline
/// emits (always with a decimal point, plus two-digit exponents).
pub fn py_float_str(x: f64) -> String {
    if x.is_nan() {
        return "nan".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 {
            "inf".to_string()
        } else {
            "-inf".to_string()
        };
    }
    normalize_py_float(format!("{:?}", x))
}

fn normalize_py_float(mut s: String) -> String {
    if let Some(pos) = s.find(['e', 'E']) {
        let exp_part = s[pos + 1..].to_string();
        let mut mant = s[..pos].to_string();
        let exp: i32 = exp_part.parse().unwrap_or(0);
        if mant.ends_with(".0") {
            mant.truncate(mant.len() - 2);
        }
        let sign = if exp < 0 { '-' } else { '+' };
        let abs = exp.unsigned_abs();
        s = format!("{}e{}{:02}", mant, sign, abs);
    } else if !s.contains('.') {
        s.push_str(".0");
    }
    s
}

/// Round to two decimal places like Python's `round(x, 2)`.
pub fn py_round2(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let s = format!("{:.2}", x);
    s.parse::<f64>().unwrap_or(x)
}

pub fn page_from_utm(
    center_e: f64,
    center_n: f64,
    east: f64,
    north: f64,
    m_per_mm: f64,
    centre: (f64, f64),
) -> (f64, f64) {
    let (cx, cy) = centre;
    (
        cx + (east - center_e) / m_per_mm,
        cy - (north - center_n) / m_per_mm,
    )
}

fn convert(cmd: &str) -> Result<Value> {
    let out = Command::new("rustgis-cli")
        .arg("run")
        .arg("--cmd")
        .arg(cmd)
        .output()
        .map_err(|e| anyhow::anyhow!("convertPosition failed: {}", e))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("convertPosition failed: {}", stderr.trim());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str::<Value>(&stdout)
        .map_err(|e| anyhow::anyhow!("convertPosition failed: {}", e))
}

/// Inverse projection of a project-CRS point to longitude/latitude.
pub fn lonlat_at(east: PyNum, north: PyNum, crs: &str) -> Result<(PyNum, PyNum)> {
    let cmd = format!(
        "map.convertPosition={{\"x\":{},\"y\":{},\"crs\":\"{}\"}}",
        east.py_str(),
        north.py_str(),
        crs
    );
    let r = convert(&cmd)?;
    let lon = r
        .get("lon")
        .map(PyNum::from_value)
        .ok_or_else(|| anyhow::anyhow!("convertPosition response missing lon"))?;
    let lat = r
        .get("lat")
        .map(PyNum::from_value)
        .ok_or_else(|| anyhow::anyhow!("convertPosition response missing lat"))?;
    Ok((lon, lat))
}

pub fn east_at(lon: PyNum, lat: PyNum) -> Result<PyNum> {
    let cmd = format!(
        "map.convertPosition={{\"lon\":{},\"lat\":{}}}",
        lon.py_str(),
        lat.py_str()
    );
    let r = convert(&cmd)?;
    r.get("easting")
        .map(PyNum::from_value)
        .ok_or_else(|| anyhow::anyhow!("convertPosition response missing easting"))
}

pub fn north_at(lon: PyNum, lat: PyNum) -> Result<PyNum> {
    let cmd = format!(
        "map.convertPosition={{\"lon\":{},\"lat\":{}}}",
        lon.py_str(),
        lat.py_str()
    );
    let r = convert(&cmd)?;
    r.get("northing")
        .map(PyNum::from_value)
        .ok_or_else(|| anyhow::anyhow!("convertPosition response missing northing"))
}

/// White under-print then black print: a crude but effective white halo.
#[allow(clippy::too_many_arguments)] // explicit layout arguments keep call sites readable
pub fn halo_text(
    c: &mut EmitFn<'_>,
    layout: &str,
    text: &str,
    x: f64,
    y: f64,
    w: Value,
    h: Value,
    size: f64,
) {
    let rx = py_round2(x);
    let ry = py_round2(y);
    for (sz, color) in [(size + 0.9, HALO), (size, INK)] {
        let mut m = Kwargs::new();
        m.insert("layout".into(), Value::String(layout.to_string()));
        m.insert("kind".into(), Value::String("text".into()));
        m.insert("text".into(), Value::String(text.to_string()));
        m.insert("x".into(), Value::from(rx));
        m.insert("y".into(), Value::from(ry));
        m.insert("w".into(), w.clone());
        m.insert("h".into(), h.clone());
        m.insert("size".into(), Value::from(sz));
        m.insert("bold".into(), Value::Bool(true));
        m.insert("align".into(), Value::String("center".into()));
        m.insert("color".into(), Value::String(color.into()));
        c("layout.addElement", m);
    }
}

/// Nearest 1 km grid line to a desired page-mm position.
fn nearest_grid_line(center_value: f64, m_per_mm: f64, target_page_mm: f64, centre_mm: f64) -> i64 {
    let target = center_value + (centre_mm - target_page_mm) * m_per_mm;
    let low_km = (target / 1000.0).floor() as i64 * 1000;
    let high_km = low_km + 1000;
    let d_low = (low_km as f64 - target).abs();
    let d_high = (high_km as f64 - target).abs();
    if d_high < d_low { high_km } else { low_km }
}

/// Repeat the two principal grid digits on one vertical and one horizontal
/// 1 km grid line inside the map face (full-sheet profile only).
pub fn add_grid_ladder(
    c: &mut EmitFn<'_>,
    layout: &str,
    center_e: PyNum,
    center_n: PyNum,
    m_per_mm: f64,
    frame: Option<[f64; 4]>,
    centre: Option<[f64; 2]>,
) {
    let [fx, fy, fw, fh] = frame.unwrap_or([FRAME_X, FRAME_Y, FRAME_W, FRAME_H]);
    let [cx, cy] = centre.unwrap_or([CENTRE_X, CENTRE_Y]);
    let ce = center_e.as_f64();
    let cn = center_n.as_f64();
    let east = nearest_grid_line(ce, m_per_mm, cx, cx);
    let north = nearest_grid_line(cn, m_per_mm, cy, cy);
    let (vx, _) = page_from_utm(ce, cn, east as f64, 0.0, m_per_mm, (cx, cy));
    let (_, hy) = page_from_utm(ce, cn, 0.0, north as f64, m_per_mm, (cx, cy));
    let digit_e = format!("{:02}", (east / 1000).rem_euclid(100));
    let digit_n = format!("{:02}", (north / 1000).rem_euclid(100));

    let mut y = fy + 60.0;
    while y <= fy + fh - 60.0 + 1e-6 {
        halo_text(
            c,
            layout,
            &digit_e,
            py_round2(vx - 4.0),
            py_round2(y - 1.2),
            Value::from(8i64),
            Value::from(4.4),
            5.4,
        );
        y += 20.0;
    }
    let mut x = fx + 20.0;
    while x <= fx + fw - 20.0 + 1e-6 {
        if (x - vx).abs() >= 6.0 {
            halo_text(
                c,
                layout,
                &digit_n,
                py_round2(x - 4.0),
                py_round2(hy - 1.2),
                Value::from(8i64),
                Value::from(4.4),
                5.4,
            );
        }
        x += 20.0;
    }
}

/// Minute ticks on the neatline at the true graticule crossings.
#[allow(clippy::too_many_arguments)] // explicit layout arguments keep call sites readable
pub fn add_graticule_ticks(
    c: &mut EmitFn<'_>,
    layout: &str,
    center_e: PyNum,
    center_n: PyNum,
    crs: &str,
    m_per_mm: f64,
    frame: Option<[f64; 4]>,
    centre: Option<[f64; 2]>,
) -> Result<()> {
    let [fx, fy, fw, fh] = frame.unwrap_or([FRAME_X, FRAME_Y, FRAME_W, FRAME_H]);
    let [cx, cy] = centre.unwrap_or([CENTRE_X, CENTRE_Y]);
    let ce = center_e.as_f64();
    let cn = center_n.as_f64();

    let half_e = fw / 2.0 * m_per_mm;
    let half_n = fh / 2.0 * m_per_mm;
    let (lon_left, _) = lonlat_at(PyNum::Float(ce - half_e), center_n, crs)?;
    let (lon_right, _) = lonlat_at(PyNum::Float(ce + half_e), center_n, crs)?;
    let (_, lat_bottom) = lonlat_at(center_e, PyNum::Float(cn - half_n), crs)?;
    let (_, lat_top) = lonlat_at(center_e, PyNum::Float(cn + half_n), crs)?;

    let tick_x =
        |east: PyNum| -> f64 { page_from_utm(ce, cn, east.as_f64(), 0.0, m_per_mm, (cx, cy)).0 };
    let tick_y =
        |north: PyNum| -> f64 { page_from_utm(ce, cn, 0.0, north.as_f64(), m_per_mm, (cx, cy)).1 };

    let mut k = (lon_left.as_f64() * 60.0).floor() as i64;
    let k_end = (lon_right.as_f64() * 60.0).ceil() as i64;
    while k <= k_end {
        let lon_min = PyNum::Float(k as f64 / 60.0);
        let top_e = east_at(lon_min, lat_top)?;
        let bottom_e = east_at(lon_min, lat_bottom)?;
        let top_x = tick_x(top_e);
        let bottom_x = tick_x(bottom_e);
        let ticks = [(top_x, fy), (bottom_x, fy + fh - 1.8)];
        for (x, y) in ticks {
            if fx + 2.0 < x && x < fx + fw - 2.0 {
                let mut m = Kwargs::new();
                m.insert("layout".into(), Value::String(layout.to_string()));
                m.insert("kind".into(), Value::String("line".into()));
                m.insert("x".into(), Value::from(py_round2(x)));
                m.insert("y".into(), Value::from(y));
                m.insert("w".into(), Value::from(0.01));
                m.insert("h".into(), Value::from(1.8));
                m.insert("dir".into(), Value::String("vertical".into()));
                m.insert("color".into(), Value::String(INK.into()));
                m.insert("width".into(), Value::from(0.4));
                c("layout.addElement", m);
            }
        }
        k += 1;
    }

    let mut k = (lat_bottom.as_f64() * 60.0).floor() as i64;
    let k_end = (lat_top.as_f64() * 60.0).ceil() as i64;
    while k <= k_end {
        let lat_min = PyNum::Float(k as f64 / 60.0);
        let left_n = north_at(lon_left, lat_min)?;
        let right_n = north_at(lon_right, lat_min)?;
        let left_y = tick_y(left_n);
        let right_y = tick_y(right_n);
        let ticks = [(fx, left_y), (fx + fw - 1.8, right_y)];
        for (x, y) in ticks {
            if fy + 2.0 < y && y < fy + fh - 2.0 {
                let mut m = Kwargs::new();
                m.insert("layout".into(), Value::String(layout.to_string()));
                m.insert("kind".into(), Value::String("line".into()));
                m.insert("x".into(), Value::from(x));
                m.insert("y".into(), Value::from(py_round2(y)));
                m.insert("w".into(), Value::from(1.8));
                m.insert("h".into(), Value::from(0.01));
                m.insert("dir".into(), Value::String("horizontal".into()));
                m.insert("color".into(), Value::String(INK.into()));
                m.insert("width".into(), Value::from(0.4));
                c("layout.addElement", m);
            }
        }
        k += 1;
    }
    Ok(())
}

/// DMS graticule values at the four corners of the collar.
pub fn add_corner_labels(
    c: &mut EmitFn<'_>,
    layout: &str,
    corners: &[Value],
    positions: Option<&Value>,
) -> Result<()> {
    let default_positions: Vec<Value> = vec![
        Value::Array(vec![
            Value::from(20i64),
            Value::from(17.0),
            Value::from(58i64),
            Value::String("left".into()),
        ]),
        Value::Array(vec![
            Value::from(162i64),
            Value::from(17.0),
            Value::from(58i64),
            Value::String("right".into()),
        ]),
        Value::Array(vec![
            Value::from(20i64),
            Value::from(263.1),
            Value::from(58i64),
            Value::String("left".into()),
        ]),
        Value::Array(vec![
            Value::from(162i64),
            Value::from(262.2),
            Value::from(58i64),
            Value::String("right".into()),
        ]),
    ];
    let use_default = match positions {
        None => true,
        Some(Value::Null) => true,
        Some(Value::Array(a)) => a.is_empty(),
        Some(_) => false,
    };
    let pos_vec: Vec<Value> = if use_default {
        default_positions
    } else {
        positions.unwrap().as_array().cloned().unwrap_or_default()
    };

    for (text, pos) in corners.iter().zip(pos_vec.iter()) {
        let p = match pos.as_array() {
            Some(a) if a.len() >= 4 => a,
            _ => continue,
        };
        let mut m = Kwargs::new();
        m.insert("layout".into(), Value::String(layout.to_string()));
        m.insert("kind".into(), Value::String("text".into()));
        m.insert("text".into(), text.clone());
        m.insert("x".into(), p[0].clone());
        m.insert("y".into(), p[1].clone());
        m.insert("w".into(), p[2].clone());
        m.insert("h".into(), Value::from(3.8));
        m.insert("size".into(), Value::from(4.5));
        m.insert("align".into(), p[3].clone());
        m.insert("color".into(), Value::String("#333333".into()));
        c("layout.addElement", m);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn py_float_format_matches_python_repr() {
        for (value, expected) in [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1.0, "1.0"),
            (-104.787, "-104.787"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1e-7, "1e-07"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1e20, "1e+20"),
            (1.2345678901234567, "1.2345678901234567"),
        ] {
            assert_eq!(py_float_str(value), expected, "value {value:?}");
        }
    }

    #[test]
    fn page_from_utm_uses_centre() {
        let (x, y) = page_from_utm(
            500000.0,
            4000000.0,
            501000.0,
            4000000.0,
            50.0,
            (120.0, 142.0),
        );
        assert!((x - 140.0).abs() < 1e-9);
        assert!((y - 142.0).abs() < 1e-9);
    }
}

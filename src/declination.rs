//! Generate FM 3-25.26 style prong declination diagrams for the landnav sheets.
//!
//! Canvas is 760 x 600 px = 38 x 30 mm at 20 px/mm, so angles are not distorted
//! when the PNG is placed in a 38 x 30 mm box in the collar.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::HashSet;
use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::process::Command;

const INK: &str = "#1B1B1B";
const GREY: &str = "#5A5A5A";
const CX: f64 = 380.0;
const CY: f64 = 500.0;

/// Point at `radius` along a prong `angle_deg` clockwise from true north.
fn pt(angle_deg: f64, radius: f64) -> (f64, f64) {
    let a = angle_deg.to_radians();
    (CX + radius * a.sin(), CY - radius * a.cos())
}

fn arc(r: f64, a1: f64, a2: f64) -> String {
    let (x1, y1) = pt(a1, r);
    let (x2, y2) = pt(a2, r);
    let sweep = if a2 > a1 { 1 } else { 0 };
    format!("M {x1:.1} {y1:.1} A {r} {r} 0 0 {sweep} {x2:.1} {y2:.1}")
}

/// Filled half-arrowhead at the tip of the magnetic prong.
fn half_arrow(angle_deg: f64, length: f64) -> String {
    let a = angle_deg.to_radians();
    let (ux, uy) = (a.sin(), -a.cos()); // along the prong, toward tip
    let (px, py) = (a.cos(), a.sin()); // right-hand perpendicular
    let (tx, ty) = pt(angle_deg, length);
    let p1 = (tx, ty);
    let p2 = (tx - 30.0 * ux + 15.0 * px, ty - 30.0 * uy + 15.0 * py);
    let p3 = (tx - 21.0 * ux, ty - 21.0 * uy);
    [p1, p2, p3]
        .iter()
        .map(|(x, y)| format!("{x:.1},{y:.1}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn star(cx: f64, cy: f64) -> String {
    let r = 17.0;
    let points = 8;
    let mut verts = Vec::with_capacity(points * 2);
    for i in 0..points * 2 {
        let rad = if i % 2 == 0 { r } else { r * 0.34 };
        let ang = -PI / 2.0 + i as f64 * PI / points as f64;
        verts.push(format!(
            "{:.1},{:.1}",
            cx + rad * ang.cos(),
            cy + rad * ang.sin()
        ));
    }
    verts.join(" ")
}

/// Signed decimal degrees -> compact degrees/minutes(/seconds).
fn dms(value: f64, precise: bool) -> String {
    let hemi = if value >= 0.0 { 'E' } else { 'W' };
    let v = value.abs();
    let mut deg = v as i64;
    let minutes = (v - deg as f64) * 60.0;
    let mut minute = if precise {
        minutes.round_ties_even() as i64
    } else {
        minutes as i64
    };
    if minute == 60 {
        deg += 1;
        minute = 0;
    }
    format!("{deg}°{minute:02}′{hemi}")
}

fn svg_for(decl: f64, conv: f64, gm: f64, year: &str) -> String {
    let mils_gm = (gm.abs() * 17.7777778 / 10.0).round_ties_even() as i64 * 10;
    let mils_conv = (conv.abs() * 17.7777778).round_ties_even() as i64;
    let gm_dir = if gm < 0.0 { 'W' } else { 'E' };
    let dec_dir = if decl < 0.0 { 'W' } else { 'E' };

    // prong tips
    let (tx, ty) = pt(0.0, 350.0); // true
    let (mx, my) = pt(decl, 330.0); // magnetic
    let (gx, gy) = pt(conv, 300.0); // grid

    let gm_left = decl < 0.0; // put the G-M label opposite the mag prong
    let (gm_x, gm_anchor) = if gm_left { (30, "start") } else { (730, "end") };
    let (cv_x, cv_anchor) = if gm_left { (730, "end") } else { (30, "start") };
    let gm_lead_from = if gm_left { (210, 318) } else { (550, 318) };
    let cv_lead_from = if !gm_left { (210, 418) } else { (550, 418) };

    let gma = decl.min(conv);
    let gmb = decl.max(conv);
    let arc_mid = (gma + gmb) / 2.0;
    let (ax, ay) = pt(arc_mid, 250.0);
    let (bx, by) = pt(conv / 2.0, 130.0);

    let mag_label_x = if decl < 0.0 { mx - 18.0 } else { mx + 18.0 };
    let mag_anchor = if decl < 0.0 { "end" } else { "start" };
    let grid_label_x = if decl < 0.0 { gx - 16.0 } else { gx + 16.0 };
    let grid_anchor = if decl < 0.0 { "end" } else { "start" };

    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="760" height="600" viewBox="0 0 760 600">
  <title>Declination diagram</title>
  <!-- true north: star-tipped prong -->
  <line x1="{CX:.1}" y1="{CY:.1}" x2="{tx:.1}" y2="{ty:.1}" stroke="{INK}" stroke-width="6"/>
  <polygon points="{star_poly}" fill="{INK}"/>
  <text x="{CX:.1}" y="{true_y:.1}" font-family="sans-serif" font-size="26" font-weight="bold" fill="{INK}" text-anchor="middle">TRUE</text>
  <!-- grid north: prong rotated by the grid convergence -->
  <line x1="{CX:.1}" y1="{CY:.1}" x2="{gx:.1}" y2="{gy:.1}" stroke="{INK}" stroke-width="5"/>
  <text x="{grid_label_x:.1}" y="{grid_label_y:.1}" font-family="sans-serif" font-size="26" font-weight="bold" fill="{INK}" text-anchor="{grid_anchor}">GN</text>
  <!-- magnetic north: half-arrow prong rotated by the declination -->
  <line x1="{CX:.1}" y1="{CY:.1}" x2="{mx:.1}" y2="{my:.1}" stroke="{INK}" stroke-width="5"/>
  <polygon points="{mag_arrow}" fill="{INK}"/>
  <text x="{mag_label_x:.1}" y="{mag_label_y:.1}" font-family="sans-serif" font-size="26" font-weight="bold" fill="{INK}" text-anchor="{mag_anchor}">MAG N</text>
  <!-- G-M arc -->
  <path d="{gm_arc}" fill="none" stroke="{GREY}" stroke-width="2.5" stroke-dasharray="10 7"/>
  <line x1="{gm_lx}" y1="{gm_ly}" x2="{ax:.1}" y2="{ay:.1}" stroke="{GREY}" stroke-width="1.6" stroke-dasharray="6 5"/>
  <text x="{gm_x}" y="306" font-family="sans-serif" font-size="25" fill="{INK}" text-anchor="{gm_anchor}">G-M {gm_abs:.1}° {gm_dir}</text>
  <text x="{gm_x}" y="336" font-family="sans-serif" font-size="25" font-weight="bold" fill="{INK}" text-anchor="{gm_anchor}">{mils_gm} MILS</text>
  <!-- convergence arc (true to grid) -->
  <path d="{conv_arc}" fill="none" stroke="{GREY}" stroke-width="2.5" stroke-dasharray="10 7"/>
  <line x1="{cv_lx}" y1="{cv_ly}" x2="{bx:.1}" y2="{by:.1}" stroke="{GREY}" stroke-width="1.6" stroke-dasharray="6 5"/>
  <text x="{cv_x}" y="406" font-family="sans-serif" font-size="25" fill="{INK}" text-anchor="{cv_anchor}">CONV {conv_dms}</text>
  <text x="{cv_x}" y="436" font-family="sans-serif" font-size="25" font-weight="bold" fill="{INK}" text-anchor="{cv_anchor}">{mils_conv} MIL</text>
  <!-- printed value, never inferred by measuring the drawing -->
  <text x="{CX:.1}" y="570" font-family="sans-serif" font-size="26" font-weight="bold" fill="{INK}" text-anchor="middle">DECLINATION {decl_abs:.1}° {dec_dir} ({year})</text>
  <text x="{CX:.1}" y="594" font-family="sans-serif" font-size="17" fill="{GREY}" text-anchor="middle">1° = 17.78 MILS · SCHEMATIC, NOT TO SCALE</text>
</svg>
"#,
        star_poly = star(CX, ty - 8.0),
        true_y = ty - 42.0,
        grid_label_y = gy + 14.0,
        mag_arrow = half_arrow(decl, 330.0),
        mag_label_y = my + 12.0,
        gm_arc = arc(250.0, gma, gmb),
        gm_lx = gm_lead_from.0,
        gm_ly = gm_lead_from.1,
        gm_x = gm_x.to_string(),
        gm_anchor = gm_anchor,
        gm_abs = gm.abs(),
        gm_dir = gm_dir,
        mils_gm = mils_gm,
        conv_arc = arc(130.0, 0.0f64.min(conv), 0.0f64.max(conv)),
        cv_lx = cv_lead_from.0,
        cv_ly = cv_lead_from.1,
        cv_x = cv_x.to_string(),
        cv_anchor = cv_anchor,
        conv_dms = dms(conv, true),
        mils_conv = mils_conv,
        decl_abs = decl.abs(),
        dec_dir = dec_dir,
        year = year,
    )
}

fn json_number(value: &Value, key: &str, slug: &str) -> Result<f64> {
    value
        .as_f64()
        .with_context(|| format!("{slug}: declination.{key} must be a number"))
}

fn year_string(value: &Value, slug: &str) -> Result<String> {
    if let Some(i) = value.as_i64() {
        return Ok(i.to_string());
    }
    if let Some(u) = value.as_u64() {
        return Ok(u.to_string());
    }
    if let Some(f) = value.as_f64() {
        if f.fract() == 0.0 {
            return Ok(format!("{f:.1}"));
        }
        return Ok(f.to_string());
    }
    bail!("{slug}: declination.year must be a number")
}

pub fn run(areas: &[String], out: Option<&Path>) -> Result<()> {
    let out_dir: PathBuf = out
        .map(Path::to_path_buf)
        .unwrap_or_else(crate::config::declination_dir);
    std::fs::create_dir_all(&out_dir)
        .with_context(|| format!("creating output directory {}", out_dir.display()))?;
    let out_dir = out_dir
        .canonicalize()
        .with_context(|| format!("resolving output directory {}", out_dir.display()))?;

    let slugs: Vec<String> = if areas.is_empty() {
        crate::config::all_slugs()
    } else {
        areas.to_vec()
    };

    let mut seen: HashSet<String> = HashSet::new();
    for slug in slugs {
        let cfg = crate::config::load(&slug)?;
        let decl_data = cfg
            .get("declination")
            .with_context(|| format!("{slug}: missing declination"))?;
        let has_all = ["decl", "conv", "gm", "year"]
            .iter()
            .all(|k| decl_data.get(*k).is_some());
        if !has_all {
            continue; // a config that only references existing artwork
        }
        let asset = decl_data
            .get("asset")
            .and_then(Value::as_str)
            .with_context(|| format!("{slug}: declination.asset must be a string"))?;
        if !seen.insert(asset.to_string()) {
            continue; // e.g. the adventure variant shares Gobekli's diagram
        }
        let decl = json_number(&decl_data["decl"], "decl", &slug)?;
        let conv = json_number(&decl_data["conv"], "conv", &slug)?;
        let gm = json_number(&decl_data["gm"], "gm", &slug)?;
        let year = year_string(&decl_data["year"], &slug)?;
        let body = svg_for(decl, conv, gm, &year);
        let stem = asset.strip_suffix(".png").unwrap_or(asset);
        let svg = out_dir.join(format!("{stem}.svg"));
        let png = out_dir.join(format!("{stem}.png"));
        std::fs::write(&svg, body).with_context(|| format!("writing {}", svg.display()))?;
        let status = Command::new("magick")
            .arg("-background")
            .arg("none")
            .arg(&svg)
            .arg(&png)
            .status()
            .context("running magick")?;
        if !status.success() {
            bail!("magick failed for {} with status {status}", svg.display());
        }
        let size = std::fs::metadata(&png)
            .with_context(|| format!("stat {}", png.display()))?
            .len();
        println!("{} -> {} ({} bytes)", svg.display(), png.display(), size);
    }
    Ok(())
}

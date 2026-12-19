//! Regression test for #1: feature labels must actually render at 1:50,000 and 1:24,000.
//!
//! For each scale the test builds a real RustGIS project with the `landnav`
//! binary and exports the layout with `rustgis-cli`. It then exports the same
//! project again with every feature label switched off. If the labels drew, the
//! two exports differ; if the label visibility range hid them, the exports are
//! byte-identical (exports are deterministic).
//!
//! It needs `rustgis-cli` on PATH and the prepared `data/kilauea/` inputs
//! (produced by `landnav prep kilauea`). When either is missing the test prints
//! a skip note and returns, so CI, which has neither, stays green. Set
//! `LANDNAV_REQUIRE_RENDER=1` to turn a missing prerequisite into a failure.
//! Set `LANDNAV_RENDER_OUT=<dir>` to keep the exported PNGs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const SLUG: &str = "kilauea";
const LAYOUT: &str = "Kilauea Landnav";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn on_path(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

fn skip(reason: &str) -> bool {
    if std::env::var_os("LANDNAV_REQUIRE_RENDER").is_some() {
        panic!("render prerequisite missing: {reason}");
    }
    eprintln!("skipping label render test: {reason}");
    true
}

fn run(cmd: &mut Command, what: &str) {
    let out = cmd
        .output()
        .unwrap_or_else(|e| panic!("failed to start {what}: {e}"));
    assert!(
        out.status.success(),
        "{what} failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn export(project: &Path, png: &Path) {
    let mut cmd = Command::new("rustgis-cli");
    cmd.arg("run")
        .arg("--project")
        .arg(project)
        .arg("--cmd")
        .arg(format!(
            "layout.export={{\"layout\":\"{LAYOUT}\",\"path\":\"{}\",\"dpi\":100}}",
            png.display()
        ));
    run(&mut cmd, "rustgis-cli layout.export");
    assert!(png.is_file(), "no export at {}", png.display());
}

/// Scale recorded on the layout's map frame, to confirm the sheet really is 1:N.
fn frame_scale(project: &Value) -> Option<f64> {
    project["layouts"][0]["elements"]
        .as_array()?
        .iter()
        .find_map(|e| e["kind"]["MapFrame"]["scale"].as_f64())
}

/// Returns None when skipped, otherwise whether feature labels drew.
fn labels_drawn_at(scale: u32) -> Option<bool> {
    if !on_path("rustgis-cli") {
        skip("rustgis-cli not on PATH");
        return None;
    }
    let data = root().join("data").join(SLUG);
    if !data.join("dem_wgs84.tif").is_file() {
        skip(&format!("prepared data missing at {}", data.display()));
        return None;
    }

    let work = std::env::temp_dir().join(format!(
        "landnav-label-render-{scale}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(work.join("areas")).unwrap();

    // A private repo root holding one area config: the Kilauea example at the
    // requested scale, reading the prepared Kilauea data.
    let mut cfg: Value =
        serde_json::from_str(&fs::read_to_string(root().join("areas/kilauea.json")).unwrap())
            .unwrap();
    cfg["scale"] = Value::from(scale);
    cfg["data_area"] = Value::from(SLUG);
    let slug = format!("kilauea_{scale}");
    fs::write(
        work.join("areas").join(format!("{slug}.json")),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
    let assets = root().join("assets");
    if assets.is_dir() {
        let _ = std::os::unix::fs::symlink(&assets, work.join("assets"));
    }

    let project = work.join("sheet.rgis");
    let mut build = Command::new(env!("CARGO_BIN_EXE_landnav"));
    build
        .env("LANDNAV_REPO_ROOT", &work)
        .current_dir(&work)
        .args(["build", &slug, "--data-dir"])
        .arg(&data)
        .arg("--project")
        .arg(&project);
    run(&mut build, "landnav build");

    let mut saved: Value = serde_json::from_str(&fs::read_to_string(&project).unwrap()).unwrap();
    assert_eq!(
        frame_scale(&saved),
        Some(f64::from(scale)),
        "sheet frame is not 1:{scale}"
    );

    let labelled = work.join("labelled.png");
    export(&project, &labelled);

    // Same project with every feature label disabled.
    if let Some(maps) = saved.get_mut("maps").and_then(Value::as_array_mut) {
        for m in maps {
            if let Some(layers) = m.get_mut("layers").and_then(Value::as_array_mut) {
                for l in layers {
                    if let Some(lbl) = l.get_mut("labels").and_then(Value::as_object_mut) {
                        lbl.insert("enabled".into(), Value::Bool(false));
                    }
                }
            }
        }
    }
    let unlabelled_project = work.join("unlabelled.rgis");
    fs::write(&unlabelled_project, serde_json::to_string(&saved).unwrap()).unwrap();
    let unlabelled = work.join("unlabelled.png");
    export(&unlabelled_project, &unlabelled);

    let a = fs::read(&labelled).unwrap();
    let b = fs::read(&unlabelled).unwrap();
    let drawn = a != b;
    println!(
        "1:{scale}: labelled export {} bytes, labels-off export {} bytes, feature labels drawn: {drawn}",
        a.len(),
        b.len()
    );
    if let Some(keep) = std::env::var_os("LANDNAV_RENDER_OUT") {
        let keep = PathBuf::from(keep);
        fs::create_dir_all(&keep).unwrap();
        fs::copy(&labelled, keep.join(format!("labelled_{scale}.png"))).unwrap();
        fs::copy(&unlabelled, keep.join(format!("labels_off_{scale}.png"))).unwrap();
    }
    let _ = fs::remove_dir_all(&work);
    Some(drawn)
}

#[test]
fn labels_render_at_1_50k() {
    if let Some(drawn) = labels_drawn_at(50_000) {
        assert!(
            drawn,
            "1:50,000: labelled and labels-off exports are identical, so no feature labels rendered"
        );
    }
}

#[test]
fn labels_render_at_1_24k() {
    if let Some(drawn) = labels_drawn_at(24_000) {
        assert!(
            drawn,
            "1:24,000: labelled and labels-off exports are identical, so no feature labels rendered"
        );
    }
}

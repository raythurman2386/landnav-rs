//! Fetch an ArcGIS FeatureServer/MapServer layer to GeoJSON for a bbox.
//!

use crate::util::{atomic_write, py_repr, py_repr_strings, truthy};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

const PAGE_SIZE: usize = 1000;
const MAX_PAGES: usize = 100;

fn sorted_keys(data: &Value) -> String {
    let mut keys: Vec<String> = match data.as_object() {
        Some(obj) => obj.keys().cloned().collect(),
        None => Vec::new(),
    };
    keys.sort_unstable();
    py_repr_strings(&keys)
}

fn query(url: &str, params: &[(String, String)]) -> Result<Value> {
    let pairs: Vec<(&str, &str)> = params
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let response = ureq::get(&format!("{url}/query"))
        .timeout(Duration::from_secs(180))
        .set("User-Agent", "landnav-rs/0.1")
        .query_pairs(pairs)
        .call()
        .map_err(|e| anyhow!("ArcGIS request failed: {e}"))?;
    let text = response
        .into_string()
        .map_err(|e| anyhow!("ArcGIS response could not be read: {e}"))?;
    let data: Value = serde_json::from_str(&text)
        .map_err(|e| anyhow!("ArcGIS response is not valid JSON: {e}"))?;

    if let Some(err) = data.get("error") {
        bail!("ArcGIS query failed: {}", py_repr(err));
    }
    if !matches!(data.get("features"), Some(Value::Array(_))) {
        bail!(
            "ArcGIS query returned no features array (keys: {})",
            sorted_keys(&data)
        );
    }
    Ok(data)
}

pub fn fetch_arcgis(url: &str, w: f64, s: f64, e: f64, n: f64, out: &Path) -> Result<()> {
    let url = url.trim_end_matches('/');
    let base_params: Vec<(String, String)> = vec![
        ("where".into(), "1=1".into()),
        ("outFields".into(), "*".into()),
        ("geometry".into(), format!("{w},{s},{e},{n}")),
        ("geometryType".into(), "esriGeometryEnvelope".into()),
        ("inSR".into(), "4326".into()),
        ("outSR".into(), "4326".into()),
        ("f".into(), "geojson".into()),
    ];

    let mut features: Vec<Value> = Vec::new();
    let mut first_ids: HashSet<String> = HashSet::new();
    let mut completed = false;

    for _ in 0..MAX_PAGES {
        let mut page_params = base_params.clone();
        if !features.is_empty() {
            page_params.push(("resultOffset".into(), features.len().to_string()));
            page_params.push(("resultRecordCount".into(), PAGE_SIZE.to_string()));
        }
        let page = query(url, &page_params)?;
        let batch = page
            .get("features")
            .and_then(Value::as_array)
            .context("ArcGIS response features is not an array")?;

        let fid = batch
            .first()
            .and_then(|f| f.get("id"))
            .filter(|v| !v.is_null());
        if let Some(fid) = fid {
            let key = serde_json::to_string(fid)?;
            if first_ids.contains(&key) {
                bail!(
                    "ArcGIS service ignored resultOffset; refusing to loop over the same {} features",
                    batch.len()
                );
            }
            first_ids.insert(key);
        }

        let batch_len = batch.len();
        features.extend(batch.iter().cloned());
        let exceeded = page
            .get("exceededTransferLimit")
            .map(truthy)
            .unwrap_or(false);
        if !exceeded || batch_len == 0 {
            completed = true;
            break;
        }
    }

    if !completed {
        bail!(
            "ArcGIS layer still truncated after {} pages ({} features); narrow the bbox",
            MAX_PAGES,
            features.len()
        );
    }

    let name = out
        .file_stem()
        .and_then(|s| s.to_str())
        .context("output path has no file stem")?
        .to_string();
    let feature_count = features.len();
    let mut payload = Map::new();
    payload.insert("type".into(), json!("FeatureCollection"));
    payload.insert("name".into(), json!(name));
    payload.insert("features".into(), Value::Array(features));
    let payload = serde_json::to_string(&Value::Object(payload))?;
    atomic_write(out, payload).with_context(|| format!("failed to write {}", out.display()))?;
    println!("{}: {} features", out.display(), feature_count);
    Ok(())
}

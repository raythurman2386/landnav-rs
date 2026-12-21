//! Export a committed project's embedded vectors back to GeoJSON fixtures.
//!

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn value(attr: &Value) -> Result<Value> {
    match attr {
        Value::Object(map) => map
            .values()
            .next()
            .cloned()
            .ok_or_else(|| anyhow!("attribute dict is empty")),
        Value::String(s) if s == "Null" => Ok(Value::Null),
        other => Ok(other.clone()),
    }
}

fn point_xy(p: &Value) -> Result<Value> {
    let obj = p.as_object().context("geometry point must be an object")?;
    let x = obj.get("x").context("geometry point missing 'x'")?;
    let y = obj.get("y").context("geometry point missing 'y'")?;
    Ok(Value::Array(vec![x.clone(), y.clone()]))
}

fn ring(points: &Value) -> Result<Vec<Value>> {
    let pts = points
        .as_array()
        .context("geometry ring must be an array")?;
    pts.iter().map(point_xy).collect()
}

fn geometry(g: &Value) -> Result<Value> {
    let obj = g.as_object().context("geometry must be an object")?;
    let mut out = Map::new();
    if let Some(p) = obj.get("Point") {
        out.insert("type".into(), json!("Point"));
        out.insert("coordinates".into(), point_xy(p)?);
        return Ok(Value::Object(out));
    }
    let key = obj
        .keys()
        .next()
        .ok_or_else(|| anyhow!("geometry object is empty"))?;
    let body = &obj[key];
    if key == "Line" {
        let lines = body.as_array().context("Line geometry must be an array")?;
        let mut rings = Vec::with_capacity(lines.len());
        for line in lines {
            rings.push(Value::Array(ring(line)?));
        }
        out.insert("type".into(), json!("MultiLineString"));
        out.insert("coordinates".into(), Value::Array(rings));
        return Ok(Value::Object(out));
    }

    let polys_raw = body
        .as_array()
        .context("polygon geometry must be an array")?;
    let mut polys = Vec::with_capacity(polys_raw.len());
    for poly in polys_raw {
        let rings_raw = poly
            .as_array()
            .context("polygon must be an array of rings")?;
        let mut rings = Vec::with_capacity(rings_raw.len());
        for r in rings_raw {
            rings.push(Value::Array(ring(r)?));
        }
        polys.push(Value::Array(rings));
    }
    if polys.len() == 1 {
        out.insert("type".into(), json!("Polygon"));
        out.insert("coordinates".into(), polys.remove(0));
    } else {
        out.insert("type".into(), json!("MultiPolygon"));
        out.insert("coordinates".into(), Value::Array(polys));
    }
    Ok(Value::Object(out))
}

fn write_gpkg(payload: &str, out: &Path) -> Result<()> {
    let tmp = out.with_extension("tmp.geojson");
    let layer_name = out
        .file_stem()
        .and_then(|s| s.to_str())
        .context("GeoPackage output path has no file stem")?
        .to_string();
    let tmp_str = tmp
        .to_str()
        .ok_or_else(|| anyhow!("non-UTF-8 temporary path: {}", tmp.display()))?;
    let out_str = out
        .to_str()
        .ok_or_else(|| anyhow!("non-UTF-8 output path: {}", out.display()))?;
    fs::write(&tmp, payload).with_context(|| format!("failed to write {}", tmp.display()))?;

    let result = (|| -> Result<()> {
        let mut dataset = terrio::open_vector(tmp_str, &terrio::VectorOpenOptions::default())
            .map_err(|e| anyhow!("failed to read temporary GeoJSON {}: {e}", tmp.display()))?;
        if dataset.layers.is_empty() {
            bail!("temporary GeoJSON {} has no layers", tmp.display());
        }
        dataset.layers[0].name = layer_name;

        terrio::write_vector(
            &dataset.layers,
            out_str,
            &terrio::VectorWriteOptions::default(),
        )
        .map_err(|e| anyhow!("failed to write GeoPackage {}: {e}", out.display()))?;
        Ok(())
    })();
    match result {
        Ok(()) => {
            fs::remove_file(&tmp).with_context(|| format!("failed to remove {}", tmp.display()))
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

pub fn materialize(slug: &str, reference: &Path, target: &Path) -> Result<PathBuf> {
    let cfg = crate::config::load(slug)?;

    fs::create_dir_all(target)
        .with_context(|| format!("failed to create target directory {}", target.display()))?;
    let target = fs::canonicalize(target)
        .with_context(|| format!("failed to resolve target directory {}", target.display()))?;

    let text = fs::read_to_string(reference)
        .with_context(|| format!("failed to read reference project {}", reference.display()))?;
    let d: Value = serde_json::from_str(&text)
        .with_context(|| format!("failed to parse reference project {}", reference.display()))?;

    let cfg_layers = cfg
        .get("layers")
        .and_then(Value::as_array)
        .context("config missing 'layers' array")?;
    let relief = cfg_layers
        .first()
        .and_then(Value::as_array)
        .and_then(|pair| pair.first())
        .and_then(Value::as_str)
        .context("config layers[0][0] missing")?
        .to_string();

    let mut files: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for entry in cfg_layers {
        let pair = entry
            .as_array()
            .context("config layer entry must be a [name, filename] pair")?;
        let name = pair
            .first()
            .and_then(Value::as_str)
            .context("config layer entry missing name")?;
        let filename = pair
            .get(1)
            .and_then(Value::as_str)
            .context("config layer entry missing filename")?;
        files.insert(name.to_string(), filename.to_string());
    }

    let project_layers = d
        .get("maps")
        .and_then(Value::as_array)
        .and_then(|maps| maps.first())
        .and_then(|map| map.get("layers"))
        .and_then(Value::as_array)
        .context("project missing maps[0].layers")?;

    for layer in project_layers {
        let name = layer
            .get("name")
            .and_then(Value::as_str)
            .context("project layer missing 'name'")?;
        let Some(filename) = files.get(name) else {
            continue;
        };
        if name == relief {
            continue;
        }
        let Some(ds) = layer.get("dataset").and_then(Value::as_object) else {
            continue;
        };

        let fields: Vec<&str> = match ds.get("fields") {
            Some(Value::Array(arr)) => arr
                .iter()
                .map(|f| {
                    f.get("name")
                        .and_then(Value::as_str)
                        .ok_or_else(|| anyhow!("dataset field missing 'name' in layer {name}"))
                })
                .collect::<Result<_>>()?,
            _ => Vec::new(),
        };

        let source_features = match ds.get("features") {
            Some(Value::Array(arr)) => arr.as_slice(),
            _ => &[],
        };
        let mut feats = Vec::with_capacity(source_features.len());
        for f in source_features {
            let attrs: &[Value] = match f.get("attrs") {
                Some(Value::Array(arr)) => arr.as_slice(),
                _ => &[],
            };
            let mut props = Map::new();
            for (field, attr) in fields.iter().zip(attrs.iter()) {
                props.insert((*field).to_string(), value(attr)?);
            }
            let geom = f
                .get("geometry")
                .context("project feature missing 'geometry'")?;
            let mut feature = Map::new();
            feature.insert("type".into(), json!("Feature"));
            feature.insert("properties".into(), Value::Object(props));
            feature.insert("geometry".into(), geometry(geom)?);
            feats.push(Value::Object(feature));
        }

        let out = target.join(filename);
        let feature_count = feats.len();
        let mut payload = Map::new();
        payload.insert("type".into(), json!("FeatureCollection"));
        payload.insert("name".into(), json!(name));
        payload.insert("features".into(), Value::Array(feats));
        let payload = serde_json::to_string(&Value::Object(payload))?;

        if out.extension().and_then(|e| e.to_str()) == Some("gpkg") {
            write_gpkg(&payload, &out)?;
        } else {
            fs::write(&out, payload)
                .with_context(|| format!("failed to write {}", out.display()))?;
        }
        let out_name = out
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| out.display().to_string());
        println!("{out_name}: {feature_count} features");
    }

    let dem_name = files
        .get(&relief)
        .context("config layers[0] filename missing")?
        .clone();
    let src_dir = crate::config::data_dir(&cfg, None);
    copy_dem_artifacts(&src_dir, &target, &dem_name)?;
    println!("materialized into {}", target.display());
    Ok(target)
}

fn copy_dem_artifacts(src_dir: &Path, target: &Path, dem_name: &str) -> Result<()> {
    let src = src_dir.join("dem_wgs84.tif");
    let dem_target = target.join(dem_name);
    if !src.exists() && !dem_target.exists() {
        bail!(
            "packaged DEM missing: {} (run prep_area.py first)",
            src.display()
        );
    }
    if src.exists() && !dem_target.exists() {
        fs::copy(&src, &dem_target).with_context(|| {
            format!(
                "failed to copy packaged DEM {} to {}",
                src.display(),
                dem_target.display()
            )
        })?;
    }
    let record = src_dir.join("dem_source.json");
    if record.exists() {
        let record_target = target.join("dem_source.json");
        fs::copy(&record, &record_target).with_context(|| {
            format!(
                "failed to copy DEM source record {} to {}",
                record.display(),
                record_target.display()
            )
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn materialize_copies_the_dem_source_record() {
        let base = std::env::temp_dir().join(format!(
            "landnav-materialize-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let src = base.join("src");
        let target = base.join("target");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(src.join("dem_wgs84.tif"), b"dem").unwrap();
        fs::write(src.join("dem_source.json"), br#"{"family":"copernicus"}"#).unwrap();
        copy_dem_artifacts(&src, &target, "dem_wgs84.tif").unwrap();
        assert_eq!(
            fs::read_to_string(target.join("dem_source.json")).unwrap(),
            r#"{"family":"copernicus"}"#
        );
        assert!(target.join("dem_wgs84.tif").exists());
        fs::remove_dir_all(&base).unwrap();
    }
}

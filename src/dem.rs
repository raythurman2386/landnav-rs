//! Public DEM sources: tile naming, default choice, fallback, and preparation.
//!
//! Raster operations use terrio's pure-Rust GDAL-compatible operations directly.

use crate::util::{py_repr, py_repr_strings, py_str, truthy};
use anyhow::{Result, anyhow, bail};
use flate2::read::MultiGzDecoder;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use std::fmt;
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::Path;
use std::time::Duration;
use terrio::crs::SpatialRef;
use terrio::ops::Resampling;
use terrio::ops::mosaic::{MosaicOptions, MosaicSource, ResolutionStrategy};
use terrio::ops::overview::OverviewSelection;
use terrio::ops::translate::TranslateOptions;
use terrio::ops::warp::{Nodata, WarpOptions};
use terrio::raster::{DataType, RasterData};
use terrio::{BandMetadata, RasterDataset, RasterWriteOptions};

const COP30_BASE: &str = "https://copernicus-dem-30m.s3.amazonaws.com";
const COP90_BASE: &str = "https://copernicus-dem-90m.s3.amazonaws.com";
const SKADI_BASE: &str = "https://s3.amazonaws.com/elevation-tiles-prod/skadi";
const USGS13_BASE: &str =
    "https://prd-tnm.s3.amazonaws.com/StagedProducts/Elevation/13/TIFF/current";
const UA: &str = "landnav-rs/0.1";

/// Bounding boxes of US 3DEP 1/3" coverage (W, S, E, N): CONUS, Alaska,
/// Hawaii, Puerto Rico + USVI. Only the bbox centre is tested.
pub const US_BOXES: [(f64, f64, f64, f64); 4] = [
    (-125.0, 24.4, -66.9, 49.5),
    (-170.0, 51.0, -129.0, 71.6),
    (-160.5, 18.8, -154.7, 22.4),
    (-67.4, 17.6, -64.5, 18.6),
];

/// One source in the chain cannot cover the bbox; try the next one.
#[derive(Debug)]
struct DemUnavailable(String);

impl fmt::Display for DemUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DemUnavailable {}

fn unavailable(msg: impl Into<String>) -> anyhow::Error {
    DemUnavailable(msg.into()).into()
}

fn family(kind: &str) -> String {
    if kind.starts_with("usgs") {
        "usgs".to_string()
    } else if kind.starts_with("srtm") {
        "srtm".to_string()
    } else {
        kind.to_string()
    }
}

pub fn vertical_datum(fam: &str) -> &'static str {
    match fam {
        "usgs" => "NAVD88",
        "copernicus" => "EGM2008",
        "srtm" => "EGM96",
        _ => "",
    }
}

pub fn dem_resolution_label(family: &str) -> &'static str {
    match family {
        "usgs" => "10 m",
        "copernicus" => "30 m",
        "srtm" => "30 m",
        _ => "",
    }
}

pub fn terrain_credit(family: &str) -> &'static str {
    match family {
        "usgs" => "USGS 3DEP",
        "copernicus" => "Copernicus GLO-30",
        "srtm" => "SRTM 30 m",
        _ => "",
    }
}

/// Explicit kinds that keep their original, unchanged prep path.
pub fn is_legacy(dem: &Value) -> bool {
    let kind = dem.get("kind").and_then(Value::as_str);
    matches!(kind, Some("usgs_single" | "usgs_tiles"))
        || (kind == Some("srtm") && dem.get("url").is_some_and(truthy))
}

fn in_us(bbox: [f64; 4]) -> bool {
    let [w, s, e, n] = bbox;
    let lon = (w + e) / 2.0;
    let lat = (s + n) / 2.0;
    US_BOXES
        .iter()
        .any(|&(bw, bs, be, bn)| bw <= lon && lon <= be && bs <= lat && lat <= bn)
}

/// Ordered source kinds to try for a non-legacy config.
fn candidates(dem: &Value, bbox: [f64; 4]) -> Result<Vec<String>> {
    let kind_value = dem.get("kind");
    let kind = match kind_value {
        None => "auto",
        Some(Value::String(s)) => s.as_str(),
        Some(other) => {
            return Err(anyhow!("unknown DEM kind: {}", py_str(other)));
        }
    };
    let fallback = dem.get("fallback").map(truthy).unwrap_or(true);
    match kind {
        "auto" => {
            let mut chain: Vec<String> = Vec::new();
            if in_us(bbox) {
                chain.push("usgs_auto".to_string());
            }
            chain.push("copernicus".to_string());
            if fallback {
                chain.push("srtm_auto".to_string());
            }
            Ok(chain)
        }
        "copernicus" => {
            let mut chain = vec!["copernicus".to_string()];
            if fallback {
                chain.push("srtm_auto".to_string());
            }
            Ok(chain)
        }
        "srtm" => Ok(vec!["srtm_auto".to_string()]),
        other => Err(anyhow!("unknown DEM kind: {other}")),
    }
}

/// Family a config resolves to before any fallback (no network).
pub fn planned_family(dem: &Value, bbox: [f64; 4]) -> Result<String> {
    if is_legacy(dem)
        && let Some(kind) = dem.get("kind").and_then(Value::as_str)
    {
        return Ok(family(kind));
    }
    let chain = candidates(dem, bbox)?;
    Ok(chain.first().map(|k| family(k)).unwrap_or_default())
}

/// 'clamp' or 'keep'. An explicit prep.dem.sea always wins.
pub fn sea_mode(dem: &Value, fam: Option<&str>) -> Result<String> {
    if let Some(sea) = dem.get("sea") {
        match sea {
            Value::String(s) if s == "clamp" || s == "keep" => return Ok(s.clone()),
            other => bail!("prep.dem.sea {} must be clamp or keep", py_repr(other)),
        }
    }
    if is_legacy(dem)
        || dem.get("kind").and_then(Value::as_str) == Some("srtm")
        || fam == Some("usgs")
    {
        return Ok("keep".to_string());
    }
    Ok("clamp".to_string())
}

/// Like [`terrain_family`], but for audits of non-legacy configs a missing
/// `dem_source.json` is an error: the config plan is not evidence of the DEM
/// actually packaged in the data directory.
pub fn terrain_family_for_audit(cfg: &Value, data: &Path) -> Result<String> {
    let record = data.join("dem_source.json");
    let dem = cfg
        .get("prep")
        .and_then(|p| p.get("dem"))
        .unwrap_or(&Value::Null);
    if !record.exists() && !is_legacy(dem) {
        bail!(
            "{}: missing DEM source record (cannot verify the actual packaged DEM source)",
            record.display()
        );
    }
    terrain_family(cfg, data)
}

/// What the packaged DEM really is: dem_source.json, else the config plan.
pub fn terrain_family(cfg: &Value, data: &Path) -> Result<String> {
    let f = data.join("dem_source.json");
    if f.exists() {
        let text = std::fs::read_to_string(&f).map_err(|e| anyhow!("{}: {e}", f.display()))?;
        let v: Value = serde_json::from_str(&text).map_err(|e| anyhow!("{}: {e}", f.display()))?;
        if let Some(family) = v.get("family").and_then(Value::as_str) {
            return Ok(family.to_string());
        }
        bail!("{}: missing string 'family' field", f.display());
    }
    let bbox = cfg["prep"]["bbox"]
        .as_array()
        .map(|a| {
            let n = |i: usize| a[i].as_f64().unwrap_or(0.0);
            [n(0), n(1), n(2), n(3)]
        })
        .unwrap_or([0.0; 4]);
    planned_family(cfg["prep"].get("dem").unwrap_or(&Value::Null), bbox)
}

// ------------------------------------------------------------------ tile names
/// 1 x 1 deg cells (south-west corner lat, lon) touched by the bbox.
fn cells(bbox: [f64; 4]) -> Vec<(i64, i64)> {
    let [w, s, e, n] = bbox;
    let s0 = s.floor() as i64;
    let n0 = n.ceil() as i64;
    let w0 = w.floor() as i64;
    let e0 = e.ceil() as i64;
    let mut out = Vec::new();
    for lat in s0..n0 {
        for lon in w0..e0 {
            out.push((lat, lon));
        }
    }
    out
}

fn ns(lat: i64, width: usize) -> String {
    let hem = if lat >= 0 { 'N' } else { 'S' };
    format!("{hem}{:0width$}", lat.abs(), width = width)
}

fn ew(lon: i64, width: usize) -> String {
    let hem = if lon >= 0 { 'E' } else { 'W' };
    format!("{hem}{:0width$}", lon.abs(), width = width)
}

fn cop_name(lat: i64, lon: i64, res: &str) -> String {
    format!(
        "Copernicus_DSM_COG_{res}_{}_00_{}_00_DEM",
        ns(lat, 2),
        ew(lon, 3)
    )
}

fn cop_url(lat: i64, lon: i64) -> String {
    let name = cop_name(lat, lon, "10");
    format!("{COP30_BASE}/{name}/{name}.tif")
}

fn skadi_url(lat: i64, lon: i64) -> String {
    let n = ns(lat, 2);
    let tile = format!("{n}{}", ew(lon, 3));
    format!("{SKADI_BASE}/{n}/{tile}.hgt.gz")
}

fn usgs_url(lat: i64, lon: i64) -> String {
    // 3DEP tiles are named by their north-west corner.
    let tile = format!(
        "n{:02}{}{:03}",
        lat + 1,
        if lon < 0 { 'w' } else { 'e' },
        lon.abs()
    );
    format!("{USGS13_BASE}/{tile}/USGS_13_{tile}.tif")
}

// ------------------------------------------------------------------ helpers
fn exists(url: &str) -> Result<bool> {
    let res = ureq::head(url)
        .set("User-Agent", UA)
        .timeout(Duration::from_secs(60))
        .call();
    match res {
        Ok(r) => Ok(r.status() == 200),
        Err(ureq::Error::Status(code, _)) => {
            if code == 403 || code == 404 {
                Ok(false)
            } else {
                Err(unavailable(format!("HEAD {url}: HTTP {code}")))
            }
        }
        Err(ureq::Error::Transport(t)) => Err(unavailable(format!("HEAD {url}: {t}"))),
    }
}

/// Official tile list of a Copernicus bucket, cached in data/<area>/.
fn tile_list(base: &str, data: &Path, tag: &str) -> Result<HashSet<String>> {
    let cache = data.join(format!("{tag}_tileList.txt"));
    let need_fetch = match std::fs::metadata(&cache) {
        Ok(m) => m.len() == 0,
        Err(_) => true,
    };
    if need_fetch {
        let url = format!("{base}/tileList.txt");
        let result = (|| -> Result<Vec<u8>> {
            let resp = ureq::get(&url)
                .set("User-Agent", UA)
                .timeout(Duration::from_secs(120))
                .call()
                .map_err(|e| unavailable(format!("{url}: {e}")))?;
            let mut bytes = Vec::new();
            resp.into_reader()
                .read_to_end(&mut bytes)
                .map_err(|e| unavailable(format!("{url}: {e}")))?;
            std::fs::write(&cache, &bytes).map_err(|e| unavailable(format!("{url}: {e}")))?;
            Ok(bytes)
        })();
        result?;
    }
    let text = std::fs::read_to_string(&cache)?;
    Ok(text.split_whitespace().map(str::to_string).collect())
}

fn gdal_geotiff_options(
    cols: usize,
    rows: usize,
    bands: usize,
    data_type: DataType,
) -> RasterWriteOptions {
    let row_bytes = cols
        .saturating_mul(bands)
        .saturating_mul(data_type.size_bytes());
    let mut block_y = 1;
    if let Some(rows_per_block) = 8192usize.checked_div(row_bytes) {
        block_y = rows_per_block.max(1);
    }
    if rows > 0 {
        block_y = block_y.min(rows);
    }
    RasterWriteOptions {
        compression: Some("DEFLATE".to_string()),
        creation_options: vec![("BLOCKYSIZE".to_string(), block_y.to_string())],
        ..Default::default()
    }
}

fn write_geotiff(ds: &RasterDataset, path: &Path) -> Result<()> {
    let opts = gdal_geotiff_options(
        ds.raster.cols,
        ds.raster.rows,
        ds.raster.bands,
        ds.raster.data_type,
    );
    let p = path.to_string_lossy();
    terrio::write_raster_dataset(ds, &p, &opts)?;
    Ok(())
}

fn open_header(path: &str) -> Result<RasterDataset> {
    match terrio::open_raster_lazy(path) {
        Ok(lazy) => Ok(lazy.header()),
        Err(_) => Ok(terrio::open_raster(path)?),
    }
}

/// Build a VRT at `vrt_path` from source paths, preserving the exact source
/// strings in the written VRT (including `/vsicurl/https://...`).
fn write_vrt(
    sources: &[String],
    vrt_path: &Path,
    options: &MosaicOptions,
) -> Result<(Vec<BandMetadata>, [f64; 6], DataType)> {
    let mut headers = Vec::with_capacity(sources.len());
    for s in sources {
        headers.push(open_header(s)?);
    }
    let ms: Vec<MosaicSource<'_>> = sources
        .iter()
        .zip(headers.iter())
        .map(|(p, ds)| MosaicSource {
            path: p.clone(),
            ds,
        })
        .collect();
    let mut vrt = terrio::ops::mosaic::build_vrt(&ms, options, vrt_path.parent())?;

    // terrio's VRT writer makes paths absolute with std::path::absolute,
    // which collapses "//" in "/vsicurl/https://..." to "https:/...".  Put
    // the exact source paths back before writing.
    let abs_orig: Vec<String> = sources
        .iter()
        .map(|s| {
            std::path::absolute(s)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| s.clone())
        })
        .collect();
    let mut used = vec![false; sources.len()];
    for band in &mut vrt.bands {
        for src in &mut band.sources {
            if let Some(idx) = abs_orig
                .iter()
                .enumerate()
                .find(|(i, p)| !used[*i] && **p == src.filename)
                .map(|(i, _)| i)
            {
                used[idx] = true;
                src.filename = sources[idx].clone();
                src.relative_to_vrt = false;
            }
        }
    }

    let first_band_metadata = headers
        .first()
        .map(|h| h.band_metadata.clone())
        .unwrap_or_default();
    let gt = vrt
        .geo_transform
        .ok_or_else(|| anyhow!("VRT has no geotransform"))?;
    let dt = vrt
        .bands
        .first()
        .map(|b| b.data_type)
        .ok_or_else(|| anyhow!("VRT has no bands"))?;
    vrt.write(&vrt_path.to_string_lossy())?;
    Ok((first_band_metadata, gt, dt))
}

fn translate_projwin(source: &str, bbox: [f64; 4], dest: &Path) -> Result<()> {
    translate_projwin_with_metadata(source, bbox, dest, None)
}

fn translate_projwin_with_metadata(
    source: &str,
    bbox: [f64; 4],
    dest: &Path,
    band_metadata: Option<&[BandMetadata]>,
) -> Result<()> {
    let [w, s, e, n] = bbox;
    let opts = TranslateOptions {
        proj_win: Some((w, n, e, s)),
        proj_win_srs: Some(SpatialRef::from_epsg(4326)?),
        ..Default::default()
    };
    let mut ds = terrio::ops::translate::translate_path(source, &opts, OverviewSelection::Auto)?;
    if let Some(meta) = band_metadata.filter(|m| !m.is_empty())
        && ds.raster.bands == meta.len()
    {
        ds.band_metadata = meta.to_vec();
    }
    write_geotiff(&ds, dest)
}

/// Resampling for the horizontal NAD83 -> WGS 84 warp of a DEM. Bilinear is
/// the default so elevation and derived contours are not quantised onto the
/// shifted source grid; `prep.dem.resampling` overrides it (any terrio name).
pub fn dem_resampling(dem: &Value) -> Result<Resampling> {
    match dem.get("resampling") {
        None | Some(Value::Null) => Ok(Resampling::Bilinear),
        Some(Value::String(name)) => {
            Resampling::parse(name).map_err(|e| anyhow!("prep.dem.resampling {name:?}: {e}"))
        }
        Some(other) => bail!(
            "prep.dem.resampling must be a string or null, got {}",
            py_repr(other)
        ),
    }
}

fn warp_nad83_to_wgs84(source: &Path, dest: &Path, resampling: Resampling) -> Result<()> {
    let opts = WarpOptions {
        dst_srs: Some(SpatialRef::from_epsg(4326)?),
        resampling,
        ..Default::default()
    };
    let src_str = source.to_string_lossy().into_owned();
    let src = open_header(&src_str)?;
    let paths = vec![src_str];
    let mut ds = terrio::ops::warp::warp_paths(&paths, &opts)?;
    // gdalwarp copies the source's default-domain and band metadata, dropping
    // band statistics since the warp changes the pixels.
    ds.raster.metadata = src
        .raster
        .metadata
        .iter()
        .filter(|(k, _)| !k.starts_with("STATISTICS_"))
        .cloned()
        .collect();
    if !src.band_metadata.is_empty() {
        let mut band_meta = src.band_metadata.clone();
        for b in &mut band_meta {
            b.items.retain(|(k, _)| !k.starts_with("STATISTICS_"));
        }
        ds.band_metadata = band_meta;
    }
    write_geotiff(&ds, dest)
}

/// Expand the bbox to whole source pixels (pixel-is-point tile grids).
fn snap(bbox: [f64; 4], rx: f64, ry: f64) -> (f64, f64, f64, f64) {
    let [w, s, e, n] = bbox;
    let lo = |v: f64, r: f64| ((v + r / 2.0) / r + 1e-9).floor() * r - r / 2.0;
    let hi = |v: f64, r: f64| ((v + r / 2.0) / r - 1e-9).ceil() * r - r / 2.0;
    (lo(w, rx), lo(s, ry), hi(e, rx), hi(n, ry))
}

/// VRT of tiles -> GeoTIFF window on the source grid, gaps filled.
fn mosaic(
    sources: &[String],
    bbox: [f64; 4],
    out: &Path,
    data: &Path,
    nodata: Option<f64>,
) -> Result<()> {
    let vrt_path = data.join("dem_tiles.vrt");
    let nodata_opt = match nodata {
        Some(v) => Nodata::Values(vec![v]),
        None => Nodata::Auto,
    };
    let mosaic_opts = MosaicOptions {
        resolution: ResolutionStrategy::Highest,
        resampling: Resampling::Bilinear,
        src_nodata: nodata_opt.clone(),
        dst_nodata: nodata_opt.clone(),
        ..Default::default()
    };
    let (_, gt, data_type) = write_vrt(sources, &vrt_path, &mosaic_opts)?;
    // Python's _geo reads gdalinfo -json, whose JSON prints geoTransform with
    // 16 fractional digits; rounding here reproduces the resulting pixel grid.
    let gdal_geo = |v: f64| -> Result<f64> { Ok(format!("{:.16}", v.abs()).parse::<f64>()?) };
    let rx = gdal_geo(gt[1])?;
    let ry = gdal_geo(gt[5])?;
    let (sw, ss, se, sn) = snap(bbox, rx, ry);
    let wgs84 = SpatialRef::from_epsg(4326)?;
    let warp_opts = WarpOptions {
        src_srs: Some(wgs84.clone()),
        dst_srs: Some(wgs84),
        extent: Some((sw, ss, se, sn)),
        resolution: Some((rx, ry)),
        resampling: Resampling::Nearest,
        src_nodata: nodata_opt,
        dst_nodata: match nodata {
            Some(v) => Nodata::Values(vec![v]),
            None => Nodata::None,
        },
        ..Default::default()
    };
    let width = (((se - sw) / rx).round().max(1.0)) as usize;
    let height = (((sn - ss).abs() / ry).round().max(1.0)) as usize;
    let write_opts = gdal_geotiff_options(width, height, 1, data_type);
    let vrt_str = vrt_path.to_string_lossy().into_owned();
    let out_str = out.to_string_lossy().into_owned();
    terrio::ops::warp::warp_to_path(&[vrt_str], &warp_opts, &out_str, &write_opts)?;
    Ok(())
}

/// Values below 0 m and nodata -> 0 m, in place (sea: clamp).
pub fn clamp_sea(path: &Path) -> Result<()> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("invalid DEM path: {}", path.display()))?;
    let tmp = path.with_file_name(format!("{stem}_unclamped.tif"));
    if tmp.exists() {
        std::fs::remove_file(&tmp)?;
    }
    std::fs::rename(path, &tmp)?;
    let tmp_str = tmp.to_string_lossy().into_owned();
    let mut ds = terrio::open_raster(&tmp_str)?;

    let bands = ds.raster.bands;
    let n = ds.raster.cols * ds.raster.rows;
    let nodatas: Vec<Option<f64>> = (0..bands).map(|b| ds.band_nodata(b + 1)).collect();
    let nd_match = |v: f64, nd: Option<f64>| -> bool {
        match nd {
            Some(nd) => {
                if nd.is_nan() {
                    v.is_nan()
                } else {
                    v == nd
                }
            }
            None => false,
        }
    };
    match &mut ds.raster.data {
        RasterData::U8(v) => clamp_unsigned(v, n, bands, &nodatas, nd_match, |x| x as f64),
        RasterData::I8(v) => clamp_signed(v, n, bands, &nodatas, nd_match, |x| x as f64),
        RasterData::U16(v) => clamp_unsigned(v, n, bands, &nodatas, nd_match, |x| x as f64),
        RasterData::I16(v) => clamp_signed(v, n, bands, &nodatas, nd_match, |x| x as f64),
        RasterData::U32(v) => clamp_unsigned(v, n, bands, &nodatas, nd_match, |x| x as f64),
        RasterData::I32(v) => clamp_signed(v, n, bands, &nodatas, nd_match, |x| x as f64),
        RasterData::U64(v) => clamp_unsigned(v, n, bands, &nodatas, nd_match, |x| x as f64),
        RasterData::I64(v) => clamp_signed(v, n, bands, &nodatas, nd_match, |x| x as f64),
        RasterData::F32(v) => {
            for b in 0..bands {
                let nd = nodatas[b];
                for x in &mut v[b * n..(b + 1) * n] {
                    if x.is_nan() || *x < 0.0 || nd_match(*x as f64, nd) {
                        *x = 0.0;
                    }
                }
            }
        }
        RasterData::F64(v) => {
            for b in 0..bands {
                let nd = nodatas[b];
                for x in &mut v[b * n..(b + 1) * n] {
                    if x.is_nan() || *x < 0.0 || nd_match(*x, nd) {
                        *x = 0.0;
                    }
                }
            }
        }
    }

    // gdal raster calc writes a fresh GeoTIFF: no nodata, default metadata.
    ds.raster.metadata.clear();
    ds.metadata_domains.clear();
    ds.band_metadata.clear();
    ds.color_table.clear();
    ds.has_nodata = false;
    ds.band_nodata.clear();
    ds.raster.nodata = 0.0;
    ds.geotransform_present = Some(true);

    match write_geotiff(&ds, path) {
        Ok(()) => {
            std::fs::remove_file(&tmp)?;
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::rename(&tmp, path);
            Err(e)
        }
    }
}

fn clamp_unsigned<T>(
    v: &mut [T],
    n: usize,
    bands: usize,
    nodatas: &[Option<f64>],
    nd_match: impl Fn(f64, Option<f64>) -> bool,
    to_f64: impl Fn(T) -> f64,
) where
    T: Copy + Default,
{
    for b in 0..bands {
        let nd = nodatas[b];
        for x in &mut v[b * n..(b + 1) * n] {
            let val = to_f64(*x);
            if nd_match(val, nd) {
                *x = T::default();
            }
        }
    }
}

fn clamp_signed<T>(
    v: &mut [T],
    n: usize,
    bands: usize,
    nodatas: &[Option<f64>],
    nd_match: impl Fn(f64, Option<f64>) -> bool,
    to_f64: impl Fn(T) -> f64,
) where
    T: Copy + Default,
{
    for b in 0..bands {
        let nd = nodatas[b];
        for x in &mut v[b * n..(b + 1) * n] {
            let val = to_f64(*x);
            if val < 0.0 || nd_match(val, nd) {
                *x = T::default();
            }
        }
    }
}

// ------------------------------------------------------------------ sources
fn source_copernicus(
    bbox: [f64; 4],
    data: &Path,
    out: &Path,
) -> Result<(Vec<String>, Vec<String>)> {
    let cop30 = tile_list(COP30_BASE, data, "cop30")?;
    let mut cop90: Option<HashSet<String>> = None;
    let mut urls: Vec<String> = Vec::new();
    let mut ocean: Vec<String> = Vec::new();
    for (lat, lon) in cells(bbox) {
        let name = cop_name(lat, lon, "10");
        if cop30.contains(&name) {
            urls.push(cop_url(lat, lon));
            continue;
        }
        if cop90.is_none() {
            cop90 = Some(tile_list(COP90_BASE, data, "cop90")?);
        }
        if cop90
            .as_ref()
            .is_some_and(|set| set.contains(&cop_name(lat, lon, "30")))
        {
            return Err(unavailable(format!(
                "{name} is land in GLO-90 but not released in GLO-30 Public"
            )));
        }
        ocean.push(name);
    }
    if urls.is_empty() {
        return Err(unavailable("no Copernicus GLO-30 tile covers the bbox"));
    }
    for url in &urls {
        if !exists(url)? {
            return Err(unavailable(format!("listed tile not reachable: {url}")));
        }
    }
    for name in &ocean {
        println!("DEM: {name} has no tile (ocean per the official tile list); reads as 0 m");
    }
    let sources: Vec<String> = urls.iter().map(|u| format!("/vsicurl/{u}")).collect();
    mosaic(&sources, bbox, out, data, None)?;
    Ok((urls, ocean))
}

fn source_srtm(bbox: [f64; 4], data: &Path, out: &Path) -> Result<(Vec<String>, Vec<String>)> {
    let mut hgts: Vec<String> = Vec::new();
    let mut used: Vec<String> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    for (lat, lon) in cells(bbox) {
        let url = skadi_url(lat, lon);
        let fname = url.rsplit('/').next().unwrap_or("").to_string();
        let gz = data.join(&fname);
        if !gz.exists() {
            if !exists(&url)? {
                missing.push(url);
                continue;
            }
            let failed = (|| -> std::result::Result<(), String> {
                let resp = ureq::get(&url)
                    .set("User-Agent", UA)
                    .timeout(Duration::from_secs(300))
                    .call()
                    .map_err(|e| e.to_string())?;
                let mut file = File::create(&gz).map_err(|e| e.to_string())?;
                let mut reader = resp.into_reader();
                std::io::copy(&mut reader, &mut file).map_err(|e| e.to_string())?;
                Ok(())
            })();
            if let Err(e) = failed {
                let _ = std::fs::remove_file(&gz);
                return Err(unavailable(format!("{url}: {e}")));
            }
        }
        let hgt = gz.with_extension("");
        if !hgt.exists() {
            gunzip_file(&gz, &hgt)?;
        }
        hgts.push(hgt.to_string_lossy().into_owned());
        used.push(url);
    }
    if hgts.is_empty() {
        return Err(unavailable("no SRTM tile covers the bbox"));
    }
    for url in &missing {
        println!("DEM: no SRTM tile {url} (treated as nodata)");
    }
    mosaic(&hgts, bbox, out, data, Some(-32768.0))?;
    Ok((used, missing))
}

fn source_usgs(
    bbox: [f64; 4],
    data: &Path,
    out: &Path,
    resampling: Resampling,
) -> Result<(Vec<String>, Vec<String>)> {
    let urls: Vec<String> = cells(bbox)
        .into_iter()
        .map(|(lat, lon)| usgs_url(lat, lon))
        .collect();
    let mut gone: Vec<String> = Vec::new();
    for url in &urls {
        if !exists(url)? {
            gone.push(url.clone());
        }
    }
    if !gone.is_empty() {
        return Err(unavailable(format!(
            "3DEP 1/3\" tiles missing: {}",
            gone.join(", ")
        )));
    }
    let vrt = data.join("dem_tiles.vrt");
    let nad = data.join("dem_nad83.tif");
    let sources: Vec<String> = urls.iter().map(|u| format!("/vsicurl/{u}")).collect();
    let (band_meta, _, _) = write_vrt(&sources, &vrt, &MosaicOptions::default())?;
    translate_projwin_with_metadata(&vrt.to_string_lossy(), bbox, &nad, Some(&band_meta))?;
    warp_nad83_to_wgs84(&nad, out, resampling)?;
    Ok((urls, Vec::new()))
}

fn source_dispatch(
    kind: &str,
    bbox: [f64; 4],
    data: &Path,
    out: &Path,
    resampling: Resampling,
) -> Result<(Vec<String>, Vec<String>)> {
    match kind {
        "copernicus" => source_copernicus(bbox, data, out),
        "srtm_auto" => source_srtm(bbox, data, out),
        "usgs_auto" => source_usgs(bbox, data, out, resampling),
        other => Err(anyhow!("unknown source: {other}")),
    }
}

// ------------------------------------------------------------------ legacy
fn url_basename(url: &str) -> String {
    let no_frag = url.split('#').next().unwrap_or("");
    let no_query = no_frag.split('?').next().unwrap_or("");
    let path = match no_query.find("://") {
        Some(idx) => {
            let after = &no_query[idx + 3..];
            match after.find('/') {
                Some(p) => &after[p..],
                None => "",
            }
        }
        None => no_query,
    };
    path.rsplit('/').next().unwrap_or("").to_string()
}

fn gunzip_file(gz: &Path, out: &Path) -> Result<()> {
    let f = File::open(gz)?;
    let mut dec = MultiGzDecoder::new(BufReader::new(f));
    let mut dst = File::create(out)?;
    std::io::copy(&mut dec, &mut dst)?;
    dst.flush()?;
    Ok(())
}

fn download_legacy_url(url: &str, dest: &Path) -> Result<()> {
    let resp = ureq::get(url).timeout(Duration::from_secs(300)).call()?;
    let mut file = File::create(dest)?;
    let mut reader = resp.into_reader();
    std::io::copy(&mut reader, &mut file)?;
    file.flush()?;
    Ok(())
}

/// The original explicit kinds, unchanged: usgs_tiles, usgs_single, srtm+url.
pub fn prepare_legacy_dem(dem: &Value, bbox: [f64; 4], data: &Path) -> Result<()> {
    let kind_value = dem.get("kind");
    let kind = match kind_value.and_then(Value::as_str) {
        Some(k) => k,
        None => {
            return Err(anyhow!(
                "unknown DEM kind: {}",
                kind_value.map(py_str).unwrap_or_else(|| "None".to_string())
            ));
        }
    };
    let wgs = data.join("dem_wgs84.tif");
    let resampling = dem_resampling(dem)?;

    match kind {
        "usgs_tiles" => {
            let tiles = dem
                .get("tiles")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow!("DEM 'usgs_tiles' requires 'tiles'"))?;
            let list: Vec<String> = tiles
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| anyhow!("DEM tile URL must be a string"))
                })
                .collect::<Result<_>>()?;
            let sources: Vec<String> = list.iter().map(|u| format!("/vsicurl/{u}")).collect();
            let vrt = data.join("dem_tiles.vrt");
            let (band_meta, _, _) = write_vrt(&sources, &vrt, &MosaicOptions::default())?;
            let nad = data.join("dem_nad83.tif");
            translate_projwin_with_metadata(&vrt.to_string_lossy(), bbox, &nad, Some(&band_meta))?;
            warp_nad83_to_wgs84(&nad, &wgs, resampling)?;
        }
        "usgs_single" => {
            let url = dem
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("DEM 'usgs_single' requires 'url'"))?;
            let source = format!("/vsicurl/{url}");
            let nad = data.join("dem_nad83.tif");
            translate_projwin(&source, bbox, &nad)?;
            warp_nad83_to_wgs84(&nad, &wgs, resampling)?;
        }
        "srtm" => {
            let url = dem
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("DEM 'srtm' requires 'url'"))?;
            let gz = data.join(url_basename(url));
            if !gz.exists() {
                download_legacy_url(url, &gz)?;
            }
            let hgt = gz.with_extension("");
            if !hgt.exists() {
                gunzip_file(&gz, &hgt)?;
            }
            translate_projwin(&hgt.to_string_lossy(), bbox, &wgs)?;
        }
        other => bail!("unknown DEM kind: {other}"),
    }
    Ok(())
}

// ------------------------------------------------------------------ prepare
fn write_dem_source_json(path: &Path, record: &serde_json::Map<String, Value>) -> Result<()> {
    let value = Value::Object(record.clone());
    let mut buf = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
    value.serialize(&mut ser)?;
    buf.push(b'\n');
    std::fs::write(path, buf)?;
    Ok(())
}

/// Resolve the chain, write dem_wgs84.tif + dem_source.json, return family.
pub fn prepare(dem: &Value, bbox: [f64; 4], data: &Path) -> Result<String> {
    let out = data.join("dem_wgs84.tif");
    let chain = candidates(dem, bbox)?;
    let resampling = dem_resampling(dem)?;
    let mut errors: Vec<String> = Vec::new();
    for (i, kind) in chain.iter().enumerate() {
        match source_dispatch(kind, bbox, data, &out, resampling) {
            Ok((tiles, gaps)) => {
                let fam = family(kind);
                let sea = sea_mode(dem, Some(&fam))?;
                if sea == "clamp" {
                    clamp_sea(&out)?;
                }
                let requested = dem
                    .get("kind")
                    .cloned()
                    .unwrap_or_else(|| Value::String("auto".to_string()));
                let mut record = serde_json::Map::new();
                record.insert("family".to_string(), Value::String(fam.clone()));
                record.insert("kind".to_string(), Value::String(kind.clone()));
                record.insert("requested".to_string(), requested);
                record.insert(
                    "tiles".to_string(),
                    Value::Array(tiles.iter().cloned().map(Value::String).collect()),
                );
                record.insert(
                    "gaps".to_string(),
                    Value::Array(gaps.iter().cloned().map(Value::String).collect()),
                );
                record.insert("sea".to_string(), Value::String(sea.clone()));
                record.insert(
                    "vertical_datum".to_string(),
                    Value::String(vertical_datum(&fam).to_string()),
                );
                record.insert(
                    "resolution".to_string(),
                    Value::String(dem_resolution_label(&fam).to_string()),
                );
                record.insert(
                    "fallback_from".to_string(),
                    Value::Array(errors.iter().cloned().map(Value::String).collect()),
                );
                write_dem_source_json(&data.join("dem_source.json"), &record)?;
                let credit = terrain_credit(&fam);
                let datum = vertical_datum(&fam);
                let mut msg = format!(
                    "DEM: {credit} ({kind}), {} tile(s), sea={sea}, heights {datum}",
                    tiles.len()
                );
                if !errors.is_empty() {
                    msg.push_str(&format!(
                        "; after fallback from {}",
                        py_repr_strings(&errors)
                    ));
                }
                println!("{msg}");
                return Ok(fam);
            }
            Err(e) => {
                if let Some(d) = e.downcast_ref::<DemUnavailable>() {
                    let exc = d.0.clone();
                    errors.push(format!("{kind}: {exc}"));
                    if i + 1 < chain.len() {
                        println!(
                            "DEM WARNING: {kind} unavailable ({exc}); FALLING BACK to {}",
                            chain[i + 1]
                        );
                    }
                    continue;
                }
                return Err(e);
            }
        }
    }
    bail!("no DEM source could cover the bbox: {}", errors.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tile_naming() {
        assert_eq!(
            cop_name(42, 10, "10"),
            "Copernicus_DSM_COG_10_N42_00_E010_00_DEM"
        );
        assert_eq!(
            cop_name(-3, 40, "10"),
            "Copernicus_DSM_COG_10_S03_00_E040_00_DEM"
        );
        assert_eq!(
            skadi_url(9, -80),
            "https://s3.amazonaws.com/elevation-tiles-prod/skadi/N09/N09W080.hgt.gz"
        );
        assert_eq!(
            usgs_url(44, -105),
            "https://prd-tnm.s3.amazonaws.com/StagedProducts/Elevation/13/TIFF/current/n45w105/USGS_13_n45w105.tif"
        );
    }

    #[test]
    fn legacy_and_sea_rules() {
        assert!(is_legacy(&json!({"kind": "usgs_single", "url": "x"})));
        assert!(is_legacy(&json!({"kind": "usgs_tiles", "tiles": []})));
        assert!(is_legacy(&json!({"kind": "srtm", "url": "x"})));
        assert!(!is_legacy(&json!({"kind": "srtm"})));
        assert!(!is_legacy(&json!({"kind": "auto"})));
        assert!(!is_legacy(&Value::Null));

        assert_eq!(
            sea_mode(&json!({"kind": "auto"}), Some("copernicus")).unwrap(),
            "clamp"
        );
        assert_eq!(
            sea_mode(&json!({"kind": "auto"}), Some("srtm")).unwrap(),
            "clamp"
        );
        assert_eq!(
            sea_mode(&json!({"kind": "auto"}), Some("usgs")).unwrap(),
            "keep"
        );
        assert_eq!(sea_mode(&json!({"kind": "srtm"}), None).unwrap(), "keep");
        assert_eq!(
            sea_mode(&json!({"kind": "usgs_single"}), None).unwrap(),
            "keep"
        );
        assert_eq!(
            sea_mode(&json!({"kind": "auto", "sea": "keep"}), Some("copernicus")).unwrap(),
            "keep"
        );
        assert!(sea_mode(&json!({"kind": "auto", "sea": "bad"}), Some("copernicus")).is_err());
    }

    #[test]
    fn candidates_planning() {
        let us = [-104.787, 44.532, -104.648, 44.649];
        assert_eq!(planned_family(&json!({}), us).unwrap(), "usgs");
        assert_eq!(
            candidates(&json!({}), us).unwrap(),
            vec!["usgs_auto", "copernicus", "srtm_auto"]
        );
        let tr = [38.8, 37.15, 39.0, 37.3];
        assert_eq!(planned_family(&json!({}), tr).unwrap(), "copernicus");
        assert_eq!(
            planned_family(&json!({"kind": "copernicus"}), tr).unwrap(),
            "copernicus"
        );
        assert_eq!(
            planned_family(&json!({"kind": "srtm"}), tr).unwrap(),
            "srtm"
        );
        assert_eq!(
            planned_family(&json!({"kind": "srtm", "url": "u"}), tr).unwrap(),
            "srtm"
        );
        assert_eq!(
            candidates(&json!({"kind": "copernicus", "fallback": false}), tr).unwrap(),
            vec!["copernicus"]
        );
        assert_eq!(
            candidates(&json!({"kind": "auto", "fallback": false}), us).unwrap(),
            vec!["usgs_auto", "copernicus"]
        );
        assert!(planned_family(&json!({"kind": "bogus"}), us).is_err());
        assert!(candidates(&json!({"kind": "bogus"}), us).is_err());
    }

    #[test]
    fn dem_resampling_defaults_to_bilinear() {
        assert_eq!(dem_resampling(&json!({})).unwrap(), Resampling::Bilinear);
        assert_eq!(
            dem_resampling(&json!({"resampling": "cubic"})).unwrap(),
            Resampling::Cubic
        );
        assert_eq!(
            dem_resampling(&json!({"resampling": "nearest"})).unwrap(),
            Resampling::Nearest
        );
        assert!(dem_resampling(&json!({"resampling": "bogus"})).is_err());
        assert!(dem_resampling(&json!({"resampling": 3})).is_err());
    }

    #[test]
    fn snapping_matches_python() {
        let r = 9.25925926922e-05;
        let (w, s, e, n) = snap([-104.787, 44.532, -104.648, 44.649], r, r);
        assert_eq!(w, -104.78708344605909);
        assert_eq!(s, 44.531990788646475);
        assert_eq!(e, -104.64791677924272);
        assert_eq!(n, 44.64902782580942);
        let rx = format!("{:.16}", (1.0f64 / 3600.0)).parse::<f64>().unwrap();
        let (w, s, e, n) = snap([10.084, 42.722, 10.226, 42.846], rx, rx);
        assert_eq!(w, 10.083750000000807);
        assert_eq!(e, 10.226250000000817);
        assert_eq!(s, 42.72180555555897);
        assert_eq!(n, 42.84625000000342);
    }

    #[test]
    fn audit_requires_source_record_for_non_legacy_dem() {
        let dir = std::env::temp_dir().join(format!(
            "landnav-dem-record-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let bbox = json!([-106.26, 32.74, -106.20, 32.80]);
        let auto = json!({"prep": {"bbox": bbox, "dem": {"kind": "auto"}}});
        let legacy = json!({"prep": {"bbox": bbox, "dem": {"kind": "usgs_single"}}});
        assert!(terrain_family_for_audit(&auto, &dir).is_err());
        assert!(terrain_family_for_audit(&legacy, &dir).is_ok());
        std::fs::write(dir.join("dem_source.json"), br#"{"family":"copernicus"}"#).unwrap();
        assert_eq!(terrain_family_for_audit(&auto, &dir).unwrap(), "copernicus");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clamp_sea_zeroes_nan_and_negative_floats() {
        let dir = std::env::temp_dir().join(format!(
            "landnav-clamp-sea-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dem.tif");
        let mut ds = terrio::ops::create::create_raster(
            None,
            &terrio::ops::create::CreateOptions {
                size: Some((2, 2)),
                data_type: Some(DataType::F64),
                crs: Some(SpatialRef::from_epsg(4326).unwrap()),
                bbox: Some([0.0, 0.0, 0.02, 0.02]),
                ..Default::default()
            },
        )
        .unwrap();
        if let RasterData::F64(v) = &mut ds.raster.data {
            v.copy_from_slice(&[-5.0, f64::NAN, 2.0, 7.0]);
        }
        write_geotiff(&ds, &path).unwrap();
        clamp_sea(&path).unwrap();
        let out = terrio::open_raster(path.to_str().unwrap()).unwrap();
        if let RasterData::F64(v) = &out.raster.data {
            assert_eq!(v.as_slice(), &[0.0, 0.0, 2.0, 7.0]);
        } else {
            panic!("expected F64 output");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

//! Local geodesy helpers: UTM zone/MGRS checks and pure-Rust CRS transforms.
//!
//! Projection math uses `terrio-crs` (the same engine already linked by the
//! raster/vector stack), so command generation and config validation do not
//! need to spawn `rustgis-cli` for coordinate conversions.

use anyhow::{Context, Result, bail};
use mgrs_convert::{LatLon, Precision};
use terrio::crs::{SpatialRef, Transformer};

/// Parse an `EPSG:xxxx` authority string into its numeric code.
pub fn epsg_code(crs: &str) -> Result<u32> {
    let (authority, code) = crs
        .split_once(':')
        .with_context(|| format!("CRS must be EPSG:<code>, got {crs:?}"))?;
    if !authority.eq_ignore_ascii_case("EPSG") {
        bail!("CRS must be EPSG:<code>, got {crs:?}");
    }
    code.parse::<u32>()
        .with_context(|| format!("invalid EPSG code in {crs:?}"))
}

fn srs(crs: &str) -> Result<SpatialRef> {
    SpatialRef::from_epsg(epsg_code(crs)?).map_err(|e| anyhow::anyhow!("{crs}: {e}"))
}

fn wgs84() -> Result<SpatialRef> {
    SpatialRef::from_epsg(4326).map_err(|e| anyhow::anyhow!("EPSG:4326: {e}"))
}

/// Transform longitude/latitude (degrees) to projected easting/northing.
pub fn lonlat_to_projected(lon: f64, lat: f64, crs: &str) -> Result<(f64, f64)> {
    let src = wgs84()?;
    let dst = srs(crs)?;
    let tr = Transformer::new(&src, &dst).map_err(|e| anyhow::anyhow!("{crs}: {e}"))?;
    tr.transform(lon, lat)
        .map_err(|e| anyhow::anyhow!("{crs}: transform lon/lat failed: {e}"))
}

/// Transform projected easting/northing to longitude/latitude (degrees).
pub fn projected_to_lonlat(x: f64, y: f64, crs: &str) -> Result<(f64, f64)> {
    let src = srs(crs)?;
    let dst = wgs84()?;
    let tr = Transformer::new(&src, &dst).map_err(|e| anyhow::anyhow!("{crs}: {e}"))?;
    tr.transform(x, y)
        .map_err(|e| anyhow::anyhow!("{crs}: transform easting/northing failed: {e}"))
}

/// UTM zone for a WGS 84 coordinate (standard zone rules, including Norway
/// and Svalbard exceptions). Returns `None` in UPS polar regions.
pub fn utm_zone(lon: f64, lat: f64) -> Result<Option<u8>> {
    let ll = LatLon::new(lat, lon).map_err(|e| anyhow::anyhow!("{lat},{lon}: {e}"))?;
    let zone = ll.to_utmups().zone();
    Ok((zone != 0).then_some(zone))
}

/// Grid convergence (east positive, degrees) for a projected point.
///
/// Follows the repo convention (`docs/CONFIG.md`): project the UTM point
/// `(E, N)` and `(E, N + 10 km)` to lon/lat and take the initial true bearing
/// of the second from the first. East of the UTM central meridian gives a
/// positive value.
pub fn grid_convergence_deg(east: f64, north: f64, crs: &str) -> Result<f64> {
    let (lon1, lat1) = projected_to_lonlat(east, north, crs)?;
    let (lon2, lat2) = projected_to_lonlat(east, north + 10_000.0, crs)?;
    let (p1, l1, p2, l2) = (
        lat1.to_radians(),
        lon1.to_radians(),
        lat2.to_radians(),
        lon2.to_radians(),
    );
    let dlon = l2 - l1;
    let x = dlon.sin() * p2.cos();
    let y = p1.cos() * p2.sin() - p1.sin() * p2.cos() * dlon.cos();
    Ok(x.atan2(y).to_degrees())
}

fn compact_square(mgrs: &mgrs_convert::Mgrs) -> String {
    // Precision 0 renders as two-digit zone + band + two square letters.
    let raw = mgrs.to_string();
    let split = raw.len().saturating_sub(2);
    let (gzd, square) = raw.split_at(split);
    let gzd = gzd.strip_prefix('0').unwrap_or(gzd);
    format!("{gzd} {square}")
}

/// The 100 km MGRS square ID at a lat/lon, formatted like the area configs
/// (e.g. `"16S GC"`, `"5Q KB"`).
pub fn mgrs_square(lat: f64, lon: f64) -> Result<String> {
    let ll = LatLon::new(lat, lon).map_err(|e| anyhow::anyhow!("{lat},{lon}: {e}"))?;
    let precision = Precision::new(0).map_err(|e| anyhow::anyhow!("MGRS precision: {e}"))?;
    Ok(compact_square(&ll.to_mgrs(precision)))
}

/// Compact MGRS reference at a chosen digit-pair precision (0..=5).
pub fn mgrs_reference(lat: f64, lon: f64, precision: u8) -> Result<String> {
    let ll = LatLon::new(lat, lon).map_err(|e| anyhow::anyhow!("{lat},{lon}: {e}"))?;
    let p = Precision::new(precision).map_err(|e| anyhow::anyhow!("MGRS precision: {e}"))?;
    Ok(ll.to_mgrs(p).to_string())
}

/// Human-readable 100 m MGRS grid reference for the grid-reference box
/// example, e.g. `"16S GC 845 285"`.
pub fn mgrs_grid_reference(lat: f64, lon: f64) -> Result<String> {
    let ll = LatLon::new(lat, lon).map_err(|e| anyhow::anyhow!("{lat},{lon}: {e}"))?;
    let precision = Precision::new(3).map_err(|e| anyhow::anyhow!("MGRS precision: {e}"))?;
    let raw = ll.to_mgrs(precision).to_string();
    if raw.len() < 11 {
        bail!("unexpected MGRS reference {raw:?}");
    }
    // Display format for precision 3: zone(2) band(1) square(2) e(3) n(3).
    // UPS has no zone digits; landnav sheets are UTM, so require the 11-char form.
    let (zone, band, square) = (&raw[..2], &raw[2..3], &raw[3..5]);
    let (e, n) = (&raw[5..8], &raw[8..11]);
    let zone = zone.strip_prefix('0').unwrap_or(zone);
    Ok(format!("{zone}{band} {square} {e} {n}"))
}

/// Normalize an MGRS square label like `"16S GC"` or `"16sgc"` to `"16S GC"`.
pub fn normalize_mgrs_square(text: &str) -> String {
    let compact: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_uppercase)
        .collect();
    let compact = compact.strip_prefix('0').unwrap_or(&compact).to_string();
    let mut chars: Vec<char> = compact.chars().collect();
    if chars.len() >= 4 {
        let tail = chars.split_off(chars.len() - 2);
        format!(
            "{} {}",
            chars.into_iter().collect::<String>(),
            tail.into_iter().collect::<String>()
        )
    } else {
        compact
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epsg_and_wgs84_transforms_match_known_points() {
        // White Sands centre from areas/white_sands.json (rustgis-cli gives
        // 384499.999, 3628500.0 for this point).
        let (e, n) = lonlat_to_projected(-106.233431168, 32.788376063, "EPSG:32613").unwrap();
        assert!((e - 384_500.0).abs() < 0.01, "easting {e}");
        assert!((n - 3_628_500.0).abs() < 0.01, "northing {n}");
        let (lon, lat) = projected_to_lonlat(384_500.0, 3_628_500.0, "EPSG:32613").unwrap();
        assert!((lon + 106.233431168).abs() < 1e-7, "lon {lon}");
        assert!((lat - 32.788376063).abs() < 1e-7, "lat {lat}");
    }

    #[test]
    fn mgrs_square_and_reference() {
        assert_eq!(mgrs_square(33.807646732, -84.142708696).unwrap(), "16S GC");
        assert_eq!(mgrs_square(19.416750963, -155.261765003).unwrap(), "5Q KB");
        assert_eq!(mgrs_square(42.78421587, 10.155349432).unwrap(), "32T NN");
        assert_eq!(mgrs_square(32.788376063, -106.233431168).unwrap(), "13S CS");
        assert_eq!(normalize_mgrs_square("5q kb"), "5Q KB");
        assert_eq!(normalize_mgrs_square("13ÉS"), "13 ÉS");
        assert_eq!(normalize_mgrs_square("éééé"), "ÉÉ ÉÉ");
        assert_eq!(normalize_mgrs_square("é"), "É");
        let ref3 = mgrs_reference(32.788376063, -106.233431168, 3).unwrap();
        assert!(ref3.starts_with("13SCS"), "{ref3}");
        let human = mgrs_grid_reference(32.788376063, -106.233431168).unwrap();
        assert!(human.starts_with("13S CS "), "{human}");
        assert_eq!(human.split_whitespace().count(), 4, "{human}");
    }

    #[test]
    fn utm_zones_match_configs() {
        assert_eq!(utm_zone(-106.233431168, 32.788376063).unwrap(), Some(13));
        assert_eq!(utm_zone(-84.142708696, 33.807646732).unwrap(), Some(16));
        assert_eq!(utm_zone(-155.261765003, 19.416750963).unwrap(), Some(5));
        assert_eq!(utm_zone(10.155349432, 42.78421587).unwrap(), Some(32));
    }

    #[test]
    fn grid_convergence_matches_config_convention() {
        // (east, north, crs, expected six-decimal value).
        for (east, north, crs, expected) in [
            (764_500.0, 3_744_500.0, "EPSG:32616", 1.585238f64),
            (384_500.0, 3_628_500.0, "EPSG:32613", -0.665671),
            (262_500.0, 2_148_500.0, "EPSG:32605", -0.749439),
            (594_500.0, 4_737_500.0, "EPSG:32632", 0.782644),
        ] {
            let got = grid_convergence_deg(east, north, crs).unwrap();
            assert!(
                (got - expected).abs() < 1e-5,
                "{crs} at {east},{north}: got {got}, expected {expected}"
            );
        }
    }
}

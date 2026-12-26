use serde_json::{Value, json};
use std::sync::LazyLock;

pub const SCALE: f64 = 50000.0;
pub const COPERNICUS_NOTICE: &str = "produced using Copernicus WorldDEM-30 © DLR e.V. 2010-2014 and © Airbus Defence and Space GmbH 2014-2018 provided under COPERNICUS by the European Union and ESA; all rights reserved";
pub const LEGEND_FIT: &str = "adjustSize";

/// Brand imprint text for a mode (`public` or `client`), or None for `none`.
pub fn brand_text(mode: &str) -> Option<&'static str> {
    match mode {
        "public" => Some("RAVENWOOD SOFTWARE  •  SOPER, OK  •  RAVENWOODSOFTWARE.DEV"),
        "client" => Some("Cartography by Ravenwood Software"),
        _ => None,
    }
}

/// Per-mode producer imprint styles.
pub static BRAND_STYLE: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "public": {
            "size": 5.4,
            "color": "#2B2B2B",
            "letterSpacing": 0.35,
        },
        "client": {
            "size": 5.0,
            "color": "#555555",
            "italic": true,
        },
    })
});

pub fn brand_style(mode: &str) -> Option<Value> {
    BRAND_STYLE.get(mode).cloned()
}

/// The standard grid element object (without crs filled in).
pub fn grid_defaults() -> Value {
    json!({
        "kind": "grid",
        "frame": 1,
        "type": "measured",
        "crs": null,
        "step": 1000,
        "mgrs": false,
        "short": true,
        "labels": true,
        "style": "linesAndTicks",
        "color": "#1B1B1B",
        "width": 0.35,
        "edges": ["top", "bottom", "left", "right"],
        "labelSize": 7,
    })
}

/// The standard relief layer settings.
pub fn relief_defaults() -> Value {
    json!({
        "type": "shadedRelief",
        "ramp": "Terrain",
        "balanced": true,
        "grey": true,
        "transparency": 100,
    })
}

/// The standard layer style command map: {layer: {command: kwargs}}.
pub fn style_defaults() -> Value {
    json!({
        "Vegetation": {
            "layer.color": {"color": "#A8C88A"},
            "layer.outline": {"color": "#A8C88A", "width": 0},
            "layer.transparency": {"value": 18},
        },
        "Water": {
            "layer.color": {"color": "#BFD9F2"},
            "layer.outline": {"color": "#6E9CC4", "width": 0.25},
        },
        "Intermediate Contours": {
            "layer.lineStrokes": {"strokes": [{"color": "#B99770", "width": 0.32}]},
        },
        "Index Contours": {
            "layer.lineStrokes": {"strokes": [{"color": "#7A4B22", "width": 0.85}]},
        },
        "Streams": {
            "layer.lineStrokes": {"strokes": [{"color": "#2E6FA8", "width": 0.65}]},
        },
        "Trails": {
            "layer.lineStrokes": {"strokes": [{"color": "#666666", "width": 0.45, "dash": [2, 2]}]},
        },
        "Local Roads": {
            "layer.lineStrokes": {"strokes": [{"color": "#222222", "width": 0.6}]},
        },
        "Main Roads": {
            "layer.lineStrokes": {"strokes": [{"color": "#B03A2E", "width": 1.15}]},
        },
        "Buildings": {
            "layer.color": {"color": "#4A4A4A"},
            "layer.outline": {"color": "#222222", "width": 0.2},
        },
        "Places": {
            "layer.marker": {"shape": "square", "size": 1.9},
            "layer.color": {"color": "#222222"},
        },
        "Peaks": {
            "layer.marker": {"shape": "circle", "size": 1.2},
            "layer.color": {"color": "#222222"},
            // RustGIS defaults a point marker's outline to white at 1 pt,
            // covering the 1.2 pt fill and rendering a white spot-elevation dot.
            "layer.outline": {"color": "#222222", "width": 0.2},
        },
        "Ancient Sites": {
            "layer.marker": {"shape": "triangle", "size": 3.2},
            "layer.color": {"color": "#8B0000"},
        },
        "Zoning": {
            "layer.symbology": {"type": "unique", "field": "ZONEDIST"},
            "layer.transparency": {"value": 55},
            "layer.outline": {"color": "#7A6B8C", "width": 0.1},
        },
        "Parcels": {
            "layer.color": {"color": "#00000000"},
            "layer.outline": {"color": "#444444", "width": 0.12},
        },
        "Walmart": {
            "layer.marker": {"shape": "star", "size": 3.0},
            "layer.color": {"color": "#B03A2E"},
        },
        "Census Housing": {
            "layer.symbology": {
                "type": "graduated",
                "field": "TOTAL_HOUSING",
                "method": "manual",
                "breaks": [0, 10, 50, 150],
                "ramp": "Ember",
            },
            "layer.transparency": {"value": 75},
            "layer.outline": {"color": "#7A4B22", "width": 0.08},
        },
    })
}

/// Shared label profiles loaded from `src/label_profiles.json` so defaults
/// stay in one table. `"classic"` preserves the legacy label command stream;
/// `"cartographic"` is the richer profile for new sheets.
pub static LABEL_PROFILES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("label_profiles.json"))
        .expect("src/label_profiles.json must be valid JSON")
});

pub const LABEL_PROFILE_NAMES: [&str; 2] = ["classic", "cartographic"];

/// Return the shared label profile named `name` (`classic` default).
pub fn label_profile(name: &str) -> Value {
    LABEL_PROFILES.get(name).cloned().unwrap_or_else(|| {
        panic!("unknown label_profile {name:?}");
    })
}

/// Defaults for one label layer in the named profile (empty object when the
/// layer has no defaults).
pub fn label_defaults_for(profile: &str, layer: &str) -> Value {
    label_profile(profile)
        .get("labels")
        .and_then(|v| v.get(layer))
        .cloned()
        .unwrap_or_else(|| json!({}))
}

/// Global halo defaults for the named label profile.
pub fn label_halo_for(profile: &str) -> Value {
    label_profile(profile)
        .get("halo")
        .cloned()
        .unwrap_or_else(|| json!({}))
}

/// Defaults for one label layer in the `classic` profile.
pub fn label_defaults(layer: &str) -> Value {
    label_defaults_for("classic", layer)
}

/// Global halo defaults for the `classic` profile.
pub fn label_halo() -> Value {
    label_halo_for("classic")
}

/// Detailed 240 x 320 mm crop-sheet geometry.
pub fn detail_geometry() -> Value {
    json!({
        "page": {
            "orientation": "portrait",
            "width": 240,
            "height": 320,
            "template": "blank",
        },
        "frame": {"x": 20, "y": 22, "w": 200, "h": 240},
        "frame_geo": [20.0, 22.0, 200.0, 240.0],
        "frame_center": [120.0, 142.0],
        "neataline": {
            "kind": "rectangle",
            "x": 20,
            "y": 22,
            "w": 200,
            "h": 240,
            "fill": "#FFFFFF00",
            "outline": "#222222",
            "width": 1.0,
        },
        "legend": {
            "frame": 1,
            "title": "LEGEND",
            "x": 20,
            "y": 268,
            "w": 88,
            "h": 40,
            "columns": 2,
            "textSize": 7,
            "exclude": ["Relief", "Places"],
        },
        "scale_bar": {
            "frame": 1,
            "style": "alternating",
            "units": "meters",
            "divisions": 3,
            "subdivisions": 2,
            "x": 118,
            "y": 270,
            "w": 55,
            "h": 12,
            "textSize": 7,
        },
        "grid_box": {"x": 20, "y": 296, "w": 48, "h": 17},
        "decl_box": {"x": 176, "y": 266, "w": 38, "h": 30},
        "credit": {
            "x": 20,
            "y": 315,
            "w": 118,
            "h": 4,
            "size": 5.3,
            "color": "#555555",
        },
        "dem_notice": {
            "x": 72,
            "y": 308.3,
            "w": 148,
            "h": 4,
            "size": 4.2,
            "align": "right",
            "color": "#555555",
        },
        "brand_box": {
            "x": 114,
            "y": 303,
            "w": 106,
            "h": 4.5,
            "align": "right",
        },
        "title_x": 16,
        "title_w": 208,
        "subtitle": {"x": 20, "y": 16, "w": 200, "h": 5, "size": 8},
        "notes": {
            "contour_note": {
                "x": 118,
                "y": 282,
                "w": 56,
                "h": 5,
                "size": 8,
                "bold": true,
                "color": "#222222",
            },
            "utm_note": {
                "x": 118,
                "y": 288,
                "w": 56,
                "h": 4,
                "size": 6,
                "color": "#333333",
            },
            "vertical_note": {
                "x": 118,
                "y": 293,
                "w": 56,
                "h": 4,
                "size": 5.5,
                "color": "#333333",
            },
            "gm_text": {
                "x": 120,
                "y": 313,
                "w": 90,
                "h": 4,
                "size": 5.5,
                "align": "center",
                "color": "#333333",
            },
            "sheet_label": {
                "x": 94,
                "y": 297,
                "w": 70,
                "h": 4,
                "size": 6.5,
                "align": "right",
                "color": "#1B1B1B",
            },
        },
        "corner_positions": [
            [20, 17.0, 58, "left"],
            [162, 17.0, 58, "right"],
            [20, 263.1, 58, "left"],
            [162, 262.2, 58, "right"],
        ],
    })
}

/// Full 480 x 640 mm press-sheet geometry.
pub fn full_geometry() -> Value {
    json!({
        "page": {
            "orientation": "portrait",
            "width": 480,
            "height": 640,
            "template": "blank",
        },
        "frame": {"x": 20, "y": 22, "w": 440, "h": 560},
        "frame_geo": [20.0, 22.0, 440.0, 560.0],
        "frame_center": [240.0, 302.0],
        "neataline": {
            "kind": "rectangle",
            "x": 20,
            "y": 22,
            "w": 440,
            "h": 560,
            "fill": "#FFFFFF00",
            "outline": "#222222",
            "width": 1.0,
        },
        "legend": {
            "frame": 1,
            "title": "LEGEND",
            "x": 20,
            "y": 588,
            "w": 88,
            "h": 40,
            "columns": 2,
            "textSize": 7,
            "exclude": ["Relief", "Places"],
        },
        "scale_bar": {
            "frame": 1,
            "style": "alternating",
            "units": "meters",
            "divisions": 3,
            "subdivisions": 2,
            "x": 212.5,
            "y": 590,
            "w": 55,
            "h": 12,
            "textSize": 7,
        },
        "grid_box": {"x": 20, "y": 616, "w": 48, "h": 17},
        "decl_box": {"x": 416, "y": 586, "w": 38, "h": 30},
        "credit": {
            "x": 20,
            "y": 635,
            "w": 118,
            "h": 4,
            "size": 5.3,
            "color": "#555555",
        },
        "dem_notice": {
            "x": 312,
            "y": 628.3,
            "w": 148,
            "h": 4,
            "size": 4.2,
            "align": "right",
            "color": "#555555",
        },
        "brand_box": {
            "x": 354,
            "y": 623,
            "w": 106,
            "h": 4.5,
            "align": "right",
        },
        "title_x": 16,
        "title_w": 448,
        "subtitle": {"x": 20, "y": 16, "w": 440, "h": 5, "size": 8},
        "notes": {
            "contour_note": {
                "x": 200,
                "y": 602,
                "w": 80,
                "h": 5,
                "size": 8,
                "bold": true,
                "color": "#222222",
            },
            "utm_note": {
                "x": 200,
                "y": 608,
                "w": 80,
                "h": 4,
                "size": 6,
                "color": "#333333",
            },
            "vertical_note": {
                "x": 200,
                "y": 613,
                "w": 80,
                "h": 4,
                "size": 5.5,
                "color": "#333333",
            },
            "gm_text": {
                "x": 240,
                "y": 633,
                "w": 90,
                "h": 4,
                "size": 5.5,
                "align": "center",
                "color": "#333333",
            },
            "sheet_label": {
                "x": 205,
                "y": 618,
                "w": 70,
                "h": 4,
                "size": 6.5,
                "align": "center",
                "color": "#1B1B1B",
            },
        },
        "corner_positions": [
            [20, 17.0, 58, "left"],
            [402, 17.0, 58, "right"],
            [20, 583.1, 58, "left"],
            [402, 582.2, 58, "right"],
        ],
    })
}

/// Page/frame/collar geometry for the area's sheet_profile.
pub fn geometry_for(cfg: &Value) -> Value {
    match cfg
        .get("sheet_profile")
        .and_then(Value::as_str)
        .unwrap_or("detail")
    {
        "full" => full_geometry(),
        _ => detail_geometry(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spot_elevation_marker_has_dark_outline() {
        let peaks = style_defaults();
        assert_eq!(
            peaks["Peaks"]["layer.outline"],
            json!({"color": "#222222", "width": 0.2})
        );
    }

    #[test]
    fn shared_label_profiles_are_loaded() {
        assert_eq!(LABEL_PROFILE_NAMES, ["classic", "cartographic"]);
        let classic = label_profile("classic");
        assert_eq!(classic["halo"]["haloWidth"], json!(1));
        assert_eq!(classic["labels"]["Places"]["size"], json!(8));
        assert_eq!(classic["labels"]["Places"]["bold"], json!(true));
        assert_eq!(label_defaults("Streams")["repeat"], json!(500));
        assert_eq!(label_halo()["haloWidth"], json!(1));

        let carto = label_profile("cartographic");
        assert_eq!(carto["halo"]["haloWidth"], json!(0.9));
        assert_eq!(carto["labels"]["Streams"]["italic"], json!(true));
        assert_eq!(carto["labels"]["Water"]["italic"], json!(true));
        assert_eq!(carto["labels"]["Main Roads"]["obstacleWeight"], json!(7));
        assert_eq!(
            carto["labels"]["Local Roads"]["removeDuplicates"],
            json!(240)
        );
    }
}

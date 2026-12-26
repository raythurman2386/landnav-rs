//! Core OSM API fetch fallback: tiled map calls -> `os_<name>.json` caches.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use crate::cartography::py_float_str;
use crate::util::{atomic_write, py_json_dumps};
use anyhow::{Context, Result, anyhow, bail};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde_json::{Map, Value};

const API: &str = "https://api.openstreetmap.org/api/0.6/map?bbox=";

/// Ordered map preserving first-insertion order, like Python's `dict`.
struct Ordered<T> {
    items: Vec<(i64, T)>,
    index: HashMap<i64, usize>,
}

impl<T> Ordered<T> {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            index: HashMap::new(),
        }
    }

    fn insert(&mut self, id: i64, value: T) {
        if let Some(&i) = self.index.get(&id) {
            self.items[i].1 = value;
        } else {
            self.index.insert(id, self.items.len());
            self.items.push((id, value));
        }
    }

    fn len(&self) -> usize {
        self.items.len()
    }
}

struct NodeData {
    lon: f64,
    lat: f64,
    tags: Map<String, Value>,
}

struct WayData {
    refs: Vec<i64>,
    tags: Map<String, Value>,
}

struct ParsedXml {
    nodes: Vec<(i64, NodeData)>,
    ways: Vec<(i64, WayData)>,
}

/// True when `path` holds a complete `{"elements": [...]}` cache.
pub fn cache_ok(path: &Path) -> bool {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return false,
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return false,
    };
    matches!(value.get("elements"), Some(Value::Array(_)))
}

// ------------------------------------------------------------------ URL helpers

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'~')
}

/// `urllib.parse.quote_plus` (default safe chars).
pub(crate) fn urlencode_plus(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if is_unreserved(b) {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// `urllib.parse.quote(s, safe=safe)`.
fn quote_with_safe(s: &str, safe: &[u8]) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if is_unreserved(b) || safe.contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

// ------------------------------------------------------------------ XML parsing

fn attr_value(
    el: &BytesStart<'_>,
    decoder: quick_xml::encoding::Decoder,
) -> Result<HashMap<String, String>> {
    let mut map = HashMap::new();
    for attr in el.attributes() {
        let attr = attr?;
        let key = std::str::from_utf8(attr.key.as_ref())
            .context("invalid UTF-8 XML attribute name")?
            .to_string();
        let value = attr.decode_and_unescape_value(decoder)?.into_owned();
        map.insert(key, value);
    }
    Ok(map)
}

fn parse_xml(text: &str) -> Result<ParsedXml> {
    let mut reader = Reader::from_str(text);
    let decoder = reader.decoder();

    enum Cur {
        Node {
            id: i64,
            lon: f64,
            lat: f64,
            tags: Map<String, Value>,
        },
        Way {
            id: i64,
            refs: Vec<i64>,
            tags: Map<String, Value>,
        },
    }

    fn apply_child(cur: &mut Option<Cur>, name: &[u8], attrs: &HashMap<String, String>) {
        match name {
            b"tag" => {
                let Some(c) = cur.as_mut() else { return };
                let k = attrs.get("k").cloned().unwrap_or_default();
                let v = attrs
                    .get("v")
                    .map(|v| Value::String(v.clone()))
                    .unwrap_or(Value::Null);
                let tags = match c {
                    Cur::Node { tags, .. } | Cur::Way { tags, .. } => tags,
                };
                tags.insert(k, v);
            }
            b"nd" => {
                if let Some(Cur::Way { refs, .. }) = cur.as_mut()
                    && let Some(r) = attrs.get("ref").and_then(|s| s.parse::<i64>().ok())
                {
                    refs.push(r);
                }
            }
            _ => {}
        }
    }

    fn start_element(
        name: &[u8],
        attrs: &HashMap<String, String>,
        cur: &mut Option<Cur>,
        nodes: &mut Ordered<NodeData>,
        ways: &mut Ordered<WayData>,
        empty: bool,
    ) -> Result<()> {
        match name {
            b"node" => {
                let id: i64 = attrs
                    .get("id")
                    .ok_or_else(|| anyhow!("node missing id"))?
                    .parse()
                    .context("invalid node id")?;
                let lon: f64 = attrs
                    .get("lon")
                    .ok_or_else(|| anyhow!("node missing lon"))?
                    .parse()
                    .context("invalid node lon")?;
                let lat: f64 = attrs
                    .get("lat")
                    .ok_or_else(|| anyhow!("node missing lat"))?
                    .parse()
                    .context("invalid node lat")?;
                let node = NodeData {
                    lon,
                    lat,
                    tags: Map::new(),
                };
                if empty {
                    nodes.insert(id, node);
                } else {
                    *cur = Some(Cur::Node {
                        id,
                        lon,
                        lat,
                        tags: Map::new(),
                    });
                }
            }
            b"way" => {
                let id: i64 = attrs
                    .get("id")
                    .ok_or_else(|| anyhow!("way missing id"))?
                    .parse()
                    .context("invalid way id")?;
                if empty {
                    ways.insert(
                        id,
                        WayData {
                            refs: Vec::new(),
                            tags: Map::new(),
                        },
                    );
                } else {
                    *cur = Some(Cur::Way {
                        id,
                        refs: Vec::new(),
                        tags: Map::new(),
                    });
                }
            }
            b"tag" | b"nd" => apply_child(cur, name, attrs),
            _ => {}
        }
        Ok(())
    }

    let mut nodes = Ordered::new();
    let mut ways = Ordered::new();
    let mut cur: Option<Cur> = None;

    loop {
        match reader.read_event()? {
            Event::Start(e) => {
                let name = e.name();
                let name = name.as_ref().to_vec();
                let attrs = attr_value(&e, decoder)?;
                start_element(&name, &attrs, &mut cur, &mut nodes, &mut ways, false)?;
            }
            Event::Empty(e) => {
                let name = e.name();
                let name = name.as_ref().to_vec();
                let attrs = attr_value(&e, decoder)?;
                start_element(&name, &attrs, &mut cur, &mut nodes, &mut ways, true)?;
            }
            Event::End(e) => {
                let name = e.name();
                match name.as_ref() {
                    b"node" => {
                        if let Some(Cur::Node { id, lon, lat, tags }) = cur.take() {
                            nodes.insert(id, NodeData { lon, lat, tags });
                        }
                    }
                    b"way" => {
                        if let Some(Cur::Way { id, refs, tags }) = cur.take() {
                            ways.insert(id, WayData { refs, tags });
                        }
                    }
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    Ok(ParsedXml {
        nodes: nodes.items,
        ways: ways.items,
    })
}

// ------------------------------------------------------------------ HTTP fetch

enum XmlFetchError {
    TooManyNodes,
    Retry(String),
}

fn get_xml_body(url: &str) -> std::result::Result<Vec<u8>, XmlFetchError> {
    let req = ureq::get(url)
        .set("User-Agent", "landnav-test/1.0")
        .timeout(Duration::from_secs(180));
    match req.call() {
        Ok(resp) => {
            let mut body = Vec::new();
            resp.into_reader()
                .read_to_end(&mut body)
                .map_err(|e| XmlFetchError::Retry(e.to_string()))?;
            Ok(body)
        }
        Err(ureq::Error::Status(code, resp)) => {
            let text = resp.into_string().unwrap_or_default();
            if code == 400 && text.contains("too many nodes") {
                return Err(XmlFetchError::TooManyNodes);
            }
            let truncated: String = text.chars().take(80).collect();
            Err(XmlFetchError::Retry(format!("HTTP {} {}", code, truncated)))
        }
        Err(e) => Err(XmlFetchError::Retry(e.to_string())),
    }
}

fn fetch_xml(w: f64, s: f64, e: f64, n: f64, dir: &Path) -> Result<Option<ParsedXml>> {
    let key = format!("{:.6}_{:.6}_{:.6}_{:.6}", w, s, e, n);
    let cache = dir.join(format!("osm_api_{}.xml", key));
    if let Ok(meta) = std::fs::metadata(&cache)
        && meta.is_file()
        && meta.len() > 100
    {
        let parsed = std::fs::read(&cache)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|text| parse_xml(&text).ok());
        if let Some(parsed) = parsed {
            return Ok(Some(parsed));
        }
        let _ = std::fs::remove_file(&cache);
    }

    let coords = format!(
        "{},{},{},{}",
        py_float_str(w),
        py_float_str(s),
        py_float_str(e),
        py_float_str(n)
    );
    let url = format!("{}{}", API, quote_with_safe(&coords, b",-."));
    for attempt in 0..4 {
        match get_xml_body(&url) {
            Ok(body) => {
                let parsed = String::from_utf8(body.clone())
                    .map_err(|e| anyhow!(e.to_string()))
                    .and_then(|text| parse_xml(&text));
                match parsed {
                    Ok(parsed) => {
                        atomic_write(&cache, &body)
                            .with_context(|| format!("writing {}", cache.display()))?;
                        println!(
                            "  osm api tile {:.4},{:.4},{:.4},{:.4}: {} bytes",
                            w,
                            s,
                            e,
                            n,
                            body.len()
                        );
                        return Ok(Some(parsed));
                    }
                    Err(ex) => {
                        let msg: String = ex.to_string().chars().take(80).collect();
                        println!("  osm api retry {}: {}", attempt + 1, msg);
                        std::thread::sleep(Duration::from_secs(3 * (attempt + 1)));
                    }
                }
            }
            Err(XmlFetchError::TooManyNodes) => return Ok(None),
            Err(XmlFetchError::Retry(msg)) => {
                let msg: String = msg.chars().take(80).collect();
                println!("  osm api retry {}: {}", attempt + 1, msg);
                std::thread::sleep(Duration::from_secs(3 * (attempt + 1)));
            }
        }
    }
    bail!("OSM API failed for {},{},{},{}", w, s, e, n)
}

fn merge_parsed(parsed: ParsedXml, nodes: &mut Ordered<NodeData>, ways: &mut Ordered<WayData>) {
    for (id, node) in parsed.nodes {
        nodes.insert(id, node);
    }
    for (id, way) in parsed.ways {
        ways.insert(id, way);
    }
}

#[allow(clippy::too_many_arguments)]
fn collect(
    w: f64,
    s: f64,
    e: f64,
    n: f64,
    nodes: &mut Ordered<NodeData>,
    ways: &mut Ordered<WayData>,
    dir: &Path,
    depth: usize,
) -> Result<()> {
    match fetch_xml(w, s, e, n, dir)? {
        None => {
            if depth > 5 {
                bail!("cannot fetch oversized tile {},{},{},{}", w, s, e, n);
            }
            let wm = (w + e) / 2.0;
            let sm = (s + n) / 2.0;
            println!("  splitting tile {:.4},{:.4},{:.4},{:.4}", w, s, e, n);
            for (a, b, c, d) in [
                (w, s, wm, sm),
                (wm, s, e, sm),
                (w, sm, wm, n),
                (wm, sm, e, n),
            ] {
                collect(a, b, c, d, nodes, ways, dir, depth + 1)?;
            }
        }
        Some(parsed) => merge_parsed(parsed, nodes, ways),
    }
    Ok(())
}

fn node_value(id: i64, lon: f64, lat: f64, tags: &Map<String, Value>) -> Value {
    let mut m = Map::new();
    m.insert("type".into(), Value::String("node".into()));
    m.insert("id".into(), Value::from(id));
    m.insert(
        "lon".into(),
        serde_json::Number::from_f64(lon)
            .map(Value::Number)
            .unwrap_or(Value::Null),
    );
    m.insert(
        "lat".into(),
        serde_json::Number::from_f64(lat)
            .map(Value::Number)
            .unwrap_or(Value::Null),
    );
    m.insert("tags".into(), Value::Object(tags.clone()));
    Value::Object(m)
}

fn way_value(
    id: i64,
    refs: &[i64],
    tags: &Map<String, Value>,
    nodes: &HashMap<i64, (f64, f64)>,
) -> Option<Value> {
    let mut geom = Vec::new();
    for r in refs {
        if let Some(&(lon, lat)) = nodes.get(r) {
            let mut q = Map::new();
            q.insert(
                "lon".into(),
                serde_json::Number::from_f64(lon)
                    .map(Value::Number)
                    .unwrap_or(Value::Null),
            );
            q.insert(
                "lat".into(),
                serde_json::Number::from_f64(lat)
                    .map(Value::Number)
                    .unwrap_or(Value::Null),
            );
            geom.push(Value::Object(q));
        }
    }
    if geom.is_empty() {
        return None;
    }
    let mut m = Map::new();
    m.insert("type".into(), Value::String("way".into()));
    m.insert("id".into(), Value::from(id));
    m.insert("tags".into(), Value::Object(tags.clone()));
    m.insert("geometry".into(), Value::Array(geom));
    Some(Value::Object(m))
}

fn tag_str<'a>(tags: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    tags.get(key).and_then(Value::as_str)
}

pub fn fill_caches(dir: &Path, w: f64, s: f64, e: f64, n: f64) -> Result<()> {
    let names = [
        "lines",
        "water",
        "veg",
        "buildings",
        "places",
        "peaks",
        "sites",
    ];
    if names
        .iter()
        .all(|x| cache_ok(&dir.join(format!("os_{}.json", x))))
    {
        println!("osm api: all OSM caches present");
        return Ok(());
    }
    println!("osm api: fetching tiled OSM data (Overpass fallback)");
    let mut nodes: Ordered<NodeData> = Ordered::new();
    let mut ways: Ordered<WayData> = Ordered::new();
    let (nx, ny) = (5, 5);
    for i in 0..nx {
        for j in 0..ny {
            let tw = w + (e - w) * i as f64 / nx as f64;
            let te = w + (e - w) * (i + 1) as f64 / nx as f64;
            let ts = s + (n - s) * j as f64 / ny as f64;
            let tn = s + (n - s) * (j + 1) as f64 / ny as f64;
            collect(tw, ts, te, tn, &mut nodes, &mut ways, dir, 0)?;
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    println!("osm api: {} nodes, {} ways", nodes.len(), ways.len());

    let node_lookup: HashMap<i64, (f64, f64)> = nodes
        .items
        .iter()
        .map(|(id, nd)| (*id, (nd.lon, nd.lat)))
        .collect();

    let mut caches: Vec<(&str, Vec<Value>)> = names.iter().map(|n| (*n, Vec::new())).collect();
    let cache_idx = |name: &str| names.iter().position(|n| *n == name).unwrap();

    for (wid, way) in &ways.items {
        let Some(el) = way_value(*wid, &way.refs, &way.tags, &node_lookup) else {
            continue;
        };
        let tags = &way.tags;
        if tags.contains_key("highway")
            || tags.contains_key("waterway")
            || tags.contains_key("railway")
        {
            caches[cache_idx("lines")].1.push(el.clone());
        }
        if tag_str(tags, "natural") == Some("water") {
            caches[cache_idx("water")].1.push(el.clone());
        }
        if matches!(
            tag_str(tags, "landuse"),
            Some("forest") | Some("grass") | Some("meadow")
        ) || tag_str(tags, "natural") == Some("wood")
            || tag_str(tags, "leisure") == Some("park")
        {
            caches[cache_idx("veg")].1.push(el.clone());
        }
        if tags.contains_key("building") {
            caches[cache_idx("buildings")].1.push(el.clone());
        }
        if tag_str(tags, "historic") == Some("archaeological_site")
            || tag_str(tags, "natural") == Some("cave_entrance")
        {
            caches[cache_idx("sites")].1.push(el.clone());
        }
    }
    for (nid, node) in &nodes.items {
        let tags = &node.tags;
        let site = tag_str(tags, "historic") == Some("archaeological_site")
            || tag_str(tags, "natural") == Some("cave_entrance");
        if tags.contains_key("place") {
            caches[cache_idx("places")]
                .1
                .push(node_value(*nid, node.lon, node.lat, tags));
        }
        if tag_str(tags, "natural") == Some("peak") {
            caches[cache_idx("peaks")]
                .1
                .push(node_value(*nid, node.lon, node.lat, tags));
        }
        if site {
            caches[cache_idx("sites")]
                .1
                .push(node_value(*nid, node.lon, node.lat, tags));
        }
    }
    for (name, elements) in caches {
        let path = dir.join(format!("os_{}.json", name));
        if !cache_ok(&path) {
            let mut root = Map::new();
            root.insert("elements".into(), Value::Array(elements.clone()));
            let text = py_json_dumps(&Value::Object(root), true);
            atomic_write(&path, text).with_context(|| format!("writing {}", path.display()))?;
            println!("osm api cache {}: {} elements", name, elements.len());
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ SHA-1

pub(crate) fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    h.iter().map(|v| format!("{:08x}", v)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_known_vectors() {
        assert_eq!(
            sha1_hex(b"abc"),
            "a9993e364706816aba3e25717850c26c9cd0d89d".to_string()
        );
        assert_eq!(
            sha1_hex(b""),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709".to_string()
        );
    }

    #[test]
    fn cache_ok_checks_elements_list() {
        let dir = std::env::temp_dir().join("landnav_osm_cache_test");
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("ok.json");
        std::fs::write(&p, r#"{"elements": []}"#).unwrap();
        assert!(cache_ok(&p));
        std::fs::write(&p, r#"{"elements": {}}"#).unwrap();
        assert!(!cache_ok(&p));
        std::fs::write(&p, "not json").unwrap();
        assert!(!cache_ok(&p));
        assert!(!cache_ok(&dir.join("missing.json")));
    }

    #[test]
    fn python_json_spacing() {
        let v: Value = serde_json::from_str(r#"{"a": [1, {"b": "é"}]}"#).unwrap();
        assert_eq!(py_json_dumps(&v, true), r#"{"a": [1, {"b": "\u00e9"}]}"#);
        assert_eq!(py_json_dumps(&v, false), r#"{"a":[1,{"b":"\u00e9"}]}"#);
    }
}

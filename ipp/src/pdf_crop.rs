//! Pure-Rust lossless PDF white-margin auto-cropper (`/CropBox` trimmer).
//!
//! Analyzes vector text, paths, Form XObjects, and full-page raster images
//! (JPEG / FlateDecode / raw) to compute a uniform tight ink bounding box per
//! page-size group, adds comfortable padding, and updates `/CropBox` without
//! touching fonts, vector streams, or links.

use std::collections::HashMap;
use std::io::Read;

use flate2::read::ZlibDecoder;
use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

#[derive(Debug, Clone, Copy)]
struct Rect {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl Rect {
    fn from_points(x0: f64, y0: f64, x1: f64, y1: f64) -> Self {
        Self {
            x0: x0.min(x1),
            y0: y0.min(y1),
            x1: x0.max(x1),
            y1: y0.max(y1),
        }
    }

    fn width(self) -> f64 {
        (self.x1 - self.x0).max(0.0)
    }

    fn height(self) -> f64 {
        (self.y1 - self.y0).max(0.0)
    }

    fn area(self) -> f64 {
        self.width() * self.height()
    }

    fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x0.max(other.x0);
        let y0 = self.y0.max(other.y0);
        let x1 = self.x1.min(other.x1);
        let y1 = self.y1.min(other.y1);
        if x1 > x0 && y1 > y0 {
            Some(Self { x0, y0, x1, y1 })
        } else {
            None
        }
    }

    fn transform(self, m: [f64; 6]) -> Self {
        let pts = [
            mat_point(m, self.x0, self.y0),
            mat_point(m, self.x1, self.y0),
            mat_point(m, self.x0, self.y1),
            mat_point(m, self.x1, self.y1),
        ];
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for (x, y) in pts {
            if x.is_finite() && y.is_finite() {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
        Self { x0, y0, x1, y1 }
    }
}

#[derive(Debug, Clone)]
struct FontMetrics {
    two_byte: bool,
    first_char: u32,
    widths: Vec<f64>, // in 1/1000 em units
    default_width: f64,
}

impl FontMetrics {
    fn default_latin() -> Self {
        Self {
            two_byte: false,
            first_char: 0,
            widths: Vec::new(),
            default_width: 600.0,
        }
    }

    fn string_width_em(&self, bytes: &[u8], char_space_em: f64, word_space_em: f64) -> f64 {
        if bytes.is_empty() {
            return 0.0;
        }
        if self.two_byte {
            let glyphs = (bytes.len() / 2).max(1);
            let mut total = 0.0;
            for chunk in bytes.chunks(2) {
                let code = if chunk.len() == 2 {
                    u16::from_be_bytes([chunk[0], chunk[1]]) as u32
                } else {
                    chunk[0] as u32
                };
                // ASCII-range CID glyphs are typically narrower; CJK glyphs ~1.0 em.
                let w = if code < 128 { 580.0 } else { self.default_width };
                total += w / 1000.0 + char_space_em;
                if code == 32 {
                    total += word_space_em;
                }
            }
            let _ = glyphs;
            total
        } else {
            let mut total = 0.0;
            for &b in bytes {
                let code = b as u32;
                let w = if code >= self.first_char
                    && ((code - self.first_char) as usize) < self.widths.len()
                {
                    self.widths[(code - self.first_char) as usize]
                } else {
                    self.default_width
                };
                total += w / 1000.0 + char_space_em;
                if b == b' ' {
                    total += word_space_em;
                }
            }
            total
        }
    }
}

#[derive(Debug, Clone)]
struct GState {
    ctm: [f64; 6],
    fill_is_white: bool,
    stroke_is_white: bool,
    clip_bbox: Option<Rect>,
    font_name: Vec<u8>,
    font_size: f64,
    char_space: f64,
    word_space: f64,
    h_scale: f64,
    leading: f64,
    text_rise: f64,
    render_mode: i64,
}

impl Default for GState {
    fn default() -> Self {
        Self {
            ctm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            fill_is_white: false,
            stroke_is_white: false,
            clip_bbox: None,
            font_name: Vec::new(),
            font_size: 12.0,
            char_space: 0.0,
            word_space: 0.0,
            h_scale: 1.0,
            leading: 0.0,
            text_rise: 0.0,
            render_mode: 0,
        }
    }
}

fn mat_mul(m1: [f64; 6], m2: [f64; 6]) -> [f64; 6] {
    [
        m1[0] * m2[0] + m1[1] * m2[2],
        m1[0] * m2[1] + m1[1] * m2[3],
        m1[2] * m2[0] + m1[3] * m2[2],
        m1[2] * m2[1] + m1[3] * m2[3],
        m1[4] * m2[0] + m1[5] * m2[2] + m2[4],
        m1[4] * m2[1] + m1[5] * m2[3] + m2[5],
    ]
}

fn mat_point(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn obj_as_f64(obj: &Object) -> Option<f64> {
    match obj {
        Object::Real(r) => Some(*r as f64),
        Object::Integer(i) => Some(*i as f64),
        _ => None,
    }
}

fn rect_from_obj(doc: &Document, obj: &Object) -> Option<Rect> {
    let resolved = match obj {
        Object::Reference(id) => doc.get_object(*id).ok()?,
        other => other,
    };
    let arr = resolved.as_array().ok()?;
    if arr.len() < 4 {
        return None;
    }
    let x0 = obj_as_f64(&arr[0])?;
    let y0 = obj_as_f64(&arr[1])?;
    let x1 = obj_as_f64(&arr[2])?;
    let y1 = obj_as_f64(&arr[3])?;
    Some(Rect::from_points(x0, y0, x1, y1))
}

fn get_inherited_box(doc: &Document, page_id: ObjectId, key: &[u8]) -> Option<Rect> {
    let mut cur = page_id;
    for _ in 0..16 {
        let dict = doc.get_dictionary(cur).ok()?;
        if let Ok(obj) = dict.get(key)
            && let Some(r) = rect_from_obj(doc, obj)
        {
            return Some(r);
        }
        match dict.get(b"Parent").and_then(Object::as_reference) {
            Ok(parent) => cur = parent,
            Err(_) => break,
        }
    }
    None
}

fn get_inherited_resources<'a>(doc: &'a Document, page_id: ObjectId) -> Option<&'a Dictionary> {
    let mut cur = page_id;
    for _ in 0..16 {
        let dict = doc.get_dictionary(cur).ok()?;
        if let Ok(res_obj) = dict.get(b"Resources") {
            match res_obj {
                Object::Dictionary(d) => return Some(d),
                Object::Reference(id) => {
                    if let Ok(d) = doc.get_dictionary(*id) {
                        return Some(d);
                    }
                }
                _ => {}
            }
        }
        match dict.get(b"Parent").and_then(Object::as_reference) {
            Ok(parent) => cur = parent,
            Err(_) => break,
        }
    }
    None
}

fn resolve_dict<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Dictionary> {
    match obj {
        Object::Dictionary(d) => Some(d),
        Object::Reference(id) => doc.get_dictionary(*id).ok(),
        _ => None,
    }
}

fn load_fonts(doc: &Document, resources: Option<&Dictionary>) -> HashMap<Vec<u8>, FontMetrics> {
    let mut map = HashMap::new();
    let Some(res) = resources else {
        return map;
    };
    let Ok(fonts_obj) = res.get(b"Font") else {
        return map;
    };
    let Some(fonts_dict) = resolve_dict(doc, fonts_obj) else {
        return map;
    };
    for (name, val) in fonts_dict.iter() {
        let Some(fdict) = resolve_dict(doc, val) else {
            continue;
        };
        let subtype = fdict
            .get(b"Subtype")
            .and_then(Object::as_name)
            .unwrap_or(b"");
        let two_byte = subtype == b"Type0";
        let first_char = fdict
            .get(b"FirstChar")
            .and_then(Object::as_i64)
            .unwrap_or(0)
            .max(0) as u32;
        let mut widths = Vec::new();
        if let Ok(w_obj) = fdict.get(b"Widths") {
            let resolved = match w_obj {
                Object::Reference(id) => doc.get_object(*id).ok(),
                other => Some(other),
            };
            if let Some(Ok(arr)) = resolved.map(Object::as_array) {
                widths.reserve(arr.len());
                for item in arr {
                    widths.push(obj_as_f64(item).unwrap_or(600.0));
                }
            }
        }
        map.insert(
            name.clone(),
            FontMetrics {
                two_byte,
                first_char,
                widths,
                default_width: if two_byte { 850.0 } else { 600.0 },
            },
        );
    }
    map
}

fn get_page_content_bytes(doc: &Document, page_id: ObjectId) -> Vec<u8> {
    doc.get_page_content(page_id).unwrap_or_default()
}

fn union_opt(acc: &mut Option<Rect>, r: Rect) {
    if !r.x0.is_finite() || !r.y0.is_finite() || !r.x1.is_finite() || !r.y1.is_finite() {
        return;
    }
    if r.width() <= 0.0 && r.height() <= 0.0 {
        return;
    }
    *acc = Some(match *acc {
        Some(prev) => prev.union(r),
        None => r,
    });
}

fn scan_image_ink_fraction(doc: &Document, stream: &Stream) -> Option<(f64, f64, f64, f64)> {
    let w = stream.dict.get(b"Width").and_then(Object::as_i64).ok()? as usize;
    let h = stream.dict.get(b"Height").and_then(Object::as_i64).ok()? as usize;
    if w < 16 || h < 16 || w > 12000 || h > 12000 {
        return None;
    }
    let bpc = stream
        .dict
        .get(b"BitsPerComponent")
        .and_then(Object::as_i64)
        .unwrap_or(8);
    if bpc != 8 {
        return None;
    }

    // Identify filter(s)
    let filter_name: Option<&[u8]> = match stream.dict.get(b"Filter") {
        Ok(Object::Name(n)) => Some(n.as_slice()),
        Ok(Object::Array(a)) if a.len() == 1 => a[0].as_name().ok(),
        _ => None,
    };

    // Decode into raw pixel buffer + channels
    let (pixels, channels, is_cmyk): (Vec<u8>, usize, bool) = match filter_name {
        Some(b"DCTDecode") => {
            let mut decoder = jpeg_decoder::Decoder::new(&stream.content[..]);
            let data = decoder.decode().ok()?;
            let info = decoder.info()?;
            let (ch, cmyk) = match info.pixel_format {
                jpeg_decoder::PixelFormat::L8 => (1, false),
                jpeg_decoder::PixelFormat::RGB24 => (3, false),
                jpeg_decoder::PixelFormat::CMYK32 => (4, true),
                _ => return None,
            };
            (data, ch, cmyk)
        }
        Some(b"FlateDecode") | None => {
            let cs = match stream.dict.get(b"ColorSpace") {
                Ok(Object::Name(n)) => n.as_slice(),
                Ok(Object::Reference(id)) => doc
                    .get_object(*id)
                    .ok()
                    .and_then(|o| o.as_name().ok())
                    .unwrap_or(b""),
                _ => b"",
            };
            let (ch, cmyk) = match cs {
                b"DeviceGray" | b"G" => (1, false),
                b"DeviceRGB" | b"RGB" => (3, false),
                b"DeviceCMYK" | b"CMYK" => (4, true),
                _ => return None,
            };
            // Skip Flate with predictor (PNG row filters) to avoid false scans
            if stream.dict.get(b"DecodeParms").is_ok() {
                return None;
            }
            let raw = if filter_name == Some(b"FlateDecode") {
                let mut dec = ZlibDecoder::new(&stream.content[..]);
                let mut out = Vec::with_capacity(w * h * ch);
                dec.read_to_end(&mut out).ok()?;
                out
            } else {
                stream.content.clone()
            };
            if raw.len() < w * h * ch {
                return None;
            }
            (raw, ch, cmyk)
        }
        _ => return None,
    };

    if pixels.len() < w * h * channels {
        return None;
    }

    let step = if w * h > 2_000_000 { 2 } else { 1 };
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut found = false;

    let mut y = 0;
    while y < h {
        let row_off = y * w * channels;
        let mut x = 0;
        while x < w {
            let idx = row_off + x * channels;
            let is_ink = if is_cmyk {
                // CMYK: white is near (0,0,0,0) in standard PDF or (255,255,255,255) in inverted Adobe JPEG
                let c = pixels[idx];
                let m = pixels[idx + 1];
                let yv = pixels[idx + 2];
                let k = pixels[idx + 3];
                let sum = c as u32 + m as u32 + yv as u32 + k as u32;
                sum > 40 && sum < 980
            } else if channels == 1 {
                pixels[idx] < 242
            } else {
                pixels[idx] < 242 || pixels[idx + 1] < 242 || pixels[idx + 2] < 242
            };
            if is_ink {
                if x < min_x {
                    min_x = x;
                }
                if x > max_x {
                    max_x = x;
                }
                if y < min_y {
                    min_y = y;
                }
                if y > max_y {
                    max_y = y;
                }
                found = true;
            }
            x += step;
        }
        y += step;
    }

    if !found || max_x <= min_x || max_y <= min_y {
        return None;
    }

    // Image rows run top-to-bottom; PDF image unit square has y=1 at top, y=0 at bottom.
    let u0 = (min_x as f64) / (w as f64);
    let u1 = ((max_x + step).min(w) as f64) / (w as f64);
    let v0 = 1.0 - (((max_y + step).min(h) as f64) / (h as f64));
    let v1 = 1.0 - ((min_y as f64) / (h as f64));
    Some((u0, v0, u1, v1))
}

fn analyze_content_stream(
    doc: &Document,
    bytes: &[u8],
    resources: Option<&Dictionary>,
    media_box: Rect,
    init_state: GState,
    depth: u8,
    ink_bbox: &mut Option<Rect>,
) {
    if depth > 6 || bytes.is_empty() {
        return;
    }
    let Ok(content) = Content::decode(bytes) else {
        return;
    };
    let fonts = load_fonts(doc, resources);
    let mut stack: Vec<GState> = Vec::new();
    let mut state = init_state;

    let mut tm = [1.0f64, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut tlm = tm;
    let mut path_bbox: Option<Rect> = None;
    let mut pending_clip = false;

    let record_rect = |raw: Rect, st: &GState, acc: &mut Option<Rect>| {
        let clipped = match st.clip_bbox {
            Some(cb) => match raw.intersect(cb) {
                Some(r) => r,
                None => return,
            },
            None => raw,
        };
        if let Some(in_page) = clipped.intersect(media_box) {
            union_opt(acc, in_page);
        }
    };

    let add_path_pt = |pb: &mut Option<Rect>, x: f64, y: f64| {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let r = Rect {
            x0: x,
            y0: y,
            x1: x,
            y1: y,
        };
        *pb = Some(match *pb {
            Some(prev) => prev.union(r),
            None => r,
        });
    };

    for op in &content.operations {
        let ops = &op.operands;
        match op.operator.as_str() {
            "q" => {
                if stack.len() < 64 {
                    stack.push(state.clone());
                }
            }
            "Q" => {
                if let Some(prev) = stack.pop() {
                    state = prev;
                }
            }
            "cm" if ops.len() >= 6 => {
                if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                    obj_as_f64(&ops[0]),
                    obj_as_f64(&ops[1]),
                    obj_as_f64(&ops[2]),
                    obj_as_f64(&ops[3]),
                    obj_as_f64(&ops[4]),
                    obj_as_f64(&ops[5]),
                ) {
                    state.ctm = mat_mul([a, b, c, d, e, f], state.ctm);
                }
            }
            // Color operators (track white fills/strokes to skip page backgrounds)
            "g" if !ops.is_empty() => {
                if let Some(v) = obj_as_f64(&ops[0]) {
                    state.fill_is_white = v >= 0.98;
                }
            }
            "G" if !ops.is_empty() => {
                if let Some(v) = obj_as_f64(&ops[0]) {
                    state.stroke_is_white = v >= 0.98;
                }
            }
            "rg" if ops.len() >= 3 => {
                if let (Some(r), Some(g), Some(b)) = (
                    obj_as_f64(&ops[0]),
                    obj_as_f64(&ops[1]),
                    obj_as_f64(&ops[2]),
                ) {
                    state.fill_is_white = r >= 0.98 && g >= 0.98 && b >= 0.98;
                }
            }
            "RG" if ops.len() >= 3 => {
                if let (Some(r), Some(g), Some(b)) = (
                    obj_as_f64(&ops[0]),
                    obj_as_f64(&ops[1]),
                    obj_as_f64(&ops[2]),
                ) {
                    state.stroke_is_white = r >= 0.98 && g >= 0.98 && b >= 0.98;
                }
            }
            "k" if ops.len() >= 4 => {
                if let (Some(c), Some(m), Some(y), Some(k)) = (
                    obj_as_f64(&ops[0]),
                    obj_as_f64(&ops[1]),
                    obj_as_f64(&ops[2]),
                    obj_as_f64(&ops[3]),
                ) {
                    state.fill_is_white = c <= 0.02 && m <= 0.02 && y <= 0.02 && k <= 0.02;
                }
            }
            "K" if ops.len() >= 4 => {
                if let (Some(c), Some(m), Some(y), Some(k)) = (
                    obj_as_f64(&ops[0]),
                    obj_as_f64(&ops[1]),
                    obj_as_f64(&ops[2]),
                    obj_as_f64(&ops[3]),
                ) {
                    state.stroke_is_white = c <= 0.02 && m <= 0.02 && y <= 0.02 && k <= 0.02;
                }
            }
            "sc" | "scn" => {
                let nums: Vec<f64> = ops.iter().filter_map(obj_as_f64).collect();
                state.fill_is_white = match nums.len() {
                    1 => nums[0] >= 0.98,
                    3 => nums[0] >= 0.98 && nums[1] >= 0.98 && nums[2] >= 0.98,
                    4 => nums.iter().all(|&v| v <= 0.02),
                    _ => false,
                };
            }
            "SC" | "SCN" => {
                let nums: Vec<f64> = ops.iter().filter_map(obj_as_f64).collect();
                state.stroke_is_white = match nums.len() {
                    1 => nums[0] >= 0.98,
                    3 => nums[0] >= 0.98 && nums[1] >= 0.98 && nums[2] >= 0.98,
                    4 => nums.iter().all(|&v| v <= 0.02),
                    _ => false,
                };
            }
            // Text state
            "BT" => {
                tm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
                tlm = tm;
            }
            "ET" => {}
            "Tf" if ops.len() >= 2 => {
                if let Ok(name) = ops[0].as_name() {
                    state.font_name = name.to_vec();
                }
                if let Some(sz) = obj_as_f64(&ops[1]) {
                    state.font_size = sz.abs();
                }
            }
            "Tc" if !ops.is_empty() => {
                if let Some(v) = obj_as_f64(&ops[0]) {
                    state.char_space = v;
                }
            }
            "Tw" if !ops.is_empty() => {
                if let Some(v) = obj_as_f64(&ops[0]) {
                    state.word_space = v;
                }
            }
            "Tz" if !ops.is_empty() => {
                if let Some(v) = obj_as_f64(&ops[0]) {
                    state.h_scale = (v / 100.0).clamp(0.05, 20.0);
                }
            }
            "TL" if !ops.is_empty() => {
                if let Some(v) = obj_as_f64(&ops[0]) {
                    state.leading = v;
                }
            }
            "Ts" if !ops.is_empty() => {
                if let Some(v) = obj_as_f64(&ops[0]) {
                    state.text_rise = v;
                }
            }
            "Tr" if !ops.is_empty() => {
                if let Ok(v) = ops[0].as_i64() {
                    state.render_mode = v;
                }
            }
            "Tm" if ops.len() >= 6 => {
                if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                    obj_as_f64(&ops[0]),
                    obj_as_f64(&ops[1]),
                    obj_as_f64(&ops[2]),
                    obj_as_f64(&ops[3]),
                    obj_as_f64(&ops[4]),
                    obj_as_f64(&ops[5]),
                ) {
                    tm = [a, b, c, d, e, f];
                    tlm = tm;
                }
            }
            "Td" if ops.len() >= 2 => {
                if let (Some(tx), Some(ty)) = (obj_as_f64(&ops[0]), obj_as_f64(&ops[1])) {
                    tlm = mat_mul([1.0, 0.0, 0.0, 1.0, tx, ty], tlm);
                    tm = tlm;
                }
            }
            "TD" if ops.len() >= 2 => {
                if let (Some(tx), Some(ty)) = (obj_as_f64(&ops[0]), obj_as_f64(&ops[1])) {
                    state.leading = -ty;
                    tlm = mat_mul([1.0, 0.0, 0.0, 1.0, tx, ty], tlm);
                    tm = tlm;
                }
            }
            "T*" => {
                tlm = mat_mul([1.0, 0.0, 0.0, 1.0, 0.0, -state.leading], tlm);
                tm = tlm;
            }
            "Tj" | "'" | "\"" => {
                if op.operator == "'" {
                    tlm = mat_mul([1.0, 0.0, 0.0, 1.0, 0.0, -state.leading], tlm);
                    tm = tlm;
                } else if op.operator == "\"" && ops.len() >= 3 {
                    if let Some(aw) = obj_as_f64(&ops[0]) {
                        state.word_space = aw;
                    }
                    if let Some(ac) = obj_as_f64(&ops[1]) {
                        state.char_space = ac;
                    }
                    tlm = mat_mul([1.0, 0.0, 0.0, 1.0, 0.0, -state.leading], tlm);
                    tm = tlm;
                }
                let str_idx = if op.operator == "\"" { 2 } else { 0 };
                if let Some(Object::String(bytes, _)) = ops.get(str_idx) {
                    let visible = state.render_mode != 3
                        && !state.fill_is_white
                        && bytes.iter().any(|&b| b > 0x20);
                    let fs = state.font_size.max(1.0);
                    let fm = fonts
                        .get(&state.font_name)
                        .cloned()
                        .unwrap_or_else(FontMetrics::default_latin);
                    let w_em = fm.string_width_em(
                        bytes,
                        state.char_space / fs,
                        state.word_space / fs,
                    );
                    let adv = w_em * fs * state.h_scale;
                    if visible && adv > 0.0 {
                        let m = mat_mul(tm, state.ctm);
                        let r = Rect::from_points(
                            0.0,
                            state.text_rise - 0.30 * fs,
                            adv,
                            state.text_rise + 1.00 * fs,
                        )
                        .transform(m);
                        record_rect(r, &state, ink_bbox);
                    }
                    tm = mat_mul([1.0, 0.0, 0.0, 1.0, adv, 0.0], tm);
                }
            }
            "TJ" if !ops.is_empty() => {
                if let Ok(arr) = ops[0].as_array() {
                    let fs = state.font_size.max(1.0);
                    let fm = fonts
                        .get(&state.font_name)
                        .cloned()
                        .unwrap_or_else(FontMetrics::default_latin);
                    for item in arr {
                        match item {
                            Object::String(bytes, _) => {
                                let visible = state.render_mode != 3
                                    && !state.fill_is_white
                                    && bytes.iter().any(|&b| b > 0x20);
                                let w_em = fm.string_width_em(
                                    bytes,
                                    state.char_space / fs,
                                    state.word_space / fs,
                                );
                                let adv = w_em * fs * state.h_scale;
                                if visible && adv > 0.0 {
                                    let m = mat_mul(tm, state.ctm);
                                    let r = Rect::from_points(
                                        0.0,
                                        state.text_rise - 0.30 * fs,
                                        adv,
                                        state.text_rise + 1.00 * fs,
                                    )
                                    .transform(m);
                                    record_rect(r, &state, ink_bbox);
                                }
                                tm = mat_mul([1.0, 0.0, 0.0, 1.0, adv, 0.0], tm);
                            }
                            other => {
                                if let Some(kern) = obj_as_f64(other) {
                                    let dx = (-kern / 1000.0) * fs * state.h_scale;
                                    tm = mat_mul([1.0, 0.0, 0.0, 1.0, dx, 0.0], tm);
                                }
                            }
                        }
                    }
                }
            }
            // Path construction
            "m" | "l" if ops.len() >= 2 => {
                if let (Some(x), Some(y)) = (obj_as_f64(&ops[0]), obj_as_f64(&ops[1])) {
                    add_path_pt(&mut path_bbox, x, y);
                }
            }
            "c" if ops.len() >= 6 => {
                for pair in ops.chunks_exact(2).take(3) {
                    if let (Some(x), Some(y)) = (obj_as_f64(&pair[0]), obj_as_f64(&pair[1])) {
                        add_path_pt(&mut path_bbox, x, y);
                    }
                }
            }
            "v" | "y" if ops.len() >= 4 => {
                for pair in ops.chunks_exact(2).take(2) {
                    if let (Some(x), Some(y)) = (obj_as_f64(&pair[0]), obj_as_f64(&pair[1])) {
                        add_path_pt(&mut path_bbox, x, y);
                    }
                }
            }
            "re" if ops.len() >= 4 => {
                if let (Some(x), Some(y), Some(w), Some(h)) = (
                    obj_as_f64(&ops[0]),
                    obj_as_f64(&ops[1]),
                    obj_as_f64(&ops[2]),
                    obj_as_f64(&ops[3]),
                ) {
                    add_path_pt(&mut path_bbox, x, y);
                    add_path_pt(&mut path_bbox, x + w, y + h);
                }
            }
            "W" | "W*" => {
                pending_clip = true;
            }
            // Path painting
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n" => {
                if let Some(pb) = path_bbox.take() {
                    let page_r = pb.transform(state.ctm);
                    if pending_clip {
                        state.clip_bbox = Some(match state.clip_bbox {
                            Some(prev) => prev.intersect(page_r).unwrap_or(prev),
                            None => page_r,
                        });
                    }
                    let op_s = op.operator.as_str();
                    if op_s != "n" {
                        let is_fill_only = matches!(op_s, "f" | "F" | "f*");
                        let is_stroke_only = matches!(op_s, "S" | "s");
                        let invisible = (is_fill_only && state.fill_is_white)
                            || (is_stroke_only && state.stroke_is_white);
                        let is_page_bg = is_fill_only
                            && page_r.width() >= media_box.width() * 0.96
                            && page_r.height() >= media_box.height() * 0.96;
                        if !invisible && !is_page_bg {
                            // Expand thin lines (e.g. horizontal rules) slightly so they have non-zero area
                            let padded = Rect {
                                x0: page_r.x0 - 0.5,
                                y0: page_r.y0 - 0.5,
                                x1: page_r.x1 + 0.5,
                                y1: page_r.y1 + 0.5,
                            };
                            record_rect(padded, &state, ink_bbox);
                        }
                    }
                }
                pending_clip = false;
            }
            // XObjects (Forms & Images)
            "Do" if !ops.is_empty() => {
                let Ok(xname) = ops[0].as_name() else {
                    continue;
                };
                let Some(res) = resources else {
                    continue;
                };
                let Ok(xobjs_obj) = res.get(b"XObject") else {
                    continue;
                };
                let Some(xobjs) = resolve_dict(doc, xobjs_obj) else {
                    continue;
                };
                let Ok(xobj_ref) = xobjs.get(xname) else {
                    continue;
                };
                let xobj_stream = match xobj_ref {
                    Object::Reference(id) => doc.get_object(*id).ok().and_then(|o| o.as_stream().ok()),
                    Object::Stream(s) => Some(s),
                    _ => None,
                };
                let Some(stream) = xobj_stream else {
                    continue;
                };
                let subtype = stream
                    .dict
                    .get(b"Subtype")
                    .and_then(Object::as_name)
                    .unwrap_or(b"");
                if subtype == b"Image" {
                    let img_rect = Rect::from_points(0.0, 0.0, 1.0, 1.0).transform(state.ctm);
                    let clipped_img = match state.clip_bbox {
                        Some(cb) => match img_rect.intersect(cb) {
                            Some(r) => r,
                            None => continue,
                        },
                        None => img_rect,
                    };
                    let Some(in_page) = clipped_img.intersect(media_box) else {
                        continue;
                    };
                    // Full-page rasterized image (e.g. Zotero/PDF.js or scan): inspect actual pixels!
                    if in_page.area() >= media_box.area() * 0.65 {
                        if let Some((u0, v0, u1, v1)) = scan_image_ink_fraction(doc, stream) {
                            let tight = Rect::from_points(u0, v0, u1, v1).transform(state.ctm);
                            record_rect(tight, &state, ink_bbox);
                        } else {
                            record_rect(in_page, &state, ink_bbox);
                        }
                    } else {
                        record_rect(in_page, &state, ink_bbox);
                    }
                } else if subtype == b"Form" {
                    let mut form_state = state.clone();
                    if let Ok(m_obj) = stream.dict.get(b"Matrix")
                        && let Ok(arr) = m_obj.as_array()
                        && arr.len() >= 6
                        && let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                            obj_as_f64(&arr[0]),
                            obj_as_f64(&arr[1]),
                            obj_as_f64(&arr[2]),
                            obj_as_f64(&arr[3]),
                            obj_as_f64(&arr[4]),
                            obj_as_f64(&arr[5]),
                        )
                    {
                        form_state.ctm = mat_mul([a, b, c, d, e, f], form_state.ctm);
                    }
                    if let Ok(bb_obj) = stream.dict.get(b"BBox")
                        && let Some(bb) = rect_from_obj(doc, bb_obj)
                    {
                        let page_bb = bb.transform(form_state.ctm);
                        form_state.clip_bbox = Some(match form_state.clip_bbox {
                            Some(prev) => prev.intersect(page_bb).unwrap_or(prev),
                            None => page_bb,
                        });
                    }
                    let form_res = stream
                        .dict
                        .get(b"Resources")
                        .ok()
                        .and_then(|o| resolve_dict(doc, o))
                        .or(resources);
                    let form_bytes = stream
                        .decompressed_content()
                        .unwrap_or_else(|_| stream.content.clone());
                    analyze_content_stream(
                        doc,
                        &form_bytes,
                        form_res,
                        media_box,
                        form_state,
                        depth + 1,
                        ink_bbox,
                    );
                }
            }
            _ => {}
        }
    }
}

/// Automatically trims excess white margins by updating `/CropBox` on pages.
/// Returns `(output_bytes, pages_cropped)`. On any error or when trimming is
/// unnecessary, returns the original `pdf_bytes` untouched.
pub fn auto_crop_pdf(pdf_bytes: &[u8], margin_pt: f64) -> (Vec<u8>, usize) {
    let Ok(mut doc) = Document::load_mem(pdf_bytes) else {
        return (pdf_bytes.to_vec(), 0);
    };
    if doc.is_encrypted() {
        return (pdf_bytes.to_vec(), 0);
    }

    let pages = doc.get_pages();
    if pages.is_empty() {
        return (pdf_bytes.to_vec(), 0);
    }

    struct PageAnalysis {
        page_id: ObjectId,
        media_box: Rect,
        size_key: (i32, i32),
        ink: Option<Rect>,
    }

    let mut analyses = Vec::with_capacity(pages.len());
    for (_page_num, page_id) in pages {
        let Some(media_box) = get_inherited_box(&doc, page_id, b"CropBox")
            .or_else(|| get_inherited_box(&doc, page_id, b"MediaBox"))
        else {
            continue;
        };
        if media_box.width() < 50.0 || media_box.height() < 50.0 {
            continue;
        }
        let resources = get_inherited_resources(&doc, page_id);
        let content_bytes = get_page_content_bytes(&doc, page_id);
        let mut ink = None;
        analyze_content_stream(
            &doc,
            &content_bytes,
            resources,
            media_box,
            GState::default(),
            0,
            &mut ink,
        );
        let size_key = (
            (media_box.width() / 2.0).round() as i32,
            (media_box.height() / 2.0).round() as i32,
        );
        analyses.push(PageAnalysis {
            page_id,
            media_box,
            size_key,
            ink,
        });
    }

    // Group pages by MediaBox size and take the union of non-full-bleed ink boxes
    // so every page in a multi-page paper gets identical scale & zero clipping.
    let mut group_unions: HashMap<(i32, i32), Rect> = HashMap::new();
    for a in &analyses {
        let Some(ink) = a.ink else {
            continue;
        };
        let is_full_bleed =
            ink.width() >= a.media_box.width() * 0.96 && ink.height() >= a.media_box.height() * 0.96;
        if is_full_bleed {
            continue;
        }
        group_unions
            .entry(a.size_key)
            .and_modify(|u| *u = u.union(ink))
            .or_insert(ink);
    }

    let mut cropped_count = 0usize;
    let pad = margin_pt.max(0.0);

    for a in &analyses {
        // Leave genuinely full-bleed pages (e.g. cover images) uncropped.
        if let Some(ink) = a.ink
            && ink.width() >= a.media_box.width() * 0.96
            && ink.height() >= a.media_box.height() * 0.96
        {
            continue;
        }
        let Some(&union_ink) = group_unions.get(&a.size_key) else {
            continue;
        };
        let target = Rect {
            x0: (union_ink.x0 - pad).max(a.media_box.x0),
            y0: (union_ink.y0 - pad).max(a.media_box.y0),
            x1: (union_ink.x1 + pad).min(a.media_box.x1),
            y1: (union_ink.y1 + pad).min(a.media_box.y1),
        };
        let saved_w = a.media_box.width() - target.width();
        let saved_h = a.media_box.height() - target.height();
        if saved_w < 12.0 && saved_h < 12.0 {
            continue;
        }
        // Safety guard against under-detected text/exotic fonts.
        if target.width() < a.media_box.width() * 0.35
            || target.height() < a.media_box.height() * 0.35
        {
            continue;
        }
        if let Ok(page_dict) = doc.get_dictionary_mut(a.page_id) {
            page_dict.set(
                "CropBox",
                Object::Array(vec![
                    Object::Real(target.x0 as f32),
                    Object::Real(target.y0 as f32),
                    Object::Real(target.x1 as f32),
                    Object::Real(target.y1 as f32),
                ]),
            );
            cropped_count += 1;
        }
    }

    if cropped_count == 0 {
        return (pdf_bytes.to_vec(), 0);
    }

    let mut out = Vec::with_capacity(pdf_bytes.len() + 1024);
    match doc.save_to(&mut out) {
        Ok(()) if out.len() >= 16 => (out, cropped_count),
        _ => (pdf_bytes.to_vec(), 0),
    }
}

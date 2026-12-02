//! Pure-Rust lossless PDF white-margin auto-cropper aligned with
//! `zotero-android-eink`'s dense-segment + 12%/88% percentile horizontal
//! detection, exact Type0 CID `/W` font widths, odd/even two-sided parity
//! grouping, and `[0, 0, W, H]` zero-origin page normalization.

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

    fn center_y(self) -> f64 {
        (self.y0 + self.y1) * 0.5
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
    widths: Vec<f64>,
    cid_widths: HashMap<u32, f64>,
    default_width: f64,
}

impl FontMetrics {
    fn default_latin() -> Self {
        Self {
            two_byte: false,
            first_char: 0,
            widths: Vec::new(),
            cid_widths: HashMap::new(),
            default_width: 520.0,
        }
    }

    fn is_visible_text(&self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return false;
        }
        if self.two_byte {
            bytes
                .chunks(2)
                .any(|c| if c.len() == 2 { c[0] != 0 || c[1] != 0 } else { c[0] != 0 })
        } else {
            bytes.iter().any(|&b| b > 0x20)
        }
    }

    fn string_width_em(&self, bytes: &[u8], char_space_em: f64, word_space_em: f64) -> f64 {
        if bytes.is_empty() {
            return 0.0;
        }
        if self.two_byte {
            let mut total = 0.0;
            for chunk in bytes.chunks(2) {
                let cid = if chunk.len() == 2 {
                    u16::from_be_bytes([chunk[0], chunk[1]]) as u32
                } else {
                    chunk[0] as u32
                };
                let w = self
                    .cid_widths
                    .get(&cid)
                    .copied()
                    .unwrap_or(self.default_width);
                total += w / 1000.0 + char_space_em;
            }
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

fn resolve_obj<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Object> {
    match obj {
        Object::Reference(id) => doc.get_object(*id).ok(),
        other => Some(other),
    }
}

fn resolve_dict<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Dictionary> {
    resolve_obj(doc, obj)?.as_dict().ok()
}

fn rect_from_obj(doc: &Document, obj: &Object) -> Option<Rect> {
    let arr = resolve_obj(doc, obj)?.as_array().ok()?;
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

fn get_inherited_rotate(doc: &Document, page_id: ObjectId) -> i64 {
    let mut cur = page_id;
    for _ in 0..16 {
        let Ok(dict) = doc.get_dictionary(cur) else {
            break;
        };
        if let Ok(rot) = dict.get(b"Rotate").and_then(Object::as_i64) {
            return rot.rem_euclid(360);
        }
        match dict.get(b"Parent").and_then(Object::as_reference) {
            Ok(parent) => cur = parent,
            Err(_) => break,
        }
    }
    0
}

fn get_inherited_resources<'a>(doc: &'a Document, page_id: ObjectId) -> Option<&'a Dictionary> {
    let mut cur = page_id;
    for _ in 0..16 {
        let dict = doc.get_dictionary(cur).ok()?;
        if let Ok(res_obj) = dict.get(b"Resources")
            && let Some(d) = resolve_dict(doc, res_obj)
        {
            return Some(d);
        }
        match dict.get(b"Parent").and_then(Object::as_reference) {
            Ok(parent) => cur = parent,
            Err(_) => break,
        }
    }
    None
}

fn parse_cid_w_array(doc: &Document, w_obj: &Object) -> HashMap<u32, f64> {
    let mut map = HashMap::new();
    let Some(arr) = resolve_obj(doc, w_obj).and_then(|o| o.as_array().ok()) else {
        return map;
    };
    let mut i = 0usize;
    while i + 1 < arr.len() {
        let Some(c_first) = arr[i].as_i64().ok().filter(|&v| v >= 0) else {
            i += 1;
            continue;
        };
        let next = resolve_obj(doc, &arr[i + 1]);
        if let Some(Ok(widths)) = next.map(Object::as_array) {
            // Format 1: c [w1 w2 ... wn]
            for (k, w_item) in widths.iter().enumerate() {
                if let Some(w) = obj_as_f64(w_item) {
                    map.insert(c_first as u32 + k as u32, w);
                }
            }
            i += 2;
        } else if i + 2 < arr.len() {
            // Format 2: c_first c_last w
            if let (Ok(c_last), Some(w)) = (arr[i + 1].as_i64(), obj_as_f64(&arr[i + 2])) {
                let last = c_last.min(c_first + 4096);
                for cid in c_first..=last {
                    if cid >= 0 {
                        map.insert(cid as u32, w);
                    }
                }
            }
            i += 3;
        } else {
            break;
        }
    }
    map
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
        if two_byte {
            let mut cid_widths = HashMap::new();
            let mut default_width = 550.0;
            if let Ok(desc_obj) = fdict.get(b"DescendantFonts")
                && let Some(Ok(desc_arr)) = resolve_obj(doc, desc_obj).map(Object::as_array)
                && let Some(first_desc) = desc_arr.first()
                && let Some(cid_dict) = resolve_dict(doc, first_desc)
            {
                if let Ok(dw_obj) = cid_dict.get(b"DW")
                    && let Some(dw) = obj_as_f64(dw_obj)
                {
                    default_width = dw;
                }
                if let Ok(w_obj) = cid_dict.get(b"W") {
                    cid_widths = parse_cid_w_array(doc, w_obj);
                }
            }
            map.insert(
                name.clone(),
                FontMetrics {
                    two_byte: true,
                    first_char: 0,
                    widths: Vec::new(),
                    cid_widths,
                    default_width,
                },
            );
        } else {
            let first_char = fdict
                .get(b"FirstChar")
                .and_then(Object::as_i64)
                .unwrap_or(0)
                .max(0) as u32;
            let mut widths = Vec::new();
            if let Ok(w_obj) = fdict.get(b"Widths")
                && let Some(Ok(arr)) = resolve_obj(doc, w_obj).map(Object::as_array)
            {
                widths.reserve(arr.len());
                for item in arr {
                    widths.push(obj_as_f64(item).unwrap_or(520.0));
                }
            }
            map.insert(
                name.clone(),
                FontMetrics {
                    two_byte: false,
                    first_char,
                    widths,
                    cid_widths: HashMap::new(),
                    default_width: 520.0,
                },
            );
        }
    }
    map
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

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * fraction.clamp(0.0, 1.0)).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Scans a full-page raster image using `zotero-android-eink`'s dense-row + 12%/88%
/// horizontal percentile logic plus tight vertical foreground bounds.
fn scan_image_content_fraction(doc: &Document, stream: &Stream) -> Option<(f64, f64, f64, f64)> {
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

    let filter_name: Option<&[u8]> = match stream.dict.get(b"Filter") {
        Ok(Object::Name(n)) => Some(n.as_slice()),
        Ok(Object::Array(a)) if a.len() == 1 => a[0].as_name().ok(),
        _ => None,
    };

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
    let body_top = (h as f64 * 0.10) as usize;
    let body_bottom = (h as f64 * 0.92) as usize;
    let dense_row_threshold = ((w / step) / 40).max(12);

    let mut left_candidates: Vec<f64> = Vec::new();
    let mut right_candidates: Vec<f64> = Vec::new();
    let mut min_x_all = w;
    let mut max_x_all = 0usize;
    let mut min_y_all = h;
    let mut max_y_all = 0usize;
    let mut found = false;

    let mut y = 0;
    while y < h {
        let row_off = y * w * channels;
        let mut row_dark = 0usize;
        let mut row_left = w;
        let mut row_right = 0usize;
        let mut x = 0;
        while x < w {
            let idx = row_off + x * channels;
            let is_ink = if is_cmyk {
                let sum = pixels[idx] as u32
                    + pixels[idx + 1] as u32
                    + pixels[idx + 2] as u32
                    + pixels[idx + 3] as u32;
                sum > 40 && sum < 980
            } else if channels == 1 {
                pixels[idx] < 235
            } else {
                let luma = 0.299 * (pixels[idx] as f32)
                    + 0.587 * (pixels[idx + 1] as f32)
                    + 0.114 * (pixels[idx + 2] as f32);
                luma < 235.0
            };
            if is_ink {
                row_dark += 1;
                if x < row_left {
                    row_left = x;
                }
                if x > row_right {
                    row_right = x;
                }
            }
            x += step;
        }
        if row_dark >= 2 && row_right > row_left {
            found = true;
            if row_left < min_x_all {
                min_x_all = row_left;
            }
            if row_right > max_x_all {
                max_x_all = row_right;
            }
            if y < min_y_all {
                min_y_all = y;
            }
            if y > max_y_all {
                max_y_all = y;
            }
            if y >= body_top && y <= body_bottom && row_dark >= dense_row_threshold {
                left_candidates.push(row_left as f64);
                right_candidates.push((row_right + step).min(w) as f64);
            }
        }
        y += step;
    }

    if !found || max_y_all <= min_y_all {
        return None;
    }

    let (u0, u1) = if left_candidates.len() >= 3 {
        left_candidates.sort_by(|a, b| a.total_cmp(b));
        right_candidates.sort_by(|a, b| a.total_cmp(b));
        let l = percentile(&left_candidates, 0.12) / (w as f64);
        let r = percentile(&right_candidates, 0.88) / (w as f64);
        if r - l > 0.20 {
            (l, r)
        } else {
            (
                (min_x_all as f64) / (w as f64),
                ((max_x_all + step).min(w) as f64) / (w as f64),
            )
        }
    } else {
        (
            (min_x_all as f64) / (w as f64),
            ((max_x_all + step).min(w) as f64) / (w as f64),
        )
    };

    let v0 = 1.0 - (((max_y_all + step).min(h) as f64) / (h as f64));
    let v1 = 1.0 - ((min_y_all as f64) / (h as f64));
    Some((u0, v0, u1, v1))
}

struct PageMarks {
    text_rects: Vec<Rect>,
    other_bbox: Option<Rect>,
    raster_bounds: Option<Rect>,
}

fn analyze_content_stream(
    doc: &Document,
    bytes: &[u8],
    resources: Option<&Dictionary>,
    media_box: Rect,
    init_state: GState,
    depth: u8,
    marks: &mut PageMarks,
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

    let clip_to_page = |raw: Rect, st: &GState| -> Option<Rect> {
        let clipped = match st.clip_bbox {
            Some(cb) => raw.intersect(cb)?,
            None => raw,
        };
        clipped.intersect(media_box)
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
                    let fs = state.font_size.max(0.01);
                    let fm = fonts
                        .get(&state.font_name)
                        .cloned()
                        .unwrap_or_else(FontMetrics::default_latin);
                    let visible =
                        state.render_mode != 3 && !state.fill_is_white && fm.is_visible_text(bytes);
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
                            state.text_rise - 0.25 * fs,
                            adv,
                            state.text_rise + 0.90 * fs,
                        )
                        .transform(m);
                        if let Some(in_page) = clip_to_page(r, &state) {
                            marks.text_rects.push(in_page);
                        }
                    }
                    tm = mat_mul([1.0, 0.0, 0.0, 1.0, adv, 0.0], tm);
                }
            }
            "TJ" if !ops.is_empty() => {
                if let Ok(arr) = ops[0].as_array() {
                    let fs = state.font_size.max(0.01);
                    let fm = fonts
                        .get(&state.font_name)
                        .cloned()
                        .unwrap_or_else(FontMetrics::default_latin);
                    let mut run_rect: Option<Rect> = None;
                    for item in arr {
                        match item {
                            Object::String(bytes, _) => {
                                let visible = state.render_mode != 3
                                    && !state.fill_is_white
                                    && fm.is_visible_text(bytes);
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
                                        state.text_rise - 0.25 * fs,
                                        adv,
                                        state.text_rise + 0.90 * fs,
                                    )
                                    .transform(m);
                                    if let Some(in_page) = clip_to_page(r, &state) {
                                        union_opt(&mut run_rect, in_page);
                                    }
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
                    if let Some(rr) = run_rect {
                        marks.text_rects.push(rr);
                    }
                }
            }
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
                            && page_r.width() >= media_box.width() * 0.95
                            && page_r.height() >= media_box.height() * 0.95;
                        if !invisible && !is_page_bg {
                            let padded = Rect {
                                x0: page_r.x0 - 0.5,
                                y0: page_r.y0 - 0.5,
                                x1: page_r.x1 + 0.5,
                                y1: page_r.y1 + 0.5,
                            };
                            if let Some(in_page) = clip_to_page(padded, &state) {
                                union_opt(&mut marks.other_bbox, in_page);
                            }
                        }
                    }
                }
                pending_clip = false;
            }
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
                    let Some(in_page) = clip_to_page(img_rect, &state) else {
                        continue;
                    };
                    if in_page.area() >= media_box.area() * 0.65 {
                        if let Some((u0, v0, u1, v1)) = scan_image_content_fraction(doc, stream) {
                            let tight = Rect::from_points(u0, v0, u1, v1).transform(state.ctm);
                            if let Some(r) = clip_to_page(tight, &state) {
                                union_opt(&mut marks.raster_bounds, r);
                            }
                        } else {
                            union_opt(&mut marks.other_bbox, in_page);
                        }
                    } else {
                        union_opt(&mut marks.other_bbox, in_page);
                    }
                } else if subtype == b"Form" {
                    let mut form_state = state.clone();
                    if let Ok(m_obj) = stream.dict.get(b"Matrix")
                        && let Some(Ok(arr)) = resolve_obj(doc, m_obj).map(Object::as_array)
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
                        marks,
                    );
                }
            }
            _ => {}
        }
    }
}

/// Port of `zotero-android-eink`'s `detectTextHorizontalBounds`:
/// groups body-band text rects into lines, splits into horizontal segments,
/// filters out narrow margin segments (e.g. review line numbers), and computes
/// 12th/88th percentiles.
fn detect_text_horizontal_bounds(text_rects: &[Rect], media_box: Rect) -> Option<(f64, f64)> {
    let pw = media_box.width();
    let ph = media_box.height();
    let body_bottom = media_box.y0 + ph * 0.08;
    let body_top = media_box.y0 + ph * 0.90;
    let line_tol = ph * 0.006;
    let seg_gap = pw * 0.015;
    let dense_seg_w = pw * 0.18;
    let narrow_edge_w = pw * 0.08;
    let edge_margin = pw * 0.10;

    let mut body_rects: Vec<Rect> = text_rects
        .iter()
        .copied()
        .filter(|r| {
            let cy = r.center_y();
            cy >= body_bottom && cy <= body_top
        })
        .collect();
    if body_rects.is_empty() {
        return None;
    }
    body_rects.sort_by(|a, b| b.center_y().total_cmp(&a.center_y()));

    struct Line {
        center_y: f64,
        rects: Vec<Rect>,
    }
    let mut lines: Vec<Line> = Vec::new();
    for r in body_rects {
        let cy = r.center_y();
        if let Some(line) = lines.iter_mut().find(|l| (l.center_y - cy).abs() <= line_tol) {
            line.rects.push(r);
        } else {
            lines.push(Line {
                center_y: cy,
                rects: vec![r],
            });
        }
    }

    let mut lefts = Vec::new();
    let mut rights = Vec::new();
    for mut line in lines {
        line.rects.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        let mut seg_l = line.rects[0].x0;
        let mut seg_r = line.rects[0].x1;
        let mut push_seg = |l: f64, r: f64| {
            let sw = r - l;
            let is_narrow_edge = sw <= narrow_edge_w
                && (l - media_box.x0 <= edge_margin || media_box.x1 - r <= edge_margin);
            if sw >= dense_seg_w && !is_narrow_edge {
                lefts.push(l);
                rights.push(r);
            }
        };
        for r in line.rects.iter().skip(1) {
            if r.x0 - seg_r > seg_gap {
                push_seg(seg_l, seg_r);
                seg_l = r.x0;
                seg_r = r.x1;
            } else {
                seg_r = seg_r.max(r.x1);
            }
        }
        push_seg(seg_l, seg_r);
    }

    if lefts.len() < 4 {
        return None;
    }
    lefts.sort_by(|a, b| a.total_cmp(b));
    rights.sort_by(|a, b| a.total_cmp(b));
    let l = percentile(&lefts, 0.12);
    let r = percentile(&rights, 0.88);
    if r - l <= pw * 0.20 {
        return None;
    }
    Some((l, r))
}

fn compute_page_content_box(marks: &PageMarks, media_box: Rect) -> Option<Rect> {
    // 1. Horizontal bounds: prefer zotero-android-eink dense text detection,
    //    then full-page raster scan, then fallback union of all marks.
    let mut all_bbox = marks.other_bbox;
    if let Some(rb) = marks.raster_bounds {
        union_opt(&mut all_bbox, rb);
    }
    for &tr in &marks.text_rects {
        union_opt(&mut all_bbox, tr);
    }
    let all = all_bbox?;

    let (x0, x1) = if let Some((tl, tr)) = detect_text_horizontal_bounds(&marks.text_rects, media_box)
    {
        // Include any wide figure/table that sits inside the main layout without expanding to edge noise.
        let mut l = tl;
        let mut r = tr;
        if let Some(ob) = marks.other_bbox
            && ob.width() >= media_box.width() * 0.25
        {
            l = l.min(ob.x0);
            r = r.max(ob.x1);
        }
        (l, r)
    } else if let Some(rb) = marks.raster_bounds {
        (rb.x0, rb.x1)
    } else {
        (all.x0, all.x1)
    };

    // 2. Vertical bounds: keep all ink within the detected horizontal band (plus a small tolerance)
    //    so titles, footnotes, and figures are never clipped vertically.
    let mut y0 = f64::INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    let band_l = x0 - 15.0;
    let band_r = x1 + 15.0;
    for &tr in &marks.text_rects {
        if tr.x1 >= band_l && tr.x0 <= band_r {
            y0 = y0.min(tr.y0);
            y1 = y1.max(tr.y1);
        }
    }
    if let Some(ob) = marks.other_bbox {
        y0 = y0.min(ob.y0);
        y1 = y1.max(ob.y1);
    }
    if let Some(rb) = marks.raster_bounds {
        y0 = y0.min(rb.y0);
        y1 = y1.max(rb.y1);
    }
    if !y0.is_finite() || !y1.is_finite() || y1 <= y0 {
        y0 = all.y0;
        y1 = all.y1;
    }

    Some(Rect::from_points(x0, y0, x1, y1))
}

fn shift_page_annotations(doc: &mut Document, page_id: ObjectId, dx: f64, dy: f64) {
    let annot_ids: Vec<ObjectId> = {
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            return;
        };
        let Ok(annots_obj) = page_dict.get(b"Annots") else {
            return;
        };
        let Some(Ok(arr)) = resolve_obj(doc, annots_obj).map(Object::as_array) else {
            return;
        };
        arr.iter()
            .filter_map(|item| item.as_reference().ok())
            .collect()
    };

    for aid in annot_ids {
        let Ok(dict) = doc.get_dictionary_mut(aid) else {
            continue;
        };
        if let Ok(Object::Array(rect)) = dict.get_mut(b"Rect")
            && rect.len() >= 4
            && let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
                obj_as_f64(&rect[0]),
                obj_as_f64(&rect[1]),
                obj_as_f64(&rect[2]),
                obj_as_f64(&rect[3]),
            )
        {
            rect[0] = Object::Real((x0 + dx) as f32);
            rect[1] = Object::Real((y0 + dy) as f32);
            rect[2] = Object::Real((x1 + dx) as f32);
            rect[3] = Object::Real((y1 + dy) as f32);
        }
        if let Ok(Object::Array(qp)) = dict.get_mut(b"QuadPoints") {
            for pair in qp.chunks_exact_mut(2) {
                if let (Some(x), Some(y)) = (obj_as_f64(&pair[0]), obj_as_f64(&pair[1])) {
                    pair[0] = Object::Real((x + dx) as f32);
                    pair[1] = Object::Real((y + dy) as f32);
                }
            }
        }
    }
}

/// Applies a zero-origin crop (`MediaBox = CropBox = [0 0 W H]`) by wrapping the
/// page's `/Contents` with `q 1 0 0 1 -x0 -y0 cm` / `Q` and shifting `/Annots`.
fn apply_normalized_crop(doc: &mut Document, page_id: ObjectId, target: Rect) -> bool {
    let w = target.width();
    let h = target.height();
    if w < 30.0 || h < 30.0 {
        return false;
    }

    let existing_contents: Vec<Object> = {
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            return false;
        };
        match page_dict.get(b"Contents") {
            Ok(Object::Reference(id)) => vec![Object::Reference(*id)],
            Ok(Object::Array(arr)) => arr.clone(),
            _ => return false,
        }
    };

    let dx = -target.x0;
    let dy = -target.y0;
    let prefix_bytes = format!("q\n1 0 0 1 {dx:.4} {dy:.4} cm\n").into_bytes();
    let prefix_id = doc.add_object(Stream::new(Dictionary::new(), prefix_bytes));
    let suffix_id = doc.add_object(Stream::new(Dictionary::new(), b"\nQ\n".to_vec()));

    let mut new_contents = Vec::with_capacity(existing_contents.len() + 2);
    new_contents.push(Object::Reference(prefix_id));
    new_contents.extend(existing_contents);
    new_contents.push(Object::Reference(suffix_id));

    let box_arr = Object::Array(vec![
        Object::Real(0.0),
        Object::Real(0.0),
        Object::Real(w as f32),
        Object::Real(h as f32),
    ]);

    let Ok(page_dict) = doc.get_dictionary_mut(page_id) else {
        return false;
    };
    page_dict.set("Contents", Object::Array(new_contents));
    page_dict.set("MediaBox", box_arr.clone());
    page_dict.set("CropBox", box_arr);
    page_dict.remove(b"TrimBox");
    page_dict.remove(b"BleedBox");
    page_dict.remove(b"ArtBox");

    shift_page_annotations(doc, page_id, dx, dy);
    true
}

/// Automatically trims excess white margins and normalizes cropped pages to `[0, 0, W, H]`.
/// Returns `(output_bytes, pages_cropped)`. On any error or when trimming is unnecessary,
/// returns the original `pdf_bytes` untouched.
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
        parity: u8,
        rotated: bool,
        ink: Option<Rect>,
    }

    let multi_page = pages.len() >= 2;
    let mut analyses = Vec::with_capacity(pages.len());

    for (page_num, page_id) in pages {
        let Some(media_box) = get_inherited_box(&doc, page_id, b"CropBox")
            .or_else(|| get_inherited_box(&doc, page_id, b"MediaBox"))
        else {
            continue;
        };
        if media_box.width() < 50.0 || media_box.height() < 50.0 {
            continue;
        }
        let rotated = get_inherited_rotate(&doc, page_id) != 0;
        let resources = get_inherited_resources(&doc, page_id);
        let content_bytes = doc.get_page_content(page_id).unwrap_or_default();
        let mut marks = PageMarks {
            text_rects: Vec::new(),
            other_bbox: None,
            raster_bounds: None,
        };
        analyze_content_stream(
            &doc,
            &content_bytes,
            resources,
            media_box,
            GState::default(),
            0,
            &mut marks,
        );
        let ink = compute_page_content_box(&marks, media_box);
        let size_key = (
            (media_box.width() / 2.0).round() as i32,
            (media_box.height() / 2.0).round() as i32,
        );
        let parity = if multi_page { (page_num % 2) as u8 } else { 0 };
        analyses.push(PageAnalysis {
            page_id,
            media_box,
            size_key,
            parity,
            rotated,
            ink,
        });
    }

    // Group by (size_key, parity) so two-sided papers (like ACM/IEEE manuscripts)
    // crop odd & even pages symmetrically around each side's shifted text block!
    let mut parity_unions: HashMap<((i32, i32), u8), Rect> = HashMap::new();
    for a in &analyses {
        if a.rotated {
            continue;
        }
        let Some(ink) = a.ink else {
            continue;
        };
        let is_full_bleed =
            ink.width() >= a.media_box.width() * 0.96 && ink.height() >= a.media_box.height() * 0.96;
        if is_full_bleed {
            continue;
        }
        parity_unions
            .entry((a.size_key, a.parity))
            .and_modify(|u| *u = u.union(ink))
            .or_insert(ink);
    }

    // Equalize final (W, H) across odd & even parities of the same MediaBox size
    // so every page in the document has the exact same zoom scale.
    let pad = margin_pt.max(0.0);
    let mut size_max_wh: HashMap<(i32, i32), (f64, f64)> = HashMap::new();
    for (&(sk, _), &u) in &parity_unions {
        let w = u.width() + 2.0 * pad;
        let h = u.height() + 2.0 * pad;
        size_max_wh
            .entry(sk)
            .and_modify(|(mw, mh)| {
                *mw = mw.max(w);
                *mh = mh.max(h);
            })
            .or_insert((w, h));
    }

    let mut cropped_count = 0usize;
    for a in &analyses {
        if a.rotated {
            continue;
        }
        if let Some(ink) = a.ink
            && ink.width() >= a.media_box.width() * 0.96
            && ink.height() >= a.media_box.height() * 0.96
        {
            continue;
        }
        let Some(&union_ink) = parity_unions
            .get(&(a.size_key, a.parity))
            .or_else(|| parity_unions.get(&(a.size_key, 1 - a.parity)))
        else {
            continue;
        };
        let (target_w, target_h) = size_max_wh
            .get(&a.size_key)
            .copied()
            .unwrap_or((union_ink.width() + 2.0 * pad, union_ink.height() + 2.0 * pad));
        let target_w = target_w.min(a.media_box.width());
        let target_h = target_h.min(a.media_box.height());

        // Center union_ink inside (target_w, target_h), clamped cleanly inside MediaBox.
        let cx = (union_ink.x0 + union_ink.x1) * 0.5;
        let cy = (union_ink.y0 + union_ink.y1) * 0.5;
        let mut x0 = cx - target_w * 0.5;
        let mut x1 = cx + target_w * 0.5;
        if x0 < a.media_box.x0 {
            x1 += a.media_box.x0 - x0;
            x0 = a.media_box.x0;
        }
        if x1 > a.media_box.x1 {
            x0 -= x1 - a.media_box.x1;
            x1 = a.media_box.x1;
        }
        x0 = x0.max(a.media_box.x0);
        x1 = x1.min(a.media_box.x1);

        let mut y0 = cy - target_h * 0.5;
        let mut y1 = cy + target_h * 0.5;
        if y0 < a.media_box.y0 {
            y1 += a.media_box.y0 - y0;
            y0 = a.media_box.y0;
        }
        if y1 > a.media_box.y1 {
            y0 -= y1 - a.media_box.y1;
            y1 = a.media_box.y1;
        }
        y0 = y0.max(a.media_box.y0);
        y1 = y1.min(a.media_box.y1);

        let target = Rect::from_points(x0, y0, x1, y1);
        let saved_w = a.media_box.width() - target.width();
        let saved_h = a.media_box.height() - target.height();
        if saved_w < 12.0 && saved_h < 12.0 {
            continue;
        }
        if target.width() < a.media_box.width() * 0.35
            || target.height() < a.media_box.height() * 0.35
        {
            continue;
        }
        if apply_normalized_crop(&mut doc, a.page_id, target) {
            cropped_count += 1;
        }
    }

    if cropped_count == 0 {
        return (pdf_bytes.to_vec(), 0);
    }

    let mut out = Vec::with_capacity(pdf_bytes.len() + 2048);
    match doc.save_to(&mut out) {
        Ok(()) if out.len() >= 16 => (out, cropped_count),
        _ => (pdf_bytes.to_vec(), 0),
    }
}

//! Pure-Rust Kindle Scribe `.nbk` (KDF) handwritten notebook decoder.
//! Decodes KDF SQLite -> Ion fragments -> template SVG + stroke SVG layers -> JSON.

use std::collections::HashMap;
use std::io::Write;

use base64::Engine as _;
use boko::kfx::ion::{ION_MAGIC, IonParser, IonValue};
use boko::kfx::symbols::KFX_SYMBOL_TABLE;
use flate2::Compression;
use flate2::write::ZlibEncoder;

use crate::doc2epub::xml_escape;
use crate::sqlite_ro::{SqliteDb, unwrap_kdf_sqlite};

// Key KFX system symbol IDs (matching KFX_SYMBOL_TABLE / kfxlib YJ_symbols)
const SYM_ION_SYMBOL_TABLE: u64 = 3;
const SYM_IMPORTS: u64 = 6;
const SYM_SYMBOLS: u64 = 7;
const SYM_MAX_ID: u64 = 8;

const SYM_WIDTH: u64 = 56;
const SYM_HEIGHT: u64 = 57;
const SYM_FILL_COLOR: u64 = 70;
const SYM_FILL_OPACITY: u64 = 72;
const SYM_STROKE_COLOR: u64 = 75;
const SYM_STROKE_WIDTH: u64 = 76;
const SYM_STROKE_LINECAP: u64 = 77;
const SYM_TRANSFORM: u64 = 98;
const SYM_PAGE_TEMPLATES: u64 = 141;
const SYM_CONTENT_LIST: u64 = 146;
const SYM_LAYOUT: u64 = 156;
const SYM_TYPE: u64 = 159;
const SYM_READING_ORDERS: u64 = 169;
const SYM_SECTIONS: u64 = 170;
const SYM_SECTION_NAME: u64 = 174;
const SYM_STORY_NAME: u64 = 176;
const SYM_READING_ORDER_NAME: u64 = 178;
const SYM_PATH_LIST: u64 = 249;
const SYM_SHAPE_LIST: u64 = 250;
const SYM_DOCUMENT_DATA_LEGACY: u64 = 258;
const SYM_STORY: u64 = 259;
const SYM_SECTION: u64 = 260;
const SYM_CONTAINER: u64 = 270;
const SYM_SHAPE: u64 = 273;
const SYM_VALUE: u64 = 307;
const SYM_STROKE_LINEJOIN: u64 = 529;
const SYM_STROKE_MITERLIMIT: u64 = 530;
const SYM_STROKE_DASHARRAY: u64 = 531;
const SYM_STROKE_DASHOFFSET: u64 = 532;
const SYM_DOCUMENT_DATA: u64 = 538;
const SYM_ID: u64 = 598;
const SYM_CONTENT_FRAGMENT: u64 = 608;
const SYM_PATH_BUNDLE: u64 = 692;
const SYM_PATHS: u64 = 693;

const SVG_HEADER: &str = "<?xml version='1.0' encoding='utf-8'?>\n<!DOCTYPE svg PUBLIC '-//W3C//DTD SVG 1.1//EN' 'http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd'>\n";

struct SymTab {
    base_max_id: u64,
    local: Vec<String>,
    name_to_id: HashMap<String, u64>,
}

impl SymTab {
    fn new() -> Self {
        Self {
            base_max_id: 816,
            local: Vec::new(),
            name_to_id: HashMap::new(),
        }
    }

    fn load_from_ion(&mut self, val: &IonValue) {
        let fields = match unwrap_annotated(val) {
            IonValue::Struct(f) => f,
            _ => return,
        };
        let mut import_max = 9u64;
        for (k, v) in fields {
            if *k == SYM_IMPORTS
                && let IonValue::List(items) = v
            {
                for imp in items {
                    if let IonValue::Struct(imp_fields) = unwrap_annotated(imp) {
                        for (ik, iv) in imp_fields {
                            if *ik == SYM_MAX_ID
                                && let Some(m) = as_u64(iv)
                            {
                                import_max += m;
                            }
                        }
                    }
                }
            }
        }
        if import_max > 9 {
            self.base_max_id = import_max;
        }
        for (k, v) in fields {
            if *k == SYM_SYMBOLS
                && let IonValue::List(syms) = v
            {
                for s in syms {
                    if let IonValue::String(name) = s {
                        let id = self.base_max_id + 1 + self.local.len() as u64;
                        self.name_to_id.insert(name.clone(), id);
                        self.local.push(name.clone());
                    }
                }
            }
        }
    }

    fn resolve(&self, id: u64) -> String {
        if id > self.base_max_id {
            let idx = (id - self.base_max_id - 1) as usize;
            if let Some(name) = self.local.get(idx) {
                return name.clone();
            }
        }
        if (id as usize) < KFX_SYMBOL_TABLE.len() {
            return KFX_SYMBOL_TABLE[id as usize].to_string();
        }
        format!("${id}")
    }

    fn id_of(&self, name: &str) -> Option<u64> {
        self.name_to_id.get(name).copied()
    }
}

fn unwrap_annotated(v: &IonValue) -> &IonValue {
    match v {
        IonValue::Annotated(_, inner) => unwrap_annotated(inner),
        other => other,
    }
}

fn annotation_id(v: &IonValue) -> Option<u64> {
    match v {
        IonValue::Annotated(annots, _) => annots.first().copied(),
        _ => None,
    }
}

fn as_i64(v: &IonValue) -> Option<i64> {
    match unwrap_annotated(v) {
        IonValue::Int(i) => Some(*i),
        IonValue::Float(f) => Some(*f as i64),
        IonValue::Decimal(s) => s.parse::<f64>().ok().map(|f| f as i64),
        _ => None,
    }
}

fn as_u64(v: &IonValue) -> Option<u64> {
    as_i64(v).and_then(|i| if i >= 0 { Some(i as u64) } else { None })
}

fn as_f64(v: &IonValue) -> Option<f64> {
    match unwrap_annotated(v) {
        IonValue::Float(f) => Some(*f),
        IonValue::Int(i) => Some(*i as f64),
        IonValue::Decimal(s) => s.parse::<f64>().ok(),
        _ => None,
    }
}

fn as_sym_or_str(v: &IonValue, symtab: &SymTab) -> Option<String> {
    match unwrap_annotated(v) {
        IonValue::Symbol(id) => Some(symtab.resolve(*id)),
        IonValue::String(s) => Some(s.clone()),
        _ => None,
    }
}

fn struct_get<'a>(v: &'a IonValue, key: u64) -> Option<&'a IonValue> {
    match unwrap_annotated(v) {
        IonValue::Struct(fields) => fields.iter().find(|(k, _)| *k == key).map(|(_, val)| val),
        _ => None,
    }
}

fn struct_get_named<'a>(v: &'a IonValue, name: &str, symtab: &SymTab) -> Option<&'a IonValue> {
    let id = symtab.id_of(name)?;
    struct_get(v, id)
}

fn parse_ion_blob(blob: &[u8]) -> Option<IonValue> {
    if blob.len() < 4 || blob[..4] != ION_MAGIC {
        return None;
    }
    let mut parser = IonParser::new(blob);
    parser.parse().ok()
}

pub struct DecodedPage {
    pub id: String,
    pub layers: Vec<String>,
}

/// Decode a Kindle Scribe `.nbk` file into an ordered list of pages with SVG layers.
pub fn decode_nbk_pages(raw: &[u8]) -> Result<Vec<DecodedPage>, String> {
    let unwrapped = unwrap_kdf_sqlite(raw);
    let db = SqliteDb::open(&unwrapped)?;
    let roots = db.table_roots()?;

    // Merge base `fragments` and `local_delta_fragments` (respecting `deleted` flag).
    let mut raw_frags: HashMap<String, Vec<u8>> = HashMap::new();
    if let Some(&root) = roots.get("fragments") {
        for row in db.scan_table(root)? {
            if row.len() >= 3
                && let Some(id) = row[0].as_str().map(str::to_string)
                && let Some(payload) = row[2].clone().into_bytes()
            {
                raw_frags.insert(id, payload);
            }
        }
    }
    if let Some(&root) = roots.get("local_delta_fragments") {
        for row in db.scan_table(root)? {
            if row.len() >= 4
                && let Some(id) = row[0].as_str().map(str::to_string)
            {
                let deleted = row[3].as_i64().unwrap_or(0) != 0;
                if deleted {
                    raw_frags.remove(&id);
                } else if let Some(payload) = row[2].clone().into_bytes() {
                    raw_frags.insert(id, payload);
                }
            }
        }
    }

    if raw_frags.is_empty() {
        return Err("Notebook contains no fragments".to_string());
    }

    // 1. Parse local symbol table first.
    let mut symtab = SymTab::new();
    if let Some(st_blob) = raw_frags.get("$ion_symbol_table")
        && let Some(val) = parse_ion_blob(st_blob)
    {
        symtab.load_from_ion(&val);
    }

    // 2. Parse all Ion fragments and index by (ftype, fid).
    let mut sections: HashMap<String, IonValue> = HashMap::new();
    let mut stories: HashMap<String, IonValue> = HashMap::new();
    let mut content_frags: HashMap<String, IonValue> = HashMap::new();
    let mut doc_data: Option<IonValue> = None;
    let mut doc_data_legacy: Option<IonValue> = None;
    let mut path_bundles: HashMap<String, IonValue> = HashMap::new();

    for (frag_id, blob) in &raw_frags {
        if frag_id == "$ion_symbol_table" {
            continue;
        }
        let Some(val) = parse_ion_blob(blob) else {
            continue;
        };
        let ftype = annotation_id(&val);
        match ftype {
            Some(SYM_ION_SYMBOL_TABLE) => symtab.load_from_ion(&val),
            Some(SYM_DOCUMENT_DATA) => doc_data = Some(val),
            Some(SYM_DOCUMENT_DATA_LEGACY) => doc_data_legacy = Some(val),
            Some(SYM_SECTION) => {
                let sec_name = struct_get(&val, SYM_SECTION_NAME)
                    .and_then(|v| as_sym_or_str(v, &symtab))
                    .unwrap_or_else(|| frag_id.clone());
                sections.insert(sec_name, val);
            }
            Some(SYM_STORY) => {
                let story_name = struct_get(&val, SYM_STORY_NAME)
                    .and_then(|v| as_sym_or_str(v, &symtab))
                    .unwrap_or_else(|| frag_id.clone());
                stories.insert(story_name, val);
            }
            Some(SYM_CONTENT_FRAGMENT) => {
                content_frags.insert(frag_id.clone(), val);
            }
            Some(SYM_PATH_BUNDLE) => {
                path_bundles.insert(frag_id.clone(), val);
            }
            _ => {}
        }
    }

    let dd = doc_data
        .or(doc_data_legacy)
        .ok_or_else(|| "Notebook is missing document_data ($538)".to_string())?;

    let default_template_id = struct_get_named(&dd, "nmdl.template_id", &symtab)
        .and_then(|v| as_sym_or_str(v, &symtab));

    // Extract page reading order (ignoring note_template_collection) and template collection.
    let mut page_ids: Vec<String> = Vec::new();
    let mut template_ids: Vec<String> = Vec::new();
    if let Some(IonValue::List(orders)) = struct_get(&dd, SYM_READING_ORDERS) {
        for order in orders {
            let name = struct_get(order, SYM_READING_ORDER_NAME)
                .and_then(|v| as_sym_or_str(v, &symtab))
                .unwrap_or_default();
            let secs: Vec<String> = match struct_get(order, SYM_SECTIONS) {
                Some(IonValue::List(list)) => list
                    .iter()
                    .filter_map(|v| as_sym_or_str(v, &symtab))
                    .collect(),
                _ => Vec::new(),
            };
            if name == "note_template_collection" {
                template_ids.extend(secs);
            } else if page_ids.is_empty() {
                page_ids = secs;
            }
        }
    }

    if page_ids.is_empty() {
        return Err("Notebook contains no readable pages".to_string());
    }

    // 3. Render template SVGs keyed by template section ID.
    let mut template_svgs: HashMap<String, String> = HashMap::new();
    for tid in &template_ids {
        if let Some(tsec) = sections.get(tid)
            && let Some(svg) = render_template_section(tsec, &stories, &content_frags, &path_bundles, &symtab)
        {
            template_svgs.insert(tid.clone(), svg);
        }
    }

    // 4. Render each page's layers (template SVG first if present, then strokes SVG).
    let mut out_pages = Vec::with_capacity(page_ids.len());
    for pid in page_ids {
        let sec = sections
            .get(&pid)
            .ok_or_else(|| format!("Missing notebook page section {pid}"))?;
        let width = struct_get_named(sec, "nmdl.canvas_width", &symtab)
            .and_then(as_i64)
            .unwrap_or(15624);
        let height = struct_get_named(sec, "nmdl.canvas_height", &symtab)
            .and_then(as_i64)
            .unwrap_or(20832);
        let tid = struct_get_named(sec, "nmdl.template_id", &symtab)
            .and_then(|v| as_sym_or_str(v, &symtab))
            .or_else(|| default_template_id.clone());

        let strokes_svg = render_page_strokes_svg(
            sec,
            width,
            height,
            &stories,
            &content_frags,
            &symtab,
        );

        let mut layers = Vec::with_capacity(2);
        if let Some(ref tid_str) = tid
            && tid_str != "$349"
            && let Some(tsvg) = template_svgs.get(tid_str)
        {
            layers.push(tsvg.clone());
        }
        layers.push(strokes_svg);

        out_pages.push(DecodedPage { id: pid, layers });
    }

    Ok(out_pages)
}

/// Serialize decoded pages into the exact JSON format consumed by `viewer.js`.
pub fn decode_nbk_json(raw: &[u8]) -> Result<String, String> {
    let pages = decode_nbk_pages(raw)?;
    let mut out = String::with_capacity(pages.len() * 2048);
    out.push('[');
    for (pi, page) in pages.iter().enumerate() {
        if pi > 0 {
            out.push(',');
        }
        out.push_str("{\"id\":");
        push_json_string(&mut out, &page.id);
        out.push_str(",\"layers\":[");
        for (li, layer) in page.layers.iter().enumerate() {
            if li > 0 {
                out.push(',');
            }
            push_json_string(&mut out, layer);
        }
        out.push_str("]}");
    }
    out.push(']');
    Ok(out)
}

fn push_json_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

// ============================================================================
// Template SVG rendering (KVG shape_list -> <svg>)
// ============================================================================

fn extract_dimension(v: &IonValue) -> Option<f64> {
    match unwrap_annotated(v) {
        IonValue::Struct(_) => struct_get(v, SYM_VALUE).and_then(as_f64),
        other => as_f64(other),
    }
}

fn render_template_section(
    section: &IonValue,
    stories: &HashMap<String, IonValue>,
    content_frags: &HashMap<String, IonValue>,
    path_bundles: &HashMap<String, IonValue>,
    symtab: &SymTab,
) -> Option<String> {
    let page_templates = match struct_get(section, SYM_PAGE_TEMPLATES)? {
        IonValue::List(l) => l,
        _ => return None,
    };
    for pt in page_templates {
        if let Some(svg) = find_and_render_kvg(pt, stories, content_frags, path_bundles, symtab, 0) {
            return Some(svg);
        }
    }
    None
}

fn find_and_render_kvg(
    node: &IonValue,
    stories: &HashMap<String, IonValue>,
    content_frags: &HashMap<String, IonValue>,
    path_bundles: &HashMap<String, IonValue>,
    symtab: &SymTab,
    depth: usize,
) -> Option<String> {
    if depth > 32 {
        return None;
    }
    if let IonValue::Symbol(sym_id) = unwrap_annotated(node) {
        let name = symtab.resolve(*sym_id);
        if let Some(frag) = content_frags.get(&name) {
            return find_and_render_kvg(frag, stories, content_frags, path_bundles, symtab, depth + 1);
        }
        return None;
    }

    if let Some(IonValue::List(shapes)) = struct_get(node, SYM_SHAPE_LIST) {
        let w = struct_get(node, SYM_WIDTH).and_then(extract_dimension).unwrap_or(1860.0);
        let h = struct_get(node, SYM_HEIGHT).and_then(extract_dimension).unwrap_or(2480.0);
        let mut svg = String::with_capacity(shapes.len() * 96 + 256);
        svg.push_str(SVG_HEADER);
        svg.push_str(&format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" version=\"1.1\" preserveAspectRatio=\"xMidYMid meet\" viewBox=\"0 0 {} {}\">",
            fmt_num(w),
            fmt_num(h)
        ));
        for shape in shapes {
            render_kvg_shape(shape, path_bundles, symtab, &mut svg);
        }
        svg.push_str("</svg>");
        return Some(svg);
    }

    if let Some(story_ref) = struct_get(node, SYM_STORY_NAME)
        && let Some(sname) = as_sym_or_str(story_ref, symtab)
        && let Some(story) = stories.get(&sname)
        && let Some(IonValue::List(items)) = struct_get(story, SYM_CONTENT_LIST)
    {
        for item in items {
            if let Some(svg) = find_and_render_kvg(item, stories, content_frags, path_bundles, symtab, depth + 1) {
                return Some(svg);
            }
        }
    }

    if let Some(IonValue::List(items)) = struct_get(node, SYM_CONTENT_LIST) {
        for item in items {
            if let Some(svg) = find_and_render_kvg(item, stories, content_frags, path_bundles, symtab, depth + 1) {
                return Some(svg);
            }
        }
    }

    None
}

fn render_kvg_shape(
    shape: &IonValue,
    path_bundles: &HashMap<String, IonValue>,
    symtab: &SymTab,
    svg: &mut String,
) {
    let stype = struct_get(shape, SYM_TYPE).and_then(|v| match unwrap_annotated(v) {
        IonValue::Symbol(id) => Some(*id),
        _ => None,
    });
    if stype != Some(SYM_SHAPE) {
        return;
    }
    let Some(path_val) = struct_get(shape, SYM_PATH_LIST) else {
        return;
    };
    let d = render_kvg_path(path_val, path_bundles, symtab);
    if d.is_empty() {
        return;
    }

    svg.push_str("<path d=\"");
    svg.push_str(&d);
    svg.push('"');

    let mut has_fill = false;
    let mut has_stroke = false;

    if let Some(v) = struct_get(shape, SYM_FILL_COLOR).and_then(as_i64) {
        svg.push_str(" fill=\"");
        svg.push_str(&color_str(v));
        svg.push('"');
        has_fill = true;
    }
    if let Some(v) = struct_get(shape, SYM_FILL_OPACITY).and_then(as_f64) {
        svg.push_str(&format!(" fill-opacity=\"{}\"", fmt_num(v)));
    }
    if let Some(v) = struct_get(shape, SYM_STROKE_COLOR).and_then(as_i64) {
        svg.push_str(" stroke=\"");
        svg.push_str(&color_str(v));
        svg.push('"');
        has_stroke = true;
    }
    if let Some(v) = struct_get(shape, SYM_STROKE_WIDTH).and_then(as_f64) {
        svg.push_str(&format!(" stroke-width=\"{}\"", fmt_num(v)));
    }
    if let Some(v) = struct_get(shape, SYM_STROKE_LINECAP).and_then(|v| as_sym_or_str(v, symtab)) {
        svg.push_str(&format!(" stroke-linecap=\"{}\"", xml_escape(&v)));
    }
    if let Some(v) = struct_get(shape, SYM_STROKE_LINEJOIN).and_then(|v| as_sym_or_str(v, symtab)) {
        svg.push_str(&format!(" stroke-linejoin=\"{}\"", xml_escape(&v)));
    }
    if let Some(v) = struct_get(shape, SYM_STROKE_MITERLIMIT).and_then(as_f64) {
        svg.push_str(&format!(" stroke-miterlimit=\"{}\"", fmt_num(v)));
    }
    if let Some(IonValue::List(dashes)) = struct_get(shape, SYM_STROKE_DASHARRAY) {
        let parts: Vec<String> = dashes.iter().filter_map(as_f64).map(fmt_num).collect();
        if !parts.is_empty() {
            svg.push_str(&format!(" stroke-dasharray=\"{}\"", parts.join(" ")));
        }
    }
    if let Some(v) = struct_get(shape, SYM_STROKE_DASHOFFSET).and_then(as_f64) {
        svg.push_str(&format!(" stroke-dashoffset=\"{}\"", fmt_num(v)));
    }
    if let Some(v) = struct_get(shape, SYM_TRANSFORM)
        && let Some(tr) = format_transform(v)
    {
        svg.push_str(&format!(" transform=\"{tr}\""));
    }
    if has_stroke && !has_fill {
        svg.push_str(" fill=\"none\"");
    }
    svg.push_str("/>");
}

fn render_kvg_path(
    path_val: &IonValue,
    path_bundles: &HashMap<String, IonValue>,
    symtab: &SymTab,
) -> String {
    if let IonValue::Struct(_) = unwrap_annotated(path_val) {
        // Indirect path_bundle reference: {name: ..., $403: index}
        let bname = struct_get(path_val, 4).and_then(|v| as_sym_or_str(v, symtab));
        let idx = struct_get(path_val, 403).and_then(as_u64);
        if let (Some(bn), Some(i)) = (bname, idx)
            && let Some(bundle) = path_bundles.get(&bn)
            && let Some(IonValue::List(paths)) = struct_get(bundle, SYM_PATHS)
            && let Some(inner) = paths.get(i as usize)
        {
            return render_kvg_path(inner, path_bundles, symtab);
        }
        return String::new();
    }

    let IonValue::List(elems) = unwrap_annotated(path_val) else {
        return String::new();
    };
    let mut d = Vec::new();
    let mut i = 0;
    while i < elems.len() {
        let Some(inst) = as_i64(&elems[i]) else {
            break;
        };
        i += 1;
        let (cmd, nargs) = match inst {
            0 => ("M", 2),
            1 => ("L", 2),
            2 => ("Q", 4),
            3 => ("C", 6),
            4 => ("Z", 0),
            _ => break,
        };
        if i + nargs > elems.len() {
            break;
        }
        d.push(cmd.to_string());
        for j in 0..nargs {
            if let Some(v) = as_f64(&elems[i + j]) {
                d.push(fmt_num(v));
            }
        }
        i += nargs;
    }
    d.join(" ")
}

// ============================================================================
// Page Stroke SVG rendering (matches kfxlib yj_to_epub_notebook.py)
// ============================================================================

struct PageSvgBuilder {
    body: String,
    opacity_groups: Vec<(String, String)>, // (opacity_str, inner_svg)
}

impl PageSvgBuilder {
    fn new() -> Self {
        Self {
            body: String::new(),
            opacity_groups: Vec::new(),
        }
    }

    fn append_to_opacity(&mut self, opacity_str: &str, chunk: &str) {
        for (op, buf) in &mut self.opacity_groups {
            if op == opacity_str {
                buf.push_str(chunk);
                return;
            }
        }
        self.opacity_groups
            .push((opacity_str.to_string(), chunk.to_string()));
    }

    fn finish(self, width: i64, height: i64) -> String {
        let mut svg = String::with_capacity(self.body.len() + 512);
        svg.push_str(SVG_HEADER);
        svg.push_str(&format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" version=\"1.1\" preserveAspectRatio=\"xMidYMid meet\" viewBox=\"0 0 {width} {height}\">"
        ));
        svg.push_str(&self.body);
        for (op, inner) in self.opacity_groups {
            svg.push_str(&format!("<g opacity=\"{op}\">{inner}</g>"));
        }
        svg.push_str("</svg>");
        svg
    }
}

fn render_page_strokes_svg(
    section: &IonValue,
    width: i64,
    height: i64,
    stories: &HashMap<String, IonValue>,
    content_frags: &HashMap<String, IonValue>,
    symtab: &SymTab,
) -> String {
    let mut builder = PageSvgBuilder::new();
    if let Some(IonValue::List(pts)) = struct_get(section, SYM_PAGE_TEMPLATES) {
        for pt in pts {
            walk_notebook_content(pt, stories, content_frags, symtab, &mut builder, 0);
        }
    }
    builder.finish(width, height)
}

fn walk_notebook_content(
    node: &IonValue,
    stories: &HashMap<String, IonValue>,
    content_frags: &HashMap<String, IonValue>,
    symtab: &SymTab,
    builder: &mut PageSvgBuilder,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    if let IonValue::Symbol(sym_id) = unwrap_annotated(node) {
        let name = symtab.resolve(*sym_id);
        if let Some(frag) = content_frags.get(&name) {
            walk_notebook_content(frag, stories, content_frags, symtab, builder, depth + 1);
        }
        return;
    }

    let ctype = struct_get(node, SYM_TYPE).and_then(|v| match unwrap_annotated(v) {
        IonValue::Symbol(id) => Some(*id),
        _ => None,
    });
    if ctype != Some(SYM_CONTAINER) {
        return;
    }

    if let Some(IonValue::List(items)) = struct_get(node, SYM_CONTENT_LIST) {
        for item in items {
            walk_notebook_content(item, stories, content_frags, symtab, builder, depth + 1);
        }
    } else if let Some(story_ref) = struct_get(node, SYM_STORY_NAME)
        && let Some(sname) = as_sym_or_str(story_ref, symtab)
        && let Some(story) = stories.get(&sname)
        && let Some(IonValue::List(items)) = struct_get(story, SYM_CONTENT_LIST)
    {
        for item in items {
            walk_notebook_content(item, stories, content_frags, symtab, builder, depth + 1);
        }
    }

    if struct_get(node, SYM_LAYOUT).is_none()
        && let Some(nmdl_type) = struct_get_named(node, "nmdl.type", symtab)
            .and_then(|v| as_sym_or_str(v, symtab))
    {
        if nmdl_type == "nmdl.stroke" {
            render_stroke(node, symtab, builder);
        }
    }
}

fn render_stroke(node: &IonValue, symtab: &SymTab, builder: &mut PageSvgBuilder) {
    let brush_type = struct_get_named(node, "nmdl.brush_type", symtab)
        .and_then(as_i64)
        .unwrap_or(0);
    let color = struct_get_named(node, "nmdl.color", symtab)
        .and_then(as_i64)
        .unwrap_or(0);
    let random_seed = struct_get_named(node, "nmdl.random_seed", symtab).and_then(as_u64);
    let thickness_f = struct_get_named(node, "nmdl.thickness", symtab)
        .and_then(as_f64)
        .unwrap_or(31.5);
    let bounds: Vec<i64> = match struct_get_named(node, "nmdl.stroke_bounds", symtab) {
        Some(IonValue::List(l)) => l.iter().filter_map(as_i64).collect(),
        _ => return,
    };
    if bounds.len() < 4 {
        return;
    }
    let Some(pts_struct) = struct_get_named(node, "nmdl.stroke_points", symtab) else {
        return;
    };
    let num_points = struct_get_named(pts_struct, "nmdl.num_points", symtab)
        .and_then(as_u64)
        .unwrap_or(0) as usize;
    if num_points == 0 {
        return;
    }

    let decode_field = |field: &str| -> Vec<i64> {
        match struct_get_named(pts_struct, field, symtab).map(unwrap_annotated) {
            Some(IonValue::Blob(b)) => decode_stroke_values(b, num_points).unwrap_or_default(),
            _ => Vec::new(),
        }
    };

    let xs = decode_field("nmdl.position_x");
    let ys = decode_field("nmdl.position_y");
    if xs.len() < num_points || ys.len() < num_points {
        return;
    }
    let tafs = decode_field("nmdl.thickness_adjust_factor");
    let dafs = decode_field("nmdl.density_adjust_factor");

    let variable_density = dafs.iter().any(|&v| v != 100);
    let variable_thickness = tafs.iter().any(|&v| v != 100);

    let opacity: f64 = if brush_type == 1 { 0.2 } else { 1.0 };
    let base_thickness = thickness_f.round() as i64;

    let mut points: Vec<(i64, i64, i64, f64)> = Vec::with_capacity(num_points);
    let mut last_xy: Option<(i64, i64)> = None;
    for i in 0..num_points {
        let x = xs[i] + bounds[0];
        let y = ys[i] + bounds[1];
        let mut taf = if variable_thickness && i < tafs.len() {
            tafs[i]
        } else {
            100
        };
        let daf = if variable_density && i < dafs.len() {
            dafs[i]
        } else {
            100
        };
        taf = (taf / 10) * 10; // QUANTIZE_THICKNESS
        let t = (thickness_f * taf as f64 / 100.0).round() as i64;
        let d = daf as f64 / 100.0;
        if last_xy != Some((x, y)) {
            points.push((x, y, t, d));
            last_xy = Some((x, y));
        }
    }

    if points.is_empty() {
        return;
    }

    let loc_id = struct_get(node, SYM_ID).and_then(|v| as_sym_or_str(v, symtab));
    let transform = struct_get(node, SYM_TRANSFORM).and_then(format_transform);

    let mut g = String::new();
    g.push_str("<g");
    if let Some(id) = loc_id {
        g.push_str(&format!(" id=\"{}\"", xml_escape(&id)));
    }
    if variable_density {
        g.push_str(&format!(" stroke=\"none\" fill=\"{}\"", color_str(color)));
    } else {
        g.push_str(&format!(
            " fill=\"none\" stroke=\"{}\" stroke-width=\"{}\" stroke-linejoin=\"round\" stroke-linecap=\"round\"",
            color_str(color),
            base_thickness
        ));
    }
    if let Some(tr) = transform {
        g.push_str(&format!(" transform=\"{tr}\""));
    }
    g.push('>');

    if variable_density {
        if let Some(img_tag) = render_variable_density_png(&points, &bounds, color, random_seed) {
            g.push_str(&img_tag);
        }
    } else {
        // Segment by thickness/density changes (with 2-point overlap matching INCLUDE_PRIOR_LINE_SEGMENT).
        let mut paths: Vec<(Vec<(i64, i64)>, i64)> = Vec::new();
        let mut prev_td: Option<(i64, i64)> = None;
        for (i, &(x, y, t, d)) in points.iter().enumerate() {
            let td = (t, (d * 1000.0).round() as i64);
            if i == 0 || prev_td != Some(td) {
                let mut seg = Vec::new();
                for back in [2usize, 1] {
                    if i >= back {
                        seg.push((points[i - back].0, points[i - back].1));
                    }
                }
                paths.push((seg, t));
            }
            if let Some((seg, _)) = paths.last_mut() {
                seg.push((x, y));
            }
            prev_td = Some(td);
        }

        for (seg, t) in paths {
            if seg.len() <= 1 {
                continue;
            }
            g.push_str("<path");
            if (t as f64 - thickness_f).abs() > 0.5 {
                g.push_str(&format!(" stroke-width=\"{t}\""));
            }
            g.push_str(" d=\"");
            for (idx, (px, py)) in seg.iter().enumerate() {
                if idx == 0 {
                    g.push_str(&format!("M {px} {py}"));
                } else {
                    g.push_str(&format!(" L {px} {py}"));
                }
            }
            g.push_str("\"/>");
        }
    }

    g.push_str("</g>");

    if opacity < 1.0 {
        builder.append_to_opacity(&format!("{opacity:.2}"), &g);
    } else {
        builder.body.push_str(&g);
    }
}

/// Decode Kindle Scribe delta-of-delta nibble-packed stroke coordinate/pressure stream.
pub fn decode_stroke_values(data: &[u8], num_points: usize) -> Result<Vec<i64>, String> {
    if data.len() < 6 || data[0] != 0x01 || data[1] != 0x01 {
        return Err("Invalid stroke data header".to_string());
    }
    let num_vals = u32::from_le_bytes([data[2], data[3], data[4], data[5]]) as usize;
    if num_vals != num_points {
        return Err(format!("Stroke count mismatch: {num_vals} vs {num_points}"));
    }
    let instr_bytes = num_vals.div_ceil(2);
    if 6 + instr_bytes > data.len() {
        return Err("Truncated stroke instruction stream".to_string());
    }
    let mut instrs = Vec::with_capacity(num_vals);
    for &b in &data[6..6 + instr_bytes] {
        instrs.push(b >> 4);
        if instrs.len() < num_vals {
            instrs.push(b & 0x0f);
        }
    }

    let mut pos = 6 + instr_bytes;
    let mut vals = Vec::with_capacity(num_vals);
    let mut change: i64 = 0;
    let mut value: i64 = 0;

    for (i, &instr) in instrs.iter().enumerate() {
        let n = (instr & 3) as usize;
        let mut inc: i64 = if (instr & 4) != 0 {
            n as i64
        } else {
            if pos + n > data.len() {
                return Err("Truncated stroke value stream".to_string());
            }
            let v = match n {
                0 => 0,
                1 => data[pos] as i64,
                2 => u16::from_le_bytes([data[pos], data[pos + 1]]) as i64,
                3 => (data[pos] as i64) | ((u16::from_le_bytes([data[pos + 1], data[pos + 2]]) as i64) << 8),
                _ => unreachable!(),
            };
            pos += n;
            v
        };
        if (instr & 8) != 0 {
            inc = -inc;
        }
        if i == 0 {
            change = 0;
            value = inc;
        } else {
            change += inc;
            value += change;
        }
        vals.push(value);
    }
    Ok(vals)
}

// ============================================================================
// Pencil variable-density rasterizer + minimal pure-Rust PNG encoder
// ============================================================================

struct XorShift64(u64);
impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 { 0x9e3779b97f4a7c15 } else { seed })
    }
    fn next_f64(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        ((x >> 11) as f64) / ((1u64 << 53) as f64)
    }
}

fn render_variable_density_png(
    points: &[(i64, i64, i64, f64)],
    bounds: &[i64],
    color: i64,
    seed: Option<u64>,
) -> Option<String> {
    const SCALE: i64 = 8;
    const GAMMA: f64 = 3.5;
    const FEATHER: f64 = 0.75;

    let bw = (bounds[2] - bounds[0]).max(SCALE);
    let bh = (bounds[3] - bounds[1]).max(SCALE);
    let pw = (bw / SCALE).clamp(1, 4096) as usize;
    let ph = (bh / SCALE).clamp(1, 4096) as usize;

    fn subdivide(
        pts: &mut Vec<(i64, i64, f64, f64)>,
        p1: (i64, i64, f64, f64),
        p2: (i64, i64, f64, f64),
        depth: usize,
    ) {
        if depth > 12 {
            return;
        }
        let dist = (((p2.0 - p1.0) as f64).hypot((p2.1 - p1.1) as f64)).max(0.0);
        if dist > p1.2.max(p2.2).max(2.0) {
            let mid = (
                (p1.0 + p2.0) / 2,
                (p1.1 + p2.1) / 2,
                (p1.2 + p2.2) / 2.0,
                (p1.3 + p2.3) / 2.0,
            );
            subdivide(pts, p1, mid, depth + 1);
            subdivide(pts, mid, p2, depth + 1);
            pts.push(mid);
        }
    }

    let mut dense_pts: Vec<(i64, i64, f64, f64)> = Vec::new();
    let mut prev: Option<(i64, i64, f64, f64)> = None;
    for &(x, y, t, d) in points {
        let cur = (
            (x - bounds[0]) / SCALE,
            (y - bounds[1]) / SCALE,
            (t as f64 / (SCALE as f64 * 2.0)).max(0.5),
            d,
        );
        if let Some(p) = prev {
            subdivide(&mut dense_pts, p, cur, 0);
        }
        dense_pts.push(cur);
        prev = Some(cur);
    }

    let mut rng = XorShift64::new(seed.unwrap_or(0x5eed1234));
    let mut density_map = vec![0.0f32; pw * ph];

    for (x, y, r, d) in dense_pts {
        let adj = (1.0 - (1.0 - d.clamp(0.0, 1.0)).powf(GAMMA)) as f32;
        let ir = (r * 1.5).ceil() as i64;
        let x0 = (x - ir).max(0) as usize;
        let x1 = (x + ir).min(pw as i64 - 1) as usize;
        let y0 = (y - ir).max(0) as usize;
        let y1 = (y + ir).min(ph as i64 - 1) as usize;
        for yy in y0..=y1 {
            for xx in x0..=x1 {
                let rel = ((xx as i64 - x) as f64).hypot((yy as i64 - y) as f64) / r;
                let idx = xx + yy * pw;
                if rel <= FEATHER {
                    if density_map[idx] < adj {
                        density_map[idx] = adj;
                    }
                } else if rel <= rng.next_f64() * (2.0 - FEATHER) {
                    let red = adj * ((2.0 - FEATHER - rel) as f32);
                    if density_map[idx] < red {
                        density_map[idx] = red;
                    }
                }
            }
        }
    }

    let r = ((color >> 16) & 255) as u8;
    let g = ((color >> 8) & 255) as u8;
    let b = (color & 255) as u8;

    let mut rgba = Vec::with_capacity(ph * (1 + pw * 4));
    for y in 0..ph {
        rgba.push(0); // PNG filter type 0 (None)
        let row = y * pw;
        for x in 0..pw {
            let ink = rng.next_f64() < density_map[row + x] as f64;
            if ink {
                rgba.extend_from_slice(&[r, g, b, 255]);
            } else {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }

    let png_bytes = encode_rgba_png(pw as u32, ph as u32, &rgba).ok()?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
    Some(format!(
        "<image x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" xlink:href=\"data:image/png;base64,{}\"/>",
        bounds[0], bounds[1], bw, bh, b64
    ))
}

fn encode_rgba_png(width: u32, height: u32, filtered_rows: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(filtered_rows.len() / 4 + 64);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    write_png_chunk(&mut out, b"IHDR", &ihdr);

    let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
    z.write_all(filtered_rows).map_err(|e| e.to_string())?;
    let idat = z.finish().map_err(|e| e.to_string())?;
    write_png_chunk(&mut out, b"IDAT", &idat);
    write_png_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

fn write_png_chunk(out: &mut Vec<u8>, ctype: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(ctype);
    out.extend_from_slice(data);
    let mut crc = 0xffffffffu32;
    for &b in ctype.iter().chain(data.iter()) {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xedb88320
            } else {
                crc >> 1
            };
        }
    }
    out.extend_from_slice(&(!crc).to_be_bytes());
}

fn color_str(rgb: i64) -> String {
    let c = (rgb as u64) & 0x00ff_ffff;
    match c {
        0x000000 => "#000".to_string(),
        0xffffff => "#fff".to_string(),
        other => format!("#{other:06x}"),
    }
}

fn fmt_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-6 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn format_transform(v: &IonValue) -> Option<String> {
    let IonValue::List(list) = unwrap_annotated(v) else {
        return None;
    };
    let vals: Vec<f64> = list.iter().filter_map(as_f64).collect();
    if vals.len() != 6 {
        return None;
    }
    let translate = if vals[4] == 0.0 && vals[5] == 0.0 {
        String::new()
    } else {
        format!("translate({} {}) ", fmt_num(vals[4]), fmt_num(vals[5]))
    };
    if vals[0] == 1.0 && vals[1] == 0.0 && vals[2] == 0.0 && vals[3] == 1.0 {
        let t = translate.trim().to_string();
        return if t.is_empty() { None } else { Some(t) };
    }
    if vals[1] == 0.0 && vals[2] == 0.0 {
        if vals[0] == vals[3] {
            return Some(format!("{translate}scale({})", fmt_num(vals[0])));
        }
        return Some(format!(
            "{translate}scale({} {})",
            fmt_num(vals[0]),
            fmt_num(vals[3])
        ));
    }
    Some(format!(
        "matrix({} {} {} {} {} {})",
        fmt_num(vals[0]),
        fmt_num(vals[1]),
        fmt_num(vals[2]),
        fmt_num(vals[3]),
        fmt_num(vals[4]),
        fmt_num(vals[5])
    ))
}

use std::collections::HashMap;
use std::io::{Cursor, Read, Write};

use encoding_rs::{Encoding, GB18030, UTF_16BE, UTF_16LE, UTF_8, WINDOWS_1252};
use quick_xml::Reader;
use quick_xml::events::Event;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const MAX_EXPANDED_BYTES: usize = 256 * 1024 * 1024;

pub struct Chapter {
    pub id: String,
    pub title: String,
    pub body_xhtml: String,
}

pub struct Asset {
    pub path: String, // relative to OEBPS/, e.g. "images/img_1.png"
    pub mime: String,
    pub data: Vec<u8>,
}

pub struct EpubInput {
    pub title: String,
    pub author: String,
    pub language: String,
    pub chapters: Vec<Chapter>,
    pub assets: Vec<Asset>,
    pub cover_asset_index: Option<usize>,
    pub extra_css: String,
}

pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() && c != '\n' && c != '\r' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

pub fn detect_language(sample: &str) -> &'static str {
    let cjk = sample
        .chars()
        .take(4096)
        .filter(|&c| {
            ('\u{4E00}'..='\u{9FFF}').contains(&c)
                || ('\u{3400}'..='\u{4DBF}').contains(&c)
                || ('\u{3000}'..='\u{303F}').contains(&c)
        })
        .count();
    if cjk >= 8 { "zh" } else { "en" }
}

pub fn decode_text_smart(bytes: &[u8], hint: Option<&str>) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return UTF_16LE.decode(&bytes[2..]).0.into_owned();
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return UTF_16BE.decode(&bytes[2..]).0.into_owned();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_owned();
    }
    if let Some(label) = hint
        && let Some(enc) = Encoding::for_label(label.trim().as_bytes())
    {
        return enc.decode(bytes).0.into_owned();
    }
    // Try GB18030 (superset of GBK/GB2312) before Windows-1252 when valid multi-byte CJK exists.
    let (gb, _, gb_had_errors) = GB18030.decode(bytes);
    if !gb_had_errors {
        let cjk = gb
            .chars()
            .take(2048)
            .filter(|&c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
            .count();
        if cjk >= 4 {
            return gb.into_owned();
        }
    }
    WINDOWS_1252.decode(bytes).0.into_owned()
}

pub fn build_epub(input: &EpubInput) -> Result<Vec<u8>, String> {
    let mut buf = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(&mut buf);

    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("mimetype", stored)
        .map_err(|e| format!("zip error: {e}"))?;
    zip.write_all(b"application/epub+zip")
        .map_err(|e| format!("zip error: {e}"))?;

    zip.start_file("META-INF/container.xml", deflated)
        .map_err(|e| format!("zip error: {e}"))?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )
    .map_err(|e| format!("zip error: {e}"))?;

    let css = format!(
        "body {{ line-height: 1.5; margin: 0; padding: 0; }}\n\
         h1, h2, h3, h4, h5, h6 {{ line-height: 1.25; margin: 1em 0 0.5em; }}\n\
         p {{ margin: 0.4em 0; }}\n\
         blockquote {{ margin: 0.8em 1.2em; padding-left: 0.8em; border-left: 2px solid #888; }}\n\
         pre {{ white-space: pre-wrap; font-family: monospace; margin: 0.8em 0; }}\n\
         table {{ border-collapse: collapse; width: 100%; margin: 0.8em 0; }}\n\
         td, th {{ border: 1px solid #888; padding: 0.3em 0.5em; vertical-align: top; }}\n\
         img {{ max-width: 100%; height: auto; }}\n{}",
        input.extra_css
    );
    zip.start_file("OEBPS/style.css", deflated)
        .map_err(|e| format!("zip error: {e}"))?;
    zip.write_all(css.as_bytes())
        .map_err(|e| format!("zip error: {e}"))?;

    let mut manifest = String::new();
    manifest.push_str(
        "    <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n",
    );
    manifest.push_str(
        "    <item id=\"ncx\" href=\"toc.ncx\" media-type=\"application/x-dtbncx+xml\"/>\n",
    );
    manifest.push_str("    <item id=\"css\" href=\"style.css\" media-type=\"text/css\"/>\n");

    let mut spine = String::new();
    let mut nav_items = String::new();
    let mut ncx_items = String::new();

    for (idx, ch) in input.chapters.iter().enumerate() {
        let href = format!("{}.xhtml", ch.id);
        let xhtml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE html>\n\
             <html xmlns=\"http://www.w3.org/1999/xhtml\" xml:lang=\"{lang}\">\n\
             <head>\n\
               <meta charset=\"UTF-8\"/>\n\
               <title>{title}</title>\n\
               <link rel=\"stylesheet\" type=\"text/css\" href=\"style.css\"/>\n\
             </head>\n\
             <body>\n\
             {body}\n\
             </body>\n\
             </html>\n",
            lang = xml_escape(&input.language),
            title = xml_escape(&ch.title),
            body = ch.body_xhtml
        );
        zip.start_file(format!("OEBPS/{href}"), deflated)
            .map_err(|e| format!("zip error: {e}"))?;
        zip.write_all(xhtml.as_bytes())
            .map_err(|e| format!("zip error: {e}"))?;

        manifest.push_str(&format!(
            "    <item id=\"{id}\" href=\"{href}\" media-type=\"application/xhtml+xml\"/>\n",
            id = xml_escape(&ch.id),
            href = xml_escape(&href),
        ));
        spine.push_str(&format!(
            "    <itemref idref=\"{id}\"/>\n",
            id = xml_escape(&ch.id),
        ));
        nav_items.push_str(&format!(
            "        <li><a href=\"{href}\">{title}</a></li>\n",
            href = xml_escape(&href),
            title = xml_escape(&ch.title),
        ));
        ncx_items.push_str(&format!(
            "    <navPoint id=\"nav-{n}\" playOrder=\"{n}\"><navLabel><text>{title}</text></navLabel><content src=\"{href}\"/></navPoint>\n",
            n = idx + 1,
            title = xml_escape(&ch.title),
            href = xml_escape(&href),
        ));
    }

    let mut cover_meta = String::new();
    for (idx, asset) in input.assets.iter().enumerate() {
        let id = format!("asset_{idx}");
        let props = if input.cover_asset_index == Some(idx) {
            cover_meta = format!("    <meta name=\"cover\" content=\"{id}\"/>\n");
            " properties=\"cover-image\""
        } else {
            ""
        };
        zip.start_file(format!("OEBPS/{}", asset.path), deflated)
            .map_err(|e| format!("zip error: {e}"))?;
        zip.write_all(&asset.data)
            .map_err(|e| format!("zip error: {e}"))?;
        manifest.push_str(&format!(
            "    <item id=\"{id}\" href=\"{href}\" media-type=\"{mime}\"{props}/>\n",
            href = xml_escape(&asset.path),
            mime = xml_escape(&asset.mime),
        ));
    }

    let nav_xhtml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE html>\n\
         <html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" xml:lang=\"{lang}\">\n\
         <head><meta charset=\"UTF-8\"/><title>Table of Contents</title></head>\n\
         <body>\n\
           <nav epub:type=\"toc\" id=\"toc\">\n\
             <h1>{title}</h1>\n\
             <ol>\n\
         {nav_items}\
             </ol>\n\
           </nav>\n\
         </body>\n\
         </html>\n",
        lang = xml_escape(&input.language),
        title = xml_escape(&input.title),
    );
    zip.start_file("OEBPS/nav.xhtml", deflated)
        .map_err(|e| format!("zip error: {e}"))?;
    zip.write_all(nav_xhtml.as_bytes())
        .map_err(|e| format!("zip error: {e}"))?;

    let uid = format!("urn:uuid:kindle-filestash-{:016x}", fnv1a64(input.title.as_bytes()));
    let toc_ncx = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <ncx xmlns=\"http://www.daisy.org/z3986/2005/ncx/\" version=\"2005-1\">\n\
           <head><meta name=\"dtb:uid\" content=\"{uid}\"/></head>\n\
           <docTitle><text>{title}</text></docTitle>\n\
           <navMap>\n\
         {ncx_items}\
           </navMap>\n\
         </ncx>\n",
        uid = xml_escape(&uid),
        title = xml_escape(&input.title),
    );
    zip.start_file("OEBPS/toc.ncx", deflated)
        .map_err(|e| format!("zip error: {e}"))?;
    zip.write_all(toc_ncx.as_bytes())
        .map_err(|e| format!("zip error: {e}"))?;

    let opf = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\" unique-identifier=\"pub-id\">\n\
           <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n\
             <dc:identifier id=\"pub-id\">{uid}</dc:identifier>\n\
             <dc:title>{title}</dc:title>\n\
             <dc:creator>{author}</dc:creator>\n\
             <dc:language>{lang}</dc:language>\n\
             <meta property=\"dcterms:modified\">2026-01-01T00:00:00Z</meta>\n\
         {cover_meta}\
           </metadata>\n\
           <manifest>\n\
         {manifest}\
           </manifest>\n\
           <spine toc=\"ncx\">\n\
         {spine}\
           </spine>\n\
         </package>\n",
        uid = xml_escape(&uid),
        title = xml_escape(&input.title),
        author = xml_escape(if input.author.is_empty() { "Unknown" } else { &input.author }),
        lang = xml_escape(&input.language),
    );
    zip.start_file("OEBPS/content.opf", deflated)
        .map_err(|e| format!("zip error: {e}"))?;
    zip.write_all(opf.as_bytes())
        .map_err(|e| format!("zip error: {e}"))?;

    zip.finish().map_err(|e| format!("zip finish error: {e}"))?;
    Ok(buf.into_inner())
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

// ============================================================================
// TXT / Markdown -> EPUB
// ============================================================================

fn is_txt_chapter_heading(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() || t.chars().count() > 60 {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("chapter ") || lower.starts_with("part ") || lower.starts_with("prologue") || lower.starts_with("epilogue") {
        return true;
    }
    if t.starts_with('第') {
        let rest = &t['第'.len_utf8()..];
        let mut num_len = 0usize;
        for ch in rest.chars() {
            if ch.is_ascii_digit() || "零一二三四五六七八九十百千万两〇".contains(ch) {
                num_len += ch.len_utf8();
            } else {
                return num_len > 0 && "章节回卷部篇集幕".contains(ch);
            }
        }
    }
    false
}

pub fn txt_to_epub(bytes: &[u8], fallback_title: &str) -> Result<Vec<u8>, String> {
    let text = decode_text_smart(bytes, None).replace("\r\n", "\n").replace('\r', "\n");
    let lang = detect_language(&text).to_string();

    let mut chapters: Vec<Chapter> = Vec::new();
    let mut cur_title = fallback_title.to_string();
    let mut cur_body = String::new();

    let flush = |chapters: &mut Vec<Chapter>, title: &str, body: &mut String| {
        if body.trim().is_empty() {
            return;
        }
        let idx = chapters.len() + 1;
        chapters.push(Chapter {
            id: format!("ch_{idx:04}"),
            title: title.to_string(),
            body_xhtml: std::mem::take(body),
        });
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_txt_chapter_heading(trimmed) {
            flush(&mut chapters, &cur_title, &mut cur_body);
            cur_title = trimmed.to_string();
            cur_body.push_str(&format!("<h1>{}</h1>\n", xml_escape(trimmed)));
        } else {
            cur_body.push_str(&format!("<p>{}</p>\n", xml_escape(trimmed)));
        }
    }
    flush(&mut chapters, &cur_title, &mut cur_body);

    if chapters.is_empty() {
        chapters.push(Chapter {
            id: "ch_0001".to_string(),
            title: fallback_title.to_string(),
            body_xhtml: "<p></p>".to_string(),
        });
    }

    build_epub(&EpubInput {
        title: fallback_title.to_string(),
        author: String::new(),
        language: lang,
        chapters,
        assets: Vec::new(),
        cover_asset_index: None,
        extra_css: String::new(),
    })
}

fn render_md_inline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '`' {
            if let Some(end) = chars[i + 1..].iter().position(|&c| c == '`') {
                let code: String = chars[i + 1..i + 1 + end].iter().collect();
                out.push_str("<code>");
                out.push_str(&xml_escape(&code));
                out.push_str("</code>");
                i += end + 2;
                continue;
            }
        }
        if i + 1 < chars.len() && ((chars[i] == '*' && chars[i + 1] == '*') || (chars[i] == '_' && chars[i + 1] == '_')) {
            let delim = chars[i];
            let mut j = i + 2;
            while j + 1 < chars.len() && !(chars[j] == delim && chars[j + 1] == delim) {
                j += 1;
            }
            if j + 1 < chars.len() && j > i + 2 {
                let inner: String = chars[i + 2..j].iter().collect();
                out.push_str("<strong>");
                out.push_str(&render_md_inline(&inner));
                out.push_str("</strong>");
                i = j + 2;
                continue;
            }
        }
        if chars[i] == '*' || chars[i] == '_' {
            let delim = chars[i];
            let mut j = i + 1;
            while j < chars.len() && chars[j] != delim {
                j += 1;
            }
            if j < chars.len() && j > i + 1 {
                let inner: String = chars[i + 1..j].iter().collect();
                out.push_str("<em>");
                out.push_str(&render_md_inline(&inner));
                out.push_str("</em>");
                i = j + 1;
                continue;
            }
        }
        match chars[i] {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
        i += 1;
    }
    out
}

pub fn md_to_epub(bytes: &[u8], fallback_title: &str) -> Result<Vec<u8>, String> {
    let text = decode_text_smart(bytes, None).replace("\r\n", "\n").replace('\r', "\n");
    let lang = detect_language(&text).to_string();

    let mut chapters: Vec<Chapter> = Vec::new();
    let mut cur_title = fallback_title.to_string();
    let mut cur_body = String::new();
    let mut in_code = false;
    let mut code_buf = String::new();
    let mut in_list = false;
    let mut para_buf = String::new();

    let flush_para = |body: &mut String, para: &mut String| {
        if !para.trim().is_empty() {
            body.push_str(&format!("<p>{}</p>\n", render_md_inline(para.trim())));
            para.clear();
        }
    };
    let close_list = |body: &mut String, in_list: &mut bool| {
        if *in_list {
            body.push_str("</ul>\n");
            *in_list = false;
        }
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            flush_para(&mut cur_body, &mut para_buf);
            close_list(&mut cur_body, &mut in_list);
            if in_code {
                cur_body.push_str(&format!("<pre><code>{}</code></pre>\n", xml_escape(&code_buf)));
                code_buf.clear();
                in_code = false;
            } else {
                in_code = true;
            }
            continue;
        }
        if in_code {
            code_buf.push_str(line);
            code_buf.push('\n');
            continue;
        }
        if trimmed.is_empty() {
            flush_para(&mut cur_body, &mut para_buf);
            close_list(&mut cur_body, &mut in_list);
            continue;
        }
        if let Some(level) = trimmed.bytes().take_while(|&b| b == b'#').count().checked_sub(0)
            && (1..=6).contains(&level)
            && trimmed.as_bytes().get(level) == Some(&b' ')
        {
            flush_para(&mut cur_body, &mut para_buf);
            close_list(&mut cur_body, &mut in_list);
            let heading = trimmed[level + 1..].trim();
            if level == 1 && !cur_body.trim().is_empty() {
                let idx = chapters.len() + 1;
                chapters.push(Chapter {
                    id: format!("ch_{idx:04}"),
                    title: cur_title.clone(),
                    body_xhtml: std::mem::take(&mut cur_body),
                });
                cur_title = heading.to_string();
            } else if level == 1 && chapters.is_empty() && cur_body.trim().is_empty() {
                cur_title = heading.to_string();
            }
            cur_body.push_str(&format!("<h{level}>{}</h{level}>\n", render_md_inline(heading)));
            continue;
        }
        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            flush_para(&mut cur_body, &mut para_buf);
            close_list(&mut cur_body, &mut in_list);
            cur_body.push_str("<hr/>\n");
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("> ") {
            flush_para(&mut cur_body, &mut para_buf);
            close_list(&mut cur_body, &mut in_list);
            cur_body.push_str(&format!("<blockquote><p>{}</p></blockquote>\n", render_md_inline(rest)));
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            flush_para(&mut cur_body, &mut para_buf);
            if !in_list {
                cur_body.push_str("<ul>\n");
                in_list = true;
            }
            cur_body.push_str(&format!("<li>{}</li>\n", render_md_inline(rest)));
            continue;
        }
        close_list(&mut cur_body, &mut in_list);
        if !para_buf.is_empty() {
            para_buf.push(' ');
        }
        para_buf.push_str(trimmed);
    }
    flush_para(&mut cur_body, &mut para_buf);
    close_list(&mut cur_body, &mut in_list);
    if in_code && !code_buf.is_empty() {
        cur_body.push_str(&format!("<pre><code>{}</code></pre>\n", xml_escape(&code_buf)));
    }
    if !cur_body.trim().is_empty() || chapters.is_empty() {
        let idx = chapters.len() + 1;
        chapters.push(Chapter {
            id: format!("ch_{idx:04}"),
            title: cur_title,
            body_xhtml: if cur_body.trim().is_empty() { "<p></p>".into() } else { cur_body },
        });
    }

    let doc_title = chapters.first().map(|c| c.title.clone()).unwrap_or_else(|| fallback_title.to_string());
    build_epub(&EpubInput {
        title: doc_title,
        author: String::new(),
        language: lang,
        chapters,
        assets: Vec::new(),
        cover_asset_index: None,
        extra_css: String::new(),
    })
}

// ============================================================================
// HTML -> EPUB (sanitizes arbitrary HTML into clean XHTML via tokenizing)
// ============================================================================

fn extract_html_charset(bytes: &[u8]) -> Option<String> {
    let head_len = bytes.len().min(2048);
    let head = String::from_utf8_lossy(&bytes[..head_len]).to_ascii_lowercase();
    let idx = head.find("charset=")?;
    let rest = head[idx + 8..].trim_start_matches(['"', '\'', ' ']);
    let end = rest.find(|c: char| matches!(c, '"' | '\'' | ';' | '>' | ' ' | '\r' | '\n')).unwrap_or(rest.len());
    let enc = &rest[..end];
    if enc.is_empty() { None } else { Some(enc.to_string()) }
}

fn find_tag_range_ci(s: &str, open: &str, close: &str) -> Option<(usize, usize)> {
    let lower = s.to_ascii_lowercase();
    let start = lower.find(open)?;
    let content_start = lower[start..].find('>')? + start + 1;
    let content_end = lower[content_start..].find(close)? + content_start;
    Some((content_start, content_end))
}

/// Convert loose HTML fragment into well-formed XHTML suitable for EPUB3 / boko.
fn html_fragment_to_xhtml(html: &str) -> String {
    // Strip <script> and <style> blocks
    let mut cleaned = html.to_string();
    for tag in ["script", "style", "noscript"] {
        loop {
            let lower = cleaned.to_ascii_lowercase();
            let open = format!("<{tag}");
            let close = format!("</{tag}>");
            if let Some(s) = lower.find(&open) {
                if let Some(e) = lower[s..].find(&close) {
                    cleaned.replace_range(s..s + e + close.len(), "");
                    continue;
                }
            }
            break;
        }
    }

    // Parse with quick-xml in lenient mode, balancing open/close tags and self-closing void tags.
    let void_tags = ["br", "hr", "img", "meta", "link", "input", "col", "wbr", "area", "base", "embed", "param", "source", "track"];
    let mut reader = Reader::from_str(&cleaned);
    reader.config_mut().check_end_names = false;
    reader.config_mut().check_comments = false;

    let mut out = String::with_capacity(cleaned.len());
    let mut stack: Vec<String> = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let raw_name = e.name().as_ref().to_ascii_lowercase();
                if matches!(raw_name.as_str(), "html" | "head" | "body" | "title" | "meta" | "link") {
                    continue;
                }
                let is_void = void_tags.contains(&raw_name.as_str());
                out.push('<');
                out.push_str(&raw_name);
                for attr in e.attributes().flatten() {
                    let k = attr.key.as_ref().to_ascii_lowercase();
                    if matches!(k.as_str(), "id" | "class" | "href" | "src" | "alt" | "colspan" | "rowspan" | "dir" | "style") {
                        out.push(' ');
                        out.push_str(&k);
                        out.push_str("=\"");
                        out.push_str(&xml_escape(&attr.value));
                        out.push('"');
                    }
                }
                if is_void {
                    out.push_str("/>");
                } else {
                    out.push('>');
                    stack.push(raw_name);
                }
            }
            Ok(Event::Empty(e)) => {
                let raw_name = e.name().as_ref().to_ascii_lowercase();
                if matches!(raw_name.as_str(), "meta" | "link" | "base") {
                    continue;
                }
                out.push('<');
                out.push_str(&raw_name);
                for attr in e.attributes().flatten() {
                    let k = attr.key.as_ref().to_ascii_lowercase();
                    if matches!(k.as_str(), "id" | "class" | "href" | "src" | "alt" | "colspan" | "rowspan" | "dir" | "style") {
                        out.push(' ');
                        out.push_str(&k);
                        out.push_str("=\"");
                        out.push_str(&xml_escape(&attr.value));
                        out.push('"');
                    }
                }
                out.push_str("/>");
            }
            Ok(Event::End(e)) => {
                let raw_name = e.name().as_ref().to_ascii_lowercase();
                if let Some(pos) = stack.iter().rposition(|t| t == &raw_name) {
                    while stack.len() > pos {
                        let t = stack.pop().unwrap();
                        out.push_str("</");
                        out.push_str(&t);
                        out.push('>');
                    }
                }
            }
            Ok(Event::Text(e)) => {
                let unescaped = decode_common_entities(e.as_ref());
                out.push_str(&xml_escape(&unescaped));
            }
            Ok(Event::GeneralRef(e)) => {
                let resolved = resolve_entity(e.as_ref());
                out.push_str(&xml_escape(&resolved));
            }
            Ok(Event::CData(e)) => {
                out.push_str(&xml_escape(e.as_ref()));
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
    }
    while let Some(t) = stack.pop() {
        out.push_str("</");
        out.push_str(&t);
        out.push('>');
    }
    if out.trim().is_empty() {
        "<p></p>".to_string()
    } else {
        out
    }
}

fn resolve_entity(name: &str) -> String {
    if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
        if let Ok(cp) = u32::from_str_radix(hex, 16)
            && let Some(c) = char::from_u32(cp)
        {
            return c.to_string();
        }
    } else if let Some(dec) = name.strip_prefix('#') {
        if let Ok(cp) = dec.parse::<u32>()
            && let Some(c) = char::from_u32(cp)
        {
            return c.to_string();
        }
    }
    match name {
        "amp" => "&".into(),
        "lt" => "<".into(),
        "gt" => ">".into(),
        "quot" => "\"".into(),
        "apos" => "'".into(),
        "nbsp" => "\u{00A0}".into(),
        "mdash" => "\u{2014}".into(),
        "ndash" => "\u{2013}".into(),
        "hellip" => "\u{2026}".into(),
        "lsquo" => "\u{2018}".into(),
        "rsquo" => "\u{2019}".into(),
        "ldquo" => "\u{201C}".into(),
        "rdquo" => "\u{201D}".into(),
        "copy" => "\u{00A9}".into(),
        _ => format!("&{name};"),
    }
}

fn decode_common_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        if let Some(semi) = rest.find(';')
            && semi <= 12
            && !rest[..semi].contains([' ', '<', '&'])
        {
            out.push_str(&resolve_entity(&rest[..semi]));
            rest = &rest[semi + 1..];
        } else {
            out.push('&');
        }
    }
    out.push_str(rest);
    out
}

pub fn html_to_epub(bytes: &[u8], fallback_title: &str) -> Result<Vec<u8>, String> {
    let charset = extract_html_charset(bytes);
    let html = decode_text_smart(bytes, charset.as_deref());
    let title = find_tag_range_ci(&html, "<title", "</title>")
        .map(|(a, b)| decode_common_entities(html[a..b].trim()))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| fallback_title.to_string());
    let body_raw = find_tag_range_ci(&html, "<body", "</body>")
        .map(|(a, b)| &html[a..b])
        .unwrap_or(&html);
    let body_xhtml = html_fragment_to_xhtml(body_raw);
    let lang = detect_language(&body_xhtml).to_string();

    build_epub(&EpubInput {
        title: title.clone(),
        author: String::new(),
        language: lang,
        chapters: vec![Chapter {
            id: "ch_0001".to_string(),
            title,
            body_xhtml,
        }],
        assets: Vec::new(),
        cover_asset_index: None,
        extra_css: String::new(),
    })
}

// ============================================================================
// DOCX -> EPUB (pure Rust ZIP + OpenXML)
// ============================================================================

fn read_zip_entry_bounded(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<Vec<u8>> {
    let entry = archive.by_name(name).ok()?;
    let mut out = Vec::new();
    entry
        .take(MAX_EXPANDED_BYTES as u64 + 1)
        .read_to_end(&mut out)
        .ok()?;
    if out.len() > MAX_EXPANDED_BYTES {
        return None;
    }
    Some(out)
}

fn local_name(raw: &str) -> &str {
    match raw.rfind(':') {
        Some(pos) => &raw[pos + 1..],
        None => raw,
    }
}

fn parse_docx_rels(xml: &[u8]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let text = String::from_utf8_lossy(xml);
    let mut reader = Reader::from_str(&text);
    loop {
        match reader.read_event() {
            Ok(Event::Empty(e)) | Ok(Event::Start(e)) => {
                if local_name(e.name().as_ref()) == "Relationship" {
                    let mut id = None;
                    let mut target = None;
                    for a in e.attributes().flatten() {
                        match a.key.as_ref() {
                            "Id" => id = Some(a.value.into_owned()),
                            "Target" => target = Some(a.value.into_owned()),
                            _ => {}
                        }
                    }
                    if let (Some(k), Some(v)) = (id, target) {
                        map.insert(k, v);
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    map
}

fn parse_docx_core_meta(xml: &[u8]) -> (Option<String>, Option<String>) {
    let mut title = None;
    let mut author = None;
    let mut cur: Option<&str> = None;
    let text = String::from_utf8_lossy(xml);
    let mut reader = Reader::from_str(&text);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match local_name(e.name().as_ref()) {
                "title" => cur = Some("title"),
                "creator" => cur = Some("creator"),
                _ => cur = None,
            },
            Ok(Event::Text(e)) => {
                let s = decode_common_entities(e.as_ref()).trim().to_string();
                if !s.is_empty() {
                    match cur {
                        Some("title") => title = Some(s),
                        Some("creator") => author = Some(s),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(_)) => cur = None,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    (title, author)
}

fn heading_level_from_style(val: &str) -> Option<u8> {
    let lower = val.trim().to_ascii_lowercase();
    if lower == "title" {
        return Some(1);
    }
    if lower == "subtitle" {
        return Some(2);
    }
    for prefix in ["heading", "heading ", "标题", "标题 "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            if let Ok(n) = rest.trim().parse::<u8>()
                && (1..=6).contains(&n)
            {
                return Some(n);
            }
        }
    }
    if let Ok(n) = lower.parse::<u8>()
        && (1..=6).contains(&n)
    {
        return Some(n);
    }
    None
}

fn image_mime_and_ext(path: &str) -> Option<(&'static str, &'static str)> {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".png") {
        Some(("image/png", "png"))
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        Some(("image/jpeg", "jpg"))
    } else if lower.ends_with(".gif") {
        Some(("image/gif", "gif"))
    } else {
        None
    }
}

pub fn docx_to_epub(bytes: &[u8], fallback_title: &str) -> Result<Vec<u8>, String> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("Invalid DOCX archive: {e}"))?;

    let doc_xml = read_zip_entry_bounded(&mut archive, "word/document.xml")
        .ok_or_else(|| "DOCX is missing word/document.xml".to_string())?;
    let rels = read_zip_entry_bounded(&mut archive, "word/_rels/document.xml.rels")
        .map(|b| parse_docx_rels(&b))
        .unwrap_or_default();
    let (meta_title, meta_author) = read_zip_entry_bounded(&mut archive, "docProps/core.xml")
        .map(|b| parse_docx_core_meta(&b))
        .unwrap_or((None, None));

    let mut assets: Vec<Asset> = Vec::new();
    let mut rel_to_href: HashMap<String, String> = HashMap::new();

    for (rid, target) in &rels {
        if target.starts_with("http://") || target.starts_with("https://") {
            continue;
        }
        let zip_path = if target.starts_with('/') {
            target.trim_start_matches('/').to_string()
        } else {
            format!("word/{}", target.trim_start_matches("./"))
        };
        if let Some((mime, ext)) = image_mime_and_ext(&zip_path)
            && let Some(data) = read_zip_entry_bounded(&mut archive, &zip_path)
        {
            let href = format!("images/img_{}.{ext}", assets.len() + 1);
            assets.push(Asset {
                path: href.clone(),
                mime: mime.to_string(),
                data,
            });
            rel_to_href.insert(rid.clone(), href);
        }
    }

    let doc_text = String::from_utf8_lossy(&doc_xml);
    let mut reader = Reader::from_str(&doc_text);

    let mut body = String::new();
    let mut in_p = false;
    let mut in_r = false;
    let mut in_t = false;
    let mut in_tbl = false;
    let mut in_tc = false;
    let mut p_heading: Option<u8> = None;
    let mut p_is_list = false;
    let mut p_html = String::new();
    let mut p_plain = String::new();
    let mut r_bold = false;
    let mut r_italic = false;
    let mut r_strike = false;
    let mut r_text = String::new();
    let mut first_heading: Option<String> = None;

    let flush_run = |p_html: &mut String, p_plain: &mut String, r_text: &mut String, b: bool, i: bool, s: bool| {
        if r_text.is_empty() {
            return;
        }
        p_plain.push_str(r_text);
        let escaped = xml_escape(r_text);
        if b { p_html.push_str("<strong>"); }
        if i { p_html.push_str("<em>"); }
        if s { p_html.push_str("<del>"); }
        p_html.push_str(&escaped);
        if s { p_html.push_str("</del>"); }
        if i { p_html.push_str("</em>"); }
        if b { p_html.push_str("</strong>"); }
        r_text.clear();
    };

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match local_name(e.name().as_ref()) {
                "tbl" => {
                    in_tbl = true;
                    body.push_str("<table>\n");
                }
                "tr" if in_tbl => body.push_str("<tr>\n"),
                "tc" if in_tbl => {
                    in_tc = true;
                    body.push_str("<td>");
                }
                "p" => {
                    in_p = true;
                    p_heading = None;
                    p_is_list = false;
                    p_html.clear();
                    p_plain.clear();
                }
                "pStyle" if in_p => {
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == "val" {
                            p_heading = heading_level_from_style(&a.value);
                        }
                    }
                }
                "numPr" if in_p => {
                    p_is_list = true;
                }
                "r" if in_p => {
                    in_r = true;
                    r_bold = false;
                    r_italic = false;
                    r_strike = false;
                    r_text.clear();
                }
                "b" if in_r => {
                    r_bold = !e.attributes().flatten().any(|a| {
                        local_name(a.key.as_ref()) == "val"
                            && matches!(&*a.value, "0" | "false")
                    });
                }
                "i" if in_r => {
                    r_italic = !e.attributes().flatten().any(|a| {
                        local_name(a.key.as_ref()) == "val"
                            && matches!(&*a.value, "0" | "false")
                    });
                }
                "strike" if in_r => {
                    r_strike = !e.attributes().flatten().any(|a| {
                        local_name(a.key.as_ref()) == "val"
                            && matches!(&*a.value, "0" | "false")
                    });
                }
                "t" if in_r => {
                    in_t = true;
                }
                "blip" if in_p => {
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == "embed" {
                            if let Some(href) = rel_to_href.get(&*a.value) {
                                flush_run(&mut p_html, &mut p_plain, &mut r_text, r_bold, r_italic, r_strike);
                                p_html.push_str(&format!("<img src=\"{}\" alt=\"\"/>", xml_escape(href)));
                            }
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(e)) => match local_name(e.name().as_ref()) {
                "pStyle" if in_p => {
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == "val" {
                            p_heading = heading_level_from_style(&a.value);
                        }
                    }
                }
                "outlineLvl" if in_p && p_heading.is_none() => {
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == "val"
                            && let Ok(n) = a.value.trim().parse::<u8>()
                            && n < 6
                        {
                            p_heading = Some(n + 1);
                        }
                    }
                }
                "b" if in_r => {
                    r_bold = !e.attributes().flatten().any(|a| {
                        local_name(a.key.as_ref()) == "val"
                            && matches!(&*a.value, "0" | "false")
                    });
                }
                "i" if in_r => {
                    r_italic = !e.attributes().flatten().any(|a| {
                        local_name(a.key.as_ref()) == "val"
                            && matches!(&*a.value, "0" | "false")
                    });
                }
                "strike" if in_r => {
                    r_strike = !e.attributes().flatten().any(|a| {
                        local_name(a.key.as_ref()) == "val"
                            && matches!(&*a.value, "0" | "false")
                    });
                }
                "br" if in_r => {
                    flush_run(&mut p_html, &mut p_plain, &mut r_text, r_bold, r_italic, r_strike);
                    p_html.push_str("<br/>");
                }
                "tab" if in_r => {
                    r_text.push_str("  ");
                }
                "blip" if in_p => {
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == "embed" {
                            if let Some(href) = rel_to_href.get(&*a.value) {
                                flush_run(&mut p_html, &mut p_plain, &mut r_text, r_bold, r_italic, r_strike);
                                p_html.push_str(&format!("<img src=\"{}\" alt=\"\"/>", xml_escape(href)));
                            }
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Text(e)) if in_t => {
                r_text.push_str(&decode_common_entities(e.as_ref()));
            }
            Ok(Event::GeneralRef(e)) if in_t => {
                r_text.push_str(&resolve_entity(e.as_ref()));
            }
            Ok(Event::End(e)) => match local_name(e.name().as_ref()) {
                "t" => in_t = false,
                "r" if in_r => {
                    flush_run(&mut p_html, &mut p_plain, &mut r_text, r_bold, r_italic, r_strike);
                    in_r = false;
                }
                "p" if in_p => {
                    if !p_html.trim().is_empty() {
                        if let Some(lvl) = p_heading {
                            if first_heading.is_none() && !p_plain.trim().is_empty() {
                                first_heading = Some(p_plain.trim().to_string());
                            }
                            body.push_str(&format!("<h{lvl}>{p_html}</h{lvl}>\n"));
                        } else if p_is_list && !in_tc {
                            body.push_str(&format!("<p>• {p_html}</p>\n"));
                        } else {
                            body.push_str(&format!("<p>{p_html}</p>\n"));
                        }
                    }
                    in_p = false;
                }
                "tc" if in_tc => {
                    body.push_str("</td>");
                    in_tc = false;
                }
                "tr" if in_tbl => body.push_str("</tr>\n"),
                "tbl" if in_tbl => {
                    body.push_str("</table>\n");
                    in_tbl = false;
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("Invalid DOCX XML: {e}")),
            _ => {}
        }
    }

    if body.trim().is_empty() {
        body.push_str("<p></p>\n");
    }

    let title = meta_title
        .or(first_heading)
        .unwrap_or_else(|| fallback_title.to_string());
    let author = meta_author.unwrap_or_default();
    let lang = detect_language(&body).to_string();

    build_epub(&EpubInput {
        title: title.clone(),
        author,
        language: lang,
        chapters: vec![Chapter {
            id: "ch_0001".to_string(),
            title,
            body_xhtml: body,
        }],
        assets,
        cover_asset_index: None,
        extra_css: String::new(),
    })
}

// ============================================================================
// RTF -> EPUB (supports Unicode \uN, \ansicpg936 GBK/CP1252 hex escapes)
// ============================================================================

pub fn rtf_to_epub(bytes: &[u8], fallback_title: &str) -> Result<Vec<u8>, String> {
    #[derive(Clone)]
    struct State {
        uc: usize,
        skip_group: bool,
        bold: bool,
        italic: bool,
    }

    let mut stack = vec![State {
        uc: 1,
        skip_group: false,
        bold: false,
        italic: false,
    }];
    let mut enc: &'static Encoding = WINDOWS_1252;
    let mut hex_buf: Vec<u8> = Vec::new();
    let mut para = String::new();
    let mut body = String::new();
    let mut i = 0usize;

    let flush_hex = |hex_buf: &mut Vec<u8>, para: &mut String, enc: &'static Encoding| {
        if !hex_buf.is_empty() {
            let (decoded, _, _) = enc.decode(hex_buf);
            para.push_str(&decoded);
            hex_buf.clear();
        }
    };
    let flush_para = |body: &mut String, para: &mut String| {
        let trimmed = para.trim();
        if !trimmed.is_empty() {
            body.push_str(&format!("<p>{}</p>\n", xml_escape(trimmed)));
        }
        para.clear();
    };

    let skip_dests = [
        "fonttbl", "colortbl", "stylesheet", "info", "pict", "object", "header", "footer",
        "headerl", "headerr", "headerf", "footerl", "footerr", "footerf", "listtable",
        "listoverridetable", "revtbl", "rsidtbl", "generator", "datastore", "themedata",
        "colorschememapping", "latentstyles", "mmathPr", "fldinst",
    ];

    while i < bytes.len() {
        let cur_skip = stack.last().map(|s| s.skip_group).unwrap_or(false);
        match bytes[i] {
            b'{' => {
                flush_hex(&mut hex_buf, &mut para, enc);
                let next = stack.last().cloned().unwrap_or(State {
                    uc: 1,
                    skip_group: false,
                    bold: false,
                    italic: false,
                });
                stack.push(next);
                i += 1;
            }
            b'}' => {
                flush_hex(&mut hex_buf, &mut para, enc);
                if stack.len() > 1 {
                    stack.pop();
                }
                i += 1;
            }
            b'\\' => {
                i += 1;
                if i >= bytes.len() {
                    break;
                }
                match bytes[i] {
                    b'\\' | b'{' | b'}' => {
                        flush_hex(&mut hex_buf, &mut para, enc);
                        if !cur_skip {
                            para.push(bytes[i] as char);
                        }
                        i += 1;
                    }
                    b'*' => {
                        flush_hex(&mut hex_buf, &mut para, enc);
                        if let Some(st) = stack.last_mut() {
                            st.skip_group = true;
                        }
                        i += 1;
                    }
                    b'\'' => {
                        if i + 2 < bytes.len() {
                            let h1 = (bytes[i + 1] as char).to_digit(16);
                            let h2 = (bytes[i + 2] as char).to_digit(16);
                            if let (Some(a), Some(b)) = (h1, h2) {
                                if !cur_skip {
                                    hex_buf.push(((a << 4) | b) as u8);
                                }
                                i += 3;
                                continue;
                            }
                        }
                        i += 1;
                    }
                    b'~' => {
                        flush_hex(&mut hex_buf, &mut para, enc);
                        if !cur_skip {
                            para.push('\u{00A0}');
                        }
                        i += 1;
                    }
                    b'\r' | b'\n' => {
                        flush_hex(&mut hex_buf, &mut para, enc);
                        if !cur_skip {
                            flush_para(&mut body, &mut para);
                        }
                        i += 1;
                    }
                    c if c.is_ascii_alphabetic() => {
                        let start = i;
                        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                            i += 1;
                        }
                        let word = std::str::from_utf8(&bytes[start..i]).unwrap_or("");
                        let num_start = i;
                        if i < bytes.len() && bytes[i] == b'-' {
                            i += 1;
                        }
                        while i < bytes.len() && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                        let param: Option<i32> = if i > num_start {
                            std::str::from_utf8(&bytes[num_start..i]).ok().and_then(|s| s.parse().ok())
                        } else {
                            None
                        };
                        if i < bytes.len() && bytes[i] == b' ' {
                            i += 1;
                        }

                        if skip_dests.contains(&word) {
                            flush_hex(&mut hex_buf, &mut para, enc);
                            if let Some(st) = stack.last_mut() {
                                st.skip_group = true;
                            }
                            continue;
                        }

                        if word == "ansicpg" {
                            if let Some(cp) = param {
                                enc = match cp {
                                    936 | 54936 => GB18030,
                                    65001 => UTF_8,
                                    932 => encoding_rs::SHIFT_JIS,
                                    950 => encoding_rs::BIG5,
                                    949 => encoding_rs::EUC_KR,
                                    _ => WINDOWS_1252,
                                };
                            }
                            continue;
                        }
                        if word == "uc" {
                            if let (Some(st), Some(n)) = (stack.last_mut(), param) {
                                st.uc = n.max(0) as usize;
                            }
                            continue;
                        }
                        if cur_skip {
                            continue;
                        }
                        match word {
                            "u" => {
                                flush_hex(&mut hex_buf, &mut para, enc);
                                if let Some(n) = param {
                                    let code = if n < 0 { (n + 65536) as u32 } else { n as u32 };
                                    if let Some(ch) = char::from_u32(code) {
                                        para.push(ch);
                                    }
                                    // Skip uc replacement characters
                                    let mut skip = stack.last().map(|s| s.uc).unwrap_or(1);
                                    while skip > 0 && i < bytes.len() {
                                        if bytes[i] == b'\\' && i + 3 <= bytes.len() && bytes[i + 1] == b'\'' {
                                            i += 4;
                                        } else if bytes[i] == b'{' || bytes[i] == b'}' {
                                            break;
                                        } else {
                                            i += 1;
                                        }
                                        skip -= 1;
                                    }
                                }
                            }
                            "par" | "line" => {
                                flush_hex(&mut hex_buf, &mut para, enc);
                                flush_para(&mut body, &mut para);
                            }
                            "tab" => {
                                flush_hex(&mut hex_buf, &mut para, enc);
                                para.push_str("  ");
                            }
                            "b" => {
                                if let Some(st) = stack.last_mut() {
                                    st.bold = param != Some(0);
                                }
                            }
                            "i" => {
                                if let Some(st) = stack.last_mut() {
                                    st.italic = param != Some(0);
                                }
                            }
                            _ => {
                                flush_hex(&mut hex_buf, &mut para, enc);
                            }
                        }
                    }
                    _ => {
                        i += 1;
                    }
                }
            }
            b'\r' | b'\n' => {
                i += 1;
            }
            b => {
                flush_hex(&mut hex_buf, &mut para, enc);
                if !cur_skip {
                    para.push(b as char);
                }
                i += 1;
            }
        }
    }
    flush_hex(&mut hex_buf, &mut para, enc);
    flush_para(&mut body, &mut para);

    if body.trim().is_empty() {
        body.push_str("<p></p>\n");
    }
    let lang = detect_language(&body).to_string();

    build_epub(&EpubInput {
        title: fallback_title.to_string(),
        author: String::new(),
        language: lang,
        chapters: vec![Chapter {
            id: "ch_0001".to_string(),
            title: fallback_title.to_string(),
            body_xhtml: body,
        }],
        assets: Vec::new(),
        cover_asset_index: None,
        extra_css: String::new(),
    })
}

// ============================================================================
// Single Image (PNG/JPEG/GIF/BMP) -> EPUB
// ============================================================================

pub fn image_to_epub(bytes: &[u8], ext: &str, fallback_title: &str) -> Result<Vec<u8>, String> {
    let (mime, norm_ext) = match ext {
        "png" => ("image/png", "png"),
        "jpg" | "jpeg" => ("image/jpeg", "jpg"),
        "gif" => ("image/gif", "gif"),
        _ => return Err(format!("Unsupported image format for KFX conversion: .{ext}")),
    };
    let asset_path = format!("images/page.{norm_ext}");
    let body = format!(
        "<p style=\"text-align:center\"><img src=\"{}\" alt=\"{}\"/></p>",
        xml_escape(&asset_path),
        xml_escape(fallback_title),
    );
    build_epub(&EpubInput {
        title: fallback_title.to_string(),
        author: String::new(),
        language: detect_language(fallback_title).to_string(),
        chapters: vec![Chapter {
            id: "ch_0001".to_string(),
            title: fallback_title.to_string(),
            body_xhtml: body,
        }],
        assets: vec![Asset {
            path: asset_path,
            mime: mime.to_string(),
            data: bytes.to_vec(),
        }],
        cover_asset_index: Some(0),
        extra_css: String::new(),
    })
}

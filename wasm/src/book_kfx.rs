use std::io::Cursor;

use boko::{Book, Format};

use crate::doc2epub::{docx_to_epub, html_to_epub, image_to_epub, md_to_epub, rtf_to_epub, txt_to_epub};

fn split_stem_ext(filename: &str) -> (String, String) {
    let base = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    match base.rfind('.') {
        Some(dot) if dot > 0 => (
            base[..dot].to_string(),
            base[dot + 1..].to_ascii_lowercase(),
        ),
        _ => (base.to_string(), String::new()),
    }
}

/// Convert a supported ebook/document format into an EBOK-tagged Kindle KFX container.
pub fn convert_document_to_kfx(bytes: &[u8], filename: &str) -> Result<Vec<u8>, String> {
    if bytes.is_empty() {
        return Err("Input file is empty".to_string());
    }

    let (stem, ext) = split_stem_ext(filename);
    let fallback_title = if stem.is_empty() { "Untitled" } else { &stem };

    // Detect legacy binary Word .doc (OLE2 compound file) and give a clear message.
    if ext == "doc" || (bytes.len() >= 8 && bytes[..8] == [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        return Err("Legacy binary .doc format is not supported; please save as .docx and upload again".to_string());
    }

    let epub_bytes: Vec<u8> = match ext.as_str() {
        "epub" => bytes.to_vec(),
        "docx" => docx_to_epub(bytes, fallback_title)?,
        "html" | "htm" => html_to_epub(bytes, fallback_title)?,
        "txt" => txt_to_epub(bytes, fallback_title)?,
        "md" | "markdown" => md_to_epub(bytes, fallback_title)?,
        "rtf" => rtf_to_epub(bytes, fallback_title)?,
        "png" | "jpg" | "jpeg" | "gif" => image_to_epub(bytes, &ext, fallback_title)?,
        other => return Err(format!("Unsupported format for KFX conversion: .{other}")),
    };

    let book = Book::from_bytes(&epub_bytes, Format::Epub)
        .map_err(|e| format!("Failed to parse EPUB: {e}"))?;

    let mut out = Cursor::new(Vec::new());
    book.export(Format::Kfx, &mut out)
        .map_err(|e| format!("Failed to encode KFX: {e}"))?;

    let kfx = out.into_inner();
    if kfx.is_empty() {
        return Err("KFX encoder produced empty output".to_string());
    }
    Ok(kfx)
}

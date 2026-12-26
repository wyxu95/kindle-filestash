pub mod book_kfx;
pub mod doc2epub;
pub mod nbk;
pub mod sqlite_ro;

use std::alloc::{Layout, alloc as std_alloc, dealloc as std_dealloc};
use std::cell::RefCell;

thread_local! {
    static LAST_RESULT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static LAST_ERROR: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn set_ok(bytes: Vec<u8>) -> i32 {
    LAST_ERROR.with(|e| e.borrow_mut().clear());
    LAST_RESULT.with(|r| *r.borrow_mut() = bytes);
    0
}

fn set_err(msg: String) -> i32 {
    LAST_RESULT.with(|r| r.borrow_mut().clear());
    LAST_ERROR.with(|e| *e.borrow_mut() = msg.into_bytes());
    1
}

/// Allocate `len` bytes in WASM linear memory for host writes.
#[unsafe(no_mangle)]
pub extern "C" fn wasm_alloc(len: usize) -> *mut u8 {
    let size = len.max(1);
    let layout = Layout::from_size_align(size, 8).unwrap();
    unsafe { std_alloc(layout) }
}

/// Free a buffer previously allocated by `wasm_alloc`.
#[unsafe(no_mangle)]
pub extern "C" fn wasm_dealloc(ptr: *mut u8, len: usize) {
    if ptr.is_null() {
        return;
    }
    let size = len.max(1);
    let layout = Layout::from_size_align(size, 8).unwrap();
    unsafe { std_dealloc(ptr, layout) }
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_result_ptr() -> *const u8 {
    LAST_RESULT.with(|r| r.borrow().as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_result_len() -> usize {
    LAST_RESULT.with(|r| r.borrow().len())
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_error_ptr() -> *const u8 {
    LAST_ERROR.with(|e| e.borrow().as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_error_len() -> usize {
    LAST_ERROR.with(|e| e.borrow().len())
}

/// Convert EPUB / DOCX / HTML / TXT / MD / RTF / Image bytes to EBOK KFX.
/// Returns 0 on success (read via wasm_result_ptr/len), 1 on error (read via wasm_error_ptr/len).
#[unsafe(no_mangle)]
pub extern "C" fn convert_to_kfx(
    data_ptr: *const u8,
    data_len: usize,
    name_ptr: *const u8,
    name_len: usize,
) -> i32 {
    let data = if data_ptr.is_null() || data_len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(data_ptr, data_len) }
    };
    let name_bytes = if name_ptr.is_null() || name_len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(name_ptr, name_len) }
    };
    let filename = String::from_utf8_lossy(name_bytes);
    match book_kfx::convert_document_to_kfx(data, &filename) {
        Ok(kfx) => set_ok(kfx),
        Err(e) => set_err(e),
    }
}

/// Decode a Kindle Scribe `.nbk` file into UTF-8 JSON `[{"id":..., "layers":[...]}]`.
/// Returns 0 on success, 1 on error.
#[unsafe(no_mangle)]
pub extern "C" fn decode_notebook(data_ptr: *const u8, data_len: usize) -> i32 {
    let data = if data_ptr.is_null() || data_len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(data_ptr, data_len) }
    };
    match nbk::decode_nbk_json(data) {
        Ok(json) => set_ok(json.into_bytes()),
        Err(e) => set_err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    #[test]
    fn epub_gif_is_embedded_as_jpeg() {
        use base64::Engine;
        let gif = base64::engine::general_purpose::STANDARD
            .decode("R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==")
            .unwrap();
        let epub = doc2epub::image_to_epub(&gif, "gif", "Figure").unwrap();
        let kfx = book_kfx::convert_document_to_kfx(&epub, "figure.epub").unwrap();
        assert!(kfx.windows(3).any(|w| w == b"\xff\xd8\xff"));
        assert!(kfx.windows(10).any(|w| w == b"image/jpeg"));
        assert!(!kfx.windows(6).any(|w| w == b"GIF89a"));
        assert!(!kfx.windows(9).any(|w| w == b"image/gif"));
    }

    #[test]
    fn epub_to_kfx_keeps_book_content_type() {
        let epub = doc2epub::txt_to_epub("第一章\n正文".as_bytes(), "样书").unwrap();
        let kfx = book_kfx::convert_document_to_kfx(&epub, "样书.epub").unwrap();
        // Ion key followed by the value field and a four-byte string.
        let entry = b"cde_content_type\x02\xb3\x84EBOK";
        assert!(kfx.windows(entry.len()).any(|w| w == entry));
    }

    #[test]
    fn txt_html_md_rtf_docx_to_ebok_kfx() {
        // TXT (Chinese + chapters)
        let txt = "第一章 开始\n\n你好世界，这是中文测试段落。\n\n第二章 继续\n\n第二章内容。".as_bytes();
        let kfx = book_kfx::convert_document_to_kfx(txt, "小说.txt").unwrap();
        assert!(kfx.starts_with(b"CONT"));
        assert!(kfx.windows(4).any(|w| w == b"EBOK"), "KFX must be tagged EBOK");

        // HTML (GBK encoded)
        let (gbk_bytes, _, _) = encoding_rs::GB18030.encode("<html><head><title>测试网页</title></head><body><h1>标题</h1><p>正文内容<br>第二行</p></body></html>");
        let hkfx = book_kfx::convert_document_to_kfx(&gbk_bytes, "page.html").unwrap();
        assert!(hkfx.starts_with(b"CONT"));
        assert!(hkfx.windows(4).any(|w| w == b"EBOK"));

        // Markdown
        let md = b"# Hello\n\nA **bold** and *italic* paragraph.\n\n- item 1\n- item 2\n";
        let mkfx = book_kfx::convert_document_to_kfx(md, "notes.md").unwrap();
        assert!(mkfx.starts_with(b"CONT"));

        // RTF with Unicode escape
        let rtf = br"{\rtf1\ansi\ansicpg936\uc1 {\fonttbl{\f0 SimSun;}} Hello \u20013?\u25991?\par Second line.}";
        let rkfx = book_kfx::convert_document_to_kfx(rtf, "doc.rtf").unwrap();
        assert!(rkfx.starts_with(b"CONT"));

        // Minimal DOCX
        let mut docx_buf = Cursor::new(Vec::new());
        {
            let mut z = ZipWriter::new(&mut docx_buf);
            let opts = SimpleFileOptions::default();
            z.start_file("word/document.xml", opts).unwrap();
            z.write_all(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>DOCX Title</w:t></w:r></w:p>
    <w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Bold text</w:t></w:r><w:r><w:t> normal 中文</w:t></w:r></w:p>
    <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Cell B</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
  </w:body>
</w:document>"#.as_bytes(),
            )
            .unwrap();
            z.finish().unwrap();
        }
        let dkfx = book_kfx::convert_document_to_kfx(&docx_buf.into_inner(), "report.docx").unwrap();
        assert!(dkfx.starts_with(b"CONT"));
        assert!(dkfx.windows(4).any(|w| w == b"EBOK"));

        // Legacy binary .doc should return a clear error
        let ole = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1, 0, 0];
        let err = book_kfx::convert_document_to_kfx(&ole, "old.doc").unwrap_err();
        assert!(err.contains(".docx"));
    }

    #[test]
    fn stroke_delta_decoder_works() {
        // 3 points: x = [10, 12, 15] -> inc=[+10, +2, +1] -> instr: 0b0001 (1B +10), 0b0110 (imm +2), 0b0101 (imm +1)
        let data = [
            0x01, 0x01, // sig
            3, 0, 0, 0, // count = 3
            0x16, 0x50, // nibbles: 1, 6, 5, 0(pad)
            10,   // payload for first nibble (1 byte = 10)
        ];
        let vals = nbk::decode_stroke_values(&data, 3).unwrap();
        assert_eq!(vals, vec![10, 12, 15]);
    }
}

mod http;
mod ipp_proto;
mod mdns;
mod pdf_crop;
mod printer;
mod publish;

use std::env;
use std::io::BufReader;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::http::{read_http_request, write_http_response};
use crate::mdns::{MdnsConfig, run_mdns_loop};
use crate::printer::KindlePrinter;
use crate::publish::PublishConfig;

fn derive_stable_uuid() -> String {
    // Stable RFC 4122-shaped UUID derived from Kindle DSN (/proc/usid) or default seed.
    let seed = std::fs::read_to_string("/proc/usid")
        .unwrap_or_else(|_| "kindle-scribe-ipp-default".to_string());
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for b in seed.trim().as_bytes() {
        h1 ^= *b as u64;
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 ^= (*b as u64).wrapping_add(0x9e);
        h2 = h2.wrapping_mul(0x100000001b3);
    }
    let b1 = h1.to_be_bytes();
    let b2 = h2.to_be_bytes();
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-4{:01x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b1[0], b1[1], b1[2], b1[3],
        b1[4], b1[5],
        b1[6] & 0x0f, b1[7],
        (b2[0] & 0x3f) | 0x80, b2[1],
        b2[2], b2[3], b2[4], b2[5], b2[6], b2[7],
    )
}

fn handle_client(mut stream: TcpStream, printer: Arc<KindlePrinter>, port: u16) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let Ok(read_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::with_capacity(64 * 1024, read_stream);

    loop {
        let req = match read_http_request(&mut reader, &mut stream) {
            Ok(Some(r)) => r,
            Ok(None) => return,
            Err(_) => return,
        };

        let want_close = req
            .headers
            .get("connection")
            .is_some_and(|v| v.eq_ignore_ascii_case("close"));
        let keep_alive = !want_close;

        let host = req
            .headers
            .get("host")
            .cloned()
            .unwrap_or_else(|| format!("127.0.0.1:{port}"));

        match req.method.as_str() {
            "POST" => {
                let ctype = req
                    .headers
                    .get("content-type")
                    .map(String::as_str)
                    .unwrap_or("");
                if !ctype.to_ascii_lowercase().starts_with("application/ipp") {
                    let _ = write_http_response(
                        &mut stream,
                        415,
                        "Unsupported Media Type",
                        "text/plain; charset=utf-8",
                        b"Expected application/ipp\n",
                        false,
                    );
                    return;
                }
                let ipp_resp = printer.handle_ipp(&host, &req.body);
                if write_http_response(
                    &mut stream,
                    200,
                    "OK",
                    "application/ipp",
                    &ipp_resp,
                    keep_alive,
                )
                .is_err()
                {
                    return;
                }
            }
            "GET" | "HEAD" => {
                let jobs = printer.recent_jobs();
                let mut rows = String::new();
                for j in &jobs {
                    rows.push_str(&format!(
                        "<li>#{} {} — {} ({} B)</li>\n",
                        j.id,
                        html_escape(j.saved_filename.as_deref().unwrap_or(&j.name)),
                        html_escape(&j.state_reason),
                        j.size_bytes
                    ));
                }
                if rows.is_empty() {
                    rows.push_str("<li>No print jobs yet.</li>");
                }
                let html = format!(
                    "<!doctype html><html><head><meta charset=\"utf-8\"><title>{name}</title></head>\
                     <body style=\"font-family:sans-serif;max-width:680px;margin:2rem auto;padding:0 1rem\">\
                     <h1>{name} (IPP Everywhere)</h1>\
                     <p>IPP URI: <code>ipp://{host}/ipp/print</code></p>\
                     <p>macOS / Linux setup:<br><code>lpadmin -p Kindle-Scribe -v ipp://{host}/ipp/print -m everywhere -E</code></p>\
                     <h2>Recent Jobs</h2><ul>{rows}</ul></body></html>",
                    name = html_escape(&printer.name),
                    host = html_escape(&host),
                );
                let body = if req.method == "HEAD" { &[][..] } else { html.as_bytes() };
                if write_http_response(
                    &mut stream,
                    200,
                    "OK",
                    "text/html; charset=utf-8",
                    body,
                    keep_alive,
                )
                .is_err()
                {
                    return;
                }
            }
            _ => {
                let _ = write_http_response(
                    &mut stream,
                    405,
                    "Method Not Allowed",
                    "text/plain; charset=utf-8",
                    b"Method Not Allowed\n",
                    false,
                );
                return;
            }
        }

        if !keep_alive {
            return;
        }
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn main() {
    let port: u16 = env::var("KINDLE_IPP_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(631);
    let name = env::var("KINDLE_IPP_NAME").unwrap_or_else(|_| "Kindle Scribe".to_string());
    let docs_dir = env::var("KINDLE_IPP_DOCS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/mnt/userstore/edata/documents/printer"));
    let native_prefix = env::var("KINDLE_IPP_NATIVE_PREFIX")
        .unwrap_or_else(|_| "/mnt/us/documents/printer".to_string());
    let trigger_scanner = env::var("KINDLE_IPP_NO_SCANNER").ok().as_deref() != Some("1");
    let enable_mdns = env::var("KINDLE_IPP_NO_MDNS").ok().as_deref() != Some("1");
    let crop_margins = env::var("KINDLE_IPP_NO_CROP").ok().as_deref() != Some("1");
    let crop_margin_pt: f64 = env::var("KINDLE_IPP_CROP_MARGIN_PT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10.0);

    let uuid = derive_stable_uuid();
    let cfg = PublishConfig {
        backing_docs_dir: docs_dir,
        native_docs_prefix: native_prefix,
        trigger_scanner,
        crop_margins,
        crop_margin_pt,
    };
    let printer = KindlePrinter::new(name.clone(), uuid.clone(), cfg);

    let listener = TcpListener::bind(("0.0.0.0", port))
        .unwrap_or_else(|e| panic!("failed to bind 0.0.0.0:{port}: {e}"));
    eprintln!("[kindle-ipp] listening on 0.0.0.0:{port} (ipp://<host>:{port}/ipp/print)");

    if enable_mdns {
        let mdns_cfg = MdnsConfig {
            instance_name: name,
            hostname: "kindle-scribe.local".to_string(),
            port,
            uuid,
        };
        thread::spawn(move || run_mdns_loop(mdns_cfg));
    }

    for stream in listener.incoming().flatten() {
        let p = Arc::clone(&printer);
        thread::spawn(move || handle_client(stream, p, port));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipp_proto::*;
    use crate::publish::{sanitize_job_stem, validate_pdf};

    #[test]
    fn sanitize_and_validate_pdf() {
        assert_eq!(sanitize_job_stem("  My/Report:2026.pdf "), "My Report 2026");
        assert_eq!(sanitize_job_stem("中文文章.PDF"), "中文文章");
        assert!(validate_pdf(b"%PDF-1.7\n1 0 obj\n").is_ok());
        assert!(validate_pdf(b"not a pdf").is_err());
    }

    #[test]
    fn ipp_print_job_roundtrip() {
        let tmp = env::temp_dir().join(format!("kindle-ipp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let printer = KindlePrinter::new(
            "Kindle Scribe".into(),
            "11111111-2222-4333-8444-555555555555".into(),
            PublishConfig {
                backing_docs_dir: tmp.clone(),
                native_docs_prefix: "/mnt/us/documents".into(),
                trigger_scanner: false,
                crop_margins: true,
                crop_margin_pt: 10.0,
            },
        );

        // Build a Print-Job request
        let mut req = IppResponseBuilder::new(2, 0, OP_PRINT_JOB, 42);
        req.str_attr(TAG_URI, "printer-uri", "ipp://127.0.0.1:631/ipp/print");
        req.str_attr(TAG_NAME, "job-name", "Test Print Article.pdf");
        req.str_attr(TAG_MIME_TYPE, "document-format", "application/pdf");
        let mut bytes = req.finish();
        bytes.extend_from_slice(b"%PDF-1.7\n%EOF\n");

        let resp_bytes = printer.handle_ipp("127.0.0.1:631", &bytes);
        assert_eq!(u16::from_be_bytes([resp_bytes[2], resp_bytes[3]]), STATUS_OK);
        assert!(tmp.join("Test Print Article.pdf").exists());

        // Second print with same name auto-deduplicates to "Test Print Article (2).pdf"
        let resp2 = printer.handle_ipp("127.0.0.1:631", &bytes);
        assert_eq!(u16::from_be_bytes([resp2[2], resp2[3]]), STATUS_OK);
        assert!(tmp.join("Test Print Article (2).pdf").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn auto_crop_trims_vector_and_raster_margins() {
        use lopdf::{Dictionary, Document, Object, Stream, dictionary};

        // 1. Vector PDF (A4 595x842) with white background fill + content centered in [90..505, 110..730]
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(lopdf::dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let content = b"1 g 0 0 595 842 re f 0 g 90 110 415 620 re S BT /F1 12 Tf 100 700 Td (Hello Paper) Tj ET";
        let content_id = doc.add_object(Stream::new(Dictionary::new(), content.to_vec()));
        let page_id = doc.add_object(lopdf::dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => lopdf::dictionary! {
                "Font" => lopdf::dictionary! { "F1" => font_id },
            },
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(lopdf::dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(lopdf::dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let mut raw = Vec::new();
        doc.save_to(&mut raw).unwrap();

        let (cropped_bytes, count) = crate::pdf_crop::auto_crop_pdf(&raw, 10.0);
        assert_eq!(count, 1);
        let out_doc = Document::load_mem(&cropped_bytes).unwrap();
        let out_page = out_doc.get_pages().into_values().next().unwrap();
        let cb = out_doc
            .get_dictionary(out_page)
            .unwrap()
            .get(b"CropBox")
            .unwrap()
            .as_array()
            .unwrap();
        let x0 = cb[0].as_float().unwrap();
        let y0 = cb[1].as_float().unwrap();
        let x1 = cb[2].as_float().unwrap();
        let y1 = cb[3].as_float().unwrap();
        assert!((x0 - 79.5).abs() < 2.0, "x0={x0}");
        assert!((y0 - 99.5).abs() < 2.0, "y0={y0}");
        assert!((x1 - 515.5).abs() < 2.0, "x1={x1}");
        assert!((y1 - 740.5).abs() < 2.0, "y1={y1}");

        // 2. Rasterized full-page image PDF (100x100 gray image with 20px white border around dark box)
        let mut rdoc = Document::with_version("1.5");
        let rpages_id = rdoc.new_object_id();
        let mut pixels = vec![255u8; 100 * 100];
        for y in 20..80 {
            for x in 20..80 {
                pixels[y * 100 + x] = 30;
            }
        }
        let img_id = rdoc.add_object(Stream::new(
            lopdf::dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 100,
                "Height" => 100,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            pixels,
        ));
        let rcontent_id = rdoc.add_object(Stream::new(
            Dictionary::new(),
            b"q 600 0 0 800 0 0 cm /Im0 Do Q".to_vec(),
        ));
        let rpage_id = rdoc.add_object(lopdf::dictionary! {
            "Type" => "Page",
            "Parent" => rpages_id,
            "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
            "Resources" => lopdf::dictionary! {
                "XObject" => lopdf::dictionary! { "Im0" => img_id },
            },
            "Contents" => rcontent_id,
        });
        rdoc.objects.insert(
            rpages_id,
            Object::Dictionary(lopdf::dictionary! {
                "Type" => "Pages",
                "Kids" => vec![rpage_id.into()],
                "Count" => 1,
            }),
        );
        let rcat_id = rdoc.add_object(lopdf::dictionary! {
            "Type" => "Catalog",
            "Pages" => rpages_id,
        });
        rdoc.trailer.set("Root", rcat_id);
        let mut rraw = Vec::new();
        rdoc.save_to(&mut rraw).unwrap();

        let (rcropped, rcount) = crate::pdf_crop::auto_crop_pdf(&rraw, 10.0);
        assert_eq!(rcount, 1);
        let rout = Document::load_mem(&rcropped).unwrap();
        let rpage = rout.get_pages().into_values().next().unwrap();
        let rcb = rout
            .get_dictionary(rpage)
            .unwrap()
            .get(b"CropBox")
            .unwrap()
            .as_array()
            .unwrap();
        let rx0 = rcb[0].as_float().unwrap();
        let ry0 = rcb[1].as_float().unwrap();
        let rx1 = rcb[2].as_float().unwrap();
        let ry1 = rcb[3].as_float().unwrap();
        // 20% of 600 = 120, minus 10pt pad = 110; 80% of 600 = 480, plus 10pt pad = 490
        assert!((rx0 - 110.0).abs() < 8.0, "rx0={rx0}");
        assert!((ry0 - 150.0).abs() < 10.0, "ry0={ry0}");
        assert!((rx1 - 490.0).abs() < 8.0, "rx1={rx1}");
        assert!((ry1 - 650.0).abs() < 10.0, "ry1={ry1}");
    }
}

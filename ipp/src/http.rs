//! Minimal HTTP/1.1 server reader/writer supporting Content-Length,
//! Transfer-Encoding: chunked, and Expect: 100-continue (required by CUPS/AirPrint).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;

pub const MAX_BODY_BYTES: usize = 256 * 1024 * 1024; // 256 MiB

pub struct HttpRequest {
    pub method: String,
    #[allow(dead_code)]
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

pub fn read_http_request(
    reader: &mut BufReader<TcpStream>,
    writer: &mut TcpStream,
) -> Result<Option<HttpRequest>, String> {
    let mut req_line = String::new();
    match reader.read_line(&mut req_line) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(e) => return Err(format!("read request line: {e}")),
    }
    let trimmed = req_line.trim_end_matches(['\r', '\n']);
    let mut parts = trimmed.split_whitespace();
    let method = parts.next().ok_or("missing HTTP method")?.to_string();
    let raw_target = parts.next().ok_or("missing HTTP target")?;
    let path = raw_target
        .split('?')
        .next()
        .unwrap_or("/")
        .to_string();

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    // CUPS / macOS / Windows IPP clients send Expect: 100-continue before streaming the PDF.
    if let Some(exp) = headers.get("expect")
        && exp.eq_ignore_ascii_case("100-continue")
    {
        writer
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .map_err(|e| format!("write 100 continue: {e}"))?;
        writer.flush().map_err(|e| e.to_string())?;
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));

    let mut body = Vec::new();
    if is_chunked {
        loop {
            let mut size_line = String::new();
            let n = reader.read_line(&mut size_line).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("unexpected EOF in chunked body".to_string());
            }
            let hex = size_line
                .trim()
                .split(';')
                .next()
                .unwrap_or("")
                .trim();
            let chunk_len = usize::from_str_radix(hex, 16)
                .map_err(|_| format!("invalid chunk size: {hex:?}"))?;
            if chunk_len == 0 {
                // Consume trailing headers / final CRLF.
                loop {
                    let mut tr = String::new();
                    let rn = reader.read_line(&mut tr).map_err(|e| e.to_string())?;
                    if rn == 0 || tr.trim().is_empty() {
                        break;
                    }
                }
                break;
            }
            if body.len() + chunk_len > MAX_BODY_BYTES {
                return Err("request body exceeds 256 MiB limit".to_string());
            }
            let start = body.len();
            body.resize(start + chunk_len, 0);
            reader
                .read_exact(&mut body[start..])
                .map_err(|e| format!("read chunk data: {e}"))?;
            // Consume chunk trailing CRLF.
            let mut crlf = [0u8; 2];
            let _ = reader.read_exact(&mut crlf);
        }
    } else if let Some(cl) = headers.get("content-length") {
        let len: usize = cl.parse().map_err(|_| "invalid Content-Length".to_string())?;
        if len > MAX_BODY_BYTES {
            return Err("request body exceeds 256 MiB limit".to_string());
        }
        body.resize(len, 0);
        reader
            .read_exact(&mut body)
            .map_err(|e| format!("read body: {e}"))?;
    }

    Ok(Some(HttpRequest {
        method,
        path,
        headers,
        body,
    }))
}

pub fn write_http_response(
    stream: &mut TcpStream,
    status_code: u16,
    status_text: &str,
    content_type: &str,
    body: &[u8],
    keep_alive: bool,
) -> Result<(), String> {
    let conn = if keep_alive { "keep-alive" } else { "close" };
    let header = format!(
        "HTTP/1.1 {status_code} {status_text}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Connection: {conn}\r\n\
         Server: kindle-ipp/0.1\r\n\r\n",
        body.len()
    );
    stream
        .write_all(header.as_bytes())
        .map_err(|e| e.to_string())?;
    stream.write_all(body).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())
}

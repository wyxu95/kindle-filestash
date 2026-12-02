//! Kindle Scribe 3 atomic PDF publisher + scanner trigger + cc.db confirmation.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static PUBLISH_LOCK: Mutex<()> = Mutex::new(());

pub struct PublishConfig {
    pub backing_docs_dir: PathBuf,
    pub native_docs_prefix: String,
    pub trigger_scanner: bool,
    pub crop_margins: bool,
    pub crop_margin_pt: f64,
}

impl Default for PublishConfig {
    fn default() -> Self {
        Self {
            backing_docs_dir: PathBuf::from("/mnt/userstore/edata/documents/printer"),
            native_docs_prefix: "/mnt/us/documents/printer".to_string(),
            trigger_scanner: true,
            crop_margins: true,
            crop_margin_pt: 10.0,
        }
    }
}

/// Sanitize an IPP job-name into a safe Kindle PDF filename stem.
pub fn sanitize_job_stem(job_name: &str) -> String {
    let mut s = job_name.trim().to_string();
    // Strip common extensions if the print job name already has one.
    for ext in [".pdf", ".PDF", ".Pdf"] {
        if let Some(stripped) = s.strip_suffix(ext) {
            s = stripped.to_string();
        }
    }
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch == '/' || ch == '\\' || ch == '\0' || ch == ':' || ch == '*' || ch == '?' || ch == '"' || ch == '<' || ch == '>' || ch == '|' || ch.is_control() {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(['.', ' ']).to_string();
    if trimmed.is_empty() {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        return format!("Kindle Print {ts}");
    }
    // Cap UTF-8 byte length well under Linux NAME_MAX (255) to stay safe for CJK titles.
    let mut capped = String::new();
    for ch in trimmed.chars() {
        if capped.len() + ch.len_utf8() > 180 {
            break;
        }
        capped.push(ch);
    }
    capped.trim_end_matches(['.', ' ']).to_string()
}

/// Verify the payload contains a `%PDF-` header near the start.
pub fn validate_pdf(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 8 {
        return Err("Empty or truncated PDF payload".to_string());
    }
    let head_len = bytes.len().min(1024);
    if bytes[..head_len].windows(5).any(|w| w == b"%PDF-") {
        Ok(())
    } else {
        Err("Received document is not a valid PDF (%PDF- header missing)".to_string())
    }
}

fn pick_unique_filename(dir: &Path, stem: &str) -> String {
    let first = format!("{stem}.pdf");
    if !dir.join(&first).exists() {
        return first;
    }
    for n in 2..10000 {
        let cand = format!("{stem} ({n}).pdf");
        if !dir.join(&cand).exists() {
            return cand;
        }
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{stem}-{ts}.pdf")
}

/// Stage and atomically publish a printed PDF into the Kindle library, then
/// notify `com.lab126.scanner` and confirm entry in `/var/local/cc.db`.
pub fn publish_pdf(cfg: &PublishConfig, job_name: &str, pdf_bytes: &[u8]) -> Result<String, String> {
    validate_pdf(pdf_bytes)?;
    let stem = sanitize_job_stem(job_name);

    // Automatically trim excess white margins via lossless PDF /CropBox when enabled.
    let cropped_buf;
    let payload: &[u8] = if cfg.crop_margins {
        let (out, pages_cropped) = crate::pdf_crop::auto_crop_pdf(pdf_bytes, cfg.crop_margin_pt);
        if pages_cropped > 0 {
            eprintln!(
                "[kindle-ipp] auto-cropped {pages_cropped} page(s) (margin={}pt) for \"{stem}\"",
                cfg.crop_margin_pt
            );
            cropped_buf = out;
            &cropped_buf
        } else {
            pdf_bytes
        }
    } else {
        pdf_bytes
    };

    // Ensure the target directory (e.g. documents/printer) exists with group-writable perms.
    if !cfg.backing_docs_dir.exists() {
        fs::create_dir_all(&cfg.backing_docs_dir)
            .map_err(|e| format!("create output dir: {e}"))?;
        let _ = fs::set_permissions(&cfg.backing_docs_dir, fs::Permissions::from_mode(0o775));
    }

    // Stage into a hidden temp file in backing_docs_dir outside the publish lock.
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_name = format!(".kindle-ipp-{}-{nonce:x}.tmp", std::process::id());
    let tmp_path = cfg.backing_docs_dir.join(&tmp_name);

    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp_path)
        .map_err(|e| format!("create staged PDF: {e}"))?;

    let write_res = (|| -> Result<(), String> {
        f.write_all(payload).map_err(|e| format!("write PDF: {e}"))?;
        f.set_permissions(fs::Permissions::from_mode(0o664))
            .map_err(|e| format!("chmod PDF: {e}"))?;
        f.sync_all().map_err(|e| format!("fsync PDF: {e}"))?;
        Ok(())
    })();
    drop(f);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    let final_name = {
        let _guard = PUBLISH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let final_name = pick_unique_filename(&cfg.backing_docs_dir, &stem);
        let final_path = cfg.backing_docs_dir.join(&final_name);

        // Use hard_link + unlink for portable no-overwrite atomic publish.
        if let Err(e) = fs::hard_link(&tmp_path, &final_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("publish PDF {final_name}: {e}"));
        }
        let _ = fs::remove_file(&tmp_path);
        final_name
    };

    if cfg.trigger_scanner {
        let native = format!("{}/{}", cfg.native_docs_prefix.trim_end_matches('/'), final_name);
        let _ = Command::new("/usr/bin/lipc-set-prop")
            .args(["com.lab126.scanner", "reScanFile", &native])
            .output();
        await_catalog(&native, Duration::from_secs(10));
    }

    Ok(final_name)
}

fn await_catalog(native_path: &str, timeout: Duration) {
    let escaped = native_path.replace('\'', "''");
    let query = format!(
        "SELECT EXISTS(SELECT 1 FROM Entries WHERE p_location='{escaped}')"
    );
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(out) = Command::new("/usr/bin/sqlite3")
            .args(["-readonly", "/var/local/cc.db", &query])
            .output()
            && out.status.success()
            && String::from_utf8_lossy(&out.stdout).trim() == "1"
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

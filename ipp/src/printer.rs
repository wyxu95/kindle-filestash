//! IPP Everywhere + AirPrint printer state machine and attribute generator.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::ipp_proto::*;
use crate::publish::{PublishConfig, publish_pdf};

const JOB_STATE_PENDING: i32 = 3;
const JOB_STATE_CANCELED: i32 = 7;
const JOB_STATE_ABORTED: i32 = 8;
const JOB_STATE_COMPLETED: i32 = 9;

#[derive(Debug, Clone)]
pub struct JobRecord {
    pub id: i32,
    pub name: String,
    pub state: i32,
    pub state_reason: String,
    pub saved_filename: Option<String>,
    pub size_bytes: usize,
    pub created_uptime: i32,
    pub completed_uptime: Option<i32>,
}

struct PrinterState {
    next_job_id: i32,
    jobs: VecDeque<JobRecord>,
}

pub struct KindlePrinter {
    pub name: String,
    pub uuid: String,
    pub started_at: Instant,
    pub publish_cfg: PublishConfig,
    state: Mutex<PrinterState>,
}

impl KindlePrinter {
    pub fn new(name: String, uuid: String, publish_cfg: PublishConfig) -> Arc<Self> {
        Arc::new(Self {
            name,
            uuid,
            started_at: Instant::now(),
            publish_cfg,
            state: Mutex::new(PrinterState {
                next_job_id: 1,
                jobs: VecDeque::new(),
            }),
        })
    }

    pub fn uptime_secs(&self) -> i32 {
        self.started_at.elapsed().as_secs().max(1) as i32
    }

    pub fn recent_jobs(&self) -> Vec<JobRecord> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.jobs.iter().rev().cloned().collect()
    }

    pub fn handle_ipp(&self, host_header: &str, raw: &[u8]) -> Vec<u8> {
        let req = match IppRequest::parse(raw) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("[kindle-ipp] bad IPP request: {e}");
                let mut resp = IppResponseBuilder::new(2, 0, STATUS_CLIENT_BAD_REQUEST, 1);
                resp.str_attr(TAG_TEXT, "status-message", &e);
                return resp.finish();
            }
        };

        let printer_uri = format!("ipp://{host_header}/ipp/print");
        let maj = req.version_major;
        let min = req.version_minor;
        let rid = req.request_id;

        match req.operation {
            OP_GET_PRINTER_ATTRIBUTES => self.op_get_printer_attributes(maj, min, rid, &printer_uri, &req),
            OP_VALIDATE_JOB => self.op_validate_job(maj, min, rid, &req),
            OP_PRINT_JOB => self.op_print_job(maj, min, rid, &printer_uri, &req, &raw[req.document_offset..]),
            OP_CREATE_JOB => self.op_create_job(maj, min, rid, &printer_uri, &req),
            OP_SEND_DOCUMENT => self.op_send_document(maj, min, rid, &printer_uri, &req, &raw[req.document_offset..]),
            OP_GET_JOB_ATTRIBUTES => self.op_get_job_attributes(maj, min, rid, &printer_uri, &req),
            OP_GET_JOBS => self.op_get_jobs(maj, min, rid, &printer_uri, &req),
            OP_CANCEL_JOB => self.op_cancel_job(maj, min, rid, &req),
            other => {
                eprintln!("[kindle-ipp] unsupported op 0x{other:04x}");
                let mut resp = IppResponseBuilder::new(maj, min, STATUS_SERVER_OP_NOT_SUPPORTED, rid);
                resp.str_attr(TAG_TEXT, "status-message", "Operation not supported");
                resp.finish()
            }
        }
    }

    fn op_get_printer_attributes(
        &self,
        maj: u8,
        min: u8,
        rid: u32,
        printer_uri: &str,
        _req: &IppRequest,
    ) -> Vec<u8> {
        let mut resp = IppResponseBuilder::new(maj, min, STATUS_OK, rid);
        resp.group(TAG_PRINTER);

        // Identification & URI
        let more_info = printer_uri
            .strip_prefix("ipp://")
            .and_then(|s| s.split('/').next())
            .map(|h| format!("http://{h}/"))
            .unwrap_or_else(|| "http://localhost:631/".to_string());
        resp.str_attr(TAG_URI, "printer-uri-supported", printer_uri);
        resp.str_attr(TAG_URI, "printer-more-info", &more_info);
        resp.str_attr(TAG_KEYWORD, "uri-security-supported", "none");
        resp.str_attr(TAG_KEYWORD, "uri-authentication-supported", "none");
        resp.str_attr(TAG_NAME, "printer-name", &self.name);
        resp.str_attr(TAG_TEXT, "printer-info", &self.name);
        resp.str_attr(TAG_TEXT, "printer-make-and-model", "Kindle Scribe");
        resp.str_attr(TAG_TEXT, "printer-location", "Kindle Scribe");
        resp.str_attr(TAG_URI, "printer-uuid", &format!("urn:uuid:{}", self.uuid));
        resp.str_attr(
            TAG_TEXT,
            "printer-device-id",
            "MFG:Amazon;MDL:Kindle Scribe;CMD:PDF,URF,PWG;",
        );
        resp.str_attr(TAG_NAME, "printer-dns-sd-name", &self.name);

        // State
        resp.enum_attr("printer-state", 3); // idle
        resp.str_attr(TAG_KEYWORD, "printer-state-reasons", "none");
        resp.bool_attr("printer-is-accepting-jobs", true);
        resp.int_attr("queued-job-count", 0);
        resp.int_attr("printer-up-time", self.uptime_secs());
        resp.int_attr("printer-config-change-time", 1);
        resp.int_attr("printer-state-change-time", 1);
        resp.str_attr(TAG_KEYWORD, "ipp-features-supported", "ipp-everywhere");

        // Protocol capabilities
        resp.str_list(TAG_KEYWORD, "ipp-versions-supported", &["1.1", "2.0"]);
        resp.enum_list(
            "operations-supported",
            &[
                OP_PRINT_JOB as i32,
                OP_VALIDATE_JOB as i32,
                OP_CREATE_JOB as i32,
                OP_SEND_DOCUMENT as i32,
                OP_CANCEL_JOB as i32,
                OP_GET_JOB_ATTRIBUTES as i32,
                OP_GET_JOBS as i32,
                OP_GET_PRINTER_ATTRIBUTES as i32,
            ],
        );
        resp.str_attr(TAG_CHARSET, "charset-configured", "utf-8");
        resp.str_attr(TAG_CHARSET, "charset-supported", "utf-8");
        resp.str_attr(TAG_NATURAL_LANG, "natural-language-configured", "en");
        resp.str_attr(TAG_NATURAL_LANG, "generated-natural-language-supported", "en");
        resp.str_attr(TAG_KEYWORD, "pdl-override-supported", "attempted");
        resp.str_attr(TAG_KEYWORD, "compression-supported", "none");
        resp.bool_attr("multiple-document-jobs-supported", false);

        // Formats: native PDF first so macOS / Windows / Linux / AirPrint send clean PDF!
        resp.str_attr(TAG_MIME_TYPE, "document-format-default", "application/pdf");
        resp.str_list(
            TAG_MIME_TYPE,
            "document-format-supported",
            &["application/pdf", "application/octet-stream"],
        );
        resp.str_list(TAG_KEYWORD, "pdf-versions-supported", &["adobe-1.4", "adobe-1.5", "adobe-1.6", "adobe-1.7", "iso-32000-1_2008"]);
        resp.str_list(TAG_KEYWORD, "urf-supported", &["V1.4", "W8", "SRGB24", "RS300", "CP1"]);

        // Color / Quality / Resolution / Sides / Copies
        // Match Kindle Scribe's native 300 ppi for fast printing while keeping RGB pass-through
        // and borderless 0mm margins so vector PDFs stay crisp at 1:1 scale.
        resp.bool_attr("color-supported", true);
        resp.str_attr(TAG_KEYWORD, "print-color-mode-default", "auto");
        resp.str_list(TAG_KEYWORD, "print-color-mode-supported", &["auto", "color", "monochrome"]);
        resp.enum_attr("print-quality-default", 4); // normal
        resp.enum_list("print-quality-supported", &[4]);
        resp.resolution_attr("printer-resolution-default", 300, 300);
        resp.resolution_attr("printer-resolution-supported", 300, 300);
        resp.str_attr(TAG_KEYWORD, "sides-default", "one-sided");
        resp.str_attr(TAG_KEYWORD, "sides-supported", "one-sided");
        resp.enum_attr("orientation-requested-default", 3); // portrait
        resp.enum_list("orientation-requested-supported", &[3, 4]);
        resp.int_attr("copies-default", 1);
        resp.range_attr("copies-supported", 1, 1);
        resp.str_attr(TAG_KEYWORD, "print-scaling-default", "auto");
        resp.str_list(TAG_KEYWORD, "print-scaling-supported", &["auto", "auto-fit", "fill", "fit", "none"]);

        // Media sizes (A4 default, plus Letter, A5, B5 — all great on Scribe 10.2"!)
        let media_sizes: &[(&str, i32, i32)] = &[
            ("iso_a4_210x297mm", 21000, 29700),
            ("na_letter_8.5x11in", 21590, 27940),
            ("iso_a5_148x210mm", 14800, 21000),
            ("iso_b5_176x250mm", 17600, 25000),
        ];
        resp.str_attr(TAG_KEYWORD, "media-default", "iso_a4_210x297mm");
        resp.str_list(
            TAG_KEYWORD,
            "media-supported",
            &["iso_a4_210x297mm", "na_letter_8.5x11in", "iso_a5_148x210mm", "iso_b5_176x250mm"],
        );
        resp.str_list(
            TAG_KEYWORD,
            "media-ready",
            &["iso_a4_210x297mm", "na_letter_8.5x11in", "iso_a5_148x210mm", "iso_b5_176x250mm"],
        );
        resp.str_list(TAG_KEYWORD, "media-type-supported", &["stationery"]);
        resp.str_list(TAG_KEYWORD, "media-source-supported", &["auto"]);
        resp.int_list("media-bottom-margin-supported", &[0, 423]);
        resp.int_list("media-left-margin-supported", &[0, 423]);
        resp.int_list("media-right-margin-supported", &[0, 423]);
        resp.int_list("media-top-margin-supported", &[0, 423]);
        resp.str_list(
            TAG_KEYWORD,
            "media-col-supported",
            &[
                "media-size",
                "media-bottom-margin",
                "media-left-margin",
                "media-right-margin",
                "media-top-margin",
                "media-type",
                "media-source",
            ],
        );

        // media-col-default (A4, borderless 0mm margins so pages pass through at 1:1 without shrinking)
        emit_media_col(&mut resp, "media-col-default", 21000, 29700, 0);

        // media-col-ready & media-col-database (1setOf collection)
        for (i, &(_, w, h)) in media_sizes.iter().enumerate() {
            emit_media_col(&mut resp, if i == 0 { "media-col-ready" } else { "" }, w, h, 0);
        }
        for (i, &(_, w, h)) in media_sizes.iter().enumerate() {
            emit_media_col(&mut resp, if i == 0 { "media-col-database" } else { "" }, w, h, 0);
        }

        // media-size-supported (1setOf collection)
        for (i, &(_, w, h)) in media_sizes.iter().enumerate() {
            resp.beg_collection(if i == 0 { "media-size-supported" } else { "" });
            resp.member_int("x-dimension", w);
            resp.member_int("y-dimension", h);
            resp.end_collection();
        }

        // Job/creation attributes supported
        resp.str_list(
            TAG_KEYWORD,
            "job-creation-attributes-supported",
            &[
                "copies",
                "media",
                "media-col",
                "orientation-requested",
                "print-color-mode",
                "print-quality",
                "print-scaling",
                "sides",
            ],
        );
        resp.str_list(
            TAG_KEYWORD,
            "which-jobs-supported",
            &["completed", "not-completed", "all"],
        );
        resp.int_attr("pages-per-minute", 60);

        resp.finish()
    }

    fn op_validate_job(&self, maj: u8, min: u8, rid: u32, req: &IppRequest) -> Vec<u8> {
        if let Some(fmt) = req.get_str("document-format")
            && fmt != "application/pdf"
            && fmt != "application/octet-stream"
        {
            let mut resp = IppResponseBuilder::new(maj, min, STATUS_CLIENT_DOC_FORMAT_NOT_SUPPORTED, rid);
            resp.str_attr(TAG_TEXT, "status-message", &format!("Unsupported format: {fmt}"));
            return resp.finish();
        }
        IppResponseBuilder::new(maj, min, STATUS_OK, rid).finish()
    }

    fn create_job_record(&self, name: String) -> JobRecord {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = st.next_job_id;
        st.next_job_id += 1;
        let rec = JobRecord {
            id,
            name,
            state: JOB_STATE_PENDING,
            state_reason: "job-incoming".to_string(),
            saved_filename: None,
            size_bytes: 0,
            created_uptime: self.uptime_secs(),
            completed_uptime: None,
        };
        st.jobs.push_back(rec.clone());
        while st.jobs.len() > 50 {
            st.jobs.pop_front();
        }
        rec
    }

    fn update_job(&self, id: i32, f: impl FnOnce(&mut JobRecord)) -> Option<JobRecord> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let job = st.jobs.iter_mut().find(|j| j.id == id)?;
        f(job);
        Some(job.clone())
    }

    fn get_job(&self, id: i32) -> Option<JobRecord> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.jobs.iter().find(|j| j.id == id).cloned()
    }

    fn op_create_job(&self, maj: u8, min: u8, rid: u32, printer_uri: &str, req: &IppRequest) -> Vec<u8> {
        let job_name = req.get_str("job-name").unwrap_or_else(|| "Kindle Print".to_string());
        let rec = self.create_job_record(job_name);
        eprintln!("[kindle-ipp] Create-Job id={} name={:?}", rec.id, rec.name);

        let mut resp = IppResponseBuilder::new(maj, min, STATUS_OK, rid);
        resp.group(TAG_JOB);
        emit_job_attrs(&mut resp, printer_uri, &rec);
        resp.finish()
    }

    fn op_print_job(
        &self,
        maj: u8,
        min: u8,
        rid: u32,
        printer_uri: &str,
        req: &IppRequest,
        doc: &[u8],
    ) -> Vec<u8> {
        let job_name = req
            .get_str("job-name")
            .or_else(|| req.get_str("document-name"))
            .unwrap_or_else(|| "Kindle Print".to_string());
        let rec = self.create_job_record(job_name);
        self.finish_document(maj, min, rid, printer_uri, rec.id, None, doc)
    }

    fn op_send_document(
        &self,
        maj: u8,
        min: u8,
        rid: u32,
        printer_uri: &str,
        req: &IppRequest,
        doc: &[u8],
    ) -> Vec<u8> {
        let Some(job_id) = req.get_i32("job-id") else {
            let mut resp = IppResponseBuilder::new(maj, min, STATUS_CLIENT_BAD_REQUEST, rid);
            resp.str_attr(TAG_TEXT, "status-message", "Missing job-id");
            return resp.finish();
        };
        let doc_name = req.get_str("document-name");
        // If last-document is true and doc is empty on an already-completed job, return OK.
        if doc.is_empty() && req.get_bool("last-document") == Some(true)
            && let Some(existing) = self.get_job(job_id)
            && existing.state == JOB_STATE_COMPLETED
        {
            let mut resp = IppResponseBuilder::new(maj, min, STATUS_OK, rid);
            resp.group(TAG_JOB);
            emit_job_attrs(&mut resp, printer_uri, &existing);
            return resp.finish();
        }
        self.finish_document(maj, min, rid, printer_uri, job_id, doc_name, doc)
    }

    fn finish_document(
        &self,
        maj: u8,
        min: u8,
        rid: u32,
        printer_uri: &str,
        job_id: i32,
        doc_name: Option<String>,
        doc: &[u8],
    ) -> Vec<u8> {
        let Some(existing) = self.get_job(job_id) else {
            let mut resp = IppResponseBuilder::new(maj, min, STATUS_CLIENT_NOT_FOUND, rid);
            resp.str_attr(TAG_TEXT, "status-message", "Job not found");
            return resp.finish();
        };
        let effective_name = if existing.name == "Kindle Print" {
            doc_name.unwrap_or(existing.name)
        } else {
            existing.name
        };

        let now = self.uptime_secs();
        match publish_pdf(&self.publish_cfg, &effective_name, doc) {
            Ok(saved) => {
                eprintln!(
                    "[kindle-ipp] Printed job id={job_id} ({} bytes) -> {saved}",
                    doc.len()
                );
                let updated = self
                    .update_job(job_id, |j| {
                        j.name = effective_name;
                        j.state = JOB_STATE_COMPLETED;
                        j.state_reason = "job-completed-successfully".to_string();
                        j.saved_filename = Some(saved);
                        j.size_bytes = doc.len();
                        j.completed_uptime = Some(now);
                    })
                    .unwrap();
                let mut resp = IppResponseBuilder::new(maj, min, STATUS_OK, rid);
                resp.group(TAG_JOB);
                emit_job_attrs(&mut resp, printer_uri, &updated);
                resp.finish()
            }
            Err(e) => {
                eprintln!("[kindle-ipp] Print failed job id={job_id}: {e}");
                self.update_job(job_id, |j| {
                    j.state = JOB_STATE_ABORTED;
                    j.state_reason = "document-format-error".to_string();
                    j.completed_uptime = Some(now);
                });
                let code = if e.contains("PDF") {
                    STATUS_CLIENT_DOC_FORMAT_ERROR
                } else {
                    STATUS_SERVER_INTERNAL_ERROR
                };
                let mut resp = IppResponseBuilder::new(maj, min, code, rid);
                resp.str_attr(TAG_TEXT, "status-message", &e);
                resp.finish()
            }
        }
    }

    fn op_get_job_attributes(
        &self,
        maj: u8,
        min: u8,
        rid: u32,
        printer_uri: &str,
        req: &IppRequest,
    ) -> Vec<u8> {
        let Some(job_id) = req.get_i32("job-id") else {
            return IppResponseBuilder::new(maj, min, STATUS_CLIENT_BAD_REQUEST, rid).finish();
        };
        let Some(job) = self.get_job(job_id) else {
            return IppResponseBuilder::new(maj, min, STATUS_CLIENT_NOT_FOUND, rid).finish();
        };
        let mut resp = IppResponseBuilder::new(maj, min, STATUS_OK, rid);
        resp.group(TAG_JOB);
        emit_job_attrs(&mut resp, printer_uri, &job);
        resp.finish()
    }

    fn op_get_jobs(
        &self,
        maj: u8,
        min: u8,
        rid: u32,
        printer_uri: &str,
        req: &IppRequest,
    ) -> Vec<u8> {
        let which = req.get_str("which-jobs").unwrap_or_else(|| "not-completed".to_string());
        let jobs = self.recent_jobs();
        let mut resp = IppResponseBuilder::new(maj, min, STATUS_OK, rid);
        for job in jobs {
            let is_done = matches!(job.state, JOB_STATE_COMPLETED | JOB_STATE_CANCELED | JOB_STATE_ABORTED);
            let include = match which.as_str() {
                "completed" => is_done,
                "all" => true,
                _ => !is_done,
            };
            if include {
                resp.group(TAG_JOB);
                emit_job_attrs(&mut resp, printer_uri, &job);
            }
        }
        resp.finish()
    }

    fn op_cancel_job(&self, maj: u8, min: u8, rid: u32, req: &IppRequest) -> Vec<u8> {
        let Some(job_id) = req.get_i32("job-id") else {
            return IppResponseBuilder::new(maj, min, STATUS_CLIENT_BAD_REQUEST, rid).finish();
        };
        let now = self.uptime_secs();
        match self.update_job(job_id, |j| {
            if j.state == JOB_STATE_PENDING {
                j.state = JOB_STATE_CANCELED;
                j.state_reason = "job-canceled-by-user".to_string();
                j.completed_uptime = Some(now);
            }
        }) {
            Some(j) if j.state == JOB_STATE_CANCELED => {
                IppResponseBuilder::new(maj, min, STATUS_OK, rid).finish()
            }
            Some(_) => IppResponseBuilder::new(maj, min, STATUS_CLIENT_NOT_POSSIBLE, rid).finish(),
            None => IppResponseBuilder::new(maj, min, STATUS_CLIENT_NOT_FOUND, rid).finish(),
        }
    }
}

fn emit_media_col(resp: &mut IppResponseBuilder, attr_name: &str, x_dim: i32, y_dim: i32, margin: i32) {
    resp.beg_collection(attr_name);
    resp.member_name("media-size");
    resp.beg_collection("");
    resp.member_int("x-dimension", x_dim);
    resp.member_int("y-dimension", y_dim);
    resp.end_collection();
    resp.member_int("media-bottom-margin", margin);
    resp.member_int("media-left-margin", margin);
    resp.member_int("media-right-margin", margin);
    resp.member_int("media-top-margin", margin);
    resp.member_str("media-type", TAG_KEYWORD, "stationery");
    resp.member_str("media-source", TAG_KEYWORD, "auto");
    resp.end_collection();
}

fn emit_job_attrs(resp: &mut IppResponseBuilder, printer_uri: &str, job: &JobRecord) {
    let base = printer_uri.trim_end_matches("/ipp/print");
    resp.int_attr("job-id", job.id);
    resp.str_attr(TAG_URI, "job-uri", &format!("{base}/jobs/{}", job.id));
    resp.str_attr(TAG_URI, "job-printer-uri", printer_uri);
    resp.str_attr(TAG_NAME, "job-name", &job.name);
    resp.enum_attr("job-state", job.state);
    resp.str_attr(TAG_KEYWORD, "job-state-reasons", &job.state_reason);
    resp.int_attr("time-at-creation", job.created_uptime);
    resp.int_attr("time-at-processing", job.created_uptime);
    if let Some(done) = job.completed_uptime {
        resp.int_attr("time-at-completed", done);
    }
    resp.int_attr("job-k-octets", ((job.size_bytes + 1023) / 1024) as i32);
    let _ = SystemTime::now().duration_since(UNIX_EPOCH);
}

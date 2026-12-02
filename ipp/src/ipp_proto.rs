//! Pure-Rust RFC 8010 / RFC 8011 IPP/2.0 binary protocol encoder & decoder.
#![allow(dead_code)]

// Delimiter tags (RFC 8010 §3.5.1)
pub const TAG_OPERATION: u8 = 0x01;
pub const TAG_JOB: u8 = 0x02;
pub const TAG_END: u8 = 0x03;
pub const TAG_PRINTER: u8 = 0x04;
pub const TAG_UNSUPPORTED: u8 = 0x05;

// Value tags (RFC 8010 §3.5.2)
pub const TAG_UNSUPPORTED_VAL: u8 = 0x10;
pub const TAG_NO_VALUE: u8 = 0x13;
pub const TAG_INTEGER: u8 = 0x21;
pub const TAG_BOOLEAN: u8 = 0x22;
pub const TAG_ENUM: u8 = 0x23;
pub const TAG_OCTET_STRING: u8 = 0x30;
pub const TAG_RESOLUTION: u8 = 0x32;
pub const TAG_RANGE: u8 = 0x33;
pub const TAG_BEG_COLLECTION: u8 = 0x34;
pub const TAG_END_COLLECTION: u8 = 0x37;
pub const TAG_TEXT: u8 = 0x41;
pub const TAG_NAME: u8 = 0x42;
pub const TAG_KEYWORD: u8 = 0x44;
pub const TAG_URI: u8 = 0x45;
pub const TAG_URI_SCHEME: u8 = 0x46;
pub const TAG_CHARSET: u8 = 0x47;
pub const TAG_NATURAL_LANG: u8 = 0x48;
pub const TAG_MIME_TYPE: u8 = 0x49;
pub const TAG_MEMBER_NAME: u8 = 0x4A;

// Operation IDs (RFC 8011 §4.4.15)
pub const OP_PRINT_JOB: u16 = 0x0002;
pub const OP_VALIDATE_JOB: u16 = 0x0004;
pub const OP_CREATE_JOB: u16 = 0x0005;
pub const OP_SEND_DOCUMENT: u16 = 0x0006;
pub const OP_CANCEL_JOB: u16 = 0x0008;
pub const OP_GET_JOB_ATTRIBUTES: u16 = 0x0009;
pub const OP_GET_JOBS: u16 = 0x000A;
pub const OP_GET_PRINTER_ATTRIBUTES: u16 = 0x000B;

// Status codes (RFC 8011 §4.1.6)
pub const STATUS_OK: u16 = 0x0000;
pub const STATUS_OK_IGNORED_OR_SUBSTITUTED: u16 = 0x0001;
pub const STATUS_CLIENT_BAD_REQUEST: u16 = 0x0400;
pub const STATUS_CLIENT_NOT_FOUND: u16 = 0x0406;
pub const STATUS_CLIENT_NOT_POSSIBLE: u16 = 0x0404;
pub const STATUS_CLIENT_DOC_FORMAT_NOT_SUPPORTED: u16 = 0x040A;
pub const STATUS_CLIENT_DOC_FORMAT_ERROR: u16 = 0x0410;
pub const STATUS_SERVER_INTERNAL_ERROR: u16 = 0x0500;
pub const STATUS_SERVER_OP_NOT_SUPPORTED: u16 = 0x0501;

#[derive(Debug, Clone)]
pub struct IppAttr {
    pub group: u8,
    pub tag: u8,
    pub name: String,
    pub value: Vec<u8>,
}

#[derive(Debug)]
pub struct IppRequest {
    pub version_major: u8,
    pub version_minor: u8,
    pub operation: u16,
    pub request_id: u32,
    pub attrs: Vec<IppAttr>,
    pub document_offset: usize,
}

impl IppRequest {
    pub fn parse(data: &[u8]) -> Result<Self, String> {
        if data.len() < 9 {
            return Err("IPP message too short".to_string());
        }
        let version_major = data[0];
        let version_minor = data[1];
        let operation = u16::from_be_bytes([data[2], data[3]]);
        let request_id = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);

        let mut pos = 8usize;
        let mut cur_group = 0u8;
        let mut last_name = String::new();
        let mut attrs = Vec::new();
        let mut col_depth = 0usize;

        while pos < data.len() {
            let tag = data[pos];
            pos += 1;
            if tag == TAG_END {
                return Ok(Self {
                    version_major,
                    version_minor,
                    operation,
                    request_id,
                    attrs,
                    document_offset: pos,
                });
            }
            if tag < 0x10 {
                cur_group = tag;
                last_name.clear();
                col_depth = 0;
                continue;
            }
            if pos + 2 > data.len() {
                return Err("Truncated IPP attribute name length".to_string());
            }
            let name_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
            pos += 2;
            if pos + name_len + 2 > data.len() {
                return Err("Truncated IPP attribute name".to_string());
            }
            let raw_name = String::from_utf8_lossy(&data[pos..pos + name_len]).into_owned();
            pos += name_len;

            let val_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
            pos += 2;
            if pos + val_len > data.len() {
                return Err("Truncated IPP attribute value".to_string());
            }
            let value = data[pos..pos + val_len].to_vec();
            pos += val_len;

            if tag == TAG_BEG_COLLECTION {
                if col_depth == 0 && !raw_name.is_empty() {
                    last_name = raw_name;
                }
                col_depth += 1;
                continue;
            }
            if tag == TAG_END_COLLECTION {
                col_depth = col_depth.saturating_sub(1);
                continue;
            }
            if col_depth > 0 {
                continue;
            }

            let name = if raw_name.is_empty() {
                last_name.clone()
            } else {
                last_name = raw_name.clone();
                raw_name
            };
            attrs.push(IppAttr {
                group: cur_group,
                tag,
                name,
                value,
            });
        }
        Err("IPP message missing end-of-attributes tag".to_string())
    }

    pub fn get_str(&self, name: &str) -> Option<String> {
        self.attrs
            .iter()
            .find(|a| a.name == name)
            .map(|a| String::from_utf8_lossy(&a.value).into_owned())
    }

    pub fn get_i32(&self, name: &str) -> Option<i32> {
        self.attrs.iter().find(|a| a.name == name).and_then(|a| {
            if a.value.len() == 4 {
                Some(i32::from_be_bytes([a.value[0], a.value[1], a.value[2], a.value[3]]))
            } else {
                None
            }
        })
    }

    pub fn get_bool(&self, name: &str) -> Option<bool> {
        self.attrs
            .iter()
            .find(|a| a.name == name)
            .and_then(|a| a.value.first().map(|&b| b != 0))
    }

    pub fn get_all_str(&self, name: &str) -> Vec<String> {
        self.attrs
            .iter()
            .filter(|a| a.name == name)
            .map(|a| String::from_utf8_lossy(&a.value).into_owned())
            .collect()
    }
}

pub struct IppResponseBuilder {
    buf: Vec<u8>,
}

impl IppResponseBuilder {
    pub fn new(major: u8, minor: u8, status: u16, request_id: u32) -> Self {
        let mut buf = Vec::with_capacity(4096);
        buf.push(major);
        buf.push(minor);
        buf.extend_from_slice(&status.to_be_bytes());
        buf.extend_from_slice(&request_id.to_be_bytes());
        let mut b = Self { buf };
        b.group(TAG_OPERATION);
        b.str_attr(TAG_CHARSET, "attributes-charset", "utf-8");
        b.str_attr(TAG_NATURAL_LANG, "attributes-natural-language", "en");
        b
    }

    pub fn group(&mut self, tag: u8) {
        self.buf.push(tag);
    }

    fn write_raw(&mut self, tag: u8, name: &str, val: &[u8]) {
        self.buf.push(tag);
        let nb = name.as_bytes();
        self.buf.extend_from_slice(&(nb.len() as u16).to_be_bytes());
        self.buf.extend_from_slice(nb);
        self.buf.extend_from_slice(&(val.len() as u16).to_be_bytes());
        self.buf.extend_from_slice(val);
    }

    pub fn str_attr(&mut self, tag: u8, name: &str, val: &str) {
        self.write_raw(tag, name, val.as_bytes());
    }

    pub fn str_list(&mut self, tag: u8, name: &str, vals: &[&str]) {
        for (i, v) in vals.iter().enumerate() {
            self.write_raw(tag, if i == 0 { name } else { "" }, v.as_bytes());
        }
    }

    pub fn int_attr(&mut self, name: &str, val: i32) {
        self.write_raw(TAG_INTEGER, name, &val.to_be_bytes());
    }

    pub fn int_list(&mut self, name: &str, vals: &[i32]) {
        for (i, v) in vals.iter().enumerate() {
            self.write_raw(TAG_INTEGER, if i == 0 { name } else { "" }, &v.to_be_bytes());
        }
    }

    pub fn enum_attr(&mut self, name: &str, val: i32) {
        self.write_raw(TAG_ENUM, name, &val.to_be_bytes());
    }

    pub fn enum_list(&mut self, name: &str, vals: &[i32]) {
        for (i, v) in vals.iter().enumerate() {
            self.write_raw(TAG_ENUM, if i == 0 { name } else { "" }, &v.to_be_bytes());
        }
    }

    pub fn bool_attr(&mut self, name: &str, val: bool) {
        self.write_raw(TAG_BOOLEAN, name, &[u8::from(val)]);
    }

    pub fn resolution_attr(&mut self, name: &str, x_dpi: i32, y_dpi: i32) {
        let mut v = [0u8; 9];
        v[0..4].copy_from_slice(&x_dpi.to_be_bytes());
        v[4..8].copy_from_slice(&y_dpi.to_be_bytes());
        v[8] = 3; // dots per inch
        self.write_raw(TAG_RESOLUTION, name, &v);
    }

    pub fn resolution_list(&mut self, name: &str, vals: &[(i32, i32)]) {
        for (i, &(x, y)) in vals.iter().enumerate() {
            self.resolution_attr(if i == 0 { name } else { "" }, x, y);
        }
    }

    pub fn range_attr(&mut self, name: &str, lower: i32, upper: i32) {
        let mut v = [0u8; 8];
        v[0..4].copy_from_slice(&lower.to_be_bytes());
        v[4..8].copy_from_slice(&upper.to_be_bytes());
        self.write_raw(TAG_RANGE, name, &v);
    }

    pub fn beg_collection(&mut self, name: &str) {
        self.write_raw(TAG_BEG_COLLECTION, name, &[]);
    }

    pub fn member_name(&mut self, member: &str) {
        self.write_raw(TAG_MEMBER_NAME, "", member.as_bytes());
    }

    pub fn member_int(&mut self, member: &str, val: i32) {
        self.member_name(member);
        self.write_raw(TAG_INTEGER, "", &val.to_be_bytes());
    }

    pub fn member_str(&mut self, member: &str, tag: u8, val: &str) {
        self.member_name(member);
        self.write_raw(tag, "", val.as_bytes());
    }

    pub fn end_collection(&mut self) {
        self.write_raw(TAG_END_COLLECTION, "", &[]);
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.buf.push(TAG_END);
        self.buf
    }
}

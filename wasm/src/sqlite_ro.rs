//! Pure-Rust read-only SQLite 3 table scanner + Amazon KDF fingerprint unwrapper.
//! Zero C/SQLite dependencies — compiles cleanly to wasm32-unknown-unknown.

use std::collections::HashMap;

const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";
const FINGERPRINT_OFFSET: usize = 1024;
const FINGERPRINT_RECORD_LEN: usize = 1024;
const DATA_BLOCK_LEN: usize = 1024 * 1024;
const FINGERPRINT_SIG: &[u8; 4] = b"\xfa\x50\x0a\x5f";

#[derive(Debug, Clone)]
pub enum SqlValue {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqlValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            SqlValue::Text(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            SqlValue::Int(v) => Some(*v),
            _ => None,
        }
    }

    pub fn into_bytes(self) -> Option<Vec<u8>> {
        match self {
            SqlValue::Blob(b) => Some(b),
            SqlValue::Text(s) => Some(s.into_bytes()),
            _ => None,
        }
    }
}

/// Remove Amazon KDF 1024-byte SQLite file fingerprint records inserted every 1 MiB.
pub fn unwrap_kdf_sqlite(raw: &[u8]) -> Vec<u8> {
    if raw.len() < FINGERPRINT_OFFSET + FINGERPRINT_RECORD_LEN
        || &raw[FINGERPRINT_OFFSET..FINGERPRINT_OFFSET + 4] != FINGERPRINT_SIG
    {
        return raw.to_vec();
    }
    let mut out = Vec::with_capacity(raw.len());
    out.extend_from_slice(&raw[..FINGERPRINT_OFFSET]);
    let mut pos = FINGERPRINT_OFFSET;
    while pos + FINGERPRINT_RECORD_LEN <= raw.len() && &raw[pos..pos + 4] == FINGERPRINT_SIG {
        pos += FINGERPRINT_RECORD_LEN;
        let next = (pos + DATA_BLOCK_LEN).min(raw.len());
        out.extend_from_slice(&raw[pos..next]);
        pos = next;
    }
    if pos < raw.len() {
        out.extend_from_slice(&raw[pos..]);
    }
    out
}

pub struct SqliteDb<'a> {
    data: &'a [u8],
    page_size: usize,
    usable_size: usize,
}

impl<'a> SqliteDb<'a> {
    pub fn open(data: &'a [u8]) -> Result<Self, String> {
        if data.len() < 100 || &data[..16] != SQLITE_MAGIC {
            return Err("Not a valid SQLite 3 database".to_string());
        }
        let raw_ps = u16::from_be_bytes([data[16], data[17]]) as usize;
        let page_size = if raw_ps == 1 { 65536 } else { raw_ps };
        if page_size < 512 || !page_size.is_power_of_two() {
            return Err(format!("Invalid SQLite page size: {page_size}"));
        }
        let reserved = data[20] as usize;
        let usable_size = page_size
            .checked_sub(reserved)
            .filter(|&u| u >= 480)
            .ok_or_else(|| "Invalid SQLite usable page size".to_string())?;
        Ok(Self {
            data,
            page_size,
            usable_size,
        })
    }

    fn page(&self, page_no: u32) -> Result<&'a [u8], String> {
        if page_no == 0 {
            return Err("SQLite page number 0".to_string());
        }
        let start = (page_no as usize - 1)
            .checked_mul(self.page_size)
            .ok_or_else(|| "Page offset overflow".to_string())?;
        let end = start + self.page_size;
        if end > self.data.len() {
            return Err(format!("Truncated SQLite page {page_no}"));
        }
        Ok(&self.data[start..end])
    }

    /// Map table name -> root page number from sqlite_master (page 1).
    pub fn table_roots(&self) -> Result<HashMap<String, u32>, String> {
        let rows = self.scan_table(1)?;
        let mut map = HashMap::new();
        for row in rows {
            if row.len() >= 4
                && row[0].as_str() == Some("table")
                && let (Some(name), Some(root)) = (row[1].as_str(), row[3].as_i64())
                && root > 0
            {
                map.insert(name.to_string(), root as u32);
            }
        }
        Ok(map)
    }

    /// Scan all rows of a rowid table B-tree rooted at `root_page`.
    pub fn scan_table(&self, root_page: u32) -> Result<Vec<Vec<SqlValue>>, String> {
        let mut out = Vec::new();
        self.walk_table_btree(root_page, 0, &mut out)?;
        Ok(out)
    }

    fn walk_table_btree(
        &self,
        page_no: u32,
        depth: usize,
        out: &mut Vec<Vec<SqlValue>>,
    ) -> Result<(), String> {
        if depth > 64 {
            return Err("SQLite B-tree depth exceeded".to_string());
        }
        let page = self.page(page_no)?;
        let hdr = if page_no == 1 { 100 } else { 0 };
        let page_type = page[hdr];
        let cell_count = u16::from_be_bytes([page[hdr + 3], page[hdr + 4]]) as usize;

        match page_type {
            0x05 => {
                // Interior table B-tree page
                let ptr_start = hdr + 12;
                for i in 0..cell_count {
                    let p_off = ptr_start + i * 2;
                    if p_off + 2 > page.len() {
                        return Err("Truncated B-tree cell pointer".to_string());
                    }
                    let cell_off = u16::from_be_bytes([page[p_off], page[p_off + 1]]) as usize;
                    if cell_off + 4 > page.len() {
                        return Err("Truncated interior B-tree cell".to_string());
                    }
                    let child = u32::from_be_bytes([
                        page[cell_off],
                        page[cell_off + 1],
                        page[cell_off + 2],
                        page[cell_off + 3],
                    ]);
                    self.walk_table_btree(child, depth + 1, out)?;
                }
                let right = u32::from_be_bytes([
                    page[hdr + 8],
                    page[hdr + 9],
                    page[hdr + 10],
                    page[hdr + 11],
                ]);
                self.walk_table_btree(right, depth + 1, out)?;
            }
            0x0d => {
                // Leaf table B-tree page
                let ptr_start = hdr + 8;
                let u = self.usable_size;
                let x = u - 35;
                let m = ((u - 12) * 32 / 255) - 23;
                for i in 0..cell_count {
                    let p_off = ptr_start + i * 2;
                    if p_off + 2 > page.len() {
                        return Err("Truncated leaf cell pointer".to_string());
                    }
                    let mut off = u16::from_be_bytes([page[p_off], page[p_off + 1]]) as usize;
                    let (payload_len_u64, n1) = read_varint(page, off)?;
                    off += n1;
                    let (_rowid, n2) = read_varint(page, off)?;
                    off += n2;
                    let p = payload_len_u64 as usize;
                    let payload = if p <= x {
                        if off + p > page.len() {
                            return Err("Truncated inline cell payload".to_string());
                        }
                        page[off..off + p].to_vec()
                    } else {
                        let k = m + ((p - m) % (u - 4));
                        let local = if k <= x { k } else { m };
                        if off + local + 4 > page.len() {
                            return Err("Truncated overflow cell header".to_string());
                        }
                        let mut buf = Vec::with_capacity(p);
                        buf.extend_from_slice(&page[off..off + local]);
                        let mut ov = u32::from_be_bytes([
                            page[off + local],
                            page[off + local + 1],
                            page[off + local + 2],
                            page[off + local + 3],
                        ]);
                        let mut hops = 0usize;
                        while buf.len() < p && ov != 0 {
                            hops += 1;
                            if hops > 65536 {
                                return Err("SQLite overflow chain loop".to_string());
                            }
                            let op = self.page(ov)?;
                            let next_ov = u32::from_be_bytes([op[0], op[1], op[2], op[3]]);
                            let take = (p - buf.len()).min(u - 4);
                            buf.extend_from_slice(&op[4..4 + take]);
                            ov = next_ov;
                        }
                        if buf.len() < p {
                            return Err("Truncated SQLite overflow chain".to_string());
                        }
                        buf
                    };
                    out.push(decode_record(&payload)?);
                }
            }
            other => {
                return Err(format!(
                    "Unsupported SQLite B-tree page type 0x{other:02x} on page {page_no}"
                ));
            }
        }
        Ok(())
    }
}

fn read_varint(buf: &[u8], start: usize) -> Result<(u64, usize), String> {
    let mut val: u64 = 0;
    for i in 0..9 {
        let b = *buf
            .get(start + i)
            .ok_or_else(|| "Truncated SQLite varint".to_string())?;
        if i == 8 {
            val = (val << 8) | (b as u64);
            return Ok((val, 9));
        }
        val = (val << 7) | ((b & 0x7f) as u64);
        if (b & 0x80) == 0 {
            return Ok((val, i + 1));
        }
    }
    unreachable!()
}

fn decode_record(payload: &[u8]) -> Result<Vec<SqlValue>, String> {
    let (hdr_len_u64, mut hdr_pos) = read_varint(payload, 0)?;
    let hdr_len = hdr_len_u64 as usize;
    if hdr_len > payload.len() {
        return Err("SQLite record header exceeds payload".to_string());
    }
    let mut serials = Vec::new();
    while hdr_pos < hdr_len {
        let (st, n) = read_varint(payload, hdr_pos)?;
        hdr_pos += n;
        serials.push(st);
    }

    let mut data_pos = hdr_len;
    let mut cols = Vec::with_capacity(serials.len());
    for st in serials {
        let val = match st {
            0 => SqlValue::Null,
            1 => {
                let b = *payload.get(data_pos).ok_or("Truncated i8")? as i8;
                data_pos += 1;
                SqlValue::Int(b as i64)
            }
            2 => {
                let slice = payload.get(data_pos..data_pos + 2).ok_or("Truncated i16")?;
                data_pos += 2;
                SqlValue::Int(i16::from_be_bytes([slice[0], slice[1]]) as i64)
            }
            3 => {
                let s = payload.get(data_pos..data_pos + 3).ok_or("Truncated i24")?;
                data_pos += 3;
                let sign = if (s[0] & 0x80) != 0 { 0xffu8 } else { 0x00u8 };
                SqlValue::Int(i32::from_be_bytes([sign, s[0], s[1], s[2]]) as i64)
            }
            4 => {
                let s = payload.get(data_pos..data_pos + 4).ok_or("Truncated i32")?;
                data_pos += 4;
                SqlValue::Int(i32::from_be_bytes([s[0], s[1], s[2], s[3]]) as i64)
            }
            5 => {
                let s = payload.get(data_pos..data_pos + 6).ok_or("Truncated i48")?;
                data_pos += 6;
                let sign = if (s[0] & 0x80) != 0 { 0xffu8 } else { 0x00u8 };
                SqlValue::Int(i64::from_be_bytes([
                    sign, sign, s[0], s[1], s[2], s[3], s[4], s[5],
                ]))
            }
            6 => {
                let s = payload.get(data_pos..data_pos + 8).ok_or("Truncated i64")?;
                data_pos += 8;
                SqlValue::Int(i64::from_be_bytes([
                    s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
                ]))
            }
            7 => {
                let s = payload.get(data_pos..data_pos + 8).ok_or("Truncated f64")?;
                data_pos += 8;
                SqlValue::Float(f64::from_be_bytes([
                    s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
                ]))
            }
            8 => SqlValue::Int(0),
            9 => SqlValue::Int(1),
            n if n >= 12 && n % 2 == 0 => {
                let len = ((n - 12) / 2) as usize;
                let s = payload.get(data_pos..data_pos + len).ok_or("Truncated blob")?;
                data_pos += len;
                SqlValue::Blob(s.to_vec())
            }
            n if n >= 13 && n % 2 == 1 => {
                let len = ((n - 13) / 2) as usize;
                let s = payload.get(data_pos..data_pos + len).ok_or("Truncated text")?;
                data_pos += len;
                SqlValue::Text(String::from_utf8_lossy(s).into_owned())
            }
            other => return Err(format!("Unsupported SQLite serial type {other}")),
        };
        cols.push(val);
    }
    Ok(cols)
}

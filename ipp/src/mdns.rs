//! Pure-Rust RFC 6762 / RFC 6763 mDNS + DNS-SD responder for AirPrint / IPP Everywhere.
//! Advertises `_ipp._tcp.local.` and `_universal._sub._ipp._tcp.local.` on UDP 5353.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

const MDNS_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const MDNS_PORT: u16 = 5353;

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
const TYPE_ANY: u16 = 255;

const CLASS_IN: u16 = 1;
const CLASS_IN_FLUSH: u16 = 0x8001;

pub struct MdnsConfig {
    pub instance_name: String, // e.g. "Kindle Scribe"
    pub hostname: String,      // e.g. "kindle-scribe.local"
    pub port: u16,
    pub uuid: String,
}

fn detect_local_ipv4() -> Option<Ipv4Addr> {
    // Non-sending UDP connect lets the kernel select the preferred outbound IPv4 (wlan0).
    for target in ["192.168.1.1:53", "10.0.0.1:53", "1.1.1.1:53"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
            && sock.connect(target).is_ok()
            && let Ok(std::net::SocketAddr::V4(addr)) = sock.local_addr()
            && !addr.ip().is_loopback()
            && !addr.ip().is_unspecified()
        {
            return Some(*addr.ip());
        }
    }
    None
}

fn push_dns_name(buf: &mut Vec<u8>, name: &str) {
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() {
            continue;
        }
        let b = label.as_bytes();
        let len = b.len().min(63);
        buf.push(len as u8);
        buf.extend_from_slice(&b[..len]);
    }
    buf.push(0);
}

fn push_rr(buf: &mut Vec<u8>, name: &str, rtype: u16, class: u16, ttl: u32, rdata: &[u8]) {
    push_dns_name(buf, name);
    buf.extend_from_slice(&rtype.to_be_bytes());
    buf.extend_from_slice(&class.to_be_bytes());
    buf.extend_from_slice(&ttl.to_be_bytes());
    buf.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    buf.extend_from_slice(rdata);
}

fn build_txt_rdata(entries: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for e in entries {
        let b = e.as_bytes();
        let len = b.len().min(255);
        out.push(len as u8);
        out.extend_from_slice(&b[..len]);
    }
    out
}

fn build_announcement(cfg: &MdnsConfig, ip: Ipv4Addr) -> Vec<u8> {
    let service = "_ipp._tcp.local";
    let sub_service = "_universal._sub._ipp._tcp.local";
    let meta_service = "_services._dns-sd._udp.local";
    let full_instance = format!("{}.{service}", cfg.instance_name);

    let mut pkt = Vec::with_capacity(512);
    // DNS Header: ID=0, Flags=0x8400 (Response + Authoritative), QD=0, AN=6, NS=0, AR=0
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0x8400u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&6u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());

    // 1. PTR _services._dns-sd._udp.local -> _ipp._tcp.local
    let mut rdata = Vec::new();
    push_dns_name(&mut rdata, service);
    push_rr(&mut pkt, meta_service, TYPE_PTR, CLASS_IN, 120, &rdata);

    // 2. PTR _ipp._tcp.local -> Kindle Scribe._ipp._tcp.local
    rdata.clear();
    push_dns_name(&mut rdata, &full_instance);
    push_rr(&mut pkt, service, TYPE_PTR, CLASS_IN, 120, &rdata);

    // 3. PTR _universal._sub._ipp._tcp.local -> Kindle Scribe._ipp._tcp.local (AirPrint)
    push_rr(&mut pkt, sub_service, TYPE_PTR, CLASS_IN, 120, &rdata);

    // 4. SRV Kindle Scribe._ipp._tcp.local -> port + hostname
    let mut srv = Vec::new();
    srv.extend_from_slice(&0u16.to_be_bytes()); // priority
    srv.extend_from_slice(&0u16.to_be_bytes()); // weight
    srv.extend_from_slice(&cfg.port.to_be_bytes());
    push_dns_name(&mut srv, &cfg.hostname);
    push_rr(&mut pkt, &full_instance, TYPE_SRV, CLASS_IN_FLUSH, 120, &srv);

    // 5. TXT Kindle Scribe._ipp._tcp.local
    let txt_entries = vec![
        "txtvers=1".to_string(),
        "qtotal=1".to_string(),
        "rp=ipp/print".to_string(),
        format!("ty={}", cfg.instance_name),
        "note=Kindle Scribe".to_string(),
        "pdl=application/pdf".to_string(),
        "URF=V1.4,W8,SRGB24,RS300,CP1".to_string(),
        "Color=T".to_string(),
        "Duplex=F".to_string(),
        "PaperMax=legal-A4".to_string(),
        "air=none".to_string(),
        "TLS=0".to_string(),
        format!("UUID={}", cfg.uuid),
        format!("product=({})", cfg.instance_name),
    ];
    let txt = build_txt_rdata(&txt_entries);
    push_rr(&mut pkt, &full_instance, TYPE_TXT, CLASS_IN_FLUSH, 120, &txt);

    // 6. A kindle-scribe.local -> ip
    push_rr(&mut pkt, &cfg.hostname, TYPE_A, CLASS_IN_FLUSH, 120, &ip.octets());

    pkt
}

fn parse_question_names(pkt: &[u8]) -> Vec<(String, u16, bool)> {
    if pkt.len() < 12 {
        return Vec::new();
    }
    let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
    if (flags & 0x8000) != 0 {
        // Ignore responses
        return Vec::new();
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let mut pos = 12usize;
    let mut out = Vec::new();
    for _ in 0..qdcount.min(32) {
        let mut labels = Vec::new();
        let mut jumps = 0;
        let mut cur = pos;
        let mut advanced = false;
        while cur < pkt.len() && jumps < 16 {
            let len = pkt[cur];
            if len == 0 {
                if !advanced {
                    pos = cur + 1;
                }
                break;
            }
            if (len & 0xC0) == 0xC0 {
                if cur + 1 >= pkt.len() {
                    return out;
                }
                let ptr = (((len & 0x3F) as usize) << 8) | (pkt[cur + 1] as usize);
                if !advanced {
                    pos = cur + 2;
                    advanced = true;
                }
                cur = ptr;
                jumps += 1;
                continue;
            }
            let l = len as usize;
            if cur + 1 + l > pkt.len() {
                return out;
            }
            labels.push(String::from_utf8_lossy(&pkt[cur + 1..cur + 1 + l]).to_ascii_lowercase());
            cur += 1 + l;
        }
        if pos + 4 > pkt.len() {
            break;
        }
        let qtype = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        let qclass = u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]);
        let want_unicast = (qclass & 0x8000) != 0;
        pos += 4;
        out.push((labels.join("."), qtype, want_unicast));
    }
    out
}

pub fn run_mdns_loop(cfg: MdnsConfig) {
    let sock = match UdpSocket::bind(("0.0.0.0", MDNS_PORT)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[kindle-ipp] mDNS bind :{MDNS_PORT} skipped ({e}); direct IPP still active");
            return;
        }
    };
    let join_ip = detect_local_ipv4().unwrap_or(Ipv4Addr::UNSPECIFIED);
    let _ = sock.join_multicast_v4(&MDNS_ADDR, &join_ip);
    let _ = sock.set_multicast_ttl_v4(255);
    let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
    eprintln!(
        "[kindle-ipp] mDNS active for \"{}\" ({join_ip}:{})",
        cfg.instance_name, cfg.port
    );

    let dest = SocketAddrV4::new(MDNS_ADDR, MDNS_PORT);
    let mut last_announce = Instant::now() - Duration::from_secs(120);
    let mut buf = [0u8; 4096];

    let full_instance_lower = format!("{}._ipp._tcp.local", cfg.instance_name).to_ascii_lowercase();
    let host_lower = cfg.hostname.to_ascii_lowercase();

    loop {
        if last_announce.elapsed() >= Duration::from_secs(45) {
            if let Some(ip) = detect_local_ipv4() {
                let pkt = build_announcement(&cfg, ip);
                let _ = sock.send_to(&pkt, dest);
            }
            last_announce = Instant::now();
        }

        if let Ok((n, src)) = sock.recv_from(&mut buf) {
            let questions = parse_question_names(&buf[..n]);
            let mut matched = false;
            let mut want_unicast = src.port() != MDNS_PORT;
            for (qname, qtype, qu) in &questions {
                let type_ok = matches!(*qtype, TYPE_PTR | TYPE_SRV | TYPE_TXT | TYPE_A | TYPE_ANY);
                if type_ok
                    && (qname == "_ipp._tcp.local"
                        || qname == "_universal._sub._ipp._tcp.local"
                        || qname == "_services._dns-sd._udp.local"
                        || qname == &full_instance_lower
                        || qname == &host_lower)
                {
                    matched = true;
                    if *qu {
                        want_unicast = true;
                    }
                }
            }
            if matched && let Some(ip) = detect_local_ipv4() {
                let pkt = build_announcement(&cfg, ip);
                if want_unicast {
                    let _ = sock.send_to(&pkt, src);
                }
                let _ = sock.send_to(&pkt, dest);
            }
        }
    }
}

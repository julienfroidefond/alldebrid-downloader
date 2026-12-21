//! Parsing pur des liens magnet et des infohash BitTorrent (hex / base32).

#[derive(Clone, Debug, Default)]
pub(crate) struct ParsedMagnet {
    pub(crate) hash: String,
    pub(crate) name: Option<String>,
    pub(crate) tracker: String,
}

fn base32_to_hex(s: &str) -> Option<String> {
    const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    let mut out: Vec<u8> = Vec::new();
    for c in s.chars() {
        let idx = ALPHABET.find(c.to_ascii_uppercase())? as u32;
        buf = (buf << 5) | idx;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    if out.len() == 20 {
        Some(out.iter().map(|b| format!("{b:02x}")).collect())
    } else {
        None
    }
}

fn normalize_btih(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit()) {
        return Some(s.to_ascii_lowercase());
    }
    if s.len() == 32 {
        return base32_to_hex(s);
    }
    None
}

fn parse_magnet(input: &str) -> Option<ParsedMagnet> {
    let s = input.trim();
    if !s.to_ascii_lowercase().starts_with("magnet:") {
        return None;
    }
    let url = url::Url::parse(s).ok()?;
    let mut hash: Option<String> = None;
    let mut name: Option<String> = None;
    let mut tracker = String::new();
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "xt" => {
                let value = v.as_ref();
                let lower = value.to_ascii_lowercase();
                if lower.starts_with("urn:btih:") {
                    hash = normalize_btih(&value[9..]);
                }
            }
            "dn" => {
                if name.is_none() && !v.trim().is_empty() {
                    name = Some(v.trim().to_string());
                }
            }
            "tr" if tracker.is_empty() && !v.trim().is_empty() => {
                tracker = v.trim().to_string();
            }
            _ => {}
        }
    }
    hash.map(|h| ParsedMagnet {
        hash: h,
        name,
        tracker,
    })
}

/// Accepte un lien magnet ou un infohash brut (40 hex / 32 base32).
pub(crate) fn normalize_magnet(input: &str) -> Option<(String, ParsedMagnet)> {
    let s = input.trim();
    if s.to_ascii_lowercase().starts_with("magnet:") {
        let parsed = parse_magnet(s)?;
        return Some((s.to_string(), parsed));
    }
    let h = normalize_btih(s)?;
    let magnet = format!("magnet:?xt=urn:btih:{h}");
    let parsed = parse_magnet(&magnet)?;
    Some((magnet, parsed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_and_base32_magnets() {
        let hex = "842783E3005495D5D1637F5364B59343C7844707";
        let (magnet, parsed) = normalize_magnet(hex).unwrap();
        assert_eq!(parsed.hash, hex.to_lowercase());
        assert!(magnet.starts_with("magnet:?xt=urn:btih:"));

        // Même hash encodé en base32 (32 caractères)
        let b32 = "QQTYHYYAKSK5LULDP5JWJNMTIPDYIRYH";
        let parsed_b32 = parse_magnet(&format!(
            "magnet:?xt=urn:btih:{b32}&dn=Test&tr=udp%3A%2F%2Ftracker.example%3A80"
        ))
        .unwrap();
        assert_eq!(parsed_b32.hash, hex.to_lowercase());
        assert_eq!(parsed_b32.name.as_deref(), Some("Test"));
        assert_eq!(parsed_b32.tracker, "udp://tracker.example:80");
    }

    #[test]
    fn rejects_invalid_magnets() {
        assert!(parse_magnet("http://example.com").is_none());
        assert!(normalize_magnet("not-a-hash").is_none());
        assert!(parse_magnet("magnet:?xt=urn:btih:zzzz").is_none());
    }
}

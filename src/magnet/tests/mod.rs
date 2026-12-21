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

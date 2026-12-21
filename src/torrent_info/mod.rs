//! Calcul local de l'info-hash BitTorrent v1 (SHA-1 du dictionnaire `info`
//! bencodé) d'un fichier .torrent.

/// Chaîne bencodée `<longueur>:<octets>` commençant à `i` : (début, longueur).
fn string_at(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let colon = b.get(i..)?.iter().position(|&c| c == b':')?;
    let digits = &b[i..i + colon];
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let len: usize = std::str::from_utf8(digits).ok()?.parse().ok()?;
    let start = i + colon + 1;
    (start.checked_add(len)? <= b.len()).then_some((start, len))
}

/// Fin (exclue) de la valeur bencodée commençant à `i`.
fn skip(b: &[u8], i: usize, depth: usize) -> Option<usize> {
    if depth > 64 {
        return None;
    }
    match *b.get(i)? {
        b'i' => Some(i + b.get(i..)?.iter().position(|&c| c == b'e')? + 1),
        b'l' | b'd' => {
            let mut j = i + 1;
            while *b.get(j)? != b'e' {
                j = skip(b, j, depth + 1)?;
            }
            Some(j + 1)
        }
        b'0'..=b'9' => string_at(b, i).map(|(start, len)| start + len),
        _ => None,
    }
}

/// Info-hash hexadécimal (minuscules), ou `None` si le fichier est illisible.
pub fn info_hash(b: &[u8]) -> Option<String> {
    if b.first() != Some(&b'd') {
        return None;
    }
    let mut j = 1;
    while *b.get(j)? != b'e' {
        let (key_start, key_len) = string_at(b, j)?;
        let value_start = key_start + key_len;
        let value_end = skip(b, value_start, 0)?;
        if &b[key_start..value_start] == b"info" {
            if b.get(value_start) != Some(&b'd') {
                return None;
            }
            let digest = sha1(&b[value_start..value_end]);
            return Some(digest.iter().map(|x| format!("{x:02x}")).collect());
        }
        j = value_end;
    }
    None
}

/// SHA-1 (FIPS 180-4), suffisant pour l'identification des torrents.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for (slot, word) in w.iter_mut().zip(chunk.chunks(4)) {
            *slot = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        for (hv, v) in h.iter_mut().zip([a, b, c, d, e]) {
            *hv = hv.wrapping_add(v);
        }
    }
    let mut out = [0u8; 20];
    for (dst, v) in out.chunks_mut(4).zip(h) {
        dst.copy_from_slice(&v.to_be_bytes());
    }
    out
}

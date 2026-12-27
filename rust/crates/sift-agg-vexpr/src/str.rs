//! Pure-Rust UTF-8 character count and URL host extraction (`sift-agg-vexpr`).

/// Counts UTF-8 characters (bytes that are not continuation bytes `10xxxxxx`),
/// matching `sift_vx_utf8_len` in `src/agg/expr/str.c`.
#[inline]
pub fn utf8_char_len(bytes: &[u8]) -> usize {
    let mut chunks = bytes.chunks_exact(8);
    let mut cont = 0usize;
    for c in &mut chunks {
        let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        if (w & 0x8080_8080_8080_8080) != 0 {
            cont += (w & !(w << 1) & 0x8080_8080_8080_8080).count_ones() as usize;
        }
    }
    cont += chunks
        .remainder()
        .iter()
        .filter(|&&b| (b & 0xC0) == 0x80)
        .count();
    bytes.len() - cont
}

/// Extracts URL host matching `regexp_replace(c, '^https?://(?:www\.)?([^/]+)/.*$', '\1')`
/// (`sift_vx_url_host` in `src/agg/expr/str.c`).
///
/// Returns `(result_slice, matched)`. When the input does not match, returns `(bytes, false)`.
pub fn url_host(bytes: &[u8]) -> (&[u8], bool) {
    let off = if bytes.starts_with(b"http://") {
        7
    } else if bytes.starts_with(b"https://") {
        8
    } else {
        return (bytes, false);
    };
    let rest = &bytes[off..];
    let Some(slash) = rest.iter().position(|&b| b == b'/') else {
        return (bytes, false);
    };
    if slash == 0 {
        return (bytes, false);
    }
    if slash > 4 && rest.starts_with(b"www.") {
        (&rest[4..slash], true)
    } else {
        (&rest[..slash], true)
    }
}

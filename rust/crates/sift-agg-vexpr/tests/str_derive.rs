use sift_abi::hash::splitmix64;
use sift_agg_vexpr::{url_host, utf8_char_len};

const SEEDS: &[&[u8]] = &[
    b"",
    b"a",
    b"ab",
    b"\xc3\xa9",
    b"\xe6\x97\xa5\xe6\x9c\xac\xe8\xaa\x9e",
    b"\xf0\x9f\x98\x80x",
    b"http://example.com/",
    b"https://www.example.com/a/b?x=1",
    b"http://www./x",
    b"http://www.a/x",
    b"http:///x",
    b"http://host",
    b"https://h/",
    b"http://www.www.x/y",
    b"ftp://x/y",
    b"HTTP://X/Y",
    b" http://x/",
    b"http://a.b/c/d/e",
    b"https://www.\xe6\x97\xa5\xe6\x9c\xac.jp/\xe3\x83\x91\xe3\x82\xb9",
    b"http://x\ny/z\n",
    b"https://",
    b"http://",
    b"http://w/",
    b"http://www.w/",
    b"https://abcdefghijklmnopqrstuvwxyz0123456789.example.org/path",
];

const PIECES: &[&[u8]] = &[
    b"http://",
    b"https://",
    b"www.",
    b"/",
    b".",
    b"x",
    b"ab",
    b"com",
    b"\xc3\xa9",
    b"\xe6\x97\xa5",
    b"\xf0\x9f\x98\x80",
    b"?",
    b"=",
    b"wwww",
    b" ",
];

fn ref_after_www(p: &[u8], at: usize) -> Option<&[u8]> {
    let q = p[at..].iter().position(|&b| b == b'/')?;
    (q > 0).then_some(&p[at..at + q])
}

fn ref_host(p: &[u8]) -> (&[u8], bool) {
    let at = if p.starts_with(b"http://") {
        7
    } else if p.starts_with(b"https://") {
        8
    } else {
        return (p, false);
    };
    let www = p[at..].starts_with(b"www.");
    if www && let Some(h) = ref_after_www(p, at + 4) {
        return (h, true);
    }
    match ref_after_www(p, at) {
        Some(h) => (h, true),
        None => (p, false),
    }
}

fn ref_chars(p: &[u8]) -> usize {
    p.iter().filter(|&&b| (b & 0xC0) != 0x80).count()
}

fn sample_text(i: usize) -> Vec<u8> {
    if i < SEEDS.len() {
        return SEEDS[i].to_vec();
    }
    let h = splitmix64((i as u64) * 31 + 97);
    let mut out = Vec::new();
    for k in 0..(h % 9) {
        let p = PIECES[((h >> (8 + 4 * k)) as usize) % PIECES.len()];
        if out.len() + p.len() >= 330 {
            break;
        }
        out.extend_from_slice(p);
    }
    out
}

#[test]
fn utf8_len_and_url_host_match_reference_on_seeds_and_random_shapes() {
    for i in 0..512 {
        let text = sample_text(i);
        assert_eq!(utf8_char_len(&text), ref_chars(&text), "utf8_char_len case {i}");
        assert_eq!(url_host(&text), ref_host(&text), "url_host case {i}");
    }
}

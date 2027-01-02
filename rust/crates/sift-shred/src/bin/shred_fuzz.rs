#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use sift_shred::{
    DynBuilder, DynConfig, JsonbContainer, LikeNeedle, ShredDec, ShredType, SpecLimits, int_fits,
    parse_spec_with_limits,
};

const SEEDS: &[(&str, &str)] = &[
    ("a.b int4, a.c int4, d int4, e.f int4", r#"{"a":{"b":1},"d":null,"e":"x"}"#),
    ("a[] int4", r#"{"a":[1,2,3,null,"x",4.5,{"y":1},[1]]}"#),
    ("a[] int4", r#"{"a":[]}"#),
    (
        "items[]{category text, kind text, qty int4}",
        r#"{"items":[{"category":"x","kind":"p","qty":1},{"category":"x","kind":"q"},5,null,[1],{}]}"#,
    ),
    (
        "items[]{category text, sku text, qty int4, price float4}, notes[]{type text}",
        r#"{"items":[{"category":"c","sku":"s1","qty":3,"price":9.5},{"sku":"s2","price":-0.25}],"notes":[{"type":"t"},{}]}"#,
    ),
    (
        "m.* float8, n.*{x int4, y[] text}",
        r#"{"m":{"a":1.5,"b":2,"c":"z"},"n":{"k1":{"x":1,"y":["p","q"]},"k2":{"x":2}}}"#,
    ),
    (
        "a int2, b int8, c bool, d text(4), e float8, f float4",
        r#"{"a":70000,"b":9223372036854775807,"c":true,"d":"abcdefgh","e":1.7976931348623157,"f":3.5}"#,
    ),
    ("a int8", r#"{"a":123456789012345678901234567890}"#),
    ("m[][] float4, t[] text(64)", r#"{"m":[[1,2],[3],[]],"t":["a","b"]}"#),
    (
        "a[]{b[]{c int4, d text}, e float8}, f int8",
        r#"{"a":[{"b":[{"c":1,"d":"x"},{"c":2}],"e":0.5},{"b":[]},{"e":3}],"f":7}"#,
    ),
    ("a.*.* int4", r#"{"a":{"x":{"p":1,"q":2},"y":{"p":3}}}"#),
    (r#" "a.b" -> "c d" text ,"say ""hi""" int4"#, r#"{"a.b":{"c d":"v"},"say \"hi\"":4}"#),
    ("naïve int4, ключ text", r#"{"naïve":1,"ключ":"значение"}"#),
    ("a text", r#"{"a":"\u00e9\n\"q\""}"#),
    ("x int4", "[1,2,3]"),
    ("x int4", "5"),
    ("a[] int4, b.* text", r#"{"a":[1,2,3,4,5,6,7,8,9,10],"b":{"k1":"v","k2":"w","k3":"u","k4":"t","k5":"s"}}"#),
];

const MAX_DEPTH: usize = 100;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

struct JsonWalk<'a> {
    s: &'a [u8],
    pos: usize,
    depth: usize,
    dyn_b: DynBuilder,
}

impl<'a> JsonWalk<'a> {
    fn ws(&mut self) {
        while let Some(&b) = self.s.get(self.pos) {
            if matches!(b, b' ' | b'\n' | b'\t' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn read_string(&mut self) -> Option<Vec<u8>> {
        if self.s.get(self.pos) != Some(&b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        while let Some(&b) = self.s.get(self.pos) {
            self.pos += 1;
            if b == b'"' {
                return Some(out);
            }
            if b == b'\\' {
                let Some(&esc) = self.s.get(self.pos) else { return None };
                self.pos += 1;
                out.push(match esc {
                    b'n' => b'\n',
                    b't' => b'\t',
                    other => other,
                });
            } else {
                out.push(b);
            }
        }
        None
    }

    fn literal(&mut self, word: &[u8]) -> bool {
        if self.s[self.pos..].starts_with(word) {
            self.pos += word.len();
            true
        } else {
            false
        }
    }

    fn parse_number(&mut self, key: &[u8]) -> bool {
        let start = self.pos;
        if self.s.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        if !self.s.get(self.pos).is_some_and(u8::is_ascii_digit) {
            return false;
        }
        while self.s.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
        }
        if self.s.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            while self.s.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
        }
        let plain = !matches!(self.s.get(self.pos), Some(b'e' | b'E'));
        while self.s.get(self.pos).is_some_and(|b| matches!(b, b'e' | b'E' | b'+' | b'-' | b'0'..=b'9')) {
            self.pos += 1;
        }
        let raw = &self.s[start..self.pos];
        if plain && let Some(dec) = ShredDec::parse(raw) {
            if let Some(mag) = dec.to_integral_mag() {
                for ty in [ShredType::Int2, ShredType::Int4, ShredType::Int8] {
                    let _ = int_fits(ty, raw.first() == Some(&b'-'), mag);
                }
                if let Some(v) = int_fits(ShredType::Int8, raw.first() == Some(&b'-'), mag) {
                    self.dyn_b.put_i64(key, v);
                }
            } else if let Some(f) = dec.to_float(raw, false) {
                let _ = dec.to_float(raw, true);
                self.dyn_b.put_f64(key, f);
            }
        } else {
            self.dyn_b.put_null(key);
        }
        true
    }

    fn parse_value(&mut self, key: &[u8]) -> bool {
        self.ws();
        if self.depth > MAX_DEPTH {
            return false;
        }
        let Some(&b) = self.s.get(self.pos) else { return false };
        match b {
            b'{' => {
                self.pos += 1;
                self.depth += 1;
                self.ws();
                if self.s.get(self.pos) == Some(&b'}') {
                    self.pos += 1;
                    self.depth -= 1;
                    return true;
                }
                let ok = loop {
                    let Some(k) = self.read_string() else { break false };
                    self.ws();
                    if self.s.get(self.pos) != Some(&b':') {
                        break false;
                    }
                    self.pos += 1;
                    if !self.parse_value(&k) {
                        break false;
                    }
                    self.ws();
                    match self.s.get(self.pos) {
                        Some(b',') => {
                            self.pos += 1;
                            self.ws();
                        }
                        Some(b'}') => {
                            self.pos += 1;
                            break true;
                        }
                        _ => break false,
                    }
                };
                self.depth -= 1;
                ok
            }
            b'[' => {
                self.pos += 1;
                self.depth += 1;
                self.ws();
                if self.s.get(self.pos) == Some(&b']') {
                    self.pos += 1;
                    self.depth -= 1;
                    return true;
                }
                let ok = loop {
                    if !self.parse_value(key) {
                        break false;
                    }
                    self.ws();
                    match self.s.get(self.pos) {
                        Some(b',') => {
                            self.pos += 1;
                            self.ws();
                        }
                        Some(b']') => {
                            self.pos += 1;
                            break true;
                        }
                        _ => break false,
                    }
                };
                self.depth -= 1;
                ok
            }
            b'"' => {
                let Some(val) = self.read_string() else { return false };
                let _ = LikeNeedle::new(&val, true);
                self.dyn_b.put_str(key, &val);
                true
            }
            b't' if self.literal(b"true") => {
                self.dyn_b.put_bool(key, true);
                true
            }
            b'f' if self.literal(b"false") => {
                self.dyn_b.put_bool(key, false);
                true
            }
            b'n' if self.literal(b"null") => {
                self.dyn_b.put_null(key);
                true
            }
            _ => self.parse_number(key),
        }
    }
}

fn spec_roundtrip(text: &str, one_level: bool) {
    let Ok(spec) = parse_spec_with_limits(text, one_level, SpecLimits::default()) else { return };
    let canon = spec.deparse();
    let again = parse_spec_with_limits(canon, one_level, SpecLimits::default()).expect("canonical spec must reparse");
    assert_eq!(canon, again.deparse(), "deparse is not a fixed point");
    assert_eq!(spec.fingerprint, again.fingerprint, "fingerprint changed on reparse");
}

fn check_one(data: &[u8]) {
    if data.len() < 4 {
        return;
    }
    let flags = data[0];
    let slen = (u16::from_ne_bytes([data[1], data[2]]) as usize).min(data.len() - 3);
    let spec_bytes = &data[3..3 + slen];
    if !spec_bytes.contains(&0)
        && let Ok(spec_text) = std::str::from_utf8(spec_bytes)
    {
        spec_roundtrip(spec_text, false);
        let _ = parse_spec_with_limits(spec_text, true, SpecLimits::default());
    }
    if flags & 0x80 != 0 {
        return;
    }
    let json = &data[3 + slen..];
    let mut walk = JsonWalk { s: json, pos: 0, depth: 0, dyn_b: DynBuilder::new(DynConfig::default()) };
    walk.dyn_b.begin_row();
    let _ = walk.parse_value(b"");
    walk.dyn_b.end_row();
    let _ = walk.dyn_b.finish();
    if let Ok(jb) = JsonbContainer::parse(json) {
        let _ = jb.validate(MAX_DEPTH);
    }
}

fn gen_seeds(dir: &Path) {
    fs::create_dir_all(dir).expect("create seed dir");
    for (i, &(spec, json)) in SEEDS.iter().enumerate() {
        for f in 0..4u8 {
            let flags = match f {
                0 => 0,
                1 => 1,
                2 => 0x1c,
                _ => 0x80,
            };
            let slen = spec.len() as u16;
            let mut out = Vec::with_capacity(3 + spec.len() + json.len());
            out.push(flags);
            out.extend_from_slice(&slen.to_ne_bytes());
            out.extend_from_slice(spec.as_bytes());
            out.extend_from_slice(json.as_bytes());
            fs::write(dir.join(format!("shred-{i}-{f}")), out).expect("write seed");
        }
    }
}

fn mutate(buf: &mut Vec<u8>, rng: &mut Rng, max_len: usize) {
    for _ in 0..(1 + rng.below(4)) {
        let len = buf.len();
        match rng.below(6) {
            0 if len > 0 => {
                let i = rng.below(len as u64) as usize;
                buf[i] ^= 1u8 << rng.below(8);
            }
            1 if len > 0 => {
                let i = rng.below(len as u64) as usize;
                buf[i] = rng.next() as u8;
            }
            2 if len > 1 => {
                let i = rng.below(len as u64) as usize;
                let d = (1 + rng.below((len / 2 + 1) as u64) as usize).min(len - i);
                buf.drain(i..i + d);
            }
            3 if len + 8 <= max_len => {
                let extra = 1 + rng.below(8) as usize;
                let i = if len == 0 { 0 } else { rng.below(len as u64) as usize };
                for _ in 0..extra {
                    buf.insert(i, rng.next() as u8);
                }
            }
            4 if len > 1 => buf.truncate(1 + rng.below(len as u64) as usize),
            _ if len + 8 <= max_len => buf.resize(len + 8, 0),
            _ => {}
        }
    }
}

fn main() -> ExitCode {
    if let Some(dir) = env::var_os("FZ_GEN") {
        gen_seeds(Path::new(&dir));
        return ExitCode::SUCCESS;
    }
    let mut max_time = Duration::ZERO;
    let mut max_runs: Option<u64> = None;
    let mut max_len = 1usize << 16;
    let mut seed = 88_172_645_463_325_252u64;
    let mut corpus: Vec<Vec<u8>> = Vec::new();
    let mut saw_dir = false;

    for arg in env::args().skip(1) {
        if let Some(v) = arg.strip_prefix("-max_total_time=") {
            max_time = Duration::from_secs(v.parse().unwrap_or(0));
        } else if let Some(v) = arg.strip_prefix("-runs=") {
            max_runs = v.parse().ok();
        } else if let Some(v) = arg.strip_prefix("-seed=") {
            seed ^= v.parse::<u64>().unwrap_or(0).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        } else if let Some(v) = arg.strip_prefix("-max_len=") {
            max_len = v.parse().unwrap_or(max_len);
        } else if arg.starts_with('-') {
            continue;
        } else {
            let p = Path::new(&arg);
            if p.is_dir() {
                saw_dir = true;
                if let Ok(rd) = fs::read_dir(p) {
                    for ent in rd.flatten() {
                        if let Ok(mut bytes) = fs::read(ent.path()) {
                            bytes.truncate(max_len);
                            corpus.push(bytes);
                        }
                    }
                }
            } else {
                let bytes = match fs::read(p) {
                    Ok(b) => b,
                    Err(e) => {
                        eprintln!("cannot read {arg}: {e}");
                        return ExitCode::from(2);
                    }
                };
                check_one(&bytes);
                eprintln!("Executed {arg}");
                if !saw_dir {
                    return ExitCode::SUCCESS;
                }
            }
        }
    }

    if corpus.is_empty() {
        corpus.push(vec![0; 8]);
    }
    let mut runs = 0u64;
    for inp in &corpus {
        check_one(inp);
        runs += 1;
    }
    if !saw_dir && max_runs.is_none() && max_time.is_zero() {
        return ExitCode::SUCCESS;
    }
    let start = Instant::now();
    let mut rng = Rng(seed.max(1));
    let mut buf = Vec::with_capacity(max_len + 16);
    while max_runs.is_none_or(|m| runs < m) {
        if !max_time.is_zero() && start.elapsed() >= max_time {
            break;
        }
        if max_runs.is_none() && max_time.is_zero() && runs >= 100_000 {
            break;
        }
        let base = &corpus[rng.below(corpus.len() as u64) as usize];
        buf.clear();
        buf.extend_from_slice(&base[..base.len().min(max_len)]);
        mutate(&mut buf, &mut rng, max_len);
        check_one(&buf);
        runs += 1;
    }
    eprintln!("Done {runs} runs, corpus {}", corpus.len());
    ExitCode::SUCCESS
}

//! Compression policy parser, canonical formatting, and scan cost model
//! mirroring `src/col/codec/policy.c` and `src/col/codec/write.c`.

use std::collections::HashMap;

use sift_host::SiftError;

use crate::CcTag;

/// General-purpose compression algorithm IDs stored in WRAP (`0xC5`) and
/// string-list (`0xC6`) headers (`SIFT_CC_ALG_*`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum CcAlg {
    None = 0,
    Lz4 = 1,
    Zstd = 2,
    ZstdDict = 3,
    Auto = 0xFF,
}

impl CcAlg {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::Lz4),
            2 => Some(Self::Zstd),
            3 => Some(Self::ZstdDict),
            0xFF => Some(Self::Auto),
            _ => None,
        }
    }
}

/// Top-level compression policy mode (`SiftCcMode`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum CcMode {
    /// Lightweight cascade + cost-rule general-purpose wrapper.
    Auto = 0,
    /// Natural-width FORBYTE only, no wrapper.
    None = 1,
    /// Lightweight cascade + explicit algorithm on streams that shrink by `CC_MIN_GAIN`.
    Layer = 2,
}

/// Cost-rule constants matching `src/col/codec/codec.h`.
pub const CC_NS_LZ4: f64 = 0.25;
pub const CC_NS_ZSTD: f64 = 0.70;
pub const CC_RHO_HOT: f64 = 1.0;
pub const CC_RHO_COLD: f64 = 0.15;
pub const CC_MIN_GAIN: f64 = 0.03;
pub const CC_MIN_WRAP: usize = 128;

pub const CC_IPB_KERNEL: f64 = 1.8;
pub const CC_IPB_LZ4: f64 = 0.5;
pub const CC_IPC_LZ4: f64 = 5.5;
pub const CC_IPC_ZSTD: f64 = 45.0;
pub const CC_SCAN_R: f64 = 1.0;

pub const CC_ZSTD_MIN_RAW: usize = 32_768;
pub const CC_ZSTD_PCT: usize = 75;
pub const CC_ZSTD_SMALL_PCT: usize = 50;

/// Bitmask helper for `CcPolicy::encs`.
#[inline]
pub const fn cc_tag_bit(tag: CcTag) -> u16 {
    1u16 << (tag as u8)
}

/// Column compression policy (`SiftCcPolicy`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CcPolicy {
    pub mode: CcMode,
    pub alg: CcAlg,
    /// Algorithm level, `0` = algorithm default (lz4: 1, zstd: 3).
    pub level: u8,
    /// When true, only encodings whose bit is set in `encs` (plus CONST and FORBYTE) are allowed.
    pub explicit_encs: bool,
    /// Bitmask `(1 << tag)` of allowed lightweight encodings when `explicit_encs` is true.
    pub encs: u16,
    /// Prefer LZ4 over zstd unless zstd shrinks past `CC_ZSTD_PCT` / `CC_ZSTD_SMALL_PCT`.
    pub fast_decode: bool,
}

impl Default for CcPolicy {
    #[inline]
    fn default() -> Self {
        Self::auto()
    }
}

impl CcPolicy {
    #[inline]
    pub const fn auto() -> Self {
        Self {
            mode: CcMode::Auto,
            alg: CcAlg::Auto,
            level: 0,
            explicit_encs: false,
            encs: 0,
            fast_decode: false,
        }
    }

    #[inline]
    pub const fn none() -> Self {
        Self {
            mode: CcMode::None,
            alg: CcAlg::None,
            level: 0,
            explicit_encs: false,
            encs: 0,
            fast_decode: false,
        }
    }

    #[inline]
    pub const fn layer(alg: CcAlg, level: u8) -> Self {
        Self {
            mode: CcMode::Layer,
            alg,
            level,
            explicit_encs: false,
            encs: 0,
            fast_decode: false,
        }
    }

    #[inline]
    pub const fn with_fast_decode(mut self, fast_decode: bool) -> Self {
        self.fast_decode = fast_decode;
        self
    }

    #[inline]
    pub const fn with_only_encs(mut self, encs: u16) -> Self {
        self.explicit_encs = true;
        self.encs = encs;
        if matches!(self.mode, CcMode::Auto) {
            self.alg = CcAlg::None;
        }
        self
    }

    #[inline]
    pub const fn enc_allowed(&self, tag: CcTag) -> bool {
        if matches!(self.mode, CcMode::None) {
            return false;
        }
        !self.explicit_encs || (self.encs & cc_tag_bit(tag)) != 0
    }

    /// Parses one policy specification matching `sift_cc_policy_parse`.
    pub fn parse(spec: &str) -> Result<Self, SiftError> {
        let mut p = Self::auto();
        let mut ntok = 0usize;
        let mut saw_none = false;

        for raw_tok in spec.split('+') {
            if raw_tok.is_empty() {
                continue;
            }
            let tok = raw_tok.trim_matches(' ');
            if let Some(tag) = enc_tag_by_name(tok) {
                p.explicit_encs = true;
                p.encs |= cc_tag_bit(tag);
            } else if tok == "auto" && ntok == 0 {
                // Default already auto.
            } else if tok == "none" && ntok == 0 {
                p.mode = CcMode::None;
                p.alg = CcAlg::None;
                saw_none = true;
            } else {
                parse_alg(tok, &mut p)?;
            }
            ntok += 1;
        }

        if ntok == 0 {
            return Err(SiftError::InvalidParam {
                msg: "empty compression".to_owned(),
            });
        }
        if saw_none && ntok > 1 {
            return Err(SiftError::InvalidParam {
                msg: "none cannot be combined with other compression settings".to_owned(),
            });
        }
        if p.explicit_encs && matches!(p.mode, CcMode::Auto) {
            p.alg = CcAlg::None;
        }
        Ok(p)
    }

    /// Canonical policy name matching `sift_cc_policy_name`.
    pub fn canonical_name(&self) -> String {
        if matches!(self.mode, CcMode::None) {
            return "none".to_owned();
        }
        let mut out = String::new();
        if self.explicit_encs {
            for &(name, tag) in ENC_NAMES {
                if (self.encs & cc_tag_bit(tag)) != 0 {
                    if !out.is_empty() {
                        out.push('+');
                    }
                    out.push_str(name);
                }
            }
        }
        if matches!(self.mode, CcMode::Layer) {
            if !out.is_empty() {
                out.push('+');
            }
            out.push_str(if self.alg == CcAlg::Lz4 {
                "lz4"
            } else {
                "zstd"
            });
            if self.level != 0 {
                out.push(':');
                out.push_str(&self.level.to_string());
            }
        }
        if out.is_empty() {
            out.push_str("auto");
        }
        out
    }
}

const ENC_NAMES: &[(&str, CcTag)] = &[
    ("for", CcTag::ForBit),
    ("delta", CcTag::Delta),
    ("rle", CcTag::Rle),
    ("dict", CcTag::Dict),
    ("alp", CcTag::Alp),
    ("scale", CcTag::Scale),
];

fn enc_tag_by_name(name: &str) -> Option<CcTag> {
    for &(n, tag) in ENC_NAMES {
        if n == name {
            return Some(tag);
        }
    }
    None
}

fn parse_alg(tok: &str, p: &mut CcPolicy) -> Result<(), SiftError> {
    let (head, rest) = match tok.split_once(':') {
        Some((h, r)) => (h, Some(r)),
        None => (tok, None),
    };
    let (alg, max_lvl) = match head {
        "lz4" => (CcAlg::Lz4, 12i64),
        "zstd" => (CcAlg::Zstd, 22i64),
        _ => {
            return Err(SiftError::InvalidParam {
                msg: "unknown compression: expected auto, none, lz4[:N], zstd[:N] or for, delta, rle, dict, alp joined by '+'".to_owned(),
            });
        }
    };
    if matches!(p.mode, CcMode::Layer) {
        return Err(SiftError::InvalidParam {
            msg: "more than one general-purpose algorithm".to_owned(),
        });
    }
    let level = if let Some(r) = rest {
        let parsed = r.parse::<i64>().ok();
        match parsed {
            Some(v) if (1..=max_lvl).contains(&v) => v as u8,
            _ => {
                let msg = if alg == CcAlg::Lz4 {
                    "lz4 level must be a number between 1 and 12"
                } else {
                    "zstd level must be a number between 1 and 22"
                };
                return Err(SiftError::InvalidParam {
                    msg: msg.to_owned(),
                });
            }
        }
    } else {
        0
    };
    p.alg = alg;
    p.level = level;
    p.mode = CcMode::Layer;
    Ok(())
}

/// Finds the byte index of the first `delim` outside double quotes.
fn find_unquoted(s: &str, delim: u8) -> Option<usize> {
    let mut quoted = false;
    for (idx, &b) in s.as_bytes().iter().enumerate() {
        if !quoted && b == delim {
            return Some(idx);
        }
        if b == b'"' {
            quoted = !quoted;
        }
    }
    None
}

fn unquote_ident(s: &str) -> String {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'"' || bytes[bytes.len() - 1] != b'"' {
        return s.to_owned();
    }
    let inner = &s[1..s.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '"' {
            let _ = chars.next();
        }
    }
    out
}

/// Validates a semicolon-separated column policy list (`sift_cc_policy_validate_list`).
pub fn validate_policy_list(spec: &str) -> Result<(), SiftError> {
    let _ = policy_for_columns(spec, &[])?;
    Ok(())
}

/// Resolves policies for `colnames` from a list `"policy; col=policy; ..."`
/// (`sift_cc_policy_for_columns`). Returns `(per_column_policies, default_policy)`.
pub fn policy_for_columns(
    spec: &str,
    colnames: &[&str],
) -> Result<(Vec<CcPolicy>, CcPolicy), SiftError> {
    let mut def = CcPolicy::auto();
    let mut have_default = false;
    let mut by_col: HashMap<String, CcPolicy> = HashMap::new();

    let mut rem = spec;
    while !rem.is_empty() {
        let (ent, next) = match find_unquoted(rem, b';') {
            Some(pos) => (&rem[..pos], &rem[pos + 1..]),
            None => (rem, ""),
        };
        rem = next;
        if ent.is_empty() {
            continue;
        }
        let ent = ent.trim_start_matches(' ');
        if let Some(eq_pos) = find_unquoted(ent, b'=') {
            let col_raw = ent[..eq_pos].trim_end_matches(' ');
            if col_raw.is_empty() || col_raw == "\"\"" {
                return Err(SiftError::InvalidParam {
                    msg: "empty column name before '='".to_owned(),
                });
            }
            let pol = CcPolicy::parse(&ent[eq_pos + 1..])?;
            if !colnames.is_empty() {
                let name = unquote_ident(col_raw);
                by_col.entry(name).or_insert(pol);
            }
        } else {
            if have_default {
                return Err(SiftError::InvalidParam {
                    msg: "more than one default compression".to_owned(),
                });
            }
            def = CcPolicy::parse(ent)?;
            have_default = true;
        }
    }

    let mut out = Vec::with_capacity(colnames.len());
    for &name in colnames {
        out.push(by_col.get(name).copied().unwrap_or(def));
    }
    Ok((out, def))
}

/// Resolves the policy of a single column (`sift_cc_policy_for_column`).
pub fn policy_for_column(spec: &str, colname: &str) -> Result<CcPolicy, SiftError> {
    let (mut v, _) = policy_for_columns(spec, &[colname])?;
    Ok(v.pop().unwrap_or_default())
}

/// Scan wrapper comparison record (`SiftCcScan`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct CcScan {
    pub seen: bool,
    pub lz4: bool,
    pub raw: f64,
    pub z: f64,
    pub l: f64,
}

/// Cumulative scan wrapper record (`SiftCcScanSum`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct CcScanSum {
    pub n: u64,
    pub raw: f64,
    pub z: f64,
    pub l: f64,
}

impl CcScanSum {
    #[inline]
    pub fn add(&mut self, s: &CcScan) {
        self.n += 1;
        self.raw += s.raw;
        self.z += s.z;
        self.l += s.l;
    }
}

/// Scan formula breakdown (`SiftCcScanTerms`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct CcScanTerms {
    pub zipb: f64,
    pub lipb: f64,
    pub speedup: f64,
    pub growth: f64,
    pub benefit: f64,
    pub cost: f64,
}

#[inline]
fn scan_ipb(alg: CcAlg, bytes: f64, rawlen: f64) -> f64 {
    let extra = match alg {
        CcAlg::Lz4 => CC_IPB_LZ4 + (CC_IPC_LZ4 * bytes) / rawlen,
        CcAlg::Zstd => (CC_IPC_ZSTD * bytes) / rawlen,
        _ => 0.0,
    };
    CC_IPB_KERNEL + extra
}

/// Computes the LZ4-vs-zstd scan cost formula (`sift_cc_scan_terms`).
pub fn scan_terms(z: f64, l: f64, raw: f64) -> CcScanTerms {
    let zipb = scan_ipb(CcAlg::Zstd, z, raw);
    let lipb = scan_ipb(CcAlg::Lz4, l, raw);
    let speedup = zipb / lipb;
    let growth = (100.0 * (l - z)) / z;
    let benefit = (CC_SCAN_R * speedup.log2()) / 1.05_f64.log2();
    let cost = growth / 3.0;
    CcScanTerms {
        zipb,
        lipb,
        speedup,
        growth,
        benefit,
        cost,
    }
}

/// Returns true when LZ4 beats zstd for inline text scan cost (`sift_cc_scan_lz4`).
pub fn scan_lz4(zlen: usize, llen: usize, rawlen: usize) -> bool {
    if zlen == 0 || llen == 0 || llen >= rawlen {
        return false;
    }
    let t = scan_terms(zlen as f64, llen as f64, rawlen as f64);
    t.benefit > t.cost
}

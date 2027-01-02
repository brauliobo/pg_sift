//! C-ABI FFI exports for `SIFT_PROMO_PREFIX_INT` prefix-integer text promotion
use crate::c::CAbiHost;
use crate::f2::storage::common::corrupt_data;
use crate::storage::abi::{base::CDictEnc, structs::CSiftColIn};
use core::ffi::c_int;
use sift_codec::{CcAlg, CcKind, CcMode, CcPolicy, encode_chunk, encode_strs};
const PREFIX_MAX: usize = 31;
const PREFIX_DIGITS: usize = 18;
const PREFIX_SAMPLE: usize = 64;
const PREFIX_CANDIDATES: usize = 6;
const PREFIX_TRIAL_ROWS: usize = 8192;
const PREFIX_TRIAL_BYTES: usize = 16 * 1024 * 1024;
const PREFIX_MIN_ROWS: usize = 64;
const PREFIX_CONFORM_PCT: usize = 95;
const PREFIX_GAIN_PCT: usize = 90;
const COLTAG_UNKNOWN: u8 = 0;
const COLTAG_STRING: u8 = 1;
/// C-ABI mirror of `SiftPromoPrefix` in `src/col/granule/filter.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPromoPrefix {
    pub plen: u8,
    pub min_digits: u8,
    pub prefix: [u8; PREFIX_MAX + 1],
}
#[inline]
fn text_tag(tag: u8) -> bool {
    tag == COLTAG_UNKNOWN || tag == COLTAG_STRING
}
fn derive_prefix(s: &[u8]) -> Option<CSiftPromoPrefix> {
    let len = s.len();
    let d = s.iter().rev().take_while(|b| b.is_ascii_digit()).count();
    if d == 0 || d > PREFIX_DIGITS || len - d > PREFIX_MAX {
        return None;
    }
    let plen = len - d;
    let min_digits = if s[plen] == b'0' && d > 1 { d as u8 } else { 0 };
    let mut prefix = [0u8; PREFIX_MAX + 1];
    prefix[..plen].copy_from_slice(&s[..plen]);
    Some(CSiftPromoPrefix { plen: plen as u8, min_digits, prefix })
}
pub(crate) fn sift_prefix_format(cx: &CSiftPromoPrefix, mut v: i64, out: &mut [u8]) -> usize {
    let plen = usize::from(cx.plen);
    out[..plen].copy_from_slice(&cx.prefix[..plen]);
    let mut tmp = [0u8; 24];
    let mut k = 0usize;
    loop {
        tmp[k] = b'0' + (v % 10) as u8;
        k += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    let min_d = usize::from(cx.min_digits);
    if k < min_d {
        tmp[k..min_d].fill(b'0');
        k = min_d;
    }
    let mut n = plen;
    for i in (0..k).rev() {
        out[n] = tmp[i];
        n += 1;
    }
    n
}
pub(crate) fn sift_prefix_typed(cx: &CSiftPromoPrefix, s: &[u8], tag: u8) -> Option<i64> {
    let plen = usize::from(cx.plen);
    if !text_tag(tag) || s.len() <= plen || s.len() - plen > PREFIX_DIGITS || s[..plen] != cx.prefix[..plen] {
        return None;
    }
    let mut x = 0i64;
    for &b in &s[plen..] {
        if !b.is_ascii_digit() {
            return None;
        }
        x = x * 10 + i64::from(b - b'0');
    }
    let mut back = [0u8; PREFIX_MAX + PREFIX_DIGITS + 1];
    let blen = sift_prefix_format(cx, x, &mut back);
    (blen == s.len() && &back[..blen] == s).then_some(x)
}
struct PromoRows<'a> {
    col: &'a CSiftColIn,
    nrows: usize,
    nulls: Option<&'a [bool]>,
    tags: Option<&'a [u8]>,
}
impl<'a> PromoRows<'a> {
    fn get(col: &'a CSiftColIn, n: c_int) -> Option<Self> {
        if n <= 0 || col.s.is_null() || col.slen.is_null() {
            return None;
        }
        let nrows = n as usize;
        // SAFETY: `col` holds `nrows` rows for `'a`.
        unsafe {
            Some(Self {
                col,
                nrows,
                nulls: (!col.isnull.is_null()).then(|| crate::guard::opt_slice(col.isnull, nrows)),
                tags: (!col.tag.is_null()).then(|| crate::guard::opt_slice(col.tag, nrows)),
            })
        }
    }
    fn bytes(&self, i: usize) -> &[u8] {
        unsafe { crate::guard::opt_slice((*self.col.s.add(i)).cast(), *self.col.slen.add(i) as usize) }
    }
    fn derive(&self, cx: &mut CSiftPromoPrefix) -> bool {
        let (nrows, nulls, tags) = (self.nrows, self.nulls, self.tags);
        let nn = match nulls {
            Some(ns) => ns.iter().filter(|&&b| !b).count(),
            None => nrows,
        };
        if nn < PREFIX_MIN_ROWS {
            return false;
        }
        let step = (nn / PREFIX_SAMPLE).max(1);
        let mut pick = [0usize; PREFIX_SAMPLE];
        let mut ns = 0usize;
        let mut k = 0usize;
        for i in 0..nrows {
            if nulls.is_some_and(|m| m[i]) {
                continue;
            }
            if k.is_multiple_of(step) {
                pick[ns] = i;
                ns += 1;
                if ns == PREFIX_SAMPLE {
                    break;
                }
            }
            k += 1;
        }
        let mut best = 0usize;
        let mut best_cx: Option<CSiftPromoPrefix> = None;
        for &pi in &pick[..ns.min(PREFIX_CANDIDATES)] {
            let bytes = self.bytes(pi);
            let Some(cand) = derive_prefix(bytes) else {
                continue;
            };
            let mut hit = 0usize;
            for &pj in &pick[..ns] {
                let b2 = self.bytes(pj);
                let t2 = tags.map_or(0, |tg| tg[pj]);
                if sift_prefix_typed(&cand, b2, t2).is_some() {
                    hit += 1;
                }
            }
            if hit > best {
                best = hit;
                best_cx = Some(cand);
            }
        }
        if ns > 0
            && best * 100 >= ns * PREFIX_CONFORM_PCT
            && let Some(found) = best_cx
        {
            *cx = found;
            return true;
        }
        false
    }
}
pub(crate) unsafe fn sift_rs_prefix_derive(col: &CSiftColIn, n: c_int, cx: &mut CSiftPromoPrefix) -> bool {
    PromoRows::get(col, n).is_some_and(|rows| rows.derive(cx))
}
pub(crate) fn sift_rs_promo_prefix_infer(col: &CSiftColIn, n: c_int, dict: Option<&CDictEnc>) -> bool {
    // SAFETY: `col` holds `n` rows and `dict` (when present) is a valid dictionary encoder.
    unsafe {
        let Some(rows) = PromoRows::get(col, n) else { return false };
        let mut cx = CSiftPromoPrefix { plen: 0, min_digits: 0, prefix: [0; PREFIX_MAX + 1] };
        if !rows.derive(&mut cx) {
            return false;
        }
        let (nrows, nulls, tags) = (rows.nrows, rows.nulls, rows.tags);
        let mut vals: Vec<i64> = Vec::with_capacity(PREFIX_TRIAL_ROWS.min(nrows));
        let mut offs: Vec<u32> = Vec::with_capacity(PREFIX_TRIAL_ROWS.min(nrows) + 1);
        let mut bytes: Vec<u8> = Vec::new();
        let mut xbytes = 0usize;
        offs.push(0);
        for i in 0..nrows {
            if offs.len() > PREFIX_TRIAL_ROWS || bytes.len() >= PREFIX_TRIAL_BYTES {
                break;
            }
            if nulls.is_some_and(|m| m[i]) {
                continue;
            }
            let full = rows.bytes(i);
            let full_len = full.len();
            let t_i = tags.map_or(0, |tg| tg[i]);
            let capped = full_len.min(PREFIX_TRIAL_BYTES);
            if let Some(v) = sift_prefix_typed(&cx, full, t_i) {
                vals.push(v);
            } else {
                xbytes += capped + 6;
            }
            bytes.extend_from_slice(&full[..capped]);
            offs.push(bytes.len() as u32);
        }
        let ns = offs.len() - 1;
        let nv = vals.len();
        if nv * 100 < ns * PREFIX_CONFORM_PCT {
            return false;
        }
        let cold_pol = CcPolicy {
            mode: CcMode::Layer,
            alg: CcAlg::Zstd,
            level: 0,
            explicit_encs: false,
            encs: 0,
            fast_decode: false,
        };
        let ints_size = |arr: &[i64]| -> usize {
            if arr.is_empty() {
                return 0;
            }
            let mut buf = Vec::new();
            let _ = encode_chunk(&mut buf, CcKind::Int, arr, None, &cold_pol, &CAbiHost);
            8 + ((buf.len() + 7) & !7)
        };
        let typed = if nv > 0 { ints_size(&vals) + xbytes } else { 0 };
        let total = match nulls {
            Some(ns_arr) => ns_arr.iter().filter(|&&b| !b).count(),
            None => nrows,
        };
        let alt = if let Some(dict) = dict.filter(|d| d.n > 0 && !d.p.is_null() && !d.len.is_null()) {
            let dn = dict.n as usize;
            let (dp, dl) = (sift_pg_base::guard::opt_slice(dict.p, dn), sift_pg_base::guard::opt_slice(dict.len, dn));
            let mut codes: Vec<i64> = Vec::with_capacity(ns);
            for i in 0..nrows {
                if codes.len() >= ns {
                    break;
                }
                if nulls.is_some_and(|m| m[i]) {
                    continue;
                }
                let key = rows.bytes(i);
                let lo = sift_host::sort::partition_point_usize(0, dn, |mid| {
                    crate::guard::opt_slice(dp[mid].cast::<u8>(), dl[mid] as usize) < key
                });
                codes.push(lo as i64);
            }
            let dbytes: u64 = dl.iter().map(|&l| u64::from(l) + 2).sum();
            let share = (dbytes * (ns as u64) / (total.max(1) as u64)) as usize;
            ints_size(&codes) + share
        } else {
            let mut sbuf = Vec::new();
            crate::storage::common::or_raise(encode_strs(&mut sbuf, &offs, &bytes, &cold_pol, None, &CAbiHost));
            sbuf.len()
        };
        typed * 100 <= alt * PREFIX_GAIN_PCT
    }
}
pub(crate) fn sift_rs_prefix_get_head(raw: &[u8]) -> Result<(CSiftPromoPrefix, usize), sift_host::SiftError> {
    let avail = raw.len();
    if avail < 8 {
        return Err(corrupt_data("sift: a prefixed chunk is shorter than its prefix"));
    }
    let plen = usize::from(raw[0]);
    let min_digits = raw[1];
    let need = 8 + ((plen + 7) & !7);
    if plen > PREFIX_MAX || usize::from(min_digits) > PREFIX_DIGITS || avail < need {
        return Err(corrupt_data("sift: the prefix of a chunk is out of range"));
    }
    let mut pfx = CSiftPromoPrefix { plen: plen as u8, min_digits, prefix: [0; PREFIX_MAX + 1] };
    pfx.prefix[..plen].copy_from_slice(&raw[8..8 + plen]);
    Ok((pfx, need))
}

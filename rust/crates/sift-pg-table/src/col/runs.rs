use crate::col::api::{SiftColDef, SiftColSchema, def_has_path, def_needs_wide};
use crate::col::setsum::bit_test;
use crate::host_helpers::{cstr_bytes, host_strdup_bytes, si_append};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_DATE,
    SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8,
    SIFT_COLT_NUMERIC, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
use sift_col_api::ident::ident_take;
use sift_col_api::schema::SIFT_COLD_LOSSY;
pub const SIFT_CRUN_HDR: u32 = 16;
pub const SIFT_CRUN_ORD: u8 = 1;
pub const SIFT_CRUN_IDENT: u8 = 2;
pub const SIFT_CRUN_HEAD_MAX: u32 = 32;
const SIFT_CRUN_HEAD_ROWS: u32 = 128;
/// C-ABI mirror of `SiftCPaggCol` in `src/col/api/leaf.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCPaggColC {
    pub key: *const i64,
    pub nulls: *const u64,
    pub ovf: *const u64,
    pub n: u32,
    pub ready: bool,
    pub ranged: bool,
    pub lo: i64,
    pub hi: i64,
}
/// C-ABI mirror of `SiftCRun` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCRunC {
    pub kind: u8,
    pub width: u8,
    pub n: u32,
    pub nvals: u32,
    pub nnull: u32,
    pub heads: u8,
}
pub fn strip_auto_list(opt: &str) -> (&str, bool) {
    let p = opt.trim_start_matches(' ');
    if let Some(after) = p.strip_prefix("auto")
        && (after.is_empty() || after.starts_with(':') || after.starts_with(' '))
    {
        let mut rest = after.trim_start_matches(' ');
        if let Some(stripped) = rest.strip_prefix(':') {
            rest = stripped;
        }
        return (rest, true);
    }
    (p, false)
}
pub unsafe fn cpagg_dim_ok(s: *const SiftColSchema, d: *const SiftColDef) -> bool {
    unsafe {
        if s.is_null() || d.is_null() {
            return false;
        }
        let (sr, dr) = (&*s, &*d);
        if dr.kind != SIFT_COLK_SCALAR {
            return false;
        }
        let depth1 = if dr.parent < 0 {
            true
        } else if !sr.cols.is_null() && i32::from(dr.parent) < sr.ncols {
            (*sr.cols.add(dr.parent as usize)).parent < 0
        } else {
            false
        };
        if !depth1 || def_needs_wide(dr) {
            return false;
        }
        let path = cstr_bytes(dr.path);
        let is_present = path.len() > 8 && &path[path.len() - 8..] == b"#present";
        !is_present && (dr.store == SIFT_COLS_INT || dr.store == SIFT_COLS_STR)
    }
}
pub unsafe fn resolve_auto_leaf_list_c<F>(
    opt: *const c_char,
    s: *const SiftColSchema,
    names: *const *const c_char,
    leaf: *mut bool,
    auto_out: Option<&mut bool>,
    ok: F,
    bad: *const c_char,
) -> *const c_char
where
    F: FnMut(*const SiftColSchema, *const SiftColDef) -> bool,
{
    unsafe {
        let raw = if opt.is_null() {
            ""
        } else {
            match core::str::from_utf8(cstr_bytes(opt)) {
                Ok(v) => v,
                Err(_) => return c"invalid list of column names".as_ptr(),
            }
        };
        let (rest, is_auto) = strip_auto_list(raw);
        if let Some(slot) = auto_out {
            *slot = is_auto;
        }
        let mut nul = Vec::with_capacity(rest.len() + 1);
        nul.extend_from_slice(rest.as_bytes());
        nul.push(0);
        resolve_leaf_list_c(nul.as_ptr().cast::<c_char>(), s, names, leaf, ok, bad)
    }
}
pub unsafe fn resolve_leaf_list_c<F>(
    opt: *const c_char,
    s: *const SiftColSchema,
    names: *const *const c_char,
    leaf: *mut bool,
    mut ok: F,
    bad: *const c_char,
) -> *const c_char
where
    F: FnMut(*const SiftColSchema, *const SiftColDef) -> bool,
{
    unsafe {
        if opt.is_null() {
            return ptr::null();
        }
        let Ok(raw) = core::str::from_utf8(cstr_bytes(opt)) else {
            return c"invalid list of column names".as_ptr();
        };
        let mut p = raw.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if p.is_empty() || p == "off" {
            return ptr::null();
        }
        loop {
            let (name, rest) = match ident_take(p, ",") {
                Ok(pair) => pair,
                Err(e) => {
                    let msg = e.to_string();
                    return host_strdup_bytes(ptr::null_mut(), msg.as_bytes());
                }
            };
            if name.is_empty() {
                return c"empty column name".as_ptr();
            }
            if !s.is_null() {
                let sr = &*s;
                let ncols = sr.ncols.max(0) as usize;
                let mut found = None;
                for i in 0..ncols {
                    let cname = cstr_bytes(*names.add(i));
                    if cname == name.as_bytes() {
                        found = Some(i);
                        break;
                    }
                }
                let Some(c) = found else {
                    let msg = format!("\"{name}\" is not a column of the index");
                    return host_strdup_bytes(ptr::null_mut(), msg.as_bytes());
                };
                if !ok(s, sr.cols.add(c)) {
                    return bad;
                }
                if !leaf.is_null() {
                    *leaf.add(c) = true;
                }
            }
            if rest.is_empty() {
                return ptr::null();
            }
            p = &rest[1..];
        }
    }
}
#[inline]
const fn width_of(n: u32) -> u8 {
    if n <= 256 {
        1
    } else if n <= 65536 {
        2
    } else {
        4
    }
}
#[inline]
const fn crun_key(def: &SiftColDef, key: i64) -> i64 {
    if (def.store == SIFT_COLS_F4 || def.store == SIFT_COLS_F8) && key == -1 {
        0
    } else {
        key
    }
}
pub unsafe fn sift_crun_head_counts(heads: u8, n: u32, nlo: *mut u32, nhi: *mut u32) {
    let lo = u32::from(heads).min(n);
    let hi = u32::from(heads).min(n - lo);
    unsafe {
        sift_pg_base::guard::write_opt(nlo, lo);
        sift_pg_base::guard::write_opt(nhi, hi);
    }
}
pub fn sift_crun_bytes(kind: u8, nrows: u32) -> u32 {
    SIFT_CRUN_HDR
        + if kind == SIFT_CRUN_ORD {
            u32::from(width_of(nrows)) * nrows
        } else {
            0
        }
}
pub unsafe fn sift_crun_total(r: *const SiftCRunC) -> u32 {
    unsafe {
        if r.is_null() {
            return 0;
        }
        let rr = *r;
        let (mut nlo, mut nhi) = (0u32, 0u32);
        sift_crun_head_counts(rr.heads, rr.n, &mut nlo, &mut nhi);
        sift_crun_bytes(rr.kind, rr.n) + (nlo + nhi) * 16
    }
}
pub unsafe fn sift_crun_leaf_ok(_s: *const SiftColSchema, d: *const SiftColDef) -> bool {
    unsafe {
        if d.is_null() {
            return false;
        }
        let dr = &*d;
        let has_path = def_has_path(dr);
        if dr.kind != SIFT_COLK_SCALAR
            || dr.parent >= 0
            || has_path
            || (dr.flags & SIFT_COLD_LOSSY) != 0
            || def_needs_wide(dr)
        {
            return false;
        }
        match dr.col_type {
            SIFT_COLT_INT2
            | SIFT_COLT_INT4
            | SIFT_COLT_INT8
            | SIFT_COLT_NUMERIC
            | SIFT_COLT_DATE
            | SIFT_COLT_TIMESTAMP
            | SIFT_COLT_TIMESTAMPTZ => dr.store == SIFT_COLS_INT,
            SIFT_COLT_FLOAT4 | SIFT_COLT_FLOAT8 => {
                dr.store == SIFT_COLS_F4 || dr.store == SIFT_COLS_F8
            }
            _ => false,
        }
    }
}
pub unsafe fn sift_crun_syntax(opt: *const c_char) -> *const c_char {
    unsafe {
        resolve_leaf_list_c(
            opt,
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            |_, _| true,
            ptr::null(),
        )
    }
}
unsafe fn build_run_vec(
    def: &SiftColDef,
    c: &SiftCPaggColC,
    addr: *const u64,
    heads: bool,
) -> Option<Vec<u8>> {
    unsafe {
        let n = c.n;
        if n < 2 || !c.ready || c.key.is_null() {
            return None;
        }
        let mut entries: Vec<(i64, u32)> = Vec::with_capacity(n as usize);
        let (mut nnull, mut ident) = (0u32, true);
        for i in 0..n {
            let is_ovf = bit_test(c.ovf, i);
            let is_null = bit_test(c.nulls, i);
            if is_ovf {
                ident = false;
            } else if is_null {
                nnull += 1;
                ident = false;
            } else {
                let k = crun_key(def, *c.key.add(i as usize));
                if let Some(&(prev_k, _)) = entries.last()
                    && k < prev_k
                {
                    ident = false;
                }
                entries.push((k, i));
            }
        }
        let nvals = entries.len() as u32;
        let h = if heads && !addr.is_null() && nvals == n {
            SIFT_CRUN_HEAD_MAX.min(n / SIFT_CRUN_HEAD_ROWS) as u8
        } else {
            0
        };
        let w = width_of(n);
        let mut buf = Vec::with_capacity(
            SIFT_CRUN_HDR as usize
                + if ident {
                    0
                } else {
                    usize::from(w) * (n as usize)
                }
                + usize::from(h) * 32,
        );
        let push_head = |out: &mut Vec<u8>, kind: u8, width: u8, h_cnt: u8, nv: u32, nn: u32| {
            out.extend_from_slice(&[kind, width, h_cnt, 0]);
            out.extend_from_slice(&n.to_le_bytes());
            out.extend_from_slice(&nv.to_le_bytes());
            out.extend_from_slice(&nn.to_le_bytes());
        };
        let push_entry = |out: &mut Vec<u8>, width: u8, v: u32| {
            let le = v.to_le_bytes();
            out.extend_from_slice(&le[..usize::from(width)]);
        };
        let push_heads = |out: &mut Vec<u8>, ents: &[(i64, u32)], h_cnt: u8| {
            let nlo = u32::from(h_cnt).min(nvals);
            let nhi = u32::from(h_cnt).min(nvals - nlo);
            for i in 0..(nlo + nhi) {
                let idx = if i < nlo {
                    i as usize
                } else {
                    (nvals - 1 - (i - nlo)) as usize
                };
                let (k, ord) = ents[idx];
                let a = *addr.add(ord as usize);
                out.extend_from_slice(&k.to_le_bytes());
                out.extend_from_slice(&a.to_le_bytes());
            }
        };
        if ident {
            push_head(&mut buf, SIFT_CRUN_IDENT, 0, h, n, 0);
            if h > 0 {
                push_heads(&mut buf, &entries, h);
            }
        } else {
            push_head(&mut buf, SIFT_CRUN_ORD, w, h, nvals, nnull);
            entries.sort_unstable();
            for &(_, ord) in &entries {
                push_entry(&mut buf, w, ord);
            }
            for i in 0..n {
                if bit_test(c.nulls, i) && !bit_test(c.ovf, i) {
                    push_entry(&mut buf, w, i);
                }
            }
            for i in 0..n {
                if bit_test(c.ovf, i) {
                    push_entry(&mut buf, w, i);
                }
            }
            if h > 0 {
                push_heads(&mut buf, &entries, h);
            }
        }
        Some(buf)
    }
}
pub unsafe extern "C" fn sift_crun_build(
    def: *const SiftColDef,
    c: *const SiftCPaggColC,
    addr: *const u64,
    heads: bool,
    out: *mut c_void,
) -> bool {
    unsafe {
        if def.is_null() || c.is_null() || out.is_null() {
            return false;
        }
        let Some(buf) = build_run_vec(&*def, &*c, addr, heads) else {
            return false;
        };
        let _ = si_append(out, &buf);
        true
    }
}
pub unsafe fn sift_crun_head(blob: *const u8, len: u32, nrows: u32, r: *mut SiftCRunC) -> bool {
    unsafe {
        if blob.is_null() || r.is_null() || len < SIFT_CRUN_HDR {
            return false;
        }
        let b = core::slice::from_raw_parts(blob, len as usize);
        if u32::from(b[2]) > SIFT_CRUN_HEAD_MAX || b[3] != 0 {
            return false;
        }
        let n = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
        let nvals = u32::from_le_bytes([b[8], b[9], b[10], b[11]]);
        let nnull = u32::from_le_bytes([b[12], b[13], b[14], b[15]]);
        if n != nrows || nvals > n || nnull > n - nvals {
            return false;
        }
        if b[2] != 0 && (nvals != n || nnull != 0) {
            return false;
        }
        if b[0] == SIFT_CRUN_IDENT {
            if b[1] != 0 || nvals != n || nnull != 0 {
                return false;
            }
        } else if b[0] != SIFT_CRUN_ORD || b[1] != width_of(n) {
            return false;
        }
        let run = SiftCRunC {
            kind: b[0],
            width: b[1],
            n,
            nvals,
            nnull,
            heads: b[2],
        };
        *r = run;
        len == sift_crun_total(r)
    }
}
pub unsafe fn sift_crun_entries(
    r: *const SiftCRunC,
    e: *const u8,
    pos: u32,
    cnt: u32,
    out: *mut u32,
) -> bool {
    unsafe {
        if r.is_null() || (cnt > 0 && out.is_null()) {
            return false;
        }
        let rr = *r;
        if pos > rr.n || cnt > rr.n - pos {
            return false;
        }
        if rr.kind == SIFT_CRUN_IDENT {
            for i in 0..cnt {
                *out.add(i as usize) = pos + i;
            }
            return true;
        }
        if cnt > 0 && e.is_null() {
            return false;
        }
        let w = usize::from(rr.width);
        for i in 0..cnt {
            let mut v = 0u32;
            for b in 0..w {
                let byte = *e.add((i as usize) * w + b);
                v |= u32::from(byte) << (8 * b);
            }
            if v >= rr.n {
                return false;
            }
            *out.add(i as usize) = v;
        }
        true
    }
}
pub unsafe fn sift_crun_matches(
    def: *const SiftColDef,
    c: *const SiftCPaggColC,
    addr: *const u64,
    blob: *const u8,
    len: u32,
) -> bool {
    unsafe {
        if def.is_null() || c.is_null() || blob.is_null() {
            return false;
        }
        let stored = core::slice::from_raw_parts(blob, len as usize);
        let has_heads = len >= SIFT_CRUN_HDR && stored[2] != 0;
        let Some(want) = build_run_vec(&*def, &*c, addr, has_heads) else {
            return false;
        };
        want.len() == stored.len() && want.as_slice() == stored
    }
}

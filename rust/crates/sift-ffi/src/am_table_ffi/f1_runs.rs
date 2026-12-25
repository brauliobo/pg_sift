//! C-ABI FFI exports for Format 1 per-unit sorted runs (`src/col/f1/runs.h`),
//! replacing `src/col/f1/runs.c`.

use crate::am_table_ffi::f1_setsum::bit_test;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::col::SIFT_COLS_F4;
use sift_abi::col::SIFT_COLS_F8;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLT_DATE;
use sift_abi::col::SIFT_COLT_FLOAT4;
use sift_abi::col::SIFT_COLT_FLOAT8;
use sift_abi::col::SIFT_COLT_INT2;
use sift_abi::col::SIFT_COLT_INT4;
use sift_abi::col::SIFT_COLT_INT8;
use sift_abi::col::SIFT_COLT_NUMERIC;
use sift_abi::col::SIFT_COLT_TIMESTAMP;
use sift_abi::col::SIFT_COLT_TIMESTAMPTZ;

use sift_col_api::ident::ident_take;
use sift_col_api::schema::SIFT_COLD_LOSSY;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema, def_has_path, def_needs_wide};
use crate::am_table_ffi::host_helpers::{cstr_bytes, host_strdup_bytes, si_append};

const SIFT_CRUN_HDR: u32 = 16;
const SIFT_CRUN_ORD: u8 = 1;
const SIFT_CRUN_IDENT: u8 = 2;
const SIFT_CRUN_HEAD_MAX: u32 = 32;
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

/// C-ABI mirror of `SiftCRun` in `src/col/f1/runs.h`.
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

/// Shared helper: strips optional leading `"auto"` / `"auto:"` prefix (`sift_cpagg_auto_list`).
pub(crate) fn strip_auto_list(opt: &str) -> (&str, bool) {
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

/// Shared helper: checks whether a leaf is a valid preagg dimension (`sift_cpagg_dim_ok`).
///
/// # Safety
/// `s` and `d` must be valid pointers with valid `d.path`.
pub(crate) unsafe fn cpagg_dim_ok(s: *const SiftColSchema, d: *const SiftColDef) -> bool {
    if s.is_null() || d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `s` and `d`.
    let sr = unsafe { &*s };
    // SAFETY: caller guarantees valid `d`.
    let dr = unsafe { &*d };
    if dr.kind != SIFT_COLK_SCALAR {
        return false;
    }
    let depth1 = if dr.parent < 0 {
        true
    } else if !sr.cols.is_null() && i32::from(dr.parent) < sr.ncols {
        // SAFETY: `dr.parent` is in `0..sr.ncols`.
        unsafe { (*sr.cols.add(dr.parent as usize)).parent < 0 }
    } else {
        false
    };
    if !depth1 || def_needs_wide(dr) {
        return false;
    }
    // SAFETY: `dr.path` is valid C string.
    let path = unsafe { cstr_bytes(dr.path) };
    let is_present = path.len() > 8 && &path[path.len() - 8..] == b"#present";
    !is_present && (dr.store == SIFT_COLS_INT || dr.store == SIFT_COLS_STR)
}

/// Shared helper: strips optional `"auto:"` prefix and resolves a leaf list option.
///
/// # Safety
/// `opt` must be null or valid C string; when `s` is non-null, `names` and `leaf`
/// must cover `s.ncols` entries.
pub(crate) unsafe fn resolve_auto_leaf_list_c<F>(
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
    let raw = if opt.is_null() {
        ""
    } else {
        // SAFETY: caller guarantees valid C string.
        match core::str::from_utf8(unsafe { cstr_bytes(opt) }) {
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
    // SAFETY: `nul` is NUL-terminated.
    unsafe { resolve_leaf_list_c(nul.as_ptr().cast::<c_char>(), s, names, leaf, ok, bad) }
}

/// Shared helper: parses/resolves a leaf list option identically to `sift_cpagg_leaf_list`.
/// Returns `null` on success, or a static / `palloc`'d C string error message.
///
/// # Safety
/// `opt` must be null or valid C string; when `s` is non-null, `names` and `leaf`
/// must cover `s.ncols` entries.
pub(crate) unsafe fn resolve_leaf_list_c<F>(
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
    if opt.is_null() {
        return ptr::null();
    }
    // SAFETY: caller guarantees valid C string.
    let Ok(raw) = core::str::from_utf8(unsafe { cstr_bytes(opt) }) else {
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
                // SAFETY: allocates error text in `CurrentMemoryContext`.
                return unsafe { host_strdup_bytes(ptr::null_mut(), msg.as_bytes()) };
            }
        };
        if name.is_empty() {
            return c"empty column name".as_ptr();
        }
        if !s.is_null() {
            // SAFETY: caller guarantees valid `s`, `names`, and `leaf`.
            let sr = unsafe { &*s };
            let ncols = sr.ncols.max(0) as usize;
            let mut found = None;
            for i in 0..ncols {
                // SAFETY: `names` has `ncols` C strings.
                let cname = unsafe { cstr_bytes(*names.add(i)) };
                if cname == name.as_bytes() {
                    found = Some(i);
                    break;
                }
            }
            let Some(c) = found else {
                let msg = format!("\"{name}\" is not a column of the index");
                // SAFETY: allocates in `CurrentMemoryContext`.
                return unsafe { host_strdup_bytes(ptr::null_mut(), msg.as_bytes()) };
            };
            // SAFETY: `c < ncols` within `sr.cols`.
            if !ok(s, unsafe { sr.cols.add(c) }) {
                return bad;
            }
            if !leaf.is_null() {
                // SAFETY: `c < ncols` within `leaf`.
                unsafe { *leaf.add(c) = true };
            }
        }
        if rest.is_empty() {
            return ptr::null();
        }
        p = &rest[1..];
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

/// # Safety
/// `nlo` and `nhi` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_crun_head_counts(heads: u8, n: u32, nlo: *mut u32, nhi: *mut u32) {
    let lo = u32::from(heads).min(n);
    let hi = u32::from(heads).min(n - lo);
    if !nlo.is_null() {
        // SAFETY: caller guarantees writable pointer.
        unsafe { *nlo = lo };
    }
    if !nhi.is_null() {
        // SAFETY: caller guarantees writable pointer.
        unsafe { *nhi = hi };
    }
}

pub(crate) fn sift_crun_bytes(kind: u8, nrows: u32) -> u32 {
    SIFT_CRUN_HDR
        + if kind == SIFT_CRUN_ORD {
            u32::from(width_of(nrows)) * nrows
        } else {
            0
        }
}

/// # Safety
/// `r` must be a valid pointer to `SiftCRunC`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_crun_total(r: *const SiftCRunC) -> u32 {
    if r.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `r`.
    let rr = unsafe { *r };
    let mut nlo = 0u32;
    let mut nhi = 0u32;
    // SAFETY: stack outputs are valid writable.
    unsafe { sift_crun_head_counts(rr.heads, rr.n, &mut nlo, &mut nhi) };
    sift_crun_bytes(rr.kind, rr.n) + (nlo + nhi) * 16
}

/// # Safety
/// `d` must be a valid `SiftColDef` pointer with valid `d.path`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_crun_leaf_ok(_s: *const SiftColSchema, d: *const SiftColDef) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `d`.
    let dr = unsafe { &*d };
    // SAFETY: `dr.path` is valid C string.
    let has_path = unsafe { def_has_path(dr) };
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
        SIFT_COLT_FLOAT4 | SIFT_COLT_FLOAT8 => dr.store == SIFT_COLS_F4 || dr.store == SIFT_COLS_F8,
        _ => false,
    }
}

/// # Safety
/// `opt` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_crun_syntax(opt: *const c_char) -> *const c_char {
    // SAFETY: `s` is null so only syntax is checked.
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
    let n = c.n;
    if n < 2 || !c.ready || c.key.is_null() {
        return None;
    }
    let mut entries: Vec<(i64, u32)> = Vec::with_capacity(n as usize);
    let mut nnull = 0u32;
    let mut ident = true;
    for i in 0..n {
        // SAFETY: `c.ovf` covers `0..n`.
        let is_ovf = unsafe { bit_test(c.ovf, i) };
        // SAFETY: `c.nulls` covers `0..n`.
        let is_null = unsafe { bit_test(c.nulls, i) };
        if is_ovf {
            ident = false;
        } else if is_null {
            nnull += 1;
            ident = false;
        } else {
            // SAFETY: `i < n` within `c.key`.
            let k = crun_key(def, unsafe { *c.key.add(i as usize) });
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
            // SAFETY: `ord < n` within `addr`.
            let a = unsafe { *addr.add(ord as usize) };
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
            // SAFETY: `c.nulls` and `c.ovf` cover `0..n`.
            if unsafe { bit_test(c.nulls, i) && !bit_test(c.ovf, i) } {
                push_entry(&mut buf, w, i);
            }
        }
        for i in 0..n {
            // SAFETY: `c.ovf` covers `0..n`.
            if unsafe { bit_test(c.ovf, i) } {
                push_entry(&mut buf, w, i);
            }
        }
        if h > 0 {
            push_heads(&mut buf, &entries, h);
        }
    }
    Some(buf)
}

/// # Safety
/// `def`, `c`, `out` must be valid pointers; `addr` may be null or have `c.n` entries.
pub unsafe extern "C" fn sift_crun_build(
    def: *const SiftColDef,
    c: *const SiftCPaggColC,
    addr: *const u64,
    heads: bool,
    out: *mut c_void,
) -> bool {
    if def.is_null() || c.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `def` and `c`.
    let Some(buf) = (unsafe { build_run_vec(&*def, &*c, addr, heads) }) else {
        return false;
    };
    // SAFETY: `out` is a valid `StringInfo`.
    let _ = unsafe { si_append(out, &buf) };
    true
}

/// # Safety
/// `blob` must be readable for `len` bytes; `r` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_crun_head(
    blob: *const u8,
    len: u32,
    nrows: u32,
    r: *mut SiftCRunC,
) -> bool {
    if blob.is_null() || r.is_null() || len < SIFT_CRUN_HDR {
        return false;
    }
    // SAFETY: caller guarantees `blob` has `len` readable bytes.
    let b = unsafe { core::slice::from_raw_parts(blob, len as usize) };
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
    // SAFETY: `r` is writable.
    unsafe { *r = run };
    // SAFETY: `r` was just initialized.
    len == unsafe { sift_crun_total(r) }
}

/// # Safety
/// `r` must be valid; `e` must be readable for `cnt * r.width` bytes when `kind == ORD`;
/// `out` must be writable for `cnt` u32s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_crun_entries(
    r: *const SiftCRunC,
    e: *const u8,
    pos: u32,
    cnt: u32,
    out: *mut u32,
) -> bool {
    if r.is_null() || (cnt > 0 && out.is_null()) {
        return false;
    }
    // SAFETY: caller guarantees valid `r`.
    let rr = unsafe { *r };
    if pos > rr.n || cnt > rr.n - pos {
        return false;
    }
    if rr.kind == SIFT_CRUN_IDENT {
        for i in 0..cnt {
            // SAFETY: `out` has `cnt` writable u32s.
            unsafe { *out.add(i as usize) = pos + i };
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
            // SAFETY: `e` has `cnt * w` readable bytes.
            let byte = unsafe { *e.add((i as usize) * w + b) };
            v |= u32::from(byte) << (8 * b);
        }
        if v >= rr.n {
            return false;
        }
        // SAFETY: `out` has `cnt` writable u32s.
        unsafe { *out.add(i as usize) = v };
    }
    true
}

/// # Safety
/// `def`, `c`, `blob` must be valid; `addr` may be null or have `c.n` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_crun_matches(
    def: *const SiftColDef,
    c: *const SiftCPaggColC,
    addr: *const u64,
    blob: *const u8,
    len: u32,
) -> bool {
    if def.is_null() || c.is_null() || blob.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `blob` has `len` readable bytes.
    let stored = unsafe { core::slice::from_raw_parts(blob, len as usize) };
    let has_heads = len >= SIFT_CRUN_HDR && stored[2] != 0;
    // SAFETY: caller guarantees valid `def`, `c`, `addr`.
    let Some(want) = (unsafe { build_run_vec(&*def, &*c, addr, has_heads) }) else {
        return false;
    };
    want.len() == stored.len() && want.as_slice() == stored
}

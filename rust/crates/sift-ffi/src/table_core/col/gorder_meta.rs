//! Format 1 global-order leaf eligibility, layout options, text ranking, payoff, and knobs
//! (`src/col/f1/gorder/{leaf.c,opt.c,text.c,gorder.c}`).

use crate::guard::opt_slice;
use core::cmp::Ordering;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLT_DATE;
use sift_abi::col::SIFT_COLT_INT2;
use sift_abi::col::SIFT_COLT_INT4;
use sift_abi::col::SIFT_COLT_INT8;
use sift_abi::col::SIFT_COLT_NUMERIC;
use sift_abi::col::SIFT_COLT_TEXT;
use sift_abi::col::SIFT_COLT_TIMESTAMP;
use sift_abi::col::SIFT_COLT_TIMESTAMPTZ;

use sift_col_api::schema::SIFT_COLD_LOSSY;

use crate::table_core::col::api::{SiftColDef, SiftColSchema, def_has_path};
use crate::table_core::col::dict::SiftCDictC;
use crate::table_core::col::dict_order::sift_cdict_str;
#[cfg(feature = "testing")]
use crate::table_core::col::gorder_read::SIFT_CGORD_ROWS;
use crate::table_core::col::gorder_read::{SIFT_CGORD_ENDS, SIFT_CGORD_ROWS_FINE};
use crate::table_core::col::ktab::SIFT_COL_MAX_COLS;
use crate::table_core::col::runs::{resolve_leaf_list_c, sift_crun_leaf_ok};
use crate::table_core::host_helpers::{cstr_bytes, host_alloc, host_strdup_bytes};

pub(crate) const SIFT_CGORD_L_WHOLE: c_int = 0;
pub(crate) const SIFT_CGORD_L_COMPACT: c_int = 1;
const SIFT_CGORD_L_AUTO: c_int = 2;
const SIFT_CGORD_OL_AUTO: u8 = 0;
const SIFT_CGORD_OL_WHOLE: u8 = 1;
const SIFT_CGORD_OL_COMPACT: u8 = 2;
const SIFT_CGORD_PAY_PROBES: usize = 16;
const SIFT_CGORD_PAY_UNIT_BLOCKS: f64 = 1.0;
const SIFT_CGORD_PAY_UNIT_BITS: f64 = 0.7;
const SIFT_CGORD_PAY_BLOCK: f64 = 65536.0;

/// C-ABI collation string comparator callback (`SiftCStrCmp` in `gorder.h`).
pub type SiftCStrCmp = unsafe extern "C" fn(
    a: *const c_char,
    la: u32,
    b: *const c_char,
    lb: u32,
    collid: u32,
) -> c_int;

/// Global collation comparator populated by PostgreSQL (`col/am.c`).
#[unsafe(no_mangle)]
pub static sift_cgord_strcmp: core::sync::atomic::AtomicPtr<core::ffi::c_void> =
    core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

#[inline]
fn load_cgord_strcmp() -> Option<SiftCStrCmp> {
    // SAFETY: `sift_cgord_strcmp` is populated by C `meta_pg.c` with NULL or a valid `SiftCStrCmp`.
    unsafe { crate::table_core::common::load_atomic_fn_ptr(&sift_cgord_strcmp) }
}

/// Testing knobs exported when compiled with `feature = "testing"` (`SIFT_TESTING`).
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_gorder_seek: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_gorder_rows: core::sync::atomic::AtomicI32 =
    core::sync::atomic::AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_gorder_ends: core::sync::atomic::AtomicI32 =
    core::sync::atomic::AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_gorder_choice: core::sync::atomic::AtomicI32 =
    core::sync::atomic::AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_gorder_noskip: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// C-ABI mirror of `SiftCGOrdZones` in `src/col/f1/gorder/gorder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCGOrdZonesC {
    pub min: *const i64,
    pub max: *const i64,
    pub nvals: *const u32,
    pub nsb: u32,
    pub rows: u64,
}

/// C-ABI mirror of `SiftCGOrdPay` in `src/col/f1/gorder/gorder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCGOrdPayC {
    pub units: f64,
    pub blocks: f64,
    pub saved: f64,
    pub bytes: f64,
    pub complete: bool,
}

/// # Safety
/// `d` must be a valid `SiftColDef`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cgord_leaf_text(d: *const SiftColDef) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `d`.
    let dr = unsafe { &*d };
    dr.col_type == SIFT_COLT_TEXT && dr.store == SIFT_COLS_STR
}

/// # Safety
/// `s` and `d` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cgord_leaf_ok(s: *const SiftColSchema, d: *const SiftColDef) -> bool {
    // SAFETY: caller guarantees valid `s` and `d`.
    if d.is_null() || !unsafe { sift_crun_leaf_ok(s, d) } {
        return false;
    }
    // SAFETY: `d` is valid.
    let dr = unsafe { &*d };
    matches!(
        dr.col_type,
        SIFT_COLT_INT2
            | SIFT_COLT_INT4
            | SIFT_COLT_INT8
            | SIFT_COLT_DATE
            | SIFT_COLT_TIMESTAMP
            | SIFT_COLT_TIMESTAMPTZ
    )
}

/// # Safety
/// `s` and `d` must be valid pointers.
pub unsafe extern "C" fn sift_cgord_leaf_numeric(
    s: *const SiftColSchema,
    d: *const SiftColDef,
) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `s` and `d`.
    unsafe { (*d).col_type == SIFT_COLT_NUMERIC && sift_crun_leaf_ok(s, d) }
}

/// # Safety
/// `s` and `d` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cgord_leaf_array_ok(
    s: *const SiftColSchema,
    d: *const SiftColDef,
) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `s` and `d`.
    if unsafe { sift_cgord_leaf_ok(s, d) || sift_cgord_leaf_numeric(s, d) } {
        return true;
    }
    // SAFETY: `d` is valid.
    let dr = unsafe { &*d };
    // SAFETY: `dr.path` is valid.
    let has_path = unsafe { def_has_path(dr) };
    // SAFETY: `d` is valid.
    let is_text = unsafe { sift_cgord_leaf_text(d) };
    dr.kind == SIFT_COLK_SCALAR
        && dr.parent < 0
        && !has_path
        && (dr.flags & SIFT_COLD_LOSSY) == 0
        && is_text
}

/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cgord_leaf_time(d: *const SiftColDef) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `d`.
    let col_type = unsafe { (*d).col_type };
    matches!(
        col_type,
        SIFT_COLT_DATE | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ
    )
}

pub extern "C" fn sift_cgord_layout_pick(want: u8, _nvals: u32) -> c_int {
    if want == SIFT_CGORD_OL_WHOLE {
        SIFT_CGORD_L_WHOLE
    } else if want == SIFT_CGORD_OL_COMPACT {
        SIFT_CGORD_L_COMPACT
    } else {
        SIFT_CGORD_L_AUTO
    }
}

fn parse_layout_word(word: &str) -> Result<u8, String> {
    match word {
        "auto" => Ok(SIFT_CGORD_OL_AUTO),
        "whole" => Ok(SIFT_CGORD_OL_WHOLE),
        "compact" => Ok(SIFT_CGORD_OL_COMPACT),
        "sequence" => Err("the layout sequence is not built in this version".to_owned()),
        other => Err(format!(
            "unknown layout \"{other}\" (auto, whole or compact)"
        )),
    }
}

/// # Safety
/// `opt`, `s` (optional), `names`, and `want` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cgord_layout_parse(
    opt: *const c_char,
    s: *const SiftColSchema,
    names: *const *const c_char,
    want: *mut u8,
) -> *const c_char {
    let raw = if opt.is_null() {
        ""
    } else {
        // SAFETY: caller guarantees valid C string.
        match core::str::from_utf8(unsafe { cstr_bytes(opt) }) {
            Ok(v) => v,
            Err(_) => return c"invalid order_layout option".as_ptr(),
        }
    };
    let p = raw.trim_matches(' ');
    if p.is_empty() {
        return ptr::null();
    }
    if !p.contains(':') {
        let layout = match parse_layout_word(p) {
            Ok(l) => l,
            Err(msg) => {
                // SAFETY: allocates in `CurrentMemoryContext`.
                return unsafe { host_strdup_bytes(ptr::null_mut(), msg.as_bytes()) };
            }
        };
        if !s.is_null() && !want.is_null() {
            // SAFETY: `s` is valid.
            let sr = unsafe { &*s };
            for c in 0..(sr.ncols.max(0) as usize) {
                // SAFETY: `c < sr.ncols`.
                if unsafe { sift_cgord_leaf_ok(s, sr.cols.add(c)) } {
                    // SAFETY: `c < sr.ncols`.
                    unsafe { *want.add(c) = layout };
                }
            }
        }
        return ptr::null();
    }
    let mut seen = [false; SIFT_COL_MAX_COLS];
    for item in p.split(';') {
        if item.is_empty() {
            continue;
        }
        let Some((lhs, rhs)) = item.split_once(':') else {
            return c"expected 'layout: column, column; layout: column'".as_ptr();
        };
        let layout = match parse_layout_word(lhs.trim_matches(' ')) {
            Ok(l) => l,
            Err(msg) => {
                // SAFETY: allocates in `CurrentMemoryContext`.
                return unsafe { host_strdup_bytes(ptr::null_mut(), msg.as_bytes()) };
            }
        };
        let list = rhs.trim_matches(' ');
        if list.is_empty() {
            return c"empty column list".as_ptr();
        }
        let mut on = [false; SIFT_COL_MAX_COLS];
        let mut nul = Vec::with_capacity(list.len() + 1);
        nul.extend_from_slice(list.as_bytes());
        nul.push(0);
        // SAFETY: `nul` is NUL-terminated; `s`, `names` valid.
        let err = unsafe {
            resolve_leaf_list_c(
                nul.as_ptr().cast::<c_char>(),
                s,
                names,
                on.as_mut_ptr(),
                |sc, def| sift_cgord_leaf_ok(sc, def),
                c"not an integer, date or timestamp column".as_ptr(),
            )
        };
        if !err.is_null() {
            return err;
        }
        if !s.is_null() && !want.is_null() {
            // SAFETY: `s` is valid.
            let sr = unsafe { &*s };
            for (c, &is_on) in on
                .iter()
                .enumerate()
                .take((sr.ncols.max(0) as usize).min(SIFT_COL_MAX_COLS))
            {
                if is_on {
                    if seen[c] {
                        // SAFETY: `names` has `sr.ncols` C strings.
                        let cname = String::from_utf8_lossy(unsafe { cstr_bytes(*names.add(c)) });
                        let msg = format!("column \"{cname}\" is in two layouts");
                        // SAFETY: allocates in `CurrentMemoryContext`.
                        return unsafe { host_strdup_bytes(ptr::null_mut(), msg.as_bytes()) };
                    }
                    seen[c] = true;
                    // SAFETY: `c < sr.ncols`.
                    unsafe { *want.add(c) = layout };
                }
            }
        }
    }
    ptr::null()
}

// ============================================================================
// 2. Text ranking (`text.c`)
// ============================================================================

fn cmp_bytes(a: &[u8], b: &[u8]) -> c_int {
    match a.cmp(b) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// # Safety
/// `a` (`la` bytes) and `b` (`lb` bytes) must be readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cgord_str_order(
    a: *const c_char,
    la: u32,
    b: *const c_char,
    lb: u32,
    collid: u32,
) -> c_int {
    // SAFETY: `a` readable for `la` bytes.
    let sa = unsafe { opt_slice(a.cast::<u8>(), la as usize) };
    // SAFETY: `b` readable for `lb` bytes.
    let sb = unsafe { opt_slice(b.cast::<u8>(), lb as usize) };
    let cmp_fn = load_cgord_strcmp();
    let c = match cmp_fn {
        Some(f) => {
            // SAFETY: invokes host collation comparator.
            unsafe { f(a, la, b, lb, collid) }
        }
        None => cmp_bytes(sa, sb),
    };
    if c != 0 { c } else { cmp_bytes(sa, sb) }
}

/// # Safety
/// `d` must be a valid `SiftCDictC`.
pub unsafe extern "C" fn sift_cgord_text_order(d: *const SiftCDictC, collid: u32) -> *mut u32 {
    if d.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees valid `d`.
    let dr = unsafe { &*d };
    let n = dr.n as usize;
    let mut ents: Vec<(*const c_char, u32, u32)> = Vec::with_capacity(n);
    for code in 0..dr.n {
        let mut slen = 0u32;
        // SAFETY: `code < dr.n`.
        let sp = unsafe { sift_cdict_str(d, code, &mut slen) };
        ents.push((sp, slen, code));
    }
    ents.sort_unstable_by(|&(pa, la, _), &(pb, lb, _)| {
        // SAFETY: `pa` and `pb` point into `dr.bytes`.
        let c = unsafe { sift_cgord_str_order(pa, la, pb, lb, collid) };
        c.cmp(&0)
    });
    // SAFETY: allocates `(n + 1) * 4` bytes in `CurrentMemoryContext`.
    let order = unsafe { host_alloc(ptr::null_mut(), (n + 1) * 4, 4, false) }.cast::<u32>();
    if !order.is_null() {
        for (r, &(_, _, code)) in ents.iter().enumerate() {
            // SAFETY: `r < n`.
            unsafe { *order.add(r) = code };
        }
    }
    order
}

/// # Safety
/// `order` must have `nstr` readable entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cgord_text_ranks(order: *const u32, nstr: u32) -> *mut i64 {
    let n = nstr as usize;
    // SAFETY: allocates `(n + 1) * 8` bytes in `CurrentMemoryContext`.
    let rank = unsafe { host_alloc(ptr::null_mut(), (n + 1) * 8, 8, false) }.cast::<i64>();
    if rank.is_null() || order.is_null() {
        return rank;
    }
    for r in 0..n {
        // SAFETY: `order[r] < n`.
        let code = unsafe { *order.add(r) } as usize;
        // SAFETY: `code < n`.
        unsafe { *rank.add(code) = r as i64 };
    }
    rank
}

// ============================================================================
// 3. Payoff & knobs (`gorder.c`)
// ============================================================================

fn approx_lg2(mut x: f64) -> f64 {
    if x < 1.0 {
        return 0.0;
    }
    let mut b = 0.0;
    while x >= 2.0 {
        x /= 2.0;
        b += 1.0;
    }
    b + (x - 1.0)
}

/// # Safety
/// `z` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cgord_pay(z: *const SiftCGOrdZonesC, out: *mut SiftCGOrdPayC) {
    if z.is_null() || out.is_null() {
        return;
    }
    // SAFETY: `out` is writable.
    unsafe { *out = SiftCGOrdPayC::default() };
    // SAFETY: caller guarantees valid `z`.
    let zr = unsafe { &*z };
    let nsb = zr.nsb as usize;
    if nsb == 0 || zr.min.is_null() || zr.max.is_null() || zr.nvals.is_null() {
        return;
    }
    // SAFETY: `min`, `max`, `nvals` have `nsb` entries.
    let mins = unsafe { core::slice::from_raw_parts(zr.min, nsb) };
    // SAFETY: `max` has `nsb` entries.
    let maxs = unsafe { core::slice::from_raw_parts(zr.max, nsb) };
    // SAFETY: `nvals` has `nsb` entries.
    let nvs = unsafe { core::slice::from_raw_parts(zr.nvals, nsb) };

    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    let mut nv = 0.0f64;
    for u in 0..nsb {
        if nvs[u] > 0 {
            lo = lo.min(mins[u]);
            hi = hi.max(maxs[u]);
            nv += f64::from(nvs[u]);
        }
    }
    if nv == 0.0 {
        return;
    }
    let mut units = 0.0f64;
    let mut blocks = 0.0f64;
    let mut probes = 0u32;
    for t in 0..SIFT_CGORD_PAY_PROBES {
        let mut u0 =
            ((2 * (t as u64) + 1) * (nsb as u64) / (2 * SIFT_CGORD_PAY_PROBES as u64)) as usize;
        while u0 < nsb && nvs[u0] == 0 {
            u0 += 1;
        }
        if u0 >= nsb {
            continue;
        }
        let b = mins[u0] / 2 + maxs[u0] / 2;
        let mut n = 0.0f64;
        let mut bl = 0.0f64;
        for u in 0..nsb {
            if nvs[u] > 0 && mins[u] <= b && b <= maxs[u] {
                let width = (maxs[u] as f64) - (mins[u] as f64) + 1.0;
                n += 1.0;
                bl += SIFT_CGORD_PAY_UNIT_BLOCKS
                    + f64::from(nvs[u]) * approx_lg2(width).max(1.0) / 8.0 / 8192.0
                        * SIFT_CGORD_PAY_UNIT_BITS;
            }
        }
        units += n;
        blocks += bl;
        probes += 1;
    }
    if probes == 0 {
        return;
    }
    let p_f = f64::from(probes);
    let out_units = units / p_f;
    let out_blocks = blocks / p_f;
    let saved = out_blocks * SIFT_CGORD_PAY_BLOCK;
    let range = (hi as f64) - (lo as f64);
    let dup = if range + 1.0 < nv {
        nv / (range + 1.0)
    } else {
        1.0
    };
    let bits = approx_lg2(1.0 + range / nv)
        + 2.0
        + (approx_lg2(zr.rows.max(2) as f64) + 2.5 - approx_lg2(dup)).max(1.0);
    let bytes = nv * bits / 8.0;
    // SAFETY: `out` is writable.
    unsafe {
        *out = SiftCGOrdPayC {
            units: out_units,
            blocks: out_blocks,
            saved,
            bytes,
            complete: saved > bytes,
        };
    }
}

pub extern "C" fn sift_cgord_ends() -> u32 {
    #[cfg(feature = "testing")]
    {
        let v = sift_test_col_gorder_ends.load(core::sync::atomic::Ordering::Relaxed);
        if v > 0 {
            return v as u32;
        }
    }
    SIFT_CGORD_ENDS
}

pub extern "C" fn sift_cgord_rows() -> u32 {
    #[cfg(feature = "testing")]
    {
        if sift_test_col_gorder_rows.load(core::sync::atomic::Ordering::Relaxed)
            == SIFT_CGORD_ROWS as c_int
        {
            return SIFT_CGORD_ROWS;
        }
    }
    SIFT_CGORD_ROWS_FINE
}

// ============================================================================
// 4. Block builder (`build_block`, `sift_cgord_build*`)
// ============================================================================

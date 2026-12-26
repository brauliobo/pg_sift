//! C-ABI FFI exports for Format 1 key-cut merge bounds and unit sizing
//! (`src/col/f1/order/bound.h`, `src/col/f1/am.h`), replacing the pure logic of
//! `src/col/f1/order/{bound.c,units.c}`.

use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLS_F4;
use sift_abi::col::SIFT_COLS_F8;
use sift_abi::format::SIFT_BOUND_COMPS;
use sift_abi::format::SIFT_BOUND_PAYLOAD;

use sift_f1_store::dir_substrate::wire::SiftBound;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::f1::core::{SiftColBatchC, bit_test};

#[inline]
fn crun_key(def: &SiftColDef, key: i64) -> i64 {
    if (def.store == SIFT_COLS_F4 || def.store == SIFT_COLS_F8) && key == -1 {
        0
    } else {
        key
    }
}

const ORDER_DEFAULT_ROWS: u32 = 1024;
const ORDER_MAX_ROWS: u32 = 32_768;

/// C-ABI mirror of `OrderCtx` in `src/col/f1/order/bound.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct OrderCtxC {
    pub schema: *const SiftColSchema,
    pub leaf: *const c_int,
    pub nleaf: c_int,
}

/// C-ABI mirror of `BoundKey` in `src/col/f1/order/bound.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BoundKeyC {
    pub k: [i64; SIFT_BOUND_COMPS],
    pub nul: [bool; SIFT_BOUND_COMPS],
    pub has_tid: bool,
    pub tid: u64,
    pub rows: u32,
}

/// C-ABI mirror of `SiftBound` in `src/core/range.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftBoundC {
    pub len: u8,
    pub ncomp: u8,
    pub bytes: [u8; SIFT_BOUND_PAYLOAD],
}

#[inline]
fn lowest_bound() -> BoundKeyC {
    BoundKeyC {
        k: [i64::MIN; SIFT_BOUND_COMPS],
        nul: [false; SIFT_BOUND_COMPS],
        has_tid: false,
        tid: 0,
        rows: 0,
    }
}

#[inline]
fn bound_to_c(b: SiftBound) -> SiftBoundC {
    SiftBoundC {
        len: b.len,
        ncomp: b.ncomp,
        bytes: b.bytes,
    }
}

#[inline]
fn bound_from_c(b: &SiftBoundC) -> SiftBound {
    SiftBound {
        len: b.len,
        ncomp: b.ncomp,
        bytes: b.bytes,
    }
}

/// Packs `bk` into a `SiftBound` (`sift_colk_bound_pack`).
///
/// # Safety
/// `ctx`, `bk`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colk_bound_pack(
    ctx: *const OrderCtxC,
    bk: *const BoundKeyC,
    out: *mut SiftBoundC,
) {
    if ctx.is_null() || bk.is_null() || out.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `ctx` and `bk`.
    let (cr, br) = unsafe { (&*ctx, &*bk) };
    let mut b = SiftBound::empty();
    let nb = (cr.nleaf.max(0) as usize).min(SIFT_BOUND_COMPS);
    for t in 0..nb {
        if br.nul[t] {
            let _ = b.push_null();
        } else {
            let _ = b.push_i64(br.k[t]);
        }
    }
    if br.has_tid {
        let _ = b.push_tid(br.tid);
    }
    // SAFETY: `out` is writable.
    unsafe { *out = bound_to_c(b) };
}

/// Unpacks a `SiftBound` into `BoundKey` (`sift_colk_bound_unpack`).
///
/// # Safety
/// `ctx`, `b`, and `bk` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colk_bound_unpack(
    ctx: *const OrderCtxC,
    b: *const SiftBoundC,
    bk: *mut BoundKeyC,
) {
    if ctx.is_null() || b.is_null() || bk.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `ctx` and `b`.
    let (cr, br) = unsafe { (&*ctx, &*b) };
    let sb = bound_from_c(br);
    let mut out = lowest_bound();
    let nb = (cr.nleaf.max(0) as usize).min(SIFT_BOUND_COMPS);
    for t in 0..nb {
        match sb.comp(t as u32) {
            sift_f1_store::dir_substrate::wire::SiftComp::Value(v) => {
                out.k[t] = v;
                out.nul[t] = false;
            }
            sift_f1_store::dir_substrate::wire::SiftComp::Null => {
                out.k[t] = 0;
                out.nul[t] = true;
            }
            sift_f1_store::dir_substrate::wire::SiftComp::None => {
                out.nul[t] = false;
            }
        }
    }
    if let Some(tid) = sb.tid() {
        out.has_tid = true;
        out.tid = tid;
    }
    // SAFETY: `bk` is writable.
    unsafe { *bk = out };
}

fn row_order(ctx: &OrderCtxC, b: &SiftColBatchC, x: u32, y: u32) -> Ordering {
    let nb = (ctx.nleaf.max(0) as usize).min(SIFT_BOUND_COMPS);
    // SAFETY: `ctx.schema` is valid.
    let cols = unsafe { (*ctx.schema).cols };
    for t in 0..nb {
        // SAFETY: `t < ctx.nleaf`.
        let leaf = unsafe { *ctx.leaf.add(t) } as usize;
        // SAFETY: `leaf < schema.ncols`.
        let cv = unsafe { &*b.col.add(leaf) };
        // SAFETY: `cv.nulls` covers `x` and `y` when non-null.
        let nx = unsafe { bit_test(cv.nulls, x) };
        // SAFETY: `cv.nulls` covers `y` when non-null.
        let ny = unsafe { bit_test(cv.nulls, y) };
        if nx || ny {
            if nx != ny {
                return if nx {
                    Ordering::Greater
                } else {
                    Ordering::Less
                };
            }
            continue;
        }
        // SAFETY: `leaf < schema.ncols` and `x, y < cv.n`.
        let def = unsafe { &*cols.add(leaf) };
        // SAFETY: `x < cv.n`.
        let kx = crun_key(def, unsafe { *cv.key.add(x as usize) });
        // SAFETY: `y < cv.n`.
        let ky = crun_key(def, unsafe { *cv.key.add(y as usize) });
        if kx != ky {
            return kx.cmp(&ky);
        }
    }
    if (ctx.nleaf as usize) > SIFT_BOUND_COMPS {
        Ordering::Equal
    } else {
        // SAFETY: `x, y < b.nrows`.
        let (tx, ty) = unsafe { (*b.keys.add(x as usize), *b.keys.add(y as usize)) };
        tx.cmp(&ty)
    }
}

/// Extracts the minimum or maximum row bound of batch `b` (`sift_colk_batch_bound`).
///
/// # Safety
/// `ctx`, `b`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colk_batch_bound(
    ctx: *const OrderCtxC,
    b: *const SiftColBatchC,
    last: bool,
    out: *mut SiftBoundC,
) -> bool {
    if ctx.is_null() || b.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `ctx` and `b`.
    let (cr, br) = unsafe { (&*ctx, &*b) };
    if br.nrows == 0 || cr.nleaf <= 0 {
        return false;
    }
    let mut best = 0u32;
    for r in 1..br.nrows {
        let ord = row_order(cr, br, r, best);
        if if last {
            ord != Ordering::Less
        } else {
            ord == Ordering::Less
        } {
            best = r;
        }
    }
    let mut sb = SiftBound::empty();
    let nb = (cr.nleaf as usize).min(SIFT_BOUND_COMPS);
    // SAFETY: `cr.schema` is valid.
    let cols = unsafe { (*cr.schema).cols };
    for t in 0..nb {
        // SAFETY: `t < cr.nleaf`.
        let leaf = unsafe { *cr.leaf.add(t) } as usize;
        // SAFETY: `leaf < schema.ncols`.
        let cv = unsafe { &*br.col.add(leaf) };
        // SAFETY: `cv.nulls` covers `best` when non-null.
        if unsafe { bit_test(cv.nulls, best) } {
            let _ = sb.push_null();
        } else {
            // SAFETY: `leaf < schema.ncols` and `best < cv.n`.
            let k = crun_key(unsafe { &*cols.add(leaf) }, unsafe {
                *cv.key.add(best as usize)
            });
            let _ = sb.push_i64(k);
        }
    }
    if (cr.nleaf as usize) <= SIFT_BOUND_COMPS {
        // SAFETY: `best < br.nrows`.
        let _ = sb.push_tid(unsafe { *br.keys.add(best as usize) });
    }
    // SAFETY: `out` is writable.
    unsafe { *out = bound_to_c(sb) };
    true
}

/// Compares row `r` of batch `b` against `bk` (`sift_colk_bound_cmp`).
///
/// # Safety
/// `ctx`, `b`, and `bk` must be valid.
pub unsafe extern "C" fn sift_colk_bound_cmp(
    ctx: *const OrderCtxC,
    b: *const SiftColBatchC,
    r: u32,
    bk: *const BoundKeyC,
) -> c_int {
    if ctx.is_null() || b.is_null() || bk.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `ctx`, `b`, `bk`.
    let (cr, br, bkr) = unsafe { (&*ctx, &*b, &*bk) };
    let nb = (cr.nleaf.max(0) as usize).min(SIFT_BOUND_COMPS);
    // SAFETY: `cr.schema` is valid.
    let cols = unsafe { (*cr.schema).cols };
    for t in 0..nb {
        // SAFETY: `t < cr.nleaf`.
        let leaf = unsafe { *cr.leaf.add(t) } as usize;
        // SAFETY: `leaf < schema.ncols`.
        let cv = unsafe { &*br.col.add(leaf) };
        // SAFETY: `cv.nulls` covers `r` when non-null.
        let nr = unsafe { bit_test(cv.nulls, r) };
        if nr || bkr.nul[t] {
            if nr != bkr.nul[t] {
                return if nr { 1 } else { -1 };
            }
            continue;
        }
        // SAFETY: `leaf < schema.ncols` and `r < cv.n`.
        let kr = crun_key(unsafe { &*cols.add(leaf) }, unsafe {
            *cv.key.add(r as usize)
        });
        if kr != bkr.k[t] {
            return if kr < bkr.k[t] { -1 } else { 1 };
        }
    }
    if !bkr.has_tid {
        return 0;
    }
    // SAFETY: `r < br.nrows`.
    let tid = unsafe { *br.keys.add(r as usize) };
    match tid.cmp(&bkr.tid) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// `qsort` comparator for `BoundKey` (`sift_colk_bound_order`).
///
/// # Safety
/// `a` and `b` must point to valid `BoundKeyC` values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colk_bound_order(a: *const c_void, b: *const c_void) -> c_int {
    if a.is_null() || b.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `BoundKeyC` pointers.
    let (x, y) = unsafe { (&*a.cast::<BoundKeyC>(), &*b.cast::<BoundKeyC>()) };
    for t in 0..SIFT_BOUND_COMPS {
        if x.nul[t] != y.nul[t] {
            return if x.nul[t] { 1 } else { -1 };
        }
        if !x.nul[t] && x.k[t] != y.k[t] {
            return if x.k[t] < y.k[t] { -1 } else { 1 };
        }
    }
    if x.has_tid != y.has_tid {
        return if x.has_tid { 1 } else { -1 };
    }
    if !x.has_tid {
        return 0;
    }
    match x.tid.cmp(&y.tid) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// Picks the slice boundary point aligned within `slack_pct` (`sift_colk_slice_bound`).
///
/// # Safety
/// `bk` must hold `n >= 1` sorted `BoundKeyC` entries; `depth` may be null or writable.
pub unsafe extern "C" fn sift_colk_slice_bound(
    bk: *const BoundKeyC,
    n: u64,
    j: c_int,
    nslices: c_int,
    slack_pct: u32,
    depth: *mut u32,
) -> *const BoundKeyC {
    if bk.is_null() || n == 0 || nslices <= 0 {
        return ptr::null();
    }
    let nu = n as usize;
    // SAFETY: caller guarantees `bk` holds `nu` readable entries.
    let slice = unsafe { slice::from_raw_parts(bk, nu) };
    let total: u64 = slice.iter().map(|e| u64::from(e.rows)).sum();
    let want = (total * (j.max(0) as u64)) / (nslices as u64);
    let slack = (total / (nslices as u64)) * u64::from(slack_pct) / 100;
    let mut exact = nu - 1;
    let mut before = 0u64;
    for (i, e) in slice.iter().enumerate() {
        if before >= want {
            exact = i;
            break;
        }
        before += u64::from(e.rows);
    }
    let bound_depth = |e: &BoundKeyC| -> u32 {
        if e.k[1] == i64::MIN && !e.nul[1] {
            1
        } else {
            2
        }
    };
    let mut best: Option<(usize, u64)> = None;
    let mut seen = 0u64;
    for (i, e) in slice.iter().enumerate() {
        let gap = seen.abs_diff(want);
        if gap <= slack && bound_depth(e) == 1 && best.is_none_or(|(_, bg)| gap < bg) {
            best = Some((i, gap));
        }
        seen += u64::from(e.rows);
    }
    let pick = best.map_or(exact, |(i, _)| i);
    if !depth.is_null() {
        // SAFETY: `depth` is writable.
        unsafe {
            *depth = if best.is_some() {
                1
            } else {
                bound_depth(&slice[exact])
            };
        }
    }
    // SAFETY: `pick < nu`.
    unsafe { bk.add(pick) }
}

/// Checks whether a key-cut segment should cut after a unit (`sift_colk_cut_near`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_colk_cut_near(held: u64, due_at: u64, slack_pct: u32, open: bool) -> bool {
    held >= due_at && (!open || held - due_at >= (due_at / 100) * u64::from(slack_pct))
}

/// Estimated per-row memory bytes in a key-cut sort window (`sift_colk_row_bytes`).
///
/// # Safety
/// `schema` must be valid.
pub unsafe extern "C" fn sift_colk_row_bytes(schema: *const SiftColSchema) -> u64 {
    if schema.is_null() {
        return 32;
    }
    // SAFETY: caller guarantees valid `schema`.
    let ncols = unsafe { (*schema).ncols }.max(0) as u64;
    32 + ncols * 16
}

/// Clamps key-cut unit row aim into `[64, ORDER_MAX_ROWS]` (`sift_colk_unit_rows`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_colk_unit_rows(aim: u32) -> u32 {
    if aim == 0 {
        ORDER_DEFAULT_ROWS
    } else {
        aim.clamp(64, ORDER_MAX_ROWS)
    }
}

use crate::core::{SiftColBatchC, bit_test};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use core::cmp::Ordering;
use core::ffi::c_int;
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8};
use sift_abi::format::SIFT_BOUND_COMPS;
use sift_f1_store::dir_substrate::wire::SiftBound;
use sift_pg_base::guard::opt_slice;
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
pub use sift_pg_col::host::types::OrderCtxC;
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
pub use sift_pg_col::host::types::SiftBoundC;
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
pub unsafe fn sift_colk_bound_pack(ctx: &OrderCtxC, bk: &BoundKeyC, out: *mut SiftBoundC) {
    if out.is_null() {
        return;
    }
    let (cr, br) = (&*ctx, &*bk);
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
    unsafe { *out = bound_to_c(b) };
}
pub unsafe fn sift_colk_bound_unpack(ctx: &OrderCtxC, b: *const SiftBoundC, bk: *mut BoundKeyC) {
    unsafe {
        if b.is_null() || bk.is_null() {
            return;
        }
        let (cr, br) = (ctx, &*b);
        let sb = bound_from_c(br);
        let mut out = lowest_bound();
        let nb = (cr.nleaf.max(0) as usize).min(SIFT_BOUND_COMPS);
        for t in 0..nb {
            match sb.comp(t as u32) {
                (sift_f1_store::dir_substrate::wire::SiftComp::Value, v) => {
                    out.k[t] = v;
                    out.nul[t] = false;
                }
                (sift_f1_store::dir_substrate::wire::SiftComp::Null, _) => {
                    out.k[t] = 0;
                    out.nul[t] = true;
                }
                (sift_f1_store::dir_substrate::wire::SiftComp::None, _) => {
                    out.nul[t] = false;
                }
            }
        }
        if let Some(tid) = sb.tid() {
            out.has_tid = true;
            out.tid = tid;
        }
        *bk = out;
    }
}
fn row_order(ctx: &OrderCtxC, b: crate::abi::F1BatchView<'_>, x: u32, y: u32) -> Ordering {
    unsafe {
        let nb = (ctx.nleaf.max(0) as usize).min(SIFT_BOUND_COMPS);
        let Some(sv) = crate::abi::F1SchemaView::from_ptr(ctx.schema) else {
            return Ordering::Equal;
        };
        let cols = b.cols();
        let nrows = b.rows();
        for &leaf_i in opt_slice(ctx.leaf, nb) {
            let leaf = leaf_i as usize;
            let cv = &cols[leaf];
            let nx = bit_test(cv.nulls, x);
            let ny = bit_test(cv.nulls, y);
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
            let def = &sv.cols()[leaf];
            let ckeys = opt_slice(cv.key, nrows);
            let kx = crun_key(def, ckeys[x as usize]);
            let ky = crun_key(def, ckeys[y as usize]);
            if kx != ky {
                return kx.cmp(&ky);
            }
        }
        if (ctx.nleaf as usize) > SIFT_BOUND_COMPS {
            Ordering::Equal
        } else {
            let tids = b.tids();
            tids[x as usize].cmp(&tids[y as usize])
        }
    }
}
pub unsafe fn sift_colk_batch_bound(
    ctx: &OrderCtxC,
    b: *const SiftColBatchC,
    last: bool,
    out: *mut SiftBoundC,
) -> bool {
    unsafe {
        let Some(bv) = crate::abi::F1BatchView::from_ptr(b) else {
            return false;
        };
        if out.is_null() || bv.rows() == 0 || ctx.nleaf <= 0 {
            return false;
        }
        let cr = ctx;
        let mut best = 0u32;
        for r in 1..(bv.rows() as u32) {
            let ord = row_order(cr, bv, r, best);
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
        let Some(sv) = crate::abi::F1SchemaView::from_ptr(cr.schema) else {
            return false;
        };
        let bcols = bv.cols();
        let nrows = bv.rows();
        for &leaf_i in opt_slice(cr.leaf, nb) {
            let leaf = leaf_i as usize;
            let cv = &bcols[leaf];
            if bit_test(cv.nulls, best) {
                let _ = sb.push_null();
            } else {
                let k = crun_key(&sv.cols()[leaf], opt_slice(cv.key, nrows)[best as usize]);
                let _ = sb.push_i64(k);
            }
        }
        if (cr.nleaf as usize) <= SIFT_BOUND_COMPS {
            let _ = sb.push_tid(bv.tids()[best as usize]);
        }
        *out = bound_to_c(sb);
        true
    }
}
pub unsafe fn sift_colk_bound_cmp(
    ctx: *const OrderCtxC,
    b: *const SiftColBatchC,
    r: u32,
    bk: *const BoundKeyC,
) -> c_int {
    unsafe {
        if ctx.is_null() || b.is_null() || bk.is_null() {
            return 0;
        }
        let (cr, br, bkr) = (&*ctx, &*b, &*bk);
        let nb = (cr.nleaf.max(0) as usize).min(SIFT_BOUND_COMPS);
        let sc = &*cr.schema;
        let ncols = sc.ncols.max(0) as usize;
        let cols = opt_slice(sc.cols, ncols);
        let bcols = opt_slice(br.col, ncols);
        let nrows = br.nrows as usize;
        for (t, &leaf_i) in opt_slice(cr.leaf, nb).iter().enumerate() {
            let leaf = leaf_i as usize;
            let cv = &bcols[leaf];
            let nr = bit_test(cv.nulls, r);
            if nr || bkr.nul[t] {
                if nr != bkr.nul[t] {
                    return if nr { 1 } else { -1 };
                }
                continue;
            }
            let kr = crun_key(&cols[leaf], opt_slice(cv.key, nrows)[r as usize]);
            if kr != bkr.k[t] {
                return if kr < bkr.k[t] { -1 } else { 1 };
            }
        }
        if !bkr.has_tid {
            return 0;
        }
        let tid = opt_slice(br.keys, nrows)[r as usize];
        match tid.cmp(&bkr.tid) {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        }
    }
}
pub unsafe fn sift_colk_bound_order(a: *const BoundKeyC, b: *const BoundKeyC) -> c_int {
    if a.is_null() || b.is_null() {
        return 0;
    }
    let (x, y) = unsafe { (&*a, &*b) };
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
pub unsafe fn sift_colk_slice_bound(
    bk: *const BoundKeyC,
    n: u64,
    j: c_int,
    nslices: c_int,
    slack_pct: u32,
    depth: *mut u32,
) -> *const BoundKeyC {
    unsafe {
        if bk.is_null() || n == 0 || nslices <= 0 {
            return ptr::null();
        }
        let nu = n as usize;
        let slice = crate::guard::opt_slice(bk, nu);
        let total: u64 = slice.iter().map(|e| u64::from(e.rows)).sum();
        let want = (total * (j.max(0) as u64)) / (nslices as u64);
        let slack = (total / (nslices as u64)) * u64::from(slack_pct) / 100;
        let (mut exact, mut before) = (nu - 1, 0u64);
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
            *depth = if best.is_some() {
                1
            } else {
                bound_depth(&slice[exact])
            };
        }
        bk.add(pick)
    }
}
pub fn sift_colk_cut_near(held: u64, due_at: u64, slack_pct: u32, open: bool) -> bool {
    held >= due_at && (!open || held - due_at >= (due_at / 100) * u64::from(slack_pct))
}
pub unsafe fn sift_colk_row_bytes(schema: *const SiftColSchema) -> u64 {
    let ncols = unsafe { schema.as_ref().map_or(0, |s| s.ncols) }.max(0) as u64;
    32 + ncols * 16
}
pub fn sift_colk_unit_rows(aim: u32) -> u32 {
    if aim == 0 {
        ORDER_DEFAULT_ROWS
    } else {
        aim.clamp(64, ORDER_MAX_ROWS)
    }
}

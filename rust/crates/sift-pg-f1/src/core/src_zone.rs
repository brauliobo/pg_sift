use crate::consts::{SIFT_SRCZONE_MAX, SSN_ISNULL};
use crate::core::ctest::{
    SIFT_COL_CMP_GE, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE, SIFT_COL_CMP_NOTNULL,
    SiftColPredC,
};
use crate::guard::opt_slice;
use crate::table::col::dict::SiftColValueC;
use crate::table::host_helpers::host_alloc;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
pub use sift_pg_col::host::types::SiftColPruneC;
/// C-ABI mirror of `SiftSrcPrune` in `src/col/f1/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSrcPruneC {
    pub leaf: c_int,
    pub lo: i64,
    pub hi: i64,
    pub nvals: c_int,
    pub vals: *const i64,
    pub any: bool,
    pub nkids: c_int,
    pub kids: *const SiftSrcPruneC,
    pub nulltest: c_int,
    pub strs: *mut SiftColValueC,
}
sift_pg_base::from_zeros!(SiftSrcPruneC);
/// C-ABI mirror of `SiftSrcConst` in `src/col/f1/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcConstC {
    pub unknown: bool,
    pub isnull: bool,
    pub v: i64,
}
/// C-ABI mirror of `SiftSrcZoneTests` in `src/col/f1/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcZoneTestsC {
    pub zfor: *const SiftSrcPruneC,
    pub zone: *mut SiftColPruneC,
    pub nzone: c_int,
    pub zpred: *mut SiftColPredC,
    pub nzpred: c_int,
    pub zvals: [*const i64; SIFT_SRCZONE_MAX],
}
#[inline]
unsafe fn leaf_of(col: *const c_int, leaf: c_int) -> c_int {
    if col.is_null() {
        leaf
    } else {
        unsafe { *col.add(leaf as usize) }
    }
}
#[inline]
fn zone_npreds(z: &SiftSrcPruneC) -> usize {
    if z.nulltest != 0 || !z.strs.is_null() {
        1
    } else {
        2
    }
}
fn make_pred(col: c_int, op: u32, nvals: c_int, vals: *const SiftColValueC) -> SiftColPredC {
    SiftColPredC {
        col,
        op: op as i32,
        nvals,
        vals,
        collid: 0,
        exc_pass: false,
    }
}
fn zone_preds(
    cxt: *mut HostMemCtx,
    z: &SiftSrcPruneC,
    leaf: c_int,
    vals: *mut SiftColValueC,
    out: &mut [SiftColPredC],
) -> usize {
    unsafe {
        if !z.strs.is_null() {
            out[0] = make_pred(leaf, SIFT_COL_CMP_IN, z.nvals, z.strs);
            return 1;
        }
        if z.nulltest != 0 {
            let op = if z.nulltest == SSN_ISNULL {
                SIFT_COL_CMP_ISNULL
            } else {
                SIFT_COL_CMP_NOTNULL
            };
            out[0] = make_pred(leaf, op, 0, ptr::null());
            return 1;
        }
        (*vals).v = z.lo as usize;
        (*vals.add(1)).v = z.hi as usize;
        out[0] = make_pred(leaf, SIFT_COL_CMP_GE, 1, vals);
        out[1] = make_pred(leaf, SIFT_COL_CMP_LE, 1, vals.add(1));
        if z.nvals > 0 && !z.vals.is_null() {
            let nv = z.nvals as usize;
            let set =
                host_alloc(cxt, nv * size_of::<SiftColValueC>(), 8, true).cast::<SiftColValueC>();
            let src = crate::guard::opt_slice(z.vals, nv);
            for (i, &val) in src.iter().enumerate() {
                (*set.add(i)).v = val as usize;
            }
            out[1] = make_pred(leaf, SIFT_COL_CMP_IN, z.nvals, set);
        }
        2
    }
}
fn zone_preds_same(p: &[SiftColPredC], z: &SiftSrcPruneC, leaf: c_int, known: *const i64) -> bool {
    unsafe {
        if !z.strs.is_null() {
            return p[0].col == leaf && (p[0].op as u32) == SIFT_COL_CMP_IN && p[0].vals == z.strs;
        }
        if z.nulltest != 0 {
            let op = if z.nulltest == SSN_ISNULL {
                SIFT_COL_CMP_ISNULL
            } else {
                SIFT_COL_CMP_NOTNULL
            };
            return p[0].col == leaf && (p[0].op as u32) == op;
        }
        let p0_v = (*p[0].vals).v as i64;
        if p[0].col != leaf || (p[0].op as u32) != SIFT_COL_CMP_GE || p0_v != z.lo {
            return false;
        }
        if z.nvals == 0 {
            let p1_v = (*p[1].vals).v as i64;
            return (p[1].op as u32) == SIFT_COL_CMP_LE && p1_v == z.hi;
        }
        if (p[1].op as u32) != SIFT_COL_CMP_IN || p[1].nvals != z.nvals {
            return false;
        }
        if known == z.vals {
            return true;
        }
        let nv = z.nvals as usize;
        let zv = crate::guard::opt_slice(z.vals, nv);
        for (i, &val) in zv.iter().enumerate() {
            if (*p[1].vals.add(i)).v as i64 != val {
                return false;
            }
        }
        true
    }
}
fn const_passes(z: &SiftSrcPruneC, c: *const SiftSrcConstC) -> bool {
    unsafe {
        if !z.strs.is_null() || c.is_null() {
            return true;
        }
        let cr = &*c.add(z.leaf as usize);
        if cr.unknown {
            return true;
        }
        if z.nulltest != 0 {
            return cr.isnull == (z.nulltest == SSN_ISNULL);
        }
        if cr.isnull || cr.v < z.lo || cr.v > z.hi {
            return false;
        }
        if z.nvals <= 0 {
            return true;
        }
        let zv = crate::guard::opt_slice(z.vals, z.nvals.max(0) as usize);
        zv.contains(&cr.v)
    }
}
#[derive(Copy, Clone, Eq, PartialEq)]
enum ZoneTree {
    Test,
    All,
    None,
}
fn zone_tree(
    cxt: *mut HostMemCtx,
    col: *const c_int,
    absent: *const SiftSrcConstC,
    z: &SiftSrcPruneC,
    out: &mut SiftColPruneC,
) -> ZoneTree {
    unsafe {
        *out = SiftColPruneC {
            any: z.any,
            ..SiftColPruneC::default()
        };
        if z.nkids == 0 {
            let leaf = leaf_of(col, z.leaf);
            if leaf < 0 {
                return if const_passes(z, absent) {
                    ZoneTree::All
                } else {
                    ZoneTree::None
                };
            }
            let preds =
                host_alloc(cxt, 2 * size_of::<SiftColPredC>(), 8, true).cast::<SiftColPredC>();
            let vals =
                host_alloc(cxt, 2 * size_of::<SiftColValueC>(), 8, true).cast::<SiftColValueC>();
            let pslice = crate::guard::opt_slice_mut(preds, 2);
            out.npreds = zone_preds(cxt, z, leaf, vals, pslice) as i32;
            out.preds = preds;
            return ZoneTree::Test;
        }
        let nk = z.nkids as usize;
        let kids_ptr =
            host_alloc(cxt, nk * size_of::<SiftColPruneC>(), 8, true).cast::<SiftColPruneC>();
        let (src_kids, dst_kids) = (
            crate::guard::opt_slice(z.kids, nk),
            crate::guard::opt_slice_mut(kids_ptr, nk),
        );
        for sk in src_kids {
            let mut child = SiftColPruneC::default();
            match zone_tree(cxt, col, absent, sk, &mut child) {
                ZoneTree::Test => {
                    dst_kids[out.nkids as usize] = child;
                    out.nkids += 1;
                }
                ZoneTree::All => {
                    if z.any {
                        return ZoneTree::All;
                    }
                }
                ZoneTree::None => {
                    if !z.any {
                        return ZoneTree::None;
                    }
                }
            }
        }
        out.kids = kids_ptr;
        if out.nkids > 0 {
            ZoneTree::Test
        } else if z.any {
            ZoneTree::None
        } else {
            ZoneTree::All
        }
    }
}
pub unsafe extern "C" fn sift_srczone_preds(
    z: *mut SiftSrcZoneTestsC,
    cxt: *mut HostMemCtx,
    col: *const c_int,
    absent: *const SiftSrcConstC,
    prune: *const SiftSrcPruneC,
    nprune: c_int,
    out: *mut SiftColPredC,
) -> c_int {
    unsafe {
        if z.is_null() || out.is_null() {
            return 0;
        }
        let zr = &mut *z;
        let np = nprune.max(0) as usize;
        let pslice = opt_slice(prune, np);
        if zr.zfor != prune {
            zr.zfor = prune;
            zr.nzone = 0;
            zr.zone = host_alloc(cxt, (np + 1) * size_of::<SiftColPruneC>(), 8, true)
                .cast::<SiftColPruneC>();
            let mut none = false;
            for pe in pslice {
                if none {
                    break;
                }
                if pe.nkids == 0 && leaf_of(col, pe.leaf) >= 0 {
                    continue;
                }
                let mut c = SiftColPruneC::default();
                match zone_tree(cxt, col, absent, pe, &mut c) {
                    ZoneTree::Test => {
                        *zr.zone.add(zr.nzone as usize) = c;
                        zr.nzone += 1;
                    }
                    ZoneTree::All => {}
                    ZoneTree::None => none = true,
                }
            }
            if none {
                *zr.zone = SiftColPruneC {
                    any: true,
                    ..SiftColPruneC::default()
                };
                zr.nzone = 1;
            }
        }
        if zr.zpred.is_null() {
            zr.zpred = host_alloc(cxt, SIFT_SRCZONE_MAX * size_of::<SiftColPredC>(), 8, true)
                .cast::<SiftColPredC>();
        }
        let zpreds = crate::guard::opt_slice_mut(zr.zpred, SIFT_SRCZONE_MAX);
        let mut n = 0usize;
        for pe in pslice {
            if pe.nkids != 0 {
                continue;
            }
            let leaf = leaf_of(col, pe.leaf);
            if leaf < 0 {
                continue;
            }
            let len = zone_npreds(pe);
            if n + len > (zr.nzpred as usize)
                || !zone_preds_same(&zpreds[n..n + len], pe, leaf, zr.zvals[n])
            {
                let vals = host_alloc(cxt, 2 * size_of::<SiftColValueC>(), 8, true)
                    .cast::<SiftColValueC>();
                zone_preds(cxt, pe, leaf, vals, &mut zpreds[n..n + len]);
                zr.zvals[n] = if pe.strs.is_null() && pe.nvals > 0 {
                    pe.vals
                } else {
                    ptr::null()
                };
            }
            n += len;
        }
        zr.nzpred = n as i32;
        if n > 0 {
            sift_pg_base::guard::copy_opt(zr.zpred, out, n);
        }
        zr.nzpred
    }
}

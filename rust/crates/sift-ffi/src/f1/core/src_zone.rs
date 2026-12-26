//! C-ABI FFI exports for Format 1 scan prune-to-zone-predicate conversion (`src/col/f1/src_zone.h`),
//! replacing `src/col/f1/src_zone.c`.

use crate::guard::opt_slice;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;

use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::f1::core::ctest::{
    SIFT_COLOP_GE, SIFT_COLOP_IN, SIFT_COLOP_ISNULL, SIFT_COLOP_LE, SIFT_COLOP_NOTNULL,
    SiftColPredC,
};

const SIFT_SRCZONE_MAX: usize = 256;
const SSN_ISNULL: c_int = 1;

/// C-ABI mirror of `SiftColPrune` in `src/col/api/source.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColPruneC {
    pub preds: *const SiftColPredC,
    pub npreds: c_int,
    pub any: bool,
    pub nkids: c_int,
    pub kids: *const SiftColPruneC,
    pub range_head: c_int,
    pub range_type: u32,
    pub sip: *const c_void,
    pub set: *const i64,
    pub nset: u32,
    pub key_col: c_int,
    pub sip_stats: *mut c_void,
    pub has_safe_guard: bool,
    pub safe_allow_inf: bool,
    pub safe_type: u32,
    pub safe_col: c_int,
    pub safe_lo: i64,
    pub safe_hi: i64,
}

impl Default for SiftColPruneC {
    fn default() -> Self {
        Self {
            preds: ptr::null(),
            npreds: 0,
            any: false,
            nkids: 0,
            kids: ptr::null(),
            range_head: 0,
            range_type: 0,
            sip: ptr::null(),
            set: ptr::null(),
            nset: 0,
            key_col: 0,
            sip_stats: ptr::null_mut(),
            has_safe_guard: false,
            safe_allow_inf: false,
            safe_type: 0,
            safe_col: 0,
            safe_lo: 0,
            safe_hi: 0,
        }
    }
}

/// C-ABI mirror of `SiftSrcPrune` in `src/col/f1/src_exec.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

/// C-ABI mirror of `SiftSrcConst` in `src/col/f1/src_zone.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcConstC {
    pub unknown: bool,
    pub isnull: bool,
    pub v: i64,
}

/// C-ABI mirror of `SiftSrcZoneTests` in `src/col/f1/src_zone.h`.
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
        // SAFETY: `col` maps leaf indices per caller contract.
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
        op: op as c_int,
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
    if !z.strs.is_null() {
        out[0] = make_pred(leaf, SIFT_COLOP_IN, z.nvals, z.strs);
        return 1;
    }
    if z.nulltest != 0 {
        let op = if z.nulltest == SSN_ISNULL {
            SIFT_COLOP_ISNULL
        } else {
            SIFT_COLOP_NOTNULL
        };
        out[0] = make_pred(leaf, op, 0, ptr::null());
        return 1;
    }
    // SAFETY: `vals` holds 2 zeroed `SiftColValueC` entries.
    unsafe {
        (*vals).v = z.lo as usize;
        (*vals.add(1)).v = z.hi as usize;
    }
    out[0] = make_pred(leaf, SIFT_COLOP_GE, 1, vals);
    // SAFETY: `vals.add(1)` is valid.
    out[1] = make_pred(leaf, SIFT_COLOP_LE, 1, unsafe { vals.add(1) });
    if z.nvals > 0 && !z.vals.is_null() {
        let nv = z.nvals as usize;
        // SAFETY: allocates zeroed `SiftColValueC[nv]` in `cxt`.
        let set = unsafe { host_alloc(cxt, nv * size_of::<SiftColValueC>(), 8, true) }
            .cast::<SiftColValueC>();
        // SAFETY: `z.vals` has `nv` entries and `set` has `nv` writable entries.
        let src = unsafe { slice::from_raw_parts(z.vals, nv) };
        for (i, &val) in src.iter().enumerate() {
            // SAFETY: `i < nv`.
            unsafe { (*set.add(i)).v = val as usize };
        }
        out[1] = make_pred(leaf, SIFT_COLOP_IN, z.nvals, set);
    }
    2
}

fn zone_preds_same(p: &[SiftColPredC], z: &SiftSrcPruneC, leaf: c_int, known: *const i64) -> bool {
    if !z.strs.is_null() {
        return p[0].col == leaf && (p[0].op as u32) == SIFT_COLOP_IN && p[0].vals == z.strs;
    }
    if z.nulltest != 0 {
        let op = if z.nulltest == SSN_ISNULL {
            SIFT_COLOP_ISNULL
        } else {
            SIFT_COLOP_NOTNULL
        };
        return p[0].col == leaf && (p[0].op as u32) == op;
    }
    // SAFETY: `p[0].vals` has at least 1 entry.
    let p0_v = unsafe { (*p[0].vals).v as i64 };
    if p[0].col != leaf || (p[0].op as u32) != SIFT_COLOP_GE || p0_v != z.lo {
        return false;
    }
    if z.nvals == 0 {
        // SAFETY: `p[1].vals` has at least 1 entry.
        let p1_v = unsafe { (*p[1].vals).v as i64 };
        return (p[1].op as u32) == SIFT_COLOP_LE && p1_v == z.hi;
    }
    if (p[1].op as u32) != SIFT_COLOP_IN || p[1].nvals != z.nvals {
        return false;
    }
    if known == z.vals {
        return true;
    }
    let nv = z.nvals as usize;
    // SAFETY: `z.vals` and `p[1].vals` hold `nv` entries.
    let zv = unsafe { slice::from_raw_parts(z.vals, nv) };
    for (i, &val) in zv.iter().enumerate() {
        // SAFETY: `i < nv`.
        if unsafe { (*p[1].vals.add(i)).v as i64 } != val {
            return false;
        }
    }
    true
}

fn const_passes(z: &SiftSrcPruneC, c: *const SiftSrcConstC) -> bool {
    if !z.strs.is_null() || c.is_null() {
        return true;
    }
    // SAFETY: `z.leaf` is a valid index into `c`.
    let cr = unsafe { &*c.add(z.leaf as usize) };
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
    // SAFETY: `z.vals` holds `z.nvals` entries.
    let zv = unsafe { slice::from_raw_parts(z.vals, z.nvals as usize) };
    zv.contains(&cr.v)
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
    *out = SiftColPruneC {
        any: z.any,
        ..SiftColPruneC::default()
    };
    if z.nkids == 0 {
        // SAFETY: `col` is null or covers `z.leaf`.
        let leaf = unsafe { leaf_of(col, z.leaf) };
        if leaf < 0 {
            return if const_passes(z, absent) {
                ZoneTree::All
            } else {
                ZoneTree::None
            };
        }
        // SAFETY: allocates `SiftColPredC[2]` and `SiftColValueC[2]` in `cxt`.
        let preds = unsafe { host_alloc(cxt, 2 * size_of::<SiftColPredC>(), 8, true) }
            .cast::<SiftColPredC>();
        // SAFETY: allocates zeroed `SiftColValueC[2]` in `cxt`.
        let vals = unsafe { host_alloc(cxt, 2 * size_of::<SiftColValueC>(), 8, true) }
            .cast::<SiftColValueC>();
        // SAFETY: `preds` has 2 writable entries.
        let pslice = unsafe { slice::from_raw_parts_mut(preds, 2) };
        out.npreds = zone_preds(cxt, z, leaf, vals, pslice) as c_int;
        out.preds = preds;
        return ZoneTree::Test;
    }
    let nk = z.nkids as usize;
    // SAFETY: allocates `SiftColPruneC[nk]` in `cxt`.
    let kids_ptr = unsafe { host_alloc(cxt, nk * size_of::<SiftColPruneC>(), 8, true) }
        .cast::<SiftColPruneC>();
    // SAFETY: `z.kids` holds `nk` entries; `kids_ptr` holds `nk` writable entries.
    let src_kids = unsafe { slice::from_raw_parts(z.kids, nk) };
    // SAFETY: `kids_ptr` holds `nk` writable entries.
    let dst_kids = unsafe { slice::from_raw_parts_mut(kids_ptr, nk) };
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

/// Converts `prune[0..nprune]` into flat zone predicates in `out` and junction trees in `z->zone`
/// (`sift_srczone_preds`).
///
/// # Safety
/// All pointers must be valid per `src/col/f1/src_zone.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srczone_preds(
    z: *mut SiftSrcZoneTestsC,
    cxt: *mut HostMemCtx,
    col: *const c_int,
    absent: *const SiftSrcConstC,
    prune: *const SiftSrcPruneC,
    nprune: c_int,
    out: *mut SiftColPredC,
) -> c_int {
    if z.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `z`.
    let zr = unsafe { &mut *z };
    let np = nprune.max(0) as usize;
    // SAFETY: `prune` holds `np` readable entries.
    let pslice = unsafe { opt_slice(prune, np) };

    if zr.zfor != prune {
        zr.zfor = prune;
        zr.nzone = 0;
        // SAFETY: allocates `SiftColPruneC[np + 1]` in `cxt`.
        zr.zone = unsafe { host_alloc(cxt, (np + 1) * size_of::<SiftColPruneC>(), 8, true) }
            .cast::<SiftColPruneC>();
        let mut none = false;
        for pe in pslice {
            if none {
                break;
            }
            // SAFETY: `col` is null or covers `pe.leaf`.
            if pe.nkids == 0 && unsafe { leaf_of(col, pe.leaf) } >= 0 {
                continue;
            }
            let mut c = SiftColPruneC::default();
            match zone_tree(cxt, col, absent, pe, &mut c) {
                ZoneTree::Test => {
                    // SAFETY: `zr.nzone < np + 1`.
                    unsafe { *zr.zone.add(zr.nzone as usize) = c };
                    zr.nzone += 1;
                }
                ZoneTree::All => {}
                ZoneTree::None => none = true,
            }
        }
        if none {
            // SAFETY: `zr.zone` holds at least 1 entry.
            unsafe {
                *zr.zone = SiftColPruneC {
                    any: true,
                    ..SiftColPruneC::default()
                };
            }
            zr.nzone = 1;
        }
    }

    if zr.zpred.is_null() {
        // SAFETY: allocates `SiftColPredC[SIFT_SRCZONE_MAX]` in `cxt`.
        zr.zpred =
            unsafe { host_alloc(cxt, SIFT_SRCZONE_MAX * size_of::<SiftColPredC>(), 8, true) }
                .cast::<SiftColPredC>();
    }
    // SAFETY: `zr.zpred` holds `SIFT_SRCZONE_MAX` writable entries.
    let zpreds = unsafe { slice::from_raw_parts_mut(zr.zpred, SIFT_SRCZONE_MAX) };
    let mut n = 0usize;
    for pe in pslice {
        if pe.nkids != 0 {
            continue;
        }
        // SAFETY: `col` is null or covers `pe.leaf`.
        let leaf = unsafe { leaf_of(col, pe.leaf) };
        if leaf < 0 {
            continue;
        }
        let len = zone_npreds(pe);
        if n + len > (zr.nzpred as usize)
            || !zone_preds_same(&zpreds[n..n + len], pe, leaf, zr.zvals[n])
        {
            // SAFETY: allocates zeroed `SiftColValueC[2]` in `cxt`.
            let vals = unsafe { host_alloc(cxt, 2 * size_of::<SiftColValueC>(), 8, true) }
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
    zr.nzpred = n as c_int;
    if n > 0 {
        // SAFETY: `out` has room for `n <= SIFT_SRCZONE_MAX` entries.
        unsafe { ptr::copy_nonoverlapping(zr.zpred, out, n) };
    }
    zr.nzpred
}

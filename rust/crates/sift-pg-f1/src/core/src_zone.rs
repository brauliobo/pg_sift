use crate::consts::{SIFT_SRCZONE_MAX, SSN_ISNULL};
use crate::core::ctest::{
    SIFT_COL_CMP_GE, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE, SIFT_COL_CMP_NOTNULL, SiftColPredC,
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
#[derive(Copy, Clone)]
struct PruneView<'a> {
    leaf: c_int,
    lo: i64,
    hi: i64,
    any: bool,
    nulltest: c_int,
    vals: &'a [i64],
    kids: &'a [SiftSrcPruneC],
    strs: Option<&'a [SiftColValueC]>,
}
impl<'a> PruneView<'a> {
    /// # Safety
    /// `z`'s non-null `vals`/`kids`/`strs` pointers must cover `nvals`/`nkids`/`nvals` entries for `'a`.
    unsafe fn from_raw(z: &'a SiftSrcPruneC) -> Self {
        unsafe {
            let nvals = z.nvals.max(0) as usize;
            let strs = (!z.strs.is_null()).then(|| opt_slice(z.strs, nvals));
            let vals = if strs.is_none() && !z.vals.is_null() { opt_slice(z.vals, nvals) } else { &[] };
            let kids = opt_slice(z.kids, z.nkids.max(0) as usize);
            Self { leaf: z.leaf, lo: z.lo, hi: z.hi, any: z.any, nulltest: z.nulltest, vals, kids, strs }
        }
    }
    #[inline]
    fn npreds(&self) -> usize {
        if self.nulltest != 0 || self.strs.is_some() { 1 } else { 2 }
    }
}
#[inline]
fn leaf_of(col: Option<&[c_int]>, leaf: c_int) -> c_int {
    col.and_then(|c| c.get(leaf as usize)).copied().unwrap_or(leaf)
}
fn make_pred(col: c_int, op: u32, vals: &[SiftColValueC]) -> SiftColPredC {
    SiftColPredC {
        col,
        op: op as i32,
        nvals: vals.len() as c_int,
        vals: if vals.is_empty() { ptr::null() } else { vals.as_ptr() },
        collid: 0,
        exc_pass: false,
    }
}
fn zone_preds(
    cxt: Option<&HostMemCtx>,
    z: &PruneView<'_>,
    leaf: c_int,
    vals: &mut [SiftColValueC; 2],
    out: &mut [SiftColPredC],
) -> usize {
    if let Some(strs) = z.strs {
        out[0] = make_pred(leaf, SIFT_COL_CMP_IN, strs);
        return 1;
    }
    if z.nulltest != 0 {
        let op = if z.nulltest == SSN_ISNULL { SIFT_COL_CMP_ISNULL } else { SIFT_COL_CMP_NOTNULL };
        out[0] = make_pred(leaf, op, &[]);
        return 1;
    }
    vals[0].v = z.lo as usize;
    vals[1].v = z.hi as usize;
    out[0] = make_pred(leaf, SIFT_COL_CMP_GE, &vals[..1]);
    out[1] = make_pred(leaf, SIFT_COL_CMP_LE, &vals[1..]);
    if !z.vals.is_empty() {
        let nv = z.vals.len();
        let cxt_p = cxt.map_or(ptr::null_mut(), HostMemCtx::as_ptr);
        let set = unsafe {
            let set = host_alloc(cxt_p, nv * size_of::<SiftColValueC>(), 8, true).cast::<SiftColValueC>();
            let set = crate::guard::opt_slice_mut(set, nv);
            for (slot, &val) in set.iter_mut().zip(z.vals) {
                slot.v = val as usize;
            }
            set
        };
        out[1] = make_pred(leaf, SIFT_COL_CMP_IN, set);
    }
    2
}
fn zone_preds_same(p: &[SiftColPredC], z: &PruneView<'_>, leaf: c_int, same_values: bool) -> bool {
    if let Some(strs) = z.strs {
        return p[0].col == leaf && (p[0].op as u32) == SIFT_COL_CMP_IN && p[0].vals == strs.as_ptr();
    }
    if z.nulltest != 0 {
        let op = if z.nulltest == SSN_ISNULL { SIFT_COL_CMP_ISNULL } else { SIFT_COL_CMP_NOTNULL };
        return p[0].col == leaf && (p[0].op as u32) == op;
    }
    unsafe {
        if p[0].col != leaf || (p[0].op as u32) != SIFT_COL_CMP_GE || (*p[0].vals).v as i64 != z.lo {
            return false;
        }
        if z.vals.is_empty() {
            return (p[1].op as u32) == SIFT_COL_CMP_LE && (*p[1].vals).v as i64 == z.hi;
        }
        if (p[1].op as u32) != SIFT_COL_CMP_IN || p[1].nvals as usize != z.vals.len() {
            return false;
        }
        if same_values {
            return true;
        }
        for (i, &val) in z.vals.iter().enumerate() {
            if (*p[1].vals.add(i)).v as i64 != val {
                return false;
            }
        }
        true
    }
}
fn const_passes(z: &PruneView<'_>, absent: Option<&[SiftSrcConstC]>) -> bool {
    let Some(c) = absent.filter(|_| z.strs.is_none()) else {
        return true;
    };
    let Some(cr) = c.get(z.leaf as usize) else { return true };
    if cr.unknown {
        return true;
    }
    if z.nulltest != 0 {
        return cr.isnull == (z.nulltest == SSN_ISNULL);
    }
    if cr.isnull || cr.v < z.lo || cr.v > z.hi {
        return false;
    }
    z.vals.is_empty() || z.vals.contains(&cr.v)
}
#[derive(Copy, Clone, Eq, PartialEq)]
enum ZoneTree {
    Test,
    All,
    None,
}
fn zone_tree(
    cxt: Option<&HostMemCtx>,
    col: Option<&[c_int]>,
    absent: Option<&[SiftSrcConstC]>,
    z: &PruneView<'_>,
    out: &mut SiftColPruneC,
) -> ZoneTree {
    let cxt_p = cxt.map_or(ptr::null_mut(), HostMemCtx::as_ptr);
    *out = SiftColPruneC { any: z.any, ..SiftColPruneC::default() };
    if z.kids.is_empty() {
        let leaf = leaf_of(col, z.leaf);
        if leaf < 0 {
            return if const_passes(z, absent) { ZoneTree::All } else { ZoneTree::None };
        }
        let (preds, pslice, vals) = unsafe {
            let preds = host_alloc(cxt_p, 2 * size_of::<SiftColPredC>(), 8, true).cast::<SiftColPredC>();
            let vals = &mut *host_alloc(cxt_p, size_of::<[SiftColValueC; 2]>(), 8, true).cast::<[SiftColValueC; 2]>();
            (preds, crate::guard::opt_slice_mut(preds, 2), vals)
        };
        out.npreds = zone_preds(cxt, z, leaf, vals, pslice) as i32;
        out.preds = preds;
        return ZoneTree::Test;
    }
    let nk = z.kids.len();
    let (kids_ptr, dst_kids) = unsafe {
        let kids_ptr = host_alloc(cxt_p, nk * size_of::<SiftColPruneC>(), 8, true).cast::<SiftColPruneC>();
        (kids_ptr, crate::guard::opt_slice_mut(kids_ptr, nk))
    };
    for sk_raw in z.kids {
        // SAFETY: `z.kids` comes from a valid `SiftSrcPruneC` tree passed to `sift_srczone_preds`.
        let sk = unsafe { PruneView::from_raw(sk_raw) };
        let mut child = SiftColPruneC::default();
        match zone_tree(cxt, col, absent, &sk, &mut child) {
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
fn max_prune_leaf(ps: &[SiftSrcPruneC]) -> usize {
    let mut mx = 0usize;
    for p in ps {
        if p.nkids == 0 {
            mx = mx.max(p.leaf.max(0) as usize + 1);
        } else {
            let kids = unsafe { opt_slice(p.kids, p.nkids.max(0) as usize) };
            mx = mx.max(max_prune_leaf(kids));
        }
    }
    mx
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
        let cxt_ref = cxt.as_ref();
        let np = nprune.max(0) as usize;
        let pslice = opt_slice(prune, np);
        let nleaves = if col.is_null() && absent.is_null() { 0 } else { max_prune_leaf(pslice) };
        let col_sl = (!col.is_null()).then(|| opt_slice(col, nleaves));
        let absent_sl = (!absent.is_null()).then(|| opt_slice(absent, nleaves));
        if zr.zfor != prune {
            zr.zfor = prune;
            zr.nzone = 0;
            zr.zone = host_alloc(cxt, (np + 1) * size_of::<SiftColPruneC>(), 8, true).cast::<SiftColPruneC>();
            let mut none = false;
            for pe_raw in pslice {
                if none {
                    break;
                }
                let pe = PruneView::from_raw(pe_raw);
                if pe.kids.is_empty() && leaf_of(col_sl, pe.leaf) >= 0 {
                    continue;
                }
                let mut c = SiftColPruneC::default();
                match zone_tree(cxt_ref, col_sl, absent_sl, &pe, &mut c) {
                    ZoneTree::Test => {
                        *zr.zone.add(zr.nzone as usize) = c;
                        zr.nzone += 1;
                    }
                    ZoneTree::All => {}
                    ZoneTree::None => none = true,
                }
            }
            if none {
                *zr.zone = SiftColPruneC { any: true, ..SiftColPruneC::default() };
                zr.nzone = 1;
            }
        }
        if zr.zpred.is_null() {
            zr.zpred = host_alloc(cxt, SIFT_SRCZONE_MAX * size_of::<SiftColPredC>(), 8, true).cast::<SiftColPredC>();
        }
        let zpreds = crate::guard::opt_slice_mut(zr.zpred, SIFT_SRCZONE_MAX);
        let mut n = 0usize;
        for pe_raw in pslice {
            let pe = PruneView::from_raw(pe_raw);
            if !pe.kids.is_empty() {
                continue;
            }
            let leaf = leaf_of(col_sl, pe.leaf);
            if leaf < 0 {
                continue;
            }
            let len = pe.npreds();
            let Some(preds) = zpreds.get_mut(n..n + len) else { break };
            let same_values = zr.zvals[n] == pe.vals.as_ptr();
            if n + len > (zr.nzpred as usize) || !zone_preds_same(preds, &pe, leaf, same_values) {
                let vals = &mut *host_alloc(cxt, size_of::<[SiftColValueC; 2]>(), 8, true).cast::<[SiftColValueC; 2]>();
                zone_preds(cxt_ref, &pe, leaf, vals, preds);
                zr.zvals[n] = if pe.strs.is_none() && !pe.vals.is_empty() { pe.vals.as_ptr() } else { ptr::null() };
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

use crate::abi::bm::SIFT_SCOPE_MAX;
use crate::abi::consts::{SIFT_COL_MAX_COLS, SIFT_SEG_SCOPE};
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{sift_cpg_lock_page, sift_cpg_unlock_page};
use crate::consts::{SIFT_COL_FORMAT_KEYED, SIFT_SEG_KEYED, SIFT_SEG_TOMB};
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::core::batch_copy::sift_cbatch_row;
use crate::core::wide::sift_col_numimg_valid;
use crate::pg::mcxt::host_mcxt_reset;
use crate::root::verify::{
    RowHashC, vfy_row_hash_impl, vfy_scope_leaf_of_impl, vfy_scope_same_impl,
};
use crate::seg::SiftColSegmentC;
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::core_exports::cseg_live_rows;
use crate::seg::maint_exports::sift_rs_cseg_decode_unit;
use crate::seg::maint_verify::sift_rs_cseg_verify;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::wbuf::batches::sift_rs_cwbuf_batches;
use crate::wbuf::lookup::sift_rs_cwbuf_verify;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::{SIFT_COLS_STR, SIFT_COLT_INTERVAL};
use sift_abi::format::{SIFT_BOUND_COMPS, SIFT_SEG_IMMUTABLE};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::col::abi::SIFT_COL_MAX_LANES;
use sift_pg_core::sys::root::range::{SiftBound, sift_bound_cmp, sift_bound_unpack};
const SIFT_NIMG_DSCALE_MAX: i64 = 16383;
unsafe fn decode_unit_full(
    seg: *mut SiftColSegmentC,
    u: u32,
    batch: *mut SiftColBatchC,
) -> Result<(), SiftError> {
    unsafe { sift_rs_cseg_decode_unit(seg, u, batch, ptr::null(), ptr::null(), ptr::null_mut()) }
}
use crate::abi::consts::{SHARE_LOCK, SIFT_MAINT_LOCK_BLKNO};
pub use sift_pg_col::host::types::SiftDirPartC;
#[derive(Copy, Clone, Debug)]
pub struct VfyHostCbs {
    pub put_key: unsafe fn(cv: *mut c_void, key: u64, err: *mut SiftErrBuf) -> SiftStatus,
    pub put_row:
        unsafe fn(cv: *mut c_void, rh: *const RowHashC, err: *mut SiftErrBuf) -> SiftStatus,
    pub next_row: unsafe fn(
        cv: *mut c_void,
        rh: *mut RowHashC,
        more: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub check_shape_wide: unsafe fn(
        index: *mut HostRel,
        def: *const SiftColDef,
        row: *const SiftColRowC,
        col: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub check_interval_wide: unsafe fn(hi: i64, lo: i64, months: i64, ok_out: *mut bool),
    pub rows_within: unsafe fn(
        seg: *mut SiftColSegmentC,
        lo: *const SiftBound,
        hi: *const SiftBound,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub def_arrlen_head: unsafe fn(def: *const SiftColDef) -> bool,
    pub def_is_shape: unsafe fn(def: *const SiftColDef) -> bool,
}
fn corrupt(msg: String) -> SiftError {
    SiftError::corrupt_index(msg)
}
fn scope_partial(scope_cols: *const *const bool, s: usize, ncols: usize) -> bool {
    unsafe {
        let cols = *scope_cols.add(s);
        for c in 0..ncols {
            if !(*cols.add(c)) {
                return true;
            }
        }
        false
    }
}
fn entity_hash(
    sc: *const SiftColSchema,
    nscope: usize,
    scope_cols: *const *const bool,
    row: *const SiftColRowC,
    key: u64,
) -> RowHashC {
    unsafe {
        let mut rh = RowHashC::default();
        vfy_row_hash_impl(sc, row.cast(), key, ptr::null(), &mut rh);
        let ncols = (*sc).ncols as usize;
        for s in 0..nscope.min(SIFT_SCOPE_MAX) {
            if scope_partial(scope_cols, s, ncols) {
                let mut k = RowHashC::default();
                vfy_row_hash_impl(sc, row.cast(), key, *scope_cols.add(s), &mut k);
                rh.khash[s] = k.hash;
                rh.krest[s] = k.rest;
                if k.strovf {
                    rh.kovf |= 1u8 << s;
                }
            }
        }
        rh
    }
}
fn check_wide(
    index: *mut HostRel,
    sc: &SiftColSchema,
    row: *const SiftColRowC,
    cbs: &VfyHostCbs,
) -> Result<(), SiftError> {
    unsafe {
        let ncols = sc.ncols as usize;
        for c in 0..ncols {
            let (def, v) = (&*sc.cols.add(c), &*(*row).val.add(c));
            let lanes = def.lanes as usize;
            if lanes < 2 || (cbs.def_arrlen_head)(def) {
                continue;
            }
            if (cbs.def_is_shape)(def) {
                sift_pg_base::host_result!((cbs.check_shape_wide)(index, def, row, c as i32))?;
                continue;
            }
            for k in 1..lanes.min(SIFT_COL_MAX_LANES) {
                let lk = &*(*row).val.add(c + k);
                if lk.isnull != v.isnull || lk.overflow != v.overflow {
                    return Err(corrupt(format!(
                        "The lanes of leaf {c} disagree on whether a value is NULL."
                    )));
                }
            }
            if v.isnull {
                continue;
            }
            if def.store == SIFT_COLS_STR {
                let valid = sift_col_numimg_valid(v.v as *const u8, v.len);
                if !valid {
                    return Err(corrupt(format!(
                        "Leaf {c} holds a numeric image that is not canonical."
                    )));
                }
                let dscale = (*(*row).val.add(c + 1)).v as i64;
                if !(0..=SIFT_NIMG_DSCALE_MAX).contains(&dscale) {
                    return Err(corrupt(format!(
                        "Leaf {c} holds a display scale of {dscale}."
                    )));
                }
            } else if def.col_type == SIFT_COLT_INTERVAL {
                let mut ok = false;
                (cbs.check_interval_wide)(
                    v.v as i64,
                    (*(*row).val.add(c + 1)).v as i64,
                    (*(*row).val.add(c + 2)).v as i64,
                    &mut ok,
                );
                if !ok {
                    return Err(corrupt(format!(
                        "Leaf {c} holds an interval whose total is not that of its month, day and time."
                    )));
                }
            }
        }
        Ok(())
    }
}
struct CollectBatchArgs<'a0, 'a1> {
    cv: *mut c_void,
    index: *mut HostRel,
    sc: *const SiftColSchema,
    nscope: usize,
    scope_leaf: *const c_int,
    scope_cols: *const *const bool,
    b: *const SiftColBatchC,
    scope: bool,
    hashes: bool,
    nscope_out: &'a0 mut u64,
    cbs: &'a1 VfyHostCbs,
}
fn collect_batch(
    CollectBatchArgs {
        cv,
        index,
        sc,
        nscope,
        scope_leaf,
        scope_cols,
        b,
        scope,
        hashes,
        nscope_out,
        cbs,
    }: CollectBatchArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let (ncols, nrows) = ((*sc).ncols as usize, (*b).nrows);
        let mut nulls = [ptr::null::<u64>(); SIFT_COL_MAX_COLS];
        if scope {
            for (c, slot) in nulls.iter_mut().enumerate().take(ncols) {
                *slot = (*(*b).col.add(c)).nulls;
            }
        }
        let mut row = SiftColRowC::default();
        for r in 0..nrows {
            sift_cbatch_row(b, r, &raw mut row);
            check_wide(index, &*(sc), &raw const row, cbs)?;
            let key = *(*b).keys.add(r as usize);
            if !scope {
                sift_pg_base::host_result!((cbs.put_key)(cv, key))?;
                if !hashes {
                    continue;
                }
                let rh = entity_hash(sc, nscope, scope_cols, &raw const row, key);
                sift_pg_base::host_result!((cbs.put_row)(cv, &rh))?;
            } else {
                let leaf = vfy_scope_leaf_of_impl(&*sc, nulls.as_ptr(), r);
                let blk = (key >> 16) as u32;
                let off = (key & 0xffff) as u32;
                if leaf == -2 {
                    return Err(corrupt(format!(
                        "Row ({blk},{off}) of a scope segment holds the keys of two scopes."
                    )));
                }
                if leaf < 0 {
                    return Err(corrupt(format!(
                        "Row ({blk},{off}) of a scope segment holds no scope key."
                    )));
                }
                let mut s = 0usize;
                while s < nscope && *scope_leaf.add(s) != leaf {
                    s += 1;
                }
                let mut rh = RowHashC::default();
                vfy_row_hash_impl(
                    sc,
                    (&raw const row).cast(),
                    key,
                    *scope_cols.add(s),
                    &mut rh,
                );
                rh.sleaf = leaf;
                rh.skey = *(*(*b).col.add(leaf as usize)).key.add(r as usize);
                sift_pg_base::host_result!((cbs.put_row)(cv, &rh))?;
                *nscope_out += 1;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn vfy_step_part_bounds_impl(
    parts: &[SiftDirPartC],

    ncut: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let mut prev = core::mem::MaybeUninit::new(<SiftBound as FromZeros>::new_zeroed());
        let mut lo: SiftBound = FromZeros::new_zeroed();
        let cmp_lim = if ncut > (SIFT_BOUND_COMPS as i32) {
            1
        } else {
            0
        };
        for (k, p) in (parts).iter().enumerate() {
            if !sift_bound_unpack(p.lo.as_ptr(), &raw mut lo) {
                return Err(corrupt(format!(
                    "The lower bound of the partition {} is no bound.",
                    p.lineage
                )));
            }
            if k > 0 && sift_bound_cmp(prev.as_ptr(), &raw const lo) >= cmp_lim {
                return Err(corrupt(format!(
                    "The bounds of partitions {} and {k} do not ascend.",
                    k - 1
                )));
            }
            prev.write(lo);
        }
        Ok(())
    }
}
pub(crate) struct VfyStepSegmentImplArgs<'a0, 'a1, 'a2> {
    pub(crate) cv: *mut c_void,
    pub(crate) index: *mut HostRel,
    pub(crate) sc: *const SiftColSchema,
    pub(crate) nscope: c_int,
    pub(crate) scope_leaf: *const c_int,
    pub(crate) scope_cols: *const *const bool,
    pub(crate) segcx: *mut HostMemCtx,
    pub(crate) batch: *mut SiftColBatchC,
    pub(crate) e: *const SiftSegEntry,
    pub(crate) seg_at: c_int,
    pub(crate) parts: *const SiftDirPartC,
    pub(crate) nparts: c_int,
    pub(crate) hashes: bool,
    pub(crate) ndocs_io: &'a0 mut u64,
    pub(crate) nscope_io: &'a1 mut u64,
    pub(crate) cbs: &'a2 VfyHostCbs,
}
pub(crate) unsafe fn vfy_step_segment_impl(
    VfyStepSegmentImplArgs {
        cv,
        index,
        sc,
        nscope,
        scope_leaf,
        scope_cols,
        segcx,
        batch,
        e,
        seg_at,
        parts,
        nparts,
        hashes,
        ndocs_io,
        nscope_io,
        cbs,
    }: VfyStepSegmentImplArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let (ent, cb) = (&*e, &*cbs);
        sift_pg_base::host_result!(sift_cpg_lock_page(index, SIFT_MAINT_LOCK_BLKNO, SHARE_LOCK))?;
        let res = (|| -> Result<(), SiftError> {
            host_mcxt_reset(segcx)?;
            let mut nscope_cnt = *nscope_io;
            if ent.kind == SIFT_SEG_IMMUTABLE {
                let seg = cseg_open_impl(index, e, segcx)?;
                let step = (|| -> Result<(), SiftError> {
                    let mut live = 0u64;
                    (sift_rs_cseg_verify(seg, &mut live))?;
                    let live_rows = cseg_live_rows(seg)?;
                    if live != live_rows {
                        return Err(corrupt(format!(
                            "Segment {} holds {live} live rows, its liveness says {live_rows}.",
                            ent.seg_gen
                        )));
                    }
                    let is_sc = (ent.flags & SIFT_SEG_SCOPE) != 0;
                    let is_keyed =
                        (ent.flags & SIFT_SEG_KEYED) != 0 || ent.format == SIFT_COL_FORMAT_KEYED;
                    if is_sc && !is_keyed {
                        return Err(corrupt(format!(
                            "Scope segment {} is not cut by key.",
                            ent.seg_gen
                        )));
                    }
                    if !is_sc {
                        *ndocs_io += ent.ndocs;
                    }
                    for k in 0..(nparts.max(0) as usize) {
                        let p = &*parts.add(k);
                        if seg_at < p.first as i32 || seg_at >= (p.first + p.n) as i32 {
                            continue;
                        }
                        let mut lo: SiftBound = FromZeros::new_zeroed();
                        let mut nxt: SiftBound = FromZeros::new_zeroed();
                        let has_nxt = k + 1 < nparts as usize;
                        let lo_ok = sift_bound_unpack(p.lo.as_ptr(), &raw mut lo);
                        let nxt_ok = !has_nxt || {
                            sift_bound_unpack((*parts.add(k + 1)).lo.as_ptr(), &raw mut nxt)
                        };
                        if !lo_ok || !nxt_ok {
                            return Err(corrupt(format!(
                                "The lower bound of the partition {} is no bound.",
                                p.lineage
                            )));
                        }
                        let within = sift_pg_base::guard::host_out(false, |output, eb| {
                            (cb.rows_within)(
                                seg,
                                &raw const lo,
                                if has_nxt { &raw const nxt } else { ptr::null() },
                                output,
                                eb,
                            )
                        })?;
                        if !within {
                            return Err(corrupt(format!(
                                "Segment {} holds rows outside its partition {} of the key.",
                                ent.seg_gen, p.lineage
                            )));
                        }
                        break;
                    }
                    let nsb = (*seg).nsb;
                    for u in 0..nsb {
                        decode_unit_full(seg, u, batch)?;
                        collect_batch(CollectBatchArgs {
                            cv,
                            index,
                            sc,
                            nscope: nscope.max(0) as usize,
                            scope_leaf,
                            scope_cols,
                            b: batch,
                            scope: is_sc,
                            hashes,
                            nscope_out: &mut nscope_cnt,
                            cbs: cb,
                        })?;
                    }
                    Ok(())
                })();
                let cl = cseg_close_impl(seg);
                step?;
                cl?;
            } else if ent.kind != SIFT_SEG_TOMB {
                (sift_rs_cwbuf_verify(index, e.cast(), sc, &mut 0u64))?;
                let mut n: c_int = 0;
                let mut bs = ptr::null_mut();
                (sift_rs_cwbuf_batches(
                    index,
                    e.cast(),
                    sc,
                    segcx,
                    &mut n,
                    ptr::null_mut(),
                    &mut bs,
                ))?;
                for &bj in opt_slice(bs, n.max(0) as usize) {
                    collect_batch(CollectBatchArgs {
                        cv,
                        index,
                        sc,
                        nscope: nscope.max(0) as usize,
                        scope_leaf,
                        scope_cols,
                        b: bj,
                        scope: false,
                        hashes,
                        nscope_out: &mut nscope_cnt,
                        cbs: cb,
                    })?;
                }
            }
            *nscope_io = nscope_cnt;
            host_mcxt_reset(segcx)
        })();
        sift_cpg_unlock_page(index, SIFT_MAINT_LOCK_BLKNO, SHARE_LOCK);
        res
    }
}
pub(crate) unsafe fn vfy_step_scope_impl(
    cv: *mut c_void,
    sc: *const SiftColSchema,
    nscope: c_int,
    scope_leaf: *const c_int,
    scope_cols: *const *const bool,
    cbs: &VfyHostCbs,
) -> Result<(), SiftError> {
    unsafe {
        let (cb, ncols, ns) = (&*cbs, (*sc).ncols as usize, nscope.max(0) as usize);
        let (mut e, mut prev) = (RowHashC::default(), RowHashC::default());
        loop {
            let mut s = RowHashC::default();
            let more = sift_pg_base::guard::host_out(false, |output, eb| {
                (cb.next_row)(cv, &mut s, output, eb)
            })?;
            if !more {
                break;
            }
            if s.sleaf < 0 {
                e = s;
                continue;
            }
            let blk = (s.key >> 16) as u32;
            let off = (s.key & 0xffff) as u32;
            if prev.sleaf >= 0 && prev.key == s.key && prev.sleaf == s.sleaf && prev.skey == s.skey
            {
                return Err(corrupt(format!(
                    "Row ({blk},{off}) is live twice in the scope segments under the scope key {}.",
                    s.skey
                )));
            }
            if e.sleaf >= 0 || e.key != s.key {
                return Err(corrupt(format!(
                    "Row ({blk},{off}) of the scope segments is not in the segments of the entities."
                )));
            }
            let mut so = 0usize;
            while so < ns && *scope_leaf.add(so) != s.sleaf {
                so += 1;
            }
            let partial = scope_partial(scope_cols, so, ncols);
            if !(vfy_scope_same_impl(&e, &s, so as i32, partial)) {
                return Err(corrupt(format!(
                    "The values of row ({blk},{off}) in the scope segments differ from those of the segments of the entities."
                )));
            }
            prev = s;
        }
        Ok(())
    }
}
pub(crate) unsafe fn vfy_collect_all_keys_impl(
    cv: *mut c_void,
    index: *mut HostRel,
    sc: *const SiftColSchema,
    segcx: *mut HostMemCtx,
    batch: *mut SiftColBatchC,
    segs: &[SiftSegEntry],

    cb: &VfyHostCbs,
) -> Result<(), SiftError> {
    unsafe {
        for e in segs {
            if e.kind == SIFT_SEG_TOMB || (e.flags & SIFT_SEG_SCOPE) != 0 {
                continue;
            }
            host_mcxt_reset(segcx)?;
            if e.kind == SIFT_SEG_IMMUTABLE {
                crate::seg::with_open_seg(index, e, segcx, |seg| {
                    let nsb = (*seg).nsb;
                    for u in 0..nsb {
                        decode_unit_full(seg, u, batch)?;
                        let nrows = (*batch).nrows as usize;
                        for r in 0..nrows {
                            let k = *(*batch).keys.add(r);
                            sift_pg_base::host_result!((cb.put_key)(cv, k))?;
                        }
                    }
                    Ok(())
                })?;
            } else {
                let mut n: c_int = 0;
                let mut bs = ptr::null_mut();
                sift_rs_cwbuf_batches(
                    index,
                    e as *const _ as *const _,
                    sc,
                    segcx,
                    &mut n,
                    ptr::null_mut(),
                    &mut bs,
                )?;
                for &bj in opt_slice(bs, n.max(0) as usize) {
                    let nrows = (*bj).nrows as usize;
                    for r in 0..nrows {
                        let k = *(*bj).keys.add(r);
                        sift_pg_base::host_result!((cb.put_key)(cv, k))?;
                    }
                }
            }
            host_mcxt_reset(segcx)?;
        }
        Ok(())
    }
}

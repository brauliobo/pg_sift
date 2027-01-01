use crate::abi::bm::SIFT_SCOPE_MAX;
use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{sift_cpg_lock_page, sift_cpg_unlock_page};
use crate::consts::{SIFT_COL_FORMAT_KEYED, SIFT_SEG_KEYED, SIFT_SEG_TOMB};
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::core::rows::{RowBatch, RowBuf};
use crate::core::wide::sift_col_numimg_valid;
use crate::pg::mcxt::host_mcxt_reset;
use crate::root::verify::{RowHashC, vfy_row_hash_impl, vfy_scope_leaf_of_impl, vfy_scope_same_impl};
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::core_exports::live_rows;
use crate::seg::maint::decode_unit;
use crate::seg::maint_verify::verify_segment;
use crate::seg::segment::Segment;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::wbuf::batches::sift_rs_cwbuf_batches;
use crate::wbuf::lookup::sift_rs_cwbuf_verify;
use core::ffi::c_int;
use core::ptr;
use sift_abi::col::{SIFT_COLS_STR, SIFT_COLT_INTERVAL};
use sift_abi::format::{SIFT_BOUND_COMPS, SIFT_SEG_IMMUTABLE};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::col::abi::SIFT_COL_MAX_LANES;
use sift_pg_core::sys::root::range::{SiftBound, sift_bound_cmp, sift_bound_unpack};
const SIFT_NIMG_DSCALE_MAX: i64 = 16383;
unsafe fn decode_unit_full(seg: Segment<'_>, u: u32, batch: &mut SiftColBatchC) -> Result<(), SiftError> {
    unsafe { decode_unit(seg, u, batch, None, (ptr::null(), ptr::null_mut())) }
}
use crate::abi::consts::{SHARE_LOCK, SIFT_MAINT_LOCK_BLKNO};
pub use sift_pg_col::host::types::SiftDirPartC;
pub(crate) trait VfyHost {
    fn put_key(&self, key: u64) -> Result<(), SiftError>;
    fn put_row(&self, rh: &RowHashC) -> Result<(), SiftError>;
    fn next_row(&self, rh: &mut RowHashC) -> Result<bool, SiftError>;
    fn check_shape_wide(
        &self,
        index: &HostRel,
        def: &SiftColDef,
        row: &SiftColRowC,
        col: c_int,
    ) -> Result<(), SiftError>;
    fn check_interval_wide(&self, hi: i64, lo: i64, months: i64) -> bool;
    fn rows_within(&self, seg: Segment<'_>, lo: &SiftBound, hi: Option<&SiftBound>) -> Result<bool, SiftError>;
}
fn def_arrlen_head(d: &SiftColDef) -> bool {
    d.col_type == sift_abi::col::SIFT_COLT_VARLENA && d.lanes == 3 && (d.flags & sift_abi::col::SIFT_COLD_SHAPE) == 0
}
fn def_is_shape(d: &SiftColDef) -> bool {
    d.lane == 0
        && d.col_type == sift_abi::col::SIFT_COLT_VARLENA
        && (d.flags & sift_abi::col::SIFT_COLD_SHAPE) != 0
        && ((d.flags & sift_abi::col::SIFT_COLD_NET) != 0 || d.lanes == 3)
}
fn corrupt(msg: String) -> SiftError {
    SiftError::corrupt_index(msg)
}
fn entity_hash(sc: &SiftColSchema, scope_cols: &[&[bool]], row: &SiftColRowC, key: u64) -> RowHashC {
    unsafe {
        let mut rh = vfy_row_hash_impl(sc, row, key, None);
        for (s, &scols) in scope_cols.iter().enumerate().take(SIFT_SCOPE_MAX) {
            if scols.contains(&false) {
                let k = vfy_row_hash_impl(sc, row, key, Some(scols));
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
fn check_wide(index: &HostRel, sc: &SiftColSchema, row: &SiftColRowC, host: &impl VfyHost) -> Result<(), SiftError> {
    unsafe {
        let ncols = sc.ncols();
        let defs = sc.cols();
        let vals = opt_slice(row.val, ncols);
        for c in 0..ncols {
            let (def, v) = (&defs[c], &vals[c]);
            let lanes = def.lanes as usize;
            if lanes < 2 || def_arrlen_head(def) {
                continue;
            }
            if def_is_shape(def) {
                host.check_shape_wide(index, def, row, c as i32)?;
                continue;
            }
            for lk in &vals[c + 1..c + lanes.min(SIFT_COL_MAX_LANES)] {
                if lk.isnull != v.isnull || lk.overflow != v.overflow {
                    return Err(corrupt(format!("The lanes of leaf {c} disagree on whether a value is NULL.")));
                }
            }
            if v.isnull {
                continue;
            }
            if def.store == SIFT_COLS_STR {
                let valid = sift_col_numimg_valid(v.v as *const u8, v.len);
                if !valid {
                    return Err(corrupt(format!("Leaf {c} holds a numeric image that is not canonical.")));
                }
                let dscale = vals[c + 1].v as i64;
                if !(0..=SIFT_NIMG_DSCALE_MAX).contains(&dscale) {
                    return Err(corrupt(format!("Leaf {c} holds a display scale of {dscale}.")));
                }
            } else if def.col_type == SIFT_COLT_INTERVAL {
                if !host.check_interval_wide(v.v as i64, vals[c + 1].v as i64, vals[c + 2].v as i64) {
                    return Err(corrupt(format!(
                        "Leaf {c} holds an interval whose total is not that of its month, day and time."
                    )));
                }
            }
        }
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
fn collect_batch(
    host: &impl VfyHost,
    index: &HostRel,
    sc_ref: &SiftColSchema,
    sleaf_sl: &[c_int],
    scols_sl: &[&[bool]],
    b_ref: &SiftColBatchC,
    scope: bool,
    hashes: bool,
    nscope_out: &mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let (ncols, nrows) = (sc_ref.ncols(), b_ref.nrows);
        let bcols = opt_slice(b_ref.col, ncols);
        let keys = opt_slice(b_ref.keys, nrows as usize);
        let (batch, mut values) = (RowBatch::of(b_ref), RowBuf::default());
        for (r, &key) in keys.iter().enumerate() {
            let row = *batch.read(r as u32, &mut values).raw();
            check_wide(index, sc_ref, &row, host)?;
            if !scope {
                host.put_key(key)?;
                if !hashes {
                    continue;
                }
                let rh = entity_hash(sc_ref, scols_sl, &row, key);
                host.put_row(&rh)?;
            } else {
                let leaf = vfy_scope_leaf_of_impl(sc_ref, bcols, r as u32);
                let blk = (key >> 16) as u32;
                let off = (key & 0xffff) as u32;
                if leaf == -2 {
                    return Err(corrupt(format!("Row ({blk},{off}) of a scope segment holds the keys of two scopes.")));
                }
                if leaf < 0 {
                    return Err(corrupt(format!("Row ({blk},{off}) of a scope segment holds no scope key.")));
                }
                let s = sleaf_sl
                    .iter()
                    .position(|&x| x == leaf)
                    .ok_or_else(|| corrupt(format!("Row ({blk},{off}) has an unknown scope key.")))?;
                let mut rh = vfy_row_hash_impl(sc_ref, &row, key, Some(scols_sl[s]));
                rh.sleaf = leaf;
                rh.skey = opt_slice(bcols[leaf as usize].key, nrows as usize)[r];
                host.put_row(&rh)?;
                *nscope_out += 1;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn vfy_step_part_bounds_impl(parts: &[SiftDirPartC], ncut: c_int) -> Result<(), SiftError> {
    unsafe {
        let mut prev = core::mem::MaybeUninit::new(<SiftBound as FromZeros>::new_zeroed());
        let mut lo: SiftBound = FromZeros::new_zeroed();
        let cmp_lim = if ncut > (SIFT_BOUND_COMPS as i32) { 1 } else { 0 };
        for (k, p) in (parts).iter().enumerate() {
            if !sift_bound_unpack(p.lo.as_ptr(), &raw mut lo) {
                return Err(corrupt(format!("The lower bound of the partition {} is no bound.", p.lineage)));
            }
            if k > 0 && sift_bound_cmp(prev.as_ptr(), &raw const lo) >= cmp_lim {
                return Err(corrupt(format!("The bounds of partitions {} and {k} do not ascend.", k - 1)));
            }
            prev.write(lo);
        }
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn vfy_step_segment_impl(
    host: &impl VfyHost,
    index: &HostRel,
    sc: &SiftColSchema,
    leaves: &[c_int],
    columns: &[&[bool]],
    segcx: &HostMemCtx,
    batch: &mut SiftColBatchC,
    ent: &SiftSegEntry,
    seg_at: c_int,
    parts_sl: &[SiftDirPartC],
    hashes: bool,
    ndocs_io: &mut u64,
    nscope_io: &mut u64,
) -> Result<(), SiftError> {
    let (index_p, segcx_p) = (index.as_ptr(), segcx.as_ptr());
    unsafe {
        sift_pg_base::host_result!(sift_cpg_lock_page(index_p, SIFT_MAINT_LOCK_BLKNO, SHARE_LOCK))?;
        let res = (|| -> Result<(), SiftError> {
            host_mcxt_reset(segcx_p)?;
            let mut nscope_cnt = *nscope_io;
            if ent.kind == SIFT_SEG_IMMUTABLE {
                let seg = cseg_open_impl(index_p, ent, sift_pg_base::pg::context(segcx_p))?;
                let step = (|| -> Result<(), SiftError> {
                    let handle = Segment::from_raw(seg);
                    let live = verify_segment(handle)?;
                    let live_rows = live_rows(handle)?;
                    if live != live_rows {
                        return Err(corrupt(format!(
                            "Segment {} holds {live} live rows, its liveness says {live_rows}.",
                            ent.seg_gen
                        )));
                    }
                    let is_sc = (ent.flags & SIFT_SEG_SCOPE) != 0;
                    let is_keyed = (ent.flags & SIFT_SEG_KEYED) != 0 || ent.format == SIFT_COL_FORMAT_KEYED;
                    if is_sc && !is_keyed {
                        return Err(corrupt(format!("Scope segment {} is not cut by key.", ent.seg_gen)));
                    }
                    if !is_sc {
                        *ndocs_io += ent.ndocs;
                    }
                    for (k, p) in parts_sl.iter().enumerate() {
                        if seg_at < p.first as i32 || seg_at >= (p.first + p.n) as i32 {
                            continue;
                        }
                        let mut lo: SiftBound = FromZeros::new_zeroed();
                        let mut nxt: SiftBound = FromZeros::new_zeroed();
                        let has_nxt = k + 1 < parts_sl.len();
                        let lo_ok = sift_bound_unpack(p.lo.as_ptr(), &raw mut lo);
                        let nxt_ok = !has_nxt || sift_bound_unpack(parts_sl[k + 1].lo.as_ptr(), &raw mut nxt);
                        if !lo_ok || !nxt_ok {
                            return Err(corrupt(format!(
                                "The lower bound of the partition {} is no bound.",
                                p.lineage
                            )));
                        }
                        if !host.rows_within(handle, &lo, has_nxt.then_some(&nxt))? {
                            return Err(corrupt(format!(
                                "Segment {} holds rows outside its partition {} of the key.",
                                ent.seg_gen, p.lineage
                            )));
                        }
                        break;
                    }
                    let nsb = handle.nsb;
                    for u in 0..nsb {
                        decode_unit_full(handle, u, batch)?;
                        collect_batch(host, index, sc, leaves, columns, batch, is_sc, hashes, &mut nscope_cnt)?;
                    }
                    Ok(())
                })();
                let cl = cseg_close_impl(seg);
                step?;
                cl?;
            } else if ent.kind != SIFT_SEG_TOMB {
                let _ = sift_rs_cwbuf_verify(index, &*ptr::from_ref(ent).cast(), sc)?;
                let mut n: c_int = 0;
                let mut bs = ptr::null_mut();
                sift_rs_cwbuf_batches(
                    index_p,
                    ptr::from_ref(ent).cast(),
                    sc,
                    {
                        let _h: *const sift_abi::HostMemCtx = segcx_p;
                        _h.as_ref()
                    },
                    &mut n,
                    ptr::null_mut(),
                    &mut bs,
                )?;
                for &bj in opt_slice(bs, n.max(0) as usize) {
                    collect_batch(host, index, sc, leaves, columns, &*bj, false, hashes, &mut nscope_cnt)?;
                }
            }
            *nscope_io = nscope_cnt;
            host_mcxt_reset(segcx_p)
        })();
        sift_cpg_unlock_page(index_p, SIFT_MAINT_LOCK_BLKNO, SHARE_LOCK);
        res
    }
}
pub(crate) fn vfy_step_scope_impl(
    host: &impl VfyHost,
    sleaf_sl: &[c_int],
    scols_sl: &[&[bool]],
) -> Result<(), SiftError> {
    let (mut e, mut prev) = (RowHashC::default(), RowHashC::default());
    loop {
        let mut s = RowHashC::default();
        if !host.next_row(&mut s)? {
            break;
        }
        if s.sleaf < 0 {
            e = s;
            continue;
        }
        let blk = (s.key >> 16) as u32;
        let off = (s.key & 0xffff) as u32;
        if prev.sleaf >= 0 && prev.key == s.key && prev.sleaf == s.sleaf && prev.skey == s.skey {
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
        let so = sleaf_sl
            .iter()
            .position(|&x| x == s.sleaf)
            .ok_or_else(|| corrupt(format!("Row ({blk},{off}) has an unknown scope key.")))?;
        let partial = scols_sl[so].contains(&false);
        if !vfy_scope_same_impl(&e, &s, so as i32, partial) {
            return Err(corrupt(format!(
                "The values of row ({blk},{off}) in the scope segments differ from those of the segments of the entities."
            )));
        }
        prev = s;
    }
    Ok(())
}
pub(crate) unsafe fn vfy_collect_all_keys_impl(
    host: &impl VfyHost,
    index: &HostRel,
    sc: &SiftColSchema,
    segcx: &HostMemCtx,
    batch: &mut SiftColBatchC,
    segs: &[SiftSegEntry],
) -> Result<(), SiftError> {
    let (index_p, segcx_p) = (index.as_ptr(), segcx.as_ptr());
    unsafe {
        for e in segs {
            if e.kind == SIFT_SEG_TOMB || (e.flags & SIFT_SEG_SCOPE) != 0 {
                continue;
            }
            host_mcxt_reset(segcx_p)?;
            if e.kind == SIFT_SEG_IMMUTABLE {
                crate::seg::with_open_seg(
                    {
                        let _h: *const sift_abi::HostRel = index_p;
                        _h.as_ref()
                    },
                    e,
                    sift_pg_base::pg::context(segcx_p),
                    |seg| {
                        let nsb = seg.nsb;
                        for u in 0..nsb {
                            decode_unit_full(seg, u, batch)?;
                            for &k in opt_slice(batch.keys, batch.nrows as usize) {
                                host.put_key(k)?;
                            }
                        }
                        Ok(())
                    },
                )?;
            } else {
                let mut n: c_int = 0;
                let mut bs = ptr::null_mut();
                sift_rs_cwbuf_batches(
                    index_p,
                    core::ptr::from_ref(e).cast(),
                    sc,
                    {
                        let _h: *const sift_abi::HostMemCtx = segcx_p;
                        _h.as_ref()
                    },
                    &mut n,
                    ptr::null_mut(),
                    &mut bs,
                )?;
                for &bj in opt_slice(bs, n.max(0) as usize) {
                    let bjr = &*bj;
                    for &k in opt_slice(bjr.keys, bjr.nrows as usize) {
                        host.put_key(k)?;
                    }
                }
            }
            host_mcxt_reset(segcx_p)?;
        }
        Ok(())
    }
}

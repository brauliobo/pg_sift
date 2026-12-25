//! Pure-Rust host leaf wrappers and orchestration replacing
//! `src/host_pg/f2_storage_pg_compact.c` and `src/host_pg/f2_storage_pg_prune.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_check_interrupts, sift_host_free};
use crate::f2_fsm_manifest_ffi::mf_rt_aux::read_col_delta_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_owners::require_owners_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_read::collect_range_inner;
use crate::f2_storage::store::store_open_impl;
use crate::f2d_storage_ffi::abi::{
    CColPred, CExtent, CGranuleDesc, CPartDesc, CRelFileLocator, CSecDirEntry, CVariantExcSummary,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftCompactIn, CSiftF2Rel, CSiftPartDesc,
};
use crate::f2d_storage_ffi::build_tier_anchor_ffi::CColDeltaAnchor;
use crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::{
    sift_f2_step_budget, sift_maint_stage, sift_maint_step_spent,
};
use crate::f2d_storage_ffi::compact_core_ffi::{sift_compact_bits_of, sift_compact_open_input};
use crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_rel;
use crate::f2d_storage_ffi::granule_abi::CZone;
use crate::f2d_storage_ffi::stor_pg::{
    SiftF2StorReq, st_fast, st_op, st_op_res, stor_globals, stor_mcxt_create, stor_mcxt_delete,
    stor_store_info,
};
use crate::f2e_f2agg_ffi::scan_zones::sift_f2_prune_exclude_part;
use crate::flip7_core_root::cache_lru::{
    SiftCacheLru, SiftCacheLruNode, sift_cache_lru_enter, sift_cache_lru_evict,
    sift_cache_lru_find, sift_cache_lru_touch,
};
use crate::flip7_core_root::extent::sift_ext_append;
use crate::guard::host_try;
use crate::r3_core_ffi::horizon::{sift_horizon_vacuum_read_end, sift_rs_r3_horizon_vac_acquire};
use crate::r3_core_ffi::memtrack::sift_mem_delete_release;
use crate::r3_f2_gp_ffi::build_ffi::CBuildPtr;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_r3_dv_extents_push;
use crate::r3_f2_gp_ffi::du_pg::{
    SiftF2DuReq, du_op_res, mf_find_entry_inner, part_change_lock_res, part_change_unlock,
    res_to_status, reset_mcxt, unit_to_status,
};
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_open_desc;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_blocks;
use crate::r3_f2_gp_ffi::gbuf_ffi::{sift_cache_commit, sift_cache_room};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::granule_part_ffi::part_ngranules;
use crate::r3_f2_gp_ffi::scan_ffi::sift_f2_part_cfilt;
use crate::r3_f2_gp_ffi::uniq_ffi::api::sift_f2_unique_order_begin;
use crate::r3_f2_gp_ffi::{corrupt_err, scope_alloc};

const SIFT_PARTITION_MERGE_BYTES: u64 = 50_331_648;
const SIFT_PARTENTRY_HAS_COL_DELTA: u32 = 32;
const SIFT_F2_SPLIT_LOCK_BLKNO: u32 = 4294965251;
const SIFT_PHASE_MERGE_NEIGHBOURS: c_int = 8;
const SIFT_TIER_FETCH_BATCH: usize = 8;

/* ---- Compact hooks (f2_storage_pg_compact.c) ---- */

pub unsafe fn sift_f2d_phase_compact_marks_overlap() {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 7;
    r.i32s[1] = 30;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_f2d_compact_drop_row_wide_try(
    rel: *mut c_void,
    rb: *const c_void,
    row: c_int,
    ev: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let store = crate::f2_storage::store::store_open_impl(rel)?;
        let mut r = SiftF2StorReq::default();
        r.i32s[0] = 0;
        r.i32s[1] = row;
        r.p[0] = rel;
        r.p[1] = rb.cast_mut();
        r.p[2] = ev;
        r.p[4] = store.cast();
        unsafe { st_op_res(3, &mut r) }
    })();
    unsafe { unit_to_status(res, err) }
}

#[repr(C)]
struct CExtVec {
    ext: *mut CExtent,
    n: c_int,
    cap: c_int,
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2d_compact_drop_cols_wide_try(
    rel: *mut c_void,
    v: *const c_void,
    remap: *const c_void,
    r0: c_int,
    r1: c_int,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let store = store_open_impl(rel)?;
        let si = unsafe { stor_store_info(store.cast(), 0) };
        if si.i32s[3] == 0 {
            return Ok(());
        }
        let gv = unsafe { &*v.cast::<crate::f2d_storage_ffi::granule_abi::CGranuleView>() };
        let ncols = i32::from(unsafe { (*gv.hdr).nchunks }) - 1;
        let mut drop_flags = vec![true; ncols.max(1) as usize];
        let remap_ncols = unsafe { *(remap.cast::<c_int>()) };
        let remap_phys = unsafe { *(remap.cast::<u8>().add(8).cast::<*const i16>()) };
        for c in 0..remap_ncols.max(0) as usize {
            let ph = unsafe { *remap_phys.add(c) } as i32;
            if ph >= 0 && ph < ncols {
                drop_flags[ph as usize] = false;
            }
        }
        let mut ev = CExtVec {
            ext: ptr::null_mut(),
            n: 0,
            cap: 0,
        };
        let store = crate::f2_storage::store::store_open_impl(rel)?;
        let mut r = SiftF2StorReq::default();
        r.i32s[0] = 1;
        r.i32s[1] = ncols;
        r.i32s[2] = r0;
        r.i32s[3] = r1;
        r.p[0] = rel;
        r.p[1] = v.cast_mut();
        r.p[2] = (&raw mut ev).cast();
        r.p[3] = drop_flags.as_ptr().cast_mut().cast();
        r.p[4] = store.cast();
        let st = unsafe { st_op_res(3, &mut r) };
        if st.is_ok() && ev.n > 0 {
            unsafe { sift_ext_append(rel_ext.cast(), nrel, ev.ext.cast(), ev.n) };
        }
        if !ev.ext.is_null() {
            unsafe { sift_host_free(ev.ext.cast()) };
        }
        st
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_f2d_spool_read_desc_try(
    source: *mut c_void,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 14;
    r.i32s[1] = 2;
    r.p[0] = source;
    r.p[1] = dst.cast();
    r.u64s[0] = size_of::<CPartDesc>() as u64;
    unsafe { st_op(4, &mut r, err) }
}

pub unsafe fn sift_f2d_compact_read_one_input_try(
    rel: *mut c_void,
    part_id: u64,
    found: *const c_void,
    hc: *mut c_void,
    dst_in: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let store = store_open_impl(rel)?;
        let si = unsafe { stor_store_info(store.cast(), 0) };
        let mut icx: *mut c_void = ptr::null_mut();
        let part = unsafe { sift_compact_open_input(rel, found.cast(), part_id as u32, &mut icx) };
        let mut gr = SiftF2DuReq::default();
        gr.i32s[0] = 12;
        gr.p[0] = rel;
        gr.p[1] = part;
        unsafe { du_op_res(1, &mut gr)? };
        let dir = gr.p[1].cast::<CGranuleDesc>();
        let ng = unsafe { part_ngranules(part) };
        let dst = unsafe { &mut *dst_in.cast::<CSiftCompactIn>() };
        dst.d = unsafe { *found.cast::<CPartDesc>() };
        dst.ngranules = ng;
        dst.g_hi = ng;
        let grows = scope_alloc((ng.max(1) as usize) * size_of::<u16>(), false)?.cast::<u16>();
        for g in 0..ng as usize {
            unsafe { *grows.add(g) = (*dir.add(g)).nrows };
        }
        dst.grows = grows;
        unsafe { sift_host_free(dir.cast()) };
        if si.i32s[4] != 0 {
            let mut rmr = SiftF2StorReq::default();
            rmr.i32s[0] = 2;
            rmr.p[0] = rel;
            rmr.p[1] = store.cast();
            rmr.p[2] = part;
            unsafe { st_op_res(3, &mut rmr)? };
            dst._dead_and_tail[5] = rmr.u64s[0];
        }
        unsafe { stor_mcxt_delete(icx) };
        let dead = unsafe { sift_compact_bits_of(rel, found.cast(), ng, grows, hc) };
        unsafe {
            ptr::copy_nonoverlapping(
                (&raw const dead).cast::<u8>(),
                dst._dead_and_tail.as_mut_ptr().cast::<u8>(),
                40,
            );
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

fn entry_idle(e: &sift_f2_manifest::wire::SiftPartitionEntry) -> bool {
    if crate::f2_fsm_manifest_ffi::mf_io::is_tail_backed(e) {
        return crate::f2_fsm_manifest_ffi::mf_io::disk_tail_blk(e) == INVALID_BLOCK_NUMBER;
    }
    e.l0_slab_blk == INVALID_BLOCK_NUMBER
        && e.pend_del_blk == INVALID_BLOCK_NUMBER
        && (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0
}

fn can_join_e(
    a: &sift_f2_manifest::wire::SiftPartitionEntry,
    b: &sift_f2_manifest::wire::SiftPartitionEntry,
) -> bool {
    entry_idle(a)
        && entry_idle(b)
        && a.total_bytes + b.total_bytes < SIFT_PARTITION_MERGE_BYTES
        && a.key_hi == b.key_lo
}

pub unsafe fn sift_f2d_compact_merge_neighbours_try(
    rel: *mut c_void,
    merged_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *merged_out = 0 };
    let res = (|| -> Result<c_int, SiftError> {
        host_try(|eb| unsafe { sift_rs_r3_horizon_vac_acquire(rel, false, eb) })?;
        struct VacG(*mut c_void);
        impl Drop for VacG {
            fn drop(&mut self) {
                unsafe { sift_horizon_vacuum_read_end(self.0) };
            }
        }
        let _vg = VacG(rel);
        let mut meta = sift_f2_manifest::wire::SiftColMetaPageData::default();
        host_try(|eb| unsafe {
            crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_col_meta_read_try(rel, &mut meta, eb)
        })?;
        let (mut entries, _) = collect_range_inner(
            rel,
            meta.partdir_root_blk,
            meta.partdir_level as u16,
            None,
            None,
            false,
        )?;
        let n = entries.len();
        let first = (0..n.saturating_sub(1)).find(|&k| can_join_e(&entries[k], &entries[k + 1]));
        let Some(first) = first else {
            return Ok(0);
        };
        let mut lr = SiftF2StorReq::default();
        lr.i32s[0] = 6;
        lr.i32s[1] = 1;
        lr.p[0] = rel;
        unsafe { st_fast(2, &mut lr) };
        if lr.i32s[2] == 0 {
            return Ok(0);
        }
        struct SplitLockG(*mut c_void);
        impl Drop for SplitLockG {
            fn drop(&mut self) {
                let mut ur = SiftF2StorReq::default();
                ur.i32s[0] = 6;
                ur.i32s[1] = 0;
                ur.p[0] = self.0;
                ur.u32s[0] = SIFT_F2_SPLIT_LOCK_BLKNO;
                unsafe { st_fast(2, &mut ur) };
            }
        }
        let _slg = SplitLockG(rel);
        let mut next: Vec<isize> = (0..n)
            .map(|k| if k + 1 < n { (k + 1) as isize } else { -1 })
            .collect();
        let mut i = first;
        let mut merged: c_int = 0;
        let budget = unsafe { sift_f2_step_budget() };
        while next[i] >= 0 && !unsafe { sift_maint_step_spent(budget) } {
            let j = next[i] as usize;
            let mut eb = SiftErrBuf::zeroed();
            if unsafe { sift_host_check_interrupts(&mut eb) } != SiftStatus::Ok {
                return Err(crate::r3_f2_gp_ffi::err_from_buf(
                    SiftStatus::ErrCanceled,
                    &eb,
                ));
            }
            unsafe { sift_maint_stage(SIFT_PHASE_MERGE_NEIGHBOURS as u32, i as u64, n as u64) };
            if !can_join_e(&entries[i], &entries[j]) {
                i = j;
                continue;
            }
            let pid_a = entries[i].part_id;
            let pid_b = entries[j].part_id;
            let lo = pid_a.min(pid_b);
            let hi = pid_a.max(pid_b);
            unsafe { part_change_lock_res(rel, lo)? };
            if hi != lo {
                if let Err(e) = unsafe { part_change_lock_res(rel, hi) } {
                    unsafe { part_change_unlock(rel, lo) };
                    return Err(e);
                }
            }
            let step_res = (|| -> Result<bool, SiftError> {
                let key_a = entries[i].key_lo;
                let key_b = entries[j].key_lo;
                let (fa, _, ea) = unsafe { mf_find_entry_inner(rel, pid_a, key_a.as_ptr())? };
                let (fb, _, eb_ent) = unsafe { mf_find_entry_inner(rel, pid_b, key_b.as_ptr())? };
                entries[i] = ea;
                entries[j] = eb_ent;
                let join = fa
                    && fb
                    && entries[i].key_hi == entries[j].key_lo
                    && can_join_e(&entries[i], &entries[j]);
                if join {
                    let mut mr = SiftF2StorReq::default();
                    mr.i32s[0] = 7;
                    mr.p[0] = rel;
                    mr.u64s[0] = pid_a;
                    mr.u64s[1] = pid_b;
                    mr.p[1] = entries[i].key_lo.as_ptr().cast_mut().cast();
                    mr.p[2] = entries[j].key_lo.as_ptr().cast_mut().cast();
                    unsafe { st_op_res(3, &mut mr)? };
                }
                Ok(join)
            })();
            if hi != lo {
                unsafe { part_change_unlock(rel, hi) };
            }
            unsafe { part_change_unlock(rel, lo) };
            if step_res? {
                let mut dr = SiftF2StorReq::default();
                dr.i32s[0] = 6;
                dr.p[0] = rel;
                unsafe { st_op_res(3, &mut dr)? };
                merged += 1;
                entries[i].total_bytes += entries[j].total_bytes;
                entries[i].key_hi = entries[j].key_hi;
                next[i] = next[j];
            } else {
                i = j;
            }
        }
        Ok(merged)
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some(m) = v {
        unsafe { *merged_out = m };
    }
    st
}

pub unsafe fn sift_f2d_store_open_try(
    rel: *mut c_void,
    store_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(store_open_impl(rel), err) };
    if let Some(s) = v {
        unsafe { *store_out = s.cast() };
    }
    st
}

pub unsafe fn sift_f2d_store_delta_attnum(store: *const c_void, c: c_int) -> i16 {
    let si = unsafe { stor_store_info(store, 0) };
    if c < si.i32s[1] {
        let mut r = SiftF2StorReq::default();
        r.i32s[0] = 8;
        r.i32s[1] = 8;
        r.i32s[2] = c;
        r.p[0] = store.cast_mut();
        unsafe { st_fast(2, &mut r) };
        r.u64s[0] as i64 as i16
    } else {
        (c + 1) as i16
    }
}

pub unsafe fn sift_f2d_fold_folds_granule(fold: *mut c_void, src_gen: u64, granule: u32) -> bool {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 4;
    r.p[0] = fold;
    r.u64s[0] = src_gen;
    r.u32s[0] = granule;
    unsafe { st_fast(1, &mut r) };
    r.i32s[1] != 0
}

/* ---- Prune / Stage validate / Tier / Anchor LRU (f2_storage_pg_prune.c) ---- */

pub unsafe fn sift_f2d_col_rel_schema(index: *mut c_void) -> *const CSiftColSchema {
    let mut r = crate::r3_f2_gp_ffi::du_pg::SiftF2DuReq::default();
    r.i32s[0] = 4;
    r.p[0] = index;
    let mut eb = SiftErrBuf::zeroed();
    if unsafe { crate::r3_f2_gp_ffi::du_pg::du_op(10, &mut r, &mut eb) } == SiftStatus::Ok {
        r.p[1].cast()
    } else {
        ptr::null()
    }
}

pub unsafe fn sift_f2d_f2_rel(index: *mut c_void) -> *const CSiftF2Rel {
    unsafe { sift_f2_rel(index).cast() }
}

pub unsafe fn sift_f2d_mf_read_col_delta_flags_try(
    index: *mut c_void,
    e: *const c_void,
    flags_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ent = unsafe { &*e.cast::<sift_f2_manifest::wire::SiftPartitionEntry>() };
    let (v, st) = unsafe { res_to_status(read_col_delta_inner(index, ent), err) };
    if let Some(a) = v {
        unsafe { *flags_out = a.flags };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2d_part_cfilt_try(
    index: *mut c_void,
    part: *const c_void,
    schema: *const c_void,
    exc: *const CVariantExcSummary,
    nexc: c_int,
    preds: *const CColPred,
    npreds: c_int,
    cf_ok: *const bool,
    part_cf: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe {
        crate::r3_f2_gp_ffi::scan_ffi::part_cfilt_impl(
            index,
            part.cast(),
            schema.cast(),
            exc.cast(),
            nexc,
            preds.cast(),
            npreds,
            cf_ok,
            part_cf.cast(),
        )
    };
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some(ok) = v {
        unsafe { *ok_out = ok };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2d_prune_exclude_part_try(
    index: *mut c_void,
    tests: *const c_void,
    ntests: c_int,
    schema: *const CSiftColSchema,
    part: *const c_void,
    zs: *const CSecDirEntry,
    zbl: *const *const CZone,
    g: u32,
    nrows: u32,
    exc: *const CVariantExcSummary,
    nexc: c_int,
    out_excl: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = err;
    let ex = unsafe {
        sift_f2_prune_exclude_part(
            index,
            tests.cast(),
            ntests,
            schema.cast(),
            part,
            zs.cast(),
            zbl.cast(),
            g,
            nrows,
            exc.cast(),
            nexc,
        )
    };
    unsafe { *out_excl = ex };
    SiftStatus::Ok
}

pub unsafe fn sift_f2d_mask_and_gran(
    dst: *mut u64,
    a: *const u64,
    b: *const u64,
    nrows: u16,
) -> u32 {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 7;
    r.p[0] = dst.cast();
    r.p[1] = a.cast_mut().cast();
    r.p[2] = b.cast_mut().cast();
    r.u32s[0] = u32::from(nrows);
    unsafe { st_fast(1, &mut r) };
    r.u32s[0]
}

pub unsafe fn sift_f2d_stage_check_unique_try(
    st_p: *mut c_void,
    bs_p: *mut c_void,
    next: *mut c_void,
    ran_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ran_out = false };
    let res = (|| -> Result<bool, SiftError> {
        let st =
            unsafe { &mut *st_p.cast::<crate::r3_f2_gp_ffi::build_ffi::stage_abi::CF2Stage>() };
        if st.key_spec.ncols == 0 {
            return Ok(false);
        }
        let bs = CBuildPtr(bs_p.cast());
        let cx = unsafe { stor_mcxt_create(st.cx, c"sift f2 unique validation".as_ptr(), 0)? };
        let old = unsafe { sift_r3_mcxt_current() };
        unsafe { sift_r3_mcxt_switch(cx) };
        let mut part: u32 = 0;
        let loop_res = (|| -> Result<(), SiftError> {
            loop {
                let p = if !next.is_null() {
                    unsafe { &*next.cast::<AtomicU32>() }.fetch_add(1, Ordering::Relaxed)
                } else {
                    let cur = part;
                    part += 1;
                    cur
                };
                if p >= st.nparts as u32 {
                    break;
                }
                let unique =
                    unsafe { sift_f2_unique_order_begin(bs.heap(), bs.index(), bs.f().cast()) };
                host_try(|eb| unsafe {
                    crate::r3_f2_gp_ffi::build_ffi::stage_merge::sift_r3_f2_stage_merge_partition(
                        st_p.cast(),
                        bs_p.cast(),
                        p as c_int,
                        unique.cast(),
                        eb,
                    )
                })?;
                unsafe { reset_mcxt(cx) };
            }
            for f in &mut st.reduce.files {
                if !f.is_null() {
                    let mut cr = SiftF2StorReq::default();
                    cr.i32s[0] = 14;
                    cr.i32s[1] = 4;
                    cr.p[0] = (f as *mut *mut c_void).cast();
                    unsafe { st_op_res(4, &mut cr)? };
                }
            }
            Ok(())
        })();
        unsafe {
            sift_r3_mcxt_switch(old);
            sift_mem_delete_release(cx);
        }
        loop_res?;
        Ok(true)
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some(ran) = v {
        unsafe { *ran_out = ran };
    }
    st
}

pub unsafe fn sift_f2d_tier_refs_try(
    rel: *mut c_void,
    n_out: *mut c_int,
    refs_out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 0;
    r.p[0] = rel;
    let st = unsafe { st_op(5, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *n_out = r.i32s[1];
            *refs_out = r.p[1].cast();
        }
    }
    st
}

pub unsafe fn sift_f2d_tier_check_one_try(
    rel: *mut c_void,
    _part_gen: u64,
    tier_ref: *const u8,
    st_out: *mut c_int,
    msg_buf: *mut c_char,
    msg_cap: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 1;
    r.p[0] = rel;
    r.p[1] = tier_ref.cast_mut().cast();
    r.p[2] = msg_buf.cast();
    r.u64s[0] = msg_cap as u64;
    let st = unsafe { st_op(5, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *st_out = r.i32s[1] };
    }
    st
}

pub unsafe fn sift_f2d_tier_raise_try(
    st_code: c_int,
    msg: *const c_char,
    what: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = st_code;
    r.p[0] = msg.cast_mut().cast();
    r.p[1] = what.cast_mut().cast();
    unsafe { st_op(5, &mut r, err) }
}

pub unsafe fn sift_f2d_tier_host_open_try(
    rel: *mut c_void,
    part_gen: u64,
    image_out: *mut *mut c_char,
    image_len_out: *mut u32,
    remote_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::f2d_storage_ffi::stor_pg::st_req(3, 0, rel, ptr::null_mut());
    r.u64s[0] = part_gen;
    let st = unsafe { st_op(5, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            (*image_out, *image_len_out, *remote_out) = (r.p[1].cast(), r.u32s[0], r.p[2]);
        }
    }
    st
}

pub unsafe fn sift_f2d_tier_host_prime_try(
    rel: *mut c_void,
    parts: *const *const c_void,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let nu = n as usize;
        if nu > SIFT_TIER_FETCH_BATCH {
            return Err(crate::r3_f2_gp_ffi::invalid_err(format!(
                "sift: {n} parts to prime, at most {SIFT_TIER_FETCH_BATCH}"
            )));
        }
        let mut gens = [0u64; SIFT_TIER_FETCH_BATCH];
        for i in 0..nu {
            gens[i] = unsafe { (*(*parts.add(i)).cast::<CPartDesc>()).part_gen };
        }
        let mut refs = [sift_f2_manifest::wire::SiftTierPartRef::default(); SIFT_TIER_FETCH_BATCH];
        let mut found = [false; SIFT_TIER_FETCH_BATCH];
        unsafe {
            crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_ref_find_batch(
                rel,
                gens.as_ptr(),
                n,
                refs.as_mut_ptr().cast(),
                found.as_mut_ptr(),
            );
        }
        for i in 0..nu {
            if !found[i] {
                let rname = unsafe {
                    CStr::from_ptr(
                        crate::f2d_storage_ffi::stor_pg::stor_rel_info(rel, ptr::null_mut()).p[1]
                            .cast(),
                    )
                    .to_string_lossy()
                };
                return Err(corrupt_err(format!(
                    "sift index \"{rname}\": part {} is in object storage and the tier directory has no ref for it",
                    gens[i]
                )));
            }
        }
        let mut done = [false; SIFT_TIER_FETCH_BATCH];
        for i in 0..nu {
            if done[i] {
                continue;
            }
            let pid = refs[i].policy_id;
            let mut batch =
                [sift_f2_manifest::wire::SiftTierPartRef::default(); SIFT_TIER_FETCH_BATCH];
            let mut count = 0usize;
            for j in i..nu {
                if !done[j] && refs[j].policy_id == pid {
                    batch[count] = refs[j];
                    done[j] = true;
                    count += 1;
                }
            }
            if count > 1 {
                let mut pr = SiftF2StorReq::default();
                pr.i32s[0] = 5;
                pr.i32s[1] = count as i32;
                pr.u32s[0] = pid;
                pr.p[0] = rel;
                pr.p[1] = batch.as_ptr().cast_mut().cast();
                unsafe { st_op_res(5, &mut pr)? };
            }
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_f2d_tier_host_pf_open_try(
    rel: *mut c_void,
    remote: *mut c_void,
    pf_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 0;
    r.p[0] = rel;
    r.p[1] = remote;
    let st = unsafe { st_op(5, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *pf_out = r.p[2] };
    }
    st
}

pub unsafe fn sift_f2d_tier_host_read_try(
    rel: *mut c_void,
    remote: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 1;
    r.p[0] = rel;
    r.p[1] = remote;
    r.p[2] = dst;
    r.u64s[0] = off;
    r.u64s[1] = len;
    unsafe { st_op(5, &mut r, err) }
}

pub unsafe fn sift_f2d_tier_host_read_ranges_try(
    rel: *mut c_void,
    remote: *mut c_void,
    ranges: *const c_void,
    n: c_int,
    dst_base: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 2;
    r.i32s[2] = n;
    r.p[0] = rel;
    r.p[1] = remote;
    r.p[2] = ranges.cast_mut();
    r.p[3] = dst_base.cast();
    unsafe { st_op(5, &mut r, err) }
}

pub unsafe fn sift_f2d_part_lock_acquire(
    rel: *mut c_void,
    part_id: u64,
    kind: c_int,
    conditional: bool,
) -> bool {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 6;
    r.i32s[1] = 2;
    r.i32s[2] = kind;
    r.i32s[3] = i32::from(conditional);
    r.p[0] = rel;
    r.u64s[0] = part_id;
    unsafe { st_fast(2, &mut r) };
    r.i32s[2] != 0
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2d_tier_release_one_try(
    rel: *mut c_void,
    part_id: u32,
    desc: *const c_void,
    dropped: bool,
    checked: *mut bool,
    ext_vec: *mut *mut CExtent,
    ext_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let d = unsafe { &*desc.cast::<CSiftPartDesc>() };
        if !unsafe { *checked } && dropped && (d.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0 {
            require_owners_inner(rel)?;
            unsafe { *checked = true };
        }
        if (u32::from(d.ext_flags) & u32::from(SIFT_PART_EXT_REMOTE)) == 0
            && (d.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) == 0
        {
            let mut part: *mut c_void = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_r3_part_open_desc(rel, desc.cast(), part_id, &mut part, eb)
            })?;
            let mut nb: c_int = 0;
            let mut blocks: *mut CExtent = ptr::null_mut();
            host_try(|eb| unsafe { sift_r3_part_blocks(part, &mut nb, &mut blocks, eb) })?;
            unsafe { sift_ext_append(ext_vec.cast(), ext_n, blocks.cast(), nb) };
        }
        if dropped {
            host_try(|eb| unsafe {
                sift_r3_dv_extents_push(rel, desc.cast(), ext_vec, ext_n, eb)
            })?;
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

/* ---- Anchor LRU (direct Rust calls to `flip7_core_root::cache_lru`) ---- */

#[repr(C)]
struct AnchorKey {
    part_id: u64,
    gen_num: u64,
    loc: CRelFileLocator,
    blk: u32,
}

#[repr(C)]
struct AnchorMemo {
    key: AnchorKey,
    node: SiftCacheLruNode,
    anchor: CColDeltaAnchor,
}

#[inline]
unsafe fn anchors_lru() -> *mut SiftCacheLru {
    unsafe { crate::f2d_storage_ffi::stor_pg::stor_sift_globals().p[5].cast() }
}

pub unsafe fn sift_f2d_anchor_lru_evict() -> bool {
    unsafe { sift_cache_lru_evict(anchors_lru().cast()) }
}

pub unsafe fn sift_f2d_anchor_lru_get(
    loc: *const CRelFileLocator,
    part_id: u64,
    gen_num: u64,
    blk: u32,
    out: *mut CColDeltaAnchor,
) -> bool {
    let key = AnchorKey {
        part_id,
        gen_num,
        loc: unsafe { *loc },
        blk,
    };
    let lru = unsafe { anchors_lru() };
    let m = unsafe { sift_cache_lru_find(lru, (&raw const key).cast()) }.cast::<AnchorMemo>();
    if m.is_null() {
        return false;
    }
    unsafe {
        *out = (*m).anchor;
        sift_cache_lru_touch(lru, m.cast());
    }
    true
}

pub unsafe fn sift_f2d_anchor_lru_put(
    loc: *const CRelFileLocator,
    part_id: u64,
    gen_num: u64,
    blk: u32,
    val: *const CColDeltaAnchor,
) {
    if !unsafe { sift_cache_room(size_of::<AnchorMemo>()) } {
        return;
    }
    let key = AnchorKey {
        part_id,
        gen_num,
        loc: unsafe { *loc },
        blk,
    };
    let lru = unsafe { anchors_lru() };
    let m = unsafe { sift_cache_lru_enter(lru, (&raw const key).cast()) }.cast::<AnchorMemo>();
    unsafe { (*m).anchor = *val };
    if !unsafe { sift_cache_commit() } {
        unsafe { crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_manifest_anchor_forget() };
    }
}

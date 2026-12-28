use crate::c::{sift_host_check_interrupts, sift_host_free};
use crate::f2::manifest::mf::rt_owners::require_owners_inner;
use crate::f2::manifest::mf::rt_parts::read_col_delta_inner;
use crate::f2::manifest::mf::rt_read::collect_range_inner;
use crate::f2::storage::abi::base::{
    CColPred, CExtent, CGranuleDesc, CPartDesc, CRelFileLocator, CSecDirEntry, CVariantExcSummary,
};
use crate::f2::storage::abi::consts::{
    SIFT_F2_SPLIT_LOCK_BLKNO, SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTITION_MERGE_BYTES,
};
use crate::f2::storage::abi::granule::CZone;
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftCompactIn, CSiftF2Rel, CSiftPartDesc};
use crate::f2::storage::build::core::CBuildPtr;
use crate::f2::storage::build::du::{
    SiftF2DuReq, du_op_res, mf_find_entry_inner, part_change_lock_res, part_change_unlock,
    res_to_status, reset_mcxt,
};
use crate::f2::storage::common::{corrupt_err, scope_alloc};
use crate::f2::storage::compact::runner::vac::maint_api::{
    sift_f2_step_budget, sift_maint_stage, sift_maint_step_spent,
};
use crate::f2::storage::compact::runner::{sift_compact_bits_of, sift_compact_open_input};
use crate::f2::storage::granule::part::part_ngranules;
use crate::f2::storage::l0::delvec::dv_exports::sift_r3_dv_extents_push;
use crate::f2::storage::l0::gbuf::{sift_cache_commit, sift_cache_room};
use crate::f2::storage::l0::uniq::api::sift_f2_unique_order_begin;
use crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc;
use crate::f2::storage::part::base::read::sift_r3_part_blocks;
use crate::f2::storage::root::rel::rel::sift_f2_rel;
use crate::f2::storage::root::stor::{
    SiftF2StorReq, st_fast, st_op, st_op_res, stor_mcxt_create, stor_mcxt_delete, stor_store_info,
};
use crate::f2::storage::store::store_open_impl;
use crate::f2::storage::tier::build_anchor::CColDeltaAnchor;
use crate::host::{
    SiftCacheLru, SiftCacheLruNode, sift_cache_lru_enter, sift_cache_lru_evict,
    sift_cache_lru_find, sift_cache_lru_touch,
};
use crate::host::{sift_f2_prune_exclude_part, sift_mem_delete_release};
use crate::host::{sift_horizon_vacuum_read_end, sift_rs_r3_horizon_vac_acquire};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_core::sys::root::extent::sift_ext_append;
const SIFT_PHASE_MERGE_NEIGHBOURS: c_int = 8;
use crate::f2::storage::abi::consts::SIFT_TIER_FETCH_BATCH;
/* ---- Compact hooks (f2_storage_pg_compact.c) ---- */
pub fn sift_f2d_phase_compact_marks_overlap() {
    let mut r = SiftF2StorReq::default().with_i32s([7, 30]);
    st_fast(2, &mut r);
}
pub unsafe fn sift_f2d_compact_drop_row_wide_try(
    rel: *mut HostRel,
    rb: *const c_void,
    row: c_int,
    ev: *mut c_void,
) -> Result<(), SiftError> {
    (|| -> Result<(), SiftError> {
        let store = crate::f2::storage::store::store_open_impl(rel)?;
        let mut r = SiftF2StorReq::default()
            .with_i32s([0, row])
            .ptrs((rel, rb.cast_mut(), ev));
        r.p[4] = store.cast();
        st_op_res(3, &mut r)
    })()
}
#[repr(C)]
#[derive(Debug)]
pub struct CExtVec {
    pub ext: *mut CExtent,
    pub n: c_int,
    pub cap: c_int,
}
pub unsafe fn sift_f2d_compact_drop_cols_wide_try(
    rel: *mut HostRel,
    v: *const c_void,
    remap: *const c_void,
    r0: c_int,
    r1: c_int,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
) -> Result<(), SiftError> {
    (|| -> Result<(), SiftError> {
        let store = store_open_impl(rel)?;
        let si = unsafe { stor_store_info(store, 0) };
        if si.i32s[3] == 0 {
            return Ok(());
        }
        let gv = unsafe { &*v.cast::<crate::f2::storage::abi::granule::CGranuleView>() };
        let ncols = i32::from(unsafe { (*gv.hdr).nchunks }) - 1;
        let mut drop_flags = vec![true; ncols.max(1) as usize];
        let remap_ncols = unsafe { *(remap.cast::<c_int>()) };
        let remap_phys = unsafe { *(remap.byte_add(8).cast::<*const i16>()) };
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
        let store = crate::f2::storage::store::store_open_impl(rel)?;
        let mut r = SiftF2StorReq::default()
            .with_i32s([1, ncols, r0, r1])
            .ptrs((
                rel,
                v.cast_mut(),
                &raw mut ev,
                drop_flags.as_ptr().cast_mut(),
                store,
            ));
        let st = st_op_res(3, &mut r);
        if st.is_ok() && ev.n > 0 {
            unsafe { sift_ext_append(rel_ext.cast(), nrel, ev.ext.cast(), ev.n) };
        }
        if !ev.ext.is_null() {
            unsafe { sift_host_free(ev.ext) };
        }
        st
    })()
}
pub unsafe fn sift_f2d_spool_read_desc_try(
    source: *mut c_void,
    dst: *mut u8,
) -> Result<(), SiftError> {
    let mut r = SiftF2StorReq::default()
        .with_i32s([14, 2])
        .ptrs((source, dst))
        .with_u64s([size_of::<CPartDesc>() as u64]);
    crate::storage::root::stor::st_op_res(4, &mut r)
}
pub unsafe fn sift_f2d_compact_read_one_input_try(
    rel: *mut HostRel,
    part_id: u64,
    found: *const c_void,
    hc: *mut c_void,
    dst_in: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let store = store_open_impl(rel)?;
            let si = stor_store_info(store, 0);
            let mut icx = ptr::null_mut();
            let part = sift_compact_open_input(rel, found, part_id as u32, &mut icx);
            let mut gr = SiftF2DuReq::default().with_i32s([12]).ptrs((rel, part));
            du_op_res(1, &mut gr)?;
            let dir = gr.p[1].cast::<CGranuleDesc>();
            let ng = part_ngranules(part);
            let dst = &mut *dst_in.cast::<CSiftCompactIn>();
            dst.d = *found.cast();
            dst.ngranules = ng;
            dst.g_hi = ng;
            let grows = scope_alloc((ng.max(1) as usize) * size_of::<u16>(), false)?.cast::<u16>();
            for g in 0..ng as usize {
                *grows.add(g) = (*dir.add(g)).nrows;
            }
            dst.grows = grows;
            sift_host_free(dir);
            if si.i32s[4] != 0 {
                let mut rmr = SiftF2StorReq::default()
                    .with_i32s([2])
                    .ptrs((rel, store, part));
                st_op_res(3, &mut rmr)?;
                dst.remap = rmr.u64s[0] as *mut c_void;
            }
            stor_mcxt_delete(icx);
            let dead = sift_compact_bits_of(rel, found, ng, grows, hc);
            ptr::copy_nonoverlapping(
                (&raw const dead).cast::<u8>(),
                (&raw mut dst.dead).cast::<u8>(),
                40,
            );
            Ok(())
        })()
    }
}
fn entry_idle(e: &sift_f2_manifest::wire::SiftPartitionEntry) -> bool {
    if crate::f2::manifest::mf::io::is_tail_backed(e) {
        return crate::f2::manifest::mf::io::disk_tail_blk(e) == INVALID_BLOCK_NUMBER;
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
    rel: *mut HostRel,
    merged_out: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *merged_out = 0;
        let res = (|| -> Result<c_int, SiftError> {
            host_result!(sift_rs_r3_horizon_vac_acquire(rel, false))?;
            struct VacG(*mut c_void);
            impl Drop for VacG {
                fn drop(&mut self) {
                    unsafe { sift_horizon_vacuum_read_end(self.0.cast()) };
                }
            }
            let _vg = VacG(rel.cast());
            let meta = sift_pg_base::guard::host_out(
                sift_f2_manifest::wire::SiftColMetaPageData::default(),
                |output, eb| {
                    crate::f2::manifest::pg_io::sift_f2_pg_col_meta_read_try(rel, output, eb)
                },
            )?;
            let (mut entries, _) = collect_range_inner(
                rel,
                meta.partdir_root_blk,
                meta.partdir_level as u16,
                None,
                None,
                false,
            )?;
            let n = entries.len();
            let first =
                (0..n.saturating_sub(1)).find(|&k| can_join_e(&entries[k], &entries[k + 1]));
            let Some(first) = first else {
                return Ok(0);
            };
            let mut lr = SiftF2StorReq::default().with_i32s([6, 1]).p(0, rel);
            st_fast(2, &mut lr);
            if lr.i32s[2] == 0 {
                return Ok(0);
            }
            struct SplitLockG(*mut c_void);
            impl Drop for SplitLockG {
                fn drop(&mut self) {
                    let mut ur = SiftF2StorReq::default()
                        .with_i32s([6, 0])
                        .p(0, self.0)
                        .with_u32s([SIFT_F2_SPLIT_LOCK_BLKNO]);
                    st_fast(2, &mut ur);
                }
            }
            let _slg = SplitLockG(rel.cast());
            let mut next: Vec<isize> = (0..n)
                .map(|k| if k + 1 < n { (k + 1) as isize } else { -1 })
                .collect();
            let mut i = first;
            let mut merged: c_int = 0;
            let budget = sift_f2_step_budget();
            while next[i] >= 0 && !sift_maint_step_spent(budget) {
                let j = next[i] as usize;
                let mut eb = SiftErrBuf::default();
                if sift_host_check_interrupts(&mut eb) != SiftStatus::Ok {
                    return Err(crate::f2::storage::common::err_from_buf(
                        SiftStatus::ErrCanceled,
                        &eb,
                    ));
                }
                sift_maint_stage(SIFT_PHASE_MERGE_NEIGHBOURS as u32, i as u64, n as u64);
                if !can_join_e(&entries[i], &entries[j]) {
                    i = j;
                    continue;
                }
                let pid_a = entries[i].part_id;
                let pid_b = entries[j].part_id;
                let lo = pid_a.min(pid_b);
                let hi = pid_a.max(pid_b);
                part_change_lock_res(rel, lo)?;
                if hi != lo {
                    if let Err(e) = part_change_lock_res(rel, hi) {
                        part_change_unlock(rel, lo);
                        return Err(e);
                    }
                }
                let step_res = (|| -> Result<bool, SiftError> {
                    let key_a = entries[i].key_lo;
                    let key_b = entries[j].key_lo;
                    let (fa, _, ea) = mf_find_entry_inner(rel, pid_a, key_a.as_ptr())?;
                    let (fb, _, eb_ent) = mf_find_entry_inner(rel, pid_b, key_b.as_ptr())?;
                    entries[i] = ea;
                    entries[j] = eb_ent;
                    let join = fa
                        && fb
                        && entries[i].key_hi == entries[j].key_lo
                        && can_join_e(&entries[i], &entries[j]);
                    if join {
                        let mut mr = SiftF2StorReq::default();
                        mr.i32s[0] = 7;
                        mr.p[0] = rel.cast();
                        mr.u64s[0] = pid_a;
                        mr.u64s[1] = pid_b;
                        mr.p[1] = entries[i].key_lo.as_ptr().cast_mut().cast();
                        mr.p[2] = entries[j].key_lo.as_ptr().cast_mut().cast();
                        st_op_res(3, &mut mr)?;
                    }
                    Ok(join)
                })();
                if hi != lo {
                    part_change_unlock(rel, hi);
                }
                part_change_unlock(rel, lo);
                if step_res? {
                    let mut dr = SiftF2StorReq::default().with_i32s([6]).p(0, rel);
                    st_op_res(3, &mut dr)?;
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
        let (v, st) = res_to_status(res, err);
        if let Some(m) = v {
            *merged_out = m;
        }
        st
    }
}
pub unsafe fn sift_f2d_store_open_try(
    rel: *mut HostRel,
    store_out: &mut *const sift_pg_table::types::CSiftF2Store,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(store_open_impl(rel), err) };
    if let Some(s) = v {
        *store_out = s;
    }
    st
}
pub unsafe fn sift_f2d_store_delta_attnum(
    store: *const sift_pg_table::types::CSiftF2Store,
    c: c_int,
) -> i16 {
    let si = unsafe { stor_store_info(store, 0) };
    if c < si.i32s[1] {
        let mut r = SiftF2StorReq::default()
            .with_i32s([8, 8, c])
            .p(0, store.cast_mut());
        st_fast(2, &mut r);
        r.u64s[0] as i64 as i16
    } else {
        (c + 1) as i16
    }
}
pub fn sift_f2d_fold_folds_granule(fold: *mut c_void, src_gen: u64, granule: u32) -> bool {
    let mut r = SiftF2StorReq::default()
        .with_i32s([5, 4])
        .p(0, fold)
        .with_u64s([src_gen])
        .with_u32s([granule]);
    st_fast(1, &mut r);
    r.i32s[1] != 0
}
/* ---- Prune / Stage validate / Tier / Anchor LRU (f2_storage_pg_prune.c) ---- */
pub unsafe fn sift_f2d_col_rel_schema(index: *mut HostRel) -> *const CSiftColSchema {
    let mut r = crate::f2::storage::build::du::SiftF2DuReq::default();
    r.i32s[0] = 4;
    r.p[0] = index.cast();
    let mut eb = SiftErrBuf::default();
    if unsafe { crate::f2::storage::build::du::du_op(10, &mut r, &mut eb) } == SiftStatus::Ok {
        r.p[1].cast()
    } else {
        ptr::null()
    }
}
pub unsafe fn sift_f2d_f2_rel(index: *mut HostRel) -> *const CSiftF2Rel {
    unsafe { sift_f2_rel(index) }
}
pub unsafe fn sift_f2d_mf_read_col_delta_flags_try(
    index: *mut HostRel,
    e: *const c_void,
    flags_out: &mut u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ent = &*e.cast::<sift_f2_manifest::wire::SiftPartitionEntry>();
        let (v, st) = res_to_status(read_col_delta_inner(index, ent), err);
        if let Some(a) = v {
            *flags_out = a.flags;
        }
        st
    }
}
#[derive(Debug)]
pub struct SiftF2dPartCfiltTryArgs<'a0, 'a1> {
    pub index: *mut HostRel,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub schema: *const c_void,
    pub exc: *const CVariantExcSummary,
    pub nexc: c_int,
    pub preds: *const CColPred,
    pub npreds: c_int,
    pub cf_ok: *const bool,
    pub part_cf: *mut c_void,
    pub ok_out: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_f2d_part_cfilt_try(
    SiftF2dPartCfiltTryArgs {
        index,
        part,
        schema,
        exc,
        nexc,
        preds,
        npreds,
        cf_ok,
        part_cf,
        ok_out,
        err,
    }: SiftF2dPartCfiltTryArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let res = crate::f2::storage::build::scan::part_cfilt_impl(
            crate::f2::storage::build::scan::PartCfiltImplArgs {
                rel: index,
                part,
                schema: schema.cast(),
                exc,
                nexc,
                preds,
                npreds,
                cf_ok,
                cf: part_cf.cast(),
            },
        );
        let (v, st) = res_to_status(res, err);
        if let Some(ok) = v {
            *ok_out = ok;
        }
        st
    }
}
#[derive(Debug)]
pub struct SiftF2dPruneExcludePartTryArgs<'a0> {
    pub index: *mut HostRel,
    pub tests: *const c_void,
    pub ntests: c_int,
    pub schema: *const CSiftColSchema,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub zs: *const CSecDirEntry,
    pub zbl: *const *const CZone,
    pub g: u32,
    pub nrows: u32,
    pub exc: *const CVariantExcSummary,
    pub nexc: c_int,
    pub out_excl: &'a0 mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_f2d_prune_exclude_part_try(
    SiftF2dPruneExcludePartTryArgs {
        index,
        tests,
        ntests,
        schema,
        part,
        zs,
        zbl,
        g,
        nrows,
        exc,
        nexc,
        out_excl,
        err,
    }: SiftF2dPruneExcludePartTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        let _ = err;
        let ex = sift_f2_prune_exclude_part(
            index,
            tests.cast(),
            ntests,
            schema.cast(),
            part.cast(),
            zs.cast(),
            zbl.cast(),
            g,
            nrows,
            exc.cast(),
            nexc,
        );
        *out_excl = ex;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_f2d_mask_and_gran(
    dst: *mut u64,
    a: *const u64,
    b: *const u64,
    nrows: u16,
) -> u32 {
    let mut r = SiftF2StorReq::default()
        .with_i32s([7])
        .ptrs((dst, a.cast_mut(), b.cast_mut()))
        .with_u32s([u32::from(nrows)]);
    st_fast(1, &mut r);
    r.u32s[0]
}
pub unsafe fn sift_f2d_stage_check_unique_try(
    st_p: *mut c_void,
    bs_p: *mut sift_abi::HostF2Build,
    next: *mut c_void,
    ran_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ran_out = false;
        let res = (|| -> Result<bool, SiftError> {
            let st = &mut *st_p.cast::<crate::f2::storage::build::core::stage_abi::CF2Stage>();
            if st.key_spec.ncols == 0 {
                return Ok(false);
            }
            let bs = CBuildPtr(bs_p.cast());
            let cx = stor_mcxt_create(st.cx, c"sift f2 unique validation".as_ptr(), 0)?;
            let old = sift_r3_mcxt_current();
            sift_r3_mcxt_switch(cx);
            let mut part = 0u32;
            let loop_res = (|| -> Result<(), SiftError> {
                loop {
                    let p = if !next.is_null() {
                        (&*next.cast::<AtomicU32>()).fetch_add(1, Ordering::Relaxed)
                    } else {
                        let cur = part;
                        part += 1;
                        cur
                    };
                    if p >= st.nparts as u32 {
                        break;
                    }
                    let unique = sift_f2_unique_order_begin(
                        bs.heap().cast(),
                        bs.index().cast(),
                        bs.f().cast(),
                    );
                    (
                    host_result!(crate::f2::storage::build::core::stage_merge::sift_r3_f2_stage_merge_partition(st_p.cast(),
                        bs_p,
                        p as i32,
                        unique.cast()))
                )?;
                    reset_mcxt(cx);
                }
                for f in &mut st.reduce.files {
                    if !f.is_null() {
                        let mut cr = SiftF2StorReq::default()
                            .with_i32s([14, 4])
                            .p(0, core::ptr::from_mut(f));
                        st_op_res(4, &mut cr)?;
                    }
                }
                Ok(())
            })();
            sift_r3_mcxt_switch(old);
            sift_mem_delete_release(cx);
            loop_res?;
            Ok(true)
        })();
        let (v, st) = res_to_status(res, err);
        if let Some(ran) = v {
            *ran_out = ran;
        }
        st
    }
}
pub fn sift_f2d_tier_refs_try(
    rel: *mut HostRel,
    n_out: &mut c_int,
    refs_out: &mut *const u8,
) -> Result<(), SiftError> {
    let mut r = SiftF2StorReq::default().with_i32s([0]).p(0, rel);
    crate::storage::root::stor::st_op_res(5, &mut r)?;
    *n_out = r.i32s[1];
    *refs_out = r.p[1].cast();
    Ok(())
}
pub unsafe fn sift_f2d_tier_check_one_try(
    rel: *mut HostRel,
    _part_gen: u64,
    tier_ref: *const u8,
    st_out: &mut c_int,
    msg_buf: *mut c_char,
    msg_cap: usize,
) -> Result<(), SiftError> {
    let mut r = SiftF2StorReq::default()
        .with_i32s([1])
        .ptrs((rel, tier_ref.cast_mut(), msg_buf))
        .with_u64s([msg_cap as u64]);
    crate::storage::root::stor::st_op_res(5, &mut r)?;
    *st_out = r.i32s[1];
    Ok(())
}
pub unsafe fn sift_f2d_tier_raise_try(
    st_code: c_int,
    msg: *const c_char,
    what: *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default()
        .with_i32s([2, st_code])
        .ptrs((msg.cast_mut(), what.cast_mut()));
    unsafe { st_op(5, &mut r, err) }
}
pub unsafe fn sift_f2d_tier_host_open_try(
    rel: *mut HostRel,
    part_gen: u64,
    image_out: *mut *mut c_char,
    image_len_out: *mut u32,
    remote_out: *mut *mut c_void,
) -> Result<(), SiftError> {
    let mut r = crate::f2::storage::root::stor::st_req(3, 0, rel.cast(), ptr::null_mut());
    r.u64s[0] = part_gen;
    crate::storage::root::stor::st_op_res(5, &mut r)?;
    unsafe { (*image_out, *image_len_out, *remote_out) = (r.p[1].cast(), r.u32s[0], r.p[2]) };
    Ok(())
}
pub unsafe fn sift_f2d_tier_host_prime_try(
    rel: *mut HostRel,
    parts: *const *const c_void,
    n: c_int,
) -> Result<(), SiftError> {
    (|| -> Result<(), SiftError> {
        let nu = n as usize;
        if nu > SIFT_TIER_FETCH_BATCH {
            return Err(crate::f2::storage::common::invalid_err(format!(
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
            crate::f2::storage::tier::policy::sift_tier_ref_find_batch(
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
                        crate::f2::storage::root::stor::stor_rel_info(rel, ptr::null_mut()).p[1]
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
                let mut pr = SiftF2StorReq::default()
                    .with_i32s([5, count as i32])
                    .with_u32s([pid])
                    .ptrs((rel, batch.as_ptr().cast_mut()));
                st_op_res(5, &mut pr)?;
            }
        }
        Ok(())
    })()
}
pub unsafe fn sift_f2d_tier_host_pf_open_try(
    rel: *mut HostRel,
    remote: *mut c_void,
    pf_out: *mut *mut c_void,
) -> Result<(), SiftError> {
    let mut r = SiftF2StorReq::default()
        .with_i32s([4, 0])
        .ptrs((rel, remote));
    crate::storage::root::stor::st_op_res(5, &mut r)?;
    unsafe { *pf_out = r.p[2] };
    Ok(())
}
pub unsafe fn sift_f2d_tier_host_read_try(
    rel: *mut HostRel,
    remote: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default()
        .with_i32s([4, 1])
        .ptrs((rel, remote, dst))
        .with_u64s([off, len]);
    unsafe { st_op(5, &mut r, err) }
}
pub unsafe fn sift_f2d_tier_host_read_ranges_try(
    rel: *mut HostRel,
    remote: *mut c_void,
    ranges: *const c_void,
    n: c_int,
    dst_base: *mut c_char,
) -> Result<(), SiftError> {
    let mut r = SiftF2StorReq::default().with_i32s([4, 2, n]).ptrs((
        rel,
        remote,
        ranges.cast_mut(),
        dst_base,
    ));
    crate::storage::root::stor::st_op_res(5, &mut r)
}
pub fn sift_f2d_part_lock_acquire(
    rel: *mut HostRel,
    part_id: u64,
    kind: c_int,
    conditional: bool,
) -> bool {
    let mut r = SiftF2StorReq::default()
        .with_i32s([6, 2, kind, i32::from(conditional)])
        .p(0, rel)
        .with_u64s([part_id]);
    st_fast(2, &mut r);
    r.i32s[2] != 0
}
pub unsafe fn sift_f2d_tier_release_one_try(
    rel: *mut HostRel,
    part_id: u32,
    desc: *const c_void,
    dropped: bool,
    checked: &mut bool,
    ext_vec: *mut *mut CExtent,
    ext_n: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let d = &*desc.cast::<CSiftPartDesc>();
            if !(*checked) && dropped && (d.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0 {
                require_owners_inner(rel)?;
                *checked = true;
            }
            if (u32::from(d.ext_flags) & u32::from(SIFT_PART_EXT_REMOTE)) == 0
                && (d.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) == 0
            {
                let part = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    sift_r3_part_open_desc(rel, desc.cast(), part_id, output, eb)
                })?;
                let mut nb: c_int = 0;
                let mut blocks = ptr::null_mut();
                (sift_r3_part_blocks(part, &mut nb, &mut blocks))?;
                sift_ext_append(ext_vec.cast(), ext_n, blocks.cast(), nb);
            }
            if dropped {
                sift_r3_dv_extents_push(rel, desc.cast(), ext_vec, ext_n)?;
            }
            Ok(())
        })()
    }
}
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
fn anchors_lru() -> *mut SiftCacheLru {
    crate::f2::storage::root::stor::stor_sift_globals().p[5].cast()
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
    unsafe {
        let key = AnchorKey {
            part_id,
            gen_num,
            loc: *loc,
            blk,
        };
        let lru = anchors_lru();
        let m = (sift_cache_lru_find(lru, (&raw const key).cast())).cast::<AnchorMemo>();
        if m.is_null() {
            return false;
        }
        *out = (*m).anchor;
        sift_cache_lru_touch(lru, m.cast());
        true
    }
}
pub unsafe fn sift_f2d_anchor_lru_put(
    loc: *const CRelFileLocator,
    part_id: u64,
    gen_num: u64,
    blk: u32,
    val: &CColDeltaAnchor,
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
    let lru = anchors_lru();
    let m = unsafe { sift_cache_lru_enter(lru, (&raw const key).cast()) }.cast::<AnchorMemo>();
    unsafe { (*m).anchor = *val };
    if !unsafe { sift_cache_commit() } {
        crate::f2::manifest::mf::rt_parts::sift_manifest_anchor_forget();
    }
}

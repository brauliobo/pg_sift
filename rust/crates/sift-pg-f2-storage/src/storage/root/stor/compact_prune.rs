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
    UniqueIndex, WriteDeletes, mf_find_entry_inner, part_change_lock_res, part_change_unlock,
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
    PartitionTier, StorageMetadata, StoreLayout, stor_mcxt_create, stor_mcxt_delete,
    stor_store_info,
};
use crate::f2::storage::store::store_open_impl;
use crate::f2::storage::tier::build_anchor::CColDeltaAnchor;
use crate::host::{
    SiftCacheLru, SiftCacheLruNode, sift_cache_lru_enter, sift_cache_lru_evict,
    sift_cache_lru_find, sift_cache_lru_touch, sift_f2_prune_exclude_part,
    sift_horizon_vacuum_read_end, sift_mem_delete_release, sift_rs_r3_horizon_vac_acquire,
};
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
pub unsafe fn sift_f2d_phase_compact_marks_overlap() {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 7, mode: 30);
    unsafe { r.inspect() };
}
pub unsafe fn sift_f2d_compact_drop_row_wide_try(
    rel: *mut HostRel,
    rb: *const c_void,
    row: c_int,
    ev: *mut c_void,
) -> Result<(), SiftError> {
    (|| -> Result<(), SiftError> {
        let store = crate::f2::storage::store::store_open_impl(rel)?;
        let mut r = PartitionTier {
            partition: rb.cast_mut().cast(),
            data: ev.cast(),
            ..PartitionTier::new(0, row, rel.cast())
        };
        r.target = store.cast();
        unsafe { r.partition_result() }
    })()
}
pub use sift_pg_table::leaf::CExtVec;
pub unsafe fn sift_f2d_compact_drop_cols_wide_try(
    rel: *mut HostRel,
    v: *const crate::f2::storage::abi::granule::CGranuleView,
    remap: *const c_void,
    r0: c_int,
    r1: c_int,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let store = store_open_impl(rel)?;
            let si = { stor_store_info(store.cast(), 0) };
            if si.count == 0 {
                return Ok(());
            }
            let gv = { &*v };
            let ncols = i32::from({ (*gv.hdr).nchunks }) - 1;
            let mut drop_flags = vec![true; ncols.max(1) as usize];
            let remap_ncols = { *(remap.cast::<c_int>()) };
            let remap_phys = { *(remap.byte_add(8).cast::<*const i16>()) };
            for c in 0..remap_ncols.max(0) as usize {
                let ph = { *remap_phys.add(c) } as i32;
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
            let mut r = PartitionTier {
                result_code: r0,
                count: r1,
                partition: v.cast_mut().cast(),
                data: (&raw mut ev).cast(),
                source: (drop_flags.as_ptr().cast_mut()).cast(),
                target: store.cast(),
                ..PartitionTier::new(1, ncols, rel.cast())
            };
            let st = { r.partition_result() };
            if st.is_ok() && ev.n > 0 {
                {
                    sift_ext_append(rel_ext.cast(), nrel, ev.ext.cast(), ev.n)
                };
            }
            if !ev.ext.is_null() {
                {
                    sift_host_free(ev.ext)
                };
            }
            st
        })()
    }
}
pub unsafe fn sift_f2d_spool_read_desc_try(
    source: *mut c_void,
    dst: *mut u8,
) -> Result<(), SiftError> {
    let mut r = PartitionTier {
        partition: dst.cast(),
        value: size_of::<CPartDesc>() as u64,
        ..PartitionTier::new(14, 2, source.cast())
    };
    unsafe { r.read_result() }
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
            let si = { stor_store_info(store, 0) };
            let mut icx = ptr::null_mut();
            let part = { sift_compact_open_input(rel, found, part_id as u32, &mut icx) };
            let mut gr = sift_pg_base::req!(WriteDeletes; kind: 12, relation: rel.cast(), snapshot: part.cast());
            {
                gr.delete_result()?
            };
            let dir = gr.snapshot.cast::<CGranuleDesc>();
            let ng = part_ngranules(part);
            let dst = { &mut *dst_in.cast::<CSiftCompactIn>() };
            dst.d = *found.cast();
            dst.ngranules = ng;
            dst.g_hi = ng;
            let grows = scope_alloc((ng.max(1) as usize) * size_of::<u16>(), false)?.cast::<u16>();
            for g in 0..ng as usize {
                {
                    *grows.add(g) = (*dir.add(g)).nrows
                };
            }
            dst.grows = grows;
            {
                sift_host_free(dir)
            };
            if si.detail != 0 {
                let mut rmr = PartitionTier {
                    partition: store.cast(),
                    data: part.cast(),
                    ..PartitionTier::new(2, 0, rel.cast())
                };
                {
                    rmr.partition_result()?
                };
                dst.remap = (rmr.value as *mut u8).cast();
            }
            {
                stor_mcxt_delete(icx)
            };
            let dead = { sift_compact_bits_of(rel, found, ng, grows, hc) };
            {
                ptr::copy_nonoverlapping(
                    (&raw const dead).cast::<u8>(),
                    (&raw mut dst.dead).cast::<u8>(),
                    40,
                );
            }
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *merged_out = 0 };
    let res = (|| -> Result<c_int, SiftError> {
        unsafe { host_result!(sift_rs_r3_horizon_vac_acquire(rel, false)) }?;
        struct VacG(*mut c_void);
        impl Drop for VacG {
            fn drop(&mut self) {
                unsafe { sift_horizon_vacuum_read_end(self.0.cast()) };
            }
        }
        let _vg = VacG(rel.cast());
        let meta = sift_pg_base::guard::host_out(
            sift_f2_manifest::wire::SiftColMetaPageData::default(),
            |output, eb| unsafe {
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
        let first = (0..n.saturating_sub(1)).find(|&k| can_join_e(&entries[k], &entries[k + 1]));
        let Some(first) = first else {
            return Ok(0);
        };
        let mut lr = sift_pg_base::req!(StoreLayout; kind: 6, mode: 1, store: rel.cast());
        unsafe { lr.inspect() };
        if lr.result_code == 0 {
            return Ok(0);
        }
        struct SplitLockG(*mut c_void);
        impl Drop for SplitLockG {
            fn drop(&mut self) {
                let mut ur = sift_pg_base::req!(StoreLayout; kind: 6, store: self.0.cast(), oid: SIFT_F2_SPLIT_LOCK_BLKNO);
                unsafe { ur.inspect() };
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
            let mut eb = SiftErrBuf::zero();
            if unsafe { sift_host_check_interrupts(&mut eb) } != SiftStatus::Ok {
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
                    let mut mr = PartitionTier::default();
                    mr.kind = 7;
                    mr.relation = rel.cast();
                    mr.value = pid_a;
                    mr.size = pid_b;
                    mr.partition = entries[i].key_lo.as_ptr().cast_mut().cast();
                    mr.data = entries[j].key_lo.as_ptr().cast_mut().cast();
                    unsafe { mr.partition_result()? };
                }
                Ok(join)
            })();
            if hi != lo {
                unsafe { part_change_unlock(rel, hi) };
            }
            unsafe { part_change_unlock(rel, lo) };
            if step_res? {
                let mut dr = PartitionTier::new(6, 0, rel.cast());
                unsafe { dr.partition_result()? };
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
    rel: *mut HostRel,
    store_out: &mut *const sift_pg_table::types::CSiftF2Store,
    err: *mut SiftErrBuf,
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
    if c < si.mode {
        let mut r = sift_pg_base::req!(StoreLayout; kind: 8, mode: 8, result_code: c, store: store.cast_mut().cast());
        unsafe { r.inspect() };
        r.value as i64 as i16
    } else {
        (c + 1) as i16
    }
}
pub unsafe fn sift_f2d_fold_folds_granule(fold: *mut c_void, src_gen: u64, granule: u32) -> bool {
    let mut r = StorageMetadata {
        value: src_gen,
        oid: granule,
        ..StorageMetadata::new(5, 4, fold.cast())
    };
    unsafe { r.inspect() };
    r.mode != 0
}
/* ---- Prune / Stage validate / Tier / Anchor LRU (f2_storage_pg_prune.c) ---- */
pub unsafe fn sift_f2d_col_rel_schema(index: *mut HostRel) -> *const CSiftColSchema {
    let mut r = UniqueIndex::default();
    r.kind = 4;
    r.index = index.cast();
    let mut eb = SiftErrBuf::zero();
    if unsafe { r.probe(&mut eb) } == SiftStatus::Ok {
        r.heap.cast()
    } else {
        ptr::null()
    }
}
pub unsafe fn sift_f2d_f2_rel(index: *mut HostRel) -> *const CSiftF2Rel {
    unsafe { sift_f2_rel(index) }
}
pub unsafe fn sift_f2d_mf_read_col_delta_flags_try(
    index: *mut HostRel,
    e: *const sift_f2_manifest::wire::SiftPartitionEntry,
    flags_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ent = { &*e };
        let (v, st) = { res_to_status(read_col_delta_inner(index, ent), err) };
        if let Some(a) = v {
            {
                *flags_out = a.flags
            };
        }
        st
    }
}
#[derive(Debug)]
pub struct SiftF2dPartCfiltTryArgs {
    pub index: *mut HostRel,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub schema: *const sift_abi::handles::SiftColSchema,
    pub exc: *const CVariantExcSummary,
    pub nexc: c_int,
    pub preds: *const CColPred,
    pub npreds: c_int,
    pub cf_ok: *const bool,
    pub part_cf: *mut c_void,
    pub ok_out: *mut bool,
    pub err: *mut SiftErrBuf,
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
    }: SiftF2dPartCfiltTryArgs,
) -> SiftStatus {
    unsafe {
        let res = {
            crate::f2::storage::build::scan::part_cfilt_impl(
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
            )
        };
        let (v, st) = { res_to_status(res, err) };
        if let Some(ok) = v {
            {
                *ok_out = ok
            };
        }
        st
    }
}
#[derive(Debug)]
pub struct SiftF2dPruneExcludePartTryArgs {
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
    pub out_excl: *mut bool,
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
    }: SiftF2dPruneExcludePartTryArgs,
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
    let mut r = StorageMetadata {
        name: a.cast_mut().cast(),
        descriptor: b.cast_mut().cast(),
        oid: u32::from(nrows),
        ..StorageMetadata::new(7, 0, dst.cast())
    };
    unsafe { r.inspect() };
    r.oid
}
pub unsafe fn sift_f2d_stage_check_unique_try(
    st_p: *mut crate::f2::storage::build::core::stage_abi::CF2Stage,
    bs_p: *mut sift_abi::HostF2Build,
    next: *mut AtomicU32,
    ran_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            *ran_out = false
        };
        let res = (|| -> Result<bool, SiftError> {
            let st = { &mut *st_p };
            if st.key_spec.ncols == 0 {
                return Ok(false);
            }
            let bs = CBuildPtr(bs_p.cast());
            let cx = { stor_mcxt_create(st.cx, c"sift f2 unique validation".as_ptr(), 0)? };
            let old = { sift_r3_mcxt_current() };
            {
                sift_r3_mcxt_switch(cx)
            };
            let mut part: u32 = 0;
            let loop_res = (|| -> Result<(), SiftError> {
                loop {
                    let p = if !next.is_null() {
                        { &*next }.fetch_add(1, Ordering::Relaxed)
                    } else {
                        let cur = part;
                        part += 1;
                        cur
                    };
                    if p >= st.nparts as u32 {
                        break;
                    }
                    let unique = {
                        sift_f2_unique_order_begin(
                            bs.heap().cast(),
                            bs.index().cast(),
                            bs.f().cast(),
                        )
                    };
                    {
                        host_result!(crate::f2::storage::build::core::stage_merge::sift_r3_f2_stage_merge_partition(st_p.cast(),
                        bs_p,
                        p as c_int,
                        unique.cast()))
                    }?;
                    {
                        reset_mcxt(cx)
                    };
                }
                for f in &mut st.reduce.files {
                    if !f.is_null() {
                        let mut cr = PartitionTier::new(14, 4, core::ptr::from_mut(f).cast());
                        {
                            cr.read_result()?
                        };
                    }
                }
                Ok(())
            })();
            {
                sift_r3_mcxt_switch(old);
                sift_mem_delete_release(cx);
            }
            loop_res?;
            Ok(true)
        })();
        let (v, st) = { res_to_status(res, err) };
        if let Some(ran) = v {
            {
                *ran_out = ran
            };
        }
        st
    }
}
pub unsafe fn sift_f2d_tier_refs_try(
    rel: *mut HostRel,
    n_out: &mut c_int,
    refs_out: &mut *const u8,
) -> Result<(), SiftError> {
    let mut r = PartitionTier::new(0, 0, rel.cast());
    unsafe { r.tier_result() }?;
    *n_out = r.mode;
    *refs_out = r.partition.cast();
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
    let mut r = PartitionTier {
        partition: tier_ref.cast_mut().cast(),
        data: msg_buf.cast(),
        value: msg_cap as u64,
        ..PartitionTier::new(1, 0, rel.cast())
    };
    unsafe { r.tier_result() }?;
    *st_out = r.mode;
    Ok(())
}
pub unsafe fn sift_f2d_tier_raise_try(
    st_code: c_int,
    msg: *const c_char,
    what: *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = PartitionTier {
        partition: what.cast_mut().cast(),
        ..PartitionTier::new(2, st_code, msg.cast_mut().cast())
    };
    unsafe { r.tier(err) }
}
pub unsafe fn sift_f2d_tier_host_open_try(
    rel: *mut HostRel,
    part_gen: u64,
    image_out: *mut *mut c_char,
    image_len_out: *mut u32,
    remote_out: *mut *mut c_void,
) -> Result<(), SiftError> {
    let mut r = PartitionTier::new(3, 0, rel.cast());
    r.value = part_gen;
    unsafe { r.tier_result() }?;
    unsafe {
        (*image_out, *image_len_out, *remote_out.cast()) = (r.partition.cast(), r.oid, r.data);
    }
    Ok(())
}
pub unsafe fn sift_f2d_tier_host_prime_try(
    rel: *mut HostRel,
    parts: *const *const c_void,
    n: c_int,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let nu = n as usize;
            if nu > SIFT_TIER_FETCH_BATCH {
                return Err(crate::f2::storage::common::invalid_err(format!(
                    "sift: {n} parts to prime, at most {SIFT_TIER_FETCH_BATCH}"
                )));
            }
            let mut gens = [0u64; SIFT_TIER_FETCH_BATCH];
            for i in 0..nu {
                gens[i] = (*(*parts.add(i)).cast::<CPartDesc>()).part_gen;
            }
            let mut refs =
                [sift_f2_manifest::wire::SiftTierPartRef::default(); SIFT_TIER_FETCH_BATCH];
            let mut found = [false; SIFT_TIER_FETCH_BATCH];
            {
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
                    let rname = {
                        CStr::from_ptr(
                            crate::f2::storage::root::stor::stor_rel_info(rel, ptr::null_mut())
                                .name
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
                    let mut pr = PartitionTier {
                        oid: pid,
                        partition: (batch.as_ptr().cast_mut()).cast(),
                        ..PartitionTier::new(5, count as i32, rel.cast())
                    };
                    {
                        pr.tier_result()?
                    };
                }
            }
            Ok(())
        })()
    }
}
pub unsafe fn sift_f2d_tier_host_pf_open_try(
    rel: *mut HostRel,
    remote: *mut c_void,
    pf_out: *mut *mut c_void,
) -> Result<(), SiftError> {
    let mut r = PartitionTier {
        partition: remote.cast(),
        ..PartitionTier::new(4, 0, rel.cast())
    };
    unsafe { r.tier_result() }?;
    unsafe { *pf_out = r.data.cast() };
    Ok(())
}
pub unsafe fn sift_f2d_tier_host_read_try(
    rel: *mut HostRel,
    remote: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = PartitionTier {
        partition: remote.cast(),
        data: dst.cast(),
        value: off,
        size: len,
        ..PartitionTier::new(4, 1, rel.cast())
    };
    unsafe { r.tier(err) }
}
pub unsafe fn sift_f2d_tier_host_read_ranges_try(
    rel: *mut HostRel,
    remote: *mut c_void,
    ranges: *const c_void,
    n: c_int,
    dst_base: *mut c_char,
) -> Result<(), SiftError> {
    let mut r = PartitionTier {
        result_code: n,
        partition: remote.cast(),
        data: ranges.cast_mut().cast(),
        source: dst_base.cast(),
        ..PartitionTier::new(4, 2, rel.cast())
    };
    unsafe { r.tier_result() }
}
pub fn sift_f2d_part_lock_acquire(
    rel: *mut HostRel,
    part_id: u64,
    kind: c_int,
    conditional: bool,
) -> bool {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 6, mode: 2, result_code: kind, count: i32::from(conditional), store: rel.cast(), value: part_id);
    unsafe { r.inspect() };
    r.result_code != 0
}
pub unsafe fn sift_f2d_tier_release_one_try(
    rel: *mut HostRel,
    part_id: u32,
    desc: *const CSiftPartDesc,
    dropped: bool,
    checked: &mut bool,
    ext_vec: *mut *mut CExtent,
    ext_n: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let d = { &*desc };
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
                { sift_r3_part_blocks(part, &mut nb, &mut blocks) }?;
                {
                    sift_ext_append(ext_vec.cast(), ext_n, blocks.cast(), nb)
                };
            }
            if dropped {
                { sift_r3_dv_extents_push(rel, desc.cast(), ext_vec, ext_n) }?;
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
    {
        crate::f2::storage::root::stor::stor_sift_globals()
            .anchors
            .cast()
    }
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
            loc: { *loc },
            blk,
        };
        let lru = { anchors_lru() };
        let m = { sift_cache_lru_find(lru, (&raw const key).cast()) }.cast::<AnchorMemo>();
        if m.is_null() {
            return false;
        }
        {
            *out = (*m).anchor;
            sift_cache_lru_touch(lru, m.cast());
        }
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
    unsafe {
        if !{ sift_cache_room(size_of::<AnchorMemo>()) } {
            return;
        }
        let key = AnchorKey {
            part_id,
            gen_num,
            loc: { *loc },
            blk,
        };
        let lru = { anchors_lru() };
        let m = { sift_cache_lru_enter(lru, (&raw const key).cast()) }.cast::<AnchorMemo>();
        {
            (*m).anchor = *val
        };
        if !{ sift_cache_commit() } {
            crate::f2::manifest::mf::rt_parts::sift_manifest_anchor_forget();
        }
    }
}

use crate::cube::abi::Section;
use crate::cube::abi::*;
use crate::f2::cube::palloc;
use crate::host::sift_mem_end;
use core::ptr;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::storage::cube::core::{SiftScopeListMeasuresC, SiftScopeMapMeasuresC};
#[inline]
pub fn sift_f2a_sbld_evict_l1_info(br: &RustScopeBuild, shape: &mut SiftScopeShapeC, time_leaf: &mut i16) {
    {
        *shape = br.spec.shape;
        *time_leaf = br.spec.time_leaf;
    }
}

#[inline]
pub fn sift_f2a_sbld_bump_l1_flushes(b: &mut RustScopeBuild) {
    b.stats_core[8] += 1;
}
pub unsafe fn sift_f2a_sbld_append_node(br: &mut RustScopeBuild, n: &NodeRecC) -> Result<(), sift_host::SiftError> {
    unsafe {
        if br.nnodes == br.capnodes {
            let new_cap = if br.capnodes == 0 { 64 } else { br.capnodes * 2 };
            let bytes = (new_cap as usize) * core::mem::size_of::<NodeRecC>();
            let ptr_new = if br.nodes.is_null() {
                crate::f2::cube::palloc_huge(bytes, false)
            } else {
                crate::f2::cube::repalloc_huge(br.nodes.cast(), bytes)
            };
            if ptr_new.is_null() {
                return Err(crate::err_of(SiftStatus::ErrOom, "nodes palloc failed"));
            }
            br.nodes = ptr_new.cast();
            br.capnodes = new_cap;
        }
        br.nodes.add(br.nnodes as usize).write(*n);
        br.nnodes += 1;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_mcxt_mem_allocated(cx: &HostMemCtx, recurse: bool) -> usize {
    unsafe { MemoryContextMemAllocated(cx.as_ptr(), recurse) }
}

#[inline]
pub unsafe fn sift_f2a_sbld_key_rec_set_l2(rec: &mut SiftKeyRecC, sec: Section<'_>, len: u32) {
    unsafe { rec.l2section.set(sec) };
    rec.l2block_len = len;
}

pub(crate) unsafe fn close_sort_files(s: &mut SiftScopeSortC) {
    for pool in &mut (*s).pool {
        pool.spill.close_files();
    }
}
pub unsafe fn sift_f2a_sbld_end_close_files(w: *mut RustEndWork) {
    unsafe {
        let w = &mut *w;
        for pool in [&mut w.nodes, &mut w.time_cubes, &mut w.time_directory, &mut w.time_block] {
            pool.spill.close_files();
        }
        for sort in [&mut w.ordered, &mut w.time_order, &mut w.remap] {
            close_sort_files(sort);
        }
    }
}
pub unsafe fn sift_f2a_sbld_run_close_files(b: &mut RustScopeBuild) {
    unsafe {
        if b.closed {
            return;
        }
        b.spills.spill.close_files();
        sift_f2a_sbld_end_close_files(&raw mut b.end_work);
        close_sort_files(&mut *((&raw mut b.homes.parts).cast()));
        let [raw_a, raw_b] = &mut b.raw;
        for pool in [&mut b.l0pool, &mut b.entries_pool, &mut b.l1pool, raw_a, raw_b] {
            pool.spill.close_files();
        }
        sift_f2a_mpost_close_files(&mut b.mpost);
        crate::cube::ent_month::run_writer::em_drop_impl(b.em, true);
        b.em = ptr::null_mut();
    }
}
#[inline]
pub unsafe fn sift_f2a_sbld_build_close_files(b: &mut crate::cube::abi::RustScopeBuild) {
    unsafe {
        if b.closed {
            return;
        }
        sift_f2a_sbld_run_close_files(b);
        b.closed = true;
        if !b.pool_budget.is_null() && (&*b.pool_budget).live_cx == b.mcxt {
            (&mut *b.pool_budget).live_cx = ptr::null_mut();
        }
        sift_mem_end(&raw mut b.mem);
    }
}
pub unsafe fn sift_f2a_sbld_preagg_info(
    b_v: *mut RustScopeBuild,
    src_v: Option<&SiftScopeGranSourceC>,
    has_part_preagg: &mut bool,
    flags: &mut u32,
    shape: &mut SiftScopeShapeC,
    time_leaf: &mut i16,
    has_list_meas: &mut bool,
    store_l0: &mut bool,
    row_filter: &mut bool,
    key_shard_n: &mut u32,
    key_shard_id: &mut u32,
    nrings: &mut u32,
    pm: &mut *const SiftScopePairMapC,
    acc_cx: &mut *mut HostMemCtx,
    gran_cx: &mut *mut HostMemCtx,
    dset_filter_meas: &mut i32,
    em_live: &mut bool,
) {
    unsafe {
        let b = &*b_v;
        *has_part_preagg = src_v.is_some_and(SiftScopeGranSourceC::has_members);
        *flags = b.spec.flags;
        *shape = b.spec.shape;
        *time_leaf = b.spec.time_leaf;
        *has_list_meas = !b.spec.list_meas.is_null() && (&*b.spec.list_meas).n > 0;
        *store_l0 = b.spec.store_l0;
        *row_filter = b.spec.row_filter;
        *key_shard_n = b.spec.key_shard_n;
        *key_shard_id = b.spec.key_shard_id;
        *nrings = b.nrings;
        *pm = b.pm.cast_const();
        *acc_cx = b.acc_cx;
        *gran_cx = b.gran_cx;
        *dset_filter_meas = crate::host::sift_dset_filter_pick(
            b.spec.map_meas.cast::<SiftScopeMapMeasuresC>().as_ref(),
            b.spec.list_meas.cast::<SiftScopeListMeasuresC>().as_ref(),
        );
        *em_live = crate::f2::cube::ent_month_part::sift_em_live(b.em.as_ref());
    }
}
#[inline]
pub unsafe fn sift_f2a_sbld_preagg_mask_info(
    b_v: &RustScopeBuild,
    has_mask: &mut bool,
    all_lo: &mut u32,
    all_hi: &mut u32,
    off: &mut *const u32,
    gidx: &mut *const u32,
) {
    unsafe {
        let b = b_v;
        *has_mask = !b.mask.is_null();
        if !b.mask.is_null() {
            let m = &*b.mask;
            *all_lo = m.all_lo;
            *all_hi = m.all_hi;
            *off = m.off;
            *gidx = m.gidx;
        } else {
            *all_lo = 0;
            *all_hi = 0;
            *off = ptr::null();
            *gidx = ptr::null();
        }
    }
}
#[inline]
pub fn sift_f2a_spec_join_info(spec: &SiftScopeBuildSpecC, shape: &mut SiftScopeShapeC, flags: &mut u32) {
    let sp = spec;
    *shape = sp.shape;
    *flags = sp.flags;
}
unsafe extern "C" fn pcw_pools_reset_cb(arg: *mut c_void) {
    unsafe { sift_f2a_pcw_pools_abort(&mut *arg.cast()) };
}
pub unsafe fn sift_f2a_pcw_pools_create(
    cx: &HostMemCtx,
    pool_inline: u64,
    budget: *mut SiftScopePoolBudgetC,
    own_cx_out: *mut *mut HostMemCtx,
    p_out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut own_cx = ptr::null_mut();
        sift_f2a_allocset_exact_create(cx, c"scope pcontrib".as_ptr(), &mut own_cx)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(own_cx);
        let p = palloc(core::mem::size_of::<RustPcwPools>(), true).cast::<RustPcwPools>();
        drop(_mcxt);
        if p.is_null() {
            return Err(crate::err_of(SiftStatus::ErrOom, "pcw_pools palloc failed"));
        }
        crate::call_host_ptr(|err| crate::host::sift_host_mcxt_register_cb(own_cx, pcw_pools_reset_cb, p.cast(), err))?;
        let p_ref = &mut *p;
        crate::cube::pool::sift_rs_f2a_scpool_init_blk(
            &raw mut p_ref.blob_pool,
            sift_pg_base::pg::context(own_cx),
            pool_inline,
            crate::f2::cube::abi::SIFT_SCOPE_POOL_BLK,
            crate::f2::cube::abi::SIFT_SCOPE_SPILL_SLOTS,
        )?;
        crate::f2::cube::pool::sift_scpool_attach_budget(&mut p_ref.blob_pool, budget);
        crate::f2::cube::pool::sort::sift_scsort_init(
            &raw mut p_ref.entry_sort,
            sift_pg_base::pg::context(own_cx),
            budget,
            core::mem::size_of::<SiftScopePartContribEntryC>() as u32,
            Some(crate::f2::cube::part_contrib::sift_f2a_pcontrib_entry_cmp),
            false,
        );
        *own_cx_out = own_cx;
        *p_out = p.cast();
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_pcw_pools_abort(p_v: &mut RustPcwPools) {
    unsafe {
        let p = &mut *p_v;
        p.blob_pool.spill.close_files();
        p.dir_pool.spill.close_files();
        close_sort_files(&mut p.entry_sort);
    }
}
#[inline]
pub unsafe fn sift_f2a_pcw_pools_fields(
    p_v: &mut RustPcwPools,
    blob_pool: &mut *mut c_void,
    dir_pool: &mut *mut c_void,
    entry_sort: &mut *mut c_void,
    sort_budget: &mut *mut c_void,
) {
    let p = &mut *p_v;
    *blob_pool = (&raw mut p.blob_pool).cast();
    *dir_pool = (&raw mut p.dir_pool).cast();
    *entry_sort = (&raw mut p.entry_sort).cast();
    *sort_budget = p.entry_sort.budget.cast();
}

#[inline]
pub fn sift_f2a_sbld_pcontrib_set_ready(b_v: &mut RustScopeBuild, set_multi: bool, set_ready: bool, ready: bool) {
    let b = &mut *b_v;
    if set_multi {
        b.multi_part_ids = true;
    }
    if set_ready {
        b.pcw_ready = ready;
    }
}
pub unsafe fn sift_f2a_merge_job_pcontrib_info(
    job_v: &SiftScopeMergeJobC,
    nsrc: &mut u32,
    metas_out: &mut *const *const SiftScopeMetaC,
    shape: &mut SiftScopeShapeC,
    time_leaf: &mut i16,
    has_multi: &mut bool,
    pool_budget: &mut *mut SiftScopePoolBudgetC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let job = &*job_v;
        let sp = &*job.spec;
        *nsrc = job.nsrc;
        *metas_out = ptr::null();
        *shape = sp.shape;
        *time_leaf = sp.time_leaf;
        *has_multi = part_ids_has_multi(opt_slice(job.part_ids, job.nparts as usize))
            || (!sp.source.is_null() && (&*sp.source).multi_part_ids);
        *pool_budget = sp.pool_budget;
        if job.nsrc == 0 {
            return Ok(());
        }
        let arr = palloc((job.nsrc as usize) * core::mem::size_of::<*const SiftScopeMetaC>(), false)
            .cast::<*const SiftScopeMetaC>();
        if arr.is_null() {
            return Err(crate::err_of(SiftStatus::ErrOom, "palloc failed"));
        }
        let arr_s = sift_pg_base::guard::opt_slice_mut(arr, job.nsrc as usize);
        let src_s = sift_pg_base::guard::opt_slice(job.src, job.nsrc as usize);
        for i in 0..job.nsrc as usize {
            arr_s[i] = src_s[i].meta;
        }
        *metas_out = arr.cast_const();
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_refresh_job_dirty_parts_info(
    job_v: &RustRefreshJob,
    parts: *mut *const SiftScopePartMapEntryC,
    part_ids: *mut *const u64,
    nparts: &mut u32,
    dirty_part_ids: *mut *const u64,
    ndirty_part_ids: &mut u32,
) {
    unsafe {
        let j = job_v;
        *parts = j.parts.cast_const();
        *part_ids = j.part_ids.cast_const();
        *nparts = j.nparts;
        *dirty_part_ids = j.dirty_part_ids.cast_const();
        *ndirty_part_ids = j.ndirty_part_ids;
    }
}

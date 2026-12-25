#![allow(dead_code, clippy::too_many_arguments, clippy::missing_safety_doc)]

use core::ptr;

use super::*;
use crate::f2a_cube_ffi::{palloc, set_err};
use crate::r3_core_ffi::memtrack::sift_mem_end;

#[inline]
pub unsafe fn sift_f2a_sbld_evict_l1_info(
    b: *const c_void,
    shape: *mut SiftScopeShapeC,
    time_leaf: *mut i16,
) {
    unsafe {
        let br = &*b.cast::<RustScopeBuild>();
        *shape = br.spec.shape;
        *time_leaf = br.spec.time_leaf;
    }
}

#[inline]
pub unsafe fn sift_f2a_sbld_l1_info(
    b: *mut c_void,
    shape: *mut SiftScopeShapeC,
    time_leaf: *mut i16,
    l1_meas_only: *mut bool,
    l1_full_shape: *mut bool,
    no_opt_streams: *mut bool,
    acc_cx: *mut *mut HostMemCtx,
    acc_limit: *mut usize,
    l1pool: *mut *mut c_void,
) {
    unsafe {
        let br = &mut *b.cast::<RustScopeBuild>();
        *shape = br.spec.shape;
        *time_leaf = br.spec.time_leaf;
        *l1_meas_only = (br.spec.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 && !br.spec.l1_full_shape;
        *l1_full_shape = br.spec.l1_full_shape;
        *no_opt_streams = br.spec.no_opt_streams;
        *acc_cx = br.acc_cx;
        *acc_limit = br.acc_limit;
        *l1pool = (&raw mut br.l1pool).cast();
    }
}

#[inline]
pub unsafe fn sift_f2a_sbld_bump_l1_flushes(b: *mut c_void) {
    unsafe { (*b.cast::<RustScopeBuild>()).stats_core[8] += 1 };
}

pub unsafe fn sift_f2a_sbld_append_node(
    b: *mut c_void,
    n: *const NodeRecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let br = &mut *b.cast::<RustScopeBuild>();
        if br.nnodes == br.capnodes {
            let new_cap = if br.capnodes == 0 {
                64
            } else {
                br.capnodes * 2
            };
            let bytes = (new_cap as usize) * core::mem::size_of::<NodeRecC>();
            let ptr_new = if br.nodes.is_null() {
                crate::f2a_cube_ffi::palloc_huge(bytes, false)
            } else {
                crate::f2a_cube_ffi::repalloc_huge(br.nodes.cast(), bytes)
            };
            if ptr_new.is_null() {
                return set_err(err, SiftStatus::ErrOom, "nodes palloc failed");
            }
            br.nodes = ptr_new.cast();
            br.capnodes = new_cap;
        }
        *br.nodes.add(br.nnodes as usize) = *n;
        br.nnodes += 1;
        SiftStatus::Ok
    }
}

#[inline]
pub unsafe fn sift_f2a_mcxt_mem_allocated(cx: *mut HostMemCtx, recurse: bool) -> usize {
    unsafe { MemoryContextMemAllocated(cx, recurse) }
}

#[inline]
pub unsafe fn sift_f2a_sbld_time_info(
    b: *mut c_void,
    shape: *mut SiftScopeShapeC,
    budget: *mut usize,
    pool_budget: *mut *mut c_void,
    order: *mut *mut c_void,
    cubes: *mut *mut c_void,
    directory: *mut *mut c_void,
    block: *mut *mut c_void,
) {
    unsafe {
        let br = &mut *b.cast::<RustScopeBuild>();
        *shape = br.spec.shape;
        *budget = br.budget;
        *pool_budget = br.pool_budget.cast();
        *order = (&raw mut br.end_work.time_order).cast();
        *cubes = (&raw mut br.end_work.time_cubes).cast();
        *directory = (&raw mut br.end_work.time_directory).cast();
        *block = (&raw mut br.end_work.time_block).cast();
    }
}

#[inline]
pub unsafe fn sift_f2a_scpool_write_init(wr: *mut c_void, p: *mut c_void) {
    unsafe {
        let w = &mut *wr.cast::<SiftScopeWriteC>();
        *w = crate::f2a_cube_ffi::empty_write();
        w.append = sift_f2a_scpool_write_cb_fn();
        w.arg = p;
    }
}

#[inline]
pub unsafe fn sift_f2a_sbld_key_rec_set_l2(
    rec: *mut SiftKeyRecC,
    sec: *const SiftScopeSectionC,
    len: u32,
) {
    unsafe {
        (*rec).l2section = *sec;
        (*rec).l2block_len = len;
    }
}

#[inline]
pub(crate) unsafe fn close_pool_files(p: *mut SiftScopePoolC, fn_ptr: *const c_void) {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 2;
    a.p[0] = p.cast();
    a.p[1] = fn_ptr.cast_mut();
    unsafe { f2a_q(7, &mut a) };
}

#[inline]
unsafe fn close_sort_files(s: *mut SiftScopeSortC, fn_ptr: *const c_void) {
    unsafe {
        close_pool_files(&raw mut (*s).pool[0], fn_ptr);
        close_pool_files(&raw mut (*s).pool[1], fn_ptr);
    }
}

pub unsafe fn sift_f2a_sbld_end_close_files(
    w_v: *mut c_void,
    parts_v: *mut c_void,
    close_file: *const c_void,
) {
    unsafe {
        let w = if close_file.is_null() {
            &raw mut (*w_v.cast::<RustScopeBuild>()).end_work
        } else {
            w_v.cast::<RustEndWork>()
        };
        close_pool_files(&raw mut (*w).nodes, close_file);
        close_pool_files(&raw mut (*w).time_cubes, close_file);
        close_pool_files(&raw mut (*w).time_directory, close_file);
        close_pool_files(&raw mut (*w).time_block, close_file);
        close_sort_files(&raw mut (*w).ordered, close_file);
        close_sort_files(&raw mut (*w).time_order, close_file);
        close_sort_files(&raw mut (*w).remap, close_file);
        if !parts_v.is_null() {
            close_sort_files(parts_v.cast(), close_file);
        }
    }
}

pub unsafe fn sift_f2a_sbld_run_close_files(b_v: *mut c_void) {
    unsafe {
        let b = &mut *b_v.cast::<RustScopeBuild>();
        if b.closed {
            return;
        }
        close_pool_files(&raw mut b.spills, ptr::null());
        sift_f2a_sbld_end_close_files(
            (&raw mut b.end_work).cast(),
            (&raw mut b.homes.parts).cast(),
            f2a_cb_ptr(3),
        );
        sift_f2a_buffile_close_unwind_slot(&raw mut b.l0pool.spill.file);
        sift_f2a_buffile_close_unwind_slot(&raw mut b.entries_pool.spill.file);
        sift_f2a_buffile_close_unwind_slot(&raw mut b.l1pool.spill.file);
        sift_f2a_buffile_close_unwind_slot(&raw mut b.raw[0].spill.file);
        sift_f2a_buffile_close_unwind_slot(&raw mut b.raw[1].spill.file);
        sift_f2a_mpost_close_files(&raw mut b.mpost, f2a_cb_ptr(3));
        crate::f2a_cube_ffi::ent_month::run_writer::sift_em_drop_unwind(b.em);
        b.em = ptr::null_mut();
    }
}

pub unsafe fn sift_f2a_sbld_build_close_files(b_v: *mut c_void) {
    unsafe {
        let b = &mut *b_v.cast::<RustScopeBuild>();
        if b.closed {
            return;
        }
        sift_f2a_sbld_run_close_files(b_v);
        b.closed = true;
        if !b.pool_budget.is_null() && (*b.pool_budget).live_cx == b.mcxt.cast() {
            (*b.pool_budget).live_cx = ptr::null_mut();
        }
        sift_mem_end(&raw mut b.mem);
    }
}

pub unsafe fn sift_f2a_sbld_preagg_info(
    b_v: *mut c_void,
    src_v: *const c_void,
    has_part_preagg: *mut bool,
    flags: *mut u32,
    shape: *mut SiftScopeShapeC,
    time_leaf: *mut i16,
    has_list_meas: *mut bool,
    store_l0: *mut bool,
    row_filter: *mut bool,
    key_shard_n: *mut u32,
    key_shard_id: *mut u32,
    nrings: *mut u32,
    pm: *mut *const SiftScopePairMapC,
    acc_cx: *mut *mut HostMemCtx,
    gran_cx: *mut *mut HostMemCtx,
    dset_filter_meas: *mut i32,
    em_live: *mut bool,
) {
    unsafe {
        let b = &*b_v.cast::<RustScopeBuild>();
        *has_part_preagg = !src_v.is_null()
            && !(*src_v.cast::<SiftScopeGranSourceC>())
                .part_preagg
                .is_null();
        *flags = b.spec.flags;
        *shape = b.spec.shape;
        *time_leaf = b.spec.time_leaf;
        *has_list_meas = !b.spec.list_meas.is_null() && (*b.spec.list_meas).n > 0;
        *store_l0 = b.spec.store_l0;
        *row_filter = b.spec.row_filter;
        *key_shard_n = b.spec.key_shard_n;
        *key_shard_id = b.spec.key_shard_id;
        *nrings = b.nrings;
        *pm = b.pm.cast_const();
        *acc_cx = b.acc_cx;
        *gran_cx = b.gran_cx;
        *dset_filter_meas = crate::f2_storage::cube::sift_dset_filter_pick(
            b.spec.map_meas.cast(),
            b.spec.list_meas.cast(),
        );
        *em_live = crate::f2a_cube_ffi::ent_month_part::sift_em_live(b.em);
    }
}

#[inline]
pub unsafe fn sift_f2a_sbld_preagg_mask_info(
    b_v: *const c_void,
    has_mask: *mut bool,
    all_lo: *mut u32,
    all_hi: *mut u32,
    off: *mut *const u32,
    gidx: *mut *const u32,
) {
    unsafe {
        let b = &*b_v.cast::<RustScopeBuild>();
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
pub unsafe fn sift_f2a_sbld_preagg_head(
    b_v: *mut c_void,
    src_v: *const c_void,
    gidx: u32,
    head: *mut SiftScopeGranHeadC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 0;
    a.n[1] = gidx;
    a.p[0] = src_v.cast_mut();
    a.p[1] = head.cast();
    a.p[2] = unsafe { (*b_v.cast::<RustScopeBuild>()).caller.cast() };
    unsafe { f2a_op(12, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_sbld_preagg_call(
    b_v: *mut c_void,
    src_v: *const c_void,
    base_gidx: u32,
    ngranules: u32,
    ctx: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 6;
    a.n[1] = base_gidx;
    a.n[2] = ngranules;
    a.p[0] = src_v.cast_mut();
    a.p[2] = unsafe { (*b_v.cast::<RustScopeBuild>()).caller.cast() };
    a.p[3] = ctx;
    let st = unsafe { f2a_op(12, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = a.b[0] };
    }
    st
}

#[inline]
pub unsafe fn sift_f2a_spec_join_info(
    spec: *const c_void,
    shape: *mut SiftScopeShapeC,
    flags: *mut u32,
) {
    unsafe {
        let sp = &*spec.cast::<SiftScopeBuildSpecC>();
        *shape = sp.shape;
        *flags = sp.flags;
    }
}

unsafe extern "C" fn pcw_pools_reset_cb(arg: *mut c_void) {
    unsafe { sift_f2a_pcw_pools_abort(arg) };
}

pub unsafe fn sift_f2a_pcw_pools_create(
    cx: *mut HostMemCtx,
    pool_inline: u64,
    budget: *mut SiftScopePoolBudgetC,
    own_cx_out: *mut *mut HostMemCtx,
    p_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut own_cx: *mut HostMemCtx = ptr::null_mut();
        let st = sift_f2a_allocset_exact_create(cx, c"scope pcontrib".as_ptr(), &mut own_cx, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let old = sift_f2a_mcxt_switch(own_cx);
        let p = palloc(core::mem::size_of::<RustPcwPools>(), true).cast::<RustPcwPools>();
        sift_f2a_mcxt_switch(old);
        if p.is_null() {
            return set_err(err, SiftStatus::ErrOom, "pcw_pools palloc failed");
        }
        let st_cb = crate::r3_aex_ffi::sift_host_mcxt_register_cb(
            own_cx,
            pcw_pools_reset_cb,
            p.cast(),
            err,
        );
        if st_cb != SiftStatus::Ok {
            return st_cb;
        }
        let st_p = crate::f2a_cube_ffi::pool::sift_rs_f2a_scpool_init(
            &raw mut (*p).blob_pool,
            own_cx,
            pool_inline,
            err,
        );
        if st_p != SiftStatus::Ok {
            return st_p;
        }
        crate::f2a_cube_ffi::pool::sift_scpool_attach_budget(&raw mut (*p).blob_pool, budget);
        crate::f2a_cube_ffi::pool::sort::sift_scsort_init(
            &raw mut (*p).entry_sort,
            own_cx,
            budget,
            core::mem::size_of::<SiftScopePartContribEntryC>() as u32,
            Some(crate::f2a_cube_ffi::part_contrib::sift_f2a_pcontrib_entry_cmp),
            false,
        );
        *own_cx_out = own_cx;
        *p_out = p.cast();
        SiftStatus::Ok
    }
}

pub unsafe fn sift_f2a_pcw_pools_abort(p_v: *mut c_void) {
    unsafe {
        let p = &mut *p_v.cast::<RustPcwPools>();
        close_pool_files(&raw mut p.blob_pool, ptr::null());
        close_pool_files(&raw mut p.dir_pool, ptr::null());
        close_sort_files(&raw mut p.entry_sort, ptr::null());
    }
}

#[inline]
pub unsafe fn sift_f2a_pcw_pools_fields(
    p_v: *mut c_void,
    blob_pool: *mut *mut c_void,
    dir_pool: *mut *mut c_void,
    entry_sort: *mut *mut c_void,
    sort_budget: *mut *mut c_void,
) {
    unsafe {
        let p = &mut *p_v.cast::<RustPcwPools>();
        *blob_pool = (&raw mut p.blob_pool).cast();
        *dir_pool = (&raw mut p.dir_pool).cast();
        *entry_sort = (&raw mut p.entry_sort).cast();
        *sort_budget = p.entry_sort.budget.cast();
    }
}

pub unsafe fn sift_f2a_sbld_pcontrib_info(
    b_v: *mut c_void,
    track: *mut bool,
    has_part_ids: *mut bool,
    l1_full_shape: *mut bool,
    cur_part_id: *mut u64,
    cur_part_gen: *mut u64,
    shape: *mut SiftScopeShapeC,
    time_leaf: *mut i16,
    flags: *mut u32,
    run_cx: *mut *mut HostMemCtx,
    acc_cx: *mut *mut HostMemCtx,
    l1pool_limit: *mut u64,
    pool_budget: *mut *mut SiftScopePoolBudgetC,
    pcw: *mut *mut SiftPartContribWriterC,
    pcw_sec: *mut *mut SiftScopeSectionC,
    pcw_hdr: *mut *mut SiftScopePartContribHdrC,
    pcw_ready: *mut bool,
    nruns: *mut u32,
    nactive: *mut u32,
    keys: *mut *mut *mut KeyAccC,
) {
    unsafe {
        let b = &mut *b_v.cast::<RustScopeBuild>();
        *track = b.multi_part_ids
            && (b.spec.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0
            && shape_needs_pcontrib(b.spec.shape);
        *has_part_ids = b.has_part_ids;
        *l1_full_shape = b.spec.l1_full_shape;
        *cur_part_id = b.cur_part_id;
        *cur_part_gen = b.cur_part_gen;
        *shape = b.spec.shape;
        *time_leaf = b.spec.time_leaf;
        *flags = b.spec.flags;
        *run_cx = b.run_cx;
        *acc_cx = b.acc_cx;
        *l1pool_limit = b.l1pool.limit;
        *pool_budget = b.pool_budget;
        *pcw = &raw mut b.pcw;
        *pcw_sec = &raw mut b.pcw_sec;
        *pcw_hdr = &raw mut b.pcw_hdr;
        *pcw_ready = b.pcw_ready;
        *nruns = b.nruns;
        *nactive = b.nactive;
        *keys = b.keys;
    }
}

#[inline]
pub unsafe fn sift_f2a_sbld_pcontrib_set_ready(
    b_v: *mut c_void,
    set_multi: bool,
    set_ready: bool,
    ready: bool,
) {
    unsafe {
        let b = &mut *b_v.cast::<RustScopeBuild>();
        if set_multi {
            b.multi_part_ids = true;
        }
        if set_ready {
            b.pcw_ready = ready;
        }
    }
}

pub unsafe fn sift_f2a_merge_job_pcontrib_info(
    job_v: *const c_void,
    nsrc: *mut u32,
    metas_out: *mut *const *const SiftScopeMetaC,
    shape: *mut SiftScopeShapeC,
    time_leaf: *mut i16,
    has_multi: *mut bool,
    pool_budget: *mut *mut SiftScopePoolBudgetC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let job = &*job_v.cast::<SiftScopeMergeJobC>();
        let sp = &*job.spec.cast::<SiftScopeBuildSpecC>();
        *nsrc = job.nsrc;
        *metas_out = ptr::null();
        *shape = sp.shape;
        *time_leaf = sp.time_leaf;
        *has_multi = (!job.part_ids.is_null() && part_ids_has_multi(job.part_ids, job.nparts))
            || (!sp.source.is_null() && (*sp.source).multi_part_ids);
        *pool_budget = sp.pool_budget;
        if job.nsrc == 0 {
            return SiftStatus::Ok;
        }
        let arr = palloc(
            (job.nsrc as usize) * core::mem::size_of::<*const SiftScopeMetaC>(),
            false,
        )
        .cast::<*const SiftScopeMetaC>();
        if arr.is_null() {
            return set_err(err, SiftStatus::ErrOom, "palloc failed");
        }
        for i in 0..job.nsrc as usize {
            *arr.add(i) = (*job.src.add(i)).meta;
        }
        *metas_out = arr.cast_const();
        SiftStatus::Ok
    }
}

#[inline]
pub unsafe fn sift_f2a_refresh_job_dirty_parts_info(
    job_v: *const c_void,
    parts: *mut *const SiftScopePartMapEntryC,
    part_ids: *mut *const u64,
    nparts: *mut u32,
    dirty_part_ids: *mut *const u64,
    ndirty_part_ids: *mut u32,
) {
    unsafe {
        let j = &*job_v.cast::<RustRefreshJob>();
        *parts = j.parts.cast_const();
        *part_ids = j.part_ids.cast_const();
        *nparts = j.nparts;
        *dirty_part_ids = j.dirty_part_ids.cast_const();
        *ndirty_part_ids = j.ndirty_part_ids;
    }
}

#[inline]
pub(crate) unsafe fn f2a_cb_ptr(idx: u32) -> *const c_void {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = idx;
    unsafe { f2a_q(11, &mut a) };
    a.p[0].cast_const()
}

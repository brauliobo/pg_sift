use crate::cube::abi::*;
use crate::f2::cube::abi::pg::{cube, cube_reads};
use crate::f2::cube::{palloc, set_err};
use crate::host::sift_mem_end;
use core::ptr;
use sift_pg_base::guard::opt_slice;
#[inline]
pub fn sift_f2a_sbld_evict_l1_info(
    br: &RustScopeBuild,
    shape: &mut SiftScopeShapeC,
    time_leaf: &mut i16,
) {
    {
        *shape = br.spec.shape;
        *time_leaf = br.spec.time_leaf;
    }
}
#[derive(Debug)]
pub struct SiftF2aSbldL1InfoArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub b: *mut RustScopeBuild,
    pub shape: *mut SiftScopeShapeC,
    pub time_leaf: &'a0 mut i16,
    pub l1_meas_only: &'a1 mut bool,
    pub l1_full_shape: &'a2 mut bool,
    pub no_opt_streams: &'a3 mut bool,
    pub acc_cx: &'a4 mut *mut HostMemCtx,
    pub acc_limit: &'a5 mut usize,
    pub l1pool: &'a6 mut *mut crate::cube::abi::SiftScopePoolC,
}
#[inline]
pub unsafe fn sift_f2a_sbld_l1_info(
    SiftF2aSbldL1InfoArgs {
        b,
        shape,
        time_leaf,
        l1_meas_only,
        l1_full_shape,
        no_opt_streams,
        acc_cx,
        acc_limit,
        l1pool,
    }: SiftF2aSbldL1InfoArgs<'_, '_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        let br = &mut *b;
        *shape = br.spec.shape;
        *time_leaf = br.spec.time_leaf;
        *l1_meas_only = (br.spec.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 && !br.spec.l1_full_shape;
        *l1_full_shape = br.spec.l1_full_shape;
        *no_opt_streams = br.spec.no_opt_streams;
        *acc_cx = br.acc_cx;
        *acc_limit = br.acc_limit;
        *l1pool = (&raw mut br.l1pool);
    }
}
#[inline]
pub fn sift_f2a_sbld_bump_l1_flushes(b: &mut RustScopeBuild) {
    b.stats_core[8] += 1;
}
pub unsafe fn sift_f2a_sbld_append_node(
    br: &mut RustScopeBuild,
    n: &NodeRecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if br.nnodes == br.capnodes {
            let new_cap = if br.capnodes == 0 {
                64
            } else {
                br.capnodes * 2
            };
            let bytes = (new_cap as usize) * core::mem::size_of::<NodeRecC>();
            let ptr_new = if br.nodes.is_null() {
                crate::f2::cube::palloc_huge(bytes, false)
            } else {
                crate::f2::cube::repalloc_huge(br.nodes.cast(), bytes)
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
#[derive(Debug)]
pub struct SiftF2aSbldTimeInfoArgs<'a5, 'a6> {
    pub directory: &'a5 mut *mut crate::cube::abi::SiftScopePoolC,
    pub block: &'a6 mut *mut crate::cube::abi::SiftScopePoolC,
}
#[inline]
pub unsafe fn sift_f2a_sbld_time_info(
    b: *mut RustScopeBuild,
    shape: &mut SiftScopeShapeC,
    budget: &mut usize,
    pool_budget: &mut *mut c_void,
    order: &mut *mut c_void,
    cubes: &mut *mut crate::cube::abi::SiftScopePoolC,
    SiftF2aSbldTimeInfoArgs { directory, block }: SiftF2aSbldTimeInfoArgs<'_, '_>,
) {
    unsafe {
        let br = &mut *b;
        *shape = br.spec.shape;
        *budget = br.budget;
        *pool_budget = br.pool_budget.cast();
        *order = (&raw mut br.end_work.time_order).cast();
        *cubes = (&raw mut br.end_work.time_cubes);
        *directory = (&raw mut br.end_work.time_directory);
        *block = (&raw mut br.end_work.time_block);
    }
}
#[inline]
pub unsafe fn sift_f2a_scpool_write_init(
    wr: *mut SiftScopeWriteC,
    p: *mut crate::cube::abi::SiftScopePoolC,
) {
    unsafe {
        let w = &mut *wr;
        *w = crate::f2::cube::empty_write();
        w.append = sift_f2a_scpool_write_cb_fn();
        w.arg = p.cast();
    }
}
#[inline]
pub fn sift_f2a_sbld_key_rec_set_l2(rec: &mut SiftKeyRecC, sec: &SiftScopeSectionC, len: u32) {
    rec.l2section = *sec;
    rec.l2block_len = len;
}
#[inline]
pub(crate) unsafe fn close_pool_files(p: *mut SiftScopePoolC, fn_ptr: *const c_void) {
    unsafe { cube_reads::sift_pg_cube_read_fn(p.cast(), fn_ptr.cast_mut()) };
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
pub unsafe fn sift_f2a_sbld_run_close_files(b_v: *mut RustScopeBuild) {
    unsafe {
        let b = &mut *b_v;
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
        crate::f2::cube::ent_month::run_writer::sift_em_drop_unwind(b.em);
        b.em = ptr::null_mut();
    }
}
pub unsafe fn sift_f2a_sbld_build_close_files(b_v: *mut crate::cube::abi::RustScopeBuild) {
    unsafe {
        let b = &mut *b_v;
        if b.closed {
            return;
        }
        sift_f2a_sbld_run_close_files(b_v);
        b.closed = true;
        if !b.pool_budget.is_null() && (*b.pool_budget).live_cx == b.mcxt {
            (*b.pool_budget).live_cx = ptr::null_mut();
        }
        sift_mem_end(&raw mut b.mem);
    }
}
#[derive(Debug)]
pub struct SiftF2aSbldPreaggInfoArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    'a6,
    'a7,
    'a8,
    'a9,
    'a10,
    'a11,
    'a12,
    'a13,
    'a14,
> {
    pub b_v: *mut RustScopeBuild,
    pub src_v: *const SiftScopeGranSourceC,
    pub has_part_preagg: &'a0 mut bool,
    pub flags: &'a1 mut u32,
    pub shape: &'a2 mut SiftScopeShapeC,
    pub time_leaf: &'a3 mut i16,
    pub has_list_meas: &'a4 mut bool,
    pub store_l0: &'a5 mut bool,
    pub row_filter: &'a6 mut bool,
    pub key_shard_n: &'a7 mut u32,
    pub key_shard_id: &'a8 mut u32,
    pub nrings: &'a9 mut u32,
    pub pm: &'a10 mut *const SiftScopePairMapC,
    pub acc_cx: &'a11 mut *mut HostMemCtx,
    pub gran_cx: &'a12 mut *mut HostMemCtx,
    pub dset_filter_meas: &'a13 mut i32,
    pub em_live: &'a14 mut bool,
}
pub unsafe fn sift_f2a_sbld_preagg_info(
    SiftF2aSbldPreaggInfoArgs {
        b_v,
        src_v,
        has_part_preagg,
        flags,
        shape,
        time_leaf,
        has_list_meas,
        store_l0,
        row_filter,
        key_shard_n,
        key_shard_id,
        nrings,
        pm,
        acc_cx,
        gran_cx,
        dset_filter_meas,
        em_live,
    }: SiftF2aSbldPreaggInfoArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        let b = &*b_v;
        *has_part_preagg = !src_v.is_null() && !(*src_v).part_preagg.is_null();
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
        *dset_filter_meas =
            crate::host::sift_dset_filter_pick(b.spec.map_meas.cast(), b.spec.list_meas.cast());
        *em_live = crate::f2::cube::ent_month_part::sift_em_live(b.em);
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
pub unsafe fn sift_f2a_sbld_preagg_head(
    b_v: *mut RustScopeBuild,
    src_v: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    head: *mut SiftScopeGranHeadC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        cube::sift_pg_cube_memory_context_switch_to(
            src_v.cast_mut().cast(),
            head.cast(),
            (*b_v).caller.cast(),
            gidx,
            err,
        )
    }
}
#[inline]
pub unsafe fn sift_f2a_sbld_preagg_call(
    b_v: *mut RustScopeBuild,
    src_v: *const crate::cube::abi::SiftScopeGranSourceC,
    base_gidx: u32,
    ngranules: u32,
    ctx: *mut c_void,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_flag0: bool = Default::default();
    let st = unsafe {
        cube::sift_pg_cube_memory_context_switch_to_12_6(
            src_v.cast_mut().cast(),
            (*b_v).caller.cast(),
            ctx,
            base_gidx,
            ngranules,
            &raw mut a_flag0,
            err,
        )
    };
    if st == SiftStatus::Ok {
        *ok_out = a_flag0;
    }
    st
}
#[inline]
pub fn sift_f2a_spec_join_info(
    spec: &SiftScopeBuildSpecC,
    shape: &mut SiftScopeShapeC,
    flags: &mut u32,
) {
    let sp = spec;
    *shape = sp.shape;
    *flags = sp.flags;
}
unsafe extern "C" fn pcw_pools_reset_cb(arg: *mut c_void) {
    unsafe { sift_f2a_pcw_pools_abort(arg.cast()) };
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
        let mut own_cx = ptr::null_mut();
        crate::try_status!(sift_f2a_allocset_exact_create(
            cx,
            c"scope pcontrib".as_ptr(),
            &mut own_cx,
            err
        ));
        let old = sift_f2a_mcxt_switch(own_cx);
        let p = palloc(core::mem::size_of::<RustPcwPools>(), true).cast::<RustPcwPools>();
        sift_f2a_mcxt_switch(old);
        if p.is_null() {
            return set_err(err, SiftStatus::ErrOom, "pcw_pools palloc failed");
        }
        crate::try_status!(crate::host::sift_host_mcxt_register_cb(
            own_cx,
            pcw_pools_reset_cb,
            p.cast(),
            err
        ));
        crate::try_status!(crate::f2::cube::pool::sift_rs_f2a_scpool_init(
            &raw mut (*p).blob_pool,
            own_cx,
            pool_inline,
            err,
        ));
        crate::f2::cube::pool::sift_scpool_attach_budget(&raw mut (*p).blob_pool, budget);
        crate::f2::cube::pool::sort::sift_scsort_init(
            &raw mut (*p).entry_sort,
            own_cx,
            budget,
            core::mem::size_of::<SiftScopePartContribEntryC>() as u32,
            Some(crate::f2::cube::part_contrib::sift_f2a_pcontrib_entry_cmp),
            false,
        );
        *own_cx_out = own_cx;
        *p_out = p.cast();
        SiftStatus::Ok
    }
}
pub unsafe fn sift_f2a_pcw_pools_abort(p_v: *mut RustPcwPools) {
    unsafe {
        let p = &mut *p_v;
        close_pool_files(&raw mut p.blob_pool, ptr::null());
        close_pool_files(&raw mut p.dir_pool, ptr::null());
        close_sort_files(&raw mut p.entry_sort, ptr::null());
    }
}
#[inline]
pub unsafe fn sift_f2a_pcw_pools_fields(
    p_v: *mut RustPcwPools,
    blob_pool: &mut *mut c_void,
    dir_pool: &mut *mut c_void,
    entry_sort: &mut *mut c_void,
    sort_budget: &mut *mut c_void,
) {
    unsafe {
        let p = &mut *p_v;
        *blob_pool = (&raw mut p.blob_pool).cast();
        *dir_pool = (&raw mut p.dir_pool).cast();
        *entry_sort = (&raw mut p.entry_sort).cast();
        *sort_budget = p.entry_sort.budget.cast();
    }
}
#[derive(Debug)]
pub struct SiftF2aSbldPcontribInfoArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    'a6,
    'a7,
    'a8,
    'a9,
    'a10,
    'a11,
    'a12,
    'a13,
    'a14,
    'a15,
    'a16,
    'a17,
    'a18,
> {
    pub b_v: *mut RustScopeBuild,
    pub track: &'a0 mut bool,
    pub has_part_ids: &'a1 mut bool,
    pub l1_full_shape: &'a2 mut bool,
    pub cur_part_id: &'a3 mut u64,
    pub cur_part_gen: &'a4 mut u64,
    pub shape: &'a5 mut SiftScopeShapeC,
    pub time_leaf: &'a6 mut i16,
    pub flags: &'a7 mut u32,
    pub run_cx: &'a8 mut *mut HostMemCtx,
    pub acc_cx: &'a9 mut *mut HostMemCtx,
    pub l1pool_limit: &'a10 mut u64,
    pub pool_budget: &'a11 mut *mut SiftScopePoolBudgetC,
    pub pcw: &'a12 mut *mut SiftPartContribWriterC,
    pub pcw_sec: &'a13 mut *mut SiftScopeSectionC,
    pub pcw_hdr: &'a14 mut *mut SiftScopePartContribHdrC,
    pub pcw_ready: &'a15 mut bool,
    pub nruns: &'a16 mut u32,
    pub nactive: &'a17 mut u32,
    pub keys: &'a18 mut *mut *mut KeyAccC,
}
pub unsafe fn sift_f2a_sbld_pcontrib_info(
    SiftF2aSbldPcontribInfoArgs {
        b_v,
        track,
        has_part_ids,
        l1_full_shape,
        cur_part_id,
        cur_part_gen,
        shape,
        time_leaf,
        flags,
        run_cx,
        acc_cx,
        l1pool_limit,
        pool_budget,
        pcw,
        pcw_sec,
        pcw_hdr,
        pcw_ready,
        nruns,
        nactive,
        keys,
    }: SiftF2aSbldPcontribInfoArgs<
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
        '_,
    >,
) {
    unsafe {
        let b = &mut *b_v;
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
pub fn sift_f2a_sbld_pcontrib_set_ready(
    b_v: &mut RustScopeBuild,
    set_multi: bool,
    set_ready: bool,
    ready: bool,
) {
    let b = &mut *b_v;
    if set_multi {
        b.multi_part_ids = true;
    }
    if set_ready {
        b.pcw_ready = ready;
    }
}
#[derive(Debug)]
pub struct SiftF2aMergeJobPcontribInfoArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub job_v: *const SiftScopeMergeJobC,
    pub nsrc: &'a0 mut u32,
    pub metas_out: &'a1 mut *const *const SiftScopeMetaC,
    pub shape: *mut SiftScopeShapeC,
    pub time_leaf: &'a2 mut i16,
    pub has_multi: &'a3 mut bool,
    pub pool_budget: &'a4 mut *mut SiftScopePoolBudgetC,
    pub err: &'a5 mut SiftErrBuf,
}
pub unsafe fn sift_f2a_merge_job_pcontrib_info(
    SiftF2aMergeJobPcontribInfoArgs {
        job_v,
        nsrc,
        metas_out,
        shape,
        time_leaf,
        has_multi,
        pool_budget,
        err,
    }: SiftF2aMergeJobPcontribInfoArgs<'_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let job = &*job_v;
        let sp = &*job.spec;
        *nsrc = job.nsrc;
        *metas_out = ptr::null();
        *shape = sp.shape;
        *time_leaf = sp.time_leaf;
        *has_multi = part_ids_has_multi(opt_slice(job.part_ids, job.nparts as usize))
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
    job_v: &RustRefreshJob,
    parts: *mut *const SiftScopePartMapEntryC,
    part_ids: *mut *const u64,
    nparts: *mut u32,
    dirty_part_ids: *mut *const u64,
    ndirty_part_ids: *mut u32,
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
#[inline]
pub(crate) fn f2a_cb_ptr(idx: u32) -> *const c_void {
    let mut a_ptr0 = core::ptr::null_mut();
    unsafe { cube_reads::sift_pg_cube_read_lengthof(&raw mut a_ptr0, idx) };
    a_ptr0.cast_const()
}

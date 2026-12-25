//! Pure-Rust parallel index-build scope summary orchestration
//! (replaces 100% of `src/col/f2/scope/build_par.c`).

#![allow(private_interfaces)]

#[path = "build_par_rt_b.rs"]
mod b;
#[allow(unused_imports)]
pub use self::b::*;

pub(super) use core::cell::Cell;
pub(super) use core::ffi::c_void;
pub(super) use core::mem::size_of;
pub(super) use core::ptr;

pub(super) use sift_abi::SiftErrBuf;

pub(super) use crate::c_host::{sift_host_alloc, sift_host_free};
pub(super) use crate::f2a_cube_ffi::abi::{
    SiftScopeMergeJobC, SiftScopeMergeSrcC, SiftScopeMetaC, SiftScopePairMapC,
    SiftScopeParMergePlanC, SiftScopePoolBudgetC, SiftScopeSectionC, SiftScopeWriteC,
    StringInfoDataC,
};
pub(super) use crate::f2a_cube_ffi::build_time::sift_scope_build_abort;
pub(super) use crate::f2a_cube_ffi::merge_par::sift_scope_par_merge_set_handoff;
pub(super) use crate::f2a_cube_ffi::route_api::object::{
    sift_scope_meta_close, sift_scope_meta_open_range,
};
pub(super) use crate::r3_f2_pc_ffi::pg_rs_call;

pub(super) use super::absorb_rt::sift_pg_f2_store_open;
pub(super) use super::build_cur_bridge_ffi::{CParBudgetOut, sift_rs_f2b_solve_par_budget};
pub(super) use super::build_fused_rt::dim_plan_bytes;
pub(super) use super::build_rt::sift_f2s_build_mem;
pub(super) use super::cfg_maps_ffi::sift_f2s_bind_maps;
pub(super) use super::cfg_structs::{CF2Store, CScopeCfgFull, CScopeMapMeasures};
pub(super) use super::cow_root_ffi::sift_f2s_obj_limit;
pub(super) use super::dims_p1_ffi::sift_f2s_dim_plan_pack;
pub(super) use super::dims_rt::sift_f2s_dims_seed;
pub(super) use super::list_meas_exec_ffi::CSiftScopeListMeasures;
pub(super) use super::list_meas_rt::sift_f2s_bind_lists;
pub(super) use super::map_cells::CSiftScopeMapMeasure;
pub(super) use super::pair_pages_rt::{sift_f2s_pair_attach, sift_f2s_pair_share};
pub(super) use super::pairs_probe_ffi::sift_f2s_pair_bytes;
pub(super) use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_allocated, sift_pg_mcxt_create,
    sift_pg_mcxt_switch,
};
pub(super) use super::scan_storage_ffi::sift_f2s_cursor_source;
pub(super) use super::scope_cfg_api::{
    sift_f2s_maps_count, sift_f2s_maps_pick, sift_f2s_maps_sort, sift_f2s_maps_sort_put,
};
pub(super) use super::scope_cow_api::{
    sift_handoff_finish, sift_handoff_read, sift_handoff_reader_close, sift_handoff_reader_open,
    sift_handoff_write,
};
pub(super) use super::scope_lineage_api::{
    sift_f2s_dim_plan_read_fs, sift_f2s_dim_plan_unpack, sift_f2s_dim_plan_write_fs,
};
pub(super) use super::scope_open_rt::sift_f2s_storage_cfg;
pub(super) use super::scope_ops_api::{sift_f2s_list_cube_attach, sift_f2s_mem_open};
pub(super) use super::scope_storage_api::{
    sift_f2s_cursor_close, sift_f2s_cursor_part, sift_f2s_scan,
};
pub(super) use super::spill_handoff::{sift_handoff_writer_init, sift_handoff_writer_set_budget};
pub(super) use super::store_structs::CScopeCursor;
pub(super) use super::w6_externs::*;
pub(super) use super::w6_structs::{
    CF2ScopeRun, CHandoffLen, CHandoffReader, CHandoffWriter, CMemTracker, CScopeBuildSpec,
    CScopeDimPlan, CScopeInput, CScopeStorageFull, SIFT_F2_PHASE_SCOPE, with_refreshes,
};

pub(super) const MODE_MAPS: i32 = 1;
pub(super) const MODE_BUILD: i32 = 2;
pub(super) const BUILDER_PART: u32 = 2;
pub(super) const SIFT_SCOPE_SPILL_BLK: usize = 64 * 1024;
pub(super) const EM_HLL_M: usize = 2048;
pub(super) const ACCESS_SHARE_LOCK: i32 = 1;
pub(super) const NO_LOCK: i32 = 0;

#[inline]
pub(super) const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

#[inline]
pub(super) const fn maxalign_down(n: usize) -> usize {
    n & !7
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CParCommon {
    heaprelid: u32,
    indexrelid: u32,
    isconcurrent: bool,
    _pad0: [u8; 3],
    heaplock: i32,
    indexlock: i32,
    _rest: [u8; 24],
}

#[repr(C)]
pub(super) struct CParLeader {
    pcxt: *mut c_void,
    aux_workers: i32,
    _pad0: u32,
    snapshot: *mut c_void,
    shared: *mut c_void,
    parts: *mut c_void,
    _tail: [u8; 16],
}

#[repr(C)]
pub(super) struct CParWorker {
    _head: [u8; 8],
    shared: *mut c_void,
    parts: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    _mid: [u8; 8],
    snapshot: *mut c_void,
    _tail: [u8; 16],
}

#[repr(C)]
pub(super) struct ParShared {
    common: CParCommon,
    base_oid: u32,
    mode: i32,
    ord: i32,
    nrings: i32,
    ring_leaf: [i32; 3],
    ring_unit: [i64; 3],
    excl_leaf: i32,
    _pad0: u32,
    maps: CScopeMapMeasures,
    lists: CSiftScopeListMeasures,
    spec: CScopeBuildSpec,
    input: CScopeInput,
    pairs: [u8; 80],
    dict_n: u32,
    _pad1: u32,
    dict_bytes: usize,
    pairs_off: usize,
    dict_lens_off: usize,
    dict_data_off: usize,
    handoff_off: usize,
    handoff_slot: u64,
    merge_handoff_off: usize,
    merge_handoff_bytes: u64,
    merge_share: usize,
    next_map_part: u64,
    granule_visits: u64,
    em_hll: [u8; EM_HLL_M],
    em_dropped: u32,
    nparticipants: i32,
    report_progress: bool,
    merge_active: bool,
    _pad2: [u8; 2],
    phase: [u8; 56],
    merge_plan: SiftScopeParMergePlanC,
    fileset: [u8; 52],
    _pad3: [u8; 4],
}

#[repr(C)]
pub(super) struct ParPool {
    leader: *mut CParLeader,
    phase: [u8; 32],
}

#[repr(C)]
pub struct CF2ScopePar {
    heap: *mut c_void,
    storage: CScopeStorageFull,
    snap: *mut c_void,
    pm: *const SiftScopePairMapC,
    input: *mut CScopeInput,
    nworkers: i32,
    _pad0: u32,
    handoff_bytes: u64,
    merge_handoff_bytes: u64,
    share: usize,
    merge_share: usize,
    pool: *mut ParPool,
}

pub(super) struct ParMergeReaders {
    np: i32,
    readers: *mut CHandoffReader,
    metas: *mut SiftScopeMetaC,
    src: *mut SiftScopeMergeSrcC,
}

pub(super) struct ParWorkerCleanup {
    parent: *mut c_void,
    cx: *mut c_void,
    out: *mut CHandoffWriter,
    mr: *mut ParMergeReaders,
}

#[repr(C)]
pub(super) struct ParOutput {
    writer: *mut CHandoffWriter,
    mem: *mut CMemTracker,
}

thread_local! {
    static PAR_WORKER_ACTIVE: Cell<*mut ParWorkerCleanup> = const { Cell::new(ptr::null_mut()) };
    static RANGE_DONE_PGSTAT: Cell<bool> = const { Cell::new(false) };
}

pub(super) unsafe fn layout_par(par: &CF2ScopePar, sh: &mut ParShared) -> usize {
    let mut at = maxalign(size_of::<ParShared>());
    sh.pairs_off = at;
    at += maxalign(unsafe { sift_f2s_pair_bytes(par.pm.cast()) });
    sh.dict_lens_off = if sh.dict_n > 0 { at } else { 0 };
    sh.dict_data_off = at;
    if sh.dict_n > 0 {
        at += maxalign(size_of::<u32>() * sh.dict_n as usize);
        sh.dict_data_off = at;
        at += maxalign(sh.dict_bytes);
    }
    sh.handoff_off = at;
    let np = (par.nworkers + 1).max(1) as usize;
    sh.handoff_slot = maxalign_down((par.handoff_bytes as usize) / np) as u64;
    at += (sh.handoff_slot as usize) * np;
    sh.merge_handoff_off = at;
    sh.merge_handoff_bytes = maxalign_down(par.merge_handoff_bytes as usize) as u64;
    at + sh.merge_handoff_bytes as usize
}

/// Replaces `sift_f2s_par_begin` (`src/col/f2/scope/build_par.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_par_begin(
    storage_ptr: *const CScopeStorageFull,
    heap: *mut c_void,
    cfg_ptr: *const CScopeCfgFull,
    pm: *const SiftScopePairMapC,
    input: *mut CScopeInput,
    snap: *mut c_void,
    sort_bytes: usize,
) -> *mut CF2ScopePar {
    let storage = unsafe { &*storage_ptr };
    let cfg = unsafe { &*cfg_ptr };
    let inp = unsafe { &*input };
    unsafe { sift_pg_w6b_phase_visit(8) };
    if inp.nparts == 0
        || inp.granules == 0
        || cfg.run.is_null()
        || !unsafe { (*pm).base }.is_null()
        || unsafe { sift_pg_w6b_rel_uses_local_bufs(storage.base) }
        || unsafe { sift_pg_w6b_is_in_parallel_mode() }
        || unsafe { sift_pg_w6b_temp_file_limit() } == 0
    {
        return ptr::null_mut();
    }
    let budget = unsafe { sift_f2s_build_mem(cfg_ptr) } as usize;
    let manifest = if !storage.build.is_null() && !unsafe { (*storage.build).mem }.is_null() {
        unsafe { sift_pg_w6b_mem_used((*storage.build).mem.cast()) }
    } else {
        0
    };
    let held =
        unsafe { sift_pg_mcxt_allocated(sift_host_current_mcxt().cast()) } as usize + manifest;
    let mut par = CF2ScopePar {
        heap,
        storage: *storage,
        snap,
        pm,
        input,
        nworkers: 0,
        _pad0: 0,
        handoff_bytes: 0,
        merge_handoff_bytes: 0,
        share: 0,
        merge_share: 0,
        pool: ptr::null_mut(),
    };
    let mut header: ParShared = unsafe { core::mem::zeroed() };
    let mut sol = CParBudgetOut::default();
    let max_p = (unsafe { (*cfg.run.cast::<CF2ScopeRun>()).workers + 1 } as u32).min(inp.granules);
    let fixed_layout = unsafe { layout_par(&par, &mut header) };
    let key_bytes = unsafe { sift_scope_build_key_bytes(cfg.shape, cfg.time_leaf >= 0) };
    unsafe {
        sift_rs_f2b_solve_par_budget(
            max_p,
            budget,
            held,
            sift_pg_w6b_limit_build_mem_min() as usize,
            sort_bytes,
            sift_f2s_obj_limit(),
            (*pm).nkeys,
            key_bytes as u64,
            SIFT_SCOPE_SPILL_BLK as u64,
            fixed_layout,
            size_of::<CHandoffLen>(),
            u64::from(BUILDER_PART),
            &mut sol,
        );
    }
    if !sol.found {
        return ptr::null_mut();
    }
    par.nworkers = sol.nworkers;
    par.handoff_bytes = sol.handoff_bytes;
    par.merge_handoff_bytes = sol.merge_handoff_bytes;
    par.share = sol.share;
    par.merge_share = sol.merge_share;
    let mut eb = SiftErrBuf::zeroed();
    let res = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            size_of::<CF2ScopePar>(),
            8,
            false,
            &mut eb,
        )
    }
    .cast::<CF2ScopePar>();
    unsafe { *res = par };
    res
}

unsafe extern "C" fn map_sink(arg: *mut c_void, m: *const CSiftScopeMapMeasure, count: u64) {
    unsafe {
        sift_handoff_write(arg, m.cast(), size_of::<CSiftScopeMapMeasure>() as u64);
        sift_handoff_write(arg, (&raw const count).cast(), size_of::<u64>() as u64);
    }
}

unsafe extern "C" fn write_object_cb(arg: *mut c_void, bytes: *const c_void, len: u64) {
    let out = unsafe { &mut *arg.cast::<ParOutput>() };
    let before = unsafe { (*out.writer).raw_len };
    unsafe {
        sift_pg_w6b_phase_visit(9);
        sift_handoff_write(out.writer.cast(), bytes, len);
        if before / 8192 != (*out.writer).raw_len / 8192 {
            let _ = sift_pg_w6b_mem_used(out.mem);
        }
    }
}

#[inline]
pub(super) unsafe fn handoff_slot(sh: *mut ParShared, who: i32) -> *mut c_void {
    unsafe {
        sh.cast::<u8>()
            .add((*sh).handoff_off + (*sh).handoff_slot as usize * who as usize)
            .cast()
    }
}

#[inline]
pub(super) unsafe fn merge_handoff_shm(sh: *mut ParShared) -> *mut c_void {
    if unsafe { (*sh).merge_handoff_bytes } > 0 {
        unsafe { sh.cast::<u8>().add((*sh).merge_handoff_off).cast() }
    } else {
        ptr::null_mut()
    }
}

pub(super) unsafe fn handoff_open(
    sh: *mut ParShared,
    who: i32,
    mode: i32,
    len: CHandoffLen,
    r: *mut CHandoffReader,
) {
    let pfx = if mode == MODE_MAPS { "maps" } else { "scope" };
    let cname = std::ffi::CString::new(format!("{pfx}.{who}")).unwrap();
    unsafe {
        sift_handoff_reader_open(
            r.cast(),
            handoff_slot(sh, who).cast(),
            *(&raw const len).cast(),
            (*sh).fileset.as_mut_ptr().cast(),
            cname.as_ptr(),
        );
        if !(*r).file.is_null() {
            let fb = (*sh).spec.mem_budget as usize;
            let budget = if mode == MODE_BUILD && (*sh).merge_share > 0 {
                (*sh).merge_share
            } else {
                fb
            };
            let denom = 4usize * (*sh).nparticipants.max(1) as usize * (*r).lz4.blk.max(1) as usize;
            let slots = (budget / denom).max(1) as u32;
            if slots < (*r).lz4.nslots {
                (*r).lz4.nslots = slots;
            }
        }
    }
}

pub(super) unsafe fn participate(
    storage: &CScopeStorageFull,
    heap: *mut c_void,
    snap: *mut c_void,
    sh: *mut ParShared,
    out_len: *mut CHandoffLen,
    who: i32,
    wc: *mut ParWorkerCleanup,
) {
    let old = unsafe { sift_host_current_mcxt() };
    let mut cx: *mut c_void = ptr::null_mut();
    unsafe {
        pg_rs_call(storage.summaries, |eb| {
            sift_pg_mcxt_create(
                old.cast(),
                c"sift scope parallel build".as_ptr(),
                false,
                &mut cx,
                eb,
            )
        })
    };
    if !wc.is_null() {
        unsafe {
            (*wc).parent = old.cast();
            (*wc).cx = cx;
        }
    }
    unsafe {
        let _ = sift_pg_mcxt_switch(cx);
    }
    let mut eb = SiftErrBuf::zeroed();
    let out = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            size_of::<CHandoffWriter>(),
            8,
            true,
            &mut eb,
        )
    }
    .cast::<CHandoffWriter>();
    let mem = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            size_of::<CMemTracker>(),
            8,
            true,
            &mut eb,
        )
    }
    .cast::<CMemTracker>();
    unsafe {
        sift_pg_w6b_mem_init_sub(mem, c"scope_par_build".as_ptr(), cx, (*sh).spec.mem_budget)
    };
    let mut store: *mut c_void = ptr::null_mut();
    unsafe {
        pg_rs_call(storage.base, |e| {
            sift_pg_f2_store_open(storage.base, &mut store, e)
        })
    };
    let mut pm = unsafe {
        sift_f2s_pair_attach(
            (*sh).pairs.as_ptr().cast(),
            sh.cast::<u8>().add((*sh).pairs_off).cast(),
        )
    };
    let mut cfg: CScopeCfgFull = unsafe { core::mem::zeroed() };
    let mut dim_plan: CScopeDimPlan = unsafe { core::mem::zeroed() };
    unsafe {
        sift_f2s_storage_cfg(
            (storage as *const CScopeStorageFull).cast(),
            store.cast(),
            (*sh).ord,
            &mut cfg,
        )
    };
    if unsafe { (*sh).mode } == MODE_BUILD {
        let owner = unsafe { sift_scope_am_owner(storage) };
        unsafe {
            cfg.mem =
                sift_f2s_mem_open(heap, owner, store.cast(), (&raw const cfg).cast(), false).cast();
            pg_rs_call(storage.summaries, |e| sift_pg_w6b_gate(1, e));
            cfg.report_progress = (*sh).report_progress;
            cfg.nrings = (*sh).nrings;
            cfg.ring_leaf = (*sh).ring_leaf;
            cfg.ring_unit = (*sh).ring_unit;
            let _ = sift_f2s_bind_maps(
                (&raw mut cfg).cast(),
                store.cast(),
                (&raw const (*sh).maps).cast(),
            );
            let _ = sift_f2s_bind_lists(&mut cfg, store.cast(), &(*sh).lists);
            cfg.shape.ndims = (*sh).spec.shape.ndims;
            cfg.shape.nrollups = (*sh).spec.shape.nrollups;
            cfg.shape.dim_bins = (*sh).spec.shape.dim_bins;
            cfg.shape.rollup = (*sh).spec.shape.rollup;
            for d in 0..usize::from(cfg.shape.ndims).min(8) {
                cfg.dim_desc[d] = *(&raw const (*sh).spec.dim_desc[d]).cast();
                cfg.dim_leaf[d] = i32::from((*sh).spec.dim_desc[d].leaf);
            }
            if (*sh).dict_n > 0 {
                if (*sh).dict_lens_off != 0 {
                    sift_f2s_dim_plan_unpack(
                        (*sh).dict_n,
                        sh.cast::<u8>().add((*sh).dict_lens_off).cast(),
                        sh.cast::<u8>().add((*sh).dict_data_off).cast(),
                        (&raw mut dim_plan).cast(),
                    );
                } else {
                    sift_f2s_dim_plan_read_fs(
                        (*sh).fileset.as_mut_ptr().cast(),
                        c"pdict".as_ptr(),
                        (*sh).dict_n,
                        (*sh).dict_bytes,
                        (&raw mut dim_plan).cast(),
                    );
                }
            }
        }
    }
    let mut scan: CScopeCursor = unsafe { core::mem::zeroed() };
    scan.rel = storage.base;
    scan.heap = heap;
    scan.store = store;
    scan.cfg = (&raw const cfg).cast();
    scan.snap = snap;
    scan.pm = (&raw mut pm).cast();
    scan.input = unsafe { (&raw mut (*sh).input).cast() };
    unsafe {
        pg_rs_call(storage.summaries, |e| {
            sift_pg_mcxt_create(cx, c"sift scope scan part".as_ptr(), false, &mut scan.cx, e)
        })
    };
    let mut hpb = SiftScopePoolBudgetC {
        used: 0,
        peak: 0,
        limit: unsafe { (*mem).budget } as u64,
        live_cx: cx,
    };
    let pfx = if unsafe { (*sh).mode } == MODE_MAPS {
        "maps"
    } else {
        "scope"
    };
    let cname = std::ffi::CString::new(format!("{pfx}.{who}")).unwrap();
    unsafe {
        sift_handoff_writer_init(
            out.cast(),
            handoff_slot(sh, who).cast(),
            (*sh).handoff_slot,
            (*sh).fileset.as_mut_ptr().cast(),
            cname.as_ptr(),
            cx,
        );
        sift_handoff_writer_set_budget(out.cast(), (&raw mut hpb).cast());
    }
    if !wc.is_null() {
        unsafe { (*wc).out = out };
    }
    if unsafe { (*sh).mode } == MODE_MAPS {
        loop {
            if unsafe { sift_pg_w6a_maint_step_lock_waiter() } {
                unsafe {
                    sift_pg_w6b_atomic_u64_write(
                        &mut (*sh).next_map_part,
                        u64::from((*sh).input.nparts),
                    )
                };
                break;
            }
            let next = unsafe { sift_pg_w6b_atomic_u64_fetch_add(&mut (*sh).next_map_part, 1) };
            if next >= u64::from(unsafe { (*sh).input.nparts }) {
                break;
            }
            let p = unsafe { sift_f2s_cursor_part((&raw mut scan).cast(), next as u32) };
            let prev = unsafe { sift_pg_mcxt_switch(scan.cx) };
            unsafe {
                let s = (*p.cast::<super::scope_structs::CScopeParts>()).s;
                sift_f2s_maps_count(p, s.cast(), Some(map_sink), out.cast());
                let _ = sift_pg_mcxt_switch(prev);
                let _ = sift_pg_w6b_mem_used(mem);
            }
        }
        unsafe { sift_f2s_cursor_close((&raw mut scan).cast()) };
    } else {
        unsafe { sift_f2s_cursor_source((&raw mut scan).cast()) };
        let mut spec = unsafe { (*sh).spec };
        let mut maps_local: CScopeMapMeasures = unsafe { core::mem::zeroed() };
        unsafe { ptr::copy_nonoverlapping(&(*sh).maps, &mut maps_local, 1) };
        let lists_local = unsafe { (*sh).lists };
        let mut sink = ParOutput { writer: out, mem };
        let mut wout: SiftScopeWriteC = unsafe { core::mem::zeroed() };
        wout.append = write_object_cb as *const c_void;
        wout.arg = (&raw mut sink).cast();
        spec.source = (&raw const scan.source).cast();
        let mbud = unsafe { (*mem).budget };
        let held = unsafe { sift_pg_w6b_mem_used(mem) } + (mbud / 4).max(2 * SIFT_SCOPE_SPILL_BLK);
        spec.mem_budget = ((mbud - held.min(mbud / 2)) / BUILDER_PART as usize) as u64;
        spec.pool_limit = sift_f2s_obj_limit().min(spec.mem_budget / 8);
        spec.envelope = mem.cast();
        spec.map_meas = &maps_local;
        spec.list_meas = &lists_local;
        spec.output = &mut wout;
        spec.em_dropped = unsafe { &mut (*sh).em_dropped };
        spec.em_hll = unsafe { (*sh).em_hll.as_mut_ptr() };
        spec.partial = true;
        spec.no_opt_streams = true;
        let (mut qfirst, mut qend) = (0u32, unsafe { (*sh).input.granules });
        if unsafe { (*sh).spec.key_shard_n } > 1 {
            spec.key_shard_id = who as u32;
        } else {
            unsafe {
                sift_pg_w6b_build_span(
                    (*sh).input.granules,
                    who,
                    (*sh).nparticipants,
                    &mut qfirst,
                    &mut qend,
                )
            };
        }
        let b = unsafe { sift_scope_build_begin(&spec, &mut pm) };
        unsafe {
            sift_f2s_dims_seed(b, (&raw const dim_plan).cast());
            sift_f2s_scan(
                (&raw mut scan).cast(),
                b,
                (*sh).excl_leaf,
                (&raw const dim_plan).cast(),
                qfirst,
                qend,
                mem.cast(),
            );
            let mut lc_buf: StringInfoDataC = core::mem::zeroed();
            sift_f2s_list_cube_attach(
                (&raw mut scan).cast(),
                b,
                spec.legacy_f2,
                (*sh).excl_leaf,
                qfirst,
                qend,
                spec.key_shard_id,
                spec.key_shard_n,
                (&raw mut lc_buf).cast(),
            );
            #[cfg(feature = "testing")]
            let _ =
                sift_pg_w6b_atomic_u64_fetch_add(&mut (*sh).granule_visits, scan.granule_visits);
            sift_scope_build_end(b, ptr::null_mut(), ptr::null_mut());
            if !lc_buf.data.is_null() {
                sift_host_free(lc_buf.data.cast());
            }
            let _ = sift_pg_w6b_mem_used(mem);
        }
    }
    let finished = unsafe { sift_handoff_finish(out.cast()) };
    unsafe {
        ptr::copy_nonoverlapping(
            (&raw const finished).cast::<u8>(),
            out_len.add(who as usize).cast::<u8>(),
            size_of::<CHandoffLen>(),
        );
        if !wc.is_null() {
            (*wc).out = ptr::null_mut();
            (*wc).cx = ptr::null_mut();
        }
        sift_pg_w6b_mem_end(mem);
        close_probe(&pm);
        let _ = sift_pg_mcxt_switch(old.cast());
        pg_rs_call(storage.summaries, |e| {
            sift_host_pg_mcxt_delete(cx.cast(), e)
        });
    }
    let _ = sift_scope_build_abort;
}

pub(super) unsafe fn open_merge_readers(
    sh: *mut ParShared,
    out_len: *const CHandoffLen,
    np: i32,
    mr: &mut ParMergeReaders,
) {
    unsafe { sift_pg_w6b_phase_visit(10) };
    mr.np = np;
    let mut eb = SiftErrBuf::zeroed();
    let n = np.max(1) as usize;
    mr.readers = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            size_of::<CHandoffReader>() * n,
            8,
            true,
            &mut eb,
        )
    }
    .cast();
    mr.metas = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            size_of::<SiftScopeMetaC>() * n,
            8,
            true,
            &mut eb,
        )
    }
    .cast();
    mr.src = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            size_of::<SiftScopeMergeSrcC>() * n,
            8,
            true,
            &mut eb,
        )
    }
    .cast();
    for who in 0..np {
        let len = unsafe { *out_len.add(who as usize) };
        let r = unsafe { mr.readers.add(who as usize) };
        unsafe { handoff_open(sh, who, MODE_BUILD, len, r) };
        let sec = SiftScopeSectionC {
            p: ptr::null(),
            len: len.raw_len,
            off: 0,
            read: sift_handoff_read as *const c_void,
            arg: r.cast(),
        };
        let meta = unsafe { mr.metas.add(who as usize) };
        let _ = unsafe { sift_scope_meta_open_range(meta, &sec, 0) };
        unsafe {
            let mut src: SiftScopeMergeSrcC = core::mem::zeroed();
            src.meta = meta;
            *mr.src.add(who as usize) = src;
        }
    }
}

pub(super) unsafe fn close_merge_readers(mr: &mut ParMergeReaders) {
    if mr.readers.is_null() {
        return;
    }
    for who in 0..mr.np as usize {
        unsafe {
            if !mr.metas.is_null() && (*mr.metas.add(who)).len > 0 {
                sift_scope_meta_close(mr.metas.add(who));
            }
            sift_handoff_reader_close(mr.readers.add(who).cast());
        }
    }
    unsafe {
        if !mr.src.is_null() {
            sift_host_free(mr.src.cast());
        }
        if !mr.metas.is_null() {
            sift_host_free(mr.metas.cast());
        }
        sift_host_free(mr.readers.cast());
    }
    *mr = ParMergeReaders {
        np: 0,
        readers: ptr::null_mut(),
        metas: ptr::null_mut(),
        src: ptr::null_mut(),
    };
}

unsafe extern "C" fn range_done_cb() {
    unsafe {
        sift_pg_w6b_phase_visit(11);
        sift_pg_w6b_progress_unit();
        if RANGE_DONE_PGSTAT.with(Cell::get) {
            sift_pg_w6b_progress_par_incr_part();
        }
    }
}

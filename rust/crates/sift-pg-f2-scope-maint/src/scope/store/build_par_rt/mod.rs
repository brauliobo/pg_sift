use crate::cube::abi::Section;
use crate::cube::out::OutRef;
use crate::cube::out::ScopeOut;
use crate::scope::store::common::host_palloc;
use sift_f2_scope_store::build_scope_alg::solve_par_build_budget;
use sift_host::SiftError;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::zero::FromZeros;
mod parallel_build_worker;
pub use self::parallel_build_worker::*;
pub(super) use super::absorb_rt::sift_pg_f2_store_open;
pub(super) use super::build_fused_rt::dim_plan_bytes;
pub(super) use super::build_rt::sift_f2s_build_mem;
pub(super) use super::map_cells::CSiftScopeMapMeasure;
pub(super) use super::open::sift_f2s_storage_cfg;
pub(super) use super::ops_api::sift_f2s_mem_open;
pub(super) use super::pair_pages_rt::{sift_f2s_pair_attach, sift_f2s_pair_share};
pub(super) use super::pairs_probe::pair_bytes;
pub(super) use super::pg_leaf::{sift_host_current_mcxt, sift_pg_mcxt_allocated, sift_pg_mcxt_create};
pub(super) use super::spill_handoff::{
    CSiftHandoffReader, CSiftHandoffWriter, sift_handoff_writer_init, sift_handoff_writer_set_budget,
};
pub(super) use crate::c::{sift_host_alloc, sift_host_free};
pub(super) use crate::f2::cube::abi::{
    SiftScopeMergeJobC, SiftScopeMergeSrcC, SiftScopeMetaC, SiftScopePairMapC, SiftScopeParMergePlanC,
    SiftScopePoolBudgetC,
};
pub(super) use crate::f2::cube::build_time::sift_scope_build_abort;
pub(super) use crate::f2::cube::merge_par::sift_scope_par_merge_set_handoff;
pub(super) use crate::f2::cube::route_api::object::{sift_scope_meta_close, sift_scope_meta_open_range};
use crate::scope::store::Phase;
pub(super) use crate::scope::store::abi::{
    CF2ScopeRun, CHandoffLen, CMemTracker, CScopeBuildSpec, CScopeDimPlan, CScopeInput, CScopeStorageFull,
    SIFT_F2_PHASE_SCOPE, with_refreshes,
};
pub(super) use crate::scope::store::cfg::api::sift_f2s_maps_sort_put;
pub(super) use crate::scope::store::cfg::maps::{
    sift_f2s_bind_maps, sift_rs_f2b_maps_count, sift_rs_f2b_maps_pick, sift_rs_f2b_maps_sort,
};
pub(super) use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull, CScopeMapMeasures};
pub(super) use crate::scope::store::cow::api::{
    sift_handoff_finish, sift_handoff_reader_close, sift_handoff_reader_open,
};
pub(super) use crate::scope::store::cow::root::sift_f2s_obj_limit;
pub(super) use crate::scope::store::dims::p1::sift_f2s_dim_plan_pack;
use crate::scope::store::dims::p1::unpack_plan;
pub(super) use crate::scope::store::dims::rt::sift_f2s_dims_seed;
pub(super) use crate::scope::store::list::meas_exec::CSiftScopeListMeasures;
pub(super) use crate::scope::store::list::meas_rt::sift_f2s_bind_lists;
pub(super) use crate::scope::store::pg::{sift_pg_dim_plan_read_fs, sift_pg_dim_plan_write_fs};
pub(super) use crate::scope::store::rt::*;
pub(super) use crate::scope::store::types::CScopeCursor;
pub(super) use core::cell::Cell;
use core::ffi::CStr;
pub(super) use core::ffi::c_void;
pub(super) use core::mem::size_of;
pub(super) use core::ptr;
use core::ptr::NonNull;
pub(super) use sift_abi::SiftErrBuf;
use sift_pg_base::pg::FileSetRef;
pub(super) use sift_pg_base::pg::frame::pg_rs_call;
pub(super) const MODE_MAPS: i32 = 1;
pub(super) const MODE_BUILD: i32 = 2;
pub(super) const BUILDER_PART: u32 = 2;
pub(super) use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};
pub(super) use crate::f2::consts::{EM_HLL_M, SIFT_SCOPE_SPILL_BLK};
pub(super) use crate::host::maxalign;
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
pub(super) use crate::shared::CParWorker;
pub use sift_pg_f2_storage::host::CParLeader;
#[repr(C)]
pub(super) struct ScopeBuildShared {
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
    next_map_part: core::sync::atomic::AtomicU64,
    granule_visits: core::sync::atomic::AtomicU64,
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
sift_pg_base::from_zeros!(ScopeBuildShared);
pub(super) const DIM_PLAN: &CStr = c"pdict";
impl ScopeBuildShared {
    /// # Safety
    /// The file set started, and this process is attached to it.
    pub(super) unsafe fn files(&self) -> FileSetRef<'_> {
        // SAFETY: the caller answers for the set. The `FileSet` is the first field of what `fileset` holds.
        unsafe { FileSetRef::from_raw(NonNull::from(&self.fileset).cast()) }
    }
}
#[repr(C)]
pub(super) struct ParPool {
    leader: *mut CParLeader,
    phase: [u8; 32],
}
#[repr(C)]
#[derive(Debug)]
pub struct CF2ScopePar {
    heap: *mut sift_abi::HostRel,
    storage: CScopeStorageFull,
    snap: *mut sift_abi::HostSnap,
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
    readers: *mut CSiftHandoffReader,
    metas: *mut SiftScopeMetaC,
    src: *mut SiftScopeMergeSrcC,
}
pub(super) struct ParWorkerCleanup {
    mcxt: Option<sift_pg_base::pg::PgMcxtGuard>,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut CSiftHandoffWriter,
    mr: *mut ParMergeReaders,
}
pub(super) struct ParOutput {
    writer: *mut CSiftHandoffWriter,
    mem: *mut CMemTracker,
}
sift_pg_base::pg_backend_local! {
    static PAR_WORKER_ACTIVE: Cell<*mut ParWorkerCleanup> = const { Cell::new(ptr::null_mut()) };
    static RANGE_DONE_PGSTAT: Cell<bool> = const { Cell::new(false) };
}
pub(super) unsafe fn layout_par(par: &CF2ScopePar, sh: &mut ScopeBuildShared) -> usize {
    let mut at = maxalign(size_of::<ScopeBuildShared>());
    sh.pairs_off = at;
    at += maxalign(unsafe { pair_bytes(&*par.pm) });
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
pub(crate) unsafe fn sift_f2s_par_begin(
    storage_ptr: &CScopeStorageFull,
    heap: &sift_abi::HostRel,
    cfg_ptr: &CScopeCfgFull,
    pm: *const SiftScopePairMapC,
    input: *mut CScopeInput,
    snap: &sift_abi::HostSnap,
    sort_bytes: usize,
) -> *mut CF2ScopePar {
    unsafe {
        let (storage, cfg, inp) = (storage_ptr, cfg_ptr, &*input);
        Phase::ParBegin.visit();
        if inp.nparts() == 0
            || inp.sums.granules == 0
            || cfg.run.is_null()
            || !((*pm).base).is_null()
            || { sift_pg_w6b_rel_uses_local_bufs(storage.base.cast()) }
            || sift_pg_w6b_is_in_parallel_mode()
            || { sift_pg_w6b_temp_file_limit() } == 0
        {
            return ptr::null_mut();
        }
        let budget = sift_f2s_build_mem(cfg) as usize;
        let manifest = storage.build.as_ref().map_or(0, |build| crate::pg_result_val(Some(heap), || build.mem.used()));
        let held = sift_pg_mcxt_allocated(sift_host_current_mcxt()) as usize + manifest;
        let mut par = CF2ScopePar {
            heap: heap.as_ptr(),
            storage: *storage,
            snap: snap.as_ptr(),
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
        let mut header: ScopeBuildShared = FromZeros::new_zeroed();
        let max_p = (((*cfg.run.cast::<CF2ScopeRun>()).workers + 1) as u32).min(inp.sums.granules);
        let fixed_layout = layout_par(&par, &mut header);
        let key_bytes = sift_scope_build_key_bytes(cfg.shape, cfg.time_leaf >= 0);
        let Some(sol) = solve_par_build_budget(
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
        ) else {
            return ptr::null_mut();
        };
        par.nworkers = sol.nworkers;
        par.handoff_bytes = sol.handoff_bytes;
        par.merge_handoff_bytes = sol.merge_handoff_bytes;
        par.share = sol.share;
        par.merge_share = sol.merge_share;
        let res =
            crate::pg_result_val(Some(heap), || host_palloc(size_of::<CF2ScopePar>(), false)).cast::<CF2ScopePar>();
        *res = par;
        res
    }
}
unsafe extern "C" fn map_sink(arg: *mut c_void, m: *const CSiftScopeMapMeasure, count: u64) {
    unsafe {
        let out: &mut dyn ScopeOut = &mut *arg.cast::<CSiftHandoffWriter>();
        sift_pg_base::pg::frame::global::result(|| {
            out.append(sift_pg_base::guard::opt_slice(m.cast(), size_of::<CSiftScopeMapMeasure>()))?;
            out.put(&count)
        });
    }
}
impl ScopeOut for ParOutput {
    fn append(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        let out = unsafe { &mut *self.writer };
        let before = out.raw_len / 8192;
        Phase::WriteObject.visit();
        out.append(bytes)?;
        if before != out.raw_len / 8192 {
            let _ = unsafe { sift_pg_w6b_mem_used(&mut *self.mem) };
        }
        Ok(())
    }
    fn len(&self) -> u64 {
        unsafe { (*self.writer).raw_len }
    }
}
#[inline]
pub(super) unsafe fn handoff_slot(sh: *mut ScopeBuildShared, who: i32) -> *mut c_void {
    unsafe { sh.byte_add((*sh).handoff_off + (*sh).handoff_slot as usize * who as usize).cast() }
}
#[inline]
pub(super) unsafe fn merge_handoff_shm(sh: *mut ScopeBuildShared) -> *mut c_void {
    unsafe { if (*sh).merge_handoff_bytes > 0 { sh.byte_add((*sh).merge_handoff_off).cast() } else { ptr::null_mut() } }
}
pub(super) unsafe fn handoff_open(
    sh: &mut ScopeBuildShared,
    who: i32,
    mode: i32,
    len: CHandoffLen,
    r: &mut CSiftHandoffReader,
) {
    let pfx = if mode == MODE_MAPS { "maps" } else { "scope" };
    let cname = sift_pg_base::cstr::cstring_lossy(format!("{pfx}.{who}"));
    unsafe {
        sift_handoff_reader_open(
            &mut *core::ptr::from_mut(r).cast(),
            handoff_slot(sh, who).cast(),
            *(&raw const len).cast(),
            &mut *(*sh).fileset.as_mut_ptr().cast(),
            cname.as_ptr(),
        );
        if (*r).lz4.is_open() {
            let fb = (*sh).spec.mem_budget as usize;
            let budget = if mode == MODE_BUILD && (*sh).merge_share > 0 { (*sh).merge_share } else { fb };
            let denom = 4usize * (*sh).nparticipants.max(1) as usize * (*r).lz4.block().max(1) as usize;
            let slots = (budget / denom).max(1) as u32;
            let kept = (*r).lz4.slots();
            (*r).lz4.set_slots(slots.min(kept));
        }
    }
}
#[repr(C)]
struct ParCleanupCb {
    func: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    next: *mut c_void,
    mem: *mut CMemTracker,
    build: *mut crate::cube::abi::RustScopeBuild,
    wc: *mut ParWorkerCleanup,
    done: bool,
}
unsafe extern "C" fn par_cleanup_cb(arg: *mut c_void) {
    unsafe {
        let cb = &mut *arg.cast::<ParCleanupCb>();
        if cb.done {
            return;
        }
        cb.done = true;
        if !cb.build.is_null() {
            let b = cb.build;
            cb.build = ptr::null_mut();
            sift_scope_build_abort(b);
        }
        if !cb.wc.is_null() {
            (*cb.wc).out = ptr::null_mut();
            (*cb.wc).cx = ptr::null_mut();
        }
        if !cb.mem.is_null() {
            sift_pg_w6b_mem_end(&mut *cb.mem);
        }
    }
}
fn format_handoff_name(buf: &mut [u8; 32], pfx: &str, who: i32) {
    use std::io::Write;
    let mut cur = &mut buf[..31];
    let _ = write!(cur, "{pfx}.{who}");
}
pub(super) unsafe fn participate(
    storage: &CScopeStorageFull,
    heap: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    sh: *mut ScopeBuildShared,
    out_len: *mut CHandoffLen,
    who: i32,
    wc: *mut ParWorkerCleanup,
) -> Result<(), SiftError> {
    let old = sift_host_current_mcxt();
    let mut cx = ptr::null_mut();
    unsafe {
        pg_rs_call(storage.summaries.cast(), |eb| {
            sift_pg_mcxt_create(
                sift_pg_base::pg::context(old),
                c"sift scope parallel build".as_ptr(),
                false,
                &mut cx,
                eb,
            )
        })
    };
    if !wc.is_null() {
        unsafe {
            (*wc).cx = cx;
            (*wc).mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(cx));
        }
    }
    let mut cx_mcxt = Some(unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) });
    let out = host_palloc(size_of::<CSiftHandoffWriter>(), true)?.cast::<CSiftHandoffWriter>();
    let mem = host_palloc(size_of::<CMemTracker>(), true)?.cast::<CMemTracker>();
    unsafe {
        sift_pg_w6b_mem_init_sub(
            &mut *mem,
            c"scope_par_build".as_ptr(),
            sift_pg_base::pg::context(cx),
            (*sh).spec.mem_budget,
        );
    };
    let pcb = host_palloc(size_of::<ParCleanupCb>(), true)?.cast::<ParCleanupCb>();
    unsafe {
        (*pcb).func = Some(par_cleanup_cb);
        (*pcb).arg = pcb.cast();
        (*pcb).mem = mem;
        (*pcb).wc = wc;
        sift_pg_base::pg::externs::MemoryContextRegisterResetCallback(cx, pcb.cast());
    }
    #[cfg(feature = "testing")]
    let usage_start = {
        unsafe extern "C" {
            static mut sift_test_granule_dir_loads: u64;
        }
        unsafe { sift_test_granule_dir_loads = 0 };
        super::pg_leaf::usage_snap()
    };
    let mut store = ptr::null_mut();
    unsafe {
        crate::pg_result(storage.base.cast(), || {
            sift_pg_f2_store_open(storage.base.cast::<sift_abi::HostRel>().as_ref(), &mut store)
        })
    };
    let mut pm = unsafe { sift_f2s_pair_attach((*sh).pairs.as_ptr().cast(), sh.byte_add((*sh).pairs_off).cast()) };
    let mut cfg = CScopeCfgFull::default();
    let mut dim_plan = CScopeDimPlan::default();
    unsafe { sift_f2s_storage_cfg(core::ptr::from_ref(storage).cast(), store.cast(), (*sh).ord, &mut cfg) };
    if unsafe { (*sh).mode } == MODE_BUILD {
        let owner = unsafe { sift_scope_am_owner(storage) };
        unsafe {
            cfg.mem = sift_f2s_mem_open(&*heap, &*owner.cast::<sift_abi::HostRel>(), store, &cfg, false).cast();
            crate::pg_result(storage.summaries.cast(), || crate::scope::store::types::gate_build_scan());
            cfg.report_progress = (*sh).report_progress;
            cfg.nrings = (*sh).nrings;
            cfg.ring_leaf = (*sh).ring_leaf;
            cfg.ring_unit = (*sh).ring_unit;
            let _ = sift_f2s_bind_maps(&mut cfg, &*store.cast(), &*(&raw const (*sh).maps).cast());
            let _ = sift_f2s_bind_lists(&mut cfg, &*store.cast(), &(*sh).lists);
            cfg.shape.ndims = (*sh).spec.shape.ndims;
            cfg.shape.nrollups = (*sh).spec.shape.nrollups;
            cfg.shape.dim_bins = (*sh).spec.shape.dim_bins;
            cfg.shape.rollup = (*sh).spec.shape.rollup;
            for d in 0..usize::from(cfg.shape.ndims).min(8) {
                cfg.dim_desc[d] = *(&raw const (*sh).spec.dim_desc[d]);
                cfg.dim_leaf[d] = i32::from((*sh).spec.dim_desc[d].leaf);
            }
            if (*sh).dict_n > 0 {
                if (*sh).dict_lens_off != 0 {
                    unpack_plan(
                        sift_pg_base::guard::opt_slice(sh.byte_add((*sh).dict_lens_off).cast(), (*sh).dict_n as usize),
                        sh.byte_add((*sh).dict_data_off).cast(),
                        &mut dim_plan,
                    )?;
                } else {
                    sift_pg_dim_plan_read_fs((*sh).files(), DIM_PLAN, (*sh).dict_n, (*sh).dict_bytes, &mut dim_plan)?;
                }
            }
        }
    }
    let mut scan: CScopeCursor = FromZeros::new_zeroed();
    scan.rel = storage.base.cast();
    scan.heap = heap;
    scan.store = store;
    scan.cfg = (&raw const cfg).cast();
    scan.snap = snap;
    scan.pm = (&raw mut pm).cast();
    scan.input = unsafe { (&raw mut (*sh).input) };
    unsafe {
        pg_rs_call(storage.summaries.cast(), |e| {
            sift_pg_mcxt_create(sift_pg_base::pg::context(cx), c"sift scope scan part".as_ptr(), false, &mut scan.cx, e)
        })
    };
    let mut hpb = SiftScopePoolBudgetC { used: 0, peak: 0, limit: unsafe { (*mem).budget } as u64, live_cx: cx };
    let pfx = if unsafe { (*sh).mode } == MODE_MAPS { "maps" } else { "scope" };
    let mut name_buf = [0u8; 32];
    format_handoff_name(&mut name_buf, pfx, who);
    unsafe {
        sift_handoff_writer_init(
            &mut *out.cast(),
            handoff_slot(sh, who).cast(),
            (*sh).handoff_slot,
            &mut *(*sh).fileset.as_mut_ptr().cast(),
            name_buf.as_ptr().cast(),
            sift_pg_base::pg::context(cx),
        );
        sift_handoff_writer_set_budget(&mut *out, (&raw mut hpb).cast());
    }
    if !wc.is_null() {
        unsafe { (*wc).out = out };
    }
    if unsafe { (*sh).mode } == MODE_MAPS {
        loop {
            if sift_pg_w6a_maint_step_lock_waiter() {
                unsafe {
                    (*sh).next_map_part.store(u64::from((*sh).input.nparts()), core::sync::atomic::Ordering::Relaxed)
                };
                break;
            }
            let next = unsafe { (*sh).next_map_part.fetch_add(1, core::sync::atomic::Ordering::SeqCst) };
            if next >= u64::from(unsafe { (*sh).input.nparts() }) {
                break;
            }
            let p = unsafe { scan.part_at(next as u32)? };
            unsafe {
                let s = &(&(*p).slots())[0];
                #[cfg(feature = "testing")]
                super::pg_leaf::span(&format!(
                    "discover {} {}",
                    core::ptr::read(&raw const sift_pg_base::pg::externs::MyProcPid),
                    s.part_gen
                ));
                crate::pg_try_fn((*p).rel, || {
                    let _prev_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scan.cx);
                    sift_rs_f2b_maps_count(&*p, s, Some(map_sink), out.cast())
                });
                let _ = sift_pg_w6b_mem_used(&mut *mem);
            }
        }
        unsafe { scan.close()? };
    } else {
        unsafe { scan.bind_source() };
        let mut spec = unsafe { (*sh).spec };
        let mut maps_local: CScopeMapMeasures = FromZeros::new_zeroed();
        unsafe { sift_pg_base::guard::copy_opt(&(*sh).maps, &mut maps_local, 1) };
        let lists_local = unsafe { (*sh).lists };
        let mut sink = ParOutput { writer: out, mem };
        spec.source = (&raw const scan.source).cast();
        let mbud = unsafe { (*mem).budget };
        let held = unsafe { sift_pg_w6b_mem_used(&mut *mem) } + (mbud / 4).max(2 * SIFT_SCOPE_SPILL_BLK as usize);
        spec.mem_budget = ((mbud - held.min(mbud / 2)) / BUILDER_PART as usize) as u64;
        spec.pool_limit = sift_f2s_obj_limit().min(spec.mem_budget / 8);
        spec.envelope = mem.cast();
        spec.map_meas = &maps_local;
        spec.list_meas = &lists_local;
        spec.output = unsafe { OutRef::new(&mut sink) };
        spec.em_dropped = unsafe { &mut (*sh).em_dropped };
        spec.em_hll = unsafe { (*sh).em_hll.as_mut_ptr() };
        spec.partial = true;
        spec.no_opt_streams = true;
        let (mut qfirst, mut qend) = (0u32, unsafe { (*sh).input.sums.granules });
        if unsafe { (*sh).spec.key_shard_n } > 1 {
            spec.key_shard_id = who as u32;
        } else {
            unsafe {
                sift_pg_w6b_build_span((*sh).input.sums.granules, who, (*sh).nparticipants, &mut qfirst, &mut qend)
            };
        }
        #[cfg(feature = "testing")]
        super::pg_leaf::reset_directory_loads();
        let b = unsafe { sift_scope_build_begin((&raw const spec).cast(), &mut pm) };
        unsafe { (*pcb).build = b };
        unsafe {
            sift_f2s_dims_seed(&mut *b, &dim_plan)?;
            scan.scan(b, (*sh).excl_leaf, &dim_plan, qfirst, qend, &mut *mem.cast())?;
            super::list::cube::sift_rs_f2b_list_cube_attach(
                (&raw mut scan).cast(),
                b,
                spec.legacy_f2,
                (*sh).excl_leaf,
                qfirst,
                qend,
                spec.key_shard_id,
                spec.key_shard_n,
            )?;
            #[cfg(feature = "testing")]
            let _ = (*sh).granule_visits.fetch_add(scan.granule_visits, core::sync::atomic::Ordering::SeqCst);
            #[cfg(feature = "testing")]
            {
                let mut stats: super::stats_test::CScopeBuildStatsIn = FromZeros::new_zeroed();
                (*pcb).build = ptr::null_mut();
                sift_scope_build_end(b, (&raw mut stats).cast());
                super::pg_leaf::debug1_str(&format!(
                    "sift scope participant={who} pre_evict={} runs={} spills={}",
                    stats.before_evict, stats.runs, stats.l2_spills
                ));
            }
            #[cfg(not(feature = "testing"))]
            {
                (*pcb).build = ptr::null_mut();
                sift_scope_build_end(b, ptr::null_mut());
            }
            let _ = sift_pg_w6b_mem_used(&mut *mem);
            #[cfg(feature = "testing")]
            {
                let pid = sift_pg_base::pg::externs::MyProcPid;
                super::pg_leaf::report_participant(
                    &format!("id={who} pid={pid} sift scope"),
                    u64::from(qend - qfirst),
                    &*mem,
                );
            }
        }
    }
    let finished = unsafe { sift_handoff_finish(&mut *out.cast()) };
    unsafe {
        sift_pg_base::guard::copy_opt(
            (&raw const finished).cast::<u8>(),
            out_len.add(who as usize).cast::<u8>(),
            size_of::<CHandoffLen>(),
        );
        #[cfg(feature = "testing")]
        {
            if (*sh).mode == MODE_BUILD {
                super::pg_leaf::debug1_str(&format!("scope handoff id={who} spill={}", finished.disk_len));
            }
            if super::pg_leaf::debug2_enabled() {
                let pid = sift_pg_base::pg::externs::MyProcPid;
                let end = super::pg_leaf::usage_snap();
                let mode = if (*sh).mode == MODE_MAPS { "maps" } else { "fold" };
                super::pg_leaf::debug2_str(&format!(
                    "scope span usage {pid} {mode} {} {} {} {} {} {} {} {} {}",
                    (*mem).peak_bytes,
                    (*mem).budget,
                    end[0] - usage_start[0],
                    end[1] - usage_start[1],
                    end[2] - usage_start[2],
                    end[3] - usage_start[3],
                    end[4] - usage_start[4],
                    end[5] - usage_start[5],
                    end[6] - usage_start[6],
                ));
            }
        }
        (*pcb).done = true;
        if !wc.is_null() {
            (*wc).out = ptr::null_mut();
            (*wc).cx = ptr::null_mut();
            (*wc).mcxt.take();
        }
        close_probe(&pm);
        cx_mcxt.take();
        host_mcxt_delete(cx)
    }
}
pub(super) unsafe fn open_merge_readers(
    sh: &mut ScopeBuildShared,
    out_len: &[CHandoffLen],
    np: i32,
    mr: &mut ParMergeReaders,
) -> Result<(), SiftError> {
    unsafe {
        Phase::OpenMergeReaders.visit();
        mr.np = np;
        let n = np.max(1) as usize;
        mr.readers = host_palloc(size_of::<CSiftHandoffReader>() * n, true)?.cast();
        mr.metas = host_palloc(size_of::<SiftScopeMetaC>() * n, true)?.cast();
        mr.src = host_palloc(size_of::<SiftScopeMergeSrcC>() * n, true)?.cast();
        let out_len_s = out_len;
        let src_s = sift_pg_base::guard::opt_slice_mut(mr.src, (np) as usize);
        for who in 0..np {
            let (len, r) = (out_len_s[who as usize], mr.readers.add(who as usize));
            handoff_open(sh, who, MODE_BUILD, len, &mut *r);
            let sec = Section::shared(r, len.raw_len);
            let meta = mr.metas.add(who as usize);
            let _ = sift_scope_meta_open_range(meta, sec, 0);
            let mut src = SiftScopeMergeSrcC::default();
            src.meta = meta;
            src_s[who as usize] = src;
        }
        Ok(())
    }
}
pub(super) unsafe fn close_merge_readers(mr: &mut ParMergeReaders) {
    unsafe {
        if mr.readers.is_null() {
            return;
        }
        for who in 0..mr.np as usize {
            if !mr.metas.is_null() && (*mr.metas.add(who)).len > 0 {
                sift_scope_meta_close(mr.metas.add(who));
            }
            sift_handoff_reader_close(&mut *mr.readers.add(who).cast());
        }
        {
            if !mr.src.is_null() {
                sift_host_free(mr.src);
            }
            if !mr.metas.is_null() {
                sift_host_free(mr.metas);
            }
            sift_host_free(mr.readers);
        }
        *mr = ParMergeReaders { np: 0, readers: ptr::null_mut(), metas: ptr::null_mut(), src: ptr::null_mut() };
    }
}
unsafe extern "C" fn range_done_cb() {
    Phase::RangeDone.visit();
    sift_pg_w6b_progress_unit();
    if RANGE_DONE_PGSTAT.with(Cell::get) {
        sift_pg_w6b_progress_par_incr_part();
    }
}

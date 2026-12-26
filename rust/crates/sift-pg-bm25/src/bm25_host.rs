//! Engine services the BM25 code calls but does not own: the columnar store, lanes, tombstones,
//! the PostgreSQL runtime, maintenance, quarantine and the aggregate planner. `sift-ffi` implements
//! them and registers one [`Bm25Host`] before any entry point of this crate runs.

use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int};
use std::sync::OnceLock;

#[cfg(feature = "host-pg")]
use crate::seg_abi::*;
#[cfg(feature = "host-pg")]
use sift_abi::ffi::{CSiftExtent, CSiftExtent as CExtent};
#[cfg(feature = "host-pg")]
use sift_abi::{SiftErrBuf, SiftStatus};
#[cfg(feature = "host-pg")]
use sift_pg_base::abi::engine::*;

static HOST: OnceLock<&'static Bm25Host> = OnceLock::new();

/// Installs the table; later calls keep the first one.
pub fn register_host(table: &'static Bm25Host) {
    HOST.get_or_init(|| table);
}

#[inline]
fn host() -> &'static Bm25Host {
    match HOST.get() {
        Some(table) => table,
        None => unreachable!("Bm25Host is registered at load, before any BM25 entry point runs"),
    }
}

macro_rules! host_type {
    (c_unsafe, ($($t:ty),*), $r:ty) => { unsafe extern "C" fn($($t),*) -> $r };
    (c_safe, ($($t:ty),*), $r:ty) => { extern "C" fn($($t),*) -> $r };
    (rs_unsafe, ($($t:ty),*), $r:ty) => { unsafe fn($($t),*) -> $r };
    (rs_safe, ($($t:ty),*), $r:ty) => { fn($($t),*) -> $r };
}

macro_rules! host_call {
    (@unsafe $(#[$m:meta])* $n:ident ($($a:ident: $t:ty),*) $r:ty) => {
        $(#[$m])*
        #[inline]
        #[allow(clippy::too_many_arguments)]
        /// # Safety
        /// The contract of the registered target.
        pub unsafe fn $n($($a: $t),*) -> $r {
            // SAFETY: the caller upholds the contract of the registered target.
            unsafe { (host().$n)($($a),*) }
        }
    };
    (@safe $(#[$m:meta])* $n:ident ($($a:ident: $t:ty),*) $r:ty) => {
        $(#[$m])*
        #[inline]
        #[allow(clippy::too_many_arguments)]
        pub fn $n($($a: $t),*) -> $r {
            (host().$n)($($a),*)
        }
    };
    (c_unsafe $($rest:tt)*) => { host_call!(@unsafe $($rest)*); };
    (rs_unsafe $($rest:tt)*) => { host_call!(@unsafe $($rest)*); };
    (c_safe $($rest:tt)*) => { host_call!(@safe $($rest)*); };
    (rs_safe $($rest:tt)*) => { host_call!(@safe $($rest)*); };
}

// Each row below is `<abi>_<safety> fn name(..)`: `c` targets are `extern "C"`, `rs` targets use the Rust ABI.
macro_rules! host_table {
    ($($(#[$m:meta])* $kind:ident fn $n:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)?;)*) => {
        #[allow(missing_debug_implementations)]
        pub struct Bm25Host {
            $($(#[$m])* pub $n: host_type!($kind, ($($t),*), host_table!(@ret $($r)?)),)*
        }

        $(host_table!(@call $kind [$(#[$m])*] $n ($($a: $t),*) $($r)?);)*
    };
    (@ret) => { () };
    (@ret $r:ty) => { $r };
    (@call $kind:ident [$($m:tt)*] $n:ident $args:tt) => { host_call!($kind $($m)* $n $args ()); };
    (@call $kind:ident [$($m:tt)*] $n:ident $args:tt $r:ty) => { host_call!($kind $($m)* $n $args $r); };
}

host_table! {
#[cfg(feature = "host-pg")]
c_safe fn sift_agg_asof_paths(
    root: *mut c_void,
    joinrel: *mut c_void,
    outerrel: *mut c_void,
    innerrel: *mut c_void,
    jointype: c_int,
    extra: *mut c_void,
);
#[cfg(feature = "host-pg")]
c_safe fn sift_agg_path_has_sift_op(root: *mut c_void, p: *const c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_adaptive_branch(r: *mut c_void) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_semi_paths(
    r: *mut c_void,
    j: *mut c_void,
    o: *mut c_void,
    i: *mut c_void,
    jt: u32,
    ex: *mut c_void,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_refuse(ar: *mut c_void, w: u32, dt: *mut c_void, sc: f64, nm: f64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_rel_paths(r: *mut c_void, l: *mut c_void, ri: u32, t: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_subquery_ordered(root: *mut c_void, rel: *mut c_void, rti: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_upper_paths(
    root: *mut c_void,
    stage: u32,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    extra: *mut c_void,
);
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_strip_relabel(n: *mut c_void) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_lane_init_page(page: *mut u8, hdrsize: usize);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live2_bounds_header(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    bh: *mut SiftLive2BoundsHdrC,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live2_bounds_read(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    out: *mut *mut c_void,
    mcxt: *mut c_void,
) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live2_clear(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    sbidx: u32,
    bits: *const u64,
    nd: c_int,
    dead: *mut CSiftLive2Dead,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live2_dead(l_ptr: *const CSiftLiveBridge, h: *const SiftLive2HeaderDataC, slot: u32) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live2_dead_all(l_ptr: *const CSiftLiveBridge, h: *const SiftLive2HeaderDataC, out: *mut u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live2_dead_fields(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    out: *mut u64,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live2_dirty(l_ptr: *const CSiftLiveBridge, h: *const SiftLive2HeaderDataC, out: *mut u8);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live2_header(l_ptr: *const CSiftLiveBridge, h: *mut SiftLive2HeaderDataC);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live2_region(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    sbidx: u32,
    len: *mut u64,
) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live2_set_bounds(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    entries: *const c_void,
    nentries: u32,
    ndead: u32,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live2_set_dead(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    slot: u32,
    nslots: u32,
    dead: *const u32,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live2_write(
    wt: *mut c_void,
    generation: u64,
    nsb: u32,
    nslots: u32,
    regions: *mut c_void,
    rows: *mut c_void,
    fields: bool,
    first: *mut u32,
    npages: *mut u32,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live_clear(l_ptr: *const CSiftLiveBridge, sbidx: u32, dead: *const u64, nd: c_int);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live_copy(l_ptr: *const CSiftLiveBridge, b: u64, len: u64, out: *mut u8);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live_dirty(l_ptr: *const CSiftLiveBridge, out: *mut u8);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live_ndead(l_ptr: *const CSiftLiveBridge) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_live_write(
    wt: *mut c_void,
    generation: u64,
    nsb: u32,
    nbits: u64,
    first: *mut u32,
    npages: *mut u32,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_seg_mark_dirty(index: *mut c_void, entry: *mut CSiftSegEntry);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_seg_read_header(index: *mut c_void, entry: *const CSiftSegEntry) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_lane_link(
    index: *mut c_void,
    generation: u64,
    hdr_blk: u32,
    lane: c_int,
    cur: i32,
    hdrsize: usize,
    limit: u32,
    fill: *const c_void,
    arg: *mut c_void,
    crossed: *mut bool,
) -> i32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_lane_lock_tail(
    index: *mut c_void,
    generation: u64,
    tail: *const u32,
    nlanes: c_int,
    lane: *mut c_int,
) -> i32;
#[cfg(feature = "host-pg")]
rs_safe fn raise_ereport(
    elevel: i64,
    sqlstate: u32,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dir_copy(snap: *const CSiftDirSnapshot) -> *mut CSiftDirSnapshot;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dir_free(snap: *mut CSiftDirSnapshot);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_store_free_stats(index: *mut c_void) -> CFreeStats;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_store_meta_has_flag(index: *mut c_void, flag: u32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dir_read(index: *mut c_void) -> *mut CSiftDirSnapshot;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dir_version(index: *mut c_void) -> u32;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dir_corpus_stats(
    index: *mut c_void,
    ndocs: *mut u64,
    sum_dl: *mut u64,
    seg_bytes: *mut u64,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_dir_read_memo(index: *mut c_void) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_recycle(index: *mut c_void) -> c_int;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_store_meta_upgrade_bm25_f21(index: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_store_new_gen(index: *mut c_void) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_lane_extents(index: *mut c_void, entry: *const CSiftSegEntry, n: *mut c_int) -> *mut CSiftExtent;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_lane_flag_sealed(index: *mut c_void, entry: *const CSiftSegEntry);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_lane_refresh(
    index: *mut c_void,
    hash: u32,
    what: *const c_char,
    hdrsize: usize,
    format: u16,
    flags: u16,
    make_room: *const c_void,
    gen_out: *mut u64,
    hdr_blk_out: *mut u32,
    seg_format_out: *mut u16,
    tail_out: *mut u32,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_lane_rotate_ex(
    index: *mut c_void,
    hdrsize: usize,
    format: u16,
    flags: u16,
    sealed_out: *mut CSiftSegEntry,
) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_lane_seal_ex(
    index: *mut c_void,
    force: bool,
    hdrsize: usize,
    format: u16,
    flags: u16,
    limit: u32,
    has_records: *const c_void,
    sealed_out: *mut CSiftSegEntry,
) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_lane_verify(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    hdrsize: usize,
    check: *const c_void,
    arg: *mut c_void,
);
#[cfg(feature = "host-pg")]
c_safe fn sift_agg_fetch_cost(is_table: bool) -> f64;
#[cfg(feature = "host-pg")]
c_safe fn sift_agg_refuse_enter_level(level: c_int) -> c_int;
#[cfg(feature = "host-pg")]
c_safe fn sift_agg_refuse_leave_level(prev: c_int);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_live_outer_paths(
    root: *mut c_void,
    stage: c_int,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    extra: *mut c_void,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_live_upper_paths(
    root: *mut c_void,
    stage: c_int,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    extra: *mut c_void,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_index_quarantined(index: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_inputs(index: *mut c_void, segs: *const CSiftSegEntry, n: c_int) -> CSiftMaintInputs;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_quarantine_cost(
    index: *mut c_void,
    index_pages: f64,
    startup: *mut f64,
    total: *mut f64,
    selectivity: *mut f64,
    correlation: *mut f64,
    pages: *mut f64,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_quarantine_stopped(index: *mut c_void, kind: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_index_known_out(index: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_damage_caught(e: *const c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_quarantine_net(index: *mut c_void, meta_flags: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_quarantine_require(index: *mut c_void, what: *const c_char);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_window_finish_tlist(plan: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_uniq_persist_stats(stores: *mut u64, hits: *mut u64);
#[cfg(feature = "host-pg")]
c_safe fn sift_cache_tick() -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_delete_context(cx: *mut c_void);
#[cfg(feature = "host-pg")]
c_safe fn sift_xact_touch();
#[cfg(feature = "host-pg")]
c_unsafe fn sift_errctx_pop(ctx: *mut CErrCtx);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_errctx_push(ctx: *mut CErrCtx, relid: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_explain_begin(ln: *mut CExplainLine, es: *mut c_void, label: *const c_char);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_explain_end(ln_ptr: *mut CExplainLine);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_explain_int(
    ln_ptr: *mut CExplainLine,
    prop: *const c_char,
    unit: *const c_char,
    words: *const c_char,
    v: i64,
    flags: i32,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_adopt(cx: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_commit() -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_create_context(name: *const c_char) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_create_context_in(parent: *mut c_void, name: *const c_char) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_free(ptr: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_room(need: usize) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_cache_total_bytes() -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_meta_peek_format(rel: *mut c_void) -> CMetaPeek;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_store_verify(index: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sr_get(sr: *mut CStreamReader, off: u64, len: usize, scratch: *mut c_void) -> *const c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sr_init(
    sr: *mut CStreamReader,
    index: *mut c_void,
    extents: *const CExtent,
    nextents: c_int,
    gen_id: u64,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sr_prefetch_multi(ranges: *const CMultiRange, n: c_int) -> u64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_store_init_meta(wt: *mut c_void, opts: *const c_void, hash: u32, cfg: *const c_char);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sw_begin(wt: *mut c_void, gen_id: u64) -> *mut CStreamWriter;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sw_begin_emit(emit: CWriteBytesFn, arg: *mut c_void) -> *mut CStreamWriter;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sw_begin_spool(spool: *mut c_void) -> *mut CStreamWriter;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sw_finish(sw: *mut CStreamWriter, nextents: *mut c_int) -> *mut CExtent;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sw_write(sw: *mut CStreamWriter, data: *const c_void, len: usize);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_abort(wt: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_begin(index: *mut c_void, mode: c_int) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_bm25_f21(wt: *const c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_bulk_pages(wt: *mut c_void, bytes: usize);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_charge(wt: *mut c_void, pages: u64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_expect(wt: *mut c_void, bytes: u64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_finish(wt: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_index(wt: *const c_void) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_wt_pace_worker(wt: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_explain_index(es: *mut c_void, indexoid: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_col_is_index(idx: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
rs_unsafe fn sift_db_has_extension() -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_subxact_must_rethrow(e: *const c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_subxact_rethrow(e: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_analyzer_config_lookup_index(indexoid: u32, cfg: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_facet_recheck_verify(
    arg: *mut c_void,
    tid: *mut c_void,
    want_doc: bool,
    doc: *mut *mut c_void,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_inspect_expect(relid: u32, want: *const c_char, use_fn: *const c_char);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_check_maintain(relid: u32);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_par_end(ldr: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_par_enter(concurrent: bool) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_par_launch(
    ldr: *mut c_void,
    what: *const c_char,
    index: *mut c_void,
    nworkers: c_int,
    phase: *mut CParMember,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_par_setup(
    ldr: *mut c_void,
    worker: *const c_char,
    nworkers: c_int,
    shared_size: usize,
    parts_size: usize,
    snapshot: *mut c_void,
) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_par_stop(ldr: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_par_wait(ldr: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_par_worker_end(w: *mut c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_worker_ok(index: *mut c_void, job: c_int, start: i64);
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_budget_bytes(cls: i32, nparticipants: i32, noperators: i32) -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_mem_init_sub(
    t: *mut CMemTracker,
    name: *const c_char,
    cx: *mut c_void,
    owns_cx: bool,
    slice_bytes: usize,
);
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_maint_kb() -> i32;
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_par_budget(cls: i32, nparticipants: i32, noperators: i32) -> usize;
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_sort_kb(want_kb: i32) -> i32;
#[cfg(feature = "host-pg")]
c_safe fn sift_mem_trim_if_free(min_free_bytes: usize);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_log_maint(index: *mut c_void, what: *const c_char, start: i64, docs: i64, bytes: i64);
#[cfg(feature = "host-pg")]
c_safe fn sift_par_divisor(nworkers: i32) -> f64;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_progress_build(rel: *mut c_void, index: *mut c_void, phase: *const c_char);
#[cfg(feature = "host-pg")]
c_safe fn sift_progress_build_count(done: u64, total: u64);
#[cfg(feature = "host-pg")]
c_safe fn sift_progress_build_end();
#[cfg(feature = "host-pg")]
c_safe fn sift_progress_build_mem(mem_bytes: u64, mem_budget: u64, spills: u64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_progress_build_phase(phase: *const c_char, total: u64);
#[cfg(feature = "host-pg")]
c_safe fn sift_progress_build_rows(rows: u32);
#[cfg(feature = "host-pg")]
c_safe fn sift_progress_checkpoint();
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sr_release(sr_ptr: *mut CStreamReader);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sr_unlock(sr: *mut CStreamReader);
#[cfg(feature = "testing")]
c_unsafe fn sift_mem_assert_within(t_ptr: *mut c_void);
#[cfg(feature = "testing")]
c_unsafe fn sift_memtrack_note(t_ptr: *mut c_void, used: usize);
#[cfg(feature = "host-pg")]
c_safe fn sift_job_name(job: i32) -> *const c_char;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_sw_tell(sw: *const CStreamWriter) -> u64;
#[cfg(feature = "host-pg")]
c_safe fn sift_store_ops_any() -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_end(v: *mut CSiftVis);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_begin(
    v: *mut CSiftVis,
    heap: *mut c_void,
    snapshot: *mut c_void,
    index: *mut c_void,
    dir_version: u32,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_fetch(v: *mut CSiftVis, tid: *mut c_void, slot: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_filter_page(v: *mut CSiftVis, blk: u32, offmask: *mut u64) -> c_int;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_vis_sb_mask(v: *mut CSiftVis, sb: u32, pagemask: *mut u64);
#[cfg(feature = "host-pg")]
c_unsafe fn maint_lock_mode(index: *mut c_void, wait: bool, mode: c_int) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn maint_unlock_mode(index: *mut c_void, mode: c_int);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_register_worker(index: *mut c_void, kind: u32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_replace(
    index: *mut c_void,
    wt: *mut c_void,
    old: *const u64,
    nold: c_int,
    neu: *const CSiftSegEntry,
    release: *mut CSiftExtent,
    nrelease: c_int,
    what: *const c_char,
    start: i64,
    docs: i64,
);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_request_worker(index: *mut c_void, kind: u32) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_worker_stay(indexoid: u32, start: i64, step: *const c_void);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_try_open_index(indexoid: u32, lock: c_int) -> *mut c_void;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_maint_worker_options(rel: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
c_safe fn sift_pacer_note_foreground(usecs: i64);
#[cfg(feature = "host-pg")]
c_unsafe fn sift_snap_vis_bytes(snap: *const c_void) -> usize;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_snap_vis_copy(snap: *const c_void, xids: *mut u32) -> SiftSnapVisKey;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_snap_vis_equal(k: *const SiftSnapVisKey, snap: *const c_void) -> bool;
c_unsafe fn sift_sw_write_spool(sw: *mut c_void, sp: *mut c_void);
c_unsafe fn sift_wt_write_seghdr(
    wt: *mut c_void,
    h: *const c_void,
    ext: *const c_void,
    n: u32,
    extra: *const c_void,
    extralen: u32,
) -> u32;
#[cfg(feature = "host-pg")]
c_safe fn sift_agg_join_paths(
    root: *mut c_void,
    joinrel: *mut c_void,
    outerrel: *mut c_void,
    innerrel: *mut c_void,
    jointype: c_int,
    extra: *mut c_void,
);
#[cfg(feature = "host-pg")]
c_safe fn sift_agg_materialize_inner(
    root: *mut c_void,
    joinrel: *mut c_void,
    outerrel: *mut c_void,
    innerrel: *mut c_void,
    jointype: c_int,
    extra: *mut c_void,
);
#[cfg(feature = "host-pg")]
c_safe fn sift_agg_rels_have_index(root: *mut c_void, relids: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
c_safe fn sift_query_touches_sift(root: *mut c_void) -> bool;
#[cfg(feature = "host-pg")]
c_unsafe fn sift_agg_unnest_apply_rel(root: *mut c_void, rel: *mut c_void, rte_ptr: *mut c_void);
}

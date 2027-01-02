//! Port of `postgres/am/col/jitter.c` to Rust (`sift-ffi::f1_jitter`).

mod maint_leaves;
mod scan_leaves;

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicPtr, AtomicU8, AtomicU32, AtomicU64, Ordering};
use sift_abi::handles::{SiftAggBq, SiftAggInput, SiftAggSource, SiftAggVexpr, SiftF1Scan, SiftF1UnitSink};
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::sys::pg;
use sift_pg_col::host::types::{CCacheKind, SiftScopeFillHeadC};
use sift_pg_f1::abi::bm::SiftConnStampC;
use sift_pg_f1::abi::src::SiftF1SrcC;
use sift_pg_f1::abi::ws::{SiftF1RangeC, SiftF1ScanC};
use sift_pg_f1::leaf::ops_vtables::{f1_hybrid_ops, f1_order_ops, f1_preagg_ops, sift_f1_scope_ops};
use sift_pg_f1::leaf::reader_vtables::{
    sift_b3_f1_leaf_holds, sift_b3_f1_owns_rel, sift_b3_f1_schema, sift_b3_f1_stats,
};
use sift_pg_f1::leaf::rollup_callbacks::{sift_rs_b3_cb_u64, sift_rs_b3_cb_void};
use sift_pg_f1::leaf::segment_callbacks::{sift_rs_b1_cb_u64, sift_rs_b1_cb_void};
use sift_pg_f1::leaf::segment_exports::sift_col_dict_full;
use sift_pg_f1::leaf::write_buffer_exports::{sift_f1_dict_ops, sift_f1_par_ops, sift_f1_zone_ops};
use sift_pg_f1::scan::gmem::{sift_rs_gkept_evict_pick, sift_rs_gkept_oldest};
use sift_pg_f1::scope::fill::{sift_rs_scope_hook_journals, sift_rs_scope_hook_stamp};
use sift_pg_f1::seg::dead::{sift_rs_dead_evict_all, sift_rs_dead_evict_one, sift_rs_dead_oldest};
use sift_pg_f1::seg::unitbuf::{sift_rs_unit_spare_evict_one, sift_rs_unit_spare_oldest};
use sift_pg_f1::store::eng_tbl::{sift_f1_card_leaf, sift_f1_card_view};
use sift_pg_f1::store::page_edit::sift_f1_delta_ops;
use sift_pg_f1::store_run::batch::sift_rs_f1_next;
use sift_pg_f1::store_run::open::{sift_rs_f1_open, sift_rs_f1_source_open};
use sift_pg_f1::store_run::par::F1ParScanC;
use sift_pg_f1::store_run::zone::sift_f1_spec_scan;
use sift_pg_f1::wbuf::arena::ops::arena_rebuild_release_cb;
use sift_pg_f1::wbuf::batches::cache::{sets_cache_evict, sets_cache_oldest};
use sift_pg_f1::wbuf::core_wbuf::wbuf_put_piece;
use sift_pg_f1::wbuf::lookup::{lookup_cache_evict, lookup_cache_oldest};
use sift_pg_f2_agg::ops_vtables::f1_jsonb_ops;
use sift_pg_runtime::crt::cachebudget_ops::sift_cache_delete_context;
use sift_pg_runtime::crt::errctx_extlock::{CErrCtx, sift_errctx_pop, sift_errctx_push};
use sift_pg_runtime::csys::store::CStoreOps;
use sift_pg_runtime::csys::vis_entry::{
    sift_vis_filter_page, sift_vis_sb_mask, sift_vis_stream_begin, sift_vis_stream_end,
};

#[repr(transparent)]
pub(super) struct SyncWrap<T>(pub T);
// SAFETY: PostgreSQL backend-only static descriptor tables are immutable after init.
unsafe impl<T> Sync for SyncWrap<T> {}

pub(super) const ARENA_NAME: &CStr = c"sift_col_wbuf_arena_4";
pub(super) const ARENA_SLOTS: i64 = 256;
pub(super) const SIFT_WBUFPAGE_SPANS: u16 = 0x0002;
pub(super) const SIFT_PAGE_DATA_OFFSET: usize = 24;
pub(super) const SIFT_PT_WBUFDATA: u32 = 7;
pub(super) const SIFT_SEG_ROOTS: u16 = 4;
pub(super) const SIFT_PAGG_DEF_GROUPS: u64 = 256;
pub(super) const SIFT_WK_COL_ROLLUP: c_int = 5;
pub(super) const SIFT_WAIT_ARENA: u32 = 1;
pub(super) const SIFT_COLO_NOACL: u32 = 8;
pub(super) const SIFT_FORMAT_MAJOR: u16 = 1;
pub(super) const SIFT_BUF_LOCK_SHARE: c_int = 1;
pub(super) const ACCESS_SHARE_LOCK: c_int = 1;
pub(super) const HEAP_TABLE_AM_OID: u32 = 2;
pub(super) const RLS_ENABLED: c_int = 1;
pub(super) const SIZEOF_HEAP_TUPLE_HEADER: u32 = 24;
pub(super) const HEAP_XMIN_COMMITTED: u16 = 0x0100;
pub(super) const HEAP_XMIN_INVALID: u16 = 0x0200;
pub(super) const HEAP_XMIN_FROZEN: u16 = HEAP_XMIN_COMMITTED | HEAP_XMIN_INVALID;
pub(super) const INDEX_MAX_KEYS: usize = 32;

// Exported C globals formerly defined in `postgres/am/col/jitter.c`.
#[unsafe(no_mangle)]
pub static sift_col_hf_taken: AtomicI64 = AtomicI64::new(0);
#[unsafe(no_mangle)]
pub static sift_col_hf_asked: AtomicI64 = AtomicI64::new(0);
#[unsafe(no_mangle)]
pub static sift_col_segments_opened: AtomicI64 = AtomicI64::new(0);
#[unsafe(no_mangle)]
pub static sift_col_wbuf_ref: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_col_wbuf_key_range: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_col_probe_dead: AtomicI64 = AtomicI64::new(0);

#[unsafe(no_mangle)]
pub static sift_gprobe_ok: AtomicPtr<u8> = AtomicPtr::new(ptr::null_mut());
#[unsafe(no_mangle)]
pub static sift_gprobe_open: AtomicPtr<u8> = AtomicPtr::new(ptr::null_mut());
#[unsafe(no_mangle)]
pub static sift_gprobe_close: AtomicPtr<u8> = AtomicPtr::new(ptr::null_mut());
#[unsafe(no_mangle)]
pub static sift_gprobe_key: AtomicPtr<u8> = AtomicPtr::new(ptr::null_mut());

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_no_heapfree: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_hf_ignore_tombs: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_hf_ignore_stamp: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_paranoid: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_open_all: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_gkept_fail: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_read_fail: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_jitter_us: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_open_gate: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_rollup_panic: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_refresh_sleep_ms: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_cwbuf_fail_grow: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_wbuf_key_leaf: AtomicI32 = AtomicI32::new(-2);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_col_vet_offsets: AtomicI64 = AtomicI64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_col_mem_encodes: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_col_gkept_stat: [AtomicU64; 4] =
    [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_cut_probes: AtomicI64 = AtomicI64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_loose_inputs: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_merge_eager: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_scope_sample_blocks: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_col_gdead_stat: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_seg_flip_at: AtomicU64 = AtomicU64::new(u64::MAX);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_seg_flip_mask: AtomicU8 = AtomicU8::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_col_gorder_decoded: AtomicI64 = AtomicI64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_col_gorder_answered: AtomicI64 = AtomicI64::new(0);

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_jitter() {
    let us = sift_test_col_jitter_us.load(Ordering::Relaxed);
    if us > 0 {
        // SAFETY: `pg_global_prng_state` and `pg_usleep` are live PG server symbols.
        unsafe {
            let delay = pg::pg_prng_uint64_range(&raw mut pg::pg_global_prng_state, 0, us as u64);
            pg::pg_usleep(delay as i64);
        }
    }
}

pub(super) static ROLLUP_SHARED: AtomicPtr<u8> = AtomicPtr::new(ptr::null_mut());
pub(super) static ARENA_FAILED_PG: AtomicBool = AtomicBool::new(false);
pub(super) static WRITTEN_RING_COUNT: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" {
    pub(super) static sift_f1_conn_ops: u8;
    pub(super) fn sift_col_make_row(
        r: *mut u8,
        tid: *const u8,
        values: *const usize,
        isnull: *const bool,
        row: *mut u8,
        mcxt: *mut HostMemCtx,
    );
    pub(super) fn sift_pg_raise_status(frame: *mut c_void, st: SiftStatus, err: *const SiftErrBuf) -> !;
    #[cfg(feature = "testing")]
    pub(super) static sift_test_no_roots: bool;
}
#[cfg(feature = "testing")]
unsafe extern "C-unwind" {
    pub(super) fn sift_test_hold(key: i64);
}

#[repr(C)]
pub(super) struct F1Morsel {
    pub s: *const F1ParScanC<'static>,
    pub range: SiftF1RangeC,
    pub cube: *const SiftF1UnitSink,
}

#[repr(C)]
pub(super) struct F1Open {
    pub cx: *mut HostMemCtx,
    pub snap: *mut HostSnap,
    pub scan: *const SiftF1ScanC,
    pub cube: *const SiftF1UnitSink,
}

#[repr(C)]
pub(super) struct B3ArenaHead {
    pub mutex: u8,
    pub rebuilt: pg::ConditionVariable,
}

#[repr(C)]
pub(super) struct B3RefFetchEnv {
    pub tmp: *mut HostMemCtx,
    pub old: *mut HostMemCtx,
    pub rowcxt: *mut HostMemCtx,
    pub heap: pg::Relation,
    pub rel: *mut sift_pg_col::am::index_options::CSiftColRel,
    pub info: *mut pg::IndexInfo,
    pub estate: *mut pg::EState,
    pub ec: *mut pg::ExprContext,
    pub slot: *mut pg::TupleTableSlot,
    pub fetch: *mut pg::IndexFetchTableData,
    pub nblocks: pg::BlockNumber,
}

#[repr(C)]
pub(super) struct SiftSrcDictRaw {
    pub id: *const u8,
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub order: *const u32,
    pub octx: *mut u8,
    pub get: Option<unsafe extern "C" fn(*const u8, u32, *mut u32, *mut c_char) -> *const c_char>,
    pub gctx: *const u8,
}

#[repr(C)]
pub(super) struct SiftColDictRaw {
    pub id: u64,
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub order: *const u32,
    pub octx: *mut u8,
    pub get: Option<unsafe extern "C" fn(*const u8, u32, *mut u32, *mut c_char) -> *const c_char>,
    pub gctx: *const u8,
}

#[repr(C)]
pub(super) struct SiftStoreQualsRaw {
    pub clauses: *mut sift_abi::PgList,
    pub estate: *mut sift_abi::PgExecutorState,
}

#[repr(C)]
pub(super) struct SiftDirSnapshotRaw {
    pub meta: [u8; 704],
    pub nsegs: c_int,
}

pub(super) fn seg_roots_now() -> u16 {
    #[cfg(feature = "testing")]
    if unsafe { sift_test_no_roots } {
        return 0;
    }
    SIFT_SEG_ROOTS
}

pub(super) fn raise_pg_err(code: c_int, msg: &CStr, detail: Option<&CStr>, hint: Option<&CStr>) -> ! {
    // SAFETY: PostgreSQL error reporting path; never returns.
    unsafe {
        if pg::errstart(pg::ERROR, ptr::null()) {
            pg::errcode(code);
            pg::errmsg_internal(c"%s".as_ptr(), msg.as_ptr());
            if let Some(d) = detail {
                pg::errdetail(c"%s".as_ptr(), d.as_ptr());
            }
            if let Some(h) = hint {
                pg::errhint(c"%s".as_ptr(), h.as_ptr());
            }
            pg::errfinish(ptr::null(), 0, ptr::null());
        }
        core::hint::unreachable_unchecked()
    }
}

pub(super) fn raise_damage_index(rel: pg::Relation, msg: &CStr, detail: Option<&CStr>, hint: Option<&CStr>) -> ! {
    let _ = rel;
    raise_pg_err(pg::ERRCODE_DATA_CORRUPTED, msg, detail, hint)
}

pub(super) unsafe extern "C" fn r3_dict_full(gctx: *const u8, self_dict: *mut SiftSrcDictRaw) {
    // SAFETY: caller passes live gctx and SiftSrcDict pointer.
    unsafe {
        let mut d = SiftColDictRaw {
            id: (*self_dict).id.addr() as u64,
            n: 0,
            off: ptr::null(),
            bytes: ptr::null(),
            order: ptr::null(),
            octx: ptr::null_mut(),
            get: None,
            gctx: ptr::null(),
        };
        sift_col_dict_full(
            gctx.cast::<sift_pg_col::host::types::DictLookup<'_>>().as_ref(),
            (&raw mut d).cast::<sift_pg_col::host::types::SiftColDictC>().as_mut(),
        );
        (*self_dict).n = d.n;
        (*self_dict).off = d.off;
        (*self_dict).bytes = d.bytes;
        (*self_dict).order = d.order;
        (*self_dict).octx = d.octx;
    }
}

unsafe extern "C" fn gkept_cb_oldest(_ctx: *mut c_void) -> u64 {
    sift_rs_gkept_oldest()
}

unsafe extern "C" fn gkept_cb_evict(_ctx: *mut c_void) -> bool {
    let mut evicted = false;
    let cx = sift_rs_gkept_evict_pick(&mut evicted);
    if !cx.is_null() {
        // SAFETY: `cx` is a live cache context owned by gkept.
        unsafe { sift_cache_delete_context(cx) };
    }
    evicted
}

unsafe extern "C" fn wbuf_lookup_oldest_cb(ctx: *mut c_void) -> u64 {
    lookup_cache_oldest(ptr::NonNull::new(ctx))
}

unsafe extern "C" fn wbuf_lookup_evict_cb(ctx: *mut c_void) -> bool {
    lookup_cache_evict(ptr::NonNull::new(ctx))
}

unsafe extern "C" fn wbuf_sets_oldest_cb(ctx: *mut c_void) -> u64 {
    sets_cache_oldest(ptr::NonNull::new(ctx))
}

unsafe extern "C" fn wbuf_sets_evict_cb(ctx: *mut c_void) -> bool {
    sets_cache_evict(ptr::NonNull::new(ctx))
}

pub(super) static R3_GKEPT_KIND: SyncWrap<CCacheKind> = SyncWrap(CCacheKind {
    name: c"col_wbuf_orders".as_ptr(),
    ctx: ptr::null_mut(),
    oldest: Some(gkept_cb_oldest),
    evict_one: Some(gkept_cb_evict),
    evict_all: None,
    bytes: None,
    counts: ptr::null_mut(),
});

pub(super) static WBUF_LOOKUP_KIND: SyncWrap<CCacheKind> = SyncWrap(CCacheKind {
    name: c"col_wbuf_lookup".as_ptr(),
    ctx: ptr::null_mut(),
    oldest: Some(wbuf_lookup_oldest_cb),
    evict_one: Some(wbuf_lookup_evict_cb),
    evict_all: None,
    bytes: None,
    counts: ptr::null_mut(),
});

pub(super) static WBUF_SETS_KIND: SyncWrap<CCacheKind> = SyncWrap(CCacheKind {
    name: c"col_wbuf_batches".as_ptr(),
    ctx: ptr::null_mut(),
    oldest: Some(wbuf_sets_oldest_cb),
    evict_one: Some(wbuf_sets_evict_cb),
    evict_all: None,
    bytes: None,
    counts: ptr::null_mut(),
});

unsafe extern "C" fn r3_unit_spare_oldest_cb(_x: *mut c_void) -> u64 {
    sift_rs_unit_spare_oldest()
}

unsafe extern "C" fn r3_unit_spare_evict_cb(_x: *mut c_void) -> bool {
    sift_rs_unit_spare_evict_one()
}

pub(super) static R3_UNIT_SPARE_KIND: SyncWrap<CCacheKind> = SyncWrap(CCacheKind {
    name: c"col_unit_spare".as_ptr(),
    ctx: ptr::null_mut(),
    oldest: Some(r3_unit_spare_oldest_cb),
    evict_one: Some(r3_unit_spare_evict_cb),
    evict_all: None,
    bytes: None,
    counts: ptr::null_mut(),
});

unsafe extern "C" fn r3_dead_oldest_cb(_x: *mut c_void) -> u64 {
    sift_rs_dead_oldest()
}

unsafe extern "C" fn r3_dead_evict_one_cb(_x: *mut c_void) -> bool {
    sift_rs_dead_evict_one()
}

unsafe extern "C" fn r3_dead_evict_all_cb(_x: *mut c_void) {
    sift_rs_dead_evict_all();
}

pub(super) static R3_DEAD_KIND: SyncWrap<CCacheKind> = SyncWrap(CCacheKind {
    name: c"col_dead_cxt".as_ptr(),
    ctx: ptr::null_mut(),
    oldest: Some(r3_dead_oldest_cb),
    evict_one: Some(r3_dead_evict_one_cb),
    evict_all: Some(r3_dead_evict_all_cb),
    bytes: None,
    counts: ptr::null_mut(),
});

pub(super) unsafe extern "C" fn vis_sb_mask(arg: *mut u8, sb: u32, pm: *mut u64) {
    // SAFETY: delegates to `sift_vis_sb_mask`.
    unsafe { sift_vis_sb_mask(arg.cast(), sb, pm) };
}

pub(super) unsafe extern "C" fn vis_filter_page(arg: *mut u8, blk: u32, om: *mut u64) -> c_int {
    // SAFETY: delegates to `sift_vis_filter_page`.
    unsafe { sift_vis_filter_page(arg.cast(), blk, om) }
}

pub(super) unsafe extern "C" fn vis_stream(
    arg: *mut u8,
    next: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    nextarg: *mut u8,
    whole: bool,
) {
    // SAFETY: delegates to `sift_vis_stream_begin` / `sift_vis_stream_end`.
    unsafe {
        if let Some(f) = next {
            sift_vis_stream_begin(arg.cast(), f, nextarg.cast(), whole);
        } else {
            sift_vis_stream_end(arg.cast());
        }
    }
}

pub(super) unsafe extern "C" fn vis_counters(arg: *mut u8, hp: *mut i64) {
    // SAFETY: `arg` is a live `CSiftVis` pointer.
    unsafe {
        let v = &mut *arg.cast::<sift_pg_runtime::csys::vis::CSiftVis>();
        *hp = v.heap_pages;
        v.heap_pages = 0;
    }
}

pub(super) unsafe extern "C" fn open_morsel_cb(
    arg: *mut u8,
    inp: *const SiftAggInput,
    quals: *const SiftAggVexpr,
    texts: *const SiftAggBq,
) -> *mut SiftAggSource {
    // SAFETY: `arg` is a live `F1Morsel` pointer.
    unsafe {
        let m = &*arg.cast::<F1Morsel>();
        let s = &*m.s;
        let mut scan = s.key_scan;
        scan.range = (&raw const m.range).cast();
        scan.texts = texts.cast();
        scan.cube = m.cube.cast();
        scan = sift_f1_spec_scan(Some(&scan), &*(s.spec as *const _ as *const sift_abi::handles::SiftAggSpec));
        sift_f1_source_open(
            s.cx.as_ptr(),
            s.snap.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()),
            inp,
            quals,
            (&raw const scan).cast(),
        )
    }
}

pub(super) unsafe extern "C" fn open_zone_cb(
    arg: *mut u8,
    inp: *const SiftAggInput,
    quals: *const SiftAggVexpr,
    texts: *const SiftAggBq,
) -> *mut SiftAggSource {
    // SAFETY: `arg` is a live `F1Open` pointer.
    unsafe {
        let o = &*arg.cast::<F1Open>();
        let mut scan = if !o.scan.is_null() { *o.scan } else { sift_pg_base::zero::FromZeros::new_zeroed() };
        scan.cube = o.cube.cast();
        scan.texts = texts.cast();
        sift_f1_source_open(o.cx, o.snap, inp, quals, (&raw const scan).cast())
    }
}

pub(super) unsafe extern "C" fn rollup_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: `ptr` begins with `slock_t` (a single zero-initialized byte).
    unsafe {
        sift_rs_b3_cb_void(10, PgRef::from_raw(ptr), None, None, 0, 0);
        *ptr.cast::<u8>() = 0;
    }
}

pub(super) unsafe extern "C" fn worker_exit_cb(code: c_int, arg: usize) {
    sift_rs_b3_cb_void(4, None, None, None, code as i64 as u64, arg as u32 as u64);
}

pub(super) unsafe extern "C" fn or_ovf_cb(
    _m: *mut sift_abi::handles::SiftMetaPageData,
    d: *mut sift_abi::handles::SiftDirectoryData,
    _e: *mut c_void,
    arg: *mut c_void,
) {
    // SAFETY: `d` and `arg` are live directory/arg pointers.
    unsafe { sift_rs_b3_cb_void(6, PgRef::from_raw(d.cast()), PgRef::from_raw(arg), None, 0, 0) };
}

pub(super) unsafe extern "C" fn set_ref_cb(
    _m: *mut sift_abi::handles::SiftMetaPageData,
    d: *mut sift_abi::handles::SiftDirectoryData,
    _e: *mut c_void,
    arg: *mut c_void,
) {
    // SAFETY: `d` and `arg` are live directory/arg pointers.
    unsafe { sift_rs_b3_cb_void(7, PgRef::from_raw(d.cast()), PgRef::from_raw(arg), None, 0, 0) };
}

pub(super) unsafe extern "C" fn fill_piece_cb(cp: *mut u8, _np: *mut u8, _hp: *mut u8, arg: *mut c_void) {
    // SAFETY: `cp` is a live lane page and `arg` is a single piece pointer.
    unsafe {
        wbuf_put_piece(cp, arg, 1);
        let flags = cp.add(SIFT_PAGE_DATA_OFFSET + 6).cast::<u16>();
        *flags |= SIFT_WBUFPAGE_SPANS;
    }
}

pub(super) unsafe extern "C" fn has_rows_cb(
    index: *mut HostRel,
    entry: *const sift_pg_base::abi::engine::CSiftSegEntry,
) -> bool {
    // SAFETY: `index` and `entry` are live pointers.
    unsafe {
        sift_rs_b3_cb_u64(8, PgRef::from_raw(index.cast()), PgRef::from_raw(entry.cast_mut().cast()), None, 1, 0) != 0
    }
}

pub(super) unsafe extern "C" fn quarter_unit_cb(
    index: *mut HostRel,
    entry: *const sift_pg_base::abi::engine::CSiftSegEntry,
) -> bool {
    // SAFETY: `index` and `entry` are live pointers.
    unsafe {
        sift_rs_b3_cb_u64(8, PgRef::from_raw(index.cast()), PgRef::from_raw(entry.cast_mut().cast()), None, 0, 0) != 0
    }
}

pub(super) unsafe extern "C" fn arena_init_cb(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: `ptr` points to `B3ArenaHead`.
    unsafe {
        sift_rs_b3_cb_void(9, PgRef::from_raw(ptr), None, None, ARENA_SLOTS as u64, 0);
        let head = &mut *ptr.cast::<B3ArenaHead>();
        head.mutex = 0;
        pg::ConditionVariableInit(&raw mut head.rebuilt);
    }
}

pub(super) unsafe extern "C" fn seg_init_cb(_ptr: *mut c_void, _arg: *mut c_void) {}

pub(super) unsafe extern "C" fn arena_exit_cb(_code: c_int, _arg: usize) {
    arena_rebuild_release_cb();
}

pub(super) unsafe extern "C" fn r3_hook_batch(h: *mut u8, v: *mut u8) {
    // SAFETY: `h` is a `SiftScopeFillHeadC` with a live `conn` (`SiftColFillC`) callback.
    unsafe {
        let head = &*h.cast::<SiftScopeFillHeadC>();
        let conn = &*head.conn.cast::<sift_pg_col::host::types::SiftColFillC>();
        if let Some(batch) = conn.batch {
            batch(head.conn.cast(), v.cast());
        }
    }
}

pub(super) unsafe extern "C" fn r3_hook_stamp(h: *const u8, i: c_int) -> SiftConnStampC {
    // SAFETY: `h` is a `SiftScopeFillHeadC` with a live `conn` (`SiftColFillC`) callback.
    unsafe {
        let head = &*h.cast::<SiftScopeFillHeadC>();
        let conn = &*head.conn.cast::<sift_pg_col::host::types::SiftColFillC>();
        if let Some(stamp) = conn.stamp {
            let st = stamp(head.conn.cast(), i);
            core::ptr::read((&raw const st).cast())
        } else {
            SiftConnStampC::default()
        }
    }
}

pub(super) unsafe extern "C" fn r3_hook_scope_journals(h: *const u8, s: c_int) -> c_int {
    // SAFETY: `h` is a live `SiftScopeFillHeadC`.
    unsafe { sift_rs_scope_hook_journals(&*h.cast(), s) }
}

pub(super) unsafe extern "C" fn r3_hook_scope_stamp(h: *const u8, s: c_int, j: c_int) -> SiftConnStampC {
    // SAFETY: `h` is a live `SiftScopeFillHeadC`.
    unsafe { sift_rs_scope_hook_stamp(&*h.cast(), s, j) }
}

pub(super) unsafe extern "C" fn r3_hook_end(h: *mut u8) {
    // SAFETY: `h` is a live `SiftScopeFillHeadC`.
    unsafe {
        let head = &*h.cast::<SiftScopeFillHeadC>();
        sift_rs_b1_cb_void(0, PgRef::from_raw(h.cast()), PgRef::from_raw(head.conn.cast()), 0, 0, 0);
    }
}

pub(super) unsafe extern "C" fn r3_unit_view_fill(s: *mut u8, u: u32, o: u32, l: u32) {
    // SAFETY: `s` is a live unit view pointer.
    unsafe { sift_rs_b1_cb_void(3, PgRef::from_raw(s.cast()), None, u, o, l) };
}

pub(super) unsafe extern "C" fn r3_dict_load(s: *mut c_void, c: c_int, mc: *mut HostMemCtx) -> *mut c_void {
    // SAFETY: `s` and `mc` are live pointers.
    unsafe {
        ptr::with_exposed_provenance_mut(sift_rs_b1_cb_u64(
            0,
            PgRef::from_raw(s),
            PgRef::from_raw(mc.cast()),
            i64::from(c),
            0,
            None,
        ) as usize)
    }
}

pub(super) unsafe extern "C" fn r3_look_find(l: *const u8, s: *const c_char, n: u32) -> i64 {
    // SAFETY: `l` and `s` are live pointers.
    unsafe {
        sift_rs_b1_cb_u64(
            1,
            PgRef::from_raw(l.cast_mut().cast()),
            PgRef::from_raw(s.cast_mut().cast()),
            0,
            u64::from(n),
            None,
        ) as i64
    }
}

pub(super) unsafe extern "C" fn r3_look_match(l: *const u8, op: c_int, c: *const u8, nv: c_int, lut: *mut u64) -> u32 {
    // SAFETY: `l`, `c`, `lut` are live pointers.
    unsafe {
        sift_rs_b1_cb_u64(
            2,
            PgRef::from_raw(l.cast_mut().cast()),
            PgRef::from_raw(c.cast_mut().cast()),
            i64::from(op),
            nv as u32 as u64,
            PgRef::from_raw(lut.cast()),
        ) as u32
    }
}

pub(super) unsafe extern "C" fn r3_look_match_blocks(
    l: *const u8,
    op: c_int,
    c: *const u8,
    nv: c_int,
    lut: *mut u64,
) -> u32 {
    // SAFETY: `l`, `c`, `lut` are live pointers.
    unsafe {
        sift_rs_b1_cb_u64(
            3,
            PgRef::from_raw(l.cast_mut().cast()),
            PgRef::from_raw(c.cast_mut().cast()),
            i64::from(op),
            nv as u32 as u64,
            PgRef::from_raw(lut.cast()),
        ) as u32
    }
}

pub(super) unsafe extern "C" fn r3_look_str(l: *const u8, c: u32, n: *mut u32) -> *const c_char {
    // SAFETY: `l` and `n` are live pointers.
    unsafe {
        ptr::with_exposed_provenance(sift_rs_b1_cb_u64(
            4,
            PgRef::from_raw(l.cast_mut().cast()),
            None,
            0,
            u64::from(c),
            PgRef::from_raw(n.cast()),
        ) as usize)
    }
}

pub(super) unsafe extern "C" fn r3_lazy_get(g: *const u8, c: u32, n: *mut u32, b: *mut c_char) -> *const c_char {
    // SAFETY: `g`, `b`, `n` are live pointers.
    unsafe {
        ptr::with_exposed_provenance(sift_rs_b1_cb_u64(
            5,
            PgRef::from_raw(g.cast_mut().cast()),
            PgRef::from_raw(b.cast()),
            0,
            u64::from(c),
            PgRef::from_raw(n.cast()),
        ) as usize)
    }
}

pub(super) unsafe extern "C" fn r3_probe_ok(s: *mut u8, g: *mut u8, c: c_int) -> bool {
    // SAFETY: `s` and `g` are live pointers.
    unsafe { sift_rs_b1_cb_u64(6, PgRef::from_raw(s.cast()), PgRef::from_raw(g.cast()), i64::from(c), 0, None) != 0 }
}

pub(super) unsafe extern "C" fn r3_probe_open(s: *mut u8, g: *mut u8, c: c_int) -> *mut u8 {
    // SAFETY: `s` and `g` are live pointers.
    unsafe {
        ptr::with_exposed_provenance_mut(sift_rs_b1_cb_u64(
            7,
            PgRef::from_raw(s.cast()),
            PgRef::from_raw(g.cast()),
            i64::from(c),
            0,
            None,
        ) as usize)
    }
}

pub(super) unsafe extern "C" fn r3_probe_close(h: *mut u8) {
    // SAFETY: `h` is a live probe handle.
    unsafe { sift_rs_b1_cb_void(4, PgRef::from_raw(h.cast()), None, 0, 0, 0) };
}

pub(super) unsafe extern "C" fn r3_probe_key(h: *mut u8, a: u64, k: *mut i64) -> bool {
    // SAFETY: `h` and `k` are live pointers.
    unsafe { sift_rs_b1_cb_u64(8, PgRef::from_raw(h.cast()), None, 0, a, PgRef::from_raw(k.cast())) != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_source_open(
    parent: *mut HostMemCtx,
    snap: *mut HostSnap,
    inp: *const SiftAggInput,
    quals: *const SiftAggVexpr,
    scan: *const SiftF1Scan,
) -> *mut SiftAggSource {
    // SAFETY: caller passes live PG context, snapshot, input, quals, and scan pointers.
    unsafe {
        let mut r: *mut SiftAggSource = ptr::null_mut();
        let mut ctx: CErrCtx = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut eb = SiftErrBuf::uninit_header();
        let idx_oid = (*inp.cast::<sift_pg_f1::abi::src::SiftAggInputC>()).indexoid;
        sift_errctx_push(&mut ctx, idx_oid);
        let st = sift_rs_f1_source_open(
            &*parent,
            snap.as_ref(),
            &*inp,
            quals.cast::<sift_pg_agg_exec::abi::agg::CSiftAggVexpr>().as_ref(),
            scan.cast::<SiftF1ScanC>().as_ref(),
            &mut r,
            &mut eb,
        );
        if !st.is_ok() {
            sift_pg_raise_status(ptr::null_mut(), st, &eb);
        }
        sift_errctx_pop(&mut ctx);
        r
    }
}

pub(super) unsafe extern "C" fn f1_next_tramp(
    base: *mut SiftAggSource,
    out: *mut sift_abi::handles::SiftAggBatch,
) -> bool {
    // SAFETY: `base` is a live `SiftF1SrcC` and `out` is a live batch output pointer.
    unsafe {
        let mut ctx: CErrCtx = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut got = false;
        let mut eb = SiftErrBuf::uninit_header();
        let src = &*base.cast::<SiftF1SrcC<'_>>();
        sift_errctx_push(&mut ctx, src.r#in.indexoid);
        let Some(base_ref) = PgRef::from_raw(base.cast()) else {
            sift_errctx_pop(&mut ctx);
            return false;
        };
        let st = sift_rs_f1_next(base_ref, &mut *out.cast::<sift_pg_f1::abi::ws::SiftAggBatchC>(), &mut got, &mut eb);
        if !st.is_ok() {
            sift_pg_raise_status(ptr::null_mut(), st, &eb);
        }
        sift_errctx_pop(&mut ctx);
        got
    }
}

unsafe extern "C" fn f1_open_tramp(
    estate: *mut sift_abi::PgExecutorState,
    inp: *const SiftAggInput,
    quals: *const SiftAggVexpr,
    sorted: bool,
) -> *mut SiftAggSource {
    // SAFETY: caller passes live executor/input/quals pointers.
    unsafe {
        let mut r: *mut SiftAggSource = ptr::null_mut();
        let mut ctx: CErrCtx = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut eb = SiftErrBuf::uninit_header();
        let idx_oid = (*inp.cast::<sift_pg_f1::abi::src::SiftAggInputC>()).indexoid;
        sift_errctx_push(&mut ctx, idx_oid);
        let st = sift_rs_f1_open(
            &*estate,
            &*inp,
            quals.cast::<sift_pg_agg_exec::abi::agg::CSiftAggVexpr>().as_ref(),
            sorted,
            &mut r,
            &mut eb,
        );
        if !st.is_ok() {
            sift_pg_raise_status(ptr::null_mut(), st, &eb);
        }
        sift_errctx_pop(&mut ctx);
        r
    }
}

pub(super) static F1_STORE_OPS: SyncWrap<CStoreOps> = SyncWrap(CStoreOps {
    name: c"f1".as_ptr(),
    any_am: false,
    owns_rel: Some(sift_b3_f1_owns_rel),
    schema: sift_b3_f1_schema as *const c_void,
    stats: sift_b3_f1_stats as *const c_void,
    open: f1_open_tramp as *const c_void,
    leaf_holds: sift_b3_f1_leaf_holds as *const c_void,
    card_view: sift_f1_card_view as *const c_void,
    cached_open: ptr::null(),
    range_prune: ptr::null(),
    card_leaf: sift_f1_card_leaf as *const c_void,
    delta: (&raw const sift_f1_delta_ops).cast(),
    order: (&raw const f1_order_ops).cast(),
    preagg: (&raw const f1_preagg_ops).cast(),
    scope: (&raw const sift_f1_scope_ops).cast(),
    hybrid: (&raw const f1_hybrid_ops).cast(),
    gpu: false,
    zone: (&raw const sift_f1_zone_ops).cast(),
    dict: (&raw const sift_f1_dict_ops).cast(),
    par: (&raw const sift_f1_par_ops).cast(),
    jsonb: (&raw const f1_jsonb_ops).cast(),
    conn: (&raw const sift_f1_conn_ops).cast(),
});

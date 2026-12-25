//! Rust implementation of core PG entrypoint (`_PG_init`, GUC/reloption registration,
//! catalog cache, restrict writers, and flip7 leaf adapters) backed by
//! `sift_pg_core_op` in `src/host_pg/core_entry_pg.c`.

use core::cell::{RefCell, UnsafeCell};
use core::ffi::{CStr, c_char, c_int, c_long, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostMemCtx, SIFT_RS_ABI_VERSION, SiftErrBuf, SiftRsCpu, SiftStatus};

pub use super::core_entry_pg_ops_ext::*;
use super::pg_rs_call;
use crate::core_runtime::cpu_api::{CSiftCpu, sift_cpu_init, sift_cpu_register};
use crate::r3_core_ffi::cachebudget_evict::{
    sift_cache_cx_bytes, sift_cache_register, sift_cache_tick, sift_cache_used_in_xact,
};
use crate::r3_core_ffi::cachebudget_ops::{
    sift_cache_delete_context, sift_rs_r3_cache_create_context, sift_rs_r3_cache_destroy_hash,
    sift_rs_r3_cache_root_context,
};
use crate::r3_core_ffi::dispatch::{sift_dispatch_invalidate, sift_syscache_register};
use crate::r3_core_ffi::worker::sift_worker_define;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SiftCorePgReq {
    pub p: [*mut c_void; 8],
    pub u64s: [u64; 4],
    pub i64s: [i64; 4],
    pub f64s: [f64; 2],
    pub u32s: [u32; 6],
    pub i32s: [i32; 6],
    pub b: [bool; 6],
}

impl Default for SiftCorePgReq {
    #[inline]
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 8],
            u64s: [0; 4],
            i64s: [0; 4],
            f64s: [0.0; 2],
            u32s: [0; 6],
            i32s: [0; 6],
            b: [false; 6],
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CSiftCatalog {
    pub am: u32,
    pub col_am: u32,
    pub proj_am: u32,
    pub preagg_am: u32,
    pub scope_am: u32,
    pub tbl_am: u32,
    pub match_op: u32,
    pub match_func: u32,
    pub match_idx_func: u32,
    pub score_func: u32,
    pub max_score_func: u32,
    pub json_build_object_func: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CObjectAddress {
    pub class_id: u32,
    pub object_id: u32,
    pub object_sub_id: i32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftMaintOptions {
    pub vl_len_: i32,
    pub enabled: bool,
    pub _pad: [u8; 3],
    pub delay: i32,
    pub wal_rate: i32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftOptions {
    pub maintenance: CSiftMaintOptions,
    pub k1: f64,
    pub b: f64,
    pub stemmer: c_int,
    pub case_folding: bool,
    pub accent_folding: bool,
    pub accent_folding_set: bool,
    pub _pad0: u8,
    pub write_buffer_limit: c_int,
    pub mutable_limit: c_int,
    pub vacuum_segments: c_int,
    pub merge_fanin: c_int,
    pub build_segments: c_int,
    pub prefix_index: c_int,
    pub fields: c_int,
    pub analyzer: c_int,
    pub positions: bool,
    pub _pad1: [u8; 3],
    pub dead_rewrite_pct: c_int,
    pub vacuum_truncate: bool,
    pub _pad2: [u8; 3],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct PgConfigEnumEntry {
    pub name: *const c_char,
    pub val: c_int,
    pub hidden: bool,
}
unsafe impl Sync for PgConfigEnumEntry {}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct PgReloptEnumEltDef {
    pub(super) string_val: *const c_char,
    pub(super) symbol_val: c_int,
}
unsafe impl Sync for PgReloptEnumEltDef {}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct PgReloptParseElt {
    pub(super) optname: *const c_char,
    pub(super) opttype: c_int,
    pub(super) offset: c_int,
    _rest: [u8; 8],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct PgTm {
    pub(super) tm_sec: c_int,
    pub(super) tm_min: c_int,
    pub(super) tm_hour: c_int,
    pub(super) tm_mday: c_int,
    pub(super) tm_mon: c_int,
    pub(super) tm_year: c_int,
    pub(super) tm_wday: c_int,
    pub(super) tm_yday: c_int,
    pub(super) tm_isdst: c_int,
    pub(super) tm_gmtoff: c_long,
    pub(super) tm_zone: *const c_char,
}

pub(super) struct SyncCell<T>(pub(super) UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

pub(super) static CATALOG_CELL: SyncCell<CSiftCatalog> = SyncCell(UnsafeCell::new(CSiftCatalog {
    am: 0,
    col_am: 0,
    proj_am: 0,
    preagg_am: 0,
    scope_am: 0,
    tbl_am: 0,
    match_op: 0,
    match_func: 0,
    match_idx_func: 0,
    score_func: 0,
    max_score_func: 0,
    json_build_object_func: 0,
}));

pub(super) static DEFAULT_OPTS: SyncCell<CSiftOptions> = SyncCell(UnsafeCell::new(CSiftOptions {
    maintenance: CSiftMaintOptions {
        vl_len_: 0,
        enabled: true,
        _pad: [0; 3],
        delay: -1,
        wal_rate: -1,
    },
    k1: 1.2,
    b: 0.75,
    stemmer: 0,
    case_folding: true,
    accent_folding: true,
    accent_folding_set: false,
    _pad0: 0,
    write_buffer_limit: 4096,
    mutable_limit: 0,
    vacuum_segments: 2,
    merge_fanin: 4,
    build_segments: 0,
    prefix_index: 0,
    fields: 0,
    analyzer: 0,
    positions: true,
    _pad1: [0; 3],
    dead_rewrite_pct: 25,
    vacuum_truncate: true,
    _pad2: [0; 3],
}));

static FORMAT_VERSION_OPTS: [PgConfigEnumEntry; 7] = [
    PgConfigEnumEntry {
        name: c"2.0".as_ptr(),
        val: 0,
        hidden: false,
    },
    PgConfigEnumEntry {
        name: c"2.1".as_ptr(),
        val: 1,
        hidden: false,
    },
    PgConfigEnumEntry {
        name: c"2.2".as_ptr(),
        val: 2,
        hidden: false,
    },
    PgConfigEnumEntry {
        name: c"2.3".as_ptr(),
        val: 3,
        hidden: false,
    },
    PgConfigEnumEntry {
        name: c"2.4".as_ptr(),
        val: 4,
        hidden: false,
    },
    PgConfigEnumEntry {
        name: c"2.5".as_ptr(),
        val: 5,
        hidden: false,
    },
    PgConfigEnumEntry {
        name: ptr::null(),
        val: 0,
        hidden: false,
    },
];

static FORMAT_24_COMPAT_OPTS: [PgConfigEnumEntry; 3] = [
    PgConfigEnumEntry {
        name: c"base".as_ptr(),
        val: 0,
        hidden: false,
    },
    PgConfigEnumEntry {
        name: c"latest".as_ptr(),
        val: 1,
        hidden: false,
    },
    PgConfigEnumEntry {
        name: ptr::null(),
        val: 0,
        hidden: false,
    },
];

thread_local! {
    pub(super) static RELOPT_SAID: RefCell<(i64, Vec<String>)> = const { RefCell::new((0, Vec::new())) };
}

pub(crate) const PG_LOG: i32 = 15;
pub(crate) const PG_NOTICE: i32 = 18;
pub(crate) const PG_WARNING: i32 = 19;
pub(crate) const PG_ERROR: i32 = 21;
pub(crate) const ERRCODE_OBJECT_NOT_IN_PREREQ: i32 = 325;
pub(crate) const ERRCODE_INVALID_PARAM_VAL: i32 = 50856066;
pub(crate) const ERRCODE_OUT_OF_MEM: i32 = 8389;
pub(crate) const ERRCODE_INSUFFICIENT_RES: i32 = 197;
pub(crate) const ERRCODE_CONFIG_LIMIT_EXCEEDED: i32 = 16581;
pub(crate) const ERRCODE_DISK_FULL_CODE: i32 = 4293;
pub(crate) const ERRCODE_FEATURE_NOT_SUPP: i32 = 1088;
pub(crate) const ERRCODE_SERIALIZATION_FAIL: i32 = 16777220;

const PGC_SIGHUP: i32 = 2;
const PGC_SUSET: i32 = 5;
const PGC_USERSET: i32 = 6;
const GUC_UNIT_KB: i32 = 16777216;
const GUC_UNIT_MB: i32 = 67108864;
const GUC_UNIT_MS: i32 = 268435456;

unsafe extern "C" {
    pub(crate) fn sift_pg_core_op(
        op: u32,
        r: *mut SiftCorePgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) static mut sift_catalog_state: i32;
    pub(super) static mut sift_relopt_kind: u32;
    static mut sift_max_expansions: c_int;
    static mut sift_progress_notices: bool;
    static mut sift_enable_scan: bool;
    static mut sift_parallel_scan: bool;
    static mut sift_rls_scores: bool;
    static mut sift_prefetch: bool;
    static mut sift_vis_page_cache: bool;
    static mut sift_standby_conflicts: bool;
    static mut sift_async_maintenance: bool;
    static mut sift_derived_refresh_delay: c_int;
    static mut sift_derived_refresh_threshold: c_int;
    static mut sift_derived_refresh_scale_factor: f64;
    static mut sift_max_derived_workers: c_int;
    static mut sift_maintenance_work_mem: c_int;
    static mut sift_maintenance_naptime: c_int;
    static mut sift_maintenance_cost_delay: c_int;
    static mut sift_maintenance_wal_rate: c_int;
    static mut sift_vacuum_rewrite_limit: c_int;
    static mut sift_format_version: c_int;
    static mut sift_format_write_ceiling: c_int;
    static mut sift_format_24_compat: c_int;
    static sift_cpu: CSiftCpu;

    pub(super) fn sysconf(name: c_int) -> c_long;
    pub(super) fn GetCurrentStatementStartTimestamp() -> i64;
    pub(super) fn get_rel_name(relid: u32) -> *mut c_char;
    pub(super) fn get_rel_relkind(relid: u32) -> c_char;
    pub(super) fn get_rel_relam(relid: u32) -> u32;
    pub(super) fn hash_get_num_entries(h: *mut c_void) -> c_long;
    pub(super) fn pg_get_timezone_offset(tz: *const c_void, gmtoff: *mut c_long) -> bool;
    pub(super) fn pg_next_dst_boundary(
        timep: *const i64,
        before_gmtoff: *mut c_long,
        before_isdst: *mut c_int,
        boundary: *mut i64,
        after_gmtoff: *mut c_long,
        after_isdst: *mut c_int,
        tz: *const c_void,
    ) -> c_int;
    pub(super) fn j2date(jd: c_int, year: *mut c_int, month: *mut c_int, day: *mut c_int);
    pub(super) fn DetermineTimeZoneOffset(tm: *mut PgTm, tzp: *mut c_void) -> c_int;
    pub(super) fn sift_catalog_write_ok() -> bool;
    pub(super) fn sift_am_oid_is_derived(am: u32) -> bool;
    fn sift_maint_check_async(newval: *mut bool, extra: *mut *mut c_void, source: c_int) -> bool;
    fn sift_maint_assign_async(newval: bool, extra: *mut c_void);
    fn sift_maint_assign_naptime(newval: c_int, extra: *mut c_void);
    pub(super) fn sift_analyze_validate_stemmer(val: *const c_char);
    fn sift_build_guard_init();
    fn sift_dispatch_begin();
    fn sift_dispatch_end();
    fn sift_ht_simd_init();
    fn sift_quarantine_plan_init();
    fn sift_wbuf_init();
    fn sift_col_init();
    fn sift_bm25_maint_init();
    fn sift_col_maint_init();
    fn sift_cache_budget_define_gucs();
    fn sift_shm_budget_define_gucs();
    fn sift_tier_define_gucs();
    #[cfg(feature = "testing")]
    fn sift_handler_test_gucs();
    fn sift_pushdown_init();
    fn sift_ops_init();
    fn sift_worker_init();
    fn sift_maint_worker_main(arg: usize);
    fn sift_read_promote_worker_main(arg: usize);
    fn sift_col_maint_worker_main(arg: usize);
    fn sift_col_read_promote_worker_main(arg: usize);
    fn sift_col_track_worker_main(arg: usize);
    fn sift_col_rollup_worker_main(arg: usize);
    fn sift_col_track_orphans_main(arg: usize);
    fn sift_tbl_maint_worker_main(arg: usize);
    fn sift_tbl_settle_worker_main(arg: usize);
    fn sift_quarantine_main(arg: usize);
    fn sift_maint_set_stepper(f: *mut c_void);
    fn sift_maint_step(claim: *const c_void, arg: *mut c_void) -> c_int;
    fn sift_maint_drain_install();
    fn sift_maint_launcher_register();
    fn sift_planner_init();
    fn sift_hybrid_init();
    fn sift_agg_cte_init();
    fn sift_agg_order_init();
    fn sift_agg_proj_sort_plan_init();
    fn sift_f2_ord_plan_init();
    fn sift_agg_define_gucs();
    fn sift_f2_agg_format_init();
    fn sift_gpu_agg_init_gucs();
    fn sift_explain_init();
    fn sift_agg_refuse_init();
    fn sift_tbl_init();
    fn sift_mf_combine_init();
    fn sift_vm_xlog_init();
    #[cfg(feature = "testing")]
    fn sift_leak_test_init();
    #[cfg(feature = "testing")]
    fn sift_memcensus_init();
    #[cfg(feature = "testing")]
    fn sift_memtrack_define_test_gucs();
    #[cfg(feature = "testing")]
    fn sift_agg_define_test_gucs();
    #[cfg(feature = "testing")]
    fn sift_limits_init();
    #[cfg(feature = "testing")]
    pub(super) fn sift_col_test_reloptions(
        tab: *mut *const PgReloptParseElt,
        n: *mut c_int,
    ) -> *const u8;
    #[cfg(feature = "testing")]
    pub(super) fn sift_proj_test_reloptions(
        tab: *mut *const PgReloptParseElt,
        n: *mut c_int,
    ) -> *const u8;
    #[cfg(feature = "testing")]
    pub(super) fn sift_preagg_test_reloptions(
        tab: *mut *const PgReloptParseElt,
        n: *mut c_int,
    ) -> *const u8;
    #[cfg(feature = "testing")]
    pub(super) fn sift_scope_test_reloptions(
        tab: *mut *const PgReloptParseElt,
        n: *mut c_int,
    ) -> *const u8;
}

#[inline]
pub(crate) unsafe fn core_op(op: u32, r: &mut SiftCorePgReq) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_pg_core_op(op, r, eb)) };
}

#[inline]
pub(crate) unsafe fn core_op_err(
    op: u32,
    r: &mut SiftCorePgReq,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_core_op(op, r, err) }
}

pub(crate) unsafe fn core_ereport(
    level: i32,
    code: i32,
    msg: &CStr,
    hint: Option<&CStr>,
    detail: Option<&CStr>,
) {
    let mut r = SiftCorePgReq::default();
    r.i32s[0] = level;
    r.i32s[1] = code;
    r.p[0] = msg.as_ptr().cast_mut().cast();
    r.p[1] = hint.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    r.p[2] = detail.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    unsafe { core_op(15, &mut r) };
}

pub(crate) unsafe fn core_ereport_err(
    level: i32,
    code: i32,
    msg: &CStr,
    hint: Option<&CStr>,
    detail: Option<&CStr>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftCorePgReq::default();
    r.i32s[0] = level;
    r.i32s[1] = code;
    r.p[0] = msg.as_ptr().cast_mut().cast();
    r.p[1] = hint.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    r.p[2] = detail.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    unsafe { core_op_err(15, &mut r, err) }
}

pub(crate) unsafe fn core_clear_saved_err(free_it: bool) -> (i32, *mut c_void) {
    let mut r = SiftCorePgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 5;
    r.b[0] = free_it;
    let _ = unsafe { sift_pg_core_op(20, &mut r, &mut eb) };
    (r.i32s[1], r.p[1])
}

pub(crate) unsafe fn core_limits() -> [i64; 4] {
    let mut r = SiftCorePgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 6;
    let _ = unsafe { sift_pg_core_op(20, &mut r, &mut eb) };
    r.i64s
}

unsafe extern "C" fn check_maint_mem(
    kb: *mut c_int,
    _extra: *mut *mut c_void,
    _source: c_int,
) -> bool {
    unsafe { *kb == -1 || *kb >= 1024 }
}

unsafe extern "C" fn catalog_invalidate_cb(_arg: usize, _cacheid: i32, _hashvalue: u32) {
    unsafe { sift_catalog_state = 0 };
    sift_dispatch_invalidate();
}

unsafe extern "C" fn rs_cpu_rebind_cb(cpu: *const CSiftCpu) {
    if let Some(c) = unsafe { cpu.as_ref() } {
        let r = SiftRsCpu {
            flags: c.flags,
            detected: c.detected as u32,
            active: c.active as u32,
        };
        unsafe { crate::sift_rs_cpu_rebind(&r) };
    }
}

unsafe fn guc_bool(
    name: &'static CStr,
    short: &'static CStr,
    long: Option<&'static CStr>,
    var: *mut bool,
    boot: bool,
    ctx: i32,
    check: *mut c_void,
    assign: *mut c_void,
) {
    let mut r = SiftCorePgReq::default();
    r.p[0] = name.as_ptr().cast_mut().cast();
    r.p[1] = short.as_ptr().cast_mut().cast();
    r.p[2] = long.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    r.p[3] = var.cast();
    r.b[0] = boot;
    r.i32s[0] = ctx;
    r.p[4] = check;
    r.p[5] = assign;
    unsafe { core_op(0, &mut r) };
}

#[allow(clippy::too_many_arguments)]
unsafe fn guc_int(
    name: &'static CStr,
    short: &'static CStr,
    long: Option<&'static CStr>,
    var: *mut c_int,
    boot: i32,
    min: i32,
    max: i32,
    ctx: i32,
    flags: i32,
    check: *mut c_void,
    assign: *mut c_void,
) {
    let mut r = SiftCorePgReq::default();
    r.p[0] = name.as_ptr().cast_mut().cast();
    r.p[1] = short.as_ptr().cast_mut().cast();
    r.p[2] = long.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    r.p[3] = var.cast();
    r.i32s = [boot, min, max, ctx, flags, 0];
    r.p[4] = check;
    r.p[5] = assign;
    unsafe { core_op(1, &mut r) };
}

pub(crate) unsafe fn guc_enum(
    name: &'static CStr,
    short: &'static CStr,
    long: Option<&'static CStr>,
    var: *mut c_int,
    boot: i32,
    opts: *const PgConfigEnumEntry,
    ctx: i32,
) {
    let mut r = SiftCorePgReq::default();
    r.p[0] = name.as_ptr().cast_mut().cast();
    r.p[1] = short.as_ptr().cast_mut().cast();
    r.p[2] = long.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    r.p[3] = var.cast();
    r.i32s[0] = boot;
    r.p[4] = opts.cast_mut().cast();
    r.i32s[1] = ctx;
    unsafe { core_op(3, &mut r) };
}

unsafe fn define_gucs() {
    unsafe {
        crate::r3_ajsp_ffi::quar_pg_entry::sift_quarantine_define_gucs();
        sift_cache_budget_define_gucs();
        crate::r3_f2_gp_ffi::l0_ffi::stage_exports::sift_stage_define_gucs();
        sift_shm_budget_define_gucs();
        sift_tier_define_gucs();
        guc_int(
            c"sift.max_expansions",
            c"Maximum terms a wildcard, regex or fuzzy leaf may expand to, and a prefix may be scored over.",
            Some(c"A prefix with more terms matches all of them and scores as the one term prefix_index would index."),
            &raw mut sift_max_expansions, 512, 1, 1_000_000, PGC_SUSET, 0, ptr::null_mut(), ptr::null_mut(),
        );
        let guc_user = |n: &'static CStr, d: &'static CStr, v: *mut bool| {
            guc_bool(
                n,
                d,
                None,
                v,
                true,
                PGC_USERSET,
                ptr::null_mut(),
                ptr::null_mut(),
            );
        };
        guc_user(
            c"sift.progress_notices",
            c"Reports index build and maintenance phase transitions.",
            &raw mut sift_progress_notices,
        );
        guc_user(
            c"sift.enable_scan",
            c"Enables the sift custom scan (ranked and unordered).",
            &raw mut sift_enable_scan,
        );
        guc_user(
            c"sift.parallel_scan",
            c"Lets the planner use parallel sift scans and counts (they pay off on large, heap-bound scans only).",
            &raw mut sift_parallel_scan,
        );
        guc_bool(
            c"sift.rls_scores",
            c"Lets a ranked scan serve a role under a row-level security policy.",
            Some(c"The scores count the rows the policy hides: document frequencies and field lengths come from the whole index. Off, such a role gets no ranked scan and sift.score() raises an error."),
            &raw mut sift_rls_scores, false, PGC_SUSET, ptr::null_mut(), ptr::null_mut(),
        );
        #[cfg(feature = "testing")]
        {
            guc_user(
                c"sift.prefetch",
                c"Reads ahead the heap pages an unordered scan is about to visit.",
                &raw mut sift_prefetch,
            );
            guc_user(
                c"sift.vis_page_cache",
                c"Keeps, for the rest of a scan, the visibility of the rows of a heap page the scan reads twice.",
                &raw mut sift_vis_page_cache,
            );
        }
        guc_bool(
            c"sift.standby_conflicts",
            c"Logs the reuse of released blocks as a recovery conflict, so a standby without hot_standby_feedback waits for or cancels the queries that may still read them.",
            Some(c"Off, such a query fails with \"segment recycled during scan, retry\" when the blocks it reads are reused."),
            &raw mut sift_standby_conflicts, true, PGC_SUSET, ptr::null_mut(), ptr::null_mut(),
        );
        guc_bool(
            c"sift.async_maintenance",
            c"Promotes and merges segments in a dynamic background worker.",
            None,
            &raw mut sift_async_maintenance,
            true,
            PGC_SUSET,
            (sift_maint_check_async as *const ()).cast_mut().cast(),
            (sift_maint_assign_async as *const ()).cast_mut().cast(),
        );
        guc_int(
            c"sift.derived_refresh_delay",
            c"Coalesce automatic derived refreshes for this long.",
            None,
            &raw mut sift_derived_refresh_delay,
            30000,
            0,
            i32::MAX,
            PGC_SIGHUP,
            GUC_UNIT_MS,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        guc_int(
            c"sift.derived_refresh_threshold",
            c"Dirty rows before early refresh, plus the scaled live rows.",
            None,
            &raw mut sift_derived_refresh_threshold,
            1000,
            0,
            i32::MAX,
            PGC_SIGHUP,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let mut rr = SiftCorePgReq::default();
        rr.p[0] = c"sift.derived_refresh_scale_factor"
            .as_ptr()
            .cast_mut()
            .cast();
        rr.p[1] = c"Live row fraction added to the refresh threshold."
            .as_ptr()
            .cast_mut()
            .cast();
        rr.p[3] = (&raw mut sift_derived_refresh_scale_factor).cast();
        rr.f64s = [0.01, 0.0];
        rr.i64s[0] = 1;
        rr.i32s[0] = PGC_SIGHUP;
        core_op(2, &mut rr);
        guc_int(
            c"sift.max_derived_workers",
            c"Maximum simultaneous automatic derived refreshes.",
            None,
            &raw mut sift_max_derived_workers,
            1,
            0,
            256,
            PGC_SIGHUP,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        guc_int(
            c"sift.maintenance_work_mem",
            c"Background maintenance memory in kB (-1 inherits maintenance_work_mem).",
            None,
            &raw mut sift_maintenance_work_mem,
            -1,
            -1,
            i32::MAX,
            PGC_SIGHUP,
            GUC_UNIT_KB,
            (check_maint_mem as *const ()).cast_mut().cast(),
            ptr::null_mut(),
        );
        guc_int(c"sift.maintenance_naptime", c"Time between background maintenance workers of an index; a worker stays this long after it starts.", None, &raw mut sift_maintenance_naptime, 2000, 200, 60000, PGC_SIGHUP, GUC_UNIT_MS, ptr::null_mut(), (sift_maint_assign_naptime as *const ()).cast_mut().cast());
        guc_int(c"sift.maintenance_cost_delay", c"Milliseconds the maintenance worker sleeps after every 16 pages (128 kB) its merges read or write, 0 to run them at full speed.", None, &raw mut sift_maintenance_cost_delay, 0, 0, 100, PGC_SUSET, GUC_UNIT_MS, ptr::null_mut(), ptr::null_mut());
        guc_int(
            c"sift.maintenance_wal_rate",
            c"Kilobytes of WAL per second the merges of the maintenance worker may write, 0 for adaptive ceiling.",
            Some(c"When 0, the shared adaptive WAL ceiling is 8 MB/s at full pace, 4 MB/s under moderate load and 1 MB/s when throttled, with further standby backoff."),
            &raw mut sift_maintenance_wal_rate, 0, 0, 1_048_576, PGC_SUSET, GUC_UNIT_KB, ptr::null_mut(), ptr::null_mut(),
        );
        guc_int(
            c"sift.vacuum_rewrite_limit",
            c"Maximum MB of parts rewritten per non-aggressive background VACUUM pass (0 = unlimited).",
            Some(c"VACUUM FREEZE, anti-wraparound autovacuum and a VACUUM someone runs are never cut short; a round of the move of the end of the file into free blocks below it, which holds the table or index under an exclusive lock, copies at most this much."),
            &raw mut sift_vacuum_rewrite_limit, 0, 0, i32::MAX, PGC_SUSET, GUC_UNIT_MB, ptr::null_mut(), ptr::null_mut(),
        );
        guc_enum(c"sift.format_version", c"On-disk Format Major 2 version written for new relations (2.4, 2.3, 2.2, 2.1, or 2.0).", Some(c"Existing Format 2.0-2.3 relations preserve their minor on-disk until explicitly upgraded."), &raw mut sift_format_version, 4, FORMAT_VERSION_OPTS.as_ptr(), PGC_USERSET);
        guc_enum(c"sift.format_write_ceiling", c"Cluster-wide maximum Format Major 2 minor version writers may emit (2.4, 2.3, 2.2, 2.1, or 2.0).", Some(c"Caps new relations and progressive online upgrades during rolling cluster upgrades."), &raw mut sift_format_write_ceiling, 4, FORMAT_VERSION_OPTS.as_ptr(), PGC_SIGHUP);
        guc_enum(c"sift.format_24_compat", c"Intra-Format 2.4 feature compatibility level (base or latest).", Some(c"Set to base during rolling upgrades from earlier Format 2.4 binaries to suppress post-base capability bits while preserving Format 2.4 pre-aggregate coverage."), &raw mut sift_format_24_compat, 1, FORMAT_24_COMPAT_OPTS.as_ptr(), PGC_SIGHUP);
        #[cfg(feature = "testing")]
        sift_handler_test_gucs();
        sift_pushdown_init();
        sift_ops_init();
    }
}

pub(super) unsafe fn relopt_bool(
    kind: u32,
    name: &'static CStr,
    desc: &'static CStr,
    def: bool,
    lock: i32,
) {
    let mut r = SiftCorePgReq::default();
    r.u32s[0] = kind;
    r.p[0] = name.as_ptr().cast_mut().cast();
    r.p[1] = desc.as_ptr().cast_mut().cast();
    r.b[0] = def;
    r.i32s[0] = lock;
    unsafe { core_op(6, &mut r) };
}

pub(super) unsafe fn relopt_int(
    kind: u32,
    name: &'static CStr,
    desc: &'static CStr,
    def: i32,
    min: i32,
    max: i32,
    lock: i32,
) {
    let mut r = SiftCorePgReq::default();
    r.u32s[0] = kind;
    r.p[0] = name.as_ptr().cast_mut().cast();
    r.p[1] = desc.as_ptr().cast_mut().cast();
    r.i32s = [def, min, max, lock, 0, 0];
    unsafe { core_op(7, &mut r) };
}

pub(super) unsafe fn relopt_real(
    kind: u32,
    name: &'static CStr,
    desc: &'static CStr,
    def: f64,
    min: f64,
    max: i64,
    lock: i32,
) {
    let mut r = SiftCorePgReq::default();
    r.u32s[0] = kind;
    r.p[0] = name.as_ptr().cast_mut().cast();
    r.p[1] = desc.as_ptr().cast_mut().cast();
    r.f64s = [def, min];
    r.i64s[0] = max;
    r.i32s[0] = lock;
    unsafe { core_op(8, &mut r) };
}

pub(super) unsafe fn relopt_str(
    kind: u32,
    name: &'static CStr,
    desc: &'static CStr,
    validator: *mut c_void,
    lock: i32,
) {
    let mut r = SiftCorePgReq::default();
    r.u32s[0] = kind;
    r.p[0] = name.as_ptr().cast_mut().cast();
    r.p[1] = desc.as_ptr().cast_mut().cast();
    r.p[2] = c"".as_ptr().cast_mut().cast();
    r.p[3] = validator;
    r.i32s[0] = lock;
    unsafe { core_op(9, &mut r) };
}

pub(super) unsafe fn pg_init_core() {
    let mut info = SiftCorePgReq::default();
    unsafe {
        core_op(13, &mut info);
        let loaded = info.p[0].cast::<*mut c_void>();
        let build_id = info.p[1].cast::<c_char>();
        let preload = info.b[0];
        if !(*loaded).is_null() {
            let prev = CStr::from_ptr((*loaded).cast()).to_string_lossy();
            let cur = CStr::from_ptr(build_id).to_string_lossy();
            let msg = CString::new(format!(
                "this session already holds pg_sift build {prev} and cannot load build {cur}"
            ))
            .unwrap_or_default();
            core_ereport(
                PG_ERROR,
                ERRCODE_OBJECT_NOT_IN_PREREQ,
                &msg,
                Some(c"Reconnect: a session keeps the library it loaded first."),
                None,
            );
        }
        *loaded = build_id.cast();

        sift_build_guard_init();
        sift_dispatch_begin();
        sift_cpu_init();
        let ver = crate::sift_rs_abi_version();
        if ver != SIFT_RS_ABI_VERSION {
            let msg = CString::new(format!(
                "sift_rs ABI version mismatch: header {SIFT_RS_ABI_VERSION}, library {ver}"
            ))
            .unwrap_or_default();
            core_ereport(PG_ERROR, 0, &msg, None, None);
        }
        let rs_cpu = SiftRsCpu {
            flags: sift_cpu.flags,
            detected: sift_cpu.detected as u32,
            active: sift_cpu.active as u32,
        };
        pg_rs_call(ptr::null_mut(), |eb| crate::sift_rs_init(&rs_cpu, eb));
        sift_cpu_register(rs_cpu_rebind_cb);

        crate::flip7_core_root::nan_fold::sift_nan_init();
        crate::flip1_bm25::bitmap_api::sift_init();
        crate::flip3_f2_storage::cfilt_simd_ffi::sift_cf_simd_init();
        crate::shred::sift_like_simd_init();
        crate::agg_exec_f2_ffi::expr_str::sift_vx_str_init();
        crate::r3_agv_ffi::kern::sift_aggk_hash_init();
        sift_ht_simd_init();
        crate::hll_ffi::sift_hll_simd_init();
        crate::core_runtime::shm_par::sift_radix_simd_init();
        crate::r3_csys_ffi::vis::sift_vis_init();
        sift_quarantine_plan_init();
        crate::r3_bm25_ffi::kernels::sift_kernels_init();
        crate::flip2_f1::col_kern_scalar::sift_col_kernels_init();
        crate::sketches::sift_sbbf_init();
        crate::bm25_engine::analyze::sift_analyze_init();
        crate::r3_bm25_ffi::segment::sift_seg_init();
        sift_wbuf_init();
        crate::bm25_engine::bmw128::sift_post_init();
        sift_col_init();
        sift_bm25_maint_init();
        sift_col_maint_init();
        crate::flip3_f2_storage::shred_kern_ffi::sift_shred_init();
        crate::flip3_f2_storage::codec_kern_ffi::sift_cc_kernels_init();

        define_gucs();
        sift_worker_init();
        let workers: [(i32, unsafe extern "C" fn(usize)); 10] = [
            (0, sift_maint_worker_main),
            (1, sift_read_promote_worker_main),
            (2, sift_col_maint_worker_main),
            (3, sift_col_read_promote_worker_main),
            (4, sift_col_track_worker_main),
            (5, sift_col_rollup_worker_main),
            (6, sift_col_track_orphans_main),
            (7, sift_tbl_maint_worker_main),
            (8, sift_tbl_settle_worker_main),
            (9, sift_quarantine_main),
        ];
        for (kind, f) in workers {
            sift_worker_define(kind, Some(f));
        }
        sift_maint_set_stepper((sift_maint_step as *const ()).cast_mut().cast());
        sift_maint_drain_install();
        if preload {
            sift_maint_launcher_register();
        }
        define_reloptions();
        sift_planner_init();
        sift_hybrid_init();
        sift_agg_cte_init();
        sift_agg_order_init();
        sift_agg_proj_sort_plan_init();
        sift_f2_ord_plan_init();
        sift_agg_define_gucs();
        sift_f2_agg_format_init();
        crate::r3_f1_ws_ffi::store_ops::sift_f1_store_ops_init();
        sift_gpu_agg_init_gucs();
        sift_explain_init();
        sift_agg_refuse_init();
        sift_tbl_init();
        sift_mf_combine_init();
        crate::flip4_table_f2::vm_recycle::sift_tbl_vm_recycle_init();
        sift_vm_xlog_init();
        sift_dispatch_end();
        #[cfg(feature = "testing")]
        {
            sift_leak_test_init();
            sift_memcensus_init();
            sift_memtrack_define_test_gucs();
            sift_agg_define_test_gucs();
            sift_limits_init();
        }
        let mut mr = SiftCorePgReq::default();
        mr.p[0] = c"sift".as_ptr().cast_mut().cast();
        core_op(4, &mut mr);
        for cacheid in [2, 38, 47, 40] {
            sift_syscache_register(cacheid, Some(catalog_invalidate_cb), 0);
        }
    }
}

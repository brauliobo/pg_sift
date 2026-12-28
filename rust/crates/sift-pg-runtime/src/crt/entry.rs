pub(crate) use crate::abi::consts::PG_NOTICE;
use crate::abi::consts::{GUC_UNIT_KB, GUC_UNIT_MS, PGC_SIGHUP, PGC_SUSET, PGC_USERSET};
pub use crate::abi::sift_types::{CSiftCatalog, CSiftMaintOptions};
use crate::bm25::analyze::sift_analyze_init;
use crate::bm25::bitmap_api::sift_init;
use crate::bm25::bmw128::sift_post_init;
use crate::bm25::kernels::sift_kernels_init;
use crate::bm25::segment::sift_seg_init;
pub use crate::crt::catalog_callbacks::*;
use crate::crt::dispatch::{sift_dispatch_invalidate, sift_syscache_register};
use crate::crt::host::pg_syms::{
    sift_async_maintenance, sift_catalog_state, sift_format_version, sift_format_write_ceiling,
    sift_maintenance_work_mem, sift_parallel_scan,
};
use crate::crt::worker::sift_worker_define;
use crate::f1::core::col_kern_scalar::sift_col_kernels_init;
use crate::f1::leaf::leaf_b3::sift_col_rollup_worker_main;
use crate::f1::maint::b2_mrg_exports::{
    sift_col_maint_init, sift_col_maint_worker_main, sift_col_read_promote_worker_main,
    sift_col_track_worker_main,
};
use crate::f1::store_run::sift_f1_store_ops_init;
use crate::f1::track::b2_drop_worker::sift_col_track_orphans_main;
use crate::hll::sift_hll_simd_init;
pub(crate) use crate::pg::externs::{
    GetCurrentStatementStartTimestamp, get_rel_name, get_rel_relkind,
};
use crate::root::nan_fold::sift_nan_init;
use crate::runtime::cpu_api::{CSiftCpu, sift_cpu_init, sift_cpu_register};
use crate::runtime::shm_par::sift_radix_simd_init;
use crate::shred::sift_like_simd_init;
use crate::sketches::sift_sbbf_init;
use crate::table::am::vm_recycle::sift_tbl_vm_recycle_init;
use core::cell::{RefCell, UnsafeCell};
use core::ffi::{CStr, c_char, c_int, c_long, c_void};
use core::ptr;
use sift_abi::{SIFT_RS_ABI_VERSION, SiftErrBuf, SiftRsCpu, SiftStatus};
pub(crate) use sift_pg_agg_abi::sys::crt_entry::ERRCODE_OUT_OF_MEM;
pub use sift_pg_agg_abi::sys::crt_entry::PgConfigEnumEntry;
use sift_pg_agg_abi::sys::crt_entry::{EntryBuildInfo, EntryHash, EntryReport};
use sift_pg_agg_exec::expr_str::sift_vx_str_init;
use sift_pg_agg_exec::kern::sift_aggk_hash_init;
use sift_pg_agg_plan::plan::pb::exports::sift_agg_refuse_init;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::codec::cfilt::simd::sift_cf_simd_init;
use sift_pg_f2_storage::storage::codec::kern::sift_cc_kernels_init;
use sift_pg_f2_storage::storage::codec::shred_kern::sift_shred_init;
use std::ffi::CString;
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CObjectAddress {
    pub class_id: u32,
    pub object_id: u32,
    pub object_sub_id: i32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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
pub(super) struct BackendCell<T>(pub(super) UnsafeCell<T>);
unsafe impl<T> Sync for BackendCell<T> {}
pub(super) static CATALOG_CELL: BackendCell<CSiftCatalog> =
    BackendCell(UnsafeCell::new(CSiftCatalog {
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
pub(super) static DEFAULT_OPTS: BackendCell<CSiftOptions> =
    BackendCell(UnsafeCell::new(CSiftOptions {
        maintenance: CSiftMaintOptions {
            vl_len: 0,
            enabled: true,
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
sift_pg_base::pg_backend_local! {
    pub(super) static RELOPT_SAID: RefCell<(i64, Vec<String>)> = const { RefCell::new((0, Vec::new())) };
}
pub(crate) use crate::abi::consts::{PG_ERROR, PG_LOG};
pub(crate) use crate::common::ERRCODE_OBJECT_NOT_IN_PREREQ;
pub(crate) const ERRCODE_INVALID_PARAM_VAL: i32 = 50856066;
pub(crate) const ACT_INSUFFICIENT_RESOURCES: i32 = 197;
pub(crate) const ERRCODE_CONFIG_LIMIT_EXCEEDED: i32 = 16581;
pub(crate) const ERRCODE_DISK_FULL_CODE: i32 = 4293;
const PG_GUC_UNIT_MB: i32 = 67108864;
unsafe extern "C" {
    static mut sift_max_expansions: c_int;
    static mut sift_progress_notices: bool;
    static mut sift_enable_scan: bool;
    static mut sift_rls_scores: bool;
    static mut sift_prefetch: bool;
    pub(super) static mut sift_vis_page_cache: bool;
    static mut sift_standby_conflicts: bool;
    static mut sift_derived_refresh_delay: c_int;
    static mut sift_derived_refresh_threshold: c_int;
    static mut sift_derived_refresh_scale_factor: f64;
    static mut sift_max_derived_workers: c_int;
    static mut sift_maintenance_naptime: c_int;
    static mut sift_maintenance_cost_delay: c_int;
    static mut sift_maintenance_wal_rate: c_int;
    static mut sift_vacuum_rewrite_limit: c_int;
    static mut sift_format_24_compat: c_int;
    static sift_cpu: CSiftCpu;
    pub(super) fn sysconf(name: c_int) -> c_long;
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
    fn sift_quarantine_plan_init();
    fn sift_col_init();
    fn sift_bm25_maint_init();
    fn sift_tier_define_gucs();
    fn sift_pushdown_init();
    fn sift_quarantine_main(arg: usize);
    fn sift_planner_init();
    fn sift_hybrid_init();
    fn sift_agg_cte_init();
    fn sift_agg_order_init();
    fn sift_agg_proj_sort_plan_init();
    fn sift_f2_ord_plan_init();
    fn sift_agg_define_gucs();
    fn sift_f2_agg_format_init();
    fn sift_gpu_agg_init_gucs();
    fn sift_tbl_init();
    fn sift_vm_xlog_init();
    #[cfg(feature = "testing")]
    fn sift_agg_define_test_gucs();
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
pub(super) use crate::bm25::pg_a::ts::sift_analyze_validate_stemmer;
use crate::bm25::pg_b::exports::{
    sift_maint_worker_main, sift_read_promote_worker_main, sift_wbuf_init,
};
use crate::crt::host::cache_prog::sift_cache_budget_define_gucs;
#[cfg(feature = "testing")]
use crate::crt::host::misc::sift_limits_init;
#[cfg(feature = "testing")]
use crate::crt::host::misc::sift_memcensus_init;
use crate::crt::host::misc::{sift_build_guard_init, sift_explain_init};
use crate::crt::host::shm_budget::sift_shm_budget_define_gucs;
use crate::crt::host::worker_par::{
    sift_dispatch_begin, sift_dispatch_end, sift_ops_init, sift_worker_init,
};
#[cfg(feature = "testing")]
use crate::crt::test::gucs::sift_handler_test_gucs;
#[cfg(feature = "testing")]
use crate::crt::test::gucs::sift_memtrack_define_test_gucs;
#[cfg(feature = "testing")]
use crate::crt::test::mem_leak::sift_leak_test_init;
use crate::f1::dml::vac_exec::{sift_tbl_maint_worker_main, sift_tbl_settle_worker_main};
use crate::maint::runtime::{
    sift_maint_assign_async, sift_maint_assign_naptime, sift_maint_check_async,
    sift_maint_set_stepper,
};
use crate::maint::runtime_loops::sift_maint_launcher_register;
use crate::maint::step_drain::sift_maint_step;
use crate::maint::step_drain_ops::sift_maint_drain_install;
use sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_ht_simd_init;
pub(super) use sift_pg_base::pg::server::get_rel_relam;
pub(super) use sift_pg_f2_scope::preagg::pdl::derived_bind::sift_am_oid_is_derived;
use sift_pg_f2_storage::manifest::core_f2_dsm_rt::sift_mf_combine_init;
pub unsafe fn core_ereport(
    level: i32,
    code: i32,
    msg: &CStr,
    hint: Option<&CStr>,
    detail: Option<&CStr>,
) {
    let mut r = EntryReport::default();
    r.i32s_0 = level;
    r.i32s_1 = code;
    r.p0 = msg.as_ptr().cast_mut().cast();
    r.p1 = hint.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    r.p2 = detail.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    unsafe { pg_global::call(|err| r.call(err)) };
}
pub unsafe fn core_ereport_err(
    level: i32,
    code: i32,
    msg: &CStr,
    hint: Option<&CStr>,
    detail: Option<&CStr>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = EntryReport::default();
    r.i32s_0 = level;
    r.i32s_1 = code;
    r.p0 = msg.as_ptr().cast_mut().cast();
    r.p1 = hint.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    r.p2 = detail.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    unsafe { r.call(err) }
}
pub unsafe fn core_clear_saved_err(free_it: bool) -> (i32, *mut c_void) {
    let mut r = EntryHash::default();
    let mut eb = SiftErrBuf::default();
    r.i32s_0 = 5;
    r.b0 = free_it;
    let _ = unsafe { r.call(&mut eb) };
    (r.i32s_1, r.p1)
}
pub unsafe fn core_limits() -> [i64; 4] {
    let mut r = EntryHash::default();
    let mut eb = SiftErrBuf::default();
    r.i32s_0 = 6;
    let _ = unsafe { r.call(&mut eb) };
    [r.i64s_0, r.i64s_1, r.i64s_2, r.i64s_3]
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
    unsafe {
        if let Some(c) = cpu.as_ref() {
            let r = SiftRsCpu {
                flags: c.flags,
                detected: c.detected as u32,
                active: c.active as u32,
            };
            crate::sift_rs_cpu_rebind(&r);
        }
    }
}
unsafe extern "C" {
    pub(super) fn sift_register_guc_bool(
        name: *const c_char,
        brief: *const c_char,
        detail: *const c_char,
        var: *mut bool,
        boot: bool,
        ctx: i32,
        check: *mut c_void,
        assign: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_register_guc_int(
        name: *const c_char,
        brief: *const c_char,
        detail: *const c_char,
        var: *mut i32,
        boot: i32,
        min: i32,
        max: i32,
        ctx: i32,
        flags: i32,
        check: *mut c_void,
        assign: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_register_guc_enum(
        name: *const c_char,
        brief: *const c_char,
        detail: *const c_char,
        var: *mut i32,
        boot: i32,
        opts: *const PgConfigEnumEntry,
        ctx: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_register_refresh_scale(
        var: *mut f64,
        ctx: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_register_prefix(prefix: *const c_char, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_register_relopt_bool(
        kind: u32,
        name: *const c_char,
        description: *const c_char,
        def: bool,
        lock: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_register_relopt_int(
        kind: u32,
        name: *const c_char,
        description: *const c_char,
        def: i32,
        min: i32,
        max: i32,
        lock: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_register_relopt_real(
        kind: u32,
        name: *const c_char,
        description: *const c_char,
        def: f64,
        min: f64,
        max: f64,
        lock: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_register_relopt_str(
        kind: u32,
        name: *const c_char,
        description: *const c_char,
        validator: *mut c_void,
        lock: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_register_relopt_kind(kind: *mut u32, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_register_relopt_enum(
        kind: u32,
        name: *const c_char,
        description: *const c_char,
        members: *mut PgReloptEnumEltDef,
        hint: *const c_char,
        lock: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
unsafe fn register_setting(
    name: &'static CStr,
    short: &'static CStr,
    long: Option<&'static CStr>,
    register: impl FnOnce(*const c_char, *const c_char, *const c_char, &mut SiftErrBuf) -> SiftStatus,
) {
    unsafe {
        pg_global::call(|err| {
            register(
                name.as_ptr(),
                short.as_ptr(),
                long.map_or(ptr::null(), CStr::as_ptr),
                err,
            )
        })
    };
}
struct GucBoolArgs {
    name: &'static CStr,
    short: &'static CStr,
    long: Option<&'static CStr>,
    var: *mut bool,
    boot: bool,
    ctx: i32,
    check: *mut c_void,
    assign: *mut c_void,
}
unsafe fn guc_bool(
    GucBoolArgs {
        name,
        short,
        long,
        var,
        boot,
        ctx,
        check,
        assign,
    }: GucBoolArgs,
) {
    unsafe {
        register_setting(name, short, long, |name, short, long, err| {
            sift_register_guc_bool(name, short, long, var, boot, ctx, check, assign, err)
        })
    };
}
struct GucIntArgs {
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
}
unsafe fn guc_int(
    GucIntArgs {
        name,
        short,
        long,
        var,
        boot,
        min,
        max,
        ctx,
        flags,
        check,
        assign,
    }: GucIntArgs,
) {
    unsafe {
        register_setting(name, short, long, |name, short, long, err| {
            sift_register_guc_int(
                name, short, long, var, boot, min, max, ctx, flags, check, assign, err,
            )
        })
    };
}
pub unsafe fn guc_enum(
    name: &'static CStr,
    short: &'static CStr,
    long: Option<&'static CStr>,
    var: *mut c_int,
    boot: i32,
    opts: *const PgConfigEnumEntry,
    ctx: i32,
) {
    unsafe {
        register_setting(name, short, long, |name, short, long, err| {
            sift_register_guc_enum(name, short, long, var, boot, opts, ctx, err)
        })
    };
}
fn define_gucs() {
    unsafe {
        sift_pg_agg_plan::plan::quarantine::pg_entry::sift_quarantine_define_gucs();
        sift_cache_budget_define_gucs();
        sift_pg_f2_storage::storage::l0::ops::stage_exports::sift_stage_define_gucs();
        sift_shm_budget_define_gucs();
        sift_tier_define_gucs();
        guc_int(GucIntArgs { name: c"sift.max_expansions", short: c"Maximum terms a wildcard, regex or fuzzy leaf may expand to, and a prefix may be scored over.", long: Some(c"A prefix with more terms matches all of them and scores as the one term prefix_index would index."), var: &raw mut sift_max_expansions, boot: 512, min: 1, max: 1_000_000, ctx: PGC_SUSET, flags: 0, check: ptr::null_mut(), assign: ptr::null_mut() });
        let guc_user = |n: &'static CStr, d: &'static CStr, v: *mut bool| {
            guc_bool(GucBoolArgs {
                name: n,
                short: d,
                long: None,
                var: v,
                boot: true,
                ctx: PGC_USERSET,
                check: ptr::null_mut(),
                assign: ptr::null_mut(),
            });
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
        guc_bool(GucBoolArgs { name: c"sift.rls_scores", short: c"Lets a ranked scan serve a role under a row-level security policy.", long: Some(c"The scores count the rows the policy hides: document frequencies and field lengths come from the whole index. Off, such a role gets no ranked scan and sift.score() raises an error."), var: &raw mut sift_rls_scores, boot: false, ctx: PGC_SUSET, check: ptr::null_mut(), assign: ptr::null_mut() });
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
        guc_bool(GucBoolArgs { name: c"sift.standby_conflicts", short: c"Logs the reuse of released blocks as a recovery conflict, so a standby without hot_standby_feedback waits for or cancels the queries that may still read them.", long: Some(c"Off, such a query fails with \"segment recycled during scan, retry\" when the blocks it reads are reused."), var: &raw mut sift_standby_conflicts, boot: true, ctx: PGC_SUSET, check: ptr::null_mut(), assign: ptr::null_mut() });
        guc_bool(GucBoolArgs {
            name: c"sift.async_maintenance",
            short: c"Promotes and merges segments in a dynamic background worker.",
            long: None,
            var: &raw mut sift_async_maintenance,
            boot: true,
            ctx: PGC_SUSET,
            check: (sift_maint_check_async as *const ()).cast_mut().cast(),
            assign: (sift_maint_assign_async as *const ()).cast_mut().cast(),
        });
        guc_int(GucIntArgs {
            name: c"sift.derived_refresh_delay",
            short: c"Coalesce automatic derived refreshes for this long.",
            long: None,
            var: &raw mut sift_derived_refresh_delay,
            boot: 30000,
            min: 0,
            max: i32::MAX,
            ctx: PGC_SIGHUP,
            flags: GUC_UNIT_MS,
            check: ptr::null_mut(),
            assign: ptr::null_mut(),
        });
        guc_int(GucIntArgs {
            name: c"sift.derived_refresh_threshold",
            short: c"Dirty rows before early refresh, plus the scaled live rows.",
            long: None,
            var: &raw mut sift_derived_refresh_threshold,
            boot: 1000,
            min: 0,
            max: i32::MAX,
            ctx: PGC_SIGHUP,
            flags: 0,
            check: ptr::null_mut(),
            assign: ptr::null_mut(),
        });
        pg_global::call(|err| {
            sift_register_refresh_scale(&raw mut sift_derived_refresh_scale_factor, PGC_SIGHUP, err)
        });
        guc_int(GucIntArgs {
            name: c"sift.max_derived_workers",
            short: c"Maximum simultaneous automatic derived refreshes.",
            long: None,
            var: &raw mut sift_max_derived_workers,
            boot: 1,
            min: 0,
            max: 256,
            ctx: PGC_SIGHUP,
            flags: 0,
            check: ptr::null_mut(),
            assign: ptr::null_mut(),
        });
        guc_int(GucIntArgs {
            name: c"sift.maintenance_work_mem",
            short: c"Background maintenance memory in kB (-1 inherits maintenance_work_mem).",
            long: None,
            var: &raw mut sift_maintenance_work_mem,
            boot: -1,
            min: -1,
            max: i32::MAX,
            ctx: PGC_SIGHUP,
            flags: GUC_UNIT_KB,
            check: (check_maint_mem as *const ()).cast_mut().cast(),
            assign: ptr::null_mut(),
        });
        guc_int(GucIntArgs { name: c"sift.maintenance_naptime", short: c"Time between background maintenance workers of an index; a worker stays this long after it starts.", long: None, var: &raw mut sift_maintenance_naptime, boot: 2000, min: 200, max: 60000, ctx: PGC_SIGHUP, flags: GUC_UNIT_MS, check: ptr::null_mut(), assign: (sift_maint_assign_naptime as *const ()).cast_mut().cast() });
        guc_int(GucIntArgs { name: c"sift.maintenance_cost_delay", short: c"Milliseconds the maintenance worker sleeps after every 16 pages (128 kB) its merges read or write, 0 to run them at full speed.", long: None, var: &raw mut sift_maintenance_cost_delay, boot: 0, min: 0, max: 100, ctx: PGC_SUSET, flags: GUC_UNIT_MS, check: ptr::null_mut(), assign: ptr::null_mut() });
        guc_int(GucIntArgs { name: c"sift.maintenance_wal_rate", short: c"Kilobytes of WAL per second the merges of the maintenance worker may write, 0 for adaptive ceiling.", long: Some(c"When 0, the shared adaptive WAL ceiling is 8 MB/s at full pace, 4 MB/s under moderate load and 1 MB/s when throttled, with further standby backoff."), var: &raw mut sift_maintenance_wal_rate, boot: 0, min: 0, max: 1_048_576, ctx: PGC_SUSET, flags: GUC_UNIT_KB, check: ptr::null_mut(), assign: ptr::null_mut() });
        guc_int(GucIntArgs { name: c"sift.vacuum_rewrite_limit", short: c"Maximum MB of parts rewritten per non-aggressive background VACUUM pass (0 = unlimited).", long: Some(c"VACUUM FREEZE, anti-wraparound autovacuum and a VACUUM someone runs are never cut short; a round of the move of the end of the file into free blocks below it, which holds the table or index under an exclusive lock, copies at most this much."), var: &raw mut sift_vacuum_rewrite_limit, boot: 0, min: 0, max: i32::MAX, ctx: PGC_SUSET, flags: PG_GUC_UNIT_MB, check: ptr::null_mut(), assign: ptr::null_mut() });
        guc_enum(c"sift.format_version", c"On-disk Format Major 2 version written for new relations (2.4, 2.3, 2.2, 2.1, or 2.0).", Some(c"Existing Format 2.0-2.3 relations preserve their minor on-disk until explicitly upgraded."), &raw mut sift_format_version, 4, FORMAT_VERSION_OPTS.as_ptr(), PGC_USERSET);
        guc_enum(c"sift.format_write_ceiling", c"Cluster-wide maximum Format Major 2 minor version writers may emit (2.4, 2.3, 2.2, 2.1, or 2.0).", Some(c"Caps new relations and progressive online upgrades during rolling cluster upgrades."), &raw mut sift_format_write_ceiling, 4, FORMAT_VERSION_OPTS.as_ptr(), PGC_SIGHUP);
        guc_enum(c"sift.format_24_compat", c"Intra-Format 2.4 feature compatibility level (base or latest).", Some(c"Set to base during rolling upgrades from earlier Format 2.4 binaries to suppress post-base capability bits while preserving Format 2.4 pre-aggregate coverage."), &raw mut sift_format_24_compat, 1, FORMAT_24_COMPAT_OPTS.as_ptr(), PGC_SIGHUP);
        #[cfg(feature = "testing")]
        sift_handler_test_gucs();
        sift_pushdown_init();
        sift_ops_init();
    }
}
pub(super) fn relopt_bool(
    kind: u32,
    name: &'static CStr,
    desc: &'static CStr,
    def: bool,
    lock: i32,
) {
    unsafe {
        pg_global::call(|err| {
            sift_register_relopt_bool(kind, name.as_ptr(), desc.as_ptr(), def, lock, err)
        })
    };
}
pub(super) fn relopt_int(
    kind: u32,
    name: &'static CStr,
    desc: &'static CStr,
    def: i32,
    min: i32,
    max: i32,
    lock: i32,
) {
    unsafe {
        pg_global::call(|err| {
            sift_register_relopt_int(kind, name.as_ptr(), desc.as_ptr(), def, min, max, lock, err)
        })
    };
}
pub(super) fn relopt_real(
    kind: u32,
    name: &'static CStr,
    desc: &'static CStr,
    def: f64,
    min: f64,
    max: i64,
    lock: i32,
) {
    unsafe {
        pg_global::call(|err| {
            sift_register_relopt_real(
                kind,
                name.as_ptr(),
                desc.as_ptr(),
                def,
                min,
                max as f64,
                lock,
                err,
            )
        })
    };
}
pub(super) unsafe fn relopt_str(
    kind: u32,
    name: &'static CStr,
    desc: &'static CStr,
    validator: *mut c_void,
    lock: i32,
) {
    unsafe {
        pg_global::call(|err| {
            sift_register_relopt_str(kind, name.as_ptr(), desc.as_ptr(), validator, lock, err)
        })
    };
}
pub(super) fn pg_init_core(host: &'static crate::RuntimeHost) {
    let mut info = EntryBuildInfo::default();
    unsafe {
        pg_global::call(|err| info.call(err));
        let loaded = info.p0.cast::<*mut c_void>();
        let build_id = info.p1.cast::<c_char>();
        let preload = info.b0;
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
        let ver = (host.abi_version)();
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
        pg_global::call(|eb| (host.init)(&rs_cpu, eb));
        (host.install_exec)();
        sift_cpu_register(rs_cpu_rebind_cb);
        sift_nan_init();
        sift_init();
        sift_cf_simd_init();
        sift_like_simd_init();
        sift_vx_str_init();
        sift_aggk_hash_init();
        sift_ht_simd_init();
        sift_hll_simd_init();
        sift_radix_simd_init();
        sift_quarantine_plan_init();
        sift_kernels_init();
        sift_col_kernels_init();
        sift_sbbf_init();
        sift_analyze_init();
        sift_seg_init();
        sift_wbuf_init();
        sift_post_init();
        sift_col_init();
        sift_bm25_maint_init();
        sift_col_maint_init();
        sift_shred_init();
        sift_cc_kernels_init();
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
        sift_maint_set_stepper((sift_maint_step as *const ()).cast());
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
        sift_f1_store_ops_init();
        sift_gpu_agg_init_gucs();
        sift_explain_init();
        sift_agg_refuse_init();
        sift_tbl_init();
        sift_mf_combine_init();
        sift_tbl_vm_recycle_init();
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
        pg_global::call(|err| sift_register_prefix(c"sift".as_ptr(), err));
        use crate::table::leaf::dispatch::pg_off;
        for idx in [
            pg_off::SC_AMOID,
            pg_off::SC_NAMESPACEOID,
            pg_off::SC_PROCOID,
            pg_off::SC_OPEROID,
        ] {
            sift_syscache_register(pg_off::get(idx) as i32, Some(catalog_invalidate_cb), 0);
        }
    }
}
pub(crate) use crate::pg::externs::sift_catalog_write_ok;

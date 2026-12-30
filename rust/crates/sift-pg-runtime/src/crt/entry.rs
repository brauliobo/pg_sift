pub(crate) use crate::abi::consts::PG_NOTICE;
pub use crate::abi::sift_types::{CSiftCatalog, CSiftMaintOptions};
use crate::bm25::analyze::sift_analyze_init;
use crate::bm25::bitmap_api::sift_init;
use crate::bm25::bmw128::sift_post_init;
use crate::bm25::kernels::sift_kernels_init;
use crate::bm25::segment::sift_seg_init;
pub use crate::crt::catalog_callbacks::*;
use crate::crt::dispatch::{sift_dispatch_invalidate, sift_syscache_register};
use crate::crt::host::pg_syms::sift_catalog_state;
use crate::crt::worker::sift_worker_define;
use crate::f1::core::col_kern_scalar::sift_col_kernels_init;
use crate::f1::leaf::leaf_b3::sift_col_rollup_worker_main;
use crate::f1::maint::b2_mrg_exports::{
    sift_col_maint_init, sift_col_maint_worker_main, sift_col_read_promote_worker_main, sift_col_track_worker_main,
};
use crate::f1::store_run::sift_f1_store_ops_init;
use crate::f1::track::b2_drop_worker::sift_col_track_orphans_main;
use crate::hll::sift_hll_simd_init;
pub(crate) use crate::pg::externs::{get_rel_name, get_rel_relkind};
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
use sift_pg_agg_abi::sys::crt_entry::{EntryBuildInfo, EntryHash, EntryReport};
use sift_pg_agg_exec::expr_str::sift_vx_str_init;
use sift_pg_agg_exec::kern::sift_aggk_hash_init;
use sift_pg_agg_plan::plan::pb::exports::sift_agg_refuse_init;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::codec::cfilt::simd::sift_cf_simd_init;
use sift_pg_f2_storage::storage::codec::kern::sift_cc_kernels_init;
use sift_pg_f2_storage::storage::codec::shred_kern::sift_shred_init;
#[cfg(feature = "testing")]
use sift_pg_sys::pg::relopt_parse_elt;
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
// SAFETY: `PgReloptEnumEltDef` holds only immutable static C string pointers and integer discriminants.
unsafe impl Sync for PgReloptEnumEltDef {}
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
sift_pg_base::pg_backend_local! {
    pub(super) static CATALOG_CELL: UnsafeCell<CSiftCatalog> = const {
        UnsafeCell::new(CSiftCatalog {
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
        })
    };
    pub(super) static DEFAULT_OPTS: UnsafeCell<CSiftOptions> = const {
        UnsafeCell::new(CSiftOptions {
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
        })
    };
}
sift_pg_base::pg_backend_local! {
    pub(super) static RELOPT_SAID: RefCell<(i64, Vec<String>)> = const { RefCell::new((0, Vec::new())) };
}
pub(crate) use crate::abi::consts::{PG_ERROR, PG_LOG};
pub(crate) use crate::common::ERRCODE_OBJECT_NOT_IN_PREREQ;
pub(crate) const ERRCODE_INVALID_PARAM_VAL: i32 = 50856066;
pub(crate) const ACT_INSUFFICIENT_RESOURCES: i32 = 197;
pub(crate) const ERRCODE_CONFIG_LIMIT_EXCEEDED: i32 = 16581;
pub(crate) const ERRCODE_DISK_FULL_CODE: i32 = 4293;
unsafe extern "C" {
    pub(super) static mut sift_vis_page_cache: bool;
    pub(crate) static mut sift_standby_conflicts: bool;
    pub(crate) static mut sift_max_derived_workers: c_int;
    pub(crate) static mut sift_maintenance_naptime: c_int;
    pub(crate) static mut sift_maintenance_cost_delay: c_int;
    pub(crate) static mut sift_maintenance_wal_rate: c_int;
    pub(crate) static mut sift_vacuum_rewrite_limit: c_int;
    static sift_cpu: CSiftCpu;
    #[cfg(feature = "testing")]
    fn sift_agg_define_test_gucs();
    #[cfg(feature = "testing")]
    pub(super) fn sift_col_test_reloptions(tab: *mut *const relopt_parse_elt, n: *mut c_int) -> *const u8;
    #[cfg(feature = "testing")]
    pub(super) fn sift_proj_test_reloptions(tab: *mut *const relopt_parse_elt, n: *mut c_int) -> *const u8;
    #[cfg(feature = "testing")]
    pub(super) fn sift_preagg_test_reloptions(tab: *mut *const relopt_parse_elt, n: *mut c_int) -> *const u8;
    #[cfg(feature = "testing")]
    pub(super) fn sift_scope_test_reloptions(tab: *mut *const relopt_parse_elt, n: *mut c_int) -> *const u8;
}
sift_pg_base::pg_extern! {
    pub(super) fn sysconf(name: c_int) -> c_long;
    pub(super) fn pg_get_timezone_offset(tz: *const c_void, gmtoff: *mut c_long) -> bool;
    pub(super) fn pg_next_dst_boundary(timep: *const i64, before_gmtoff: *mut c_long, before_isdst: *mut c_int, boundary: *mut i64, after_gmtoff: *mut c_long, after_isdst: *mut c_int, tz: *const c_void) -> c_int;
    pub(super) fn j2date(jd: c_int, year: *mut c_int, month: *mut c_int, day: *mut c_int);
    pub(super) fn DetermineTimeZoneOffset(tm: *mut PgTm, tzp: *mut c_void) -> c_int;
    fn sift_quarantine_plan_init();
    fn sift_col_init();
    fn sift_bm25_maint_init();
    fn sift_quarantine_main(arg: usize);
    fn sift_planner_init();
    fn sift_hybrid_init();
    fn sift_agg_cte_init();
    fn sift_agg_order_init();
    fn sift_f2_ord_plan_init();
    fn sift_f2_agg_format_init();
    fn sift_tbl_init();
    fn sift_vm_xlog_init();
}
pub(super) use crate::bm25::pg_a::ts::sift_analyze_validate_stemmer;
use crate::bm25::pg_b::exports::{sift_maint_worker_main, sift_read_promote_worker_main, sift_wbuf_init};
use crate::crt::host::misc::{sift_build_guard_init, sift_explain_init};
#[cfg(feature = "testing")]
use crate::crt::host::misc::{sift_limits_init, sift_memcensus_init};
use crate::crt::host::worker_par::{sift_dispatch_begin, sift_dispatch_end, sift_worker_init};
#[cfg(feature = "testing")]
use crate::crt::test::gucs::sift_memtrack_define_test_gucs;
#[cfg(feature = "testing")]
use crate::crt::test::mem_leak::sift_leak_test_init;
use crate::f1::dml::vac_exec::{sift_tbl_maint_worker_main, sift_tbl_settle_worker_main};
use crate::maint::runtime::sift_maint_set_stepper;
use crate::maint::runtime_loops::sift_maint_launcher_register;
use crate::maint::step_drain::sift_maint_step;
use crate::maint::step_drain_ops::sift_maint_drain_install;
use sift_pg_agg_exec::compat::agg_core_b_ffi::shells::sift_ht_simd_init;
pub(super) use sift_pg_f2_scope::preagg::pdl::derived_bind::sift_am_oid_is_derived;
use sift_pg_f2_storage::manifest::core_f2_dsm_rt::sift_mf_combine_init;
pub unsafe fn core_ereport(level: i32, code: i32, msg: &CStr, hint: Option<&CStr>, detail: Option<&CStr>) {
    let mut r = EntryReport::default();
    r.i32s_0 = level;
    r.i32s_1 = code;
    r.p0 = crate::ffi_ptr(msg.as_ptr());
    r.p1 = hint.map_or(ptr::null_mut(), |s| crate::ffi_ptr(s.as_ptr()));
    r.p2 = detail.map_or(ptr::null_mut(), |s| crate::ffi_ptr(s.as_ptr()));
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
    r.p0 = crate::ffi_ptr(msg.as_ptr());
    r.p1 = hint.map_or(ptr::null_mut(), |s| crate::ffi_ptr(s.as_ptr()));
    r.p2 = detail.map_or(ptr::null_mut(), |s| crate::ffi_ptr(s.as_ptr()));
    unsafe { r.call(err) }
}
pub unsafe fn core_limits() -> [i64; 4] {
    let mut r = EntryHash::default();
    let mut eb = SiftErrBuf::default();
    r.i32s_0 = 6;
    let _ = unsafe { r.call(&mut eb) };
    [r.i64s_0, r.i64s_1, r.i64s_2, r.i64s_3]
}
unsafe extern "C" fn catalog_invalidate_cb(_arg: usize, _cacheid: i32, _hashvalue: u32) {
    unsafe { sift_catalog_state = 0 };
    sift_dispatch_invalidate();
}
unsafe extern "C" fn rs_cpu_rebind_cb(cpu: *const CSiftCpu) {
    unsafe {
        if let Some(c) = cpu.as_ref() {
            let r = SiftRsCpu { flags: c.flags, detected: c.detected as u32, active: c.active as u32 };
            crate::sift_rs_cpu_rebind(&r);
        }
    }
}
sift_pg_base::pg_status! {
    pub(super) fn sift_register_prefix(prefix: *const c_char);
    pub(super) fn sift_register_relopt_bool(kind: u32, name: *const c_char, description: *const c_char, def: bool, lock: i32);
    pub(super) fn sift_register_relopt_int(kind: u32, name: *const c_char, description: *const c_char, def: i32, min: i32, max: i32, lock: i32);
    pub(super) fn sift_register_relopt_real(kind: u32, name: *const c_char, description: *const c_char, def: f64, min: f64, max: f64, lock: i32);
    pub(super) fn sift_register_relopt_str(kind: u32, name: *const c_char, description: *const c_char, validator: *mut c_void, lock: i32);
    pub(super) fn sift_register_relopt_kind(kind: *mut u32);
    pub(super) fn sift_register_relopt_enum(kind: u32, name: *const c_char, description: *const c_char, members: *mut PgReloptEnumEltDef, hint: *const c_char, lock: i32);
}
pub(super) fn relopt_bool(kind: u32, name: &'static CStr, desc: &'static CStr, def: bool, lock: i32) {
    unsafe { pg_global::call(|err| sift_register_relopt_bool(kind, name.as_ptr(), desc.as_ptr(), def, lock, err)) };
}
pub(super) fn relopt_int(kind: u32, name: &'static CStr, desc: &'static CStr, def: i32, min: i32, max: i32, lock: i32) {
    unsafe {
        pg_global::call(|err| sift_register_relopt_int(kind, name.as_ptr(), desc.as_ptr(), def, min, max, lock, err))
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
            sift_register_relopt_real(kind, name.as_ptr(), desc.as_ptr(), def, min, max as f64, lock, err)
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
        pg_global::call(|err| sift_register_relopt_str(kind, name.as_ptr(), desc.as_ptr(), validator, lock, err))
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
            let cur = sift_pg_base::cstr::cstr_lossy(build_id);
            let msg =
                CString::new(format!("this session already holds pg_sift build {prev} and cannot load build {cur}"))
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
            let msg =
                CString::new(format!("sift_rs ABI version mismatch: header {SIFT_RS_ABI_VERSION}, library {ver}"))
                    .unwrap_or_default();
            core_ereport(PG_ERROR, 0, &msg, None, None);
        }
        let rs_cpu =
            SiftRsCpu { flags: sift_cpu.flags, detected: sift_cpu.detected as u32, active: sift_cpu.active as u32 };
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
        crate::crt::settings::define_gucs();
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
        sift_maint_set_stepper(Some(sift_maint_step));
        sift_maint_drain_install();
        if preload {
            sift_maint_launcher_register();
        }
        define_reloptions();
        sift_planner_init();
        sift_hybrid_init();
        sift_agg_cte_init();
        sift_agg_order_init();
        sift_pg_base::pg::entry::run(ptr::null_mut(), host.install_projection_scan);
        sift_f2_ord_plan_init();
        sift_f2_agg_format_init();
        sift_f1_store_ops_init();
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
        use sift_pg_base::pg::SysCacheId;
        for id in [SysCacheId::amoid(), SysCacheId::namespaceoid(), SysCacheId::procoid(), SysCacheId::operoid()] {
            sift_syscache_register(id.as_raw(), Some(catalog_invalidate_cb), 0);
        }
    }
}
pub(crate) use crate::pg::externs::sift_catalog_write_ok;

use crate::admin::CR3ShmNote;
use crate::am::relation_access::{AttributeInfo, RelationInfo};
use crate::host::types::{CDefPair, CScanKeyView};
use crate::leaves::Handle;
use crate::leaves::access::{CmIndexFlags, CmOptionFields, CmOptionString, CmTriggerInfo};
use crate::names::CListLookupItem;
use core::cell::{Cell, RefCell};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicPtr, AtomicU32, Ordering};
use sift_abi::handles::SiftColOptions;
use sift_abi::pg::{INT8OID, TEXTOID};
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgList, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::{PgListRef, PgOidList};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_core::sys::shm::col_track::{
    sift_rs_col_track_bump_gen, sift_rs_col_track_end_xact, sift_rs_ioss_add, sift_rs_ioss_cur, sift_rs_ioss_remove,
    sift_rs_ioss_swap_cur, sift_rs_ioss_take_for_ps,
};
use sift_pg_sys::pg;

type ConstHandle = *const core::ffi::c_void;

const HEAR_NAME_MAX: usize = 64 - 1 - (1 + 10);
const SAMPLE_CHUNKS: u32 = 16;
const CHUNK_BLOCKS: u32 = 32;
const SIFT_COL_OPTIONS_SIZE: usize = 248;
const COL_STRAT_ARRAY_OVERLAP: c_int = 31;
const CHECK_WHOLE: c_int = -1;
const SIFT_SUPER_MAX_FAN: i64 = 256;
const MEM_SOFT: c_int = 1;
const SIFT_BUDGET_WORK_MEM: c_int = 0;
const ARRLEN_AUTO: c_int = 0;
const ARRLEN_ON: c_int = 1;
const ARRLEN_OFF: c_int = 2;
const DICT_AUTO: c_int = 0;
const DICT_ON: c_int = 1;
const DICT_OFF: c_int = 2;
const HEAR_FUNCTION: *const c_char = c"col_track_old_rows".as_ptr();
const COL_ORDERED_MARK: &CStr = c"sift_ordered_scan";
const COL_ORDERED_PAIR_MARK: &CStr = c"sift_ordered_pair_scan";
const SIFT_MODULE_VERSION: *const c_char = c"6.0".as_ptr();

#[unsafe(no_mangle)]
pub static sift_col_unit_rows: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_col_building: AtomicU32 = AtomicU32::new(0);

#[repr(C)]
struct IossWant {
    ps: *mut pg::PlanState,
    want: *mut pg::Bitmapset,
    project: bool,
    ordered: bool,
    ordpair: bool,
    taken: bool,
    gone: pg::MemoryContextCallback,
}

#[repr(C)]
struct SiftListLookupDeclC {
    list_path: *const c_char,
    fk: *const c_char,
    schema: [*const c_char; 2],
    relation: [*const c_char; 2],
    entity_pk: *const c_char,
    entity_attr: *const c_char,
    lk_attr: *const c_char,
    key: [*const c_char; 2],
    raw: [*const c_char; 2],
    out: [*const c_char; 2],
    where_sql: *const c_char,
    bypass: *const c_char,
}

#[repr(C)]
struct ExprRefs {
    from: *const c_char,
    locs: *mut c_int,
    n: c_int,
    cap: c_int,
}

#[repr(C)]
struct ColCheckOps {
    indexoid: pg::Oid,
    ops: ConstHandle,
}

#[repr(C)]
struct HearTrigC {
    oid: pg::Oid,
    relid: pg::Oid,
    name: pg::NameData,
    events: c_int,
    shape: bool,
    ok: bool,
    origin: bool,
    witness: u32,
    frozen: bool,
}

#[repr(C)]
struct SiftColSampleRowC {
    tuple: pg::HeapTuple,
    range: c_int,
}

#[repr(C)]
struct SiftColSampleC {
    _head: [u8; 20],
    nranges: c_int,
    nrows: c_int,
    _pad: u32,
    rows: *const SiftColSampleRowC,
}

#[repr(transparent)]
struct SyncReloptTab([pg::relopt_parse_elt; 45]);
// SAFETY: immutable static descriptor table initialized with `'static` C-string literals.
unsafe impl Sync for SyncReloptTab {}

#[repr(transparent)]
struct SyncEnumDefs([pg::relopt_enum_elt_def; 6]);
// SAFETY: immutable static descriptor table initialized with `'static` C-string literals.
unsafe impl Sync for SyncEnumDefs {}

static CACHE_TYPES: [pg::Oid; 8] = [TEXTOID, TEXTOID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID];

static ARRLEN_NAMES: SyncEnumDefs = SyncEnumDefs([
    pg::relopt_enum_elt_def { string_val: c"auto".as_ptr(), symbol_val: ARRLEN_AUTO },
    pg::relopt_enum_elt_def { string_val: c"on".as_ptr(), symbol_val: ARRLEN_ON },
    pg::relopt_enum_elt_def { string_val: c"true".as_ptr(), symbol_val: ARRLEN_ON },
    pg::relopt_enum_elt_def { string_val: c"off".as_ptr(), symbol_val: ARRLEN_OFF },
    pg::relopt_enum_elt_def { string_val: c"false".as_ptr(), symbol_val: ARRLEN_OFF },
    pg::relopt_enum_elt_def { string_val: ptr::null(), symbol_val: 0 },
]);

static DICTLK_NAMES: SyncEnumDefs = SyncEnumDefs([
    pg::relopt_enum_elt_def { string_val: c"auto".as_ptr(), symbol_val: DICT_AUTO },
    pg::relopt_enum_elt_def { string_val: c"on".as_ptr(), symbol_val: DICT_ON },
    pg::relopt_enum_elt_def { string_val: c"true".as_ptr(), symbol_val: DICT_ON },
    pg::relopt_enum_elt_def { string_val: c"off".as_ptr(), symbol_val: DICT_OFF },
    pg::relopt_enum_elt_def { string_val: c"false".as_ptr(), symbol_val: DICT_OFF },
    pg::relopt_enum_elt_def { string_val: ptr::null(), symbol_val: 0 },
]);

const fn relopt(name: &'static CStr, ty: pg::relopt_type, off: c_int) -> pg::relopt_parse_elt {
    sift_pg_sys::version::relopt_parse_elt(name.as_ptr(), ty, off)
}

static COL_RELOPT_TAB: SyncReloptTab = SyncReloptTab([
    relopt(c"maintenance_enabled", pg::relopt_type::RELOPT_TYPE_BOOL, 4),
    relopt(c"maintenance_cost_delay", pg::relopt_type::RELOPT_TYPE_INT, 8),
    relopt(c"maintenance_wal_rate", pg::relopt_type::RELOPT_TYPE_INT, 12),
    relopt(c"compact_l0_threshold", pg::relopt_type::RELOPT_TYPE_INT, 16),
    relopt(c"dead_scale_factor", pg::relopt_type::RELOPT_TYPE_REAL, 24),
    relopt(c"write_buffer_limit", pg::relopt_type::RELOPT_TYPE_INT, 32),
    relopt(c"dead_rewrite_pct", pg::relopt_type::RELOPT_TYPE_INT, 240),
    relopt(c"vacuum_truncate", pg::relopt_type::RELOPT_TYPE_BOOL, 244),
    relopt(c"paths", pg::relopt_type::RELOPT_TYPE_STRING, 36),
    relopt(c"compression", pg::relopt_type::RELOPT_TYPE_STRING, 40),
    relopt(c"preagg", pg::relopt_type::RELOPT_TYPE_STRING, 44),
    relopt(c"buckets", pg::relopt_type::RELOPT_TYPE_STRING, 48),
    relopt(c"rollup", pg::relopt_type::RELOPT_TYPE_STRING, 52),
    relopt(c"rollup_dims", pg::relopt_type::RELOPT_TYPE_STRING, 64),
    relopt(c"rollup_leaves", pg::relopt_type::RELOPT_TYPE_STRING, 56),
    relopt(c"rollup_columns", pg::relopt_type::RELOPT_TYPE_STRING, 68),
    relopt(c"calendar_columns", pg::relopt_type::RELOPT_TYPE_STRING, 60),
    relopt(c"rollup_on_demand", pg::relopt_type::RELOPT_TYPE_BOOL, 72),
    relopt(c"cluster_advice", pg::relopt_type::RELOPT_TYPE_BOOL, 245),
    relopt(c"cube_minmax", pg::relopt_type::RELOPT_TYPE_BOOL, 232),
    relopt(c"key_table", pg::relopt_type::RELOPT_TYPE_BOOL, 233),
    relopt(c"array_lengths", pg::relopt_type::RELOPT_TYPE_ENUM, 144),
    relopt(c"dict_lookup", pg::relopt_type::RELOPT_TYPE_ENUM, 148),
    relopt(c"return_columns", pg::relopt_type::RELOPT_TYPE_STRING, 76),
    relopt(c"superunit", pg::relopt_type::RELOPT_TYPE_INT, 236),
    relopt(c"order_columns", pg::relopt_type::RELOPT_TYPE_STRING, 92),
    relopt(c"order_array_columns", pg::relopt_type::RELOPT_TYPE_STRING, 160),
    relopt(c"key_order", pg::relopt_type::RELOPT_TYPE_STRING, 164),
    relopt(c"order_layout", pg::relopt_type::RELOPT_TYPE_STRING, 152),
    relopt(c"order_array_group", pg::relopt_type::RELOPT_TYPE_STRING, 156),
    relopt(c"hll_columns", pg::relopt_type::RELOPT_TYPE_STRING, 96),
    relopt(c"sketches", pg::relopt_type::RELOPT_TYPE_STRING, 100),
    relopt(c"skip_index", pg::relopt_type::RELOPT_TYPE_STRING, 104),
    relopt(c"time_slice", pg::relopt_type::RELOPT_TYPE_STRING, 108),
    relopt(c"key_cut", pg::relopt_type::RELOPT_TYPE_STRING, 84),
    relopt(c"key_cut_rows", pg::relopt_type::RELOPT_TYPE_INT, 88),
    relopt(c"key_columns", pg::relopt_type::RELOPT_TYPE_STRING, 80),
    relopt(c"point_columns", pg::relopt_type::RELOPT_TYPE_STRING, 112),
    relopt(c"count_columns", pg::relopt_type::RELOPT_TYPE_STRING, 116),
    relopt(c"point_tid_columns", pg::relopt_type::RELOPT_TYPE_STRING, 120),
    relopt(c"track_changes", pg::relopt_type::RELOPT_TYPE_STRING, 124),
    relopt(c"connect", pg::relopt_type::RELOPT_TYPE_STRING, 128),
    relopt(c"scope", pg::relopt_type::RELOPT_TYPE_STRING, 132),
    relopt(c"list_lookup", pg::relopt_type::RELOPT_TYPE_STRING, 136),
    relopt(c"projection", pg::relopt_type::RELOPT_TYPE_STRING, 140),
]);

static COL_OPT_OFFS: [usize; 28] = [
    36, 40, 44, 48, 80, 116, 120, 164, 128, 132, 108, 156, 160, 152, 96, 100, 104, 76, 56, 68, 60, 124, 84, 168, 172,
    176, 228, 144,
];

sift_pg_base::pg_backend_local! {
    static COL_RELOPT_KIND: Cell<pg::relopt_kind> = const { Cell::new(pg::relopt_kind(0)) };
    static SERVED_CX: Cell<*mut HostMemCtx> = const { Cell::new(ptr::null_mut()) };
    static TRACK_HOOKED: Cell<bool> = const { Cell::new(false) };
    static COL_OFFERS_CACHE: Cell<i8> = const { Cell::new(-1) };
    static PREV_EXEC_START: Cell<pg::ExecutorStart_hook_type> = const { Cell::new(None) };
    static PREV_EXEC_FINISH: Cell<pg::ExecutorFinish_hook_type> = const { Cell::new(None) };
    static IOSS_REAL: Cell<pg::ExecProcNodeMtd> = const { Cell::new(None) };
    static AM_FNS_READY: Cell<bool> = const { Cell::new(false) };
    static AM_FNS: RefCell<[ConstHandle; 11]> = const { RefCell::new([ptr::null(); 11]) };
    static PLAN_MEMO_CB: Cell<*mut pg::MemoryContextCallback> = const { Cell::new(ptr::null_mut()) };
}

unsafe extern "C" {
    fn sift_am_routine(strategies: c_int, support: c_int, multicol: bool) -> *mut pg::IndexAmRoutine;
    fn sift_cseg_probe_init();
    fn sift_col_scan_init();
    #[link_name = "sift_f2_slot_ops"]
    fn f2_slot_ops() -> *const pg::TupleTableSlotOps;
    fn sift_f2_slot_set_want(slot: *mut pg::TupleTableSlot, want: *const pg::Bitmapset);
    fn sift_list_lookup_validate(value: *const c_char);
    fn sift_mem_init_sub(mt: Handle, name: *const c_char, cx: *mut HostMemCtx, track: bool, budget: usize);
    fn sift_mem_pressure(mt: Handle, hard: bool) -> c_int;
    fn sift_subxact_callback(
        cb: extern "C" fn(pg::SubXactEvent, pg::SubTransactionId, pg::SubTransactionId, Handle),
        arg: Handle,
    );
    fn sift_xact_callback(cb: extern "C" fn(pg::XactEvent, Handle), arg: Handle);
    #[link_name = "sift_xact_touch"]
    fn xact_touch();
    fn sift_rs_col_plan_memo_reset(arg: Handle);
    static sift_col_f1_ops: u8;
    static sift_cgord_strcmp: AtomicPtr<core::ffi::c_void>;
    static sift_vtbl_runtime_crt: [ConstHandle; 24];
    static sift_vtbl_runtime_crt_host: [ConstHandle; 100];
    static sift_vtbl_runtime_host_pg: [ConstHandle; 32];
    static sift_vtbl_f1_conn: [ConstHandle; 28];
    static sift_vtbl_f1_root: [ConstHandle; 16];
    static sift_vtbl_table_col_am: [ConstHandle; 9];
    static sift_vtbl_table_host_pg: [ConstHandle; 46];
    static sift_vtbl_f2_scope_preagg_pdl_pg_lookup_ddl: [ConstHandle; 10];
}

#[inline]
unsafe fn vtbl_fn<F: Copy>(tbl: &[ConstHandle], idx: usize) -> F {
    // SAFETY: `idx` is a verified index into the C-ABI `FnTable` static.
    unsafe { *(&raw const tbl[idx]).cast::<F>() }
}

macro_rules! vtbl_call {
    ($tbl:ident, $idx:expr, ($($arg:expr => $ty:ty),* $(,)?) -> $ret:ty) => {{
        let f: extern "C" fn($($ty),*) -> $ret = vtbl_fn(&$tbl, $idx);
        f($($arg),*)
    }};
    ($tbl:ident, $idx:expr, ($($arg:expr => $ty:ty),* $(,)?)) => {{
        let f: extern "C" fn($($ty),*) = vtbl_fn(&$tbl, $idx);
        f($($arg),*)
    }};
}

macro_rules! extern_c_fns {
    ($(
        $(#[$meta:meta])*
        $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;
    )*) => {
        $(
            $(#[$meta])*
            #[allow(unused_unsafe)]
            $vis extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: C-ABI callback/export; caller guarantees pointer validity per contract.
                unsafe { $body }
            }
        )*
    };
}

macro_rules! extern_c_unwind_fns {
    ($(
        $(#[$meta:meta])*
        $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;
    )*) => {
        $(
            $(#[$meta])*
            #[allow(unused_unsafe)]
            $vis unsafe extern "C-unwind" fn $name($($arg: $ty),*) -> $ret {
                unsafe { $body }
            }
        )*
    };
}

macro_rules! cm_sql {
    ($($name:ident, $finfo:ident => $id:expr),* $(,)?) => {
        $(
            const _: () = {
                #[used]
                #[unsafe(export_name = concat!("sift.export.", stringify!($finfo)))]
                static FINFO_MARKER: u8 = 0;
                #[used]
                #[unsafe(export_name = concat!("sift.export.", stringify!($name)))]
                static FN_MARKER: u8 = 0;
            };
            #[unsafe(no_mangle)]
            pub extern "C" fn $finfo() -> *const sift_pg_base::pg::entry::CFinfo {
                &raw const sift_pg_base::pg::entry::FUNCTION_INFO
            }
            #[unsafe(no_mangle)]
            pub extern "C-unwind" fn $name(fcinfo: *mut pg::FunctionCallInfoBaseData) -> pg::Datum {
                cm_sql_dispatch($id, fcinfo)
            }
        )*
    };
}

macro_rules! cm_sql_e {
    ($($name:ident => $id:expr),* $(,)?) => {
        $(
            const _: () = {
                #[used]
                #[unsafe(export_name = concat!("sift.export.", stringify!($name)))]
                static FN_MARKER: u8 = 0;
            };
            #[unsafe(no_mangle)]
            pub extern "C-unwind" fn $name(fcinfo: *mut pg::FunctionCallInfoBaseData) -> pg::Datum {
                cm_sql_dispatch($id, fcinfo)
            }
        )*
    };
}

fn cm_sql_dispatch(id: i32, fcinfo: *mut pg::FunctionCallInfoBaseData) -> pg::Datum {
    let mut out = 0usize;
    let mut isnull = false;
    // SAFETY: `fcinfo` is passed by PostgreSQL's fmgr; errors are raised via `pg_global`.
    unsafe {
        sift_pg_base::pg::frame::global::call(|eb| {
            crate::am::sql::sift_rs_col_am_sql_dispatch(
                id,
                fcinfo.cast::<sift_abi::HostCallInfo>().as_mut(),
                Some(&mut out),
                Some(&mut isnull),
                Some(eb),
            )
        });
        if isnull {
            (*fcinfo).isnull = true;
            0
        } else {
            out
        }
    }
}

cm_sql!(
    sift_cache_stats, pg_finfo_sift_cache_stats => 1,
    sift_shared_memory, pg_finfo_sift_shared_memory => 2,
    sift_shared_memory_pools, pg_finfo_sift_shared_memory_pools => 3,
    sift_shared_memory_pools_visible, pg_finfo_sift_shared_memory_pools_visible => 4,
    sift_col_projection_filter_served, pg_finfo_sift_col_projection_filter_served => 5,
    sift_col_projection_index_sql, pg_finfo_sift_col_projection_index_sql => 6,
    sift_col_build_lock, pg_finfo_sift_col_build_lock => 7,
    sift_col_conn_state, pg_finfo_sift_col_conn_state => 8,
    sift_col_conn_fill, pg_finfo_sift_col_conn_fill => 9,
    sift_col_connection_state, pg_finfo_sift_col_connection_state => 8,
    sift_col_connection_fill, pg_finfo_sift_col_connection_fill => 9,
    sift_col_connection_list, pg_finfo_sift_col_connection_list => 10,
    sift_col_tracking, pg_finfo_sift_col_tracking => 20,
    sift_col_refresh, pg_finfo_sift_col_refresh => 21,
    sift_col_clustering, pg_finfo_sift_col_clustering => 22,
    sift_index_choices, pg_finfo_sift_index_choices => 23,
    sift_col_track_old_rows, pg_finfo_sift_col_track_old_rows => 24,
    sift_col_names_before, pg_finfo_sift_col_names_before => 40,
    sift_names_following, pg_finfo_sift_names_following => 41,
    sift_col_names_follow, pg_finfo_sift_col_names_follow => 42,
    sift_names_expr, pg_finfo_sift_names_expr => 43,
    sift_names_exprs, pg_finfo_sift_names_exprs => 44,
    sift_names_option, pg_finfo_sift_names_option => 45,
);

cm_sql_e!(
    sift_col_sections => 25,
    sift_worker_state => 26,
    sift_col_space => 27,
    sift_col_extents => 28,
    sift_col_shrink_history => 29,
    sift_col_index_info => 30,
    sift_col_segments => 31,
    sift_col_leaves => 32,
    sift_col_verify => 33,
    sift_col_maintain => 34,
    sift_col_maintenance_due => 35,
    sift_col_maintenance_status => 36,
    sift_worker_history => 37,
    sift_col_suggest_paths => 46,
);

sift_pg_base::__pg_entry!(@marker "sift.export.sift_col_handler");

extern_c_fns! {
    #[unsafe(no_mangle)]
    pub sift_r3_raise_err_try(
        code_tag: i32,
        msg: *const c_char,
        detail: *const c_char,
        hint: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus => sift_pg_base::pg::pg_try_eb(err, || {
        if pg::errstart(pg::ERROR as c_int, ptr::null()) {
            pg::errcode(crate::am::orchestration::sift_rs_col_sqlstate_for_tag(code_tag));
            pg::errmsg_internal(c"%s".as_ptr(), msg);
            if !detail.is_null() { pg::errdetail(c"%s".as_ptr(), detail); }
            if !hint.is_null() { pg::errhint(c"%s".as_ptr(), hint); }
            pg::errfinish(c"pg_port.rs".as_ptr(), 0, c"sift_r3_raise_err_try".as_ptr());
        }
    });
    #[unsafe(no_mangle)]
    pub sift_r3_module_version() -> *const c_char => SIFT_MODULE_VERSION;
    gord_strcmp(a: *const c_char, la: u32, b: *const c_char, lb: u32, collid: u32) -> c_int =>
        pg::varstr_cmp(a, la as c_int, b, lb as c_int, collid);
    default_class_inval(_a: pg::Datum, _c: c_int, _h: u32) -> () => {
        COL_OFFERS_CACHE.with(|c| c.set(-1));
        vtbl_call!(sift_vtbl_table_col_am, 5, ());
    };
    track_inval_cb(_a: pg::Datum, _c: c_int, _h: u32) -> () => sift_rs_col_track_bump_gen();
    track_subxact_cb(ev: pg::SubXactEvent, _s: pg::SubTransactionId, _p: pg::SubTransactionId, _a: Handle) -> () => {
        if ev == pg::SubXactEvent::SUBXACT_EVENT_ABORT_SUB {
            sift_rs_col_track_bump_gen();
        }
    };
    track_xact_cb(ev: pg::XactEvent, _a: Handle) -> () => {
        let cx = SERVED_CX.with(Cell::get);
        if !cx.is_null() && crate::am::orchestration::sift_rs_col_track_is_xact_end(ev.0 as c_int) {
            sift_rs_col_track_end_xact();
            sift_pg_base::pg::externs::MemoryContextDelete(cx);
            SERVED_CX.with(|c| c.set(ptr::null_mut()));
        }
    };
    ioss_get_ps(w: ConstHandle) -> Handle => (*w.cast::<IossWant>()).ps.cast();
    sql_check_step_cb(arg: Handle) -> () => {
        let check = &mut *arg.cast::<ColCheckOps>();
        let index = pg::index_open(check.indexoid, pg::AccessShareLock as c_int);
        check.ops = crate::am::index_api::sift_col_ops(index.cast::<HostRel>().as_ref());
        pg::index_close(index, pg::AccessShareLock as c_int);
    };
    #[unsafe(no_mangle)]
    pub sift_col_ioss_want(qd: *mut pg::QueryDesc) -> () => {
        let ps = (*qd).planstate;
        if ps.is_null()
            || ((*ps).type_ == pg::NodeTag::T_IndexScanState && (*ps).initPlan.is_null() && (*ps).subPlan.is_null())
        {
            return;
        }
        let _ = ioss_walk(ps, (*qd).plannedstmt.cast());
    };
    #[unsafe(no_mangle)]
    pub sift_col_ioss_take(
        index: pg::Relation,
        ordered: *mut bool,
        ordpair: *mut bool,
        want: *mut *mut pg::Bitmapset,
    ) -> bool => {
        (*ordered, *ordpair, *want) = (false, false, ptr::null_mut());
        let cur = sift_rs_ioss_cur().cast::<IossWant>();
        if !cur.is_null()
            && !(*cur).taken
            && (*(*cur).ps.cast::<pg::IndexOnlyScanState>()).ioss_RelationDesc == index
        {
            (*cur).taken = true;
            *ordered = (*cur).ordered;
            *ordpair = (*cur).ordpair;
            *want = pg::bms_copy((*cur).want);
            (*cur).project
        } else {
            false
        }
    };
    #[unsafe(no_mangle)]
    pub sift_col_init() -> () => {
        vtbl_call!(sift_vtbl_f1_root, 1, ());
        crate::leaves::values::sift_syscache_register(pg::SysCacheIdentifier::CLAOID.0 as c_int, default_class_inval, 0);
        crate::leaves::values::sift_syscache_register(pg::SysCacheIdentifier::AMOID.0 as c_int, default_class_inval, 0);
        PREV_EXEC_START.with(|c| c.set(pg::ExecutorStart_hook));
        pg::ExecutorStart_hook = Some(col_executor_start);
        PREV_EXEC_FINISH.with(|c| c.set(pg::ExecutorFinish_hook));
        pg::ExecutorFinish_hook = Some(col_executor_finish);
        sift_col_scan_init();
        sift_cgord_strcmp.store((gord_strcmp as *const ()).cast_mut().cast(), Ordering::Relaxed);
        sift_cseg_probe_init();
        let kind = pg::add_reloption_kind();
        COL_RELOPT_KIND.with(|c| c.set(kind));
        vtbl_call!(sift_vtbl_runtime_crt, 12, (kind => pg::relopt_kind));
        sift_pg_base::pg::frame::global::call(|eb| {
            vtbl_call!(sift_vtbl_table_host_pg, 10, (kind => pg::relopt_kind, eb => *mut SiftErrBuf) -> SiftStatus)
        });
    };
    #[cfg(feature = "testing")]
    #[unsafe(no_mangle)]
    pub sift_col_test_reloptions(tab: *mut *const pg::relopt_parse_elt, n: *mut c_int) -> ConstHandle => {
        *tab = COL_RELOPT_TAB.0.as_ptr();
        *n = COL_RELOPT_TAB.0.len() as c_int;
        crate::am::tramps::am_col_amoptions(0, false).cast()
    };
}

extern_c_unwind_fns! {
    r3_hear_swap_xact_cb(ev: pg::XactEvent, _a: Handle) -> () => {
        sift_pg_base::pg::frame::global::call(|eb| {
            crate::track::swap::sift_rs_col_hear_swap_xact(
                ev == pg::XactEvent::XACT_EVENT_PRE_COMMIT,
                ev == pg::XactEvent::XACT_EVENT_ABORT,
                pg::GetTopTransactionIdIfAny() != 0,
                Some(eb),
            )
        });
    };
    ioss_query_done(arg: Handle) -> () => sift_rs_ioss_remove(arg);
    r3_clear_ric_cb(_a: Handle) -> () => crate::track::swap::sift_rs_col_ric_clear();
    plan_memo_reset_cb(arg: Handle) -> () => sift_rs_col_plan_memo_reset(arg);
    ioss_first(ps: *mut pg::PlanState) -> *mut pg::TupleTableSlot => {
        let mine = sift_rs_ioss_take_for_ps(ps.cast(), ioss_get_ps).cast::<IossWant>();
        let real = IOSS_REAL.with(Cell::get);
        let first_fn: unsafe extern "C-unwind" fn(*mut pg::PlanState) -> *mut pg::TupleTableSlot = ioss_first;
        if (*ps).ExecProcNode.is_some_and(|f| ptr::fn_addr_eq(f, first_fn)) { (*ps).ExecProcNode = real; }
        if (*ps).ExecProcNodeReal.is_some_and(|f| ptr::fn_addr_eq(f, first_fn)) { (*ps).ExecProcNodeReal = real; }
        let Some(real_fn) = real else { return ptr::null_mut() };
        if mine.is_null() {
            return real_fn(ps);
        }
        let outer = sift_rs_ioss_swap_cur(mine.cast());
        let mut eb = SiftErrBuf::default();
        let mut slot = ptr::null_mut();
        let st = sift_pg_base::pg::pg_try_eb(&mut eb, || { slot = real_fn(ps); });
        let _ = sift_rs_ioss_swap_cur(outer);
        if st != SiftStatus::Ok {
            sift_pg_base::pg::externs::sift_pg_raise_status(ptr::null_mut(), st, &eb);
        }
        slot
    };
    ioss_walk(ps: *mut pg::PlanState, context: Handle) -> bool => {
        let stmt = context.cast::<pg::PlannedStmt>();
        if !stmt.is_null()
            && (*stmt).commandType == pg::CmdType::CMD_SELECT
            && (*stmt).rowMarks.is_null()
            && !(*ps).ps_ProjInfo.is_null()
            && (*ps).subPlan.is_null()
            && (*ps).initPlan.is_null()
            && ((*ps).type_ == pg::NodeTag::T_IndexScanState || (*ps).type_ == pg::NodeTag::T_BitmapHeapScanState)
        {
            let ss = ps.cast::<pg::ScanState>();
            if !(*ss).ss_ScanTupleSlot.is_null() && (*(*ss).ss_ScanTupleSlot).tts_ops == f2_slot_ops() {
                let scan = (*ps).plan.cast::<pg::Scan>();
                let mut attrs: *mut pg::Bitmapset = ptr::null_mut();
                let mut want: *mut pg::Bitmapset = ptr::null_mut();
                pg::pull_varattnos((*scan).plan.targetlist.cast(), (*scan).scanrelid, &mut attrs);
                pg::pull_varattnos((*scan).plan.qual.cast(), (*scan).scanrelid, &mut attrs);
                let orig = if (*ps).type_ == pg::NodeTag::T_IndexScanState {
                    (*scan.cast::<pg::IndexScan>()).indexqualorig
                } else {
                    (*scan.cast::<pg::BitmapHeapScan>()).bitmapqualorig
                };
                pg::pull_varattnos(orig.cast(), (*scan).scanrelid, &mut attrs);
                if (*ps).type_ == pg::NodeTag::T_IndexScanState {
                    pg::pull_varattnos((*scan.cast::<pg::IndexScan>()).indexorderbyorig.cast(), (*scan).scanrelid, &mut attrs);
                }
                if !pg::bms_is_member(0 - pg::FirstLowInvalidHeapAttributeNumber, attrs) {
                    let _ = bms_pos_attrs(attrs, &mut want);
                    sift_f2_slot_set_want((*ss).ss_ScanTupleSlot, want);
                    pg::bms_free(want);
                } else {
                    pg::bms_free(attrs);
                }
            }
        }
        if (*ps).type_ == pg::NodeTag::T_IndexOnlyScanState {
            let ioss = ps.cast::<pg::IndexOnlyScanState>();
            let cur_real = IOSS_REAL.with(Cell::get);
            if (*ioss).ioss_ScanDesc.is_null()
                && (*(*(*ioss).ioss_RelationDesc).rd_rel).relam == crate::am::index_api::sift_col_am_oid()
                && (cur_real.is_none() || cur_real.zip((*ps).ExecProcNodeReal).is_some_and(|(a, b)| ptr::fn_addr_eq(a, b)))
            {
                let plan = (*ps).plan.cast::<pg::IndexOnlyScan>();
                let mut attrs: *mut pg::Bitmapset = ptr::null_mut();
                let qcx = (*(*ps).state).es_query_cxt.cast::<HostMemCtx>();
                McxtRef::from_raw(qcx).switch(|| {
                    let iw = pg::palloc0(size_of::<IossWant>()).cast::<IossWant>();
                    let rn = if !(*plan).indextlist.is_null() {
                        let te = (*(*(*plan).indextlist).elements).ptr_value.cast::<pg::TargetEntry>();
                        (*te).resname
                    } else {
                        ptr::null()
                    };
                    (*iw).ps = ps;
                    (*iw).ordpair = !rn.is_null() && CStr::from_ptr(rn) == COL_ORDERED_PAIR_MARK;
                    (*iw).ordered = (*iw).ordpair || (!rn.is_null() && CStr::from_ptr(rn) == COL_ORDERED_MARK);
                    pg::pull_varattnos((*plan).scan.plan.targetlist.cast(), pg::INDEX_VAR as u32, &mut attrs);
                    pg::pull_varattnos((*plan).scan.plan.qual.cast(), pg::INDEX_VAR as u32, &mut attrs);
                    pg::pull_varattnos((*plan).recheckqual.cast(), pg::INDEX_VAR as u32, &mut attrs);
                    (*iw).project = bms_pos_attrs(attrs, &mut (*iw).want) || (*iw).ordered;
                    if (*iw).ordered {
                        pg::bms_free((*iw).want);
                        (*iw).want = if (*iw).ordpair {
                            pg::bms_add_member(pg::bms_make_singleton(1), 2)
                        } else {
                            pg::bms_make_singleton(1)
                        };
                    }
                    sift_rs_ioss_add(iw.cast());
                    (*iw).gone = pg::MemoryContextCallback { func: Some(ioss_query_done), arg: iw.cast(), next: ptr::null_mut() };
                    pg::MemoryContextRegisterResetCallback(qcx.cast(), &raw mut (*iw).gone);
                });
                IOSS_REAL.with(|c| c.set((*ps).ExecProcNodeReal));
                (*ps).ExecProcNodeReal = Some(ioss_first);
            }
        }
        pg::planstate_tree_walker_impl(ps, Some(ioss_walk), context)
    };
    col_executor_start(qd: *mut pg::QueryDesc, eflags: c_int) -> () => {
        let writes = (*qd).operation != pg::CmdType::CMD_SELECT || (*(*qd).plannedstmt).hasModifyingCTE;
        if let Some(prev) = PREV_EXEC_START.with(Cell::get) {
            prev(qd, eflags);
        } else {
            pg::standard_ExecutorStart(qd, eflags);
        }
        if (eflags & (pg::EXEC_FLAG_EXPLAIN_ONLY as c_int)) == 0 {
            sift_col_ioss_want(qd);
            if (*(*qd).plannedstmt).parallelModeNeeded {
                crate::am::tramps::sift_col_flush_held();
            }
            if writes {
                vtbl_call!(sift_vtbl_f1_root, 2, (qd => *mut pg::QueryDesc));
            }
        }
    };
    col_executor_finish(qd: *mut pg::QueryDesc) -> () => {
        if (*qd).operation != pg::CmdType::CMD_SELECT || (*(*qd).plannedstmt).hasModifyingCTE {
            vtbl_call!(sift_vtbl_f1_root, 0, (qd => *mut pg::QueryDesc));
        }
        if let Some(prev) = PREV_EXEC_FINISH.with(Cell::get) {
            prev(qd);
        } else {
            pg::standard_ExecutorFinish(qd);
        }
    };
    collect_expr_refs(node: *mut pg::Node, context: Handle) -> bool => {
        let refs = &mut *context.cast::<ExprRefs>();
        if node.is_null() {
            return false;
        }
        if (*node).type_ == pg::NodeTag::T_ColumnRef {
            let cr = &*node.cast::<pg::ColumnRef>();
            let len = pg::list_length(cr.fields);
            if len > 0
                && let Some(last) = PgListRef::<pg::Node>::from_raw(cr.fields).get((len - 1) as usize)
                && (*last.as_ptr()).type_ == pg::NodeTag::T_String
                && CStr::from_ptr((*last.as_ptr().cast::<pg::String>()).sval) == CStr::from_ptr(refs.from)
            {
                if refs.n == refs.cap {
                    if !refs.locs.is_null() {
                        refs.cap *= 2;
                        refs.locs = pg::repalloc(refs.locs.cast(), (refs.cap as usize) * size_of::<c_int>()).cast();
                    } else {
                        refs.cap = 16;
                        refs.locs = pg::palloc((refs.cap as usize) * size_of::<c_int>()).cast();
                    }
                }
                opt_slice_mut(refs.locs, refs.cap.max(0) as usize)[refs.n as usize] = cr.location;
                refs.n += 1;
            }
            return false;
        }
        pg::raw_expression_tree_walker_impl(node, Some(collect_expr_refs), context)
    };
    route_amrescan(s: pg::IndexScanDesc, k: pg::ScanKey, nk: c_int, o: pg::ScanKey, no: c_int) -> () => {
        let ops = opt_slice(*(*s).opaque.cast::<*const u8>(), 216);
        let f: extern "C-unwind" fn(pg::IndexScanDesc, pg::ScanKey, c_int, pg::ScanKey, c_int) = *(&raw const ops[160]).cast();
        f(s, k, nk, o, no);
    };
    route_amgetbitmap(s: pg::IndexScanDesc, t: *mut pg::TIDBitmap) -> i64 => {
        let ops = opt_slice(*(*s).opaque.cast::<*const u8>(), 216);
        let f: extern "C-unwind" fn(pg::IndexScanDesc, *mut pg::TIDBitmap) -> i64 = *(&raw const ops[168]).cast();
        f(s, t)
    };
    route_amgettuple(s: pg::IndexScanDesc, d: pg::ScanDirection) -> bool => {
        let ops = opt_slice(*(*s).opaque.cast::<*const u8>(), 216);
        let f: extern "C-unwind" fn(pg::IndexScanDesc, pg::ScanDirection) -> bool = *(&raw const ops[176]).cast();
        f(s, d)
    };
    route_amendscan(s: pg::IndexScanDesc) -> () => {
        let ops = opt_slice(*(*s).opaque.cast::<*const u8>(), 216);
        let f: extern "C-unwind" fn(pg::IndexScanDesc) = *(&raw const ops[184]).cast();
        f(s);
    };
    route_ammarkpos(s: pg::IndexScanDesc) -> () => {
        let ops = opt_slice(*(*s).opaque.cast::<*const u8>(), 216);
        let f: extern "C-unwind" fn(pg::IndexScanDesc) = *(&raw const ops[200]).cast();
        f(s);
    };
    route_amrestrpos(s: pg::IndexScanDesc) -> () => {
        let ops = opt_slice(*(*s).opaque.cast::<*const u8>(), 216);
        let f: extern "C-unwind" fn(pg::IndexScanDesc) = *(&raw const ops[208]).cast();
        f(s);
    };
    col_translatestrategy(s: pg::StrategyNumber, _f: pg::Oid) -> c_int =>
        vtbl_call!(sift_vtbl_table_col_am, 8, (s => pg::StrategyNumber) -> c_int);
    col_translatecmptype(c: c_int, _f: pg::Oid) -> pg::StrategyNumber =>
        vtbl_call!(sift_vtbl_table_col_am, 7, (c => c_int) -> pg::StrategyNumber);
    #[unsafe(no_mangle)]
    pub sift_col_handler(_fcinfo: *mut pg::FunctionCallInfoBaseData) -> pg::Datum => {
        let am = sift_am_routine(COL_STRAT_ARRAY_OVERLAP, 1, true);
        if !AM_FNS_READY.with(Cell::get) {
            AM_FNS.with(|f| crate::am::tramps::sift_rs_col_am_fns(&mut f.borrow_mut()));
            AM_FNS_READY.with(|c| c.set(true));
        }
        let fns = AM_FNS.with(|f| *f.borrow());
        (*am).ambuild = *(&raw const fns[0]).cast();
        (*am).ambuildempty = *(&raw const fns[1]).cast();
        (*am).aminsert = *(&raw const fns[2]).cast();
        (*am).ambulkdelete = *(&raw const fns[3]).cast();
        (*am).amvacuumcleanup = *(&raw const fns[4]).cast();
        (*am).amcostestimate = *(&raw const fns[5]).cast();
        (*am).amoptions = *(&raw const fns[6]).cast();
        (*am).ambuildphasename = *(&raw const fns[7]).cast();
        (*am).amvalidate = *(&raw const fns[8]).cast();
        (*am).ambeginscan = *(&raw const fns[9]).cast();
        (*am).amcanreturn = *(&raw const fns[10]).cast();
        (*am).amrescan = Some(route_amrescan);
        (*am).amgetbitmap = Some(route_amgetbitmap);
        (*am).amgettuple = Some(route_amgettuple);
        (*am).ammarkpos = Some(route_ammarkpos);
        (*am).amrestrpos = Some(route_amrestrpos);
        (*am).amendscan = Some(route_amendscan);
        (*am).amsearcharray = true;
        (*am).amsearchnulls = true;
        (*am).amcaninclude = true;
        (*am).amcanunique = true;
        let creating = pg::creating_extension;
        let offers = if creating {
            false
        } else {
            let cached = COL_OFFERS_CACHE.with(Cell::get);
            if cached >= 0 {
                cached != 0
            } else {
                let mut o = false;
                sift_pg_base::pg::frame::global::call(|eb| {
                    vtbl_call!(sift_vtbl_table_col_am, 6, (creating => bool, &mut o => *mut bool, eb => *mut SiftErrBuf) -> SiftStatus)
                });
                COL_OFFERS_CACHE.with(|c| c.set(i8::from(o)));
                o
            }
        };
        sift_pg_sys::version::set_am_ordering(am, offers, Some(col_translatestrategy), Some(col_translatecmptype));
        pg::PointerGetDatum(am)
    };
}

sift_pg_base::pg_plain_fns! {
    key_base_type_c(ty: pg::Oid, typmod: *mut i32) -> *const pg::TypeCacheEntry => {
        let e = pg::lookup_type_cache(ty, pg::TYPECACHE_DOMAIN_BASE_INFO);
        if (*e).domainBaseType == 0 {
            e
        } else {
            if !typmod.is_null() { *typmod = (*e).domainBaseTypmod; }
            pg::lookup_type_cache((*e).domainBaseType, 0)
        }
    };
    bms_pos_attrs(attrs: *mut pg::Bitmapset, want_out: *mut *mut pg::Bitmapset) -> bool => {
        let mut want: *mut pg::Bitmapset = ptr::null_mut();
        let mut all_pos = true;
        let mut x = -1i32;
        loop {
            x = pg::bms_next_member(attrs, x);
            if x < 0 { break; }
            let att = x + pg::FirstLowInvalidHeapAttributeNumber;
            if att > 0 {
                want = pg::bms_add_member(want, att);
            } else {
                all_pos = false;
            }
        }
        pg::bms_free(attrs);
        *want_out = want;
        all_pos
    };
    oids_from_list(lst: *mut pg::List, n_out: *mut c_int) -> *mut pg::Oid => {
        let oids = PgOidList::from_raw(lst);
        let n = oids.len();
        let arr = if n > 0 { pg::palloc(n * size_of::<pg::Oid>()).cast::<pg::Oid>() } else { ptr::null_mut() };
        for (dst, oid) in opt_slice_mut(arr, n).iter_mut().zip(oids) {
            *dst = oid;
        }
        pg::list_free(lst);
        *n_out = n as c_int;
        arr
    };
    proj_parse_stmt(sql: *const c_char, nleaves: c_int, with: bool, filtered: bool) -> *mut pg::IndexStmt => {
        let raw = pg::raw_parser(sql, pg::RAW_PARSE_DEFAULT);
        let stmt = if pg::list_length(raw) == 1 {
            let rs = (*(*raw).elements).ptr_value.cast::<pg::RawStmt>();
            (*rs).stmt.cast::<pg::IndexStmt>()
        } else {
            ptr::null_mut()
        };
        if stmt.is_null()
            || (*stmt).type_ != pg::NodeTag::T_IndexStmt
            || pg::list_length((*stmt).indexParams) != nleaves
            || (!(*stmt).options.is_null()) != with
            || (!(*stmt).whereClause.is_null()) != filtered
            || !(*stmt).indexIncludingParams.is_null()
            || !(*stmt).tableSpace.is_null()
        {
            if pg::errstart(pg::ERROR as c_int, ptr::null()) {
                pg::errcode(pg::ERRCODE_INVALID_PARAMETER_VALUE as c_int);
                pg::errmsg_internal(c"a projection is not one CREATE INDEX statement: %s".as_ptr(), sql);
                pg::errdetail(c"Each column of a projection is one index element and its filter one expression.".as_ptr());
                pg::errfinish(c"pg_port.rs".as_ptr(), 0, c"proj_parse_stmt".as_ptr());
            }
        }
        stmt
    };
    th_lookup_func(missing_ok: bool) -> pg::Oid => {
        let nsp = pg::get_namespace_oid(c"sift".as_ptr(), missing_ok);
        let fn_oid = if nsp != 0 {
            pg::GetSysCacheOid(
                pg::SysCacheIdentifier::PROCNAMEARGSNSP.0 as c_int,
                pg::Anum_pg_proc_oid as i16,
                pg::PointerGetDatum(HEAR_FUNCTION),
                pg::PointerGetDatum(pg::buildoidvector(ptr::null(), 0)),
                pg::ObjectIdGetDatum(nsp),
                0,
            )
        } else {
            0
        };
        if fn_oid == 0 && !missing_ok {
            if pg::errstart(pg::ERROR as c_int, ptr::null()) {
                pg::errcode(pg::ERRCODE_INTERNAL_ERROR as c_int);
                pg::errmsg_internal(c"sift: function sift.%s() does not exist".as_ptr(), HEAR_FUNCTION);
                pg::errfinish(c"pg_port.rs".as_ptr(), 0, c"th_lookup_func".as_ptr());
            }
        }
        fn_oid
    };
    th_read_trigger(funcoid: pg::Oid, toid: pg::Oid, trigs: *mut *mut pg::List, row: bool) -> () => {
        let trel = pg::table_open(pg::TriggerRelationId, pg::AccessShareLock as c_int);
        let mut key = core::mem::MaybeUninit::<pg::ScanKeyData>::zeroed();
        pg::ScanKeyInit(key.as_mut_ptr(), pg::Anum_pg_trigger_oid as i16, pg::BTEqualStrategyNumber as u16, pg::F_OIDEQ, pg::ObjectIdGetDatum(toid));
        let scan = pg::systable_beginscan(trel, pg::TriggerOidIndexId, true, ptr::null_mut(), 1, key.as_mut_ptr());
        let tp = pg::systable_getnext(scan);
        if !tp.is_null() {
            let tg_bytes = &opt_slice((*tp).t_data.cast::<u8>(), (*tp).t_len as usize)[usize::from((*(*tp).t_data).t_hoff)..];
            let tg = &*tg_bytes.as_ptr().cast::<pg::FormData_pg_trigger>();
            if (i32::from(tg.tgtype) & (pg::TRIGGER_TYPE_DELETE | pg::TRIGGER_TYPE_UPDATE)) != 0 {
                let h = pg::palloc0(size_of::<HearTrigC>()).cast::<HearTrigC>();
                let tgdeferrable = tg_bytes[96] != 0;
                let tgenabled = tg_bytes[82];
                let tgattr_dim1 = i32::from_ne_bytes([tg_bytes[116], tg_bytes[117], tg_bytes[118], tg_bytes[119]]);
                let shape = tg.tgfoid == funcoid
                    && !tgdeferrable
                    && (i32::from(tg.tgtype) & (pg::TRIGGER_TYPE_BEFORE as i32 | pg::TRIGGER_TYPE_INSTEAD)) == 0
                    && ((i32::from(tg.tgtype) & (pg::TRIGGER_TYPE_ROW as i32)) != 0) == row
                    && tgattr_dim1 == 0;
                let t_infomask = (*(*tp).t_data).t_infomask;
                let frozen = (t_infomask & 0x0300u16) == 0x0300u16;
                let witness = (*(*tp).t_data).t_choice.t_heap.t_xmin;
                let events = if (i32::from(tg.tgtype) & pg::TRIGGER_TYPE_DELETE) != 0 { 1 } else { 0 }
                    | if (i32::from(tg.tgtype) & pg::TRIGGER_TYPE_UPDATE) != 0 { 2 } else { 0 };
                h.write(HearTrigC {
                    oid: toid,
                    relid: tg.tgrelid,
                    name: tg.tgname,
                    events,
                    shape,
                    ok: shape && tgenabled == pg::TRIGGER_FIRES_ALWAYS,
                    origin: shape && tgenabled == pg::TRIGGER_FIRES_ON_ORIGIN,
                    witness,
                    frozen,
                });
                *trigs = pg::lappend(*trigs, h.cast());
            }
        }
        pg::systable_endscan(scan);
        pg::table_close(trel, pg::AccessShareLock as c_int);
    };
    move_trigger_dep(from: pg::Oid, to: pg::Oid, trigger: pg::Oid) -> () => {
        let idx = pg::ObjectAddress { classId: pg::RelationRelationId, objectId: to, objectSubId: 0 };
        let trg = pg::ObjectAddress { classId: pg::TriggerRelationId, objectId: trigger, objectSubId: 0 };
        vtbl_call!(sift_vtbl_runtime_crt, 16, (pg::RelationRelationId => pg::Oid, from => pg::Oid, b'n' as c_int => c_int, pg::TriggerRelationId => pg::Oid, trigger => pg::Oid));
        vtbl_call!(sift_vtbl_runtime_crt, 16, (pg::TriggerRelationId => pg::Oid, trigger => pg::Oid, b'a' as c_int => c_int, pg::RelationRelationId => pg::Oid, from => pg::Oid));
        vtbl_call!(sift_vtbl_runtime_crt, 8, (&raw const idx => *const pg::ObjectAddress, &raw const trg => *const pg::ObjectAddress, b'n' as c_int => c_int));
    };
    suggest_doc(tree: Handle, walk: extern "C" fn(Handle, ConstHandle, bool, *mut bool, *mut SiftErrBuf) -> SiftStatus, mt: Handle, slot: *mut pg::TupleTableSlot, attno: i16, doc_cx: *mut HostMemCtx) -> bool => {
        let mut isnull = false;
        let d = pg::slot_getattr(slot, c_int::from(attno), &mut isnull);
        if (&raw const pg::InterruptPending).read_volatile() != 0 {
            pg::ProcessInterrupts();
        }
        if isnull {
            return false;
        }
        let mut cont = false;
        McxtRef::from_raw(doc_cx).switch(|| {
            let jb = pg::pg_detoast_datum(pg::DatumGetPointer(d));
            let pressure = sift_mem_pressure(mt, false) >= MEM_SOFT;
            sift_pg_base::pg::frame::global::call(|eb| walk(tree, jb.cast(), pressure, &mut cont, eb));
        });
        pg::MemoryContextReset(doc_cx.cast());
        cont
    };
    pub sift_cm_am_oid() -> u64 => u64::from((*sift_pg_base::pg::externs::sift_catalog()).col_am);
    pub attribute_info(desc: *mut sift_abi::PgTupleDesc, attno: i16) -> AttributeInfo => {
        let td = desc.cast::<pg::TupleDescData>();
        if attno < 1 || i32::from(attno) > (*td).natts {
            if pg::errstart(pg::ERROR as c_int, ptr::null()) {
                pg::errcode(pg::ERRCODE_INTERNAL_ERROR as c_int);
                pg::errmsg_internal(c"attribute_info: attno %d out of range".as_ptr(), c_int::from(attno));
                pg::errfinish(c"pg_port.rs".as_ptr(), 0, c"attribute_info".as_ptr());
            }
        }
        let a = pg::TupleDescAttr(td, (attno - 1) as usize);
        AttributeInfo {
            raw: a.cast(),
            name: (*a).attname.data.as_ptr(),
            type_oid: (*a).atttypid,
            collation: (*a).attcollation,
            len: (*a).attlen,
            typmod: (*a).atttypmod,
            by_value: (*a).attbyval,
            not_null: (*a).attnotnull,
        }
    };
    pub sift_r3_shm_notes_copy(copy: *mut CR3ShmNote) -> c_int => crate::gran::pg_port::sift_shm_notes_snapshot(copy.cast());
    pub sift_r3_opt_apply_aliases(o: *mut SiftColOptions) -> () => {
        let len = match pg::VARSIZE(o.cast()) {
            0 => size_of::<crate::am::relation_access::SiftColOptionsC>(),
            n => n,
        };
        let b = opt_slice_mut(o.cast::<u8>(), len);
        let read_i32 = |s: &[u8], off: usize| i32::from_ne_bytes([s[off], s[off + 1], s[off + 2], s[off + 3]]);
        let rollup = read_i32(b, 52);
        let rleaves = read_i32(b, 56);
        if rollup != 0 && b[rollup as usize] != 0 && !(rleaves != 0 && b[rleaves as usize] != 0) {
            b[56..60].copy_from_slice(&rollup.to_ne_bytes());
        }
        let rdims = read_i32(b, 64);
        let rcols = read_i32(b, 68);
        if rdims != 0 && b[rdims as usize] != 0 && !(rcols != 0 && b[rcols as usize] != 0) {
            b[68..72].copy_from_slice(&rdims.to_ne_bytes());
        }
    };
    pub sift_cm_option_fields(p0: Handle) -> CmOptionFields => {
        let len = match pg::VARSIZE(p0.cast()) {
            0 => size_of::<crate::am::relation_access::SiftColOptionsC>(),
            n => n,
        };
        let b = opt_slice(p0.cast::<u8>(), len);
        let read_i32 = |off: usize| i32::from_ne_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]);
        let ko = read_i32(164);
        let trk = read_i32(124);
        CmOptionFields {
            threshold: i64::from(read_i32(16)),
            scale: f64::from_ne_bytes([b[24], b[25], b[26], b[27], b[28], b[29], b[30], b[31]]),
            superunit: i64::from(read_i32(236)),
            order: if ko != 0 { b[ko as usize..].as_ptr().cast_mut().cast() } else { ptr::null_mut() },
            changes: if trk != 0 { b[trk as usize..].as_ptr().cast_mut().cast() } else { ptr::null_mut() },
        }
    };
    pub sift_cm_option_string(p0: Handle, field_id: i64) -> CmOptionString => {
        let len = match pg::VARSIZE(p0.cast()) {
            0 => size_of::<crate::am::relation_access::SiftColOptionsC>(),
            n => n,
        };
        let b = opt_slice(p0.cast::<u8>(), len);
        let o = COL_OPT_OFFS[field_id as usize];
        let off = i32::from_ne_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        CmOptionString {
            offset: i64::from(off),
            value: if off != 0 { b[off as usize..].as_ptr().cast_mut().cast() } else { ptr::null_mut() },
        }
    };
    pub cm_rel_info(rel: *mut HostRel) -> RelationInfo => {
        let r = &*rel.cast::<pg::RelationData>();
        let ix = r.rd_index;
        let am = (*r.rd_rel).relam;
        let cat = &*sift_pg_base::pg::externs::sift_catalog();
        RelationInfo {
            am,
            heap_oid: if !ix.is_null() { (*ix).indrelid } else { 0 },
            is_col: am == cat.col_am,
            file_number: r.rd_locator.relNumber,
            sift_am: cat.am,
            natts: if !ix.is_null() { (*ix).indnatts } else { 0 },
            nkeys: if !ix.is_null() { (*ix).indnkeyatts } else { 0 },
            created_in_xact: r.rd_createSubid != 0,
            plain_heap: (*r.rd_rel).relkind == b'r' as c_char && am == pg::HEAP_TABLE_AM_OID,
            valid: !ix.is_null() && (*ix).indisvalid,
            ready_and_live: !ix.is_null() && (*ix).indisready && (*ix).indislive,
            partitioned: (*r.rd_rel).relkind == b'I' as c_char,
            desc: r.rd_att.cast(),
            keys: if !ix.is_null() { (*ix).indkey.values.as_ptr() } else { ptr::null() },
            cache: r.rd_amcache,
            index_context: r.rd_indexcxt.cast(),
        }
    };
    pub sift_cm_set_cache(rel: Handle, cache: Handle) -> () => {
        (*rel.cast::<pg::RelationData>()).rd_amcache = cache;
    };
    pub sift_cm_backend_pid(number: i32) -> i32 => {
        if number >= 0 && number != pg::INVALID_PROC_NUMBER {
            let hdr = &*pg::ProcGlobal;
            opt_slice(hdr.allProcs, hdr.allProcCount as usize).get(number as usize).map_or(0, |p| p.pid)
        } else {
            0
        }
    };
    pub sift_r3_ix_rel_can_ios(rel: *mut HostRel, snap: *mut HostSnap) -> bool => {
        !rel.is_null()
            && (*(*rel.cast::<pg::RelationData>()).rd_rel).relam == pg::HEAP_TABLE_AM_OID
            && !snap.is_null()
            && (*snap.cast::<pg::SnapshotData>()).snapshot_type == pg::SnapshotType::SNAPSHOT_MVCC
    };
    pub sift_r3_pred_db_encoding_allows_like() -> bool =>
        pg::GetDatabaseEncoding() == pg::PG_UTF8 || pg::pg_database_encoding_max_length() <= 1;
    pub sift_r3_opt_super_fan_max() -> i64 =>
        sift_pg_base::c::sift_host_limit_get(c"super_fan_max".as_ptr(), SIFT_SUPER_MAX_FAN);
    pub sift_r3_pred_hash_bytes(data: *const u8, len: c_int) -> u32 =>
        if !data.is_null() { pg::hash_bytes(data, len) } else { 0 };
    pub sift_cm_trigger_info(fcinfo: Handle) -> CmTriggerInfo => {
        let fc = &*fcinfo.cast::<pg::FunctionCallInfoBaseData>();
        let ctx = fc.context;
        let event_trigger = !ctx.is_null() && (*ctx).type_ == pg::NodeTag::T_EventTriggerData;
        let trigger = !ctx.is_null() && (*ctx).type_ == pg::NodeTag::T_TriggerData;
        CmTriggerInfo {
            event_trigger,
            statement: if event_trigger { (*ctx.cast::<pg::EventTriggerData>()).parsetree.cast() } else { ptr::null_mut() },
            trigger,
            trigger_oid: if trigger { u64::from((*(*ctx.cast::<pg::TriggerData>()).tg_trigger).tgoid) } else { 0 },
            row: trigger && ((*ctx.cast::<pg::TriggerData>()).tg_event & (pg::TRIGGER_TYPE_ROW as u32)) != 0,
            format_one: (&raw const sift_col_f1_ops).cast_mut().cast(),
        }
    };
    pub sift_cm_th_register_swap_xact(b0: bool) -> () => {
        if b0 {
            pg::RegisterXactCallback(Some(r3_hear_swap_xact_cb), ptr::null_mut());
        } else {
            pg::UnregisterXactCallback(Some(r3_hear_swap_xact_cb), ptr::null_mut());
        }
    };
}

sift_pg_base::pg_try_status_fns! {
    pub sift_cm_cache_stats_init(fcinfo: Handle) => {
        let desc = (*(*fcinfo.cast::<pg::FunctionCallInfoBaseData>()).resultinfo.cast::<pg::ReturnSetInfo>()).setDesc;
        vtbl_call!(sift_vtbl_runtime_crt_host, 61, (desc => pg::TupleDesc, CACHE_TYPES.as_ptr() => *const pg::Oid, 8 => c_int, 8 => c_int));
    };
    pub sift_cm_proj_filter_served_pg(p0: Handle, p1: Handle, filter: Handle, result_out: *mut bool) => {
        let (heap, idx) = (p0.cast::<pg::RelationData>(), p1.cast::<pg::RelationData>());
        if !vtbl_call!(sift_vtbl_runtime_crt_host, 74, (pg::GetOuterUserId() => pg::Oid, (*heap).rd_id => pg::Oid) -> bool) {
            pg::aclcheck_error(pg::ACLCHECK_NO_PRIV, pg::OBJECT_TABLE, (*(*heap).rd_rel).relname.data.as_ptr());
        }
        let (mut uid, mut sec) = (0u32, 0i32);
        pg::GetUserIdAndSecContext(&mut uid, &mut sec);
        pg::SetUserIdAndSecContext((*(*heap).rd_rel).relowner, sec | (pg::SECURITY_RESTRICTED_OPERATION as c_int));
        let nest = pg::NewGUCNestLevel();
        let mut inner_eb = SiftErrBuf::default();
        let st = sift_pg_base::pg::pg_try_eb(&mut inner_eb, || {
            pg::RestrictSearchPath();
            let pred = pg::RelationGetIndexPredicate(idx);
            let sql = pg::psprintf(c"CREATE INDEX ON t USING sift_col (x) WHERE %s".as_ptr(), filter.cast::<c_char>());
            let ps = pg::make_parsestate(ptr::null_mut());
            *ps.cast::<*const c_char>().add(1) = sql;
            let nsi = pg::addRangeTableEntryForRelation(ps, heap, pg::AccessShareLock as c_int, ptr::null_mut(), false, true);
            pg::addNSItemToQuery(ps, nsi, true, true, true);
            let parsed = proj_parse_stmt(sql, 1, false, true);
            let expr = pg::transformWhereClause(ps, (*parsed).whereClause, pg::EXPR_KIND_INDEX_PREDICATE, c"WHERE".as_ptr());
            pg::assign_expr_collations(ps, expr);
            let evaled = pg::eval_const_expressions(ptr::null_mut(), expr);
            let canon = pg::canonicalize_qual(evaled.cast(), true);
            let conj = pg::make_ands_implicit(canon);
            pg::free_parsestate(ps);
            let mut attrs: *mut pg::Bitmapset = ptr::null_mut();
            let mut holds = true;
            pg::pull_varattnos(conj.cast(), 1, &mut attrs);
            let mut x = -1i32;
            while holds {
                x = pg::bms_next_member(attrs, x);
                if x < 0 { break; }
                let target = (x + pg::FirstLowInvalidHeapAttributeNumber) as i16;
                let ix = &*(*idx).rd_index;
                holds = opt_slice(ix.indkey.values.as_ptr(), ix.indnatts.max(0) as usize).contains(&target);
            }
            *result_out = if pred.is_null() {
                holds
            } else {
                pg::predicate_implied_by(pred, conj, false) && (pg::predicate_implied_by(conj, pred, false) || holds)
            };
        });
        pg::AtEOXact_GUC(false, nest);
        pg::SetUserIdAndSecContext(uid, sec);
        if st != SiftStatus::Ok {
            sift_pg_base::pg::externs::sift_pg_raise_status(ptr::null_mut(), st, &inner_eb);
        }
    };
    pub sift_r3_proj_validate_stmt(sql: *const c_char, nleaves: c_int, with: bool, filtered: bool) => {
        let _ = proj_parse_stmt(sql, nleaves, with, filtered);
    };
    pub sift_r3_pred_deconstruct_array_try(arr_datum: usize, out_elemtype: *mut u32, out_elems: *mut *mut usize, out_nulls: *mut *mut bool, out_n: *mut c_int) => {
        let arr = pg::pg_detoast_datum(pg::DatumGetPointer(arr_datum)).cast::<pg::ArrayType>();
        let at = (*arr).elemtype;
        let (mut len, mut byval, mut align) = (0i16, false, 0 as c_char);
        let (mut el, mut nl, mut n) = (ptr::null_mut(), ptr::null_mut(), 0i32);
        *out_elemtype = (*key_base_type_c(at, ptr::null_mut())).type_id;
        pg::get_typlenbyvalalign(at, &mut len, &mut byval, &mut align);
        pg::deconstruct_array(arr, at, c_int::from(len), byval, align, &mut el, &mut nl, &mut n);
        (*out_elems, *out_nulls, *out_n) = (el, nl, n);
    };
    pub sift_r3_opt_build_reloptions_try(reloptions: usize, validate: bool, out: *mut Handle) => {
        *out = pg::build_reloptions(
            reloptions,
            validate,
            COL_RELOPT_KIND.with(Cell::get),
            SIFT_COL_OPTIONS_SIZE,
            COL_RELOPT_TAB.0.as_ptr(),
            COL_RELOPT_TAB.0.len() as c_int,
        );
    };
    pub sift_cm_check_relation(indexoid: u64, am: Handle, check: bool, ck: Handle, heapallindexed: bool) => {
        vtbl_call!(sift_vtbl_runtime_crt_host, 71, (indexoid as u32 => pg::Oid, am => Handle, ptr::null() => *const c_char));
        if check {
            let mut ctx = [0u8; 200];
            let mut arg = ColCheckOps { indexoid: indexoid as u32, ops: ptr::null() };
            vtbl_call!(sift_vtbl_runtime_crt_host, 90, (arg.indexoid => pg::Oid));
            vtbl_call!(sift_vtbl_runtime_crt, 17, (ctx.as_mut_ptr().cast() => Handle, arg.indexoid => pg::Oid));
            let resolved = vtbl_call!(sift_vtbl_runtime_crt_host, 19, (ck => Handle, CHECK_WHOLE => c_int, sql_check_step_cb => extern "C" fn(Handle), (&raw mut arg).cast() => Handle) -> bool);
            vtbl_call!(sift_vtbl_runtime_host_pg, 24, (ctx.as_mut_ptr().cast() => Handle));
            if resolved {
                let check_fn: extern "C-unwind" fn(Handle, pg::Oid, bool) = *(&raw const opt_slice(arg.ops.cast::<u8>(), 280)[272]).cast();
                check_fn(ck, arg.indexoid, heapallindexed);
            }
        }
    };
    pub sift_cm_children(heap: Handle, p1: Handle, out_p2: *mut Handle, out_i1: *mut i64, out_u0: *mut u64) => {
        let mut origin: pg::Oid = 0;
        let mut n: c_int = 0;
        let lst = vtbl_call!(sift_vtbl_f1_conn, 6, (heap => Handle, p1 => Handle, &mut origin => *mut pg::Oid) -> *mut pg::List);
        *out_p2 = oids_from_list(lst, &mut n).cast();
        *out_i1 = i64::from(n);
        *out_u0 = u64::from(origin);
    };
    pub sift_cm_index_flags(oid: u32, attno: i16, flags: *mut CmIndexFlags) => {
        *flags = CmIndexFlags { live: false, unique: false, pair: false };
        let tuple = pg::SearchSysCache1(pg::SysCacheIdentifier::INDEXRELID, pg::ObjectIdGetDatum(oid));
        if !tuple.is_null() {
            let ix = &*opt_slice((*tuple).t_data.cast::<u8>(), (*tuple).t_len as usize)[usize::from((*(*tuple).t_data).t_hoff)..].as_ptr().cast::<pg::FormData_pg_index>();
            let plain = pg::heap_attisnull(tuple, pg::Anum_pg_index_indpred, ptr::null_mut());
            (*flags).live = ix.indislive;
            (*flags).unique = plain && ix.indisunique && ix.indnatts == 1 && *ix.indkey.values.as_ptr() == attno;
            (*flags).pair = plain && !ix.indisunique && ix.indnatts == 2 && ix.indnkeyatts == 2;
            pg::ReleaseSysCache(tuple);
            if (*flags).pair {
                let rel = pg::SearchSysCache1(pg::SysCacheIdentifier::RELOID, pg::ObjectIdGetDatum(oid));
                (*flags).pair = !rel.is_null() && !pg::heap_attisnull(rel, c_int::from(pg::Anum_pg_class_reloptions), ptr::null_mut());
                if !rel.is_null() { pg::ReleaseSysCache(rel); }
            }
        }
    };
    pub sift_cm_memo_context(b0: bool, result_out: *mut Handle) => {
        let cx = if b0 {
            crate::leaves::values::cache_create_context(c"sift cache plan memo".as_ptr())
        } else {
            crate::pg_prim::sift_mem_allocset_create(sift_pg_base::pg::externs::TopTransactionContext, c"sift planning memo".as_ptr()).cast()
        };
        *result_out = cx;
        if !b0 {
            let cb = PLAN_MEMO_CB.with(|c| {
                let p = c.get();
                if !p.is_null() { p } else {
                    let fresh = Box::into_raw(Box::new(pg::MemoryContextCallback { func: Some(plan_memo_reset_cb), arg: ptr::null_mut(), next: ptr::null_mut() }));
                    c.set(fresh);
                    fresh
                }
            });
            pg::MemoryContextRegisterResetCallback(cx.cast(), cb);
        }
    };
    pub sift_cm_option_pairs(rc: u64, out_p0: *mut Handle, out_i1: *mut i64) => {
        let defs = PgListRef::<pg::DefElem>::from_raw(pg::untransformRelOptions(rc as usize));
        let n = defs.len();
        let arr = if n > 0 { pg::palloc(n * size_of::<CDefPair>()).cast::<CDefPair>() } else { ptr::null_mut() };
        for (dst, def) in opt_slice_mut(arr, n).iter_mut().zip(defs.iter().flatten()) {
            *dst = CDefPair { name: (*def.as_ptr()).defname, val: pg::defGetString(def.as_ptr()) };
        }
        (*out_p0, *out_i1) = (arr.cast(), n as i64);
    };
    pub sift_cm_register_option(b1: bool, u0: u64, i1: i64, p0: Handle, p1: Handle, i2: i64, i3: i64, i4: i64, d0: f64, d1: f64, d2: f64, b0: bool, p2: Handle) => {
        let lm = if b1 { pg::AccessExclusiveLock as c_int } else { pg::ShareUpdateExclusiveLock as c_int };
        let k = u0 as u32;
        match i1 {
            0 => pg::add_int_reloption(k, p0.cast(), p1.cast(), i2 as c_int, i3 as c_int, i4 as c_int, lm),
            1 => pg::add_real_reloption(k, p0.cast(), p1.cast(), d0, d1, d2, lm),
            2 => pg::add_bool_reloption(k, p0.cast(), p1.cast(), b0, lm),
            3 => {
                let raw_v = if i2 == 26 {
                    sift_list_lookup_validate as *const ()
                } else {
                    crate::am::tramps::sift_rs_col_opt_validator_fn(i2 as c_int).cast()
                };
                let validator: pg::validate_string_relopt = if raw_v.is_null() { None } else { Some(*(&raw const raw_v).cast()) };
                pg::add_string_reloption(k, p0.cast(), p1.cast(), p2.cast(), validator, lm);
            }
            _ => {
                let (names, def) = if i1 == 4 { (ARRLEN_NAMES.0.as_ptr().cast_mut(), ARRLEN_AUTO) } else { (DICTLK_NAMES.0.as_ptr().cast_mut(), DICT_AUTO) };
                pg::add_enum_reloption(k, p0.cast(), p1.cast(), names, def, c"Valid values are \"auto\", \"on\" and \"off\".".as_ptr(), lm);
            }
        }
    };
    pub sift_r3_pred_extract_scankey_try(keys: *const pg::ScanKeyData, idx: c_int, idesc: *mut sift_abi::PgTupleDesc, out: *mut CScanKeyView) => {
        let k = &*keys.add(idx as usize);
        let td = idesc.cast::<pg::TupleDescData>();
        if k.sk_attno < 1 || i32::from(k.sk_attno) > (*td).natts {
            if pg::errstart(pg::ERROR as c_int, ptr::null()) {
                pg::errcode(pg::ERRCODE_INTERNAL_ERROR as c_int);
                pg::errmsg_internal(c"extract_scankey: attno %d out of range".as_ptr(), c_int::from(k.sk_attno));
                pg::errfinish(c"pg_port.rs".as_ptr(), 0, c"sift_r3_pred_extract_scankey_try".as_ptr());
            }
        }
        let att = pg::TupleDescAttr(td, (k.sk_attno - 1) as usize);
        let mut tm = (*att).atttypmod;
        let ty = key_base_type_c((*att).atttypid, &mut tm);
        let ct = (*ty).type_id;
        let at = if k.sk_subtype != 0 && k.sk_subtype != ct { (*key_base_type_c(k.sk_subtype, ptr::null_mut())).type_id } else { ct };
        out.write(CScanKeyView {
            sk_flags: k.sk_flags,
            sk_attno: k.sk_attno,
            sk_strategy: k.sk_strategy,
            sk_subtype: k.sk_subtype,
            sk_collation: k.sk_collation,
            sk_argument: k.sk_argument,
            coltype: ct,
            argtype: at,
            typmod: tm,
            att_typmod: (*att).atttypmod,
            is_range_type: (*ty).typtype == b'r' as c_char,
        });
    };
    pub sift_cm_track_context(result_out: *mut Handle) => {
        if !TRACK_HOOKED.with(Cell::get) {
            TRACK_HOOKED.with(|c| c.set(true));
            crate::leaves::values::sift_syscache_register(pg::SysCacheIdentifier::RELOID.0 as c_int, track_inval_cb, 0);
            sift_xact_callback(track_xact_cb, ptr::null_mut());
            sift_subxact_callback(track_subxact_cb, ptr::null_mut());
        }
        xact_touch();
        let mut cx = SERVED_CX.with(Cell::get);
        if cx.is_null() {
            cx = pg::AllocSetContextCreateInternal(
                sift_pg_base::pg::externs::TopTransactionContext.cast(),
                c"sift_col track cache".as_ptr(),
                pg::ALLOCSET_SMALL_MINSIZE as usize,
                pg::ALLOCSET_SMALL_INITSIZE as usize,
                pg::ALLOCSET_SMALL_MAXSIZE as usize,
            ).cast();
            SERVED_CX.with(|c| c.set(cx));
        }
        *result_out = cx.cast();
    };
    pub sift_cm_register_reset() => {
        let ap = pg::ActivePortal;
        let pcx = if !ap.is_null() { (*ap).portalContext } else { ptr::null_mut() };
        let cx = if !pcx.is_null() { pcx } else { sift_pg_base::pg::externs::TopTransactionContext.cast() };
        let cb = pg::MemoryContextAlloc(cx, size_of::<pg::MemoryContextCallback>()).cast::<pg::MemoryContextCallback>();
        cb.write(pg::MemoryContextCallback { func: Some(r3_clear_ric_cb), arg: ptr::null_mut(), next: ptr::null_mut() });
        pg::MemoryContextRegisterResetCallback(cx, cb);
    };
    pub sift_r3_th_create_trigger(relid: u32, index: *mut HostRel, ev: c_int) => {
        let fn_oid = th_lookup_func(false);
        let row = crate::am::connection_api::sift_col_track_ctid(index);
        let pfx = if ev == 3 { c"sift_track_" } else if (ev & 2) != 0 { c"sift_track_update_" } else { c"sift_track_delete_" };
        let inm = (*(*index.cast::<pg::RelationData>()).rd_rel).relname.data.as_ptr();
        let inm_len = sift_pg_base::cstr::cstr_bytes(inm).len();
        let clip = pg::pg_mbcliplen(inm, inm_len as c_int, (HEAR_NAME_MAX - pfx.to_bytes().len()) as c_int);
        let st = pg::palloc0(size_of::<pg::CreateTrigStmt>()).cast::<pg::CreateTrigStmt>();
        (*st).type_ = pg::NodeTag::T_CreateTrigStmt;
        let tt = pg::palloc0(size_of::<pg::TriggerTransition>()).cast::<pg::TriggerTransition>();
        (*tt).type_ = pg::NodeTag::T_TriggerTransition;
        (*tt).name = c"old_rows".as_ptr().cast_mut();
        (*tt).isTable = true;
        (*st).trigname = pg::psprintf(c"%s%.*s".as_ptr(), pfx.as_ptr(), clip, inm);
        (*st).relation = pg::makeRangeVar(pg::get_namespace_name(pg::get_rel_namespace(relid)), pg::get_rel_name(relid), -1);
        let fn1 = pg::makeString(c"sift".as_ptr().cast_mut()).cast();
        let fn2 = pg::makeString(HEAR_FUNCTION.cast_mut()).cast();
        (*st).funcname = pg::lappend(pg::list_make1_impl(pg::NodeTag::T_List, pg::ListCell { ptr_value: fn1 }), fn2);
        let arg_s = pg::makeString(pg::psprintf(c"%u".as_ptr(), (*index.cast::<pg::RelationData>()).rd_id)).cast();
        (*st).args = pg::list_make1_impl(pg::NodeTag::T_List, pg::ListCell { ptr_value: arg_s });
        (*st).row = row;
        (*st).timing = pg::TRIGGER_TYPE_AFTER as i16;
        (*st).events = (if (ev & 1) != 0 { pg::TRIGGER_TYPE_DELETE } else { 0 } | if (ev & 2) != 0 { pg::TRIGGER_TYPE_UPDATE } else { 0 }) as i16;
        (*st).transitionRels = if row { ptr::null_mut() } else { pg::list_make1_impl(pg::NodeTag::T_List, pg::ListCell { ptr_value: tt.cast() }) };
        let trig = vtbl_call!(sift_vtbl_runtime_crt, 7, (st => *mut pg::CreateTrigStmt, relid => pg::Oid, fn_oid => pg::Oid) -> pg::ObjectAddress);
        let idx = pg::ObjectAddress { classId: pg::RelationRelationId, objectId: (*index.cast::<pg::RelationData>()).rd_id, objectSubId: 0 };
        vtbl_call!(sift_vtbl_runtime_crt, 8, (&raw const idx => *const pg::ObjectAddress, &raw const trig => *const pg::ObjectAddress, b'n' as c_int => c_int));
    };
    pub sift_cm_th_direct_parents(u0: u64, out_p0: *mut Handle, out_i0: *mut i64) => {
        let rel = pg::table_open(pg::InheritsRelationId, pg::AccessShareLock as c_int);
        let mut key = core::mem::MaybeUninit::<pg::ScanKeyData>::zeroed();
        pg::ScanKeyInit(key.as_mut_ptr(), pg::Anum_pg_inherits_inhrelid as i16, pg::BTEqualStrategyNumber as u16, pg::F_OIDEQ, pg::ObjectIdGetDatum(u0 as u32));
        let scan = pg::systable_beginscan(rel, pg::InheritsRelidSeqnoIndexId, true, ptr::null_mut(), 1, key.as_mut_ptr());
        let mut dir: *mut pg::List = ptr::null_mut();
        loop {
            let tup = pg::systable_getnext(scan);
            if tup.is_null() { break; }
            let inh = &*opt_slice((*tup).t_data.cast::<u8>(), (*tup).t_len as usize)[usize::from((*(*tup).t_data).t_hoff)..].as_ptr().cast::<pg::FormData_pg_inherits>();
            dir = pg::lappend_oid(dir, inh.inhparent);
        }
        let mut n: c_int = 0;
        pg::systable_endscan(scan);
        pg::table_close(rel, pg::AccessShareLock as c_int);
        *out_p0 = oids_from_list(dir, &mut n).cast();
        *out_i0 = i64::from(n);
    };
    pub sift_r3_th_find_trigs(index: *mut HostRel, row: bool, out_list: *mut *mut PgList) => {
        *out_list = ptr::null_mut();
        let fn_oid = th_lookup_func(true);
        let mut trigs: *mut pg::List = ptr::null_mut();
        if fn_oid != 0 {
            let drel = pg::table_open(pg::DependRelationId, pg::AccessShareLock as c_int);
            let relid = (*index.cast::<pg::RelationData>()).rd_id;
            for pass in 0..2 {
                if !trigs.is_null() { break; }
                let mut key = [core::mem::MaybeUninit::<pg::ScanKeyData>::zeroed(), core::mem::MaybeUninit::<pg::ScanKeyData>::zeroed()];
                let (a0, a1, idx_id) = if pass == 0 {
                    (pg::Anum_pg_depend_classid, pg::Anum_pg_depend_objid, pg::DependDependerIndexId)
                } else {
                    (pg::Anum_pg_depend_refclassid, pg::Anum_pg_depend_refobjid, pg::DependReferenceIndexId)
                };
                pg::ScanKeyInit(key[0].as_mut_ptr(), a0 as i16, pg::BTEqualStrategyNumber as u16, pg::F_OIDEQ, pg::ObjectIdGetDatum(pg::RelationRelationId));
                pg::ScanKeyInit(key[1].as_mut_ptr(), a1 as i16, pg::BTEqualStrategyNumber as u16, pg::F_OIDEQ, pg::ObjectIdGetDatum(relid));
                let scan = pg::systable_beginscan(drel, idx_id, true, ptr::null_mut(), 2, key[0].as_mut_ptr());
                loop {
                    let tup = pg::systable_getnext(scan);
                    if tup.is_null() { break; }
                    let d = &*opt_slice((*tup).t_data.cast::<u8>(), (*tup).t_len as usize)[usize::from((*(*tup).t_data).t_hoff)..].as_ptr().cast::<pg::FormData_pg_depend>();
                    if d.refobjsubid == 0
                        && ((pass == 0 && d.refclassid == pg::TriggerRelationId && d.deptype == b'n' as c_char)
                            || (pass == 1 && d.classid == pg::TriggerRelationId && d.deptype == b'a' as c_char))
                    {
                        th_read_trigger(fn_oid, if pass == 0 { d.refobjid } else { d.objid }, &mut trigs, row);
                    }
                }
                pg::systable_endscan(scan);
            }
            pg::table_close(drel, pg::AccessShareLock as c_int);
        }
        *out_list = trigs.cast();
    };
    pub sift_r3_th_swap_pre_commit_one(origin: u32, copy_oid: u32, triggers: *const u32, ntriggers: c_int, done_out: *mut bool) => {
        *done_out = pg::get_index_isvalid(copy_oid);
        if *done_out && !pg::get_index_isvalid(origin) {
            let copy = pg::index_open(copy_oid, pg::NoLock as c_int);
            let sw = crate::track::host::sift_col_hear_find(copy.cast::<HostRel>().as_ref(), false).cast::<pg::List>();
            for t in PgListRef::<HearTrigC>::from_raw(sw).iter().flatten() {
                move_trigger_dep(copy_oid, origin, (*t.as_ptr()).oid);
            }
            for &trig in opt_slice(triggers, ntriggers.max(0) as usize) {
                move_trigger_dep(origin, copy_oid, trig);
            }
            pg::list_free_deep(sw);
            pg::index_close(copy, pg::NoLock as c_int);
        }
    };
    pub sift_r3_th_track_function(missing_ok: bool, out: *mut u32) => {
        *out = 0;
        *out = th_lookup_func(missing_ok);
    };
    pub sift_cm_names_expression_refs(p1: *const c_char, text: *const c_char, out_p2: *mut Handle, out_p3: *mut Handle, out_i0: *mut i64) => {
        let mut refs = ExprRefs { from: p1, locs: ptr::null_mut(), n: 0, cap: 0 };
        let sql = pg::psprintf(c"SELECT %s".as_ptr(), text);
        let stmts = pg::raw_parser(sql, pg::RAW_PARSE_DEFAULT);
        let stmt = if pg::list_length(stmts) == 1 {
            (*(*(*stmts).elements).ptr_value.cast::<pg::RawStmt>()).stmt
        } else {
            ptr::null_mut()
        };
        if stmt.is_null() || (*stmt).type_ != pg::NodeTag::T_SelectStmt {
            if pg::errstart(pg::ERROR as c_int, ptr::null()) {
                pg::errcode(pg::ERRCODE_SYNTAX_ERROR as c_int);
                pg::errmsg_internal(c"sift._names_expr: the argument is not one expression".as_ptr());
                pg::errfinish(c"pg_port.rs".as_ptr(), 0, c"sift_cm_names_expression_refs".as_ptr());
            }
        }
        pg::raw_expression_tree_walker_impl(stmt, Some(collect_expr_refs), (&raw mut refs).cast());
        (*out_p2, *out_p3, *out_i0) = (sql.cast(), refs.locs.cast(), i64::from(refs.n));
    };
    pub sift_cm_names_lookup_list(text: *const c_char, p1: Handle) => {
        let d = &*vtbl_call!(sift_vtbl_f2_scope_preagg_pdl_pg_lookup_ddl, 6, (text => *const c_char, c"".as_ptr() => *const c_char) -> *const SiftListLookupDeclC);
        p1.cast::<CListLookupItem>().write(CListLookupItem {
            list_path: d.list_path, fk: d.fk, schema0: d.schema[0], rel0: d.relation[0],
            entity_pk: d.entity_pk, entity_attr: d.entity_attr, schema1: d.schema[1], rel1: d.relation[1],
            lk_attr: d.lk_attr, key0: d.key[0], key1: d.key[1], raw0: d.raw[0], raw1: d.raw[1],
            out0: d.out[0], out1: d.out[1], where_sql: d.where_sql, bypass: d.bypass,
        });
    };
    pub sift_cm_names_sample(p0: Handle, p1: Handle, p2: Handle, walk_fn: Handle, i0: i64, i1: i64) => {
        let rel = p0.cast::<pg::RelationData>();
        let sample = p1.cast::<SiftColSampleC>();
        let walk: extern "C" fn(Handle, ConstHandle, bool, *mut bool, *mut SiftErrBuf) -> SiftStatus = *(&raw const walk_fn).cast();
        let (attno, count) = (i0 as i16, i1 as c_int);
        let mut docs: c_int = 0;
        let cur = sift_pg_base::pg::externs::CurrentMemoryContext;
        let tree_cx = crate::pg_prim::sift_mem_allocset_create(cur, c"sift suggest paths".as_ptr());
        let doc_cx = pg::AllocSetContextCreateInternal(
            cur.cast(),
            c"sift suggest document".as_ptr(),
            pg::ALLOCSET_SMALL_MINSIZE as usize,
            pg::ALLOCSET_SMALL_INITSIZE as usize,
            pg::ALLOCSET_SMALL_MAXSIZE as usize,
        ).cast::<HostMemCtx>();
        let mut mt = [0u64; 112 / 8];
        sift_mem_init_sub(mt.as_mut_ptr().cast(), c"col_suggest".as_ptr(), tree_cx, false, sift_pg_base::c::sift_host_mem_budget_bytes(SIFT_BUDGET_WORK_MEM as u8, 1, 1));
        if !sample.is_null() {
            let slot = pg::MakeSingleTupleTableSlot((*rel).rd_att, &raw const pg::TTSOpsHeapTuple);
            let nranges = (*sample).nranges.max(1);
            let quota = (count + nranges - 1) / nranges;
            let (mut range, mut got) = (-1i32, 0i32);
            for row in opt_slice((*sample).rows, (*sample).nrows.max(0) as usize) {
                if docs >= count { break; }
                if row.range != range { got = 0; range = row.range; }
                if got >= quota { continue; }
                pg::ExecStoreHeapTuple(row.tuple, slot, false);
                let hit = i32::from(suggest_doc(p2, walk, mt.as_mut_ptr().cast(), slot, attno, doc_cx));
                got += hit;
                docs += hit;
            }
            pg::ExecDropSingleTupleTableSlot(slot);
        } else {
            let nblocks = pg::RelationGetNumberOfBlocksInFork(rel, pg::ForkNumber::MAIN_FORKNUM);
            let heap = (*rel).rd_tableam == pg::GetHeapamTableAmRoutine();
            let nchunks = if heap { SAMPLE_CHUNKS.min(nblocks) } else { 1 };
            let slot = pg::table_slot_create(rel, ptr::null_mut());
            let tam = &*(*rel).rd_tableam;
            for ch in 0..nchunks {
                if docs >= count { break; }
                let quota = (count + (nchunks as c_int) - 1) / (nchunks as c_int);
                let mut got = 0i32;
                let scan = (tam.scan_begin.unwrap_unchecked())(rel, pg::GetActiveSnapshot(), 0, ptr::null_mut(), ptr::null_mut(), 1 | 64 | 256);
                if heap {
                    let start = ((u64::from(ch) * u64::from(nblocks)) / u64::from(nchunks)) as pg::BlockNumber;
                    let nblks = CHUNK_BLOCKS.min((nblocks / nchunks).max(1));
                    pg::heap_setscanlimits(scan, start, nblks);
                }
                while got < quota && (tam.scan_getnextslot.unwrap_unchecked())(scan, pg::ScanDirection::ForwardScanDirection, slot) {
                    got += i32::from(suggest_doc(p2, walk, mt.as_mut_ptr().cast(), slot, attno, doc_cx));
                }
                (tam.scan_end.unwrap_unchecked())(scan);
                docs += got;
            }
            pg::ExecDropSingleTupleTableSlot(slot);
        }
        sift_pg_base::pg::externs::MemoryContextDelete(doc_cx);
        sift_pg_base::pg::externs::MemoryContextDelete(tree_cx);
    };
}

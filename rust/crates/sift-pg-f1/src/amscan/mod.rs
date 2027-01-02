use crate::abi::ws::SiftColVecC;
use crate::core::ctest::SiftColPredC;
use crate::scan::SIFT_GORD_PIN_MAX;
use crate::table::col::api::SiftColDef;
use ::core::ffi::c_char;
use ::core::ffi::c_int;
use ::core::ffi::c_void;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::{McxtRef, PgVec};
pub mod core;
pub mod cost_ranges;
pub(crate) mod ord_merge;
pub mod ordered;
pub mod pg;
pub mod pg_cost_paths;
pub mod pg_ord_hooks;
pub mod pg_scan_itup;
pub(crate) mod plan_view;
pub use crate::consts::SIFT_CGORD_STR_MAX;
pub const GORD_TREE_MIN: c_int = 4;
pub use crate::consts::INDEX_MAX_KEYS;
pub const COL_LAZY_FIRST: u32 = 16;
pub const COL_LAZY_MAX: u32 = 512;
pub use crate::consts::SIFT_GORD_EXACT;
pub const SIFT_GORD_CHECK: c_int = 0;
pub const SIFT_GORD_DEAD: c_int = -1;
pub const SIFT_GORD_UNKNOWN: c_int = -2;
/// C-ABI mirror of `SiftOrdBound` (264 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftOrdBoundC {
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub slo: *const c_char,
    pub shi: *const c_char,
    pub slolen: u32,
    pub shilen: u32,
    pub slo_excl: bool,
    pub shi_excl: bool,
    pub npin: c_int,
    pub pinleaf: [c_int; SIFT_GORD_PIN_MAX],
    pub pinval: [i64; SIFT_GORD_PIN_MAX],
    pub nin: u32,
    pub in_arr: *const i64,
}
sift_pg_base::from_zeros!(SiftOrdBoundC);
#[repr(C)]
#[derive(Debug)]
pub(crate) struct ColScanOpaqueC {
    pub(crate) hdr_ops: *const c_void,
    pub(crate) cxt: *mut HostMemCtx,
    pub(crate) batch: *mut HostMemCtx,
    pub(crate) scx: *mut HostMemCtx,
    pub(crate) want: *mut c_void,
    pub(crate) project: bool,
    pub(crate) ordered: bool,
    pub(crate) ordpair: bool,
    pub(crate) state: *mut c_void,
}

#[derive(Debug)]
pub(crate) struct AmScan {
    cxt: *mut HostMemCtx,
    batch: *mut HostMemCtx,
    scx: *mut HostMemCtx,
    heap: *mut HostRel,
    dirty_rows: i64,
    source: ColumnScanSource,
    preds: Vec<SiftColPredC>,
    started: bool,
    unsat: bool,
    recheck: bool,
    first: Vec<c_int>,
    natts: c_int,
    defs: Vec<SiftColDef>,
    pos: usize,
    tids: PgVec<'static, CItemPointerData>,
    lazy: Option<u32>,
    vals: PgVec<'static, usize>,
    nulls: PgVec<'static, bool>,
    itup: *mut u8,
    project: bool,
    want: *mut c_void,
    ordered: bool,
    ordpair: bool,
    fetch: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    fast: Option<bool>,
    ftup: Option<::core::ptr::NonNull<[u8]>>,
    columns: Vec<FastColumn>,
    funit: bool,
    ord: Option<::core::ptr::NonNull<ordered::OrdScan>>,
    log: *mut sift_abi::HostF1Log,
}
#[derive(Debug, Default)]
struct FastColumn {
    attno: c_int,
    col: usize,
    offset: usize,
    vector: SiftColVecC,
}
use crate::scan::source::ColumnScanSource;
impl AmScan {
    fn new(header: &ColScanOpaqueC, cx: McxtRef<'static>) -> Self {
        use ::core::ptr::null_mut;
        Self {
            cxt: header.cxt,
            batch: header.batch,
            scx: header.scx,
            want: header.want,
            project: header.project,
            ordered: header.ordered,
            ordpair: header.ordpair,
            heap: null_mut(),
            dirty_rows: 0,
            source: ColumnScanSource::default(),
            preds: Vec::new(),
            started: false,
            unsat: false,
            recheck: false,
            first: Vec::new(),
            natts: 0,
            defs: Vec::new(),
            pos: 0,
            tids: PgVec::new_in(cx),
            lazy: None,
            vals: PgVec::new_in(cx),
            nulls: PgVec::new_in(cx),
            itup: null_mut(),
            fetch: null_mut(),
            slot: null_mut(),
            fast: None,
            ftup: None,
            columns: Vec::new(),
            funit: false,
            ord: None,
            log: null_mut(),
        }
    }
    fn open_heap(&mut self, oid: u32) -> Result<(), sift_host::SiftError> {
        use sift_pg_base::pg::{LockMode, OpenRel, TableRel};
        if self.heap.is_null() {
            self.heap = OpenRel::<TableRel>::open(oid, LockMode::ACCESS_SHARE)?.into_raw();
        }
        Ok(())
    }

    fn heap(&self) -> Result<&HostRel, sift_host::SiftError> {
        // SAFETY: only open_heap sets this field, and close_heap consumes the open.
        unsafe { self.heap.as_ref() }.ok_or_else(|| sift_host::SiftError::invariant("scan heap is not open"))
    }

    fn close_heap(&mut self) {
        let raw = ::core::mem::replace(&mut self.heap, ::core::ptr::null_mut());
        // SAFETY: the scan owns this open and keeps its lock until transaction end.
        drop(unsafe { sift_pg_base::pg::OpenRel::from_open(raw) });
    }
}

pub(crate) use crate::amscan::pg::{
    amendscan_finish_pg_try, amrescan_copy_keys, fetch_end_pg, gbuf_register, gdead_stat_add, noskip_enabled,
    ord_check_open_pg_try, ord_index_rel, ord_open_heap_first_pg_try, ord_snapshot, ord_spill_visit, ord_want_itup,
    ord_work_mem_kb,
};
pub use crate::common::{key_to_tid as key_to_tid_d, tid_to_key as tid_to_key_d};
pub(crate) use pg_ord_hooks::scan_init_pg;
pub(crate) use pg_scan_itup::{
    amcanreturn_pg_try, emit_tuple_pg_try, fill_batch_itup_pg_try, returns_str_pg, scan_begin_pg_try,
    tbm_add_tuples_try, tomb_hides_pg_try,
};

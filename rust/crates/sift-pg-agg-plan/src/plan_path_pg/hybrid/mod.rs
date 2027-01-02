//! Rust port of `postgres/plan/path/hybrid.c`.

pub(crate) mod cte_explain;
pub(crate) mod scope_cat;
pub(crate) mod star_plan;

use crate::pg::NodeOpt;
use crate::plan::abi::scope::CSiftScopeLeg;
use crate::plan::host::pg::try_pg;
use crate::plan::pb::exports::sift_scope_memo_register;
use core::cell::UnsafeCell;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_exec::abi::win_topn::CSiftCardStatsView;
use sift_pg_agg_exec::shared::plan::s1::S1Io;
use sift_pg_base::abi::agg_types::CSiftStoreSchemaFull;
use sift_pg_base::abi::shared_types::CCacheKind;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct SpecsMemoSlot {
    pub cx: *mut c_void,
    pub used: u64,
    pub index: u32,
    pub text: *mut c_void,
    pub specs: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct LegsMemoSlot {
    pub cx: *mut c_void,
    pub used: u64,
    pub index: u32,
    pub scope: c_int,
    pub gen_id: u64,
    pub n: c_int,
    pub legs: [CSiftScopeLeg; 2],
}

#[repr(C)]
struct SiftScopeMemoRing {
    ring: *mut c_void,
    stride: usize,
    n: c_int,
}

#[repr(C)]
struct ApHybPlanScratch {
    tsch: CSiftStoreSchemaFull,
    spec: CSiftAggSpec,
    pk: *mut c_void,
    scan_tlist: *mut c_void,
    group_exprs: *mut c_void,
}

struct BackendCell<T>(UnsafeCell<T>);
// SAFETY: PostgreSQL backend-local planner caches are only accessed on the main backend thread.
unsafe impl<T> Sync for BackendCell<T> {}

const EMPTY_SPECS_SLOT: SpecsMemoSlot =
    SpecsMemoSlot { cx: ptr::null_mut(), used: 0, index: 0, text: ptr::null_mut(), specs: ptr::null_mut() };

const EMPTY_LEG: CSiftScopeLeg = CSiftScopeLeg {
    rel: 0,
    member: 0,
    key: 0,
    btree: 0,
    pred: ptr::null_mut(),
    via_rel: 0,
    via_join: 0,
    via_member: 0,
    via_btree: 0,
    via_pred: ptr::null_mut(),
};

const EMPTY_LEGS_SLOT: LegsMemoSlot =
    LegsMemoSlot { cx: ptr::null_mut(), used: 0, index: 0, scope: 0, gen_id: 0, n: 0, legs: [EMPTY_LEG; 2] };

struct LegsMemoState {
    count: u32,
    gen_id: u64,
    seen_inval: u64,
    seen_xid: u32,
    seen_sub: u32,
    seen_cid: u32,
    reg: bool,
}

static SPECS_MEMO: BackendCell<[SpecsMemoSlot; 8]> = BackendCell(UnsafeCell::new([EMPTY_SPECS_SLOT; 8]));
static SPECS_COUNT: BackendCell<u32> = BackendCell(UnsafeCell::new(0));
static SPECS_REG: BackendCell<bool> = BackendCell(UnsafeCell::new(false));
static SPECS_RING: BackendCell<SiftScopeMemoRing> =
    BackendCell(UnsafeCell::new(SiftScopeMemoRing { ring: ptr::null_mut(), stride: size_of::<SpecsMemoSlot>(), n: 8 }));
static SPECS_KIND: BackendCell<CCacheKind> = BackendCell(UnsafeCell::new(CCacheKind {
    name: c"col_scope_specs".as_ptr(),
    oldest: None,
    evict_one: None,
    evict_all: None,
    counts: ptr::null_mut(),
    bytes: None,
    ctx: ptr::null_mut(),
}));

static LEGS_MEMO: BackendCell<[LegsMemoSlot; 4]> = BackendCell(UnsafeCell::new([EMPTY_LEGS_SLOT; 4]));
static LEGS_STATE: BackendCell<LegsMemoState> = BackendCell(UnsafeCell::new(LegsMemoState {
    count: 0,
    gen_id: 0,
    seen_inval: 0,
    seen_xid: 0,
    seen_sub: 0,
    seen_cid: 0,
    reg: false,
}));
static LEGS_RING: BackendCell<SiftScopeMemoRing> =
    BackendCell(UnsafeCell::new(SiftScopeMemoRing { ring: ptr::null_mut(), stride: size_of::<LegsMemoSlot>(), n: 4 }));
static LEGS_KIND: BackendCell<CCacheKind> = BackendCell(UnsafeCell::new(CCacheKind {
    name: c"col_scope_legs".as_ptr(),
    oldest: None,
    evict_one: None,
    evict_all: None,
    counts: ptr::null_mut(),
    bytes: None,
    ctx: ptr::null_mut(),
}));

#[repr(C)]
#[derive(Copy, Clone)]
struct SiftCardZone {
    min: i64,
    max: i64,
    nnull: u32,
    flags: u32,
}

#[repr(C)]
struct SiftCardStatsViewFull {
    total_live_rows: u64,
    total_granules: u64,
    total_bytes: u64,
    ncols: u32,
    nparts: u32,
    nfiles: u32,
    n_sample: u32,
    has_l0: bool,
    rows_from_pg: bool,
    cols: *const c_void,
    parts: *const c_void,
    sample: *const c_void,
    sample_zones: *const SiftCardZone,
    col_zones: *const *const SiftCardZone,
    ensure_col: Option<unsafe extern "C-unwind" fn(*const SiftCardStatsViewFull, u32)>,
}

unsafe extern "C" {
    fn sift_scope_memo_oldest(ctx: *mut c_void) -> u64;
    fn sift_scope_memo_evict_oldest(ctx: *mut c_void) -> bool;
}

unsafe extern "C-unwind" {
    fn sift_ap_s1_call(entry: u32, io: *mut S1Io);
    fn IsTransactionState() -> bool;
    fn AcceptInvalidationMessages();
    fn GetCurrentSubTransactionId() -> u32;
    #[cfg(feature = "testing")]
    static sift_ring_test_start: u32;
    #[cfg(feature = "testing")]
    fn sift_ring_test_note(site: *const core::ffi::c_char, at: u32);
}

fn ring_slot(count: &mut u32, len: u32, site: &'static CStr) -> c_int {
    #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
    let mut at = *count;
    *count = count.wrapping_add(1);
    #[cfg(feature = "testing")]
    unsafe {
        at = at.wrapping_add(sift_ring_test_start);
        sift_ring_test_note(site.as_ptr(), at);
    }
    #[cfg(not(feature = "testing"))]
    let _ = site;
    (at & (len - 1)) as c_int
}

pub(crate) fn specs_memo() -> *mut c_void {
    SPECS_MEMO.0.get().cast()
}

pub(crate) fn specs_memo_register() {
    unsafe {
        (*SPECS_RING.0.get()).ring = SPECS_MEMO.0.get().cast();
        let kind = &mut *SPECS_KIND.0.get();
        kind.oldest = Some(sift_scope_memo_oldest);
        kind.evict_one = Some(sift_scope_memo_evict_oldest);
        kind.ctx = SPECS_RING.0.get().cast();
        sift_scope_memo_register(&mut *SPECS_REG.0.get(), PgRef::from_raw(ptr::from_mut(kind).cast()));
    }
}

pub(crate) fn specs_memo_next() -> Result<c_int, SiftError> {
    try_pg(|| unsafe { ring_slot(&mut *SPECS_COUNT.0.get(), 8, c"specs_memo_ring") })
}

pub(crate) fn legs_memo() -> *mut c_void {
    LEGS_MEMO.0.get().cast()
}

unsafe fn legs_catmemo_gen() -> u64 {
    unsafe {
        let st = &mut *LEGS_STATE.0.get();
        let xid = sys::GetTopTransactionIdIfAny();
        let own = xid != 0;
        let sub = if own { GetCurrentSubTransactionId() } else { 0 };
        let cid = if own { sys::GetCurrentCommandId(false) } else { 0 };
        let inval = sys::SharedInvalidMessageCounter;
        if st.seen_inval != inval || st.seen_xid != xid || st.seen_sub != sub || st.seen_cid != cid {
            st.gen_id = st.gen_id.wrapping_add(1);
            st.seen_inval = inval;
            st.seen_xid = xid;
            st.seen_sub = sub;
            st.seen_cid = cid;
        }
        st.gen_id + 1
    }
}

pub(crate) fn legs_memo_begin() -> Result<u64, SiftError> {
    try_pg(|| unsafe {
        if IsTransactionState() {
            AcceptInvalidationMessages();
        }
        legs_catmemo_gen()
    })
}

pub(crate) fn legs_memo_valid(generation: u64) -> Result<bool, SiftError> {
    try_pg(|| unsafe { legs_catmemo_gen() == generation })
}

pub(crate) fn legs_memo_next() -> Result<c_int, SiftError> {
    try_pg(|| unsafe {
        (*LEGS_RING.0.get()).ring = LEGS_MEMO.0.get().cast();
        let kind = &mut *LEGS_KIND.0.get();
        kind.oldest = Some(sift_scope_memo_oldest);
        kind.evict_one = Some(sift_scope_memo_evict_oldest);
        kind.ctx = LEGS_RING.0.get().cast();
        let st = &mut *LEGS_STATE.0.get();
        sift_scope_memo_register(&mut st.reg, PgRef::from_raw(ptr::from_mut(kind).cast()));
        ring_slot(&mut st.count, 4, c"legs_memo_ring")
    })
}

pub(crate) fn card_zone(stats: *const c_void, col: u32, g: u32) -> [u64; 4] {
    unsafe {
        let s = &*stats.cast::<SiftCardStatsViewFull>();
        let z = if !s.col_zones.is_null() {
            if let Some(ensure) = s.ensure_col {
                ensure(s, col);
            }
            let cz = *s.col_zones.add(col as usize);
            if !cz.is_null() {
                *cz.add(g as usize)
            } else {
                SiftCardZone { min: i64::MIN, max: i64::MAX, nnull: 0, flags: 0 }
            }
        } else {
            *s.sample_zones.add((col as usize) * (s.n_sample as usize) + (g as usize))
        };
        [u64::from(z.nnull), u64::from(z.flags), z.min as u64, z.max as u64]
    }
}

pub(crate) unsafe fn spec_member_col(
    s: *const CSiftAggSpec,
    attno: c_int,
) -> sift_pg_base::abi::agg_types::CSiftAggCol {
    unsafe {
        let base = crate::abi::consts::SIFT_AGG_JMEMBER_VATT;
        let at = (attno - base) / 2;
        let jmembers = (*s).jmembers.cast::<sys::List>();
        let m = (*(*jmembers).elements.add(at as usize)).ptr_value.cast::<sys::List>();
        let i0 = (*(*(*m).elements.add(0)).ptr_value.cast::<sys::Integer>()).ival;
        let i1 = (*(*(*m).elements.add(1)).ptr_value.cast::<sys::Integer>()).ival;
        let i2 = (*(*(*m).elements.add(2)).ptr_value.cast::<sys::Integer>()).ival;
        sift_pg_base::abi::agg_types::CSiftAggCol {
            attno: i0,
            typid: i2 as u32,
            jleaf: i1 + 1,
            jmember: at + 1,
            jsonb_cast: (attno - base) % 2 == 1,
            ..Default::default()
        }
    }
}

pub(crate) unsafe fn spec_vatt_col(
    s: *const CSiftAggSpec,
    attno: c_int,
    typid: u32,
    scale: c_int,
) -> sift_pg_base::abi::agg_types::CSiftAggCol {
    let base = crate::abi::consts::SIFT_AGG_JMEMBER_VATT;
    if attno >= base && attno < 25_000 {
        unsafe { spec_member_col(s, attno) }
    } else {
        crate::plan::abi::unnest::vatt_col(attno, attno, typid, scale)
    }
}

pub(crate) unsafe fn pg_ereport_err(code: c_int, msg: &CStr, detail: Option<&CStr>, hint: Option<&CStr>) -> ! {
    unsafe {
        if sys::errstart_cold(sys::ERROR as c_int, ptr::null()) {
            sys::errcode(code);
            sys::errmsg(c"%s".as_ptr(), msg.as_ptr());
            if let Some(d) = detail {
                sys::errdetail(c"%s".as_ptr(), d.as_ptr());
            }
            if let Some(h) = hint {
                sys::errhint(c"%s".as_ptr(), h.as_ptr());
            }
            sys::errfinish(c"hybrid.rs".as_ptr(), 1, c"pg_ereport_err".as_ptr());
        }
        core::hint::unreachable_unchecked()
    }
}

pub(crate) fn card_ensure_col(stats: NodeOpt<'_>, column: u32) -> Result<(), SiftError> {
    try_pg(|| unsafe {
        let s = stats.as_ptr().cast::<CSiftCardStatsView>();
        if let Some(ensure) = (*s).ensure_col {
            ensure(s, column);
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_ap_hyb_pathlist(
    r: *mut sys::PlannerInfo,
    rel: *mut sys::RelOptInfo,
    _rti: sys::Index,
    rte: *mut sys::RangeTblEntry,
) {
    unsafe {
        let mut sc: ApHybPlanScratch = core::mem::zeroed();
        let mut io = S1Io {
            subject: r as usize as u64,
            input: rel as usize as u64,
            context: rte as usize as u64,
            target: ptr::from_mut(&mut sc) as usize as u64,
            ..Default::default()
        };
        sift_ap_s1_call(210, &mut io);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_ap_hyb_upper_paths(
    r: *mut sys::PlannerInfo,
    s: sys::UpperRelationKind,
    input: *mut sys::RelOptInfo,
    out: *mut sys::RelOptInfo,
    ex: *mut c_void,
) {
    unsafe {
        if s == sys::UpperRelationKind::UPPERREL_GROUP_AGG
            && !input.is_null()
            && (*input).reloptkind == sys::RelOptKind::RELOPT_BASEREL
        {
            let mut sc: ApHybPlanScratch = core::mem::zeroed();
            let mut io = S1Io {
                subject: r as usize as u64,
                input: input as usize as u64,
                context: out as usize as u64,
                target: ex as usize as u64,
                data: ptr::from_mut(&mut sc) as usize as u64,
                ..Default::default()
            };
            sift_ap_s1_call(211, &mut io);
        }
    }
}

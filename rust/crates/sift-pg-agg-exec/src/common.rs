use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::c::{sift_host_alloc, sift_host_free};
use crate::consts::*;
pub use crate::host::{sift_cache_delete_context, sift_cache_free};
use crate::pg::externs::sift_rs_owned_drop;
use crate::shared::exec::CSiftAggBudget;
use crate::shared::exec_abi_vec::CSiftVec;
pub use crate::shared::externs::{
    sift_cpg_mcxt_current as sift_r3_mcxt_current, sift_cpg_mcxt_switch as sift_r3_mcxt_switch,
};
use crate::shared::plan::bridge_ast::{AstBridgeOp, BMS_ADD_MEMBER, BMS_NUM_MEMBERS, PgAstBridge};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::agg::{
    SAGG_BOOL_AND, SAGG_C_DATUM, SAGG_C_NONE, SAGG_COUNT_ROWS, SAGG_GEN_PG, SAGG_OSA, SAGG_STDDEV_POP, SAGG_STRING_AGG,
};
use sift_abi::pg::{JSONBOID, NUMERICOID};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::ast::PgAstHost;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_core::sys::simd::agg_kern::SiftAggKernels;
#[inline]
pub const fn pg_sqlstate(a: u8, b: u8, c: u8, d: u8, e: u8) -> u32 {
    (((a - b'0') & 0x3F) as u32)
        | ((((b - b'0') & 0x3F) as u32) << 6)
        | ((((c - b'0') & 0x3F) as u32) << 12)
        | ((((d - b'0') & 0x3F) as u32) << 18)
        | ((((e - b'0') & 0x3F) as u32) << 24)
}
pub const ERRCODE_DIV_ZERO: u32 = pg_sqlstate(b'2', b'2', b'0', b'1', b'2');
pub const ERRCODE_DATETIME_RANGE: u32 = pg_sqlstate(b'2', b'2', b'0', b'0', b'8');
pub const ERRCODE_SUBSTRING: u32 = pg_sqlstate(b'2', b'2', b'0', b'1', b'1');
pub const ERRCODE_INSUFFICIENT_PRIV: u32 = pg_sqlstate(b'4', b'2', b'5', b'0', b'1');
pub const ERRCODE_INSUFFICIENT_RES: u32 = pg_sqlstate(b'5', b'3', b'0', b'0', b'0');
pub const ERRCODE_UNDEFINED_FUNC: u32 = pg_sqlstate(b'4', b'2', b'8', b'8', b'3');
#[repr(C)]
#[derive(Debug)]
pub struct CSiftOwnedHandle<T> {
    pub own: *mut c_void,
    pub rs: *mut T,
}
#[inline]
pub fn pg_run<T: Copy, F: FnOnce() -> Result<T, SiftError>>(default: T, f: F) -> T {
    unsafe {
        pg_global::result_out(default, |out| {
            *out = f()?;
            Ok(())
        })
    }
}
#[inline]
pub fn pg_run_void<F: FnOnce() -> Result<(), SiftError>>(f: F) {
    pg_run((), f);
}
#[inline]
pub unsafe fn pg_alloc_in<T>(
    cx: *mut sift_abi::HostMemCtx,
    count: usize,
    align: usize,
    zero: bool,
) -> Result<*mut T, SiftError> {
    let mut eb = SiftErrBuf::default();
    let bytes = count
        .max(1)
        .checked_mul(core::mem::size_of::<T>())
        .ok_or_else(|| SiftError::oom("allocation size overflow", ""))?;
    let p = unsafe { sift_host_alloc(cx.cast(), ptr::null_mut(), bytes, align, zero, &mut eb) };
    if p.is_null() {
        return Err(sift_pg_base::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(p.cast::<T>())
}
pub unsafe fn alloc_owned_wrapper<W, T>(
    cx: *mut sift_abi::HostMemCtx,
    rs: *mut T,
    drop_fn: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut W, SiftError> {
    unsafe {
        #[repr(C)]
        struct OwnedHead {
            own: *mut c_void,
            rs: *mut c_void,
        }
        let res = (|| -> Result<*mut W, SiftError> {
            let w = crate::abi::pg_leaves::mcxt_alloc0(cx.cast(), core::mem::size_of::<W>())?.cast::<OwnedHead>();
            (*w).rs = rs.cast();
            (*w).own =
                crate::abi::pg_leaves::c_try(|| crate::abi::externs::sift_rs_own(cx.cast(), rs.cast(), drop_fn))?;
            Ok(w.cast::<W>())
        })();
        if res.is_err() {
            drop_fn(rs.cast());
        }
        res
    }
}
#[inline]
pub unsafe fn free_owned_handle<T>(h: *mut CSiftOwnedHandle<T>) {
    if h.is_null() {
        return;
    }
    unsafe {
        sift_rs_owned_drop((*h).own.cast());
        sift_host_free(h);
    }
}
#[inline]
pub fn du_stats_ptr() -> *mut c_void {
    unsafe extern "C" {
        fn sift_du_counters() -> *mut c_void;
    }
    unsafe { sift_du_counters() }
}
#[inline]
pub fn host_limit(name: &core::ffi::CStr, def: i64) -> i64 {
    unsafe { crate::c::sift_host_limit_get(name.as_ptr(), def) }
}
#[inline]
pub fn pg_list_len(list: *const sift_abi::PgList) -> Result<usize, SiftError> {
    if list.is_null() {
        return Ok(0);
    }
    PgAstBridge.list_len(list as usize as u64)
}
#[inline]
pub fn pg_list_nth(list: *const sift_abi::PgList, idx: usize) -> Result<*mut c_void, SiftError> {
    Ok(crate::abi::pg_leaves::u64_p(PgAstBridge.list_nth(list as usize as u64, idx)?))
}
#[inline]
pub fn pg_list_free(list: *mut sift_abi::PgList) -> Result<(), SiftError> {
    if list.is_null() {
        return Ok(());
    }
    PgAstBridge.list_free(list as usize as u64)
}
#[inline]
pub fn pg_base_type(typid: u32) -> Result<u32, SiftError> {
    PgAstBridge.base_type(typid)
}
#[inline]
pub fn pg_coll_det(collid: u32) -> Result<bool, SiftError> {
    PgAstBridge.coll_det(collid)
}
#[inline]
pub fn pg_bms_add(bms: *mut sift_abi::PgBitmapset, member: c_int) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    let (set, member) = (bms as usize as u64, u64::from(member as u32));
    Ok(crate::abi::pg_leaves::u64_p(PgAstBridge.call1(AstBridgeOp::BmsOp as u32, set, member, BMS_ADD_MEMBER)?))
}
#[inline]
pub fn pg_bms_count(bms: *const sift_abi::PgBitmapset) -> Result<c_int, SiftError> {
    if bms.is_null() {
        return Ok(0);
    }
    Ok(PgAstBridge.call1(AstBridgeOp::BmsOp as u32, bms as usize as u64, 0, BMS_NUM_MEMBERS)? as i32)
}
#[inline]
pub fn pg_bms_next(bms: *const sift_abi::PgBitmapset, prev: c_int) -> Result<c_int, SiftError> {
    if bms.is_null() {
        return Ok(-1);
    }
    Ok(PgAstBridge.call1(AstBridgeOp::BmsNext as u32, bms as usize as u64, prev as i64 as u64, 0)? as i64 as i32)
}
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::server::sift_host_mcxt_register_cb;
pub use sift_pg_base::pg::server::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};
#[inline]
pub unsafe fn sift_dir_free(snap: *mut sift_abi::handles::SiftDirSnapshot) {
    unsafe { crate::host::sift_dir_free(snap) };
}
#[inline]
pub unsafe fn aggk() -> &'static SiftAggKernels {
    unsafe { &*crate::vexpr::agg_kern::sift_aggk.load(core::sync::atomic::Ordering::Acquire) }
}
pub use crate::abi::vec::make_strview;
pub use crate::views::{DictView, PipeView, SelView, VecView, VecViewMut};
pub use sift_pg_base::guard::opt_slice;
#[inline]
pub const fn agg_class_of_oid(typid: u32) -> u32 {
    match typid {
        INT2OID | INT4OID | DATEOID => SAGG_C_I32,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID | NUMERICOID => SAGG_C_I64,
        FLOAT4OID | FLOAT8OID => SAGG_C_F64,
        BOOLOID => SAGG_C_BOOL,
        TEXTOID | VARCHAROID => SAGG_C_TEXT,
        _ => SAGG_C_NONE,
    }
}
#[inline]
pub const fn agg_col_class(typid: u32, scale: i32) -> u32 {
    if scale == SIFT_AGG_SCALE_DATUM || typid == JSONBOID { SAGG_C_DATUM } else { agg_class_of_oid(typid) }
}
#[inline]
pub const fn agg_kind_distinct(kind: u32) -> bool {
    kind == SAGG_COUNT_DISTINCT || kind == SAGG_SUM_DISTINCT || kind == SAGG_AVG_DISTINCT
}
#[inline]
pub const fn agg_is_gen(kind: u32) -> bool {
    kind == SAGG_GEN_PG || kind == SAGG_OSA
}
#[inline]
pub const fn agg_is_text_mm(kind: u32, typid: u32) -> bool {
    (kind == SAGG_MIN || kind == SAGG_MAX) && agg_class_of_oid(typid) == SAGG_C_TEXT
}
#[inline]
pub const fn agg_is_ext(kind: u32, typid: u32) -> bool {
    (kind >= SAGG_STDDEV_POP && kind <= SAGG_BOOL_AND)
        || kind == SAGG_COUNT_ROWS
        || kind == SAGG_STRING_AGG
        || agg_is_text_mm(kind, typid)
}
#[inline]
pub(crate) const fn acc_count(a: &CSiftAggCall, acc: &Acc) -> i64 {
    if a.kind == SAGG_COUNT_DISTINCT { acc.v0 as i64 + (acc.aux != 0) as i64 } else { acc.n + acc.aux }
}
#[inline]
pub const fn int_width_of_oid(typid: u32) -> u8 {
    match typid {
        BOOLOID => 1,
        INT2OID => 2,
        INT4OID | DATEOID => 4,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => 8,
        _ => 0,
    }
}
#[inline]
pub unsafe fn vec_int_at(v: &CSiftVec, r: usize) -> i64 {
    unsafe { VecView::with_len(v, r + 1) }.int_at(r)
}
#[inline]
pub unsafe fn vec_is_valid(v: &CSiftVec, r: usize) -> bool {
    unsafe { VecView::with_len(v, r + 1) }.is_valid(r)
}
#[inline]
pub unsafe fn vec_is_nan(v: &CSiftVec, r: usize) -> bool {
    unsafe { VecView::with_len(v, r + 1) }.is_nan(r)
}
#[inline]
pub fn batch_sel_all(n: u16) -> crate::abi::vec::CSiftBatchSel {
    let mut bs = crate::abi::vec::CSiftBatchSel {
        mask: [0u64; 32],
        n_raw: n,
        n_active: n,
        all_active: true,
        has_sel: false,
        sel: [0u16; sift_vec::VEC_LEN + 8],
    };
    let full = (n as usize) >> 6;
    bs.mask[..full].fill(u64::MAX);
    let rem = (n as usize) & 63;
    if rem != 0 {
        bs.mask[full] = (1u64 << rem) - 1;
    }
    bs
}
#[inline(always)]
pub fn iter_bits(mut word: u64) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        if word == 0 {
            return None;
        }
        let bit = word.trailing_zeros() as usize;
        word &= word - 1;
        Some(bit)
    })
}
#[derive(Debug)]
pub struct ByteCursor<'a> {
    buf: &'a mut [u8],
    pos: usize,
}
impl<'a> ByteCursor<'a> {
    #[inline]
    pub fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    #[inline]
    pub fn put_bytes(&mut self, src: &[u8]) {
        let end = self.pos + src.len();
        self.buf[self.pos..end].copy_from_slice(src);
        self.pos = end;
    }
    #[inline]
    pub fn put_u32(&mut self, v: u32) {
        self.put_bytes(&v.to_ne_bytes());
    }
    #[inline]
    pub fn put_u64(&mut self, v: u64) {
        self.put_bytes(&v.to_ne_bytes());
    }
    #[inline]
    pub fn put_zero(&mut self, n: usize) {
        let end = self.pos + n;
        self.buf[self.pos..end].fill(0);
        self.pos = end;
    }
    #[inline]
    pub unsafe fn put_pod<T: Copy>(&mut self, v: &T) {
        let bytes = unsafe { opt_slice(core::ptr::from_ref(v).cast::<u8>(), core::mem::size_of::<T>()) };
        self.put_bytes(bytes);
    }
    #[inline]
    pub fn pos(&self) -> usize {
        self.pos
    }
}
#[inline]
fn agg_item_reads_input(kind: u32, nxcols: c_int) -> bool {
    if kind == SAGG_COUNT_STAR || kind == SAGG_GROUPING {
        return false;
    }
    if nxcols > 0 {
        return true;
    }
    matches!(
        kind,
        SAGG_COUNT
            | SAGG_SUM
            | SAGG_AVG
            | SAGG_MIN
            | SAGG_MAX
            | SAGG_SUM_DISTINCT
            | SAGG_AVG_DISTINCT
            | SAGG_COUNT_DISTINCT
    )
}
/// Whether NaN may stand in argument vector `v` for a value that `v` cannot hold.
///
/// # Safety
/// `spec.agg` points to `spec.naggs` calls.
pub unsafe fn vec_takes_nan(spec: &CSiftAggSpec, v: i32) -> bool {
    let Ok(at) = usize::try_from(v) else {
        return false;
    };
    let (calls, filters, of_general) = unsafe {
        let general = crate::generic::exports::sift_agg_vec_of_gen(core::ptr::from_ref(spec).cast(), v);
        (spec.calls(), spec.filter_vec()..spec.vectors(), general)
    };
    if filters.contains(&at) {
        let filter = &spec.fcol[at - filters.start];
        return filter.typid == NUMERICOID && filter.derive == 0;
    }
    at >= 2 * calls.len()
        || calls.get(at).is_some_and(|call| agg_item_reads_input(call.kind, call.nxcols))
        || of_general
}
#[inline]
pub unsafe fn budget_update(budget: *mut CSiftAggBudget, comp: usize, tracked: &mut u64, cur: u64) {
    let prev = *tracked;
    if budget.is_null() {
        *tracked = cur;
        return;
    }
    let b = unsafe { &mut *budget };
    if cur >= prev {
        let add = cur - prev;
        b.comp_cur[comp] = b.comp_cur[comp].wrapping_add(add);
        b.reserved = b.reserved.wrapping_add(add);
        if b.comp_cur[comp] > b.comp_peak[comp] {
            b.comp_peak[comp] = b.comp_cur[comp];
        }
        if b.reserved > b.peak_total {
            b.peak_total = b.reserved;
        }
    } else {
        let sub = prev - cur;
        b.comp_cur[comp] = b.comp_cur[comp].saturating_sub(sub);
        b.reserved = b.reserved.saturating_sub(sub);
    }
    *tracked = cur;
}
#[inline]
pub unsafe fn alloc_pg_bytes(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut u8 {
    unsafe { crate::abi::vec::sift_host_alloc_huge(cx, bytes.max(1), align, zero, err) }
}
#[inline]
pub unsafe fn pg_alloc_bytes(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    let p = unsafe { alloc_pg_bytes(cx, bytes, align, zero, &mut eb) };
    if p.is_null() {
        return Err(sift_pg_base::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(p)
}
#[inline]
pub unsafe fn realloc_pg_bytes(ptr: *mut u8, new_bytes: usize, err: *mut SiftErrBuf) -> *mut u8 {
    unsafe { crate::abi::vec::sift_host_realloc_huge(ptr, new_bytes.max(1), err) }
}
#[inline]
pub unsafe fn pg_realloc_bytes(ptr: *mut u8, new_bytes: usize) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    let p = unsafe { realloc_pg_bytes(ptr, new_bytes, &mut eb) };
    if p.is_null() {
        return Err(sift_pg_base::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(p)
}
#[inline]
pub const fn ht_bytes(ht: &crate::abi::vec::CSiftSaltedHT) -> u64 {
    (ht.capacity as u64) * (core::mem::size_of::<crate::abi::vec::CSiftAggSlot64>() as u64 + 1)
        + (ht.ext_cap as u64) * (ht.ext_stride as u64)
        + ht.arena_cap
}
#[inline]
pub fn set_err(err: *mut SiftErrBuf, status: sift_abi::SiftStatus, msg: &str) {
    crate::abi::vec::write_err_buf(err, status, msg, None, None);
}
pub(crate) unsafe fn status(result: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    result.map_or_else(|e| unsafe { crate::guard::write_error(err, &e) }, |()| SiftStatus::Ok)
}
#[inline]
pub(crate) fn ht_next_occupied(ht: &crate::abi::vec::CSiftSaltedHT, pos: u32) -> u32 {
    for p in (pos..ht.capacity).step_by(8) {
        let word = unsafe { ht.ctrl.add(p as usize).cast::<u64>().read_unaligned() };
        let occupied = u64::from_le(word) & 0x8080_8080_8080_8080;
        if occupied != 0 {
            return (p + occupied.trailing_zeros() / 8).min(ht.capacity);
        }
    }
    ht.capacity
}
#[inline]
pub(crate) fn ht_occupied_iter(ht: &crate::abi::vec::CSiftSaltedHT) -> impl Iterator<Item = u32> + '_ {
    core::iter::successors(Some(ht_next_occupied(ht, 0)), move |&idx| Some(ht_next_occupied(ht, idx + 1)))
        .take_while(move |&idx| idx < ht.capacity)
}

pub use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};
pub use crate::abi::pg_req::{ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INVALID_PARAM, ERRCODE_WRONG_OBJECT_TYPE};
pub(crate) use crate::abi::pg_req::{ERRCODE_OBJ_NOT_IN_PREREQ, ERRCODE_UNDEFINED_COLUMN};
use crate::abi::pg_req::{RootLimit, RootOptions, RootPage, RootRelation};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{LockMode, OpenRel};
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::Node;
use std::ffi::CString;
pub fn cstr_of(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new(s.replace('\0', "")).unwrap_or_default())
}
/// Writes a line to the server log, for `log_min_messages = debug1` unless `always`.
pub(crate) fn log_build(always: bool, text: &str) -> Result<(), SiftError> {
    // SAFETY: the text ends with a zero byte.
    unsafe { crate::leaf::pg::build_log(always, cstr_of(text).as_ptr()) }
}
fn pg_emit_msg(
    is_error: bool,
    code: u32,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    let cm = cstr_of(msg);
    let cd = detail.map(cstr_of);
    let ch = hint.map(cstr_of);
    let mut r = pg_leaf!(RootLimit; i32s_0: 2, i32s_2: code as i32, p0: cm.as_ptr().cast_mut(), p1: cd .as_ref() .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut()), p2: ch .as_ref() .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut()), b0: is_error);
    unsafe { r.try_call() }
}
pub(crate) fn pg_notice(msg: &str, detail: Option<&str>, hint: Option<&str>) -> Result<(), SiftError> {
    pg_emit_msg(false, 0, msg, detail, hint)
}
pub fn pg_error(code: u32, msg: &str, detail: Option<&str>, hint: Option<&str>) -> Result<(), SiftError> {
    pg_emit_msg(true, code, msg, detail, hint)
}
pub(crate) fn pg_corrupt(index: &HostRel, msg: &str) -> Result<(), SiftError> {
    let cm = cstr_of(msg);
    let mut r = pg_leaf!(RootLimit; i32s_0: 3, p0: index.as_ptr(), p1: cm.as_ptr().cast_mut(), b0: true);
    unsafe { r.try_call() }
}
pub(crate) fn pg_option_err(opt: &CStr, val: Option<&CStr>, msg: &CStr) -> Result<(), SiftError> {
    let mut r = pg_leaf!(RootLimit; i32s_0: 3, p0: opt.as_ptr().cast_mut(), p1: val.map_or(ptr::null_mut(), |v| v.as_ptr().cast_mut()), p2: msg.as_ptr().cast_mut(), b0: false);
    unsafe { r.try_call() }
}
#[derive(Copy, Clone, Default, Debug)]
pub struct RelMetaInfo<'a> {
    pub oid: u32,
    pub relnum: u32,
    pub nsp: u32,
    pub syshash: u32,
    pub indrelid: u32,
    pub opcintype0: u32,
    pub relkind: c_char,
    pub natts: i32,
    pub nkeyatts: i32,
    pub name: &'a core::ffi::CStr,
    pub indkey: &'a [i16],
    pub opfamily: &'a [u32],
    pub indcollation: &'a [u32],
    pub known_out: bool,
    pub is_heap_am: bool,
    pub indisvalid: bool,
    pub indisunique: bool,
    pub is_col_index: bool,
    pub is_ready: bool,
    pub relam: u32,
}
pub fn rel_meta_info(rel: &HostRel) -> Result<RelMetaInfo<'_>, SiftError> {
    unsafe {
        let r = pg_leaf!(RootRelation; p0: rel.as_ptr()).try_run()?;
        Ok(RelMetaInfo {
            oid: r.u32s_0,
            relnum: r.u32s_1,
            nsp: r.u32s_2,
            syshash: r.u32s_3,
            indrelid: r.u32s_4,
            opcintype0: r.u32s_5,
            relkind: r.i32s_1 as c_char,
            natts: r.i32s_2,
            nkeyatts: r.i32s_3,
            name: core::ffi::CStr::from_ptr(r.p1.cast()),
            indkey: crate::guard::opt_slice(r.p3.cast(), r.i32s_2.max(0) as usize),
            opfamily: crate::guard::opt_slice(r.p4.cast(), r.i32s_3.max(0) as usize),
            indcollation: crate::guard::opt_slice(r.p5.cast(), r.i32s_3.max(0) as usize),
            known_out: r.b0,
            is_heap_am: r.b1,
            indisvalid: r.b2,
            indisunique: r.b3,
            is_col_index: r.b4,
            is_ready: r.b5,
            relam: r.u64s_0 as u32,
        })
    }
}
pub(crate) struct OwnedCacheCtx(pub(crate) core::ptr::NonNull<HostMemCtx>);
pub(crate) fn cache_delete_context(cx: OwnedCacheCtx) {
    unsafe { crate::host::sift_cache_delete_context(cx.0.as_ptr()) };
}
pub(crate) fn rel_exists(oid: u32) -> bool {
    crate::leaf::pg::search_sys_cache_exists1(u64::from(oid)).unwrap_or(0) != 0
}
pub(crate) fn opt_cstr(rel: &HostRel, which: i32) -> Option<&CStr> {
    unsafe {
        let p = crate::common::global_result_out(ptr::null(), |out| {
            *out = pg_leaf!(RootOptions; i32s_0: 1, p0: rel.as_ptr(), i32s_2: which).try_run()?.p1.cast::<c_char>();
            Ok(())
        });
        (!p.is_null()).then(|| CStr::from_ptr(p))
    }
}
pub(crate) fn dir_version(index: &HostRel) -> Result<u32, SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::store::abi::sift_dir_version(index)) }
}
pub(crate) fn f1_limit_get(name: &CStr, def: i64) -> i64 {
    unsafe {
        crate::common::global_result_out(def, |out| {
            *out = pg_leaf!(RootLimit; i32s_0: 0, p0: name.as_ptr().cast_mut(), i64s_0: def).try_run()?.i64s_1;
            Ok(())
        })
    }
}
pub(crate) fn f1_log_string_overflow_rs(id: c_int, attno: c_int, path: Option<&CStr>, budget: i64) {
    let p_str = path.and_then(|p| p.to_str().ok()).unwrap_or("");
    let sep = if p_str.is_empty() { "" } else { " path " };
    let msg = format!(
        "sift_col: leaf {id} (attribute {attno}{sep}{p_str}) holds strings over {budget} bytes; the rest stay in the heap"
    );
    let hint = "Index an expression that keeps the part of the value that is used, such as left(column, 255).";
    crate::common::global_result(|| pg_notice(&msg, None, Some(hint)));
}
pub(crate) fn mcxt_create<'p>(
    parent: Option<&'p HostMemCtx>,
    name: &'static CStr,
    small: bool,
) -> Result<sift_pg_base::pg::PgMemCtx<'p>, SiftError> {
    unsafe {
        let p = crate::pg::pg_try_call(|| {
            let p = parent.map_or_else(|| crate::pg::mcxt_current(), HostMemCtx::as_ptr);
            let (init, max) = if small { (1024, 8192) } else { (8192, 8 * 1024 * 1024) };
            sift_pg_sys::pg::AllocSetContextCreateInternal(p.cast(), name.as_ptr(), 0, init, max).cast()
        })?;
        sift_pg_base::pg::PgMemCtx::from_owned(p).ok_or_else(|| SiftError::oom("out of memory", String::new()))
    }
}
pub(crate) fn mcxt_create_mem<'p>(
    parent: &'p HostMemCtx,
    name: &'static CStr,
) -> Result<sift_pg_base::pg::PgMemCtx<'p>, SiftError> {
    unsafe {
        let p = crate::pg::pg_try_call(|| crate::bm25::bm25::sift_mem_allocset_create(parent.as_ptr(), name.as_ptr()))?;
        sift_pg_base::pg::PgMemCtx::from_owned(p).ok_or_else(|| SiftError::oom("out of memory", String::new()))
    }
}
pub(super) struct PendingCacheContext(core::ptr::NonNull<HostMemCtx>);
impl PendingCacheContext {
    pub(super) fn context(&self) -> &HostMemCtx {
        unsafe { self.0.as_ref() }
    }
    pub(super) fn adopt(self) -> Result<(), SiftError> {
        unsafe { crate::host::sift_rs_r3_cache_adopt_in(self.0.as_ptr(), ptr::null_mut()) }?;
        core::mem::forget(self);
        Ok(())
    }
}
impl Drop for PendingCacheContext {
    fn drop(&mut self) {
        cache_delete_context(OwnedCacheCtx(self.0));
    }
}
pub(super) fn mcxt_create_cache(name: &'static CStr) -> Result<PendingCacheContext, SiftError> {
    let p = unsafe {
        crate::pg::pg_try_call(|| {
            crate::bm25::bm25::sift_cache_create_context_in(crate::pg::mcxt_current(), name.as_ptr())
        })
    }?;
    core::ptr::NonNull::new(p).map(PendingCacheContext).ok_or_else(|| SiftError::oom("out of memory", String::new()))
}
pub(crate) fn xid_op(which: i32) -> Result<u32, SiftError> {
    // SAFETY: PG transaction/command ID accessors are safe inside a PG guard.
    unsafe {
        crate::pg::pg_try_call(|| match which {
            0 => sift_pg_sys::pg::GetCurrentCommandId(true),
            1 => sift_pg_sys::pg::GetCurrentTransactionId(),
            2 => sift_pg_sys::pg::GetCurrentSubTransactionId(),
            3 => sift_pg_sys::pg::ReadNextFullTransactionId().value as u32,
            _ => sift_pg_sys::pg::GetOldestNonRemovableTransactionId(core::ptr::null_mut()),
        })
    }
}
pub(crate) fn xid_is_current(xid: u32) -> bool {
    sift_pg_sys::pg::TransactionIdIsCurrentTransactionId(xid)
}
pub(crate) fn list_pair(lst: PgListRef<'_, Node>) -> (Option<PgRef<'_, Node>>, Option<PgRef<'_, Node>>) {
    (lst.get(0), lst.get(1))
}
pub(crate) fn test_flag(which: i32) -> bool {
    unsafe {
        crate::common::global_result_out(false, |out| {
            *out = pg_leaf!(RootPage; i32s_0: 12, i32s_2: which).try_run()?.b0;
            Ok(())
        })
    }
}
pub(crate) fn relation_open(oid: u32) -> Result<OpenRel, SiftError> {
    let oid =
        crate::common::host_out(0u32, |o, eb| unsafe { sift_pg_col::pg_prim::sift_cpg_rel_must_exist(oid, o, eb) })?;
    Ok(OpenRel::open(oid, LockMode::ACCESS_SHARE)?)
}
pub fn col_open_inspect(oid: u32) -> Result<OpenRel, SiftError> {
    unsafe {
        let index = crate::leaf::pg::run(|eb| crate::leaf::pg::raw::inspect_expect(u64::from(oid), ptr::null(), eb))?;
        OpenRel::from_raw(index, LockMode::ACCESS_SHARE)
            .ok_or_else(|| SiftError::invariant("inspection index did not open"))
    }
}
pub fn palloc_cur<'a>(bytes: usize, zero: bool) -> Result<&'a mut [core::mem::MaybeUninit<u8>], SiftError> {
    crate::common::pg_alloc_aligned(None, bytes, 0, zero)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1a3_cb(
    id: u32,
    a: Option<PgRef<'_, c_void>>,
    b: Option<PgRef<'_, c_void>>,
    _c: Option<PgRef<'_, c_void>>,
    _d: Option<PgRef<'_, c_void>>,
    u: u64,
) -> u64 {
    let (a, b) = (a.map_or(ptr::null_mut(), PgRef::as_ptr), b.map_or(ptr::null_mut(), PgRef::as_ptr));
    unsafe {
        match id {
            2 => super::am::stmt_done_impl(u),
            3 => super::rel_cache::rc_leaf_inval_impl(),
            4 => return super::rel_cache::rc_leaf_oldest_impl(),
            5 => return u64::from(super::rel_cache::rc_leaf_evict_one_impl()),
            6 => super::rel_cache::rc_leaf_evict_all_impl(),
            7 => super::tomblog::tl_inval_impl(u as u32),
            8 => super::tomblog::tl_xact_impl(u as i32),
            9 => return super::tomblog::tl_oldest_impl(),
            10 => return u64::from(super::tomblog::tl_evict_one_impl()),
            11 => super::tomblog::tl_evict_all_impl(),
            12 => super::tomblog::tl_unpin_impl(u as u32),
            13 => super::rowkey::dead_share_reset_impl(),
            15 => {
                return u64::from(super::tombstone_vacuum::drop_keep_cb_rs(&mut *a.cast(), &mut *b.cast(), u != 0));
            }
            17 => return u64::from(super::rowkey::dead_share_push_impl(u)),
            _ => (),
        }
        0
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1a3_cb_try(
    id: u32,
    a: Option<PgRef<'_, c_void>>,
    b: Option<PgRef<'_, c_void>>,
    c: Option<PgRef<'_, c_void>>,
    d: Option<PgRef<'_, c_void>>,
    u: u64,
    out: Option<&mut u64>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let raw = |p: Option<PgRef<'_, c_void>>| p.map_or(ptr::null_mut(), PgRef::as_ptr);
    let (a, b, c, d) = (raw(a), raw(b), raw(c), raw(d));
    let out = out.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let _f = || {
            let shell = |p: *mut c_void| {
                sift_pg_base::pg::borrow::PgRef::from_raw(p.cast())
                    .ok_or_else(|| SiftError::invariant("missing verify shell"))
            };
            let val = match id {
                0 => {
                    super::am::batch_xact_impl(u as i32)?;
                    0
                }
                1 => {
                    super::am::batch_subxact_impl(u as i32)?;
                    0
                }
                14 => {
                    super::tombstone_vacuum::dead_keys_write_rs(&*a.cast())?;
                    0
                }
                16 => u64::from(super::tombstone_vacuum::drop_dv_cb_rs(
                    &mut *a.cast(),
                    sift_pg_base::guard::opt_slice_mut(b.cast(), u as usize),
                )?),
                20 => {
                    super::pg_verify::vfy_step_store(shell(a)?)?;
                    0
                }
                21 => {
                    super::pg_verify::vfy_after_store(shell(a)?)?;
                    0
                }
                22 => {
                    super::pg_verify::vfy_step_segment(shell(a)?)?;
                    0
                }
                23 => {
                    super::pg_verify::vfy_step_totals(shell(a)?)?;
                    0
                }
                24 => u64::from(super::pg_verify::vfy_step_extra(
                    sift_pg_base::pg::borrow::PgRef::from_raw(a.cast()),
                    shell(b)?,
                )?),
                25 => {
                    super::pg_verify::vfy_step_heap(shell(a)?)?;
                    0
                }
                26 => {
                    super::pg_verify::vfy_cleanup(shell(a)?)?;
                    0
                }
                27 => {
                    super::pg_verify::vfy_step_part_bounds(shell(a)?)?;
                    0
                }
                28 => {
                    super::pg_verify::vfy_step_duplicates(shell(a)?)?;
                    0
                }
                29 => {
                    super::pg_verify::vfy_step_scope(shell(a)?)?;
                    0
                }
                30 => {
                    super::pg_verify::vfy_heap_cb(
                        &mut *a.cast(),
                        &*b.cast(),
                        sift_pg_base::pg::borrow::PgRef::from_raw(c),
                        sift_pg_base::pg::borrow::PgRef::from_raw(d),
                    )?;
                    0
                }
                _ => 0,
            };
            sift_pg_base::guard::write_opt(out, val);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

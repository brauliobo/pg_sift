pub use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};
pub use crate::abi::pg_req::{ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INVALID_PARAM, ERRCODE_WRONG_OBJECT_TYPE};
pub(crate) use crate::abi::pg_req::{ERRCODE_OBJ_NOT_IN_PREREQ, ERRCODE_UNDEFINED_COLUMN};
use crate::abi::pg_req::{RootCommand, RootFormat, RootLimit, RootOptions, RootPage, RootRelation};
use crate::bm25::SiftSegEntry;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, OpenRel};
use sift_pg_base::pg_leaf;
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
pub(crate) unsafe fn pg_corrupt(index: &HostRel, msg: &str) -> Result<(), SiftError> {
    let cm = cstr_of(msg);
    let mut r = pg_leaf!(RootLimit; i32s_0: 3, p0: index.as_ptr(), p1: cm.as_ptr().cast_mut(), b0: true);
    unsafe { r.try_call() }
}
pub(crate) unsafe fn pg_option_err(opt: &CStr, val: Option<&CStr>, msg: &CStr) -> Result<(), SiftError> {
    let mut r = pg_leaf!(RootLimit; i32s_0: 3, p0: opt.as_ptr().cast_mut(), p1: val.map_or(ptr::null_mut(), |v| v.as_ptr().cast_mut()), p2: msg.as_ptr().cast_mut(), b0: false);
    unsafe { r.try_call() }
}
#[derive(Copy, Clone, Default, Debug)]
pub struct RelMetaInfo {
    pub oid: u32,
    pub relnum: u32,
    pub nsp: u32,
    pub syshash: u32,
    pub indrelid: u32,
    pub opcintype0: u32,
    pub relkind: c_char,
    pub natts: i32,
    pub nkeyatts: i32,
    pub name: *const c_char,
    pub indkey: *const i16,
    pub opfamily: *const u32,
    pub indcollation: *const u32,
    pub known_out: bool,
    pub is_heap_am: bool,
    pub indisvalid: bool,
    pub indisunique: bool,
    pub is_col_index: bool,
    pub is_ready: bool,
    pub relam: u32,
}
pub unsafe fn rel_meta_info(rel: &HostRel) -> Result<RelMetaInfo, SiftError> {
    let r = unsafe { pg_leaf!(RootRelation; p0: rel.as_ptr()).try_run()? };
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
        name: r.p1.cast(),
        indkey: r.p3.cast(),
        opfamily: r.p4.cast(),
        indcollation: r.p5.cast(),
        known_out: r.b0,
        is_heap_am: r.b1,
        indisvalid: r.b2,
        indisunique: r.b3,
        is_col_index: r.b4,
        is_ready: r.b5,
        relam: r.u64s_0 as u32,
    })
}
pub(crate) fn rel_exists(oid: u32) -> bool {
    unsafe { crate::leaf::pg::search_sys_cache_exists1(u64::from(oid)).unwrap_or(0) != 0 }
}
pub(crate) unsafe fn opt_str(rel: &HostRel, which: i32) -> *const c_char {
    let mut r = pg_leaf!(RootOptions; i32s_0: 1, p0: rel.as_ptr(), i32s_2: which);
    unsafe {
        let _ = r.try_call();
    };
    r.p1.cast()
}
pub(crate) unsafe fn dir_read_snap(
    rel: &HostRel,
    kind: i32,
    scope: bool,
    plain_segs: bool,
) -> Result<(*mut c_void, *const SiftSegEntry, c_int, u32, u32, u64, c_int, u32, *const c_void), SiftError> {
    let snap = unsafe {
        sift_pg_base::pg::pg_try_call(|| match kind {
            0 => crate::store::abi::sift_dir_read(rel.as_ptr()),
            1 => crate::leaf::segment_exports::sift_col_dir_read(rel, scope).cast(),
            3 => {
                if plain_segs {
                    crate::store::abi::sift_dir_read_segs(rel.as_ptr())
                } else {
                    crate::leaf::segment_exports::sift_col_dir_read_segs(rel, scope).cast()
                }
            }
            _ => ptr::null_mut(),
        })?
    };
    if snap.is_null() {
        return Ok((ptr::null_mut(), ptr::null(), 0, 0, 0, 0, 0, 0, ptr::null()));
    }
    let s = unsafe { &*snap };
    let chain0 = if s.nchain > 0 { unsafe { *s.chain } } else { sift_abi::pg::INVALID_BLOCK_NUMBER };
    Ok((
        snap.cast(),
        unsafe { s.segs_ptr().cast() },
        s.nsegs,
        s.version,
        s.meta_u32(crate::consts::SIFT_META_OFF_FLAGS),
        s.meta_u64(32),
        s.nchain,
        chain0,
        s.meta.as_ptr().cast(),
    ))
}
pub(crate) unsafe fn dir_version(index: &HostRel) -> Result<u32, SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::store::abi::sift_dir_version(index.as_ptr())) }
}
pub(crate) unsafe fn snap_version(snap: &sift_abi::HostSnap) -> u32 {
    unsafe { (*snap.as_ptr().cast::<sift_pg_base::abi::engine::CSiftDirSnapshot>()).version }
}
pub(crate) fn f1_limit_get(name: &CStr, def: i64) -> i64 {
    let mut r = pg_leaf!(RootLimit; i32s_0: 0, p0: name.as_ptr().cast_mut(), i64s_0: def);
    unsafe {
        let _ = r.try_call();
    };
    r.i64s_1
}
pub(crate) fn f1_log_string_overflow_rs(id: c_int, attno: c_int, path: Option<&CStr>, budget: i64) {
    let p_str = path.and_then(|p| p.to_str().ok()).unwrap_or("");
    let sep = if p_str.is_empty() { "" } else { " path " };
    let msg = format!(
        "sift_col: leaf {id} (attribute {attno}{sep}{p_str}) holds strings over {budget} bytes; the rest stay in the heap"
    );
    let hint = "Index an expression that keeps the part of the value that is used, such as left(column, 255).";
    let _ = pg_notice(&msg, None, Some(hint));
}
pub unsafe fn cur_mcxt() -> *mut HostMemCtx {
    unsafe { crate::pg::mcxt_current() }
}
pub(crate) unsafe fn mcxt_create(
    parent: *mut HostMemCtx,
    name: &'static CStr,
    small: bool,
) -> Result<*mut HostMemCtx, SiftError> {
    unsafe {
        crate::pg::pg_try_call(|| {
            let p = if parent.is_null() { crate::pg::mcxt_current() } else { parent };
            let (init, max) = if small { (1024, 8192) } else { (8192, 8 * 1024 * 1024) };
            sift_pg_sys::pg::AllocSetContextCreateInternal(p.cast(), name.as_ptr(), 0, init, max).cast()
        })
    }
}
pub(crate) unsafe fn mcxt_create_mem(parent: &HostMemCtx, name: &'static CStr) -> Result<*mut HostMemCtx, SiftError> {
    unsafe { crate::pg::pg_try_call(|| crate::bm25::bm25::sift_mem_allocset_create(parent.as_ptr(), name.as_ptr())) }
}
pub(crate) unsafe fn mcxt_create_cache(name: &'static CStr) -> Result<*mut HostMemCtx, SiftError> {
    unsafe {
        crate::pg::pg_try_call(|| {
            crate::bm25::bm25::sift_cache_create_context_in(crate::pg::mcxt_current(), name.as_ptr())
        })
    }
}
pub unsafe fn mcxt_delete(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let _ = unsafe { crate::pg::pg_try_call(|| sift_pg_base::abi::externs::MemoryContextDelete(cx)) };
    }
}
pub unsafe fn mcxt_reset(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let _ = unsafe { crate::pg::pg_try_call(|| crate::pg::externs::MemoryContextReset(cx)) };
    }
}
pub(crate) unsafe fn mcxt_allocated(cx: *mut HostMemCtx, recurse: bool) -> i64 {
    unsafe { crate::pg::externs::MemoryContextMemAllocated(cx, recurse) as i64 }
}
pub(crate) fn xid_op(which: i32) -> Result<u32, SiftError> {
    let r = unsafe { pg_leaf!(RootCommand; i32s_0: which).try_run()? };
    Ok(r.u32s_0)
}
pub(crate) fn xid_is_current(xid: u32) -> bool {
    let mut r = pg_leaf!(RootCommand; i32s_0: 5, u32s_0: xid);
    unsafe {
        let _ = r.try_call();
    };
    r.b0
}
pub unsafe fn list_len(lst: *const PgList) -> i32 {
    unsafe { sift_pg_base::pg::ast::list_len(lst.cast()) as i32 }
}
#[inline]
pub(crate) unsafe fn list_at(lst: *const PgList, idx: i32) -> *mut sift_abi::PgNode {
    if idx < 0 {
        return ptr::null_mut();
    }
    unsafe { sift_pg_base::pg::ast::list_nth(lst.cast(), idx as usize) }.unwrap_or(ptr::null_mut())
}
#[inline]
pub(crate) unsafe fn list_pair(lst: *const PgList) -> (*mut sift_abi::PgNode, *mut sift_abi::PgNode) {
    let mut it = unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(lst.cast()) };
    (it.next().unwrap_or(ptr::null_mut()), it.next().unwrap_or(ptr::null_mut()))
}
pub(crate) unsafe fn list_member_oid(lst: *mut PgList, oid: u32) -> bool {
    unsafe { crate::pg::externs::list_member_oid(lst.cast(), oid) }
}
pub(crate) unsafe fn list_free(lst: *mut PgList) {
    if !lst.is_null() {
        let mut r = pg_leaf!(RootFormat; i32s_0: 18, p0: lst);
        unsafe {
            let _ = r.try_call();
        };
    }
}
pub(crate) fn test_flag(which: i32) -> bool {
    let mut r = pg_leaf!(RootPage; i32s_0: 12, i32s_2: which);
    unsafe {
        let _ = r.try_call();
    };
    r.b0
}
pub(crate) fn relation_open(oid: u32) -> Result<OpenRel, SiftError> {
    let oid =
        crate::common::host_out(0u32, |o, eb| unsafe { sift_pg_col::pg_prim::sift_cpg_rel_must_exist(oid, o, eb) })?;
    Ok(OpenRel::open(oid, LockMode::ACCESS_SHARE)?)
}
pub(crate) unsafe fn col_open_inspect(oid: u32) -> Result<OpenRel, SiftError> {
    let index = unsafe {
        crate::pg::pg_try_call(|| crate::maint::maintenance_exports::sift_col_open_inspect(oid, ptr::null_mut()))?
    };
    unsafe { OpenRel::from_raw(index, LockMode::ACCESS_SHARE) }
        .ok_or_else(|| SiftError::invariant("inspection index did not open"))
}
pub unsafe fn palloc_cur(bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    let sz = bytes.max(1);
    let p = unsafe { crate::c::sift_host_alloc(ptr::null_mut(), ptr::null_mut(), sz, 0, zero, &mut eb) };
    if p.is_null() {
        return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(p.cast())
}
pub(crate) unsafe fn repalloc(p: *mut c_void, bytes: usize) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    let out = unsafe { sift_pg_base::c::sift_host_realloc(p.cast(), ptr::null_mut(), bytes.max(1), &mut eb) };
    if out.is_null() {
        return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(out)
}
pub unsafe fn pfree<T>(p: *mut T) {
    if !p.is_null() {
        unsafe { crate::pg::externs::pfree(p.cast()) };
    }
}
pub(crate) unsafe fn pstrdup(s: *const c_char) -> Result<*mut c_char, SiftError> {
    unsafe {
        crate::pg::pg_try_call(|| crate::pg::externs::MemoryContextStrdup(crate::pg::externs::CurrentMemoryContext, s))
    }
}
pub unsafe extern "C" fn sift_rs_f1a3_cb(
    id: u32,
    a: *mut c_void,
    b: *mut c_void,
    _c: *mut c_void,
    _d: *mut c_void,
    u: u64,
) -> u64 {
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
pub unsafe extern "C" fn sift_rs_f1a3_cb_try(
    id: u32,
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
    d: *mut c_void,
    u: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
pub(crate) fn attribute_name(oid: u32, att: i16) -> Result<*mut c_void, SiftError> {
    let req = unsafe { pg_leaf!(RootFormat; i32s_0: 1, u32s_0: oid, i32s_2: i32::from(att)).try_run()? };
    Ok(req.p1)
}

use crate::host::pg_pfree;
pub(crate) use crate::index_access::host::doc::*;
pub(crate) use crate::index_access::host::funcs::*;
use crate::index_access::requests::Request;
use crate::index_access::{guarded_call, requests};
use crate::{SiftAnalyzerConfig, SiftTermFreq};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
pub(crate) use sift_bm25::index_access_host_system_records::{
    Bm25aDirMeta, Bm25aDocTextState, Bm25aIndexInfo, Bm25aLexRes, Bm25aProbeRowOut,
};
use sift_host::SiftError;
use sift_pg_sys::pg::GetDatabaseEncoding;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aFuncArgs {
    pub nargs: c_int,
    pub isnull: [bool; 6],
    pub vals: [u64; 6],
    pub arg0_type: u32,
    pub collation: u32,
    pub fn_mcxt: *mut HostMemCtx,
    pub fn_extra: *mut c_void,
    pub rsinfo: *mut c_void,
    pub arg0_is_const: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aSupportInfo {
    pub kind: c_int,
    pub funcid: u32,
    pub is_match_func: bool,
    pub is_match_idx_func: bool,
    pub is_join: bool,
    pub has_root: bool,
    pub root: *mut sift_abi::HostPlannerInfo,
    pub arg0: *mut sift_abi::PgNode,
    pub arg1: *mut c_void,
    pub arg2: *mut c_void,
    pub var_relid: c_int,
    pub arg1_is_nonnull_const: bool,
    pub arg2_is_const: bool,
    pub arg2_oid: u32,
    pub idx_matches_am_single: bool,
    pub idx_oid: u32,
    pub idx_collation: u32,
}
use sift_pg_base::pg::externs::sift_format_version;
unsafe extern "C" {
    pub(crate) fn bm25a_ts_register_hooks(
        inval_cb: unsafe extern "C" fn(u64, c_int, u32),
        oldest: unsafe extern "C" fn(*mut c_void) -> u64,
        evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
        bytes: unsafe extern "C" fn(*mut c_void) -> usize,
    );
    static work_mem: c_int;
}
use crate::pg::externs::{get_rel_name, index_close, table_close};
use crate::pg::server::cstring_to_text_with_len;
pub use crate::pg::server::sift_vis_nblocks;
use crate::planner_maintenance::pg_syms::RelationGetNumberOfBlocksInFork;
/* ---- Direct reuses of existing pg_* / ffi_pg primitives ---- */
pub(crate) use crate::host::pg_alloc as bm25a_palloc_try;
pub(crate) use crate::host::pg_check_interrupts as bm25a_check_interrupts_try;
pub(crate) use crate::host::pg_check_stack as bm25a_check_stack_try;
pub(crate) use crate::host::pg_mcxt_current as bm25a_mcxt_current;
pub(crate) use crate::host::pg_mcxt_delete as bm25a_mcxt_delete;
pub(crate) use crate::host::pg_mcxt_reset as bm25a_mcxt_reset;
pub(crate) use crate::host::pg_repalloc as bm25a_repalloc_try;
pub(crate) unsafe fn bm25a_pfree(ptr: *mut u8) {
    if !ptr.is_null() {
        unsafe { pg_pfree(ptr) };
    }
}
pub(crate) use crate::host::pg_mem_sample as bm25a_mem_sample;
pub(crate) unsafe fn bm25a_mcxt_create_try(
    parent: *mut HostMemCtx,
    name: *const c_char,
    tracked: bool,
) -> Result<*mut HostMemCtx, SiftError> {
    guarded_call(|| unsafe {
        if tracked {
            crate::bm25::sift_mem_allocset_create(parent, name)
        } else {
            crate::pg::server::AllocSetContextCreateInternal(parent, name, 0, 1024, 8192)
        }
    })
}
pub(crate) use crate::pg::externs::MemoryContextMemAllocated as bm25a_mcxt_mem_allocated;
pub(crate) use crate::pg::externs::MemoryContextSetParent as bm25a_mcxt_set_parent;
pub(crate) unsafe fn bm25a_ereport_try(
    tag: c_int,
    msg: *const c_char,
    detail: *const c_char,
    hint: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = requests::ReportError {
        code: i64::from(tag),
        message: msg.cast_mut(),
        detail: detail.cast_mut(),
        hint: hint.cast_mut(),
    };
    unsafe { a.call(err) }
}
pub(crate) fn bm25a_work_mem_kb() -> c_int {
    unsafe { work_mem }
}
pub(crate) use crate::bm25::sift_mem_budget_bytes as bm25a_budget_bytes;
pub(crate) unsafe fn bm25a_budget_check_try(
    bytes: usize,
    limit_kb: c_int,
    op: *const c_char,
    guc: *const c_char,
    hint: *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let lim = (limit_kb.max(0) as usize).saturating_mul(1024);
    if bytes <= lim {
        return SiftStatus::Ok;
    }
    let op_s = if op.is_null() { "" } else { unsafe { core::ffi::CStr::from_ptr(op) }.to_str().unwrap_or("") };
    let guc_s = if guc.is_null() { "" } else { unsafe { core::ffi::CStr::from_ptr(guc) }.to_str().unwrap_or("") };
    let hint_s = if hint.is_null() { None } else { Some(unsafe { sift_pg_base::guard::cstr_or_empty(hint) }) };
    let msg = format!("{op_s} needs {} kB, more than {guc_s} ({limit_kb} kB)", bytes.saturating_add(1023) / 1024);
    let hmsg = match hint_s {
        Some(h) if !h.is_empty() => format!("Raise {guc_s}, or {h}."),
        _ => format!("Raise {guc_s}."),
    };
    let cmsg = std::ffi::CString::new(msg).unwrap_or_default();
    let chint = std::ffi::CString::new(hmsg).unwrap_or_default();
    unsafe { bm25a_ereport_try(3, cmsg.as_ptr(), ptr::null(), chint.as_ptr(), err) }
}
pub(crate) fn bm25a_limit(which: c_int, default_val: u64) -> u64 {
    let a = requests::Limit { value: default_val, kind: i64::from(which) };
    unsafe { a.invoke_infallible().value }
}
pub(crate) use crate::pg::externs::GetCurrentTimestamp as bm25a_now_us;
pub(crate) fn bm25a_is_utf8() -> bool {
    unsafe { GetDatabaseEncoding() == 6 }
}
pub(crate) fn bm25a_max_alloc_size() -> usize {
    0x3fff_ffff
}
pub(crate) fn bm25a_varhdrsz() -> usize {
    4
}
pub(crate) fn bm25a_blcksz() -> usize {
    8192
}
pub(crate) fn bm25a_alloc_small_max() -> usize {
    8 * 1024
}
pub(crate) fn bm25a_format_version() -> c_int {
    unsafe { sift_format_version }
}
pub(crate) fn bm25a_testing_knob(which: c_int) -> i64 {
    let a = requests::TestSetting { setting: i64::from(which) };
    unsafe { a.invoke_infallible().setting }
}
pub(crate) fn bm25a_phase_visit(which: c_int) {
    let a = requests::ResourceId { resource: i64::from(which) };
    unsafe { a.invoke_infallible() };
}
pub(crate) fn bm25a_test_phase_gate_try(phase: c_int) -> Result<(), SiftError> {
    unsafe { requests::VisitPhase { phase: i64::from(phase) }.invoke() }?;
    Ok(())
}
pub(crate) unsafe fn bm25a_rel_name(rel: *mut HostRel) -> *const c_char {
    // SAFETY: `rel` is a live `Relation`.
    unsafe { crate::pg::externs::sift_r3_host_rel_name(rel) }
}
pub(crate) fn bm25a_rel_oid_name_try(oid: u32) -> Result<*const c_char, SiftError> {
    guarded_call(|| unsafe { get_rel_name(oid).cast_const() })
}
pub(crate) unsafe fn bm25a_index_info(index: *mut HostRel, out: *mut Bm25aIndexInfo) {
    let a = requests::IndexInfo { relation: index.cast(), info: out.cast() };
    unsafe { a.invoke_infallible() };
}
pub(crate) unsafe fn bm25a_index_close(index: *mut HostRel, keep_lock: bool) {
    let lock = if keep_lock {
        sift_pg_base::pg::LockMode::NO_LOCK.as_raw()
    } else {
        sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw()
    };
    unsafe { index_close(index, lock) };
}
pub(crate) unsafe fn bm25a_table_close(rel: *mut HostRel, keep_lock: bool) {
    let lock = if keep_lock {
        sift_pg_base::pg::LockMode::NO_LOCK.as_raw()
    } else {
        sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw()
    };
    unsafe { table_close(rel, lock) };
}
pub(crate) unsafe fn bm25a_vis_nblocks_try(heap: *mut HostRel, out: &mut u32) -> Result<(), SiftError> {
    guarded_call(|| unsafe { *out = sift_vis_nblocks(heap) })
}
pub(crate) unsafe fn bm25a_rel_nblocks_try(rel: *mut HostRel) -> Result<u32, SiftError> {
    guarded_call(|| unsafe { RelationGetNumberOfBlocksInFork(rel, 0) })
}
#[inline]
pub(crate) unsafe fn varlena_slice(t: *const u8) -> (*const u8, usize) {
    // SAFETY: `t` points to a detoasted/unpacked PostgreSQL varlena (`VARDATA_ANY`/`VARSIZE_ANY_EXHDR`).
    unsafe {
        let b0 = *t;
        if (b0 & 1) != 0 {
            (t.add(1), usize::from(b0 >> 1).saturating_sub(1))
        } else {
            let sz = (t.cast::<u32>().read_unaligned() >> 2) as usize;
            (t.add(4), sz.saturating_sub(4))
        }
    }
}
pub(crate) unsafe fn bm25a_text_slice(t: *mut c_void, ptr_out: &mut *const u8, len_out: &mut c_int) {
    // SAFETY: `t` is a live unpacked `text *`.
    let (p, n) = unsafe { varlena_slice(t.cast()) };
    *ptr_out = p;
    *len_out = n as c_int;
}
pub(crate) unsafe fn bm25a_datum_detoast_text_try(d: u64) -> Result<*mut sift_abi::handles::Varlena, SiftError> {
    guarded_call(|| unsafe {
        crate::pg::server::pg_detoast_datum_packed(core::ptr::with_exposed_provenance_mut(d as usize)).cast()
    })
}
pub(crate) fn bm25a_cstring_to_text_try(bytes: &[u8]) -> Result<*mut sift_abi::handles::Varlena, SiftError> {
    guarded_call(|| unsafe { cstring_to_text_with_len(bytes.as_ptr().cast(), bytes.len() as c_int).cast() })
}
pub(crate) unsafe fn bm25a_analyzer_cfg_from_index_try(
    index: *mut HostRel,
    cfg: &mut SiftAnalyzerConfig,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe { crate::entry::misc_api::sift_analyzer_config_from_index(index, cfg) })
}
pub(crate) unsafe fn bm25a_analyzer_cfg_lookup_try(
    indexoid: u32,
    cfg: *mut SiftAnalyzerConfig,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe { crate::bm25::sift_analyzer_config_lookup_index(indexoid, cfg.cast()) })
}
pub(crate) unsafe fn bm25a_analyzer_create_try(
    cfg: &SiftAnalyzerConfig,
    cx: *mut HostMemCtx,
) -> Result<*mut crate::analyze::RsAnalyzer, SiftError> {
    guarded_call(|| unsafe { crate::analyze_api::sift_analyzer_create(cfg, cx) })
}
pub(crate) unsafe fn bm25a_analyze_doc_try(
    an: *mut c_void,
    text: *const u8,
    len: c_int,
    terms_out: &mut *mut SiftTermFreq,
    dl_out: &mut u32,
    nterms_out: &mut c_int,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe {
        *nterms_out = crate::analyze_api::sift_analyze_doc(an.cast(), text.cast(), len, terms_out, dl_out)
    })
}
pub(crate) unsafe fn bm25a_unique_terms_try(
    an: *mut c_void,
    terms: *const SiftTermFreq,
    nterms: c_int,
    key: u64,
    dl_io: &mut u32,
    out_terms: &mut *mut SiftTermFreq,
    out_n: &mut c_int,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe {
        *out_n = crate::entry::doc_api::sift_bm25_unique_terms(an.cast(), terms, nterms, key, dl_io, out_terms)
    })
}
pub(crate) fn bm25a_ts_regconfig_oid_try(qualified: &core::ffi::CStr) -> Result<Option<u32>, SiftError> {
    let request = requests::RegConfig { name: qualified.as_ptr().cast_mut(), ..Default::default() };
    let a = unsafe { request.invoke() }?;
    Ok(a.valid.then_some(a.oid as u32))
}
pub(crate) fn bm25a_ts_config_lenmap_try(cfg: u32) -> Result<c_int, SiftError> {
    let request = requests::ConfigMap { config: u64::from(cfg), ..Default::default() };
    let a = unsafe { request.invoke() }?;
    Ok(a.token as c_int)
}
pub(crate) use crate::bm25::sift_cache_room as bm25a_ts_cache_room;
pub(crate) use crate::bm25::sift_cache_tick as bm25a_ts_cache_tick;

use crate::eval_abi::CSiftPageMatch;
use crate::host::pg_pfree;
pub(crate) use crate::index_access::host::doc::*;
pub(crate) use crate::index_access::host::funcs::*;
use crate::index_access::requests::Request;
use crate::index_access::{guarded_call, requests};
use crate::{SiftAnalyzerConfig, SiftQuery, SiftTermFreq};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aScanKey {
    pub attno: i16,
    pub strategy: u16,
    pub is_null: bool,
    pub arg: u64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aIndexInfo {
    pub relid: u32,
    pub heap_relid: u32,
    pub nkeyatts: c_int,
    pub natts: c_int,
    pub is_unique: bool,
    pub nulls_not_distinct: bool,
    pub is_valid: bool,
    pub is_ready: bool,
    pub has_pred: bool,
    pub is_sift_am: bool,
    pub relkind: u8,
    pub positions: bool,
    pub analyzer_kind: c_int,
    pub build_segments: c_int,
    pub k1: f32,
    pub b: f32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aDocTextState {
    pub snapshot: bool,
    pub batch_left: u32,
    pub nblocks: u32,
    pub settle: bool,
    pub has_window: bool,
    pub nwin: u32,
    pub wpos: u32,
    pub wmax: u32,
}
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aProbeRowOut {
    pub status: c_int,
    pub xwait: u32,
    pub token: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aDirMeta {
    pub version: u32,
    pub nsegs: c_int,
    pub meta_flags: u32,
    pub layout_differs: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aLexRes {
    pub status: c_int,
    pub len: c_int,
}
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
    pub(crate) fn bm25a_rs_own_try(
        cx: *mut HostMemCtx,
        ptr: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
        out_slot: *mut *mut sift_abi::HostSlot,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    static work_mem: c_int;
    fn GetDatabaseEncoding() -> c_int;
    fn tbm_add_page(tbm: *mut sift_abi::handles::TIDBitmap, pageno: u32);
    fn RelationGetIndexScan(
        index: *mut HostRel,
        nkeys: c_int,
        norderbys: c_int,
    ) -> *mut sift_pg_base::sys::IndexScanDescData;
}
use crate::pg::externs::{get_rel_name, index_close, table_close, tbm_add_tuples};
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
pub(crate) use crate::host::pg_mcxt_switch as bm25a_mcxt_switch;
pub(crate) use crate::host::pg_repalloc as bm25a_repalloc_try;
pub(crate) unsafe fn bm25a_pfree(ptr: *mut u8) {
    if !ptr.is_null() {
        unsafe { pg_pfree(ptr) };
    }
}
pub(crate) use crate::host::pg_mem_sample as bm25a_mem_sample;
pub(crate) use crate::pg::externs::sift_rs_owned_drop as bm25a_rs_owned_drop;
pub(crate) unsafe fn bm25a_mcxt_create_try(
    parent: *mut HostMemCtx,
    name: *const c_char,
    tracked: bool,
    out: *mut *mut HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `parent` and `name` are valid PG inputs; `guarded_status` catches any PG error.
    unsafe {
        crate::index_access::guarded_status(err, || {
            let cx = if tracked {
                crate::bm25::sift_mem_allocset_create(parent, name)
            } else {
                crate::pg::server::AllocSetContextCreateInternal(parent, name, 0, 1024, 8192)
            };
            if !out.is_null() {
                *out = cx;
            }
        })
    }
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
        message: msg.cast_mut().cast(),
        detail: detail.cast_mut().cast(),
        hint: hint.cast_mut().cast(),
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
    let op_s = if op.is_null() {
        ""
    } else {
        unsafe { core::ffi::CStr::from_ptr(op) }
            .to_str()
            .unwrap_or("")
    };
    let guc_s = if guc.is_null() {
        ""
    } else {
        unsafe { core::ffi::CStr::from_ptr(guc) }
            .to_str()
            .unwrap_or("")
    };
    let hint_s = if hint.is_null() {
        None
    } else {
        Some(
            unsafe { core::ffi::CStr::from_ptr(hint) }
                .to_str()
                .unwrap_or(""),
        )
    };
    let msg = format!(
        "{op_s} needs {} kB, more than {guc_s} ({limit_kb} kB)",
        bytes.saturating_add(1023) / 1024
    );
    let hmsg = match hint_s {
        Some(h) if !h.is_empty() => format!("Raise {guc_s}, or {h}."),
        _ => format!("Raise {guc_s}."),
    };
    let cmsg = std::ffi::CString::new(msg).unwrap_or_default();
    let chint = std::ffi::CString::new(hmsg).unwrap_or_default();
    unsafe { bm25a_ereport_try(3, cmsg.as_ptr(), ptr::null(), chint.as_ptr(), err) }
}
pub(crate) fn bm25a_limit(which: c_int, default_val: u64) -> u64 {
    let a = requests::Limit {
        value: default_val,
        kind: i64::from(which),
    };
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
    let a = requests::TestSetting {
        setting: i64::from(which),
    };
    unsafe { a.invoke_infallible().setting }
}
pub(crate) fn bm25a_phase_visit(which: c_int) {
    let a = requests::ResourceId {
        resource: i64::from(which),
    };
    unsafe { a.invoke_infallible() };
}
pub(crate) fn bm25a_test_phase_gate_try(phase: c_int) -> Result<(), SiftError> {
    unsafe {
        requests::VisitPhase {
            phase: i64::from(phase),
        }
        .invoke()
    }?;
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
    let a = requests::IndexInfo {
        relation: index.cast(),
        info: out.cast(),
    };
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
pub(crate) unsafe fn bm25a_vis_nblocks_try(
    heap: *mut HostRel,
    out: &mut u32,
) -> Result<(), SiftError> {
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
            let sz = (t.cast::<u32>().read() >> 2) as usize;
            (t.add(4), sz.saturating_sub(4))
        }
    }
}
pub(crate) unsafe fn bm25a_text_slice(
    t: *mut c_void,
    ptr_out: &mut *const u8,
    len_out: &mut c_int,
) {
    // SAFETY: `t` is a live unpacked `text *`.
    let (p, n) = unsafe { varlena_slice(t.cast()) };
    *ptr_out = p;
    *len_out = n as c_int;
}
pub(crate) unsafe fn bm25a_datum_detoast_text_try(
    d: u64,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `d` is a valid text Datum; `pg_detoast_datum_packed` runs inside `guarded_status`.
    unsafe {
        crate::index_access::guarded_status(err, || {
            let t = crate::pg::server::pg_detoast_datum_packed(d as usize as *mut c_void);
            if !out.is_null() {
                *out = t;
            }
        })
    }
}
pub(crate) unsafe fn bm25a_cstring_to_text_try(
    s: *const u8,
    len: c_int,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Allocates a `text` in `CurrentMemoryContext` inside `guarded_status`.
    unsafe {
        crate::index_access::guarded_status(err, || {
            let t: *mut u8 = if !s.is_null() {
                cstring_to_text_with_len(s.cast(), len).cast()
            } else {
                let total = 4 + (len as usize);
                let p = crate::pg::server::MemoryContextAlloc(crate::pg::mcxt_current(), total);
                p.cast::<u32>().write((total as u32) << 2);
                p
            };
            if !out.is_null() {
                *out = t.cast();
            }
        })
    }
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
        *nterms_out =
            crate::analyze_api::sift_analyze_doc(an.cast(), text.cast(), len, terms_out, dl_out)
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
        *out_n = crate::entry::doc_api::sift_bm25_unique_terms(
            an.cast(),
            terms,
            nterms,
            key,
            dl_io,
            out_terms,
        )
    })
}
pub(crate) unsafe fn bm25a_am_scan_alloc_try(
    index: *mut HostRel,
    nkeys: c_int,
    norderbys: c_int,
    opaque: *mut c_void,
    out_scan: &mut *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `index` is a live `Relation`; `RelationGetIndexScan` runs inside `guarded_call`.
    guarded_call(|| unsafe {
        let sc = RelationGetIndexScan(index, nkeys, norderbys);
        sift_pg_base::sys::pg_set_iscan_opaque(sc, opaque.cast());
        *out_scan = sc.cast();
    })
}
pub(crate) unsafe fn bm25a_am_scan_opaque(scan: *mut sift_abi::HostIndexScan) -> *mut c_void {
    // SAFETY: `scan` is a live `IndexScanDesc`.
    unsafe { sift_pg_base::sys::pg_iscan_opaque(scan.cast()).cast() }
}
pub(crate) unsafe fn bm25a_am_scan_copy_keys(
    scan: *mut sift_abi::HostIndexScan,
    keys: *const c_void,
) {
    // SAFETY: `scan` is a live `IndexScanDesc` and `keys` has `numberOfKeys` `ScanKeyData` items.
    unsafe {
        let n = sift_pg_base::sys::pg_iscan_nkeys(scan.cast());
        if !keys.is_null() && n > 0 {
            let dst = sift_pg_base::sys::pg_iscan_key_data(scan.cast()).cast::<u8>();
            ptr::copy_nonoverlapping(
                keys.cast::<u8>(),
                dst,
                (n as usize) * sift_pg_base::sys::pg_layout().size_scankeydata,
            );
        }
    }
}
pub(crate) unsafe fn bm25a_am_scan_meta(
    scan: *mut sift_abi::HostIndexScan,
    index_out: &mut *mut HostRel,
    heap_out: &mut *mut HostRel,
    keys_out: &mut *const c_void,
    nkeys_out: &mut c_int,
) {
    let sc = scan.cast::<sift_pg_base::sys::IndexScanDescData>();
    // SAFETY: `scan` is a live `IndexScanDesc`.
    unsafe {
        *index_out = sift_pg_base::sys::pg_iscan_index_rel(sc).cast();
        *heap_out = sift_pg_base::sys::pg_iscan_heap_rel(sc).cast();
        *keys_out = sift_pg_base::sys::pg_iscan_key_data(sc).cast();
        *nkeys_out = sift_pg_base::sys::pg_iscan_nkeys(sc);
    }
}
pub(crate) unsafe fn bm25a_am_scan_get_key(
    keys: *const c_void,
    idx: c_int,
    out: *mut Bm25aScanKey,
) {
    // SAFETY: `keys` points to a valid `ScanKeyData` array and `idx` is in bounds.
    unsafe {
        let sk = keys
            .byte_add((idx as usize) * sift_pg_base::sys::pg_layout().size_scankeydata)
            .cast::<sift_pg_base::sys::ScanKeyData>();
        *out = Bm25aScanKey {
            attno: sift_pg_base::sys::pg_skey_attno(sk),
            strategy: sift_pg_base::sys::pg_skey_strategy(sk),
            is_null: (sift_pg_base::sys::pg_skey_flags(sk) & 1) != 0,
            arg: sift_pg_base::sys::pg_skey_argument(sk) as u64,
        };
    }
}
pub(crate) unsafe fn bm25a_am_scan_set_tid(scan: *mut sift_abi::HostIndexScan, blk: u32, off: u16) {
    // SAFETY: `scan` is a live `IndexScanDesc`; `iscan_heaptid` is `ItemPointerData` (`[u16; 3]`).
    unsafe {
        scan.byte_add(sift_pg_base::sys::pg_layout().iscan_heaptid)
            .cast::<[u16; 3]>()
            .write([(blk >> 16) as u16, (blk & 0xFFFF) as u16, off]);
        sift_pg_base::sys::pg_set_iscan_recheck(scan.cast(), false);
    }
}
pub(crate) unsafe fn bm25a_am_tbm_add_tuples_try(
    tbm: *mut sift_abi::handles::TIDBitmap,
    blk: u32,
    offs: *const u16,
    n: c_int,
    recheck: bool,
) -> Result<(), SiftError> {
    let mut tids = [[0u16; 3]; 291];
    let count = (n.max(0) as usize).min(tids.len());
    let hi = (blk >> 16) as u16;
    let lo = (blk & 0xFFFF) as u16;
    for (i, tid) in tids.iter_mut().take(count).enumerate() {
        // SAFETY: `offs` has `n` valid `u16` offset numbers.
        *tid = [hi, lo, unsafe { *offs.add(i) }];
    }
    // SAFETY: `tbm` is a live `TIDBitmap`; `tbm_add_tuples` runs inside `guarded_call`.
    guarded_call(|| unsafe { tbm_add_tuples(tbm, tids.as_ptr().cast(), count as c_int, recheck) })
}
pub(crate) unsafe fn bm25a_am_tbm_add_page_try(
    tbm: *mut sift_abi::handles::TIDBitmap,
    blk: u32,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe { tbm_add_page(tbm, blk) })
}
pub(crate) unsafe fn bm25a_am_build_query_try(
    st: *mut c_void,
    columns: bool,
    attno: i16,
    arg: u64,
    out_q: *mut *mut SiftQuery,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::index_access::build::progress::scan_compile_query_rs(
            st,
            arg,
            columns,
            c_int::from(attno),
            out_q.cast(),
            err,
        )
    }
}
pub(crate) unsafe fn bm25a_am_iter_begin_try(
    st: *mut c_void,
    queries: *mut *mut SiftQuery,
    nqueries: c_int,
) -> Result<*mut crate::eval_abi::CSiftMatchIter, SiftError> {
    unsafe {
        guarded_call(|| {
            let plan = crate::eval_api::sift_plan_bind(st.cast(), queries.cast(), nqueries, 0);
            crate::eval_api::sift_iter_begin(plan)
        })
    }
}
pub(crate) unsafe fn bm25a_am_iter_next_try(
    it: *mut crate::eval_abi::CSiftMatchIter,
    pm: &mut CSiftPageMatch,
) -> Result<bool, SiftError> {
    guarded_call(|| unsafe { crate::eval_api::sift_iter_next(it, pm) })
}
pub(crate) unsafe fn bm25a_am_iter_end(it: *mut crate::eval_abi::CSiftMatchIter) {
    if !it.is_null() {
        unsafe { crate::iter::sift_iter_end(it) };
    }
}
pub(crate) unsafe fn bm25a_ts_regconfig_oid_try(
    qualified: *const c_char,
    oid_out: &mut u32,
    found_out: &mut bool,
) -> Result<(), SiftError> {
    let request = requests::RegConfig {
        name: qualified.cast_mut().cast(),
        ..Default::default()
    };
    let a = unsafe { request.invoke() }?;
    *oid_out = a.oid as u32;
    *found_out = a.valid;
    Ok(())
}
pub(crate) fn bm25a_ts_config_lenmap_try(cfg: u32) -> Result<c_int, SiftError> {
    let request = requests::ConfigMap {
        config: u64::from(cfg),
        ..Default::default()
    };
    let a = unsafe { request.invoke() }?;
    Ok(a.token as c_int)
}
pub(crate) fn bm25a_ts_dict_count_try(cfg: u32, tok_type: c_int) -> Result<c_int, SiftError> {
    let request = requests::ConfigMap {
        token: i64::from(tok_type),
        config: u64::from(cfg),
        lookup_token: true,
        ..Default::default()
    };
    let a = unsafe { request.invoke() }?;
    Ok(a.count as c_int)
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_ts_dict_lexize_try(
    cfg: u32,
    tok_type: c_int,
    dict_idx: c_int,
    w: *const u8,
    len: c_int,
    out_buf: *mut u8,
    out_cap: c_int,
    res_out: *mut Bm25aLexRes,
) -> Result<(), SiftError> {
    unsafe {
        requests::Lexize {
            token: i64::from(tok_type),
            dictionary: i64::from(dict_idx),
            length: i64::from(len),
            count: i64::from(out_cap),
            config: u64::from(cfg),
            word: w.cast_mut().cast(),
            lexemes: out_buf.cast(),
            result: res_out.cast(),
        }
        .invoke()
    }?;
    Ok(())
}
pub(crate) use crate::bm25::sift_cache_room as bm25a_ts_cache_room;
pub(crate) use crate::bm25::sift_cache_tick as bm25a_ts_cache_tick;

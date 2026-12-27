//! PostgreSQL system calls and shared index access arguments.

use crate::index_access::guarded_call;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::eval_abi::CSiftPageMatch;
use crate::host::r3_host_pfree;
use crate::{SiftAnalyzerConfig, SiftQuery, SiftTermFreq};

pub(crate) use crate::index_access::host_doc::*;
pub(crate) use crate::index_access::host_funcs::*;

/// Uniform POD argument bag matching `Bm25aCall` in `bm25_pg_a.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct Bm25aCall {
    pub p: [*mut c_void; 8],
    pub u: [u64; 6],
    pub i: [i64; 6],
    pub f: [f64; 4],
    pub b: [bool; 4],
}

impl Bm25aCall {
    pub(crate) unsafe fn invoke_infallible(mut self, leaf: LeafFn, op: c_int) -> Self {
        unsafe { leaf(op, &mut self, ptr::null_mut()) };
        self
    }

    pub(crate) unsafe fn invoke(mut self, leaf: LeafFn, op: c_int) -> Result<Self, SiftError> {
        crate::guard::host_try(|err| unsafe { leaf(op, &mut self, err) })?;
        Ok(self)
    }

    pub(crate) fn floats<const N: usize>(mut self, values: [f64; N]) -> Self {
        const {
            assert!(N <= 4);
        }
        self.f[..N].copy_from_slice(&values);
        self
    }
    pub(crate) fn new<const N: usize>(pointers: [*mut c_void; N]) -> Self {
        const {
            assert!(N <= 8);
        }
        let mut args = Self::default();
        args.p[..N].copy_from_slice(&pointers);
        args
    }
    pub(crate) fn ints<const N: usize>(mut self, values: [i64; N]) -> Self {
        const {
            assert!(N <= 6);
        }
        self.i[..N].copy_from_slice(&values);
        self
    }
    pub(crate) fn uints<const N: usize>(mut self, values: [u64; N]) -> Self {
        const {
            assert!(N <= 6);
        }
        self.u[..N].copy_from_slice(&values);
        self
    }
    pub(crate) fn flags<const N: usize>(mut self, values: [bool; N]) -> Self {
        const {
            assert!(N <= 4);
        }
        self.b[..N].copy_from_slice(&values);
        self
    }
}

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

#[repr(C)]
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
    pub fn_mcxt: *mut c_void,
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
    pub root: *mut c_void,
    pub arg0: *mut c_void,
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

unsafe extern "C" {
    pub(crate) fn bm25a_leaf_sys(op: c_int, a: *mut Bm25aCall, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn bm25a_ts_register_hooks(
        inval_cb: unsafe extern "C" fn(u64, c_int, u32),
        oldest: unsafe extern "C" fn(*mut c_void) -> u64,
        evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
        bytes: unsafe extern "C" fn(*mut c_void) -> usize,
    );
    pub(crate) fn bm25a_rs_own_try(
        cx: *mut c_void,
        ptr: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
        out_slot: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    static work_mem: c_int;
    static sift_format_version: c_int;
    fn GetDatabaseEncoding() -> c_int;
    pub fn sift_vis_nblocks(heap: *mut c_void) -> u32;
    fn tbm_add_page(tbm: *mut c_void, pageno: u32);
}

use crate::pg::externs::{get_rel_name, index_close, table_close};
use crate::pg::server::cstring_to_text_with_len;
use crate::planner_maintenance::pg_syms::RelationGetNumberOfBlocksInFork;

pub(crate) type LeafFn = unsafe extern "C" fn(c_int, *mut Bm25aCall, *mut SiftErrBuf) -> SiftStatus;

#[inline]
pub(crate) unsafe fn leaf_try(
    f: LeafFn,
    op: c_int,
    err: *mut SiftErrBuf,
    init: impl FnOnce(&mut Bm25aCall),
    extract: impl FnOnce(&Bm25aCall),
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    init(&mut a);
    let st = unsafe { f(op, &mut a, err) };
    if st == SiftStatus::Ok {
        extract(&a);
    }
    st
}

/* ---- Direct reuses of existing r3_host_* / ffi_pg primitives ---- */

pub(crate) use crate::host::r3_host_alloc as bm25a_palloc_try;
pub(crate) use crate::host::r3_host_check_interrupts as bm25a_check_interrupts_try;
pub(crate) use crate::host::r3_host_check_stack as bm25a_check_stack_try;
pub(crate) use crate::host::r3_host_mcxt_current as bm25a_mcxt_current;
pub(crate) use crate::host::r3_host_mcxt_delete as bm25a_mcxt_delete;
pub(crate) use crate::host::r3_host_mcxt_reset as bm25a_mcxt_reset;
pub(crate) use crate::host::r3_host_mcxt_switch as bm25a_mcxt_switch;
pub(crate) use crate::host::r3_host_repalloc as bm25a_repalloc_try;
pub(crate) unsafe fn bm25a_pfree(ptr: *mut c_void) {
    if !ptr.is_null() {
        unsafe { r3_host_pfree(ptr) };
    }
}
pub(crate) use crate::host::r3_host_mem_sample as bm25a_mem_sample;
pub(crate) use crate::pg::externs::sift_rs_owned_drop as bm25a_rs_owned_drop;

/* ---- Compact bm25a_leaf_sys dispatchers ---- */

pub(crate) unsafe fn bm25a_mcxt_create_try(
    parent: *mut c_void,
    name: *const c_char,
    tracked: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::new([parent, name.cast_mut().cast()]).flags([tracked]);
    let st = unsafe { bm25a_leaf_sys(4, &mut a, err) };
    if st == SiftStatus::Ok && !out.is_null() {
        unsafe { *out = a.p[2] };
    }
    st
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
    let mut a = Bm25aCall::new([
        msg.cast_mut().cast(),
        detail.cast_mut().cast(),
        hint.cast_mut().cast(),
    ])
    .ints([i64::from(tag)]);
    unsafe { bm25a_leaf_sys(13, &mut a, err) }
}
pub(crate) unsafe fn bm25a_work_mem_kb() -> c_int {
    unsafe { work_mem }
}
pub(crate) unsafe fn bm25a_budget_bytes(cls: c_int, npart: c_int, nops: c_int) -> usize {
    crate::bm25_host::sift_mem_budget_bytes(cls, npart, nops)
}
pub(crate) unsafe fn bm25a_budget_check_try(
    bytes: usize,
    limit_kb: c_int,
    op: *const c_char,
    guc: *const c_char,
    hint: *const c_char,
    err: *mut SiftErrBuf,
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
pub(crate) unsafe fn bm25a_limit(which: c_int, default_val: u64) -> u64 {
    let a = Bm25aCall::new([])
        .ints([i64::from(which)])
        .uints([default_val]);
    unsafe { a.invoke_infallible(bm25a_leaf_sys, 17).u[0] }
}
pub(crate) use crate::pg::externs::GetCurrentTimestamp as bm25a_now_us;
pub(crate) unsafe fn bm25a_is_utf8() -> bool {
    unsafe { GetDatabaseEncoding() == 6 }
}
pub(crate) unsafe fn bm25a_max_alloc_size() -> usize {
    0x3fff_ffff
}
pub(crate) unsafe fn bm25a_varhdrsz() -> usize {
    4
}
pub(crate) unsafe fn bm25a_blcksz() -> usize {
    8192
}
pub(crate) unsafe fn bm25a_alloc_small_max() -> usize {
    8 * 1024
}
pub(crate) unsafe fn bm25a_format_version() -> c_int {
    unsafe { sift_format_version }
}
pub(crate) unsafe fn bm25a_testing_knob(which: c_int) -> i64 {
    let a = Bm25aCall::new([]).ints([i64::from(which)]);
    unsafe { a.invoke_infallible(bm25a_leaf_sys, 21).i[0] }
}
pub(crate) unsafe fn bm25a_phase_visit(which: c_int) {
    let a = Bm25aCall::new([]).ints([i64::from(which)]);
    unsafe { a.invoke_infallible(bm25a_leaf_sys, 23) };
}
pub(crate) unsafe fn bm25a_test_phase_gate_try(phase: c_int) -> Result<(), SiftError> {
    unsafe {
        Bm25aCall::new([])
            .ints([i64::from(phase)])
            .invoke(bm25a_leaf_sys, 24)
    }?;
    Ok(())
}
pub(crate) unsafe fn bm25a_rel_name(rel: *mut c_void) -> *const c_char {
    let a = Bm25aCall::new([rel]);
    unsafe { a.invoke_infallible(bm25a_leaf_sys, 25).p[1].cast() }
}
pub(crate) unsafe fn bm25a_rel_oid_name_try(oid: u32) -> Result<*const c_char, SiftError> {
    guarded_call(|| unsafe { get_rel_name(oid).cast_const() })
}
pub(crate) unsafe fn bm25a_index_info(index: *mut c_void, out: *mut Bm25aIndexInfo) {
    let a = Bm25aCall::new([index, out.cast()]);
    unsafe { a.invoke_infallible(bm25a_leaf_sys, 27) };
}
pub(crate) unsafe fn bm25a_index_close(index: *mut c_void, keep_lock: bool) {
    unsafe { index_close(index, if keep_lock { 0 } else { 1 }) };
}
pub(crate) unsafe fn bm25a_table_close(rel: *mut c_void, keep_lock: bool) {
    unsafe { table_close(rel, if keep_lock { 0 } else { 1 }) };
}
pub(crate) unsafe fn bm25a_vis_nblocks_try(
    heap: *mut c_void,
    out: *mut u32,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe { *out = sift_vis_nblocks(heap) })
}
pub(crate) unsafe fn bm25a_rel_nblocks_try(rel: *mut c_void) -> Result<u32, SiftError> {
    guarded_call(|| unsafe { RelationGetNumberOfBlocksInFork(rel, 0) })
}
pub(crate) unsafe fn bm25a_text_slice(
    t: *mut c_void,
    ptr_out: *mut *const u8,
    len_out: *mut c_int,
) {
    let a = Bm25aCall::new([t]);
    let r = unsafe { a.invoke_infallible(bm25a_leaf_sys, 33) };
    unsafe {
        *ptr_out = r.p[1].cast();
        *len_out = r.i[0] as c_int;
    }
}
pub(crate) unsafe fn bm25a_datum_detoast_text_try(
    d: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::new([]).uints([d]);
    let st = unsafe { bm25a_leaf_sys(34, &mut a, err) };
    if st == SiftStatus::Ok && !out.is_null() {
        unsafe { *out = a.p[0] };
    }
    st
}
pub(crate) unsafe fn bm25a_cstring_to_text_try(
    s: *const u8,
    len: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !s.is_null() {
        return unsafe {
            crate::index_access::guarded_status(err, || {
                *out = cstring_to_text_with_len(s.cast(), len);
            })
        };
    }
    let mut a = Bm25aCall::new([]).ints([i64::from(len)]);
    let st = unsafe { bm25a_leaf_sys(35, &mut a, err) };
    if st == SiftStatus::Ok && !out.is_null() {
        unsafe { *out = a.p[1] };
    }
    st
}
pub(crate) unsafe fn bm25a_analyzer_cfg_from_index_try(
    index: *mut c_void,
    cfg: *mut SiftAnalyzerConfig,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe { crate::pg_misc_api::sift_analyzer_config_from_index(index, cfg) })
}
pub(crate) unsafe fn bm25a_analyzer_cfg_lookup_try(
    indexoid: u32,
    cfg: *mut SiftAnalyzerConfig,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe {
        crate::bm25_host::sift_analyzer_config_lookup_index(indexoid, cfg.cast())
    })
}
pub(crate) unsafe fn bm25a_analyzer_create_try(
    cfg: *const SiftAnalyzerConfig,
    cx: *mut c_void,
) -> Result<*mut crate::analyze::RsAnalyzer, SiftError> {
    guarded_call(|| unsafe { crate::analyze_api::sift_analyzer_create(cfg, cx) })
}
pub(crate) unsafe fn bm25a_analyze_doc_try(
    an: *mut c_void,
    text: *const u8,
    len: c_int,
    terms_out: *mut *mut SiftTermFreq,
    dl_out: *mut u32,
    nterms_out: *mut c_int,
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
    dl_io: *mut u32,
    out_terms: *mut *mut SiftTermFreq,
    out_n: *mut c_int,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe {
        *out_n = crate::pg_doc_api::sift_bm25_unique_terms(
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
    index: *mut c_void,
    nkeys: c_int,
    norderbys: c_int,
    opaque: *mut c_void,
    out_scan: *mut *mut c_void,
) -> Result<(), SiftError> {
    let a = unsafe {
        Bm25aCall::new([index, opaque])
            .ints([i64::from(nkeys), i64::from(norderbys)])
            .invoke(bm25a_leaf_sys, 50)
    }?;
    unsafe { *out_scan = a.p[2] };
    Ok(())
}
pub(crate) unsafe fn bm25a_am_scan_opaque(scan: *mut c_void) -> *mut c_void {
    let a = Bm25aCall::new([scan]);
    unsafe { a.invoke_infallible(bm25a_leaf_sys, 51).p[1] }
}
pub(crate) unsafe fn bm25a_am_scan_copy_keys(scan: *mut c_void, keys: *const c_void) {
    let a = Bm25aCall::new([scan, keys.cast_mut()]);
    unsafe { a.invoke_infallible(bm25a_leaf_sys, 52) };
}
pub(crate) unsafe fn bm25a_am_scan_meta(
    scan: *mut c_void,
    index_out: *mut *mut c_void,
    heap_out: *mut *mut c_void,
    keys_out: *mut *const c_void,
    nkeys_out: *mut c_int,
) {
    let a = Bm25aCall::new([scan]);
    let r = unsafe { a.invoke_infallible(bm25a_leaf_sys, 53) };
    unsafe {
        *index_out = r.p[1];
        *heap_out = r.p[2];
        *keys_out = r.p[3];
        *nkeys_out = r.i[0] as c_int;
    }
}
pub(crate) unsafe fn bm25a_am_scan_get_key(
    keys: *const c_void,
    idx: c_int,
    out: *mut Bm25aScanKey,
) {
    let a = Bm25aCall::new([keys.cast_mut(), out.cast()]).ints([i64::from(idx)]);
    unsafe { a.invoke_infallible(bm25a_leaf_sys, 54) };
}
pub(crate) unsafe fn bm25a_am_scan_set_tid(scan: *mut c_void, blk: u32, off: u16) {
    let a = Bm25aCall::new([scan]).uints([u64::from(blk), u64::from(off)]);
    unsafe { a.invoke_infallible(bm25a_leaf_sys, 55) };
}
pub(crate) unsafe fn bm25a_am_tbm_add_tuples_try(
    tbm: *mut c_void,
    blk: u32,
    offs: *const u16,
    n: c_int,
    recheck: bool,
) -> Result<(), SiftError> {
    unsafe {
        Bm25aCall::new([tbm, offs.cast_mut().cast()])
            .uints([u64::from(blk)])
            .ints([i64::from(n)])
            .flags([recheck])
            .invoke(bm25a_leaf_sys, 56)
    }?;
    Ok(())
}
pub(crate) unsafe fn bm25a_am_tbm_add_page_try(
    tbm: *mut c_void,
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::index_access::build_progress::scan_compile_query_rs(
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
    pm: *mut CSiftPageMatch,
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
    oid_out: *mut u32,
    found_out: *mut bool,
) -> Result<(), SiftError> {
    let a = unsafe { Bm25aCall::new([qualified.cast_mut().cast()]).invoke(bm25a_leaf_sys, 64) }?;
    unsafe {
        *oid_out = a.u[0] as u32;
        *found_out = a.b[0];
    };
    Ok(())
}
pub(crate) unsafe fn bm25a_ts_config_lenmap_try(cfg: u32) -> Result<c_int, SiftError> {
    let a = unsafe {
        Bm25aCall::new([])
            .uints([u64::from(cfg)])
            .invoke(bm25a_leaf_sys, 65)
    }?;
    Ok(a.i[0] as c_int)
}
pub(crate) unsafe fn bm25a_ts_dict_count_try(
    cfg: u32,
    tok_type: c_int,
) -> Result<c_int, SiftError> {
    let a = unsafe {
        Bm25aCall::new([])
            .uints([u64::from(cfg)])
            .ints([i64::from(tok_type)])
            .invoke(bm25a_leaf_sys, 66)
    }?;
    Ok(a.i[1] as c_int)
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
        Bm25aCall::new([w.cast_mut().cast(), out_buf.cast(), res_out.cast()])
            .uints([u64::from(cfg)])
            .ints([
                i64::from(tok_type),
                i64::from(dict_idx),
                i64::from(len),
                i64::from(out_cap),
            ])
            .invoke(bm25a_leaf_sys, 67)
    }?;
    Ok(())
}
pub(crate) use crate::bm25_host::sift_cache_room as bm25a_ts_cache_room;
pub(crate) unsafe fn bm25a_ts_cache_tick() -> u64 {
    crate::bm25_host::sift_cache_tick()
}

//! Shared `Bm25aCall` POD bag + system/AM/TS leaf wrappers over `bm25a_leaf_sys`
//! in `src/host_pg/bm25_pg_a.c`, reusing `r3_bm25_ffi::host::r3_host_*` primitives.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::{SiftAnalyzerConfig, SiftQuery, SiftTermFreq};
use crate::r3_bm25_ffi::eval_abi::CSiftPageMatch;
use crate::r3_bm25_ffi::host::{
    r3_host_alloc, r3_host_check_interrupts, r3_host_check_stack, r3_host_mcxt_current,
    r3_host_mcxt_delete, r3_host_mcxt_reset, r3_host_mcxt_switch, r3_host_mem_sample,
    r3_host_pfree, r3_host_repalloc,
};

pub(crate) use crate::r3_bm25_ffi::pg_a::host_doc::*;
pub(crate) use crate::r3_bm25_ffi::pg_a::host_funcs::*;

/// Uniform POD argument bag matching `Bm25aCall` in `bm25_pg_a.c` & `bm25_pg_a_ext.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct Bm25aCall {
    pub p: [*mut c_void; 8],
    pub u: [u64; 6],
    pub i: [i64; 6],
    pub f: [f64; 4],
    pub b: [bool; 4],
}

impl Bm25aCall {
    #[inline]
    pub(crate) fn set_p(&mut self, ps: &[*mut c_void]) {
        for (dst, &src) in self.p.iter_mut().zip(ps) {
            *dst = src;
        }
    }
}

impl Default for Bm25aCall {
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 8],
            u: [0; 6],
            i: [0; 6],
            f: [0.0; 4],
            b: [false; 4],
        }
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
#[derive(Copy, Clone, Debug)]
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

impl Default for Bm25aFuncArgs {
    fn default() -> Self {
        Self {
            nargs: 0,
            isnull: [false; 6],
            vals: [0; 6],
            arg0_type: 0,
            collation: 0,
            fn_mcxt: ptr::null_mut(),
            fn_extra: ptr::null_mut(),
            rsinfo: ptr::null_mut(),
            arg0_is_const: false,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

impl Default for Bm25aSupportInfo {
    fn default() -> Self {
        Self {
            kind: 0,
            funcid: 0,
            is_match_func: false,
            is_match_idx_func: false,
            is_join: false,
            has_root: false,
            root: ptr::null_mut(),
            arg0: ptr::null_mut(),
            arg1: ptr::null_mut(),
            arg2: ptr::null_mut(),
            var_relid: 0,
            arg1_is_nonnull_const: false,
            arg2_is_const: false,
            arg2_oid: 0,
            idx_matches_am_single: false,
            idx_oid: 0,
            idx_collation: 0,
        }
    }
}

unsafe extern "C" {
    pub(crate) fn bm25a_call_try(
        cb: unsafe extern "C" fn(*mut c_void),
        ctx: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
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
    fn sift_rs_owned_drop(slot: *mut c_void);
    static work_mem: c_int;
    static sift_format_version: c_int;
    fn MemoryContextMemAllocated(context: *mut c_void, recurse: bool) -> usize;
    fn MemoryContextSetParent(context: *mut c_void, new_parent: *mut c_void);
    fn GetCurrentTimestamp() -> i64;
    fn GetDatabaseEncoding() -> c_int;
    fn get_rel_name(relid: u32) -> *mut c_char;
    fn index_close(relation: *mut c_void, lockmode: c_int);
    fn table_close(relation: *mut c_void, lockmode: c_int);
    fn sift_vis_nblocks(heap: *mut c_void) -> u32;
    fn RelationGetNumberOfBlocksInFork(relation: *mut c_void, fork_num: c_int) -> u32;
    fn tbm_add_page(tbm: *mut c_void, pageno: u32);
    fn sift_cache_room(bytes: usize) -> bool;
    fn sift_analyzer_config_lookup_index(indexoid: u32, cfg: *mut SiftAnalyzerConfig);
    fn cstring_to_text_with_len(s: *const c_char, len: c_int) -> *mut c_void;
}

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

#[inline]
unsafe fn sys_nf(op: c_int, mut a: Bm25aCall) -> Bm25aCall {
    let _ = unsafe { bm25a_leaf_sys(op, &mut a, ptr::null_mut()) };
    a
}

/* ---- Direct reuses of existing r3_host_* / ffi_pg primitives ---- */

pub(crate) unsafe fn bm25a_check_interrupts_try(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { r3_host_check_interrupts(err) }
}
pub(crate) unsafe fn bm25a_check_stack_try(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { r3_host_check_stack(err) }
}
pub(crate) unsafe fn bm25a_mcxt_current() -> *mut c_void {
    unsafe { r3_host_mcxt_current() }
}
pub(crate) unsafe fn bm25a_mcxt_switch(cx: *mut c_void) -> *mut c_void {
    unsafe { r3_host_mcxt_switch(cx) }
}
pub(crate) unsafe fn bm25a_mcxt_reset_try(cx: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { r3_host_mcxt_reset(cx) };
    SiftStatus::Ok
}
pub(crate) unsafe fn bm25a_mcxt_delete_try(cx: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { r3_host_mcxt_delete(cx) };
    SiftStatus::Ok
}
pub(crate) unsafe fn bm25a_palloc_try(
    cx: *mut c_void,
    bytes: usize,
    zero: bool,
    huge: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { r3_host_alloc(cx, bytes, zero, huge, out, err) }
}
pub(crate) unsafe fn bm25a_repalloc_try(
    ptr: *mut c_void,
    bytes: usize,
    huge: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { r3_host_repalloc(ptr, bytes, huge, out, err) }
}
pub(crate) unsafe fn bm25a_pfree(ptr: *mut c_void) {
    if !ptr.is_null() {
        unsafe { r3_host_pfree(ptr) };
    }
}
pub(crate) unsafe fn bm25a_mem_sample() {
    unsafe { r3_host_mem_sample() };
}
pub(crate) unsafe fn bm25a_rs_owned_drop(slot: *mut c_void) {
    unsafe { sift_rs_owned_drop(slot) };
}

/* ---- Compact bm25a_leaf_sys dispatchers ---- */

pub(crate) unsafe fn bm25a_mcxt_create_try(
    parent: *mut c_void,
    name: *const c_char,
    tracked: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = parent;
    a.p[1] = name.cast_mut().cast();
    a.b[0] = tracked;
    let st = unsafe { bm25a_leaf_sys(4, &mut a, err) };
    if st == SiftStatus::Ok && !out.is_null() {
        unsafe { *out = a.p[2] };
    }
    st
}
pub(crate) unsafe fn bm25a_mcxt_mem_allocated(cx: *mut c_void, recurse: bool) -> usize {
    unsafe { MemoryContextMemAllocated(cx, recurse) }
}
pub(crate) unsafe fn bm25a_mcxt_set_parent(cx: *mut c_void, parent: *mut c_void) {
    unsafe { MemoryContextSetParent(cx, parent) };
}
pub(crate) unsafe fn bm25a_ereport_try(
    tag: c_int,
    msg: *const c_char,
    detail: *const c_char,
    hint: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.i[0] = i64::from(tag);
    a.p[0] = msg.cast_mut().cast();
    a.p[1] = detail.cast_mut().cast();
    a.p[2] = hint.cast_mut().cast();
    unsafe { bm25a_leaf_sys(13, &mut a, err) }
}
pub(crate) unsafe fn bm25a_work_mem_kb() -> c_int {
    unsafe { work_mem }
}
pub(crate) unsafe fn bm25a_budget_bytes(cls: c_int, npart: c_int, nops: c_int) -> usize {
    crate::r3_core_ffi::memtrack::sift_mem_budget_bytes(cls, npart, nops)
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
    let mut a = Bm25aCall::default();
    a.i[0] = i64::from(which);
    a.u[0] = default_val;
    unsafe { sys_nf(17, a).u[0] }
}
pub(crate) unsafe fn bm25a_now_us() -> i64 {
    unsafe { GetCurrentTimestamp() }
}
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
    let mut a = Bm25aCall::default();
    a.i[0] = i64::from(which);
    unsafe { sys_nf(21, a).i[0] }
}
pub(crate) unsafe fn bm25a_phase_visit(which: c_int) {
    let mut a = Bm25aCall::default();
    a.i[0] = i64::from(which);
    unsafe { sys_nf(23, a) };
}
pub(crate) unsafe fn bm25a_test_phase_gate_try(phase: c_int, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.i[0] = i64::from(phase);
    unsafe { bm25a_leaf_sys(24, &mut a, err) }
}
pub(crate) unsafe fn bm25a_rel_name(rel: *mut c_void) -> *const c_char {
    let mut a = Bm25aCall::default();
    a.p[0] = rel;
    unsafe { sys_nf(25, a).p[1].cast() }
}
pub(crate) unsafe fn bm25a_rel_oid_name_try(
    oid: u32,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *out = get_rel_name(oid).cast();
        })
    }
}
pub(crate) unsafe fn bm25a_index_info(index: *mut c_void, out: *mut Bm25aIndexInfo) {
    let mut a = Bm25aCall::default();
    a.p[0] = index;
    a.p[1] = out.cast();
    unsafe { sys_nf(27, a) };
}
pub(crate) unsafe fn bm25a_index_close(index: *mut c_void, keep_lock: bool) {
    unsafe { index_close(index, if keep_lock { 0 } else { 1 }) };
}
pub(crate) unsafe fn bm25a_table_open_try(
    oid: u32,
    must_exist: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf_try(
            bm25a_leaf_sys,
            29,
            err,
            |a| {
                a.u[0] = u64::from(oid);
                a.b[0] = must_exist;
            },
            |a| *out = a.p[0],
        )
    }
}
pub(crate) unsafe fn bm25a_table_close(rel: *mut c_void, keep_lock: bool) {
    unsafe { table_close(rel, if keep_lock { 0 } else { 1 }) };
}
pub(crate) unsafe fn bm25a_vis_nblocks_try(
    heap: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *out = sift_vis_nblocks(heap);
        })
    }
}
pub(crate) unsafe fn bm25a_rel_nblocks_try(
    rel: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *out = RelationGetNumberOfBlocksInFork(rel, 0);
        })
    }
}
pub(crate) unsafe fn bm25a_text_slice(
    t: *mut c_void,
    ptr_out: *mut *const u8,
    len_out: *mut c_int,
) {
    let mut a = Bm25aCall::default();
    a.p[0] = t;
    let r = unsafe { sys_nf(33, a) };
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
    let mut a = Bm25aCall::default();
    a.u[0] = d;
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
            crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
                *out = cstring_to_text_with_len(s.cast(), len);
            })
        };
    }
    let mut a = Bm25aCall::default();
    a.i[0] = i64::from(len);
    let st = unsafe { bm25a_leaf_sys(35, &mut a, err) };
    if st == SiftStatus::Ok && !out.is_null() {
        unsafe { *out = a.p[1] };
    }
    st
}
pub(crate) unsafe fn bm25a_analyzer_cfg_from_index_try(
    index: *mut c_void,
    cfg: *mut SiftAnalyzerConfig,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            crate::r3_bm25_ffi::pg_misc_api::sift_analyzer_config_from_index(index, cfg);
        })
    }
}
pub(crate) unsafe fn bm25a_analyzer_cfg_lookup_try(
    indexoid: u32,
    cfg: *mut SiftAnalyzerConfig,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            sift_analyzer_config_lookup_index(indexoid, cfg);
        })
    }
}
pub(crate) unsafe fn bm25a_analyzer_create_try(
    cfg: *const SiftAnalyzerConfig,
    cx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *out = crate::bm25_engine::analyze_api::sift_analyzer_create(cfg, cx).cast();
        })
    }
}
pub(crate) unsafe fn bm25a_analyze_doc_try(
    an: *mut c_void,
    text: *const u8,
    len: c_int,
    terms_out: *mut *mut SiftTermFreq,
    dl_out: *mut u32,
    nterms_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *nterms_out = crate::bm25_engine::analyze_api::sift_analyze_doc(
                an.cast(),
                text.cast(),
                len,
                terms_out,
                dl_out,
            );
        })
    }
}
pub(crate) unsafe fn bm25a_unique_terms_try(
    an: *mut c_void,
    terms: *const SiftTermFreq,
    nterms: c_int,
    key: u64,
    dl_io: *mut u32,
    out_terms: *mut *mut SiftTermFreq,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *out_n = crate::r3_bm25_ffi::pg_doc_api::sift_bm25_unique_terms(
                an.cast(),
                terms,
                nterms,
                key,
                dl_io,
                out_terms,
            );
        })
    }
}
pub(crate) unsafe fn bm25a_am_scan_alloc_try(
    index: *mut c_void,
    nkeys: c_int,
    norderbys: c_int,
    opaque: *mut c_void,
    out_scan: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = index;
    a.p[1] = opaque;
    a.i[0] = i64::from(nkeys);
    a.i[1] = i64::from(norderbys);
    let st = unsafe { bm25a_leaf_sys(50, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_scan = a.p[2] };
    }
    st
}
pub(crate) unsafe fn bm25a_am_scan_opaque(scan: *mut c_void) -> *mut c_void {
    let mut a = Bm25aCall::default();
    a.p[0] = scan;
    unsafe { sys_nf(51, a).p[1] }
}
pub(crate) unsafe fn bm25a_am_scan_copy_keys(scan: *mut c_void, keys: *const c_void) {
    let mut a = Bm25aCall::default();
    a.p[0] = scan;
    a.p[1] = keys.cast_mut();
    unsafe { sys_nf(52, a) };
}
pub(crate) unsafe fn bm25a_am_scan_meta(
    scan: *mut c_void,
    index_out: *mut *mut c_void,
    heap_out: *mut *mut c_void,
    keys_out: *mut *const c_void,
    nkeys_out: *mut c_int,
) {
    let mut a = Bm25aCall::default();
    a.p[0] = scan;
    let r = unsafe { sys_nf(53, a) };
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
    let mut a = Bm25aCall::default();
    a.p[0] = keys.cast_mut();
    a.p[1] = out.cast();
    a.i[0] = i64::from(idx);
    unsafe { sys_nf(54, a) };
}
pub(crate) unsafe fn bm25a_am_scan_set_tid(scan: *mut c_void, blk: u32, off: u16) {
    let mut a = Bm25aCall::default();
    a.p[0] = scan;
    a.u[0] = u64::from(blk);
    a.u[1] = u64::from(off);
    unsafe { sys_nf(55, a) };
}
pub(crate) unsafe fn bm25a_am_tbm_add_tuples_try(
    tbm: *mut c_void,
    blk: u32,
    offs: *const u16,
    n: c_int,
    recheck: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = tbm;
    a.p[1] = offs.cast_mut().cast();
    a.u[0] = u64::from(blk);
    a.i[0] = i64::from(n);
    a.b[0] = recheck;
    unsafe { bm25a_leaf_sys(56, &mut a, err) }
}
pub(crate) unsafe fn bm25a_am_tbm_add_page_try(
    tbm: *mut c_void,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            tbm_add_page(tbm, blk);
        })
    }
}
pub(crate) unsafe fn bm25a_am_bitmap_setup_try(
    scan: *mut c_void,
    cxt: *mut c_void,
    st_out: *mut *mut c_void,
    errctx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = scan;
    a.p[1] = cxt;
    let st = unsafe { bm25a_leaf_sys(58, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *st_out = a.p[2];
            *errctx_out = a.p[3];
        }
    }
    st
}
pub(crate) unsafe fn bm25a_am_bitmap_teardown(
    st: *mut c_void,
    errctx: *mut c_void,
    elapsed_us: i64,
) {
    let mut a = Bm25aCall::default();
    a.p[0] = st;
    a.p[1] = errctx;
    a.i[0] = elapsed_us;
    unsafe { sys_nf(59, a) };
}
pub(crate) unsafe fn bm25a_am_build_query_try(
    st: *mut c_void,
    columns: bool,
    attno: i16,
    arg: u64,
    out_q: *mut *mut SiftQuery,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = st;
    a.b[0] = columns;
    a.i[0] = i64::from(attno);
    a.u[0] = arg;
    let rc = unsafe { bm25a_leaf_sys(60, &mut a, err) };
    if rc == SiftStatus::Ok {
        unsafe { *out_q = a.p[1].cast() };
    }
    rc
}
pub(crate) unsafe fn bm25a_am_iter_begin_try(
    st: *mut c_void,
    queries: *mut *mut SiftQuery,
    nqueries: c_int,
    out_it: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            let plan = crate::r3_bm25_ffi::eval_api::sift_plan_bind(
                st.cast(),
                queries.cast(),
                nqueries,
                0,
            );
            *out_it = crate::r3_bm25_ffi::eval_api::sift_iter_begin(plan).cast();
        })
    }
}
pub(crate) unsafe fn bm25a_am_iter_next_try(
    it: *mut c_void,
    pm: *mut CSiftPageMatch,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *ok_out = crate::r3_bm25_ffi::eval_api::sift_iter_next(it.cast(), pm);
        })
    }
}
pub(crate) unsafe fn bm25a_am_iter_end(it: *mut c_void) {
    if !it.is_null() {
        unsafe { crate::r3_bm25_ffi::iter::sift_iter_end(it.cast()) };
    }
}
pub(crate) unsafe fn bm25a_ts_regconfig_oid_try(
    qualified: *const c_char,
    oid_out: *mut u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = qualified.cast_mut().cast();
    let st = unsafe { bm25a_leaf_sys(64, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *oid_out = a.u[0] as u32;
            *found_out = a.b[0];
        }
    }
    st
}
pub(crate) unsafe fn bm25a_ts_config_lenmap_try(
    cfg: u32,
    lenmap_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.u[0] = u64::from(cfg);
    let st = unsafe { bm25a_leaf_sys(65, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *lenmap_out = a.i[0] as c_int };
    }
    st
}
pub(crate) unsafe fn bm25a_ts_dict_count_try(
    cfg: u32,
    tok_type: c_int,
    count_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.u[0] = u64::from(cfg);
    a.i[0] = i64::from(tok_type);
    let st = unsafe { bm25a_leaf_sys(66, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *count_out = a.i[1] as c_int };
    }
    st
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.u[0] = u64::from(cfg);
    a.i[0] = i64::from(tok_type);
    a.i[1] = i64::from(dict_idx);
    a.i[2] = i64::from(len);
    a.i[3] = i64::from(out_cap);
    a.p[0] = w.cast_mut().cast();
    a.p[1] = out_buf.cast();
    a.p[2] = res_out.cast();
    unsafe { bm25a_leaf_sys(67, &mut a, err) }
}
pub(crate) unsafe fn bm25a_ts_cache_room(bytes: usize) -> bool {
    unsafe { sift_cache_room(bytes) }
}
pub(crate) unsafe fn bm25a_ts_cache_tick() -> u64 {
    crate::r3_core_ffi::cachebudget_evict::sift_cache_tick()
}

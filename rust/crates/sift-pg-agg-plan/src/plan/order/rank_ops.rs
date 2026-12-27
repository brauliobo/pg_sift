//! C-ABI entrypoints for `Sift Sort` (`RankState`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{HostSlot, PgExecutorState, PgExplainState, SiftErrBuf, SiftStatus};
use sift_planner::sort_layout::RANK_MAX_KEYS;

use super::bsort::sift_bsort_end;
use super::bsort_cursor::sift_rs_bsort_get_slot;
use super::rank::{
    CRankKeyInit, RankKeyState, RankState, kind_from_u32, rank_fill, rank_free,
    sift_apc_rank_clear_slot, sift_apc_rank_store_tuple,
};
use crate::hooks::{explain_group, explain_int, explain_text, explain_uint};
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;
use sift_pg_core::st_try;

#[repr(C)]
#[derive(Default)]
struct RankInputs {
    parent: *mut c_void,
    context: *mut c_void,
    tuples: *mut c_void,
    row: *mut c_void,
    desc: *mut c_void,
    child: *mut c_void,
    slot: *mut c_void,
    random: bool,
    nkeys: c_int,
}

unsafe extern "C" {
    fn sift_rank_begin_pg(
        node: *mut c_void,
        estate: *mut PgExecutorState,
        flags: c_int,
        keys: *mut CRankKeyInit,
        out: *mut RankInputs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_rank_own(
        node: *mut c_void,
        parent: *mut c_void,
        state: *mut c_void,
        release: unsafe extern "C" fn(*mut c_void),
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_rank_scan(node: *mut c_void, slot: *mut *mut HostSlot) -> bool;
    fn sift_rank_state(node: *mut c_void) -> *mut c_void;
    fn sift_rank_end_pg(node: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_rank_rescan_pg(node: *mut c_void, reuse: *mut bool, err: *mut SiftErrBuf)
    -> SiftStatus;
    fn sift_rank_rescan_child(node: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_rank_explain_keys(
        node: *mut c_void,
        ancestors: *mut c_void,
        es: *mut PgExplainState,
        analyze: *mut bool,
        text: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Allocates a Rust `RankState` handle for `Sift Sort`.
///
/// # Safety
/// `keys_init` must point to `nkeys` valid `CRankKeyInit` entries.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_rank_new(
    pcxt: *mut c_void,
    cxt: *mut c_void,
    tupcxt: *mut c_void,
    rowcxt: *mut c_void,
    desc: *mut c_void,
    child: *mut c_void,
    scan_slot: *mut c_void,
    random: bool,
    nkeys: c_int,
    keys_init: *const CRankKeyInit,
) -> *mut RankState {
    // SAFETY: caller guarantees `keys_init` has `nkeys` items.
    let init_slice = unsafe { slice::from_raw_parts(keys_init, nkeys as usize) };
    let mut keys = Vec::with_capacity(init_slice.len());
    for ki in init_slice {
        let ik = kind_from_u32(ki.init_kind);
        keys.push(RankKeyState {
            att: ki.att,
            sortop: ki.sortop,
            collation: ki.collation,
            nulls_first: ki.nulls_first,
            reverse: ki.reverse,
            typlen: ki.typlen,
            byval: ki.byval,
            ssup: ki.ssup,
            init_kind: ik,
            kind: ik,
            valcxt: ptr::null_mut(),
            slot: Vec::new(),
            mask: 0,
            val: Vec::new(),
            hash: Vec::new(),
            nd: 0,
            cap: 0,
            ids: Vec::new(),
            u32_vals: Vec::new(),
            u64_vals: Vec::new(),
            nullbits: Vec::new(),
            min_u: 0,
            max_u: 0,
            has_null: false,
            has_val: false,
            row_bytes: 0,
            hash_bytes: 0,
        });
    }
    Box::into_raw(Box::new(RankState {
        keys,
        pcxt,
        cxt,
        tupcxt,
        rowcxt,
        desc,
        child,
        scan_slot,
        tups: Vec::new(),
        nrows: 0,
        cap: 0,
        bytes: 0,
        key_bytes: 0,
        perm: Vec::new(),
        prefix_keys: 0,
        ntie_groups: 0,
        done: false,
        ts: ptr::null_mut(),
        why_code: 0,
        random,
        current: 0,
        eof: false,
        mark: 0,
        mark_eof: false,
        mem: 0,
    }))
}

/// Drops a `RankState` handle (called by PG `MemoryContextCallback` or `rank_end`).
///
/// # Safety
/// `ptr` must be null or returned by `sift_rs_rank_new` and not yet dropped.
pub unsafe extern "C" fn sift_rs_rank_drop(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: reclaims ownership of `Box<RankState>`.
    let _ = unsafe { Box::from_raw(ptr.cast::<RankState>()) };
}

/// Executes one step of `Sift Sort` (`rank_exec`).
///
/// # Safety
/// `st` and `err` must be valid.
pub unsafe fn sift_rs_rank_exec(
    st: *mut RankState,
    forward: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `st` is valid.
    let ex = unsafe { &mut *st };
    if !ex.done {
        // SAFETY: fills and sorts rows from child.
        if let Err(rc) = unsafe { rank_fill(ex, err) } {
            return rc;
        }
    }
    if !ex.ts.is_null() {
        let mut has_row = false;
        // SAFETY: reads next tuple from fallback block sort.
        return unsafe {
            sift_rs_bsort_get_slot(ex.ts, forward, ex.scan_slot.cast(), &mut has_row, err)
        };
    }
    // SAFETY: clears output scan slot.
    unsafe { sift_apc_rank_clear_slot(ex.scan_slot.cast()) };
    if forward {
        if ex.current >= ex.nrows {
            ex.eof = true;
            return SiftStatus::Ok;
        }
        let idx = ex.perm[ex.current as usize] as usize;
        ex.current += 1;
        // SAFETY: stores MinimalTuple into scan slot.
        unsafe { sift_apc_rank_store_tuple(ex.scan_slot.cast(), ex.tups[idx]) };
        return SiftStatus::Ok;
    }
    if ex.current == 0 {
        return SiftStatus::Ok;
    }
    if ex.eof {
        ex.eof = false;
    } else {
        ex.current -= 1;
        if ex.current == 0 {
            return SiftStatus::Ok;
        }
    }
    let idx = ex.perm[(ex.current - 1) as usize] as usize;
    // SAFETY: stores MinimalTuple into scan slot.
    unsafe { sift_apc_rank_store_tuple(ex.scan_slot.cast(), ex.tups[idx]) };
    SiftStatus::Ok
}

/// Ends `RankState`'s child `SiftBlockSort` if active.
///
/// # Safety
/// `st` may be null or valid.
pub unsafe fn sift_rs_rank_end_bsort(st: *mut RankState) {
    if st.is_null() {
        return;
    }
    // SAFETY: `st` is valid.
    let ex = unsafe { &mut *st };
    if !ex.ts.is_null() {
        // SAFETY: ends fallback block sort.
        unsafe { sift_bsort_end(ex.ts) };
        ex.ts = ptr::null_mut();
    }
}

/// Handles `rank_rescan`: returns true if the already-sorted data was rewound in place.
///
/// # Safety
/// `st`, `rewound_out`, and `err` must be valid.
pub unsafe fn sift_rs_rank_rescan(
    st: *mut RankState,
    can_reuse: bool,
    rewound_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `st` is valid.
    let ex = unsafe { &mut *st };
    if ex.done && ex.random && can_reuse {
        if !ex.ts.is_null() {
            // SAFETY: rescans fallback block sort.
            st_try!(unsafe { super::bsort_cursor::sift_rs_bsort_rescan(ex.ts, err) });
        }
        ex.current = 0;
        ex.eof = false;
        // SAFETY: output pointer is writable.
        unsafe { *rewound_out = true };
        return SiftStatus::Ok;
    }
    if !ex.ts.is_null() {
        // SAFETY: tears down fallback block sort.
        unsafe { sift_bsort_end(ex.ts) };
        ex.ts = ptr::null_mut();
    }
    // SAFETY: frees rank pass buffers.
    unsafe { rank_free(ex) };
    ex.done = false;
    ex.why_code = 0;
    ex.mem = 0;
    // SAFETY: output pointer is writable.
    unsafe { *rewound_out = false };
    SiftStatus::Ok
}

/// Marks current position in `Sift Sort`.
///
/// # Safety
/// `st` must be valid.
pub unsafe fn sift_rs_rank_mark(st: *mut RankState) {
    // SAFETY: `st` is valid.
    let ex = unsafe { &mut *st };
    if !ex.ts.is_null() {
        // SAFETY: marks fallback block sort.
        unsafe { super::bsort_cursor::sift_bsort_mark(ex.ts) };
    }
    ex.mark = ex.current;
    ex.mark_eof = ex.eof;
}

/// Restores marked position in `Sift Sort`.
///
/// # Safety
/// `st` must be valid.
pub unsafe fn sift_rs_rank_restore(st: *mut RankState) {
    // SAFETY: `st` is valid.
    let ex = unsafe { &mut *st };
    if !ex.ts.is_null() {
        // SAFETY: restores fallback block sort.
        unsafe { super::bsort_cursor::sift_bsort_restore(ex.ts) };
    }
    ex.current = ex.mark;
    ex.eof = ex.mark_eof;
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRankExplainInfo {
    pub done: bool,
    pub has_ts: bool,
    pub ts_spilled: bool,
    pub ts_spilled_bytes: u64,
    pub why_code: u8,
    pub prefix_keys: i32,
    pub nkeys: i32,
    pub ntie_groups: u64,
    pub mem: usize,
    pub key_kind: [u32; RANK_MAX_KEYS],
    pub key_nd: [u32; RANK_MAX_KEYS],
}

/// Populates `EXPLAIN ANALYZE` stats snapshot for `Sift Sort`.
///
/// # Safety
/// `st` and `out` must be valid.
pub unsafe fn sift_rs_rank_explain_info(st: *const RankState, out: &mut CRankExplainInfo) {
    // SAFETY: `st` is valid.
    let ex = unsafe { &*st };
    let mut info = CRankExplainInfo {
        done: ex.done,
        has_ts: !ex.ts.is_null(),
        ts_spilled: if !ex.ts.is_null() {
            // SAFETY: `ex.ts` is valid.
            unsafe { super::bsort::sift_bsort_spilled(ex.ts) }
        } else {
            false
        },
        ts_spilled_bytes: if !ex.ts.is_null() {
            // SAFETY: `ex.ts` is valid.
            unsafe { super::bsort::sift_bsort_spilled_bytes(ex.ts) }
        } else {
            0
        },
        why_code: ex.why_code,
        prefix_keys: ex.prefix_keys,
        nkeys: ex.keys.len() as i32,
        ntie_groups: ex.ntie_groups,
        mem: ex.mem,
        key_kind: [0; RANK_MAX_KEYS],
        key_nd: [0; RANK_MAX_KEYS],
    };
    for (i, k) in ex.keys.iter().enumerate().take(RANK_MAX_KEYS) {
        info.key_kind[i] = k.kind as u32;
        info.key_nd[i] = k.nd;
    }
    *out = info;
}

// ---- Sift Sort CustomExecMethods Direct Rust Entrypoints ----

/// `BeginCustomScan` for `Sift Sort`.
///
/// # Safety
/// `node` and `estate` must be valid PostgreSQL executor pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_rank_begin(
    node: *mut c_void,
    estate: *mut PgExecutorState,
    eflags: c_int,
) {
    // SAFETY: executes inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut init = [CRankKeyInit {
                att: 0,
                sortop: 0,
                collation: 0,
                nulls_first: false,
                reverse: false,
                typlen: 0,
                byval: false,
                init_kind: 0,
                ssup: ptr::null_mut(),
            }; RANK_MAX_KEYS];
            let mut inputs = RankInputs::default();
            st_try!(sift_rank_begin_pg(
                node,
                estate,
                eflags,
                init.as_mut_ptr(),
                &mut inputs,
                eb
            ));
            let rs = sift_rs_rank_new(
                inputs.parent,
                inputs.context,
                inputs.tuples,
                inputs.row,
                inputs.desc,
                inputs.child,
                inputs.slot,
                inputs.random,
                inputs.nkeys,
                init.as_ptr(),
            );
            sift_rank_own(node, inputs.parent, rs.cast(), sift_rs_rank_drop, eb)
        });
    }
}

/// `ExecCustomScan` for `Sift Sort`.
///
/// # Safety
/// `node` must be a valid `RankPgState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_rank_exec(node: *mut c_void) -> *mut c_void {
    let mut slot = ptr::null_mut();
    // SAFETY: executes inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let forward = sift_rank_scan(node, &mut slot);
            sift_rs_rank_exec(sift_rank_state(node).cast(), forward, eb)
        });
    }
    slot.cast()
}

/// `EndCustomScan` for `Sift Sort`.
///
/// # Safety
/// `node` must be a valid `RankPgState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_rank_end(node: *mut c_void) {
    // SAFETY: executes inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_rank_end_bsort(sift_rank_state(node).cast());
            sift_rank_end_pg(node, eb)
        });
    }
}

/// `ReScanCustomScan` for `Sift Sort`.
///
/// # Safety
/// `node` must be a valid `RankPgState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_rank_rescan(node: *mut c_void) {
    // SAFETY: executes inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut reuse = false;
            st_try!(sift_rank_rescan_pg(node, &mut reuse, eb));
            let mut rewound = false;
            st_try!(sift_rs_rank_rescan(
                sift_rank_state(node).cast(),
                reuse,
                &mut rewound,
                eb
            ));
            if !rewound {
                st_try!(sift_rank_rescan_child(node, eb));
            }
            SiftStatus::Ok
        });
    }
}

/// `MarkPosCustomScan` for `Sift Sort`.
///
/// # Safety
/// `node` must be a valid `RankPgState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_rank_mark(node: *mut c_void) {
    // SAFETY: reads `pg->rs` and delegates to `sift_rs_rank_mark`.
    unsafe {
        sift_rs_rank_mark(sift_rank_state(node).cast());
    }
}

/// `RestrPosCustomScan` for `Sift Sort`.
///
/// # Safety
/// `node` must be a valid `RankPgState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_rank_restore(node: *mut c_void) {
    // SAFETY: reads `pg->rs` and delegates to `sift_rs_rank_restore`.
    unsafe {
        sift_rs_rank_restore(sift_rank_state(node).cast());
    }
}

unsafe fn rank_explain_inner(
    node: *mut c_void,
    ancestors: *mut c_void,
    es: *mut PgExplainState,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut analyze = false;
    let mut text_fmt = false;
    // SAFETY: deparses the Sort Key list using the current node and ExplainState.
    st_try!(unsafe {
        sift_rank_explain_keys(node, ancestors, es, &mut analyze, &mut text_fmt, eb)
    });
    let mut info = CRankExplainInfo {
        done: false,
        has_ts: false,
        ts_spilled: false,
        ts_spilled_bytes: 0,
        why_code: 0,
        prefix_keys: 0,
        nkeys: 0,
        ntie_groups: 0,
        mem: 0,
        key_kind: [0; RANK_MAX_KEYS],
        key_nd: [0; RANK_MAX_KEYS],
    };
    // SAFETY: reads stats from `RankState`.
    unsafe { sift_rs_rank_explain_info(sift_rank_state(node).cast(), &mut info) };
    if !analyze || !info.done {
        return SiftStatus::Ok;
    }
    if info.has_ts {
        let m = if info.ts_spilled {
            c"External block sort"
        } else {
            c"Block sort"
        };
        let why = if info.why_code == 1 {
            c"memory"
        } else {
            c"distinct values"
        };
        // SAFETY: emits EXPLAIN properties under `SIFT_HOST_TRY`.
        unsafe {
            st_try!(explain_text(es, c"Sort Method".as_ptr(), m.as_ptr(), eb));
            st_try!(explain_text(
                es,
                c"Sort Fallback".as_ptr(),
                why.as_ptr(),
                eb
            ));
            return explain_uint(
                es,
                c"Sort Spill Bytes".as_ptr(),
                ptr::null(),
                info.ts_spilled_bytes,
                eb,
            );
        }
    }
    if info.prefix_keys < info.nkeys {
        // SAFETY: emits prefix sort EXPLAIN properties.
        unsafe {
            st_try!(explain_text(
                es,
                c"Sort Method".as_ptr(),
                c"Value ranks (prefix)".as_ptr(),
                eb
            ));
            st_try!(explain_int(
                es,
                c"Prefix Sort Keys".as_ptr(),
                ptr::null(),
                i64::from(info.prefix_keys),
                eb
            ));
            st_try!(explain_uint(
                es,
                c"Tie Groups".as_ptr(),
                ptr::null(),
                info.ntie_groups,
                eb
            ));
        }
    } else {
        // SAFETY: emits value ranks EXPLAIN property.
        st_try!(unsafe { explain_text(es, c"Sort Method".as_ptr(), c"Value ranks".as_ptr(), eb,) });
    }
    let nk = (info.nkeys.max(0) as usize).min(RANK_MAX_KEYS);
    if text_fmt {
        let mut s = String::new();
        for i in 0..nk {
            if i > 0 {
                s.push_str(", ");
            }
            if info.key_kind[i] == 0 {
                use core::fmt::Write;
                let _ = write!(s, "{}", info.key_nd[i]);
            } else if info.key_kind[i] == 4 {
                s.push_str("raw");
            } else {
                s.push_str("direct");
            }
        }
        s.push('\0');
        // SAFETY: `s` is NUL-terminated for the duration of this call.
        st_try!(unsafe {
            explain_text(
                es,
                c"Distinct Values Per Sort Key".as_ptr(),
                s.as_ptr().cast::<c_char>(),
                eb,
            )
        });
    } else {
        let grp = c"Distinct Values Per Sort Key".as_ptr();
        // SAFETY: emits structured EXPLAIN group.
        st_try!(unsafe { explain_group(true, es, grp, grp, true, eb) });
        for i in 0..nk {
            let lbl = format!("Key {}\0", i + 1);
            let lp = lbl.as_ptr().cast::<c_char>();
            if info.key_kind[i] == 0 {
                // SAFETY: `lbl` is NUL-terminated.
                st_try!(unsafe {
                    explain_uint(es, lp, ptr::null(), u64::from(info.key_nd[i]), eb)
                });
            } else {
                let txt = if info.key_kind[i] == 4 {
                    c"raw"
                } else {
                    c"direct"
                };
                // SAFETY: `lbl` and `txt` are NUL-terminated.
                st_try!(unsafe { explain_text(es, lp, txt.as_ptr(), eb) });
            }
        }
        // SAFETY: closes structured EXPLAIN group.
        st_try!(unsafe { explain_group(false, es, grp, grp, true, eb) });
    }
    // SAFETY: emits Sort Memory in kB.
    unsafe {
        explain_int(
            es,
            c"Sort Memory".as_ptr(),
            c"kB".as_ptr(),
            ((info.mem + 1023) / 1024) as i64,
            eb,
        )
    }
}

/// `ExplainCustomScan` for `Sift Sort`.
///
/// # Safety
/// `node`, `ancestors`, and `es` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_rank_explain(
    node: *mut c_void,
    ancestors: *mut c_void,
    es: *mut PgExplainState,
) {
    // SAFETY: `rank_explain_inner` drops all `String` locals before returning to `tgv_pg_rs_call`.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            rank_explain_inner(node, ancestors, es, eb)
        });
    }
}

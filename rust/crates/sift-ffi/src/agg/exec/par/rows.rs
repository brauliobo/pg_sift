//! Live C-ABI exports for `src/agg/par/rows.h`, replacing `src/agg/par/rows.c` (314 LOC).
//!
//! 100% pure Rust parallel Top-N of rows on compute threads: zero PG allocations,
//! zero `ereport`, zero C shell needed.

use crate::agg::exec::par::distinct::SIFT_ERR_WORK_MEM;
use crate::agg::exec::par::group::ARENAS_ELEM_SIZE;
use crate::agg::exec::par::group::ARENAS_OFF_W;
use crate::agg::exec::par::group::ARENAS_OFF_WORK;
use crate::agg::exec::par::group::SIFT_ARENA_ALIGN;
use crate::agg::exec::par::group::SIFT_ERR_INVALID_PARAM;
use crate::core_runtime::shm_par::{
    sift_bound_init, sift_bound_key_i64, sift_bound_load, sift_bound_raise, sift_err_fill,
    sift_par_topk_init, sift_par_topk_offer,
};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;
use sift_abi::agg::SIFT_STR_NULL;

use crate::agg::exec::group::cmp::CSiftArena;
use crate::agg::exec::par::tseries::CSiftErr;
use crate::c_host::sift_host_limit_get;

use crate::agg::exec::abi::agg::CSiftParArenas;
use crate::agg::exec::par::derive::CSiftStrRef;

pub(crate) const SIFT_PAR_ROWS_MAX_KEYS: usize = 12;
use crate::agg::exec::consts::SIFT_PAR_ROWS_K_MAX;
const STR_BYTES_MAX: usize = 64 << 10;

// Offsets used by helper pointer arithmetic in `par_rows.rs`.

type FillFn = unsafe extern "C" fn(
    arg: *mut c_void,
    t: c_int,
    lo: u32,
    hi: u32,
    scratch: *mut CSiftArena,
    batch: *mut CSiftParRowsBatch,
    err: *mut CSiftErr,
) -> bool;

type EmitFn = unsafe extern "C" fn(arg: *mut c_void, row: *const CSiftParRowsRow);

type TopKBetterFn = unsafe extern "C" fn(*const c_void, *const c_void, *const c_void) -> bool;
type TopKStoreFn = unsafe extern "C" fn(*mut c_void, *const c_void, *mut CSiftParTopK) -> bool;

/// C-ABI mirror of `SiftParTopK` (`src/core/par/topk.h`, size 80).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParTopK {
    pub slot: *mut u8,
    pub elem_size: usize,
    pub k: u32,
    pub n: u32,
    pub str_arena: CSiftArena,
    pub better: Option<TopKBetterFn>,
    pub store: Option<TopKStoreFn>,
    pub ctx: *const c_void,
}

/// C-ABI mirror of `SiftParRowsSpec` (`src/agg/par/rows.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParRowsSpec {
    pub nkeys: u8,
    pub is_str: [bool; SIFT_PAR_ROWS_MAX_KEYS],
    pub desc: [bool; SIFT_PAR_ROWS_MAX_KEYS],
    pub nulls_first: [bool; SIFT_PAR_ROWS_MAX_KEYS],
    pub _pad: u8,
    pub k: u16,
}

/// C-ABI mirror of `SiftParRowsHooks` (`src/agg/par/rows.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParRowsHooks {
    pub fill: Option<FillFn>,
    pub emit: Option<EmitFn>,
    pub arg: *mut c_void,
}

/// C-ABI mirror of `SiftParRowsBatch` (`src/agg/par/rows.h`, size 304).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParRowsBatch {
    pub n: u32,
    pub _pad: u32,
    pub tid: *const u64,
    pub key: [*const i64; SIFT_PAR_ROWS_MAX_KEYS],
    pub isnull: [*const u8; SIFT_PAR_ROWS_MAX_KEYS],
    pub str_vals: [*const CSiftStrRef; SIFT_PAR_ROWS_MAX_KEYS],
}

/// C-ABI mirror of `SiftParRowsRow` (`src/agg/par/rows.h`, size 312).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParRowsRow {
    pub tid: u64,
    pub key: [i64; SIFT_PAR_ROWS_MAX_KEYS],
    pub str_vals: [CSiftStrRef; SIFT_PAR_ROWS_MAX_KEYS],
    pub isnull: [bool; SIFT_PAR_ROWS_MAX_KEYS],
}

/// C-ABI mirror of `SiftParOps` (`src/core/par/morsel.h`, size 88).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParOps {
    pub feed_slot: *const c_void,
    pub release_slot: *const c_void,
    pub may_feed: *const c_void,
    pub release_emits: bool,
    pub _pad: [u8; 7],
    pub fallback_item: *const c_void,
    pub phase1: Option<
        unsafe extern "C" fn(
            *mut c_void,
            c_int,
            u32,
            u32,
            *mut CSiftArena,
            *mut u32,
            *mut CSiftErr,
        ) -> bool,
    >,
    pub prepare: Option<unsafe extern "C" fn(*mut c_void, c_int, *mut CSiftErr) -> bool>,
    pub seal: Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut CSiftErr) -> bool>,
    pub phase2: Option<
        unsafe extern "C" fn(*mut c_void, c_int, u32, *mut CSiftArena, *mut CSiftErr) -> bool,
    >,
    pub finish: Option<unsafe extern "C" fn(*mut c_void)>,
    pub overflow_drain: Option<unsafe extern "C" fn(*mut c_void, *const c_void, u32)>,
}

// SAFETY: `CSiftParOps` holds only static function pointers and null pointers.
unsafe impl Sync for CSiftParOps {}

#[repr(C)]
#[derive(Copy, Clone)]
union RowKeyVal {
    word: i64,
    str_ref: CSiftStrRef,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct RowKey {
    v: RowKeyVal,
    isnull: bool,
}

#[repr(C)]
struct RowEnt {
    tid: u64,
    candidate: *const RowKey,
    buf: *mut u8,
    cap: usize,
    len: usize,
    keys: [RowKey; 0],
}

#[repr(C)]
struct CSiftParRows {
    sp: CSiftParRowsSpec,
    hooks: CSiftParRowsHooks,
    ar: *mut u8,
    nw: c_int,
    bound: u64,
    merge: CSiftArena,
    tk: *mut CSiftParTopK,
}

#[inline]
unsafe fn cmp_str_ref(a: &CSiftStrRef, b: &CSiftStrRef) -> i32 {
    let n = a.len.min(b.len) as usize;
    if n > 0 {
        // SAFETY: `a.p` and `b.p` cover `n` readable bytes.
        let sa = unsafe { slice::from_raw_parts(a.p, n) };
        // SAFETY: `b.p` covers `n` readable bytes.
        let sb = unsafe { slice::from_raw_parts(b.p, n) };
        match sa.cmp(sb) {
            core::cmp::Ordering::Less => return -1,
            core::cmp::Ordering::Greater => return 1,
            core::cmp::Ordering::Equal => {}
        }
    }
    match a.len.cmp(&b.len) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Greater => 1,
        core::cmp::Ordering::Equal => 0,
    }
}

unsafe extern "C" fn row_better(va: *const c_void, vb: *const c_void, ctx: *const c_void) -> bool {
    // SAFETY: `ctx`, `va`, `vb` are valid pointers from `SiftParTopK`.
    let sp = unsafe { &*ctx.cast::<CSiftParRowsSpec>() };
    // SAFETY: `va` and `vb` are `RowEnt *`.
    let a = unsafe { &*va.cast::<RowEnt>() };
    // SAFETY: `vb` is `RowEnt *`.
    let b = unsafe { &*vb.cast::<RowEnt>() };
    let ak = if !a.candidate.is_null() {
        a.candidate
    } else {
        a.keys.as_ptr()
    };
    let bk = if !b.candidate.is_null() {
        b.candidate
    } else {
        b.keys.as_ptr()
    };
    for j in 0..usize::from(sp.nkeys) {
        // SAFETY: `ak` and `bk` cover `sp.nkeys`.
        let x = unsafe { &*ak.add(j) };
        // SAFETY: `bk` covers `j`.
        let y = unsafe { &*bk.add(j) };
        if x.isnull != y.isnull {
            return x.isnull == sp.nulls_first[j];
        }
        if x.isnull {
            continue;
        }
        let c = if sp.is_str[j] {
            // SAFETY: string key column.
            unsafe { cmp_str_ref(&x.v.str_ref, &y.v.str_ref) }
        } else {
            // SAFETY: integer key column.
            let xv = unsafe { x.v.word };
            // SAFETY: integer key column.
            let yv = unsafe { y.v.word };
            if xv < yv { -1 } else { i32::from(xv > yv) }
        };
        if c != 0 {
            return if sp.desc[j] { c > 0 } else { c < 0 };
        }
    }
    a.tid < b.tid
}

unsafe fn rebase_text(sp: &CSiftParRowsSpec, e: &mut RowEnt, mut buf: *mut u8) {
    e.buf = buf;
    let keys = e.keys.as_mut_ptr();
    for j in 0..usize::from(sp.nkeys) {
        // SAFETY: `keys` covers `sp.nkeys`.
        let k = unsafe { &mut *keys.add(j) };
        if sp.is_str[j] && !k.isnull {
            // SAFETY: string key column.
            let len = unsafe { k.v.str_ref.len };
            k.v.str_ref.p = if len > 0 {
                buf.cast_const()
            } else {
                b"".as_ptr()
            };
            if len > 0 {
                // SAFETY: advances within `buf` allocation.
                buf = unsafe { buf.add(len as usize) };
            }
        }
    }
}

unsafe fn compact_text(tk: &mut CSiftParTopK, dst: *const RowEnt, need: usize) -> *mut u8 {
    // SAFETY: `tk.ctx` is `CSiftParRowsSpec *`.
    let sp = unsafe { &*tk.ctx.cast::<CSiftParRowsSpec>() };
    let mut live = [ptr::null_mut::<RowEnt>(); SIFT_PAR_ROWS_K_MAX];
    let mut n = 0usize;
    let mut bytes = need;
    for i in 0..(tk.n as usize) {
        // SAFETY: `tk.slot` covers `tk.n * tk.elem_size`.
        let e = unsafe { tk.slot.add(i * tk.elem_size).cast::<RowEnt>() };
        // SAFETY: reads `e.len`.
        let elen = unsafe { (*e).len };
        if e.cast_const() != dst && elen > 0 {
            live[n] = e;
            n += 1;
            bytes += elen;
        }
    }
    if bytes > tk.str_arena.cap {
        return ptr::null_mut();
    }
    // Sort by ascending buffer address so `ptr::copy` shifts monotonically downward.
    live[..n].sort_by_key(|&e| {
        // SAFETY: `e` is a valid live `RowEnt *`.
        unsafe { (*e).buf as usize }
    });
    tk.str_arena.used = 0;
    for &e_ptr in &live[..n] {
        // SAFETY: `e_ptr` is valid.
        let e = unsafe { &mut *e_ptr };
        let buf = tk.str_arena.alloc(e.len, 1, false).cast::<u8>();
        // SAFETY: `buf` and `e.buf` are within `tk.str_arena.base`, possibly overlapping.
        unsafe { ptr::copy(e.buf, buf, e.len) };
        // SAFETY: updates string pointers in `e`.
        unsafe { rebase_text(sp, e, buf) };
        e.cap = e.len;
    }
    for i in 0..(tk.n as usize) {
        // SAFETY: `tk.slot` covers `tk.n * tk.elem_size`.
        let e = unsafe { tk.slot.add(i * tk.elem_size).cast::<RowEnt>() };
        // SAFETY: clears zero-length slots' old buffer pointers.
        unsafe {
            if e.cast_const() != dst && (*e).len == 0 {
                (*e).buf = ptr::null_mut();
                (*e).cap = 0;
            }
        }
    }
    tk.str_arena.alloc(need, 1, false).cast::<u8>()
}

unsafe extern "C" fn row_store(
    dst: *mut c_void,
    cand: *const c_void,
    tk_ptr: *mut crate::core_runtime::shm_par::CParTopK,
) -> bool {
    let tk_ptr = tk_ptr.cast::<CSiftParTopK>();
    // SAFETY: `tk_ptr`, `dst`, `cand` are valid.
    let tk = unsafe { &mut *tk_ptr };
    // SAFETY: `tk.ctx` is `CSiftParRowsSpec *`.
    let sp = unsafe { &*tk.ctx.cast::<CSiftParRowsSpec>() };
    // SAFETY: `cand` and `dst` are `RowEnt *`.
    let r = unsafe { &*cand.cast::<RowEnt>() };
    // SAFETY: `dst` is writable `RowEnt *`.
    let e = unsafe { &mut *dst.cast::<RowEnt>() };
    let nkeys = usize::from(sp.nkeys);
    let mut len = 0usize;
    for j in 0..nkeys {
        // SAFETY: `r.candidate` covers `nkeys`.
        let rk = unsafe { &*r.candidate.add(j) };
        if sp.is_str[j] && !rk.isnull {
            // SAFETY: string key column.
            len += unsafe { rk.v.str_ref.len } as usize;
        }
    }
    if len > e.cap {
        let mut buf = tk.str_arena.alloc(len, 1, false).cast::<u8>();
        if buf.is_null() {
            // SAFETY: compacts live text inside `tk.str_arena`.
            buf = unsafe { compact_text(tk, ptr::from_ref(e), len) };
            if buf.is_null() {
                return false;
            }
        }
        e.buf = buf;
        e.cap = len;
    }
    e.tid = r.tid;
    e.candidate = ptr::null();
    // SAFETY: copies `nkeys` `RowKey`s into `e.keys`.
    unsafe { ptr::copy_nonoverlapping(r.candidate, e.keys.as_mut_ptr(), nkeys) };
    e.len = len;
    // SAFETY: rebases string pointers into `e.buf`.
    unsafe { rebase_text(sp, e, e.buf) };
    for j in 0..nkeys {
        // SAFETY: copies string payload bytes.
        unsafe {
            let rk = &*r.candidate.add(j);
            if sp.is_str[j] && !rk.isnull && rk.v.str_ref.len > 0 {
                let ek = &*e.keys.as_ptr().add(j);
                ptr::copy_nonoverlapping(
                    rk.v.str_ref.p,
                    ek.v.str_ref.p.cast_mut(),
                    rk.v.str_ref.len as usize,
                );
            }
        }
    }
    true
}

#[inline]
unsafe fn beaten(sp: &CSiftParRowsSpec, bound: u64, b: &CSiftParRowsBatch, i: usize) -> bool {
    if sp.is_str[0] || bound == 0 {
        return false;
    }
    if !b.isnull[0].is_null()
        // SAFETY: `b.isnull[0]` covers `i`.
        && unsafe { *b.isnull[0].add(i) } != 0
    {
        return !sp.nulls_first[0];
    }
    // SAFETY: `b.key[0]` covers `i`.
    let k0 = unsafe { *b.key[0].add(i) };
    sift_bound_key_i64(k0, sp.desc[0]) < bound
}

unsafe extern "C" fn rows_phase1(
    vr: *mut c_void,
    t: c_int,
    lo: u32,
    hi: u32,
    scratch: *mut CSiftArena,
    done: *mut u32,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: `vr` and `done` are valid.
    let r = unsafe { &mut *vr.cast::<CSiftParRows>() };
    // SAFETY: `done` is writable.
    unsafe { *done = 0 };
    // SAFETY: `r.tk` covers `t`.
    let tk = unsafe { &mut *r.tk.add(t as usize) };
    let mut b = CSiftParRowsBatch {
        n: 0,
        _pad: 0,
        tid: ptr::null(),
        key: [ptr::null(); SIFT_PAR_ROWS_MAX_KEYS],
        isnull: [ptr::null(); SIFT_PAR_ROWS_MAX_KEYS],
        str_vals: [ptr::null(); SIFT_PAR_ROWS_MAX_KEYS],
    };
    let Some(fill) = r.hooks.fill else {
        return false;
    };
    // SAFETY: invokes compute-thread `fill` hook (no PG calls).
    if !unsafe { fill(r.hooks.arg, t, lo, hi, scratch, &mut b, err) } {
        return false;
    }
    // SAFETY: loads shared atomic bound.
    let bound = unsafe { sift_bound_load((&raw const r.bound).cast()) };
    let nkeys = usize::from(r.sp.nkeys);
    for i in 0..(b.n as usize) {
        // SAFETY: checks bound pruning.
        if unsafe { beaten(&r.sp, bound, &b, i) } {
            continue;
        }
        let mut keys = [RowKey {
            v: RowKeyVal { word: 0 },
            isnull: false,
        }; SIFT_PAR_ROWS_MAX_KEYS];
        for (j, slot) in keys.iter_mut().enumerate().take(nkeys) {
            if r.sp.is_str[j] {
                // SAFETY: `b.str_vals[j]` covers `i`.
                let sr = unsafe { *b.str_vals[j].add(i) };
                *slot = RowKey {
                    v: RowKeyVal { str_ref: sr },
                    isnull: sr.len == SIFT_STR_NULL,
                };
            } else {
                // SAFETY: `b.key[j]` covers `i`.
                let w = unsafe { *b.key[j].add(i) };
                let isnull = !b.isnull[j].is_null()
                    // SAFETY: `b.isnull[j]` covers `i`.
                    && unsafe { *b.isnull[j].add(i) } != 0;
                *slot = RowKey {
                    v: RowKeyVal { word: w },
                    isnull,
                };
            }
        }
        // SAFETY: `b.tid` covers `i`.
        let tid = unsafe { *b.tid.add(i) };
        let cand = RowEnt {
            tid,
            candidate: keys.as_ptr(),
            buf: ptr::null_mut(),
            cap: 0,
            len: 0,
            keys: [],
        };
        // SAFETY: offers candidate to `tk`.
        if !unsafe {
            sift_par_topk_offer(
                (tk as *mut CSiftParTopK).cast(),
                ptr::from_ref(&cand).cast(),
            )
        } {
            // SAFETY: fills `SiftErr`.
            unsafe {
                sift_err_fill(
                    err.cast(),
                    SIFT_ERR_WORK_MEM,
                    0,
                    0,
                    c"parallel Top-N: the arena of the K best has no room for the text keys"
                        .as_ptr(),
                );
            }
            return false;
        }
    }
    if tk.n == tk.k && !r.sp.is_str[0] {
        // SAFETY: worst element sits at `tk.slot`.
        let worst = unsafe { &*tk.slot.cast::<RowEnt>() };
        // SAFETY: `worst.keys[0]` is valid.
        let k0 = unsafe { &*worst.keys.as_ptr() };
        if !k0.isnull {
            // SAFETY: raises shared bound with `k0.v.word`.
            unsafe {
                sift_bound_raise(
                    (&raw mut r.bound).cast(),
                    sift_bound_key_i64(k0.v.word, r.sp.desc[0]),
                );
            }
        }
    }
    true
}

unsafe extern "C" fn rows_finish(vr: *mut c_void) {
    // SAFETY: `vr` is valid.
    let r = unsafe { &mut *vr.cast::<CSiftParRows>() };
    // SAFETY: merges worker heaps into `r.merge`.
    let Some((sorted, n)) = (unsafe {
        crate::agg::exec::par::group_p2::merge_worker_topk(r.nw, &mut r.merge, |t| r.tk.add(t))
    }) else {
        return;
    };
    let Some(emit) = r.hooks.emit else {
        return;
    };
    let nkeys = usize::from(r.sp.nkeys);
    for i in 0..(n as usize) {
        // SAFETY: `sorted[i]` is a valid `RowEnt *`.
        let e = unsafe { &*(*sorted.add(i)).cast::<RowEnt>() };
        let mut row = CSiftParRowsRow {
            tid: e.tid,
            key: [0; SIFT_PAR_ROWS_MAX_KEYS],
            str_vals: [CSiftStrRef {
                p: ptr::null(),
                len: 0,
            }; SIFT_PAR_ROWS_MAX_KEYS],
            isnull: [false; SIFT_PAR_ROWS_MAX_KEYS],
        };
        for j in 0..nkeys {
            // SAFETY: `e.keys` covers `nkeys`.
            let k = unsafe { &*e.keys.as_ptr().add(j) };
            row.isnull[j] = k.isnull;
            if r.sp.is_str[j] {
                // SAFETY: string key column.
                row.str_vals[j] = unsafe { k.v.str_ref };
            } else {
                // SAFETY: integer key column.
                row.key[j] = unsafe { k.v.word };
            }
        }
        // SAFETY: emits final row to leader hook.
        unsafe { emit(r.hooks.arg, &row) };
    }
}

/// Exported `SiftParOps` table for parallel Top-N rows (`sift_par_rows_ops`).
#[unsafe(no_mangle)]
pub static sift_par_rows_ops: CSiftParOps = CSiftParOps {
    feed_slot: ptr::null(),
    release_slot: ptr::null(),
    may_feed: ptr::null(),
    release_emits: false,
    _pad: [0; 7],
    fallback_item: ptr::null(),
    phase1: Some(rows_phase1),
    prepare: None,
    seal: None,
    phase2: None,
    finish: Some(rows_finish),
    overflow_drain: None,
};

/// Checks if a granule zone is excluded by the current Top-N bound (`sift_par_rows_excludes`).
///
/// # Safety
/// `r_raw` must be a valid `SiftParRows *`.
pub unsafe extern "C" fn sift_par_rows_excludes(
    r_raw: *const c_void,
    min: i64,
    max: i64,
    has_null: bool,
) -> bool {
    // SAFETY: `r_raw` is valid.
    let r = unsafe { &*r_raw.cast::<CSiftParRows>() };
    // SAFETY: reads atomic bound.
    let bound = unsafe { sift_bound_load((&raw const r.bound).cast()) };
    if r.sp.is_str[0] || bound == 0 || (has_null && r.sp.nulls_first[0]) {
        return false;
    }
    let best = if r.sp.desc[0] { max } else { min };
    sift_bound_key_i64(best, r.sp.desc[0]) < bound
}

/// Creates a `SiftParRows` state in worker 0's boot arena (`sift_par_rows_create`).
///
/// # Safety
/// `ar_raw`, `spec`, `hooks`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_rows_create(
    ar_raw: *mut c_void,
    spec: *const CSiftParRowsSpec,
    hooks: *const CSiftParRowsHooks,
    err: *mut CSiftErr,
) -> *mut c_void {
    let ar = ar_raw.cast::<u8>();
    // SAFETY: `spec` and `ar_raw` are valid.
    let sp = unsafe { &*spec };
    // SAFETY: `ar_raw` points to a valid `SiftParArenas`.
    let arenas = unsafe { &mut *ar_raw.cast::<CSiftParArenas>() };
    let nw = arenas.n as usize;
    let boot = &mut arenas.w[0].state;
    // SAFETY: reads limits.
    let max_keys =
        unsafe { sift_host_limit_get(c"par_rows_keys".as_ptr(), SIFT_PAR_ROWS_MAX_KEYS as i64) };
    // SAFETY: reads `par_rows_k` limit.
    let max_k = unsafe { sift_host_limit_get(c"par_rows_k".as_ptr(), SIFT_PAR_ROWS_K_MAX as i64) };
    if sp.nkeys < 1 || i64::from(sp.nkeys) > max_keys || sp.k < 1 || i64::from(sp.k) > max_k {
        // SAFETY: fills `SiftErr`.
        unsafe {
            sift_err_fill(
                err.cast(),
                SIFT_ERR_INVALID_PARAM,
                0,
                0,
                c"parallel Top-N: the sort columns or K".as_ptr(),
            );
        }
        return ptr::null_mut();
    }

    let ent_bytes = offset_of!(RowEnt, keys) + usize::from(sp.nkeys) * size_of::<RowKey>();
    let merge_bytes = 2 * nw * usize::from(sp.k) * size_of::<*const c_void>();
    let r_ptr = boot
        .alloc(size_of::<CSiftParRows>(), SIFT_ARENA_ALIGN, true)
        .cast::<CSiftParRows>();
    let tk_ptr = if !r_ptr.is_null() {
        boot.alloc(size_of::<CSiftParTopK>() * nw, SIFT_ARENA_ALIGN, true)
            .cast::<CSiftParTopK>()
    } else {
        ptr::null_mut()
    };
    let merge_ptr = if !tk_ptr.is_null() {
        boot.alloc(merge_bytes, SIFT_ARENA_ALIGN, false)
            .cast::<u8>()
    } else {
        ptr::null_mut()
    };
    if merge_ptr.is_null() {
        // SAFETY: fills `SiftErr`.
        unsafe {
            sift_err_fill(
                err.cast(),
                SIFT_ERR_WORK_MEM,
                0,
                0,
                c"parallel Top-N: no room for the state".as_ptr(),
            );
        }
        return ptr::null_mut();
    }

    // SAFETY: `r_ptr` and `hooks` are valid.
    let r = unsafe { &mut *r_ptr };
    r.sp = *sp;
    // SAFETY: `hooks` is valid.
    r.hooks = unsafe { *hooks };
    r.ar = ar;
    r.nw = nw as c_int;
    r.tk = tk_ptr;
    r.merge = CSiftArena {
        base: merge_ptr,
        cap: merge_bytes,
        used: 0,
        high_water: 0,
    };
    // SAFETY: initializes atomic bound to 0.
    unsafe { sift_bound_init((&raw mut r.bound).cast(), 0) };

    let has_text = sp.is_str[..usize::from(sp.nkeys)].iter().any(|&b| b);
    for t in 0..nw {
        // SAFETY: `&ar->w[t].work`.
        let work = unsafe {
            &mut *ar
                .add(ARENAS_OFF_W + t * ARENAS_ELEM_SIZE + ARENAS_OFF_WORK)
                .cast::<CSiftArena>()
        };
        let str_bytes = if has_text {
            (STR_BYTES_MAX * usize::from(sp.k)).min(work.cap / 2)
        } else {
            0
        };
        // SAFETY: initializes worker Top-K heap.
        let ok = unsafe {
            sift_par_topk_init(
                tk_ptr.add(t).cast(),
                (work as *mut CSiftArena).cast(),
                u32::from(sp.k),
                ent_bytes,
                str_bytes,
                Some(row_better),
                Some(row_store),
                ptr::from_ref(&r.sp).cast(),
            )
        };
        if !ok {
            // SAFETY: fills `SiftErr`.
            unsafe {
                sift_err_fill(
                    err.cast(),
                    SIFT_ERR_WORK_MEM,
                    0,
                    0,
                    c"parallel Top-N: an arena is too small for its K best".as_ptr(),
                );
            }
            return ptr::null_mut();
        }
    }
    r_ptr.cast()
}

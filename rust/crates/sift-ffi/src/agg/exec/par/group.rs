//! Live C-ABI exports for `src/agg/par/group.h`, replacing `src/agg/par/group.c` (786 LOC).
//!
//! 100% pure Rust compute-thread parallel grouped aggregation: zero PG allocations,
//! zero `ereport`, zero C shell needed.

use crate::agg::exec::par::distinct::SIFT_ERR_WORK_MEM;
use crate::agg::exec::par::distinct::SIFT_PAR_GROUP_KEY_WORDS;
use crate::core_runtime::shm_par::{
    sift_err_fill, sift_par_topk_offer, sift_radix_mark, sift_radix_publish,
    sift_radix_reserve_flush, sift_radix_rewind,
};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::agg::SIFT_STR_NULL;

use sift_ht::hash::hash1;

use crate::agg::exec::group::cmp::{
    CSiftArena, CSiftCompact, cmp_init, cmp_intern_reserve, cmp_reserve, sstr_put,
};
use crate::agg::exec::par::group_key::{
    CSiftParGroupKey, CSiftParGroupRow, CSiftParGroupSpec, CSiftStrRef, pgk_add, pgk_batch_bytes,
    pgk_cmp, pgk_put, pgk_slot_row, pgk_word_rec_size,
};
use crate::agg::exec::par::tseries::CSiftErr;

use crate::agg::exec::par::group_dict::{
    DictWorker, fold_dict_batch, seal_dict_fast, take_dict_batch_hint,
};
use crate::agg::exec::par::rows::CSiftParTopK;

use crate::agg::exec::consts::SIFT_RADIX_BITS;
pub(crate) const SIFT_RADIX_PARTS: usize = 1 << SIFT_RADIX_BITS;
use crate::agg::exec::consts::SIFT_RADIX_LINE;
const SIFT_RADIX_BLOCK_FIRST: u64 = 4096;
pub(crate) use crate::abi::consts::PG_CACHE_LINE_SIZE;
pub(crate) use crate::abi::consts::SIFT_ARENA_ALIGN;
use crate::agg::exec::abi::par::SIFT_PAR_GROUP_BY_KEY;
use crate::agg::exec::consts::SIFT_PAR_GROUP_LOW;
pub(crate) use crate::agg::exec::consts::SIFT_PAR_GROUP_MAX_KEYS;
pub(crate) const TAB_FIRST: u64 = 256;
const TAB_PART_MAX: u64 = 16_384;
const WORDS_CHUNK: usize = 32;
pub(crate) const FOLD_CHUNK: usize = 16;

pub(crate) const SIFT_ERR_UNSUPPORTED: u32 = 2;
pub(crate) const SIFT_ERR_INVALID_PARAM: u32 = 4;

pub(crate) const ARENAS_OFF_W: usize = 128;
pub(crate) const ARENAS_ELEM_SIZE: usize = 128;
pub(crate) const ARENAS_OFF_STATE: usize = 32;
pub(crate) const ARENAS_OFF_WORK: usize = 64;

/// C-ABI mirror of `SiftRadixStream` (`src/core/par/radix.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRadixStream {
    pub head: *mut c_void,
    pub tail: *mut c_void,
    pub nrec: u64,
}

/// C-ABI mirror of `SiftRadixOut` (`src/core/par/radix.h`, size 5760, align 64).
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRadixOut {
    pub arena: *mut CSiftArena,
    pub block_max: u32,
    pub st: [CSiftRadixStream; SIFT_RADIX_PARTS],
    pub fill: [u8; SIFT_RADIX_PARTS],
    pub _pad: [u8; 48],
    pub line: [[u8; SIFT_RADIX_LINE]; SIFT_RADIX_PARTS],
}

/// C-ABI mirror of `SiftRadixMark` (`src/core/par/radix.h`, size 5448).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRadixMark {
    pub raw: [u8; 5448],
}

type GroupFillFn = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    u32,
    u32,
    *mut CSiftArena,
    *mut CSiftParGroupBatch,
    *mut CSiftErr,
) -> bool;
type GroupEmitFn = unsafe extern "C" fn(*mut c_void, c_int, *const CSiftParGroupRow);
type GroupOverflowFn = unsafe extern "C" fn(*mut c_void, *const c_void, u32);

/// C-ABI mirror of `SiftParGroupBatch` (`src/agg/par/group.h`, size 1040).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParGroupBatch {
    pub n: u32,
    pub _pad: u32,
    pub key: [*const u64; SIFT_PAR_GROUP_KEY_WORDS],
    pub str_vals: [*const CSiftStrRef; SIFT_PAR_GROUP_MAX_KEYS],
    pub arg: [*const u64; 64],
}

/// C-ABI mirror of `SiftParGroupHooks` (`src/agg/par/group.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParGroupHooks {
    pub fill: Option<GroupFillFn>,
    pub emit: Option<GroupEmitFn>,
    pub overflow: Option<GroupOverflowFn>,
    pub arg: *mut c_void,
}

#[repr(C)]
pub(crate) struct SiftTopEnt {
    pub(crate) candidate: *const CSiftParGroupRow,
    pub(crate) count: u64,
    pub(crate) words: [u64; 0],
}

#[repr(C, align(64))]
pub(crate) struct GroupWorker {
    pub(crate) local: CSiftCompact,
    pub(crate) radix: bool,
    pub(crate) raw: CSiftRadixOut,
    pub(crate) pa: CSiftRadixOut,
    pub(crate) fin: CSiftRadixOut,
    pub(crate) tk: CSiftParTopK,
    pub(crate) dict: DictWorker,
}

#[repr(C, align(64))]
pub(crate) struct DoneFlag {
    pub(crate) v: AtomicBool,
    pub(crate) _pad: [u8; 63],
}

#[repr(C)]
pub(crate) struct CSiftParGroup {
    pub(crate) sp: CSiftParGroupSpec,
    pub(crate) hooks: CSiftParGroupHooks,
    pub(crate) ar: *mut u8,
    pub(crate) nw: c_int,
    pub(crate) proto: CSiftCompact,
    pub(crate) radix: AtomicBool,
    pub(crate) dict_fast: AtomicBool,
    pub(crate) done: [DoneFlag; SIFT_RADIX_PARTS],
    pub(crate) merge: CSiftArena,
    pub(crate) w: *mut GroupWorker,
}

#[inline]
pub(crate) const fn radix_part(h: u64) -> u32 {
    (h >> (64 - SIFT_RADIX_BITS)) as u32
}

#[inline]
pub(crate) unsafe fn radix_fits(o: &CSiftRadixOut, bytes: u64) -> bool {
    // SAFETY: `o.arena` is valid.
    let a = unsafe { &*o.arena };
    let free = (a.cap - a.used) as u64;
    if bytes > free / 2 {
        return false;
    }
    let blocks = 2 * bytes / SIFT_RADIX_BLOCK_FIRST + (SIFT_RADIX_PARTS as u64);
    free >= 2 * bytes
        + blocks * (16 + SIFT_ARENA_ALIGN as u64)
        + (SIFT_RADIX_PARTS as u64) * u64::from(o.block_max)
}

#[inline]
pub(crate) unsafe fn radix_reserve(o: &mut CSiftRadixOut, p: u32, len: u32) -> *mut c_void {
    let pu = p as usize;
    let fill = usize::from(o.fill[pu]);
    if (len as usize) > SIFT_RADIX_LINE - fill {
        // SAFETY: flushes line into block stream.
        return unsafe { sift_radix_reserve_flush(ptr::from_mut(o).cast(), p, len) };
    }
    o.fill[pu] = (fill + len as usize) as u8;
    o.st[pu].nrec += 1;
    // SAFETY: `fill < SIFT_RADIX_LINE`.
    unsafe { o.line[pu].as_mut_ptr().add(fill).cast() }
}

#[inline]
pub(crate) const fn is_str_key(sp: &CSiftParGroupSpec, j: usize) -> bool {
    ((sp.strs >> j) & 1) != 0
}

#[inline]
pub(crate) const fn minmax_mask(sp: &CSiftParGroupSpec) -> u64 {
    sp.min_i64 | sp.max_i64 | sp.min_f64 | sp.max_f64
}

#[inline]
unsafe fn cmp_count(c: &CSiftCompact, s: *const u64) -> u64 {
    // SAFETY: `s` covers `c.cw`.
    (unsafe { *s.add(c.cw as usize) }) >> (c.cshift as u32)
}

#[inline]
pub(crate) fn words_hash(k: &[u64], nk: usize, cnt_hi: bool) -> u64 {
    if nk == 1 {
        return hash1(k[0]);
    }
    if nk == 2 {
        let k1 = if cnt_hi { u64::from(k[1] as u32) } else { k[1] };
        return hash1(k[0] ^ hash1(k1));
    }
    let mut h = hash1(k[nk - 1]);
    for i in (0..(nk - 1)).rev() {
        h = hash1(k[i] ^ h);
    }
    h
}

#[inline]
pub(crate) fn fail_mem(err: *mut CSiftErr, msg: &'static core::ffi::CStr) -> bool {
    // SAFETY: fills `SiftErr`.
    unsafe { sift_err_fill(err.cast(), SIFT_ERR_WORK_MEM, 0, 0, msg.as_ptr()) };
    false
}

pub(crate) struct Walk {
    pub(crate) g: *mut CSiftParGroup,
    pub(crate) t: usize,
    pub(crate) from: *mut CSiftCompact,
    pub(crate) to: *mut CSiftCompact,
}

pub(crate) unsafe fn table_each(
    wk: &Walk,
    mut f: impl FnMut(&Walk, &CSiftParGroupRow) -> bool,
) -> bool {
    // SAFETY: `wk.from` and `wk.g` are valid.
    let c = unsafe { &*wk.from };
    // SAFETY: `wk.g` is valid.
    let sp = unsafe { &(*wk.g).sp };
    // SAFETY: zeroed `CSiftParGroupRow` is valid.
    let mut r: CSiftParGroupRow = unsafe { core::mem::zeroed() };
    for i in 0..(c.cap as usize) {
        // SAFETY: `i < c.cap`.
        let s = unsafe { c.tab.add(i * (c.sw as usize)) };
        // SAFETY: checks slot count.
        if unsafe { cmp_count(c, s) } == 0 {
            continue;
        }
        // SAFETY: extracts row from compact slot.
        unsafe { pgk_slot_row(c, sp, s, &mut r) };
        if !f(wk, &r) {
            return false;
        }
    }
    if c.strm
        // SAFETY: checks null group count.
        && unsafe { cmp_count(c, c.null_group.as_ptr()) } != 0
    {
        // SAFETY: extracts null group row.
        unsafe { pgk_slot_row(c, sp, c.null_group.as_ptr(), &mut r) };
        return f(wk, &r);
    }
    true
}

unsafe fn radix_whole(
    out: *mut CSiftRadixOut,
    wk: &Walk,
    f: impl FnMut(&Walk, &CSiftParGroupRow) -> bool,
) -> bool {
    let mut m = CSiftRadixMark { raw: [0; 5448] };
    // SAFETY: marks `out`.
    unsafe { sift_radix_mark(out.cast(), (&raw mut m).cast()) };
    // SAFETY: walks table.
    if unsafe { table_each(wk, f) } {
        return true;
    }
    // SAFETY: rewinds `out` on failure.
    unsafe { sift_radix_rewind(out.cast(), (&raw const m).cast()) };
    false
}

unsafe fn spill_local(g: &mut CSiftParGroup, t: usize, err: *mut CSiftErr) -> bool {
    // SAFETY: `g.w` covers `t`.
    let w = unsafe { &mut *g.w.add(t) };
    let wk = Walk {
        g: ptr::from_mut(g),
        t,
        from: &mut w.local,
        to: ptr::null_mut(),
    };
    let pa_ptr = ptr::from_mut(&mut w.pa);
    // SAFETY: spills all groups in `w.local` to `w.pa`.
    let ok = unsafe {
        radix_whole(pa_ptr, &wk, |wk_i, r| {
            let gi = &mut *wk_i.g;
            let wi = &mut *gi.w.add(wk_i.t);
            pgk_put(wk_i.from, &gi.sp, ptr::from_mut(&mut wi.pa).cast(), true, r)
        })
    };
    if !ok {
        return fail_mem(
            err,
            c"parallel aggregation: the arena of a thread has no room for a batch",
        );
    }
    // SAFETY: clears `w.local.tab` and `null_group`.
    unsafe {
        ptr::write_bytes(
            w.local.tab,
            0,
            (w.local.cap as usize) * (w.local.sw as usize),
        );
    }
    w.local.null_group.fill(0);
    w.local.count = 0;
    w.radix = true;
    g.radix.store(true, Ordering::Relaxed);
    true
}

unsafe fn batch_room(
    g: &mut CSiftParGroup,
    t: usize,
    b: &CSiftParGroupBatch,
    err: *mut CSiftErr,
) -> bool {
    let mut strbytes = 0usize;
    // SAFETY: computes batch byte estimate.
    let bytes = unsafe { pgk_batch_bytes(&g.sp, ptr::from_ref(b).cast(), &mut strbytes) };
    // SAFETY: `g.w` covers `t`.
    let w = unsafe { &mut *g.w.add(t) };
    if !w.radix && w.local.count > SIFT_PAR_GROUP_LOW as u64 {
        // SAFETY: spills local table into radix partitions.
        if !unsafe { spill_local(g, t, err) } {
            return false;
        }
    }
    // SAFETY: re-borrow `g.w[t]`.
    let w = unsafe { &mut *g.w.add(t) };
    if w.radix {
        // SAFETY: checks radix arena capacity.
        return unsafe { radix_fits(&w.raw, bytes) }
            || fail_mem(
                err,
                c"parallel aggregation: the arena of a thread has no room for a batch",
            );
    }
    // SAFETY: reserves space in compact table.
    if !unsafe { cmp_reserve(&mut w.local, u64::from(b.n), u64::MAX) } {
        return fail_mem(
            err,
            c"parallel aggregation: the arena of a thread has no room for a batch",
        );
    }
    if w.local.strm {
        // SAFETY: checks string buffer room.
        return unsafe { sstr_put(&mut w.local, ptr::null(), strbytes as u32) }
            || fail_mem(
                err,
                c"parallel aggregation: the arena of a thread has no room for a batch",
            );
    }
    if g.sp.strs == 0 {
        return true;
    }
    // SAFETY: checks interner room.
    (unsafe { cmp_intern_reserve(&mut w.local, b.n * g.sp.strs.count_ones(), strbytes) })
        || fail_mem(
            err,
            c"parallel aggregation: the arena of a thread has no room for a batch",
        )
}

unsafe fn scatter_words(g: &CSiftParGroup, w: &mut GroupWorker, b: &CSiftParGroupBatch) -> bool {
    let nk = g.sp.nk as usize;
    let nsum = g.sp.nsum as usize;
    // SAFETY: computes word record size.
    let words = (unsafe { pgk_word_rec_size(&g.sp, false) } / 8) as usize;
    let cnt_hi = w.local.cnt_hi;
    let n_rows = b.n as usize;
    let mut base = 0usize;
    while base < n_rows {
        let m = WORDS_CHUNK.min(n_rows - base);
        let mut h = [0u64; WORDS_CHUNK];
        for (i, hi) in h.iter_mut().enumerate().take(m) {
            let mut k = [0u64; SIFT_PAR_GROUP_KEY_WORDS];
            for (j, kj) in k.iter_mut().enumerate().take(nk) {
                // SAFETY: `b.key[j]` covers `n_rows`.
                *kj = unsafe { *b.key[j].add(base + i) };
            }
            *hi = words_hash(&k, nk, cnt_hi);
        }
        for (i, &hi) in h.iter().enumerate().take(m) {
            // SAFETY: reserves `8 * words` bytes in `w.raw`.
            let rec = unsafe { radix_reserve(&mut w.raw, radix_part(hi), (8 * words) as u32) }
                .cast::<u64>();
            if rec.is_null() {
                return false;
            }
            let mut n = 0usize;
            for j in 0..nk {
                // SAFETY: copies key word.
                unsafe { *rec.add(n) = *b.key[j].add(base + i) };
                n += 1;
            }
            for q in 0..nsum {
                // SAFETY: copies argument word.
                unsafe { *rec.add(n) = *b.arg[q].add(base + i) };
                n += 1;
            }
            while n < words {
                // SAFETY: zeroes padding word.
                unsafe { *rec.add(n) = 0 };
                n += 1;
            }
        }
        base += WORDS_CHUNK;
    }
    true
}

unsafe fn fold_batch(g: &mut CSiftParGroup, t: usize, b: &CSiftParGroupBatch) -> bool {
    // SAFETY: `g.w` covers `t`.
    let w = unsafe { &mut *g.w.add(t) };
    let sp = &g.sp;
    if w.radix && sp.strs == 0 {
        // SAFETY: fast integer word scatter.
        return unsafe { scatter_words(g, w, b) };
    }
    // SAFETY: zeroed `CSiftParGroupRow` is valid.
    let mut r: CSiftParGroupRow = unsafe { core::mem::zeroed() };
    r.count = 1;
    let nk = sp.nk as usize;
    let nsum = sp.nsum as usize;
    for i in 0..(b.n as usize) {
        for j in 0..nk {
            if is_str_key(sp, j) {
                // SAFETY: `b.str_vals[j]` covers `i`.
                r.str_vals[j] = unsafe { *b.str_vals[j].add(i) };
            } else {
                // SAFETY: `b.key[j]` covers `i`.
                r.key[j] = unsafe { *b.key[j].add(i) };
            }
        }
        for m in 0..nsum {
            // SAFETY: `b.arg[m]` covers `i`.
            r.sum[m] = unsafe { *b.arg[m].add(i) };
        }
        let ok = if w.radix {
            // SAFETY: writes row into `w.raw`.
            unsafe { pgk_put(&w.local, sp, ptr::from_mut(&mut w.raw).cast(), false, &r) }
        } else {
            // SAFETY: folds row into `w.local`.
            unsafe { pgk_add(&mut w.local, sp, &r, ptr::null()) }
        };
        if !ok {
            return false;
        }
    }
    true
}

pub(crate) unsafe extern "C" fn group_phase1(
    vg: *mut c_void,
    t: c_int,
    lo: u32,
    hi: u32,
    scratch: *mut CSiftArena,
    done: *mut u32,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: `vg` and `done` are valid.
    let g = unsafe { &mut *vg.cast::<CSiftParGroup>() };
    // SAFETY: `done` is writable.
    unsafe { *done = 0 };
    // SAFETY: zeroed batch struct.
    let mut b: CSiftParGroupBatch = unsafe { core::mem::zeroed() };
    let Some(fill) = g.hooks.fill else {
        return false;
    };
    // SAFETY: invokes compute-thread `fill` hook.
    if !unsafe { fill(g.hooks.arg, t, lo, hi, scratch, &mut b, err) } {
        let _ = take_dict_batch_hint();
        return false;
    }
    let dict_hint = take_dict_batch_hint();
    if b.n == 0 {
        return true;
    }
    let ok = if let Some(ref dh) = dict_hint {
        // SAFETY: folds partition-dictionary batch directly into worker `t`'s `dict` array.
        unsafe { fold_dict_batch(g, t as usize, dh, err) }
    } else {
        // SAFETY: checks room and folds batch.
        (unsafe { batch_room(g, t as usize, &b, err) })
            && (unsafe { fold_batch(g, t as usize, &b) } || {
                // SAFETY: fills bug error.
                unsafe {
                    sift_err_fill(
                        err.cast(),
                        SIFT_ERR_INVALID_PARAM,
                        0,
                        0,
                        c"parallel aggregation: a batch that fits did not fit".as_ptr(),
                    );
                }
                false
            })
    };
    sift_radix_publish();
    ok
}

#[inline]
pub(crate) unsafe fn top_ent_key(sp: &CSiftParGroupSpec, e: &SiftTopEnt) -> CSiftParGroupKey {
    if !e.candidate.is_null() {
        // SAFETY: `e.candidate` is valid.
        let r = unsafe { &*e.candidate };
        CSiftParGroupKey {
            word: r.key.as_ptr(),
            str_vals: r.str_vals.as_ptr(),
        }
    } else {
        let w_ptr = e.words.as_ptr();
        // SAFETY: `str_vals` follows `nk + nsum` words.
        let s_ptr = unsafe {
            w_ptr
                .add(usize::from(sp.nk) + usize::from(sp.nsum))
                .cast::<CSiftStrRef>()
        };
        CSiftParGroupKey {
            word: w_ptr,
            str_vals: s_ptr,
        }
    }
}

#[inline]
unsafe fn metric_of(sp: &CSiftParGroupSpec, e: &SiftTopEnt) -> i64 {
    if sp.order == SIFT_PAR_GROUP_BY_KEY {
        return 0;
    }
    if sp.order == 0 {
        return e.count as i64;
    }
    let sum = if !e.candidate.is_null() {
        // SAFETY: `e.candidate` is valid.
        unsafe { (*e.candidate).sum.as_ptr() }
    } else {
        // SAFETY: `sum` follows `nk` words.
        unsafe { e.words.as_ptr().add(sp.nk as usize) }
    };
    // SAFETY: `sp.order - 1 < sp.nsum`.
    unsafe { *sum.add(usize::from(sp.order - 1)) as i64 }
}

pub(crate) unsafe extern "C" fn ent_better(
    a: *const c_void,
    b: *const c_void,
    ctx: *const c_void,
) -> bool {
    // SAFETY: `ctx`, `a`, `b` are valid.
    let sp = unsafe { &*ctx.cast::<CSiftParGroupSpec>() };
    // SAFETY: `a` and `b` are `SiftTopEnt *`.
    let x = unsafe { &*a.cast::<SiftTopEnt>() };
    // SAFETY: `b` is `SiftTopEnt *`.
    let y = unsafe { &*b.cast::<SiftTopEnt>() };
    // SAFETY: reads metrics.
    let mx = unsafe { metric_of(sp, x) };
    // SAFETY: reads metric for `y`.
    let my = unsafe { metric_of(sp, y) };
    if mx != my {
        return if sp.desc { mx > my } else { mx < my };
    }
    // SAFETY: tie-breaks by total key order.
    unsafe { pgk_cmp(sp, top_ent_key(sp, x), top_ent_key(sp, y)) < 0 }
}

#[inline]
pub(crate) fn top_ent_bytes(sp: &CSiftParGroupSpec) -> usize {
    let base = offset_of!(SiftTopEnt, words) + (usize::from(sp.nk) + usize::from(sp.nsum)) * 8;
    if sp.strs != 0 {
        let raw = base + (sp.nk as usize) * (size_of::<CSiftStrRef>() + size_of::<u32>());
        (raw + 7) & !7
    } else {
        base
    }
}

pub(crate) unsafe extern "C" fn ent_store(
    dst: *mut c_void,
    cand: *const c_void,
    tk_ptr: *mut crate::core_runtime::shm_par::CParTopK,
) -> bool {
    let tk_ptr = tk_ptr.cast::<CSiftParTopK>();
    // SAFETY: `tk_ptr`, `dst`, `cand` are valid.
    let tk = unsafe { &mut *tk_ptr };
    // SAFETY: `tk.ctx` is `CSiftParGroupSpec *`.
    let sp = unsafe { &*tk.ctx.cast::<CSiftParGroupSpec>() };
    // SAFETY: `cand` holds a valid candidate pointer.
    let r = unsafe { &*(*cand.cast::<SiftTopEnt>()).candidate };
    // SAFETY: `dst` is writable `SiftTopEnt *`.
    let e = unsafe { &mut *dst.cast::<SiftTopEnt>() };
    let nk = sp.nk as usize;
    let nsum = sp.nsum as usize;
    let words = e.words.as_mut_ptr();
    // SAFETY: `sum` follows `nk` words.
    let sum = unsafe { words.add(nk) };
    if sp.strs != 0 {
        // SAFETY: `str_vals` and `cap` follow `sum`.
        let str_arr = unsafe { sum.add(nsum).cast::<CSiftStrRef>() };
        // SAFETY: `cap` follows `str_vals`.
        let cap_arr = unsafe { str_arr.add(nk).cast::<u32>() };
        for j in 0..nk {
            if !is_str_key(sp, j) {
                continue;
            }
            // SAFETY: accesses `str_arr[j]` and `cap_arr[j]`.
            let sj = unsafe { &mut *str_arr.add(j) };
            // SAFETY: reads `cap_arr[j]`.
            let cj = unsafe { &mut *cap_arr.add(j) };
            sj.len = r.str_vals[j].len;
            if sj.len == SIFT_STR_NULL {
                continue;
            }
            if sj.p.is_null() || sj.len > *cj {
                let bytes = u64::from(sj.len).max(64).next_power_of_two();
                if bytes > u64::from(u32::MAX) {
                    return false;
                }
                let p = tk.str_arena.alloc(bytes as usize, 8, false).cast::<u8>();
                if p.is_null() {
                    return false;
                }
                sj.p = p;
                *cj = bytes as u32;
            }
            if sj.len > 0 {
                // SAFETY: copies string payload bytes.
                unsafe {
                    ptr::copy_nonoverlapping(r.str_vals[j].p, sj.p.cast_mut(), sj.len as usize);
                }
            }
        }
    }
    // SAFETY: copies key and sum words into `e`.
    unsafe {
        ptr::copy_nonoverlapping(r.key.as_ptr(), words, nk);
        ptr::copy_nonoverlapping(r.sum.as_ptr(), sum, nsum);
    }
    e.candidate = ptr::null();
    e.count = r.count;
    true
}

pub(crate) unsafe fn deliver_table(wk: &Walk) -> bool {
    // SAFETY: `wk.g` is valid.
    let g = unsafe { &mut *wk.g };
    if g.sp.topk != 0 {
        // SAFETY: offers each group row to worker Top-K heap.
        return unsafe {
            table_each(wk, |wki, r| {
                let gi = &mut *wki.g;
                let wi = &mut *gi.w.add(wki.t);
                let cand = SiftTopEnt {
                    candidate: r,
                    count: r.count,
                    words: [],
                };
                sift_par_topk_offer((&raw mut wi.tk).cast(), ptr::from_ref(&cand).cast())
            })
        };
    }
    // SAFETY: `g.w[wk.t].fin` is valid.
    let fin_ptr = unsafe { ptr::from_mut(&mut (*g.w.add(wk.t)).fin) };
    // SAFETY: writes every group row atomically into `fin`.
    unsafe {
        radix_whole(fin_ptr, wk, |wki, r| {
            let gi = &mut *wki.g;
            let wi = &mut *gi.w.add(wki.t);
            pgk_put(wki.from, &gi.sp, ptr::from_mut(&mut wi.fin).cast(), true, r)
        })
    }
}

pub(crate) unsafe fn tab_open(
    g: &CSiftParGroup,
    tab: &mut CSiftCompact,
    work: *mut CSiftArena,
    groups: u64,
) -> bool {
    *tab = g.proto;
    tab.arena = work;
    let cap = (groups.min(TAB_PART_MAX) * 2)
        .max(TAB_FIRST)
        .next_power_of_two();
    // SAFETY: initializes compact table in `work` arena.
    unsafe { cmp_init(tab, cap) }
}

pub(crate) unsafe extern "C" fn group_prepare(
    vg: *mut c_void,
    t: c_int,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: `vg` is valid.
    let g = unsafe { &mut *vg.cast::<CSiftParGroup>() };
    let tu = t as usize;
    // SAFETY: reads `g.w[tu].radix`.
    let already_radix = unsafe { (*g.w.add(tu)).radix };
    let ok = if !g.radix.load(Ordering::Relaxed) || already_radix {
        true
    } else {
        // SAFETY: spills worker `tu`'s local table into radix partitions.
        unsafe { spill_local(g, tu, err) }
    };
    sift_radix_publish();
    ok
}

pub(crate) unsafe extern "C" fn group_seal(
    vg: *mut c_void,
    nparts: *mut u32,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: `vg` and `nparts` are valid.
    let g = unsafe { &mut *vg.cast::<CSiftParGroup>() };
    // SAFETY: `nparts` is writable.
    unsafe { *nparts = 0 };
    // SAFETY: checks if all workers accumulated into a single shared partition dictionary.
    match unsafe { seal_dict_fast(g, err) } {
        Ok(true) => return true,
        Ok(false) => {}
        Err(()) => return false,
    }
    if g.radix.load(Ordering::Relaxed) {
        // SAFETY: writes `SIFT_RADIX_PARTS` and publishes.
        unsafe {
            *nparts = SIFT_RADIX_PARTS as u32;
            sift_radix_publish();
        }
        return true;
    }
    // SAFETY: `&g.ar->w[0].work`.
    let work = unsafe {
        g.ar.add(ARENAS_OFF_W + ARENAS_OFF_WORK)
            .cast::<CSiftArena>()
    };
    // SAFETY: marks `work->used`.
    let mark = unsafe { (*work).used };
    let mut groups = 0u64;
    for t in 0..(g.nw as usize) {
        // SAFETY: reads `g.w[t].local.count`.
        groups = groups.max(unsafe { (*g.w.add(t)).local.count });
    }
    // SAFETY: zeroed compact table.
    let mut m: CSiftCompact = unsafe { core::mem::zeroed() };
    // SAFETY: opens merge table in `work`.
    let mut ok = unsafe { tab_open(g, &mut m, work, groups) };
    for t in 0..(g.nw as usize) {
        if !ok {
            break;
        }
        let wk = Walk {
            g: ptr::from_mut(g),
            t: 0,
            // SAFETY: `&g.w[t].local`.
            from: unsafe { &mut (*g.w.add(t)).local },
            to: &mut m,
        };
        // SAFETY: merges worker table into `m`.
        ok = unsafe { table_each(&wk, |wki, r| pgk_add(wki.to, &(*wki.g).sp, r, ptr::null())) };
    }
    if ok {
        let wk = Walk {
            g: ptr::from_mut(g),
            t: 0,
            from: &mut m,
            to: ptr::null_mut(),
        };
        // SAFETY: delivers merged groups.
        ok = unsafe { deliver_table(&wk) };
    }
    // SAFETY: rewinds `work` arena.
    unsafe { (*work).used = mark };
    ok || fail_mem(err, c"parallel aggregation: the arena of the merge is full")
}

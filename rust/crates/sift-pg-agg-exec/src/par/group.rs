//! Live C-ABI exports for `src/agg/par/ffi.h`, replacing `src/agg/par/group.c` (786 LOC).
//!
//! 100% pure Rust compute-thread parallel grouped aggregation: zero PG allocations,
//! zero `ereport`, zero C shell needed.

use crate::abi::agg::CSiftParArenas;
use crate::par::distinct::SIFT_ERR_WORK_MEM;
use crate::par::distinct::SIFT_PAR_GROUP_KEY_WORDS;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::agg::SIFT_STR_NULL;
use sift_pg_core::sys::runtime::shm_par::{
    sift_err_fill, sift_par_topk_offer, sift_radix_mark, sift_radix_publish,
    sift_radix_reserve_flush, sift_radix_rewind,
};

use sift_ht::hash::hash1;

use crate::group::cmp::{
    CSiftArena, CSiftCompact, cmp_init, cmp_intern_reserve, cmp_reserve, sstr_put,
};
use crate::par::group_key::{
    CSiftParGroupKey, CSiftParGroupRow, CSiftParGroupSpec, CSiftStrRef, pgk_add, pgk_batch_bytes,
    pgk_cmp, pgk_put, pgk_slot_row, pgk_word_rec_size,
};
use crate::par::tseries::CSiftErr;

use crate::par::group_dict::{DictWorker, fold_dict_batch, seal_dict_fast, take_dict_batch_hint};
use crate::par::rows::CSiftParTopK;

use crate::consts::SIFT_RADIX_BITS;
pub const SIFT_RADIX_PARTS: usize = 1 << SIFT_RADIX_BITS;
use crate::consts::SIFT_RADIX_LINE;
const SIFT_RADIX_BLOCK_FIRST: u64 = 4096;
use crate::abi::par::SIFT_PAR_GROUP_BY_KEY;
use crate::consts::SIFT_PAR_GROUP_LOW;
pub use crate::consts::SIFT_PAR_GROUP_MAX_KEYS;
pub use sift_pg_base::abi::consts::PG_CACHE_LINE_SIZE;
pub use sift_pg_base::abi::consts::SIFT_ARENA_ALIGN;
pub const TAB_FIRST: u64 = 256;
const TAB_PART_MAX: u64 = 16_384;
const WORDS_CHUNK: usize = 32;
pub const FOLD_CHUNK: usize = 16;

pub use sift_pg_core::sys::runtime::arena::SIFT_ERR_INVALID_PARAM;
pub use sift_pg_core::sys::runtime::arena::SIFT_ERR_UNSUPPORTED;

/// C-ABI mirror of `SiftRadixStream` (`src/core/sift.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRadixStream {
    pub head: *mut c_void,
    pub tail: *mut c_void,
    pub nrec: u64,
}

/// C-ABI mirror of `SiftRadixOut` (`src/core/sift.h`, size 5760, align 64).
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

/// C-ABI mirror of `SiftRadixMark` (`src/core/sift.h`, size 5448).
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

/// C-ABI mirror of `SiftParGroupBatch` (`src/agg/par/ffi.h`, size 1040).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParGroupBatch {
    pub n: u32,
    pub _pad: u32,
    pub key: [*const u64; SIFT_PAR_GROUP_KEY_WORDS],
    pub str_vals: [*const CSiftStrRef; SIFT_PAR_GROUP_MAX_KEYS],
    pub arg: [*const u64; 64],
}

/// C-ABI mirror of `SiftParGroupHooks` (`src/agg/par/ffi.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParGroupHooks {
    pub fill: Option<GroupFillFn>,
    pub emit: Option<GroupEmitFn>,
    pub overflow: Option<GroupOverflowFn>,
    pub arg: *mut c_void,
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftTopEnt {
    pub candidate: *const CSiftParGroupRow,
    pub count: u64,
    pub words: [u64; 0],
}

#[repr(C, align(64))]
#[derive(Debug)]
pub struct GroupWorker {
    pub local: CSiftCompact,
    pub radix: bool,
    pub raw: CSiftRadixOut,
    pub pa: CSiftRadixOut,
    pub fin: CSiftRadixOut,
    pub tk: CSiftParTopK,
    pub dict: DictWorker,
}

#[repr(C, align(64))]
#[derive(Debug)]
pub struct DoneFlag {
    pub v: AtomicBool,
    pub _pad: [u8; 63],
}

#[repr(C)]
#[derive(Debug)]
pub struct CSiftParGroup {
    pub sp: CSiftParGroupSpec,
    pub hooks: CSiftParGroupHooks,
    pub ar: *mut CSiftParArenas,
    pub nw: c_int,
    pub proto: CSiftCompact,
    pub radix: AtomicBool,
    pub dict_fast: AtomicBool,
    pub done: [DoneFlag; SIFT_RADIX_PARTS],
    pub merge: CSiftArena,
    pub w: *mut GroupWorker,
}

#[inline]
pub const fn radix_part(h: u64) -> u32 {
    (h >> (64 - SIFT_RADIX_BITS)) as u32
}

#[inline]
pub unsafe fn radix_fits(o: &CSiftRadixOut, bytes: u64) -> bool {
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
pub unsafe fn radix_reserve(o: &mut CSiftRadixOut, p: u32, len: u32) -> *mut c_void {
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
pub const fn is_str_key(sp: &CSiftParGroupSpec, j: usize) -> bool {
    ((sp.strs >> j) & 1) != 0
}

#[inline]
pub const fn minmax_mask(sp: &CSiftParGroupSpec) -> u64 {
    sp.min_i64 | sp.max_i64 | sp.min_f64 | sp.max_f64
}

#[inline]
unsafe fn cmp_count(c: &CSiftCompact, s: *const u64) -> u64 {
    // SAFETY: `s` covers `c.cw`.
    (unsafe { *s.add(c.cw as usize) }) >> (c.cshift as u32)
}

#[inline]
pub fn words_hash(k: &[u64], nk: usize, cnt_hi: bool) -> u64 {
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
pub fn fail_mem(err: *mut CSiftErr, msg: &'static core::ffi::CStr) -> bool {
    // SAFETY: fills `SiftErr`.
    unsafe { sift_err_fill(err.cast(), SIFT_ERR_WORK_MEM, 0, 0, msg.as_ptr()) };
    false
}

#[derive(Debug)]
pub struct GroupWalk {
    pub g: *mut CSiftParGroup,
    pub t: usize,
    pub from: *mut CSiftCompact,
    pub to: *mut CSiftCompact,
}

pub unsafe fn table_each(
    wk: &GroupWalk,
    mut f: impl FnMut(&GroupWalk, &CSiftParGroupRow) -> bool,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let c = &*wk.from;
        let sp = &(*wk.g).sp;
        let mut r: CSiftParGroupRow = core::mem::zeroed();
        for i in 0..(c.cap as usize) {
            let s = c.tab.add(i * (c.sw as usize));
            if cmp_count(c, s) == 0 {
                continue;
            }
            pgk_slot_row(c, sp, s, &mut r);
            if !f(wk, &r) {
                return false;
            }
        }
        if c.strm && cmp_count(c, c.null_group.as_ptr()) != 0 {
            pgk_slot_row(c, sp, c.null_group.as_ptr(), &mut r);
            return f(wk, &r);
        }
        true
    }
}

unsafe fn radix_whole(
    out: *mut CSiftRadixOut,
    wk: &GroupWalk,
    f: impl FnMut(&GroupWalk, &CSiftParGroupRow) -> bool,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut m = CSiftRadixMark { raw: [0; 5448] };
        sift_radix_mark(out.cast(), (&raw mut m).cast());
        if table_each(wk, f) {
            return true;
        }
        sift_radix_rewind(out.cast(), (&raw const m).cast());
        false
    }
}

unsafe fn spill_local(g: &mut CSiftParGroup, t: usize, err: *mut CSiftErr) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let w = &mut *g.w.add(t);
        let wk = GroupWalk {
            g: ptr::from_mut(g),
            t,
            from: &mut w.local,
            to: ptr::null_mut(),
        };
        let pa_ptr = ptr::from_mut(&mut w.pa);
        let ok = radix_whole(pa_ptr, &wk, |wk_i, r| {
            let gi = &mut *wk_i.g;
            let wi = &mut *gi.w.add(wk_i.t);
            pgk_put(wk_i.from, &gi.sp, ptr::from_mut(&mut wi.pa).cast(), true, r)
        });
        if !ok {
            return fail_mem(
                err,
                c"parallel aggregation: the arena of a thread has no room for a batch",
            );
        }

        ptr::write_bytes(
            w.local.tab,
            0,
            (w.local.cap as usize) * (w.local.sw as usize),
        );

        w.local.null_group.fill(0);
        w.local.count = 0;
        w.radix = true;
        g.radix.store(true, Ordering::Relaxed);
        true
    }
}

unsafe fn batch_room(
    g: &mut CSiftParGroup,
    t: usize,
    b: &CSiftParGroupBatch,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut strbytes = 0usize;
        let bytes = pgk_batch_bytes(&g.sp, ptr::from_ref(b), &mut strbytes);
        let w = &mut *g.w.add(t);
        if !w.radix && w.local.count > SIFT_PAR_GROUP_LOW as u64 {
            if !spill_local(g, t, err) {
                return false;
            }
        }
        let w = &mut *g.w.add(t);
        if w.radix {
            return radix_fits(&w.raw, bytes)
                || fail_mem(
                    err,
                    c"parallel aggregation: the arena of a thread has no room for a batch",
                );
        }
        if !cmp_reserve(&mut w.local, u64::from(b.n), u64::MAX) {
            return fail_mem(
                err,
                c"parallel aggregation: the arena of a thread has no room for a batch",
            );
        }
        if w.local.strm {
            return sstr_put(&mut w.local, ptr::null(), strbytes as u32)
                || fail_mem(
                    err,
                    c"parallel aggregation: the arena of a thread has no room for a batch",
                );
        }
        if g.sp.strs == 0 {
            return true;
        }
        (cmp_intern_reserve(&mut w.local, b.n * g.sp.strs.count_ones(), strbytes))
            || fail_mem(
                err,
                c"parallel aggregation: the arena of a thread has no room for a batch",
            )
    }
}

fn scatter_words(g: &CSiftParGroup, w: &mut GroupWorker, b: &CSiftParGroupBatch) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nk = g.sp.nk as usize;
        let nsum = g.sp.nsum as usize;
        let words = (pgk_word_rec_size(&g.sp, false) / 8) as usize;
        let cnt_hi = w.local.cnt_hi;
        let n_rows = b.n as usize;
        let mut base = 0usize;
        while base < n_rows {
            let m = WORDS_CHUNK.min(n_rows - base);
            let mut h = [0u64; WORDS_CHUNK];
            for (i, hi) in h.iter_mut().enumerate().take(m) {
                let mut k = [0u64; SIFT_PAR_GROUP_KEY_WORDS];
                for (j, kj) in k.iter_mut().enumerate().take(nk) {
                    *kj = *b.key[j].add(base + i);
                }
                *hi = words_hash(&k, nk, cnt_hi);
            }
            for (i, &hi) in h.iter().enumerate().take(m) {
                let rec =
                    radix_reserve(&mut w.raw, radix_part(hi), (8 * words) as u32).cast::<u64>();
                if rec.is_null() {
                    return false;
                }
                let mut n = 0usize;
                for j in 0..nk {
                    *rec.add(n) = *b.key[j].add(base + i);
                    n += 1;
                }
                for q in 0..nsum {
                    *rec.add(n) = *b.arg[q].add(base + i);
                    n += 1;
                }
                while n < words {
                    *rec.add(n) = 0;
                    n += 1;
                }
            }
            base += WORDS_CHUNK;
        }
        true
    }
}

fn fold_batch(g: &mut CSiftParGroup, t: usize, b: &CSiftParGroupBatch) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let w = &mut *g.w.add(t);
        let sp = &g.sp;
        if w.radix && sp.strs == 0 {
            return scatter_words(g, w, b);
        }
        let mut r: CSiftParGroupRow = core::mem::zeroed();
        r.count = 1;
        let nk = sp.nk as usize;
        let nsum = sp.nsum as usize;
        for i in 0..(b.n as usize) {
            for j in 0..nk {
                if is_str_key(sp, j) {
                    r.str_vals[j] = *b.str_vals[j].add(i);
                } else {
                    r.key[j] = *b.key[j].add(i);
                }
            }
            for m in 0..nsum {
                r.sum[m] = *b.arg[m].add(i);
            }
            let ok = if w.radix {
                pgk_put(&w.local, sp, ptr::from_mut(&mut w.raw).cast(), false, &r)
            } else {
                pgk_add(&mut w.local, sp, &r, ptr::null())
            };
            if !ok {
                return false;
            }
        }
        true
    }
}

pub unsafe extern "C" fn group_phase1(
    vg: *mut c_void,
    t: c_int,
    lo: u32,
    hi: u32,
    scratch: *mut CSiftArena,
    done: *mut u32,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let g = &mut *vg.cast::<CSiftParGroup>();
        *done = 0;
        let mut b: CSiftParGroupBatch = core::mem::zeroed();
        let Some(fill) = g.hooks.fill else {
            return false;
        };
        if !fill(g.hooks.arg, t, lo, hi, scratch, &mut b, err) {
            let _ = take_dict_batch_hint();
            return false;
        }
        let dict_hint = take_dict_batch_hint();
        if b.n == 0 {
            return true;
        }
        let ok = if let Some(ref dh) = dict_hint {
            fold_dict_batch(g, t as usize, dh, err)
        } else {
            (batch_room(g, t as usize, &b, err))
                && (fold_batch(g, t as usize, &b) || {
                    sift_err_fill(
                        err.cast(),
                        SIFT_ERR_INVALID_PARAM,
                        0,
                        0,
                        c"parallel aggregation: a batch that fits did not fit".as_ptr(),
                    );

                    false
                })
        };
        sift_radix_publish();
        ok
    }
}

#[inline]
pub unsafe fn top_ent_key(sp: &CSiftParGroupSpec, e: &SiftTopEnt) -> CSiftParGroupKey {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !e.candidate.is_null() {
            let r = &*e.candidate;
            CSiftParGroupKey {
                word: r.key.as_ptr(),
                str_vals: r.str_vals.as_ptr(),
            }
        } else {
            let w_ptr = e.words.as_ptr();
            let s_ptr = w_ptr
                .add(usize::from(sp.nk) + usize::from(sp.nsum))
                .cast::<CSiftStrRef>();
            CSiftParGroupKey {
                word: w_ptr,
                str_vals: s_ptr,
            }
        }
    }
}

#[inline]
fn metric_of(sp: &CSiftParGroupSpec, e: &SiftTopEnt) -> i64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if sp.order == SIFT_PAR_GROUP_BY_KEY {
            return 0;
        }
        if sp.order == 0 {
            return e.count as i64;
        }
        let sum = if !e.candidate.is_null() {
            (*e.candidate).sum.as_ptr()
        } else {
            e.words.as_ptr().add(sp.nk as usize)
        };
        *sum.add(usize::from(sp.order - 1)) as i64
    }
}

pub unsafe extern "C" fn ent_better(
    a: *const c_void,
    b: *const c_void,
    ctx: *const c_void,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (sp, x, y) = (
            &*ctx.cast::<CSiftParGroupSpec>(),
            &*a.cast::<SiftTopEnt>(),
            &*b.cast::<SiftTopEnt>(),
        );
        let mx = metric_of(sp, x);
        let my = metric_of(sp, y);
        if mx != my {
            return if sp.desc { mx > my } else { mx < my };
        }
        pgk_cmp(sp, top_ent_key(sp, x), top_ent_key(sp, y)) < 0
    }
}

#[inline]
pub fn top_ent_bytes(sp: &CSiftParGroupSpec) -> usize {
    let base = offset_of!(SiftTopEnt, words) + (usize::from(sp.nk) + usize::from(sp.nsum)) * 8;
    if sp.strs != 0 {
        let raw = base + (sp.nk as usize) * (size_of::<CSiftStrRef>() + size_of::<u32>());
        (raw + 7) & !7
    } else {
        base
    }
}

pub unsafe extern "C" fn ent_store(
    dst: *mut c_void,
    cand: *const c_void,
    tk_ptr: *mut sift_pg_core::sys::runtime::shm_par::CParTopK,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let tk_ptr = tk_ptr.cast::<CSiftParTopK>();
        let tk = &mut *tk_ptr;
        let (sp, r, e) = (
            &*tk.ctx.cast::<CSiftParGroupSpec>(),
            &*(*cand.cast::<SiftTopEnt>()).candidate,
            &mut *dst.cast::<SiftTopEnt>(),
        );
        let nk = sp.nk as usize;
        let nsum = sp.nsum as usize;
        let words = e.words.as_mut_ptr();
        let sum = words.add(nk);
        if sp.strs != 0 {
            let str_arr = sum.add(nsum).cast::<CSiftStrRef>();
            let cap_arr = str_arr.add(nk).cast::<u32>();
            for j in 0..nk {
                if !is_str_key(sp, j) {
                    continue;
                }
                let (sj, cj) = (&mut *str_arr.add(j), &mut *cap_arr.add(j));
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
                    ptr::copy_nonoverlapping(r.str_vals[j].p, sj.p.cast_mut(), sj.len as usize);
                }
            }
        }

        ptr::copy_nonoverlapping(r.key.as_ptr(), words, nk);
        ptr::copy_nonoverlapping(r.sum.as_ptr(), sum, nsum);

        e.candidate = ptr::null();
        e.count = r.count;
        true
    }
}

pub unsafe fn deliver_table(wk: &GroupWalk) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let g = &mut *wk.g;
        if g.sp.topk != 0 {
            return table_each(wk, |wki, r| {
                let gi = &mut *wki.g;
                let wi = &mut *gi.w.add(wki.t);
                let cand = SiftTopEnt {
                    candidate: r,
                    count: r.count,
                    words: [],
                };
                sift_par_topk_offer((&raw mut wi.tk).cast(), ptr::from_ref(&cand).cast())
            });
        }
        let fin_ptr = ptr::from_mut(&mut (*g.w.add(wk.t)).fin);

        radix_whole(fin_ptr, wk, |wki, r| {
            let gi = &mut *wki.g;
            let wi = &mut *gi.w.add(wki.t);
            pgk_put(wki.from, &gi.sp, ptr::from_mut(&mut wi.fin).cast(), true, r)
        })
    }
}

pub unsafe fn tab_open(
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

pub unsafe extern "C" fn group_prepare(vg: *mut c_void, t: c_int, err: *mut CSiftErr) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let g = &mut *vg.cast::<CSiftParGroup>();
        let tu = t as usize;
        let already_radix = (*g.w.add(tu)).radix;
        let ok = if !g.radix.load(Ordering::Relaxed) || already_radix {
            true
        } else {
            spill_local(g, tu, err)
        };
        sift_radix_publish();
        ok
    }
}

pub unsafe extern "C" fn group_seal(vg: *mut c_void, nparts: *mut u32, err: *mut CSiftErr) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let g = &mut *vg.cast::<CSiftParGroup>();
        *nparts = 0;
        match seal_dict_fast(g, err) {
            Ok(true) => return true,
            Ok(false) => {}
            Err(()) => return false,
        }
        if g.radix.load(Ordering::Relaxed) {
            *nparts = SIFT_RADIX_PARTS as u32;
            sift_radix_publish();

            return true;
        }
        let work = &raw mut (*g.ar).w[0].work;
        let mark = (*work).used;
        let mut groups = 0u64;
        for t in 0..(g.nw as usize) {
            groups = groups.max((*g.w.add(t)).local.count);
        }
        let mut m: CSiftCompact = core::mem::zeroed();
        let mut ok = tab_open(g, &mut m, work, groups);
        for t in 0..(g.nw as usize) {
            if !ok {
                break;
            }
            let wk = GroupWalk {
                g: ptr::from_mut(g),
                t: 0,
                from: &mut (*g.w.add(t)).local,
                to: &mut m,
            };
            ok = table_each(&wk, |wki, r| pgk_add(wki.to, &(*wki.g).sp, r, ptr::null()));
        }
        if ok {
            let wk = GroupWalk {
                g: ptr::from_mut(g),
                t: 0,
                from: &mut m,
                to: ptr::null_mut(),
            };
            ok = deliver_table(&wk);
        }
        (*work).used = mark;
        ok || fail_mem(err, c"parallel aggregation: the arena of the merge is full")
    }
}

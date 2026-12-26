//! Phase 2, finish, overflow drain, and creation for `SiftParGroup` (`src/agg/par/group.h`).

use crate::agg::exec::abi::agg::SIFT_PAR_MAX_THREADS;
use crate::core_runtime::shm_par::{
    sift_err_fill, sift_par_topk_init, sift_par_topk_merge, sift_radix_init, sift_radix_publish,
    sift_radix_scan,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;

use crate::agg::exec::group::cmp::{CSiftArena, CSiftCompact, cmp_init, cmp_reserve};
use crate::agg::exec::par::group_key::{
    CSiftParGroupRow, CSiftParGroupSpec, pgk_add, pgk_layout, pgk_parse, pgk_word_rec_size,
    sift_par_group_spec_holds,
};
use crate::agg::exec::par::tseries::CSiftErr;

use crate::agg::exec::abi::agg::CSiftParArenas;
use crate::agg::exec::par::group::{
    ARENAS_ELEM_SIZE, ARENAS_OFF_STATE, ARENAS_OFF_W, ARENAS_OFF_WORK, CSiftParGroup,
    CSiftParGroupHooks, FOLD_CHUNK, GroupWorker, PG_CACHE_LINE_SIZE, SIFT_ARENA_ALIGN,
    SIFT_ERR_INVALID_PARAM, SIFT_ERR_UNSUPPORTED, SIFT_PAR_GROUP_MAX_KEYS, SIFT_RADIX_PARTS,
    SiftTopEnt, TAB_FIRST, Walk, deliver_table, ent_better, ent_store, fail_mem, group_phase1,
    group_prepare, group_seal, minmax_mask, tab_open, table_each, top_ent_bytes, top_ent_key,
    words_hash,
};
use crate::agg::exec::par::group_dict::{dict_fast_records, drain_worker_dict, finish_dict_fast};
use crate::agg::exec::par::rows::{CSiftParOps, CSiftParTopK};

#[inline]
unsafe fn find_words(c: &mut CSiftCompact, h: u64, w: *const u64, nk: usize) -> *mut u64 {
    let tab = c.tab;
    let mask = c.mask;
    let last = c.last_mask;
    let sw = c.sw as usize;
    let cw = c.cw as usize;
    let cshift = c.cshift as u32;
    let mut i = h & mask;
    loop {
        // SAFETY: `i < c.cap`.
        let s = unsafe { tab.add((i as usize) * sw) };
        // SAFETY: reads count and compares key words.
        unsafe {
            if (*s.add(cw) >> cshift) == 0 {
                for j in 0..nk {
                    *s.add(j) = *w.add(j);
                }
                c.count += 1;
                return s;
            }
            let mut j = 0usize;
            while j + 1 < nk && *s.add(j) == *w.add(j) {
                j += 1;
            }
            if j + 1 == nk && ((*s.add(j) ^ *w.add(j)) & last) == 0 {
                return s;
            }
        }
        i = (i + 1) & mask;
    }
}

struct FoldCtx {
    sp: *const CSiftParGroupSpec,
    tab: *mut CSiftCompact,
    partial: bool,
}

unsafe extern "C" fn fold_chunk(arg: *mut c_void, b: *const u8, len: u32) -> bool {
    // SAFETY: `arg` is `FoldCtx *`.
    let f = unsafe { &*arg.cast::<FoldCtx>() };
    // SAFETY: `f.sp` and `f.tab` are valid.
    let sp = unsafe { &*f.sp };
    // SAFETY: `f.tab` is valid.
    let c = unsafe { &mut *f.tab };
    if sp.strs == 0 && sp.float_sums == 0 && minmax_mask(sp) == 0 {
        let nk = sp.nk as usize;
        let nsum = sp.nsum as usize;
        // SAFETY: computes record size in bytes.
        let rb = unsafe { pgk_word_rec_size(sp, f.partial) } as usize;
        let nrec = (len as usize) / rb;
        // SAFETY: reserves space in `c`.
        if !unsafe { cmp_reserve(c, nrec as u64, u64::MAX) } {
            return false;
        }
        let cnt_hi = c.cnt_hi;
        let sum0 = c.sum0 as usize;
        let cw = c.cw as usize;
        let cshift = c.cshift as u32;
        let p_off = usize::from(f.partial);
        let mut base = 0usize;
        while base < nrec {
            let m = FOLD_CHUNK.min(nrec - base);
            let mut h = [0u64; FOLD_CHUNK];
            for (i, hi) in h.iter_mut().enumerate().take(m) {
                // SAFETY: `b + (base + i) * rb` covers `nk` words.
                let w_slice = unsafe {
                    core::slice::from_raw_parts(b.add((base + i) * rb).cast::<u64>(), nk)
                };
                *hi = words_hash(w_slice, nk, cnt_hi);
            }
            for (i, &hi) in h.iter().enumerate().take(m) {
                // SAFETY: `w` points to record `base + i`.
                let w = unsafe { b.add((base + i) * rb).cast::<u64>() };
                // SAFETY: finds or inserts slot in `c`.
                let s = unsafe { find_words(c, hi, w, nk) };
                // SAFETY: updates count and sums in `s`.
                unsafe {
                    let add_cnt = if f.partial { *w.add(nk) } else { 1 };
                    *s.add(cw) = (*s.add(cw)).wrapping_add(add_cnt << cshift);
                    if sp.wide_sums == 0 {
                        for q in 0..nsum {
                            *s.add(sum0 + q) =
                                (*s.add(sum0 + q)).wrapping_add(*w.add(nk + p_off + q));
                        }
                    } else {
                        let mut q = 0usize;
                        while q < nsum {
                            if ((sp.wide_sums >> q) & 1) != 0 {
                                let lo = (*s.add(sum0 + q)).wrapping_add(*w.add(nk + p_off + q));
                                let carry = u64::from(lo < *s.add(sum0 + q));
                                *s.add(sum0 + q + 1) = (*s.add(sum0 + q + 1))
                                    .wrapping_add(*w.add(nk + p_off + q + 1))
                                    .wrapping_add(carry);
                                *s.add(sum0 + q) = lo;
                                q += 2;
                            } else {
                                *s.add(sum0 + q) =
                                    (*s.add(sum0 + q)).wrapping_add(*w.add(nk + p_off + q));
                                q += 1;
                            }
                        }
                    }
                }
            }
            base += FOLD_CHUNK;
        }
        return true;
    }

    let mut off = 0u32;
    while off < len {
        // SAFETY: zeroed row.
        let mut r: CSiftParGroupRow = unsafe { core::mem::zeroed() };
        let mut h32 = [0u32; SIFT_PAR_GROUP_MAX_KEYS];
        // SAFETY: parses record at `b + off`.
        off += unsafe { pgk_parse(sp, f.partial, b.add(off as usize), &mut r, h32.as_mut_ptr()) };
        // SAFETY: folds row into `c`.
        if !unsafe { pgk_add(c, sp, &r, h32.as_ptr()) } {
            return false;
        }
    }
    true
}

unsafe extern "C" fn group_phase2(
    vg: *mut c_void,
    t: c_int,
    part: u32,
    work: *mut CSiftArena,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: `vg` is valid.
    let g = unsafe { &mut *vg.cast::<CSiftParGroup>() };
    // SAFETY: zeroed compact table.
    let mut tab: CSiftCompact = unsafe { core::mem::zeroed() };
    let mut bound = 0u64;
    for v in 0..(g.nw as usize) {
        // SAFETY: reads `raw` and `pa` nrec for `part`.
        unsafe {
            let wv = &*g.w.add(v);
            bound += wv.raw.st[part as usize].nrec + wv.pa.st[part as usize].nrec;
        }
    }
    // SAFETY: opens partition table.
    let mut ok = unsafe { tab_open(g, &mut tab, work, bound) };
    if ok {
        let mut f = FoldCtx {
            sp: &g.sp,
            tab: &mut tab,
            partial: false,
        };
        for v in 0..(g.nw as usize) {
            // SAFETY: scans worker `v`'s `raw` and `pa` streams for `part`.
            unsafe {
                let wv = &*g.w.add(v);
                f.partial = false;
                if !sift_radix_scan(
                    ptr::from_ref(&wv.raw).cast(),
                    part,
                    Some(fold_chunk),
                    ptr::from_mut(&mut f).cast(),
                ) {
                    ok = false;
                    break;
                }
                f.partial = true;
                if !sift_radix_scan(
                    ptr::from_ref(&wv.pa).cast(),
                    part,
                    Some(fold_chunk),
                    ptr::from_mut(&mut f).cast(),
                ) {
                    ok = false;
                    break;
                }
            }
        }
    }
    if ok {
        let wk = Walk {
            g: ptr::from_mut(g),
            t: t as usize,
            from: &mut tab,
            to: ptr::null_mut(),
        };
        // SAFETY: delivers partition results.
        ok = unsafe { deliver_table(&wk) };
    }
    sift_radix_publish();
    if !ok {
        return fail_mem(
            err,
            c"parallel aggregation: the arena of a partition is full",
        );
    }
    g.done[part as usize].v.store(true, Ordering::Release);
    true
}

struct DrainCtx {
    g: *const CSiftParGroup,
    worker: c_int,
    partial: bool,
}

unsafe extern "C" fn drain_chunk(arg: *mut c_void, b: *const u8, len: u32) -> bool {
    // SAFETY: `arg` is `DrainCtx *`.
    let d = unsafe { &*arg.cast::<DrainCtx>() };
    // SAFETY: `d.g` is valid.
    let g = unsafe { &*d.g };
    let Some(emit) = g.hooks.emit else {
        return true;
    };
    let mut off = 0u32;
    while off < len {
        // SAFETY: zeroed row.
        let mut row: CSiftParGroupRow = unsafe { core::mem::zeroed() };
        let mut h32 = [0u32; SIFT_PAR_GROUP_MAX_KEYS];
        // SAFETY: parses record at `b + off`.
        off += unsafe {
            pgk_parse(
                &g.sp,
                d.partial,
                b.add(off as usize),
                &mut row,
                h32.as_mut_ptr(),
            )
        };
        // SAFETY: emits row to leader hook.
        unsafe { emit(g.hooks.arg, d.worker, &row) };
    }
    true
}

unsafe fn flush_fin(g: &CSiftParGroup) {
    for t in 0..(g.nw as usize) {
        let mut d = DrainCtx {
            g,
            worker: t as c_int,
            partial: true,
        };
        for p in 0..SIFT_RADIX_PARTS {
            // SAFETY: scans worker `t`'s `fin` stream for partition `p`.
            unsafe {
                sift_radix_scan(
                    ptr::from_ref(&(*g.w.add(t)).fin).cast(),
                    p as u32,
                    Some(drain_chunk),
                    ptr::from_mut(&mut d).cast(),
                );
            }
        }
    }
}

unsafe extern "C" fn group_finish(vg: *mut c_void) {
    // SAFETY: `vg` is valid.
    let g = unsafe { &mut *vg.cast::<CSiftParGroup>() };
    if g.dict_fast.load(Ordering::Acquire) {
        // SAFETY: merges per-worker partition-dictionary accumulators and emits on leader.
        unsafe { finish_dict_fast(g) };
        return;
    }
    if g.sp.topk == 0 {
        // SAFETY: flushes all finished streams.
        unsafe { flush_fin(g) };
        return;
    }
    g.merge.used = 0;
    // SAFETY: merges worker Top-K heaps into `g.merge`.
    let Some((sorted, n)) =
        (unsafe { merge_worker_topk(g.nw, &mut g.merge, |t| &mut (*g.w.add(t)).tk) })
    else {
        return;
    };
    let Some(emit) = g.hooks.emit else {
        return;
    };
    let nk = g.sp.nk as usize;
    let nsum = g.sp.nsum as usize;
    for i in 0..(n as usize) {
        // SAFETY: `sorted[i]` is a valid `SiftTopEnt *`.
        let e = unsafe { &*(*sorted.add(i)).cast::<SiftTopEnt>() };
        // SAFETY: extracts key pointers.
        let key = unsafe { top_ent_key(&g.sp, e) };
        // SAFETY: zeroed row.
        let mut row: CSiftParGroupRow = unsafe { core::mem::zeroed() };
        row.count = e.count;
        // SAFETY: copies key, sum, and optional string refs.
        unsafe {
            ptr::copy_nonoverlapping(key.word, row.key.as_mut_ptr(), nk);
            ptr::copy_nonoverlapping(e.words.as_ptr().add(nk), row.sum.as_mut_ptr(), nsum);
            if g.sp.strs != 0 {
                let nstr = nk - usize::from(g.sp.has_knulls);
                ptr::copy_nonoverlapping(key.str_vals, row.str_vals.as_mut_ptr(), nstr);
            }
            emit(g.hooks.arg, 0, &row);
        }
    }
}

unsafe extern "C" fn group_overflow(vg: *mut c_void, left: *const c_void, nleft: u32) {
    // SAFETY: `vg` is valid.
    let g = unsafe { &mut *vg.cast::<CSiftParGroup>() };
    if g.sp.topk == 0 {
        // SAFETY: flushes completed streams.
        unsafe { flush_fin(g) };
    }
    for v in 0..(g.nw as usize) {
        // SAFETY: drains any active dict accumulator on worker `v`.
        unsafe { drain_worker_dict(g, v) };
        // SAFETY: `g.w[v]` is valid.
        let wv = unsafe { &mut *g.w.add(v) };
        if !wv.local.tab.is_null() {
            let wk = Walk {
                g: ptr::from_mut(g),
                t: v,
                from: &mut wv.local,
                to: ptr::null_mut(),
            };
            // SAFETY: emits every group in `wv.local`.
            unsafe {
                table_each(&wk, |wki, r| {
                    let gi = &*wki.g;
                    if let Some(emit) = gi.hooks.emit {
                        emit(gi.hooks.arg, wki.t as c_int, r);
                    }
                    true
                });
            }
        }
    }
    for p in 0..SIFT_RADIX_PARTS {
        if g.sp.topk == 0 && g.done[p].v.load(Ordering::Acquire) {
            continue;
        }
        for v in 0..(g.nw as usize) {
            let mut d = DrainCtx {
                g,
                worker: v as c_int,
                partial: false,
            };
            // SAFETY: drains `raw` and `pa` streams for partition `p`.
            unsafe {
                let wv = &*g.w.add(v);
                sift_radix_scan(
                    ptr::from_ref(&wv.raw).cast(),
                    p as u32,
                    Some(drain_chunk),
                    ptr::from_mut(&mut d).cast(),
                );
                d.partial = true;
                sift_radix_scan(
                    ptr::from_ref(&wv.pa).cast(),
                    p as u32,
                    Some(drain_chunk),
                    ptr::from_mut(&mut d).cast(),
                );
            }
        }
    }
    if let Some(ovf) = g.hooks.overflow {
        // SAFETY: calls leader overflow hook.
        unsafe { ovf(g.hooks.arg, left, nleft) };
    }
}

pub(crate) unsafe fn alloc_boot_state<S, W>(
    ar: *mut u8,
    align: usize,
    err: *mut CSiftErr,
    msg: &'static core::ffi::CStr,
) -> Option<(*mut S, *mut W, usize, *mut CSiftArena)> {
    // SAFETY: `ar` points to a valid `SiftParArenas`.
    let arenas = unsafe { &mut *ar.cast::<CSiftParArenas>() };
    let nw = arenas.n as usize;
    let boot = &mut arenas.w[0].state;
    let s_ptr = boot.alloc(size_of::<S>(), align, true).cast::<S>();
    let w_ptr = if !s_ptr.is_null() {
        boot.alloc(size_of::<W>() * nw, align, true).cast::<W>()
    } else {
        ptr::null_mut()
    };
    if s_ptr.is_null() || w_ptr.is_null() {
        fail_mem(err, msg);
        return None;
    }
    Some((s_ptr, w_ptr, nw, boot))
}

pub(crate) unsafe fn merge_worker_topk(
    nw: c_int,
    merge: &mut CSiftArena,
    mut heap_at: impl FnMut(usize) -> *mut CSiftParTopK,
) -> Option<(*mut *const c_void, u32)> {
    let mut heap = [ptr::null_mut::<CSiftParTopK>(); SIFT_PAR_MAX_THREADS];
    for (t, h) in heap.iter_mut().enumerate().take(nw as usize) {
        *h = heap_at(t);
    }
    let mut sorted: *const *const c_void = ptr::null();
    let mut n = 0u32;
    // SAFETY: merges worker Top-K heaps into `merge`.
    let merged = unsafe {
        sift_par_topk_merge(
            heap.as_ptr().cast(),
            nw,
            (merge as *mut CSiftArena).cast(),
            &mut sorted,
            &mut n,
        )
    };
    let sorted = sorted.cast_mut();
    merged.then_some((sorted, n))
}

/// Exported `SiftParOps` table for parallel grouped aggregation (`sift_par_group_ops`).
#[unsafe(no_mangle)]
pub static sift_par_group_ops: CSiftParOps = CSiftParOps {
    feed_slot: ptr::null(),
    release_slot: ptr::null(),
    may_feed: ptr::null(),
    release_emits: false,
    _pad: [0; 7],
    fallback_item: ptr::null(),
    phase1: Some(group_phase1),
    prepare: Some(group_prepare),
    seal: Some(group_seal),
    phase2: Some(group_phase2),
    finish: Some(group_finish),
    overflow_drain: Some(group_overflow),
};

/// Returns total finished records across all worker `fin` streams (`sift_par_group_records`).
///
/// # Safety
/// `g_raw` must be a valid `SiftParGroup *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_group_records(g_raw: *const c_void) -> u64 {
    // SAFETY: `g_raw` is valid.
    let g = unsafe { &*g_raw.cast::<CSiftParGroup>() };
    if g.dict_fast.load(Ordering::Acquire) {
        // SAFETY: counts merged non-zero dictionary groups.
        return unsafe { dict_fast_records(g) };
    }
    let mut n = 0u64;
    for t in 0..(g.nw as usize) {
        // SAFETY: `g.w` covers `t`.
        let wt = unsafe { &*g.w.add(t) };
        for p in 0..SIFT_RADIX_PARTS {
            n += wt.fin.st[p].nrec;
        }
    }
    n
}

/// Creates a `SiftParGroup` engine in worker 0's boot arena (`sift_par_group_create`).
///
/// # Safety
/// `ar_raw`, `spec`, `hooks`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_group_create(
    ar_raw: *mut c_void,
    spec: *const CSiftParGroupSpec,
    high_card: bool,
    rows_bound: u64,
    hooks: *const CSiftParGroupHooks,
    err: *mut CSiftErr,
) -> *mut c_void {
    // SAFETY: `spec` is valid.
    let sp = unsafe { &*spec };
    // SAFETY: checks spec validity.
    if !unsafe { sift_par_group_spec_holds(spec) } {
        // SAFETY: fills `SiftErr`.
        unsafe {
            sift_err_fill(
                err.cast(),
                SIFT_ERR_INVALID_PARAM,
                sp.nk as u32,
                sp.nsum as u32,
                c"parallel aggregation: invalid keys, sums, or K".as_ptr(),
            );
        }
        return ptr::null_mut();
    }
    let ar = ar_raw.cast::<u8>();
    // SAFETY: allocates `CSiftParGroup` and worker array in worker 0's boot arena.
    let Some((g_ptr, w_ptr, nw, boot_ptr)) = (unsafe {
        alloc_boot_state::<CSiftParGroup, GroupWorker>(
            ar,
            PG_CACHE_LINE_SIZE,
            err,
            c"parallel aggregation: no room for the state",
        )
    }) else {
        return ptr::null_mut();
    };
    // SAFETY: `boot_ptr` points to worker 0's boot arena.
    let boot = unsafe { &mut *boot_ptr };
    // SAFETY: `g_ptr` and `hooks` are valid.
    let g = unsafe { &mut *g_ptr };
    g.sp = *sp;
    // SAFETY: `hooks` is valid.
    g.hooks = unsafe { *hooks };
    g.ar = ar;
    g.nw = nw as c_int;
    g.w = w_ptr;
    // SAFETY: computes compact slot layout into `g.proto`.
    if !unsafe { pgk_layout(&mut g.proto, spec, rows_bound) } {
        // SAFETY: fills `SiftErr`.
        unsafe {
            sift_err_fill(
                err.cast(),
                SIFT_ERR_UNSUPPORTED,
                sp.nk as u32,
                sp.nsum as u32,
                c"parallel aggregation: no compact slot layout".as_ptr(),
            );
        }
        return ptr::null_mut();
    }
    g.radix.store(high_card, Ordering::Relaxed);
    for df in &g.done {
        df.v.store(false, Ordering::Relaxed);
    }
    if sp.topk > 0 {
        let bytes = 2 * nw * usize::from(sp.topk) * size_of::<*const c_void>();
        let p = boot.alloc(bytes, SIFT_ARENA_ALIGN, false).cast::<u8>();
        if p.is_null() {
            fail_mem(
                err,
                c"parallel aggregation: no room for the merge of the K best",
            );
            return ptr::null_mut();
        }
        g.merge = CSiftArena {
            base: p,
            cap: bytes,
            used: 0,
            high_water: 0,
        };
    }
    for t in 0..nw {
        // SAFETY: `&ar->w[t].state`, `&ar->w[t].work`, `&g.w[t]`.
        let state = unsafe {
            &mut *ar
                .add(ARENAS_OFF_W + t * ARENAS_ELEM_SIZE + ARENAS_OFF_STATE)
                .cast::<CSiftArena>()
        };
        // SAFETY: `&ar->w[t].work`.
        let work = unsafe {
            &mut *ar
                .add(ARENAS_OFF_W + t * ARENAS_ELEM_SIZE + ARENAS_OFF_WORK)
                .cast::<CSiftArena>()
        };
        if state.cap > (u32::MAX as usize) - 8 || work.cap > (u32::MAX as usize) - 8 {
            // SAFETY: fills `SiftErr`.
            unsafe {
                sift_err_fill(
                    err.cast(),
                    SIFT_ERR_UNSUPPORTED,
                    t as u32,
                    0,
                    c"parallel aggregation: an arena of 4 GB".as_ptr(),
                );
            }
            return ptr::null_mut();
        }
        // SAFETY: `g.w` covers `t`.
        let wt = unsafe { &mut *g.w.add(t) };
        wt.local = g.proto;
        wt.local.arena = state;
        wt.radix = high_card;
        // SAFETY: initializes worker radix streams.
        unsafe {
            sift_radix_init((&raw mut wt.raw).cast(), (state as *mut CSiftArena).cast());
            sift_radix_init((&raw mut wt.pa).cast(), (state as *mut CSiftArena).cast());
            sift_radix_init((&raw mut wt.fin).cast(), (state as *mut CSiftArena).cast());
        }
        if g.sp.topk > 0 {
            let str_bytes = if g.sp.strs != 0 {
                (work.cap - work.used) / 8
            } else {
                0
            };
            // SAFETY: initializes worker Top-K heap.
            let ok = unsafe {
                sift_par_topk_init(
                    (&raw mut wt.tk).cast(),
                    (work as *mut CSiftArena).cast(),
                    u32::from(g.sp.topk),
                    top_ent_bytes(&g.sp),
                    str_bytes,
                    Some(ent_better),
                    Some(ent_store),
                    ptr::from_ref(&g.sp).cast(),
                )
            };
            if !ok {
                fail_mem(
                    err,
                    c"parallel aggregation: an arena is too small for its K best",
                );
                return ptr::null_mut();
            }
        }
        if !high_card {
            // SAFETY: initializes initial local compact table.
            if !unsafe { cmp_init(&mut wt.local, TAB_FIRST) } {
                fail_mem(
                    err,
                    c"parallel aggregation: an arena is too small for its first table",
                );
                return ptr::null_mut();
            }
        }
    }
    g_ptr.cast()
}

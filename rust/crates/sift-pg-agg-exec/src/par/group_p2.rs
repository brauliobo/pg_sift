use crate::abi::agg::{CSiftParArenas, SIFT_PAR_MAX_THREADS};
use crate::group::cmp::{CSiftArena, CSiftCompact, cmp_init, cmp_reserve};
use crate::par::group::{
    CSiftParGroup, CSiftParGroupHooks, CSiftRadixOut, FOLD_CHUNK, GroupFold, GroupResult, PG_CACHE_LINE_SIZE,
    SIFT_ARENA_ALIGN, SIFT_ERR_INVALID_PARAM, SIFT_ERR_UNSUPPORTED, SIFT_PAR_GROUP_MAX_KEYS, SIFT_RADIX_PARTS,
    SiftTopEnt, TAB_FIRST, deliver_table, ent_better, ent_store, fail_mem, group_phase1, group_prepare, group_seal,
    minmax_mask, tab_open, table_each, top_ent_bytes, top_ent_key, words_hash,
};
use crate::par::group_dict::{dict_fast_records, drain_worker_dict, finish_dict_fast};
use crate::par::group_key::{
    CSiftParGroupRow, CSiftParGroupSpec, pgk_add, pgk_layout, pgk_parse, pgk_word_rec_size, sift_par_group_spec_holds,
};
use crate::par::rows::{CSiftParOps, CSiftParTopK};
use crate::par::tseries::CSiftErr;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::handles::{SiftParArenas, SiftParGroup};
use sift_pg_base::per_worker::PerWorker;
use sift_pg_core::sys::runtime::shm_par::{
    sift_err_fill, sift_par_topk_init, sift_par_topk_merge, sift_radix_init, sift_radix_publish, sift_radix_scan,
};
struct FoldCtx {
    sp: *const CSiftParGroupSpec,
    tab: *mut CSiftCompact,
    partial: bool,
}
unsafe extern "C" fn fold_chunk(arg: *mut c_void, b: *const u8, len: u32) -> bool {
    unsafe {
        let f = &*arg.cast::<FoldCtx>();
        let (sp, c) = (&*f.sp, &mut *f.tab);
        if sp.strs == 0 && sp.float_sums == 0 && minmax_mask(sp) == 0 {
            let (nk, nsum) = (sp.nk as usize, sp.nsum as usize);
            let rb = pgk_word_rec_size(&*sp, f.partial) as usize;
            let nrec = (len as usize) / rb;
            if !cmp_reserve(&mut *c, nrec as u64, u64::MAX) {
                return false;
            }
            let (cnt_hi, sum0, cw) = (c.cnt_hi, c.sum0 as usize, c.cw as usize);
            let (cshift, p_off) = (c.cshift as u32, usize::from(f.partial));
            for base in (0..nrec).step_by(FOLD_CHUNK) {
                let m = FOLD_CHUNK.min(nrec - base);
                let mut h = [0u64; FOLD_CHUNK];
                for (i, hi) in h.iter_mut().enumerate().take(m) {
                    let w_slice = {
                        let ptr: *const u64 = b.add((base + i) * rb).cast();
                        crate::guard::opt_slice(ptr, nk)
                    };
                    *hi = words_hash(w_slice, nk, cnt_hi);
                }
                for (i, &hi) in h.iter().enumerate().take(m) {
                    let w = b.add((base + i) * rb).cast::<u64>();
                    let s = crate::group::compact::cmp_find(c, hi, w);
                    let record = crate::guard::opt_slice(w, nk + p_off + nsum);
                    let add_cnt = if f.partial { record[nk] } else { 1 };
                    let count = &mut *s.add(cw);
                    *count = count.wrapping_add(add_cnt << cshift);
                    let sums = crate::guard::opt_slice_mut(s.add(sum0), nsum);
                    super::group_key::combine_sums(sp, sums, &record[nk + p_off..]);
                }
            }
            return true;
        }
        let mut rem = crate::guard::opt_slice(b, len as usize);
        while !rem.is_empty() {
            let mut r: CSiftParGroupRow = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut h32 = [0u32; SIFT_PAR_GROUP_MAX_KEYS];
            let step = pgk_parse(sp, f.partial, rem.as_ptr(), &mut r, h32.as_mut_ptr()) as usize;
            rem = &rem[step..];
            if !pgk_add(c, &*sp, &r, h32.as_ptr()) {
                return false;
            }
        }
        true
    }
}
unsafe fn fold_part(
    sp: &CSiftParGroupSpec,
    tab: &mut CSiftCompact,
    from: &CSiftRadixOut,
    part: u32,
    partial: bool,
) -> bool {
    let mut f = FoldCtx { sp, tab, partial };
    unsafe { sift_radix_scan(ptr::from_ref(from).cast(), part, Some(fold_chunk), ptr::from_mut(&mut f).cast()) }
}
unsafe extern "C" fn group_phase2(
    vg: *mut c_void,
    t: c_int,
    part: u32,
    work: *mut CSiftArena,
    err: *mut CSiftErr,
) -> bool {
    sift_pg_base::ffi_catch_keep!(false, {
        unsafe {
            let g = &*vg.cast::<CSiftParGroup>();
            let mut tab: CSiftCompact = sift_pg_base::zero::FromZeros::new_zeroed();
            let folds = g.folds.sealed();
            let bound = folds.iter().map(|w| w.raw.st[part as usize].nrec + w.pa.st[part as usize].nrec).sum();
            let ok = tab_open(g, &mut tab, work, bound)
                && folds.iter().all(|w| {
                    fold_part(&g.sp, &mut tab, &w.raw, part, false) && fold_part(&g.sp, &mut tab, &w.pa, part, true)
                })
                && deliver_table(g, &tab, &mut *g.results.own(t as usize));
            sift_radix_publish();
            if !ok {
                return fail_mem(err, c"parallel aggregation: the arena of a partition is full");
            }
            g.done[part as usize].v.store(true, Ordering::Release);
            true
        }
    })
}
struct PartialDrainCtx<'a> {
    sp: &'a CSiftParGroupSpec,
    hooks: &'a CSiftParGroupHooks,
    worker: c_int,
    partial: bool,
}
unsafe extern "C" fn drain_chunk(arg: *mut c_void, b: *const u8, len: u32) -> bool {
    unsafe {
        let d = &*arg.cast::<PartialDrainCtx<'_>>();
        let Some(emit) = d.hooks.emit else {
            return true;
        };
        let mut rem = crate::guard::opt_slice(b, len as usize);
        while !rem.is_empty() {
            let mut row: CSiftParGroupRow = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut h32 = [0u32; SIFT_PAR_GROUP_MAX_KEYS];
            let step = pgk_parse(d.sp, d.partial, rem.as_ptr(), &mut row, h32.as_mut_ptr()) as usize;
            rem = &rem[step..];
            emit(d.hooks.arg, d.worker, &row);
        }
        true
    }
}
impl PartialDrainCtx<'_> {
    unsafe fn drain(&mut self, from: &CSiftRadixOut, part: usize) {
        let arg = ptr::from_mut(self).cast();
        unsafe { sift_radix_scan(ptr::from_ref(from).cast(), part as u32, Some(drain_chunk), arg) };
    }
}
unsafe fn flush_fin(g: &CSiftParGroup, results: &[GroupResult]) {
    for (t, r) in results.iter().enumerate() {
        let mut d = PartialDrainCtx { sp: &g.sp, hooks: &g.hooks, worker: t as c_int, partial: true };
        for p in 0..SIFT_RADIX_PARTS {
            unsafe { d.drain(&r.fin, p) };
        }
    }
}
unsafe extern "C" fn group_finish(vg: *mut c_void) {
    unsafe {
        let g = &mut *vg.cast::<CSiftParGroup>();
        if g.dict_fast.load(Ordering::Acquire) {
            finish_dict_fast(&g.sp, &g.hooks, g.folds.sealed());
            return;
        }
        if g.sp.topk == 0 {
            flush_fin(g, g.results.sealed());
            return;
        }
        g.merge.used = 0;
        let heaps = g.results.all_mut().iter_mut().map(|r| &raw mut r.tk);
        let Some(sorted) = merge_worker_topk(&mut g.merge, heaps) else {
            return;
        };
        let Some(emit) = g.hooks.emit else {
            return;
        };
        let (nk, nsum) = (g.sp.nk as usize, g.sp.nsum as usize);
        for ent in sorted {
            let e = &*ent.cast::<SiftTopEnt>();
            let key = top_ent_key(&g.sp, e);
            let mut row: CSiftParGroupRow = sift_pg_base::zero::FromZeros::new_zeroed();
            row.count = e.count;
            sift_pg_base::guard::copy_opt(key.word, row.key.as_mut_ptr(), nk);
            sift_pg_base::guard::copy_opt(e.words.as_ptr().add(nk), row.sum.as_mut_ptr(), nsum);
            if g.sp.strs != 0 {
                let nstr = nk - usize::from(g.sp.has_knulls);
                sift_pg_base::guard::copy_opt(key.str_vals, row.str_vals.as_mut_ptr(), nstr);
            }
            emit(g.hooks.arg, 0, &row);
        }
    }
}
unsafe extern "C" fn group_overflow(vg: *mut c_void, left: *const c_void, nleft: u32) {
    sift_pg_base::ffi_catch_keep!((), {
        unsafe {
            let g = &*vg.cast::<CSiftParGroup>();
            let folds = g.folds.sealed();
            if g.sp.topk == 0 {
                flush_fin(g, g.results.sealed());
            }
            for (v, w) in folds.iter().enumerate() {
                drain_worker_dict(&g.hooks, w, v as c_int);
                if !w.local.tab.is_null() {
                    table_each(&g.sp, &w.local, |r| {
                        if let Some(emit) = g.hooks.emit {
                            emit(g.hooks.arg, v as c_int, r);
                        }
                        true
                    });
                }
            }
            for p in 0..SIFT_RADIX_PARTS {
                if g.sp.topk == 0 && g.done[p].v.load(Ordering::Acquire) {
                    continue;
                }
                for (v, w) in folds.iter().enumerate() {
                    let mut d = PartialDrainCtx { sp: &g.sp, hooks: &g.hooks, worker: v as c_int, partial: false };
                    d.drain(&w.raw, p);
                    d.partial = true;
                    d.drain(&w.pa, p);
                }
            }
            if let Some(ovf) = g.hooks.overflow {
                ovf(g.hooks.arg, left, nleft);
            }
        }
    })
}
pub unsafe fn alloc_per_worker<W>(boot: &mut CSiftArena, nw: usize, align: usize) -> Option<PerWorker<W>> {
    let entries = boot.alloc(size_of::<W>() * nw, align, true).cast::<W>();
    (!entries.is_null()).then(|| unsafe { PerWorker::from_raw(entries, nw) })
}
pub unsafe fn merge_worker_topk(
    merge: &mut CSiftArena,
    heaps: impl ExactSizeIterator<Item = *mut CSiftParTopK>,
) -> Option<&[*const c_void]> {
    let nw = heaps.len();
    let mut heap = [ptr::null_mut::<CSiftParTopK>(); SIFT_PAR_MAX_THREADS];
    for (slot, h) in heap.iter_mut().zip(heaps) {
        *slot = h;
    }
    let (mut sorted, mut n): (*const *const c_void, _) = (ptr::null(), 0u32);
    unsafe {
        sift_par_topk_merge(heap.as_ptr().cast(), nw as c_int, ptr::from_mut(merge).cast(), &mut sorted, &mut n)
            .then(|| crate::guard::opt_slice(sorted, n as usize))
    }
}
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
pub unsafe fn sift_par_group_records(g_raw: *const CSiftParGroup) -> u64 {
    let g = unsafe { &*g_raw.cast::<CSiftParGroup>() };
    if g.dict_fast.load(Ordering::Acquire) {
        return unsafe { dict_fast_records(g.folds.sealed()) };
    }
    let mut n = 0u64;
    for wt in unsafe { g.results.sealed() } {
        for p in 0..SIFT_RADIX_PARTS {
            n += wt.fin.st[p].nrec;
        }
    }
    n
}
pub unsafe extern "C" fn sift_par_group_create(
    ar_raw: *mut SiftParArenas,
    spec: *const CSiftParGroupSpec,
    high_card: bool,
    rows_bound: u64,
    hooks: *const CSiftParGroupHooks,
    err: *mut CSiftErr,
) -> *mut SiftParGroup {
    unsafe {
        let sp = &*spec;
        if !sift_par_group_spec_holds(spec) {
            sift_err_fill(
                err.cast(),
                SIFT_ERR_INVALID_PARAM,
                sp.nk as u32,
                sp.nsum as u32,
                c"parallel aggregation: invalid keys, sums, or K".as_ptr(),
            );
            return ptr::null_mut();
        }
        let ar = ar_raw.cast::<CSiftParArenas>();
        let nw = (*ar).n as usize;
        let boot = &mut (*ar).w[CSiftParArenas::LEADER].state;
        let g_ptr = boot.alloc(size_of::<CSiftParGroup>(), PG_CACHE_LINE_SIZE, true).cast::<CSiftParGroup>();
        let (false, Some(folds), Some(results)) = (
            g_ptr.is_null(),
            alloc_per_worker::<GroupFold>(boot, nw, PG_CACHE_LINE_SIZE),
            alloc_per_worker::<GroupResult>(boot, nw, PG_CACHE_LINE_SIZE),
        ) else {
            fail_mem(err, c"parallel aggregation: no room for the state");
            return ptr::null_mut();
        };
        let g = &mut *g_ptr;
        g.sp = *sp;
        g.hooks = *hooks;
        g.ar = ar;
        g.folds = folds;
        g.results = results;
        if !pgk_layout(&mut g.proto, &*spec, rows_bound) {
            sift_err_fill(
                err.cast(),
                SIFT_ERR_UNSUPPORTED,
                sp.nk as u32,
                sp.nsum as u32,
                c"parallel aggregation: no compact slot layout".as_ptr(),
            );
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
                fail_mem(err, c"parallel aggregation: no room for the merge of the K best");
                return ptr::null_mut();
            }
            g.merge = CSiftArena { base: p, cap: bytes, used: 0, high_water: 0 };
        }
        let workers = g.folds.all_mut().iter_mut().zip(g.results.all_mut());
        for (t, (wt, rt)) in workers.enumerate() {
            let worker = &mut (*ar).w[t];
            let (state, work) = (&mut worker.state, &mut worker.work);
            if state.cap > (u32::MAX as usize) - 8 || work.cap > (u32::MAX as usize) - 8 {
                sift_err_fill(
                    err.cast(),
                    SIFT_ERR_UNSUPPORTED,
                    t as u32,
                    0,
                    c"parallel aggregation: an arena of 4 GB".as_ptr(),
                );
                return ptr::null_mut();
            }
            wt.local = g.proto;
            wt.local.arena = state;
            wt.radix = high_card;
            sift_radix_init((&raw mut wt.raw).cast(), (state as *mut CSiftArena).cast());
            sift_radix_init((&raw mut wt.pa).cast(), (state as *mut CSiftArena).cast());
            sift_radix_init((&raw mut rt.fin).cast(), (state as *mut CSiftArena).cast());
            if g.sp.topk > 0 {
                let str_bytes = if g.sp.strs != 0 { (work.cap - work.used) / 8 } else { 0 };
                let ok = sift_par_topk_init(
                    (&raw mut rt.tk).cast(),
                    (work as *mut CSiftArena).cast(),
                    u32::from(g.sp.topk),
                    top_ent_bytes(&g.sp),
                    str_bytes,
                    Some(ent_better),
                    Some(ent_store),
                    ptr::from_ref(&g.sp).cast(),
                );
                if !ok {
                    fail_mem(err, c"parallel aggregation: an arena is too small for its K best");
                    return ptr::null_mut();
                }
            }
            if !high_card {
                if !cmp_init(&mut wt.local, TAB_FIRST) {
                    fail_mem(err, c"parallel aggregation: an arena is too small for its first table");
                    return ptr::null_mut();
                }
            }
        }
        g_ptr.cast()
    }
}

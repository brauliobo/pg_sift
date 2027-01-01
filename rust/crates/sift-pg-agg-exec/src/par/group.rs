use crate::consts::SIFT_PAR_GROUP_LOW;
pub use crate::consts::SIFT_PAR_GROUP_MAX_KEYS;
use crate::group::cmp::{ArenaText, CSiftArena};
use crate::group::compact_table::{CompactLayout, CompactTable};
use crate::group::table_mem::TableMem;
use crate::par::distinct::{SIFT_ERR_WORK_MEM, SIFT_PAR_GROUP_KEY_WORDS};
use crate::par::group_dict::{DictWorker, fold_dict_batch, seal_dict_fast, take_dict_batch_hint};
use crate::par::group_key::{
    CSiftParGroupRow, CSiftParGroupSpec, CSiftStrRef, GroupRow, float_sum_nan_rule, merge_float, pgk_add,
    pgk_batch_bytes, pgk_put, pgk_slot_row, pgk_word_rec_size,
};
use crate::par::radix_out::{RadixOut, SIFT_RADIX_PARTS, publish, radix_part};
use crate::par::tseries::CSiftErr;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_agg_exec::par::kept_rows::KeptRows;
use sift_ht::hash::hash1;
pub use sift_pg_base::abi::consts::{PG_CACHE_LINE_SIZE, SIFT_ARENA_ALIGN};
use sift_pg_base::per_worker::PerWorker;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::runtime::par_run::{CParArenas, OverflowDrainFn};
use sift_pg_core::sys::runtime::shm_par::sift_err_fill;
pub const TAB_FIRST: u64 = 256;
const TAB_PART_MAX: u64 = 16_384;
const WORDS_CHUNK: usize = 32;
pub use sift_pg_core::sys::runtime::arena::{SIFT_ERR_INVALID_PARAM, SIFT_ERR_UNSUPPORTED};
type GroupFillFn =
    unsafe extern "C" fn(*mut c_void, c_int, u32, u32, *mut CSiftArena, *mut CSiftParGroupBatch, *mut CSiftErr) -> bool;
type GroupEmitFn = unsafe extern "C" fn(*mut c_void, c_int, *const CSiftParGroupRow);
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
sift_pg_base::from_zeros!(CSiftParGroupBatch);
/// C-ABI mirror of `SiftParGroupHooks` (`src/agg/par/ffi.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParGroupHooks {
    pub fill: Option<GroupFillFn>,
    pub emit: Option<GroupEmitFn>,
    pub overflow: Option<OverflowDrainFn>,
    pub arg: *mut c_void,
}
#[repr(C, align(64))]
#[derive(Debug)]
pub struct GroupFold {
    pub local: CompactTable,
    /// The arena of the thread for all that lives as long as the run.
    state: *mut CSiftArena,
    pub radix: bool,
    pub raw: RadixOut,
    pub pa: RadixOut,
    pub dict: DictWorker,
}
sift_pg_base::from_zeros!(GroupFold);
impl GroupFold {
    /// # Safety
    /// `state` is this worker's arena, lives for the run, and is not reset while used.
    pub(crate) const unsafe fn set_state(&mut self, state: *mut CSiftArena) {
        self.state = state;
    }
    pub(crate) fn state_mem(&self) -> Option<TableMem> {
        // SAFETY: `set_state` installs a live worker arena for the run.
        (!self.state.is_null()).then(|| unsafe { TableMem::arena(self.state) })
    }
    pub(crate) fn state_free(&self) -> usize {
        // SAFETY: `set_state` installs a live worker arena for the run.
        unsafe { self.state.as_ref().map_or(0, |a| a.cap.saturating_sub(a.used)) }
    }
}
#[repr(C, align(64))]
#[derive(Debug)]
pub struct GroupResult {
    pub fin: RadixOut,
    pub best: KeptRows<'static, ArenaText>,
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
    pub ar: *mut CParArenas,
    pub layout: CompactLayout,
    pub radix: AtomicBool,
    pub dict_fast: AtomicBool,
    pub done: [DoneFlag; SIFT_RADIX_PARTS],
    pub merge: CSiftArena,
    pub folds: PerWorker<GroupFold>,
    pub results: PerWorker<GroupResult>,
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
pub fn fail_mem(err: &mut CSiftErr, msg: &'static core::ffi::CStr) -> bool {
    // SAFETY: `err` is a valid mutable reference and `msg` is a static C string.
    unsafe { sift_err_fill(ptr::from_mut(err).cast(), SIFT_ERR_WORK_MEM, 0, 0, msg.as_ptr()) };
    false
}
pub fn table_each(sp: &CSiftParGroupSpec, c: &CompactTable, mut f: impl FnMut(&CSiftParGroupRow) -> bool) -> bool {
    let mut r = CSiftParGroupRow::new_zeroed();
    c.groups().all(|slot| {
        pgk_slot_row(c, sp, slot, &mut r);
        f(&r)
    })
}
unsafe fn table_to_radix(sp: &CSiftParGroupSpec, tab: &CompactTable, out: &mut RadixOut) -> bool {
    out.all_or_nothing(|out| table_each(sp, tab, |r| unsafe { pgk_put(&tab.layout, sp, out, true, r) }))
}
unsafe fn spill_local(g: &CSiftParGroup, w: &mut GroupFold, err: &mut CSiftErr) -> bool {
    unsafe {
        if !table_to_radix(&g.sp, &w.local, &mut w.pa) {
            return fail_mem(err, c"parallel aggregation: the arena of a thread has no room for a batch");
        }
        w.local.clear();
        w.radix = true;
        g.radix.store(true, Ordering::Relaxed);
        true
    }
}
unsafe fn batch_room(g: &CSiftParGroup, w: &mut GroupFold, b: &CSiftParGroupBatch, err: &mut CSiftErr) -> bool {
    unsafe {
        let mut strbytes = 0usize;
        let bytes = pgk_batch_bytes(&g.sp, ptr::from_ref(b), &mut strbytes);
        if !w.radix && w.local.len() > SIFT_PAR_GROUP_LOW as usize && !spill_local(g, w, err) {
            return false;
        }
        if w.radix {
            return w.raw.has_room(bytes)
                || fail_mem(err, c"parallel aggregation: the arena of a thread has no room for a batch");
        }
        if !{ w.local.reserve(b.n.into(), u64::MAX) } {
            return fail_mem(err, c"parallel aggregation: the arena of a thread has no room for a batch");
        }
        if w.local.layout.strm {
            return w.local.reserve_bytes(strbytes)
                || fail_mem(err, c"parallel aggregation: the arena of a thread has no room for a batch");
        }
        if g.sp.strs == 0 {
            return true;
        }
        (w.local.reserve_texts((b.n * g.sp.strs.count_ones()) as usize, strbytes))
            || fail_mem(err, c"parallel aggregation: the arena of a thread has no room for a batch")
    }
}
unsafe fn scatter_words(g: &CSiftParGroup, w: &mut GroupFold, b: &CSiftParGroupBatch) -> bool {
    unsafe {
        let nk = g.sp.nk as usize;
        let nsum = g.sp.nsum as usize;
        let words = (pgk_word_rec_size(&g.sp, false) / 8) as usize;
        let cnt_hi = w.local.layout.cnt_hi;
        let n_rows = b.n as usize;
        for base in (0..n_rows).step_by(WORDS_CHUNK) {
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
                let row = base + i;
                let ok = w.raw.put(radix_part(hi), words, |rec| {
                    for col in b.key[..nk].iter().chain(&b.arg[..nsum]) {
                        rec.word(*col.add(row));
                    }
                });
                if !ok {
                    return false;
                }
            }
        }
        true
    }
}
unsafe fn fold_batch(g: &CSiftParGroup, w: &mut GroupFold, b: &CSiftParGroupBatch) -> bool {
    unsafe {
        let sp = &g.sp;
        if w.radix && sp.strs == 0 {
            return scatter_words(g, w, b);
        }
        if sp.has_knulls && sp.nk == 2 && sp.strs == 0 && sp.nsum == 4 && sp.float_sums == 1 {
            let n = b.n as usize;
            let [keys, nulls] = b.key[..2].as_chunks::<2>().0[0].map(|col| crate::guard::opt_slice(col, n));
            let args = b.arg[..4].as_chunks::<4>().0[0].map(|col| crate::guard::opt_slice(col, n));
            let nan = float_sum_nan_rule(sp.avg_sums & 1 != 0);
            let sum0 = w.local.layout.sum0;
            for (i, (&key, &null)) in keys.iter().zip(nulls).enumerate() {
                let pair = [key, null];
                let at = w.local.find(w.local.layout.key_hash(&pair), &pair);
                w.local.add_rows(at, 1);
                merge_float(&mut w.local.slot_mut(at)[sum0..], args.map(|col| col[i]), nan);
            }
            return true;
        }
        let mut r: CSiftParGroupRow = sift_pg_base::zero::FromZeros::new_zeroed();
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
                pgk_put(&w.local.layout, sp, &mut w.raw, false, &r)
            } else {
                pgk_add::<true>(&mut w.local, sp, &r, None)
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
    unsafe {
        let g = &*vg.cast::<CSiftParGroup>();

        *done = 0;
        let mut b: CSiftParGroupBatch = sift_pg_base::zero::FromZeros::new_zeroed();
        let Some(fill) = g.hooks.fill else {
            return false;
        };
        if !{ fill(g.hooks.arg, t, lo, hi, scratch, &mut b, err) } {
            let _ = take_dict_batch_hint();
            return false;
        }
        let dict_hint = take_dict_batch_hint();
        if b.n == 0 {
            return true;
        }
        let w = &mut *g.folds.own(t as usize);
        let err_r = &mut *err;
        let ok = if let Some(ref dh) = dict_hint {
            fold_dict_batch(g, w, dh, err_r)
        } else {
            batch_room(g, w, &b, err_r)
                && (fold_batch(g, w, &b) || {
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
        publish();
        ok
    }
}
pub unsafe fn deliver_table(g: &CSiftParGroup, tab: &CompactTable, out: &mut GroupResult) -> bool {
    unsafe {
        if g.sp.topk == 0 {
            return table_to_radix(&g.sp, tab, &mut out.fin);
        }
        table_each(&g.sp, tab, |r| out.best.offer(&GroupRow::new(&g.sp, r), &g.sp))
    }
}
/// A table in the arena `work`, for about `groups` groups. `None`: the arena is full.
///
/// # Safety
/// The arena is not reset while the table is used, and only this thread uses it.
pub unsafe fn tab_open(layout: CompactLayout, work: *mut CSiftArena, groups: u64) -> Option<CompactTable> {
    let cap = (groups.min(TAB_PART_MAX) * 2).max(TAB_FIRST).next_power_of_two();
    CompactTable::new(unsafe { TableMem::arena(work) }, layout, cap as usize)
}
pub unsafe extern "C" fn group_prepare(vg: *mut c_void, t: c_int, err: *mut CSiftErr) -> bool {
    unsafe {
        let g = &*vg.cast::<CSiftParGroup>();
        let w = &mut *g.folds.own(t as usize);
        let ok = !g.radix.load(Ordering::Relaxed) || w.radix || spill_local(g, w, &mut *err);
        publish();
        ok
    }
}
pub unsafe extern "C" fn group_seal(vg: *mut c_void, nparts: *mut u32, err: *mut CSiftErr) -> bool {
    sift_pg_base::ffi_catch_keep!(false, {
        unsafe {
            let g = &mut *vg.cast::<CSiftParGroup>();

            let err_r = &mut *err;
            *nparts = 0;
            match seal_dict_fast(g, err_r) {
                Ok(true) => return true,
                Ok(false) => {}
                Err(()) => return false,
            }
            if g.radix.load(Ordering::Relaxed) {
                *nparts = SIFT_RADIX_PARTS as u32;
                publish();

                return true;
            }
            let work = &raw mut (*g.ar).w[CParArenas::LEADER].work;
            let work = &mut *work;
            let mark = work.used;
            let folds = g.folds.sealed();
            let groups = folds.iter().map(|w| w.local.len()).max().unwrap_or(0);
            let ok = tab_open(g.layout, work, groups as u64).is_some_and(|mut m| {
                folds.iter().all(|w| table_each(&g.sp, &w.local, |r| pgk_add::<false>(&mut m, &g.sp, r, None)))
                    && deliver_table(g, &m, &mut *g.results.own(CParArenas::LEADER))
            });

            work.used = mark;
            ok || fail_mem(err_r, c"parallel aggregation: the arena of the merge is full")
        }
    })
}

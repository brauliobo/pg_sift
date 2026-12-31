use crate::group::table_mem::{TableBuf, TableMem};
use crate::par::group::{CSiftParGroup, CSiftParGroupHooks, GroupFold, fail_mem};
use crate::par::group_key::{CSiftParGroupRow, CSiftParGroupSpec, CSiftStrRef, float_sum_nan_rule, pgk_put};
use crate::par::radix_out::SIFT_RADIX_PARTS;
use crate::par::tseries::CSiftErr;
use core::cell::Cell;
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::acc::Acc;
use sift_abi::agg::SIFT_STR_NULL;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub const DICT_FAST_MAX_N: u32 = 65_536;
pub const DICT_SLOTS: usize = 4;
/// Immutable reference to a partition dictionary that lives for the whole parallel run.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParDictRef {
    n: u32,
    off: *const u32,
    bytes: *const u8,
}
// SAFETY: zero is an empty dictionary reference, only read once an active slot holds a valid one.
unsafe impl FromZeros for ParDictRef {}
impl ParDictRef {
    /// # Safety
    /// `off` has `n + 1` offsets into `bytes`, and both remain valid and immutable for the parallel run.
    pub(crate) const unsafe fn new(n: u32, off: *const u32, bytes: *const u8) -> Self {
        Self { n, off, bytes }
    }
    #[inline]
    const fn slots(self) -> usize {
        self.n as usize + 1
    }
    #[inline]
    fn str_ref(self, code: usize) -> CSiftStrRef {
        if code >= self.n as usize {
            CSiftStrRef { p: ptr::null(), len: SIFT_STR_NULL }
        } else {
            // SAFETY: `new` was promised `n + 1` valid offsets into `bytes`.
            unsafe {
                let offs = opt_slice(self.off, self.n as usize + 1);
                let (s0, s1) = (offs[code], offs[code + 1]);
                CSiftStrRef { p: self.bytes.add(s0 as usize), len: s1 - s0 }
            }
        }
    }
}
#[derive(Copy, Clone, Debug)]
pub struct DictBatchHint {
    dict: ParDictRef,
    n: u32,
    active: *const u64,
    dcode: *const u32,
    key_isnull: *const u8,
    fvals: *const f64,
    f_isnull: *const u8,
    has_fsum: bool,
}
struct DictBatchSlices<'a> {
    dn: usize,
    active: &'a [u64],
    dcode: &'a [u32],
    key_isnull: Option<&'a [u8]>,
    fvals: &'a [f64],
    f_isnull: Option<&'a [u8]>,
}
impl DictBatchSlices<'_> {
    #[inline]
    fn row_dict_idx(&self, r: usize) -> usize {
        if self.key_isnull.is_some_and(|kn| kn[r] != 0) { self.dn } else { (self.dcode[r] as usize).min(self.dn) }
    }
}
impl DictBatchHint {
    /// # Safety
    /// `active` has `n.div_ceil(64)` words, `dcode` has `n` entries, and `key_isnull` is null or has `n` bytes;
    /// all remain valid for the duration of the batch fold.
    pub(crate) const unsafe fn new(
        dict: ParDictRef,
        n: u32,
        active: *const u64,
        dcode: *const u32,
        key_isnull: *const u8,
    ) -> Self {
        Self { dict, n, active, dcode, key_isnull, fvals: ptr::null(), f_isnull: ptr::null(), has_fsum: false }
    }
    /// # Safety
    /// `fvals` has `self.n` entries and `f_isnull` is null or has `self.n` bytes for the duration of the batch fold.
    pub(crate) const unsafe fn with_fsum(mut self, fvals: *const f64, f_isnull: *const u8) -> Self {
        self.fvals = fvals;
        self.f_isnull = f_isnull;
        self.has_fsum = true;
        self
    }
    #[inline]
    fn slices(&self) -> DictBatchSlices<'_> {
        let n = self.n as usize;
        // SAFETY: `new` and `with_fsum` were promised valid slices for the duration of the batch fold.
        unsafe {
            DictBatchSlices {
                dn: self.dict.n as usize,
                active: opt_slice(self.active, n.div_ceil(64)),
                dcode: opt_slice(self.dcode, n),
                key_isnull: (!self.key_isnull.is_null()).then(|| opt_slice(self.key_isnull, n)),
                fvals: if self.has_fsum { opt_slice(self.fvals, n) } else { &[] },
                f_isnull: (self.has_fsum && !self.f_isnull.is_null()).then(|| opt_slice(self.f_isnull, n)),
            }
        }
    }
}
#[repr(C)]
#[derive(Debug)]
struct DictAcc {
    dict: ParDictRef,
    has_fsum: bool,
    active: bool,
    cnt: TableBuf<u64>,
    fcnt: TableBuf<u64>,
    fsum: TableBuf<f64>,
    fexact: TableBuf<Acc>,
}
// SAFETY: zero is an inactive slot with empty buffers.
unsafe impl FromZeros for DictAcc {}
impl DictAcc {
    fn open(mem: TableMem, dict: ParDictRef, has_fsum: bool) -> Option<Self> {
        let slots = dict.slots();
        let cnt = TableBuf::zeroed(mem, slots)?;
        let (fcnt, fsum) = if has_fsum {
            (TableBuf::zeroed(mem, slots)?, TableBuf::zeroed(mem, slots)?)
        } else {
            (TableBuf::new(mem), TableBuf::new(mem))
        };
        Some(Self { dict, has_fsum, active: true, cnt, fcnt, fsum, fexact: TableBuf::new(mem) })
    }
    fn promote_fexact(&mut self, mem: TableMem) -> bool {
        if !self.fexact.is_empty() {
            return true;
        }
        let Some(mut fexact) = TableBuf::zeroed(mem, self.cnt.len()) else {
            return false;
        };
        for ((&fc, &fs), dst) in self.fcnt.iter().zip(&*self.fsum).zip(&mut *fexact) {
            if fc != 0 {
                *dst = Acc::of_f64_sum(fs, fc as i64);
            }
        }
        self.fexact = fexact;
        true
    }
    #[inline]
    fn fwords(&self, code: usize) -> Acc {
        if !self.has_fsum {
            Acc::default()
        } else if !self.fexact.is_empty() {
            self.fexact[code]
        } else {
            Acc::of_f64_sum(self.fsum[code], self.fcnt[code] as i64)
        }
    }
    #[inline]
    fn for_each_row(&self, mut f: impl FnMut(&CSiftParGroupRow) -> bool) -> bool {
        for (code, &cnt) in self.cnt.iter().enumerate() {
            if cnt == 0 {
                continue;
            }
            let r = row_for_code(self.dict, code, cnt, self.has_fsum, self.fwords(code));
            if !f(&r) {
                return false;
            }
        }
        true
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct DictWorker {
    n_active: u8,
    mixed: bool,
    slots: [DictAcc; DICT_SLOTS],
}
// SAFETY: zero is a worker with no active slots.
unsafe impl FromZeros for DictWorker {}
thread_local! {
    static DICT_HINT: Cell<Option<DictBatchHint>> = const { Cell::new(None) };
}
#[inline]
pub fn set_dict_batch_hint(hint: DictBatchHint) {
    DICT_HINT.with(|c| c.set(Some(hint)));
}
#[inline]
pub fn take_dict_batch_hint() -> Option<DictBatchHint> {
    DICT_HINT.with(|c| c.replace(None))
}
fn row_for_code(dict: ParDictRef, code: usize, count: u64, has_fsum: bool, fsum: Acc) -> CSiftParGroupRow {
    let mut r: CSiftParGroupRow = FromZeros::new_zeroed();
    r.count = count;
    r.str_vals[0] = dict.str_ref(code);
    if has_fsum {
        r.sum[..4].copy_from_slice(&fsum.words());
    }
    r
}
#[inline]
fn collect_matching_accs<'a>(
    folds: &'a [GroupFold],
    u: &UniqueDict,
    accs: &mut [Option<&'a DictAcc>; 256],
) -> (usize, bool) {
    let (mut nact_w, mut any_exact) = (0usize, false);
    for wt in folds {
        for acc in &wt.dict.slots[..usize::from(wt.dict.n_active)] {
            if acc.active && acc.dict == u.dict && nact_w < accs.len() {
                accs[nact_w] = Some(acc);
                any_exact |= !acc.fexact.is_empty();
                nact_w += 1;
                break;
            }
        }
    }
    (nact_w, any_exact)
}
pub unsafe fn spill_worker_dict(sp: &CSiftParGroupSpec, w: &mut GroupFold, err: *mut CSiftErr) -> bool {
    let n_act = usize::from(w.dict.n_active);
    for si in 0..n_act {
        if !w.dict.slots[si].active {
            continue;
        }
        let (layout, pa) = (&w.local.layout, &mut w.pa);
        let ok = w.dict.slots[si].for_each_row(|r| unsafe { pgk_put(layout, sp, pa, true, r) });
        if !ok {
            return unsafe { fail_mem(err, c"parallel aggregation: the arena of a thread has no room for a batch") };
        }
        w.dict.slots[si].active = false;
    }
    w.dict.n_active = 0;
    w.dict.mixed = true;
    w.radix = true;
    true
}
pub unsafe fn fold_dict_batch(g: &CSiftParGroup, w: &mut GroupFold, dh: &DictBatchHint, err: *mut CSiftErr) -> bool {
    let dn = dh.dict.n as usize;
    let slots = dh.dict.slots();
    let mut found_slot: Option<usize> = None;
    if !w.dict.mixed {
        let n_act = usize::from(w.dict.n_active);
        for (si, acc) in w.dict.slots[..n_act].iter().enumerate() {
            if acc.active && acc.dict == dh.dict {
                found_slot = Some(si);
                break;
            }
        }
        if found_slot.is_none() && n_act < DICT_SLOTS {
            let need = slots * (if dh.has_fsum { 24 } else { 8 });
            if need <= w.state_free() / 3
                && let Some(mem) = w.state_mem()
                && let Some(acc) = DictAcc::open(mem, dh.dict, dh.has_fsum)
            {
                w.dict.slots[n_act] = acc;
                w.dict.n_active = (n_act + 1) as u8;
                found_slot = Some(n_act);
            }
        }
    }
    let batch = dh.slices();
    if let Some(si) = found_slot {
        let n_rows = dh.n as usize;
        let active = batch.active;
        let nan = float_sum_nan_rule((g.sp.avg_sums & 1) != 0);
        if !dh.has_fsum {
            let cnt_s = &mut *w.dict.slots[si].cnt;
            for (wi, &word) in active.iter().enumerate() {
                let (mut bits, base) = (word, wi * 64);
                while bits != 0 {
                    let r = base + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    cnt_s[batch.row_dict_idx(r)] += 1;
                }
            }
            return true;
        }
        let all_active = if n_rows == 0 {
            false
        } else {
            let (full, rem) = (n_rows / 64, n_rows & 63);
            let tail_ok = rem == 0 || active[full] == ((1u64 << rem) - 1);
            tail_ok && active[..full].iter().all(|&word| word == u64::MAX)
        };
        if all_active && w.dict.slots[si].fexact.is_empty() {
            let no_knull = batch.key_isnull.is_none_or(|s| s.iter().all(|&b| b == 0));
            let no_fnull = batch.f_isnull.is_none_or(|s| s.iter().all(|&b| b == 0));
            if no_knull && no_fnull {
                let (dcodes, fvals) = (batch.dcode, batch.fvals);
                let mut fallback_r: Option<usize> = None;
                {
                    let acc = &mut w.dict.slots[si];
                    for r in 0..n_rows {
                        let idx = (dcodes[r] as usize).min(dn);
                        let v = fvals[r];
                        let next = acc.fsum[idx] + v;
                        if v.is_finite() && next.is_finite() {
                            acc.cnt[idx] += 1;
                            acc.fsum[idx] = next;
                            acc.fcnt[idx] += 1;
                        } else {
                            fallback_r = Some(r);
                            break;
                        }
                    }
                }
                let Some(start_r) = fallback_r else {
                    return true;
                };
                let promoted = w.state_mem().is_some_and(|mem| w.dict.slots[si].promote_fexact(mem));
                if !promoted {
                    return unsafe { spill_and_fallback(g, w, dh, &batch, start_r / 64, start_r, err) };
                }
                let acc = &mut w.dict.slots[si];
                for r in start_r..n_rows {
                    let idx = (dcodes[r] as usize).min(dn);
                    acc.cnt[idx] += 1;
                    let src = Acc::of_f64_sum(fvals[r], 1);
                    acc.fexact[idx].fsum_merge(&src, nan);
                }
                return true;
            }
        }
        let state_mem = w.state_mem();
        for (wi, &word) in active.iter().enumerate() {
            let (mut bits, base) = (word, wi * 64);
            while bits != 0 {
                let r = base + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let idx = batch.row_dict_idx(r);
                w.dict.slots[si].cnt[idx] += 1;
                if batch.f_isnull.is_some_and(|s| s[r] != 0) {
                    continue;
                }
                let v = batch.fvals[r];
                if w.dict.slots[si].fexact.is_empty() {
                    let acc = &mut w.dict.slots[si];
                    let next = acc.fsum[idx] + v;
                    if v.is_finite() && next.is_finite() {
                        acc.fsum[idx] = next;
                        acc.fcnt[idx] += 1;
                        continue;
                    }
                    let promoted = state_mem.is_some_and(|mem| acc.promote_fexact(mem));
                    if !promoted {
                        return unsafe { spill_and_fallback(g, w, dh, &batch, wi, r, err) };
                    }
                }
                let src = Acc::of_f64_sum(v, 1);
                w.dict.slots[si].fexact[idx].fsum_merge(&src, nan);
            }
        }
        return true;
    }
    unsafe { spill_and_fallback(g, w, dh, &batch, 0, 0, err) }
}
unsafe fn spill_and_fallback(
    g: &CSiftParGroup,
    w: &mut GroupFold,
    dh: &DictBatchHint,
    batch: &DictBatchSlices<'_>,
    start_wi: usize,
    start_r: usize,
    err: *mut CSiftErr,
) -> bool {
    if w.dict.n_active > 0 && !unsafe { spill_worker_dict(&g.sp, w, err) } {
        return false;
    }
    w.dict.mixed = true;
    w.radix = true;
    g.radix.store(true, Ordering::Relaxed);
    unsafe { spill_dict_batch_from(g, w, dh, batch, start_wi, start_r, err) }
}
unsafe fn spill_dict_batch_from(
    g: &CSiftParGroup,
    w: &mut GroupFold,
    dh: &DictBatchHint,
    batch: &DictBatchSlices<'_>,
    start_wi: usize,
    start_r: usize,
    err: *mut CSiftErr,
) -> bool {
    for (wi, &word) in batch.active.iter().enumerate().skip(start_wi) {
        let (mut bits, base) = (word, wi * 64);
        while bits != 0 {
            let r = base + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if wi == start_wi && r < start_r {
                continue;
            }
            let code = batch.row_dict_idx(r);
            let fsum = if !dh.has_fsum || batch.f_isnull.is_some_and(|s| s[r] != 0) {
                Acc::default()
            } else {
                Acc::of_f64_sum(batch.fvals[r], 1)
            };
            let row = row_for_code(dh.dict, code, 1, dh.has_fsum, fsum);
            if !unsafe { pgk_put(&w.local.layout, &g.sp, &mut w.raw, false, &row) } {
                return unsafe {
                    fail_mem(err, c"parallel aggregation: the arena of a thread has no room for a batch")
                };
            }
        }
    }
    true
}
pub unsafe fn seal_dict_fast(g: &mut CSiftParGroup, err: *mut CSiftErr) -> Result<bool, ()> {
    let folds = g.folds.all_mut();
    let mut any_dict = false;
    let mut can_fast = g.sp.topk == 0;
    for wt in &*folds {
        if wt.dict.mixed || wt.local.len() > 0 {
            can_fast = false;
        }
        for p in 0..SIFT_RADIX_PARTS {
            if wt.raw.records(p) > 0 || wt.pa.records(p) > 0 {
                can_fast = false;
                break;
            }
        }
        if wt.dict.n_active > 0 {
            any_dict = true;
        }
    }
    if !any_dict {
        return Ok(false);
    }
    if can_fast {
        g.dict_fast.store(true, Ordering::Release);
        return Ok(true);
    }
    for wt in folds {
        if wt.dict.n_active > 0 && !unsafe { spill_worker_dict(&g.sp, wt, err) } {
            return Err(());
        }
    }
    g.radix.store(true, Ordering::Relaxed);
    Ok(false)
}
#[derive(Copy, Clone)]
struct UniqueDict {
    dict: ParDictRef,
    has_fsum: bool,
}
fn collect_unique_dicts(folds: &[GroupFold]) -> ([UniqueDict; 16], usize) {
    let mut out = [UniqueDict { dict: FromZeros::new_zeroed(), has_fsum: false }; 16];
    let mut nu = 0usize;
    for wt in folds {
        for acc in &wt.dict.slots[..usize::from(wt.dict.n_active)] {
            if !acc.active {
                continue;
            }
            let exists = out[..nu].iter().any(|u| u.dict == acc.dict);
            if !exists && nu < out.len() {
                out[nu] = UniqueDict { dict: acc.dict, has_fsum: acc.has_fsum };
                nu += 1;
            }
        }
    }
    (out, nu)
}
pub fn dict_fast_records(folds: &[GroupFold]) -> u64 {
    let (dicts, nu) = collect_unique_dicts(folds);
    let mut total = 0u64;
    for u in &dicts[..nu] {
        let slots = u.dict.slots();
        let mut accs = [None; 256];
        let (nact_w, _) = collect_matching_accs(folds, u, &mut accs);
        for code in 0..slots {
            let any = accs[..nact_w].iter().flatten().any(|acc| acc.cnt[code] != 0);
            total += u64::from(any);
        }
    }
    total
}
pub unsafe fn finish_dict_fast(sp: &CSiftParGroupSpec, hooks: &CSiftParGroupHooks, folds: &[GroupFold]) {
    let Some(emit) = hooks.emit else {
        return;
    };
    let (dicts, nu) = collect_unique_dicts(folds);
    let nan = float_sum_nan_rule((sp.avg_sums & 1) != 0);
    let mut row: CSiftParGroupRow = FromZeros::new_zeroed();
    for u in &dicts[..nu] {
        let mut accs = [None; 256];
        let (nact_w, any_exact) = collect_matching_accs(folds, u, &mut accs);
        if nact_w == 0 {
            continue;
        }
        let slots = u.dict.slots();
        for code in 0..slots {
            let count: u64 = accs[..nact_w].iter().flatten().map(|acc| acc.cnt[code]).sum();
            if count == 0 {
                continue;
            }
            let fsum = if !u.has_fsum {
                Acc::default()
            } else if !any_exact {
                let (mut fcnt, mut fsum, mut ok) = (0u64, 0.0f64, true);
                for acc in accs[..nact_w].iter().flatten() {
                    let wc = acc.fcnt[code];
                    if wc != 0 {
                        let ws = acc.fsum[code];
                        let next = fsum + ws;
                        if !next.is_finite() {
                            ok = false;
                            break;
                        }
                        fsum = next;
                        fcnt += wc;
                    }
                }
                if ok {
                    Acc::of_f64_sum(fsum, fcnt as i64)
                } else {
                    let mut merged = Acc::default();
                    for acc in accs[..nact_w].iter().flatten() {
                        let wc = acc.fcnt[code];
                        if wc != 0 {
                            let wsrc = Acc::of_f64_sum(acc.fsum[code], wc as i64);
                            merged.fsum_merge(&wsrc, nan);
                        }
                    }
                    merged
                }
            } else {
                let mut merged = Acc::default();
                for acc in accs[..nact_w].iter().flatten() {
                    let wsrc = acc.fwords(code);
                    if wsrc.n != 0 {
                        merged.fsum_merge(&wsrc, nan);
                    }
                }
                merged
            };
            row.count = count;
            row.str_vals[0] = u.dict.str_ref(code);
            if u.has_fsum {
                row.sum[..4].copy_from_slice(&fsum.words());
            }
            unsafe { emit(hooks.arg, 0, &row) };
        }
    }
}
pub unsafe fn drain_worker_dict(hooks: &CSiftParGroupHooks, wt: &GroupFold, t: c_int) {
    let Some(emit) = hooks.emit else {
        return;
    };
    for acc in &wt.dict.slots[..usize::from(wt.dict.n_active)] {
        if !acc.active {
            continue;
        }
        acc.for_each_row(|row| {
            unsafe { emit(hooks.arg, t, row) };
            true
        });
    }
}

use crate::abi::agg::CSiftParArenas;
use crate::abi::par::SIFT_PAR_RING;
use crate::abi::pg_leaves::c_try;
use crate::abi::win_topn::CSiftParCfg;
use crate::c::sift_host_limit_get;
use crate::group::cmp::{ArenaText, CSiftArena};
use crate::host::sift_par_run;
use crate::par::derive::CSiftStrRef;
use crate::par::distinct::SIFT_ERR_WORK_MEM;
use crate::par::group::{SIFT_ARENA_ALIGN, SIFT_ERR_INVALID_PARAM};
use crate::par::group_p2::{init_per_worker, kept_rows_in};
use crate::par::tseries::CSiftErr;
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::AtomicU64;
use sift_abi::HostRel;
use sift_abi::agg::SIFT_STR_NULL;
use sift_abi::handles::SiftParArenas;
use sift_agg_exec::par::kept_rows::{KeptRows, Row, RowOrder, Shape, merge};
use sift_host::SiftError;
use sift_pg_base::per_worker::PerWorker;
use sift_pg_core::sys::runtime::shm_par::{sift_bound_key_i64, sift_bound_load, sift_bound_raise, sift_err_fill};
pub const SIFT_PAR_ROWS_MAX_KEYS: usize = 12;
use crate::consts::SIFT_PAR_ROWS_K_MAX;
const STR_BYTES_MAX: usize = 64 << 10;
type FillFn = unsafe fn(
    arg: *mut c_void,
    t: c_int,
    lo: u32,
    hi: u32,
    scratch: *mut CSiftArena,
    batch: *mut CSiftParRowsBatch,
    err: *mut CSiftErr,
) -> bool;
type EmitFn = unsafe fn(arg: *mut c_void, row: *const CSiftParRowsRow);
pub(crate) unsafe fn par_run_ring<T>(
    nthreads: u32,
    ring_slots: u32,
    ops: &CSiftParOps,
    ctx: *mut T,
    arenas: *mut SiftParArenas,
    rel: *mut HostRel,
) -> Result<bool, SiftError> {
    let cfg = CSiftParCfg { mode: SIFT_PAR_RING, nthreads, items: 0, ring_slots };
    unsafe { c_try(|| sift_par_run((&raw const cfg).cast(), ptr::from_ref(ops).cast(), ctx.cast(), arenas, rel)) }
}
/// C-ABI mirror of `SiftParRowsSpec` (`src/agg/par/ffi.h`, size 40).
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
/// C-ABI mirror of `SiftParRowsHooks` (`src/agg/par/ffi.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParRowsHooks {
    pub fill: Option<FillFn>,
    pub emit: Option<EmitFn>,
    pub arg: *mut c_void,
}
/// C-ABI mirror of `SiftParRowsBatch` (`src/agg/par/ffi.h`, size 304).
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
/// C-ABI mirror of `SiftParRowsRow` (`src/agg/par/ffi.h`, size 312).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParRowsRow {
    pub tid: u64,
    pub key: [i64; SIFT_PAR_ROWS_MAX_KEYS],
    pub str_vals: [CSiftStrRef; SIFT_PAR_ROWS_MAX_KEYS],
    pub isnull: [bool; SIFT_PAR_ROWS_MAX_KEYS],
}
/// C-ABI mirror of `SiftParOps` (`src/core/scan_types.h`, size 88).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParOps {
    pub feed_slot: *const c_void,
    pub release_slot: *const c_void,
    pub may_feed: *const c_void,
    pub release_emits: bool,
    pub _pad: [u8; 7],
    pub fallback_item: *const c_void,
    pub phase1:
        Option<unsafe extern "C" fn(*mut c_void, c_int, u32, u32, *mut CSiftArena, *mut u32, *mut CSiftErr) -> bool>,
    pub prepare: Option<unsafe extern "C" fn(*mut c_void, c_int, *mut CSiftErr) -> bool>,
    pub seal: Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut CSiftErr) -> bool>,
    pub phase2: Option<unsafe extern "C" fn(*mut c_void, c_int, u32, *mut CSiftArena, *mut CSiftErr) -> bool>,
    pub finish: Option<unsafe extern "C" fn(*mut c_void)>,
    pub overflow_drain: Option<unsafe extern "C" fn(*mut c_void, *const c_void, u32)>,
}
unsafe impl Sync for CSiftParOps {}
#[repr(C)]
struct CSiftParRows {
    sp: CSiftParRowsSpec,
    hooks: CSiftParRowsHooks,
    ar: *mut CSiftParArenas,
    bound: AtomicU64,
    merge: CSiftArena,
    best: PerWorker<KeptRows<'static, ArenaText>>,
}
impl RowOrder for CSiftParRowsSpec {
    fn better<A: Row, B: Row>(&self, a: &A, b: &B) -> bool {
        let nkeys = usize::from(self.nkeys);
        let (anulls, bnulls) = (a.word(nkeys), b.word(nkeys));
        for j in 0..nkeys {
            let (na, nb) = ((anulls >> j) & 1 != 0, (bnulls >> j) & 1 != 0);
            if na != nb {
                return na == self.nulls_first[j];
            }
            let ord = match (na, self.is_str[j]) {
                (true, _) => Ordering::Equal,
                (false, true) => a.text(j).cmp(&b.text(j)),
                (false, false) => (a.word(j) as i64).cmp(&(b.word(j) as i64)),
            };
            if ord.is_ne() {
                return if self.desc[j] { ord.is_gt() } else { ord.is_lt() };
            }
        }
        a.id() < b.id()
    }
}
/// A row of a batch that is offered to the best: its tid, its keys and then the bits of the null keys.
struct BatchRow<'b> {
    tid: u64,
    words: [u64; SIFT_PAR_ROWS_MAX_KEYS + 1],
    texts: [Option<&'b [u8]>; SIFT_PAR_ROWS_MAX_KEYS],
}
impl<'b> BatchRow<'b> {
    unsafe fn read(sp: &CSiftParRowsSpec, b: &'b CSiftParRowsBatch, i: usize) -> Self {
        let mut row = Self {
            tid: unsafe { *b.tid.add(i) },
            words: [0; SIFT_PAR_ROWS_MAX_KEYS + 1],
            texts: [None; SIFT_PAR_ROWS_MAX_KEYS],
        };
        let nkeys = usize::from(sp.nkeys);
        for j in 0..nkeys {
            let is_null = unsafe {
                if sp.is_str[j] {
                    let text = *b.str_vals[j].add(i);
                    row.texts[j] =
                        (text.len != SIFT_STR_NULL).then(|| crate::guard::opt_slice(text.p, text.len as usize));
                    row.texts[j].is_none()
                } else {
                    row.words[j] = *b.key[j].add(i) as u64;
                    !b.isnull[j].is_null() && *b.isnull[j].add(i) != 0
                }
            };
            row.words[nkeys] |= u64::from(is_null) << j;
        }
        row
    }
}
impl Row for BatchRow<'_> {
    fn id(&self) -> u64 {
        self.tid
    }
    fn word(&self, i: usize) -> u64 {
        self.words[i]
    }
    fn text(&self, i: usize) -> Option<&[u8]> {
        self.texts[i]
    }
}
#[inline]
fn beaten(sp: &CSiftParRowsSpec, bound: u64, b: &CSiftParRowsBatch, i: usize) -> bool {
    if sp.is_str[0] || bound == 0 {
        return false;
    }
    if !b.isnull[0].is_null() && unsafe { *b.isnull[0].add(i) } != 0 {
        return !sp.nulls_first[0];
    }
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
    sift_pg_base::ffi_catch_keep!(false, {
        unsafe {
            let r = &*vr.cast::<CSiftParRows>();

            *done = 0;
            let best = &mut *r.best.own(t as usize);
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
            if !{ fill(r.hooks.arg, t, lo, hi, scratch, &mut b, err) } {
                return false;
            }
            let bound = sift_bound_load(r.bound.as_ptr().cast());
            for i in 0..(b.n as usize) {
                if beaten(&r.sp, bound, &b, i) {
                    continue;
                }
                if !best.offer(&BatchRow::read(&r.sp, &b, i), &r.sp) {
                    sift_err_fill(
                        err.cast(),
                        SIFT_ERR_WORK_MEM,
                        0,
                        0,
                        c"parallel Top-N: the arena of the K best has no room for the text keys".as_ptr(),
                    );

                    return false;
                }
            }
            if let Some(worst) = best.worst().filter(|_| !r.sp.is_str[0]) {
                if worst.word(r.sp.nkeys.into()) & 1 == 0 {
                    sift_bound_raise(r.bound.as_ptr().cast(), sift_bound_key_i64(worst.word(0) as i64, r.sp.desc[0]));
                }
            }
            true
        }
    })
}
unsafe extern "C" fn rows_finish(vr: *mut c_void) {
    sift_pg_base::ffi_catch_keep!((), {
        unsafe {
            let r = &mut *vr.cast::<CSiftParRows>();
            let Some(emit) = r.hooks.emit else {
                return;
            };
            let kept = r.best.sealed();
            let Some(order) = r.merge.slice::<u64>(kept.len() * usize::from(r.sp.k)) else {
                return;
            };
            let nkeys = usize::from(r.sp.nkeys);
            for (t, slot) in merge(kept.len(), |t| &kept[t], &r.sp, order) {
                let best = kept[t].row(slot);
                let mut row = CSiftParRowsRow {
                    tid: best.id(),
                    key: [0; SIFT_PAR_ROWS_MAX_KEYS],
                    str_vals: [CSiftStrRef { p: ptr::null(), len: 0 }; SIFT_PAR_ROWS_MAX_KEYS],
                    isnull: [false; SIFT_PAR_ROWS_MAX_KEYS],
                };
                for j in 0..nkeys {
                    row.isnull[j] = (best.word(nkeys) >> j) & 1 != 0;
                    if r.sp.is_str[j] {
                        row.str_vals[j] = CSiftStrRef::of(best.text(j));
                    } else {
                        row.key[j] = best.word(j) as i64;
                    }
                }

                emit(r.hooks.arg, &row);
            }
        }
    })
}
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
pub unsafe fn sift_par_rows_excludes(r_raw: *const c_void, min: i64, max: i64, has_null: bool) -> bool {
    unsafe {
        let r = &*r_raw.cast::<CSiftParRows>();
        let bound = sift_bound_load(r.bound.as_ptr().cast());
        if r.sp.is_str[0] || bound == 0 || (has_null && r.sp.nulls_first[0]) {
            return false;
        }
        let best = if r.sp.desc[0] { max } else { min };
        sift_bound_key_i64(best, r.sp.desc[0]) < bound
    }
}
pub unsafe extern "C" fn sift_par_rows_create(
    ar_raw: *mut sift_abi::handles::SiftParArenas,
    spec: *const CSiftParRowsSpec,
    hooks: *const CSiftParRowsHooks,
    err: *mut CSiftErr,
) -> *mut sift_abi::handles::SiftParRows {
    unsafe {
        let ar = ar_raw.cast::<CSiftParArenas>();
        let (sp, arenas) = (&*spec, &mut *ar);
        let nw = arenas.n as usize;
        let boot = &mut arenas.w[crate::abi::agg::CSiftParArenas::LEADER].state;
        let max_keys = sift_host_limit_get(c"par_rows_keys".as_ptr(), SIFT_PAR_ROWS_MAX_KEYS as i64);
        let max_k = sift_host_limit_get(c"par_rows_k".as_ptr(), SIFT_PAR_ROWS_K_MAX as i64);
        if sp.nkeys < 1 || i64::from(sp.nkeys) > max_keys || sp.k < 1 || i64::from(sp.k) > max_k {
            sift_err_fill(err.cast(), SIFT_ERR_INVALID_PARAM, 0, 0, c"parallel Top-N: the sort columns or K".as_ptr());

            return ptr::null_mut();
        }
        let merge_bytes = nw * usize::from(sp.k) * size_of::<u64>();
        let r_ptr = boot.alloc(size_of::<CSiftParRows>(), SIFT_ARENA_ALIGN, true).cast::<CSiftParRows>();
        let merge = boot.alloc(merge_bytes, SIFT_ARENA_ALIGN, false).cast::<u8>();
        let nkeys = usize::from(sp.nkeys);
        let has_text = sp.is_str[..nkeys].contains(&true);
        let shape = Shape { k: sp.k.into(), words: nkeys + 1, texts: if has_text { nkeys } else { 0 } };
        let best = init_per_worker(boot, nw, |t| {
            let work = &mut (*ar).w[t].work;
            let text = if has_text { (STR_BYTES_MAX * shape.k).min(work.cap / 2) } else { 0 };
            kept_rows_in(work, shape, text)
        });
        let (false, false, Some(best)) = (r_ptr.is_null(), merge.is_null(), best) else {
            sift_err_fill(
                err.cast(),
                SIFT_ERR_WORK_MEM,
                0,
                0,
                c"parallel Top-N: an arena is too small for the state and its K best".as_ptr(),
            );

            return ptr::null_mut();
        };
        r_ptr.write(CSiftParRows {
            sp: *sp,
            hooks: *hooks,
            ar,
            bound: AtomicU64::new(0),
            merge: CSiftArena { base: merge, cap: merge_bytes, used: 0, high_water: 0 },
            best,
        });
        r_ptr.cast()
    }
}

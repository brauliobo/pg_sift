use super::super::absorb_rt::sift_pg_f2_store_open;
use super::super::cur_twohop::{RANGE_RESUME, WATERMARK};
use super::super::open::cuts_as_declared;
use super::super::pg_leaf::{sift_host_current_mcxt, sift_pg_mcxt_create};
use super::super::scan_storage::base_readiness;
use super::super::slot_abi::{CPlanSnapshot, sift_pg_w5a_in_xact_xid};
use super::*;
use crate::c::sift_host_alloc;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC};
use crate::f2::cube::pairmap::sift_rs_f2a_spm_free;
use crate::f2::cube::route_api::object::sift_scope_meta_close;
use crate::scope::store::cfg::api::sift_f2s_cfg;
use crate::scope::store::cfg::maps::sift_f2s_supported;
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull};
use crate::scope::store::ckpt_diff_rt::checkpoint_diff;
use crate::scope::store::ckpt_diff_rt::{CCkptDiff, free_checkpoint};
use crate::scope::store::cow::api::sift_f2_scope_open_ref;
use crate::scope::store::pg::pg_try_copy;
use crate::scope::store::pg::probe::input_locks::InputLocks;
use crate::scope::store::pg::{
    pair_snapshot, sift_pg_w5b_mcxt_reg_cb, sift_pg_w5b_rel_is_scope_am, sift_pg_w5b_scope_changed,
};
use crate::scope::store::refresh::budget::CSiftScopeRefreshBudget;
use crate::scope::store::types::sift_pg_rel_locator_copy;
use core::cell::Cell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, SiftStatus};
use sift_f2_scope_store::cur_bridge_alg::{PairSnapshot, delta_journal_answers};
use sift_f2_scope_store::cur_twohop_exec::journal_stamps_from_meta;
use sift_pg_base::pg::RegisteredSnap;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::zero::FromZeros;
#[derive(Default)]
pub(crate) struct JournalRead {
    pub changed: SiftConnKeysC,
    pub edits: *mut SiftScopePairMapC,
    pub fallback: Option<&'static core::ffi::CStr>,
    why: i32,
    nraw: u32,
}

impl JournalRead {
    pub fn known(&self) -> bool {
        self.why == SIFT_CONN_OK
    }
    fn current(&self) -> bool {
        self.known() && self.changed.n == 0
    }
}

struct PairDelta {
    cx: *mut sift_abi::HostMemCtx,
    locator: CRelFileLocator,
    ord: i32,
    gen_id: u64,
    stamp: JournalStamps,
    xmin: u32,
    xmax: u32,
    curcid: u32,
    xcnt: u32,
    subxcnt: i32,
    suboverflowed: bool,
    xip: *mut u32,
    subxip: *mut u32,
    journal_cx: *mut sift_abi::HostMemCtx,
    cap: u32,
    read: JournalRead,
    ckpt: CCkptDiff,
}
sift_pg_base::pg_backend_local! {
    static PARKED: Cell<*mut PairDelta> = const { Cell::new(ptr::null_mut()) };
}
pub(super) unsafe extern "C" fn delta_forget(arg: *mut c_void) {
    PARKED.with(|p| {
        if p.get().cast() == arg {
            p.set(ptr::null_mut());
        }
    });
}
impl PairDelta {
    fn snapshot(&self) -> PairSnapshot<'_> {
        // SAFETY: both copies live in the same transaction context as the delta.
        unsafe {
            PairSnapshot {
                xmin: self.xmin,
                xmax: self.xmax,
                curcid: self.curcid,
                suboverflowed: self.suboverflowed,
                subxcnt: self.subxcnt,
                xip: opt_slice(self.xip, self.xcnt as usize),
                subxip: opt_slice(self.subxip, self.subxcnt.max(0) as usize),
            }
        }
    }
}

impl PairJournal<'_> {
    fn delta(&self) -> *mut PairDelta {
        unsafe {
            let (rel, ord, m) = (self.rel.as_ptr(), self.ord, self.meta);
            let d_ptr = PARKED.with(|p| p.get());
            let mg = meta_part_gen(m);
            if d_ptr.is_null() || mg == 0 {
                return ptr::null_mut();
            }
            let (d, mut loc) = (&*d_ptr, CRelFileLocator::default());
            sift_pg_rel_locator_copy(rel, &mut loc);
            if d.gen_id != mg || d.ord != ord || d.locator != loc {
                return ptr::null_mut();
            }
            if d.snapshot() == pair_snapshot(self.snap) { d_ptr } else { ptr::null_mut() }
        }
    }
    fn park(&self) -> *mut PairDelta {
        unsafe {
            let rel = self.rel.as_ptr();
            let cur = self.delta();
            if !cur.is_null() {
                return cur;
            }
            let prev = PARKED.with(|p| p.get());
            if !prev.is_null() {
                let prev = &mut *prev;
                {
                    if !prev.ckpt.cx.is_null() {
                        free_checkpoint(&mut prev.ckpt);
                    }
                    sift_pg_base::pg::mcxt::pg_mcxt_delete((prev.cx).cast());
                }
            }
            let mg = meta_part_gen(self.meta);
            if mg == 0 {
                return ptr::null_mut();
            }
            let mut cx = ptr::null_mut();
            let mut d_ptr: *mut PairDelta = ptr::null_mut();
            let view = pair_snapshot(self.snap);
            crate::pg_result(rel, || -> Result<(), sift_host::SiftError> {
                sift_pg_base::guard::call_host(|eb| {
                    sift_pg_mcxt_create(
                        sift_pg_base::pg::context(sift_pg_w5b_top_xact_cx()),
                        c"sift scope pair delta".as_ptr(),
                        false,
                        &mut cx,
                        eb,
                    )
                })?;
                let alloc_in = |sz: usize, zero: bool| -> Result<*mut u8, sift_host::SiftError> {
                    let mut p = ptr::null_mut();
                    sift_pg_base::guard::call_host(|eb| {
                        p = sift_host_alloc(cx, ptr::null_mut(), sz, 0, zero, eb);
                        if p.is_null() { SiftStatus::ErrOom } else { SiftStatus::Ok }
                    })?;
                    Ok(p)
                };
                d_ptr = alloc_in(size_of::<PairDelta>(), true)?.cast();
                let copy_ids = |ids: &[u32]| -> Result<*mut u32, sift_host::SiftError> {
                    if ids.is_empty() {
                        return Ok(ptr::null_mut());
                    }
                    let dst = alloc_in(core::mem::size_of_val(ids), false)?.cast();
                    sift_pg_base::guard::copy_opt(ids.as_ptr(), dst, ids.len());
                    Ok(dst)
                };
                let d = &mut *d_ptr;
                d.cx = cx;
                sift_pg_rel_locator_copy(rel, &mut d.locator);
                d.ord = self.ord;
                d.gen_id = mg;
                d.xmin = view.xmin;
                d.xmax = view.xmax;
                d.curcid = view.curcid;
                d.xcnt = view.xip.len() as u32;
                d.subxcnt = view.subxcnt;
                d.suboverflowed = view.suboverflowed;
                d.xip = copy_ids(view.xip)?;
                d.subxip = copy_ids(view.subxip)?;
                d.stamp = self.stamps();
                sift_pg_w5b_mcxt_reg_cb(cx, delta_forget, d_ptr.cast())
            });
            PARKED.with(|p| p.set(d_ptr));
            d_ptr
        }
    }
    fn read(&self, cap: u32, allow_write: bool) -> JournalRead {
        unsafe {
            let mut changed = SiftConnKeysC::default();
            let why = self.changes(cap, &[], None, &mut changed);
            let mut read = JournalRead { why, nraw: changed.n, changed, ..Default::default() };
            let rel = self.rel.as_ptr();
            if !read.known() || read.nraw == 0 || !sift_pg_w5b_rel_is_scope_am(rel) {
                return read;
            }
            match self.changed_pairs(&mut read.changed, allow_write) {
                Ok(edits) => read.edits = edits,
                Err(reason) => {
                    #[cfg(feature = "testing")]
                    debug1_str(&format!("scope pair edit fallback: reason={}", reason.to_string_lossy()));
                    read.fallback = Some(reason);
                    return read;
                }
            }
            let mg = meta_part_gen(self.meta);
            if !read.edits.is_null() && read.changed.n == 0 && mg != 0 && !sift_pg_w5a_in_xact_xid() {
                let mut st = JournalStamps::default();
                let mut tw = 0i32;
                crate::pg_result(rel, || {
                    sift_pg_w5b_scope_take(
                        &*rel,
                        self.ord,
                        sift_pg_base::pg::held(self.snap.as_ptr()),
                        &mut st,
                        &mut tw,
                    )
                });
                if tw == SIFT_CONN_OK {
                    let mut loc = CRelFileLocator::default();
                    sift_pg_rel_locator_copy(rel, &mut loc);
                    WATERMARK.with(|w| w.borrow_mut().update(loc, mg, st));
                }
            }
            read
        }
    }
    pub(crate) fn refresh_edits(&self, cap: u32, allow_write: bool) -> (JournalRead, bool) {
        let ahead = self.watermark_ahead();
        unsafe {
            if let Some(d) = self.delta().as_mut() {
                if !d.journal_cx.is_null()
                    && self.stamps() == d.stamp
                    && delta_journal_answers(d.read.known(), d.read.why == SIFT_CONN_OVERFLOW, d.read.nraw, d.cap, cap)
                {
                    sift_pg_w5b_mcxt_reparent(
                        sift_pg_base::pg::context(d.journal_cx),
                        sift_pg_base::pg::context(sift_host_current_mcxt()),
                    );
                    d.journal_cx = ptr::null_mut();
                    let lagged = ahead || d.read.nraw > 0;
                    return (core::mem::take(&mut d.read), lagged);
                }
            }
        }
        let read = self.read(cap, allow_write);
        let lagged = ahead || read.nraw > 0;
        (read, lagged)
    }
    pub(crate) fn current(&self, for_refresh: bool) -> (bool, bool) {
        unsafe {
            let rel = self.rel.as_ptr();
            let cap = if for_refresh {
                CSiftScopeRefreshBudget::default().member_cap()
            } else {
                SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS
            };
            let wm_ahead = self.watermark_ahead();
            let d_ptr = if for_refresh { self.park() } else { ptr::null_mut() };
            let mut _mcxt = None;
            if !d_ptr.is_null() {
                let d = &mut *d_ptr;
                if !d.journal_cx.is_null() {
                    sift_pg_base::pg::mcxt::pg_mcxt_delete((d.journal_cx).cast());
                }
                pg_rs_call(rel, |eb| {
                    sift_pg_mcxt_create(
                        sift_pg_base::pg::context(d.cx),
                        c"sift scope pair delta journal".as_ptr(),
                        false,
                        &mut d.journal_cx,
                        eb,
                    )
                });
                _mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(d.journal_cx));
            }
            let mut read = self.read(cap, for_refresh);
            drop(_mcxt);
            let outcome = (read.current(), wm_ahead || read.nraw > 0);
            if let Some(d) = d_ptr.as_mut() {
                d.cap = cap;
                d.read = read;
            } else {
                if !read.edits.is_null() {
                    let _ = sift_rs_f2a_spm_free(read.edits);
                }
                sift_conn_keys_free(&mut read.changed);
            }
            outcome
        }
    }
    pub(crate) fn checkpoint_changed(&self, heap: &HostRel, cfg: &CScopeCfgFull, park: bool) -> bool {
        unsafe {
            let d_ptr =
                if park && self.meta.hdr.flags & SIFT_SMETA_CODED_MEM == 0 { self.park() } else { ptr::null_mut() };
            let diff = crate::pg_result_val(self.rel.as_ptr().cast::<sift_abi::HostRel>().as_ref(), || {
                checkpoint_diff(heap, self.rel, cfg, self.snap, self.meta, !d_ptr.is_null())
            });
            let changed = diff.as_ref().is_none_or(|diff| diff.n > 0);
            if let Some(d) = d_ptr.as_mut() {
                if !d.ckpt.cx.is_null() {
                    free_checkpoint(&mut d.ckpt);
                }
                if let Some(diff) = diff {
                    sift_pg_w5b_mcxt_reparent(sift_pg_base::pg::context(diff.cx), sift_pg_base::pg::context(d.cx));
                    d.ckpt = diff;
                }
            } else if let Some(mut diff) = diff {
                free_checkpoint(&mut diff);
            }
            changed
        }
    }
    pub(crate) fn checkpoint_changes(
        &self,
        heap: &HostRel,
        cfg: &CScopeCfgFull,
    ) -> Result<Option<CCkptDiff>, sift_host::SiftError> {
        unsafe {
            if self.meta.hdr.flags & SIFT_SMETA_CODED_MEM == 0
                && let Some(d) = self.delta().as_mut()
                && !d.ckpt.cx.is_null()
            {
                sift_pg_w5b_mcxt_reparent(
                    sift_pg_base::pg::context(d.ckpt.cx),
                    sift_pg_base::pg::context(sift_host_current_mcxt()),
                );
                return Ok(Some(core::mem::replace(&mut d.ckpt, FromZeros::new_zeroed())));
            }
        }
        checkpoint_diff(heap, self.rel, cfg, self.snap, self.meta, true)
    }
}
pub(crate) fn record_range_resume(owner: &HostRel, ord: i32, part_gen: u64, after_member: i64, snap: &HostSnap) {
    unsafe {
        let mut st = JournalStamps::default();
        let mut why = -1i32;
        let ok = part_gen != 0 && after_member < i64::MAX && {
            crate::pg_result(owner.as_ptr(), || {
                sift_pg_w5b_scope_take(&*owner.as_ptr(), ord, &*snap.as_ptr(), &mut st, &mut why)
            });
            why == SIFT_CONN_OK
        };
        let mut loc = CRelFileLocator::default();
        sift_pg_rel_locator_copy(owner.as_ptr(), &mut loc);
        RANGE_RESUME.with(|r| r.borrow_mut().record(loc, ord, part_gen, after_member, ok.then_some(st)));
    }
}
pub(crate) fn clear_range_resume(owner: &HostRel, ord: i32) {
    let mut loc = CRelFileLocator::default();
    unsafe { sift_pg_rel_locator_copy(owner.as_ptr(), &mut loc) };
    RANGE_RESUME.with(|r| r.borrow_mut().clear(loc, ord));
}
impl PairJournal<'_> {
    pub(crate) fn resume_start(&self) -> Result<Option<i64>, sift_host::SiftError> {
        unsafe {
            let (owner, ord, snap) = (self.rel.as_ptr(), self.ord, self.snap.as_ptr());
            let mut loc = CRelFileLocator::default();
            sift_pg_rel_locator_copy(owner, &mut loc);
            let generation = meta_part_gen(self.meta);
            let Some((start, st)) = RANGE_RESUME.with(|r| r.borrow().match_start(loc, ord, generation)) else {
                return Ok(None);
            };
            let mut probe = SiftConnKeysC::default();
            let mut why = 0;
            sift_pg_w5b_scope_changed(
                &*owner,
                ord,
                st.as_flattened().as_ptr(),
                &*snap,
                1,
                ptr::null(),
                0,
                ptr::null_mut(),
                &mut probe,
                &mut why,
            )?;
            let unchanged = why == SIFT_CONN_OK && probe.n == 0;
            sift_conn_keys_free(&mut probe);
            if !unchanged {
                RANGE_RESUME.with(|r| r.borrow_mut().invalidate());
            }
            Ok(unchanged.then_some(start))
        }
    }
}
pub(crate) use super::super::open::schema_matches_store as sift_f2s_schema_matches;
pub unsafe fn sift_f2s_fresh_snapshot() -> *mut sift_abi::HostSnap {
    let snap = unsafe { crate::pg_result_val(None, || Ok(RegisteredSnap::fresh()?)) };
    snap.map_or(ptr::null_mut(), RegisteredSnap::into_raw)
}
pub unsafe extern "C" fn sift_f2_scope_current(rel: *mut HostRel, ord: i32) -> bool {
    unsafe {
        let Some(snap) =
            crate::pg_result_val(rel.cast::<sift_abi::HostRel>().as_ref(), || Ok(RegisteredSnap::fresh()?))
        else {
            return false;
        };
        let snap = snap.as_ptr();
        let mut store_raw = ptr::null_mut();
        crate::pg_result(rel, || sift_pg_f2_store_open(rel.cast::<sift_abi::HostRel>().as_ref(), &mut store_raw));
        let store = store_raw.cast::<CF2Store>();
        let mut ok = false;
        crate::pg_try_fn(rel, || {
            sift_pg_w4_horizon_begin(rel)?;
            if sift_f2s_supported(&*store_raw.cast(), ord) {
                let mut plan_raw = ptr::null();
                let s2 = sift_pg_w4_plan_cache_get(rel.cast::<sift_abi::HostRel>().as_ref(), &mut plan_raw);
                if s2.is_err() {
                    sift_pg_w4_horizon_end(rel);
                    return s2;
                }
                let sref = sift_pg_w4_scope_ref(plan_raw, ord);
                if !sref.is_null() {
                    let mut cfg = CScopeCfgFull::default();
                    let mut m: SiftScopeMetaC = FromZeros::new_zeroed();
                    sift_f2s_cfg(&*rel, &*store_raw, ord, (&raw mut cfg).cast());
                    sift_f2_scope_open_ref(&*rel, &*sref, (&raw mut m).cast(), SIFT_SMETA_OPEN_LAZY_TOPK);
                    ok = sift_f2s_schema_matches(&*store, &m)
                        && cuts_as_declared(&cfg, &*store, &m)
                        && parts_match(&*rel, &*plan_raw.cast::<CPlanSnapshot>(), &m, &*snap, false)
                        && sift_f2s_pairs_unchanged(rel, ord, &m, snap);
                    sift_scope_meta_close(&mut m);
                }
            }
            sift_pg_w4_horizon_end(rel);
            Ok(())
        });
        ok
    }
}
/// Locks the inputs of a stored summary without waiting, `false` when one is busy. `locks` keeps them until
/// [`sift_f2s_scope_tables_unlock`].
///
/// # Safety
/// The relation is an index with a stored aggregate or scope summary on the table.
pub(crate) unsafe fn sift_derived_lock_inputs(heap: &HostRel, index: &HostRel, locks: &mut *mut c_void) -> bool {
    // SAFETY: the caller answers for the relations.
    *locks = unsafe {
        crate::pg_result_val(Some(index), || {
            let held = InputLocks::of_derived(&*heap.as_ptr(), &*index.as_ptr())?;
            Ok(held.map_or(ptr::null_mut(), |held| Box::into_raw(Box::new(held)).cast()))
        })
    };
    !locks.is_null()
}
/// # Safety
/// The locks are null or those of one call of [`sift_derived_lock_inputs`], and nothing uses them after this.
pub(crate) unsafe fn sift_f2s_scope_tables_unlock(locks: &mut InputLocks) {
    // SAFETY: the caller gives the locks back once.
    drop(unsafe { sift_pg_base::guard::take_raw_box(locks) });
}
pub unsafe extern "C" fn sift_f2_scope_current_nowait(rel: *mut HostRel, ord: i32, current: *mut bool) -> bool {
    unsafe {
        crate::pg_result_val(rel.cast::<sift_abi::HostRel>().as_ref(), || {
            let Some(_locks) = InputLocks::of_scope(&*rel, ord)? else {
                return Ok(false);
            };
            *current = pg_try_copy(|| sift_f2_scope_current(rel, ord))?;
            Ok(true)
        })
    }
}
pub unsafe extern "C" fn sift_f2s_readiness(rel: *mut HostRel, snap: *mut sift_abi::HostSnap) -> i32 {
    unsafe { crate::pg_result_val(rel.cast::<sift_abi::HostRel>().as_ref(), || base_readiness(rel, snap)) }
}
impl PairJournal<'_> {
    fn watermark_ahead(&self) -> bool {
        unsafe {
            let rel = self.rel.as_ptr();
            let mut loc = CRelFileLocator::default();
            sift_pg_rel_locator_copy(rel, &mut loc);
            let mg = meta_part_gen(self.meta);
            if mg == 0 {
                return false;
            }
            let count = journal_count(self.rel, self.ord);
            let meta = self.meta;
            let stamps = journal_stamps_from_meta(&meta.hdr.stamps[..count]);
            WATERMARK.with(|w| w.borrow().ahead_of_meta(loc, mg, &stamps, count))
        }
    }
}

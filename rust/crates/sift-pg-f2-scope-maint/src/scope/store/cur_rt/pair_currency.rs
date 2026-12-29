use super::super::absorb_rt::sift_pg_f2_store_open;
use super::super::cur_twohop::{
    sift_rs_f2b_range_resume_clear, sift_rs_f2b_range_resume_invalidate,
    sift_rs_f2b_range_resume_match, sift_rs_f2b_range_resume_record, sift_rs_f2b_watermark_ahead,
    sift_rs_f2b_watermark_set,
};
use super::super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::super::scope_open_rt::sift_f2s_base_bins_match;
use super::super::slot_abi::{CPlanSnapshot, sift_pg_w5a_in_xact_xid};
use super::super::storage_api::sift_f2s_readiness_memo;
use super::super::twohop_rt::CConnKeysFull;
use super::*;
use crate::c::sift_host_alloc;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC};
use crate::f2::cube::pairmap::sift_rs_f2a_spm_free;
use crate::f2::cube::route_api::object::sift_scope_meta_close;
use crate::scope::store::build_cur::sift_rs_f2b_snapshot_same;
use crate::scope::store::cfg::api::sift_f2s_cfg;
use crate::scope::store::cfg::maps::{sift_f2s_map_cuts_match, sift_f2s_supported};
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull};
use crate::scope::store::cow::api::sift_f2_scope_open_ref;
use crate::scope::store::lineage::api::sift_f2s_checkpoint_diff;
use crate::scope::store::list::meas_rt::sift_f2s_lists_buckets_match;
use crate::scope::store::pg::sift_pg_w5b_derived_lock_inputs;
use crate::scope::store::pg::{
    sift_pg_w5b_maint_snap, sift_pg_w5b_mcxt_reg_cb, sift_pg_w5b_rel_is_scope_am,
    sift_pg_w5b_scope_changed, sift_pg_w5b_scope_tables_lock_nowait,
    sift_pg_w5b_scope_tables_unlock, sift_pg_w5b_snap_fields,
};
use crate::scope::store::refresh::budget::sift_f2s_refresh_member_cap;
use crate::scope::store::refresh::parts::sift_f2s_checkpoint_diff_free;
use crate::scope::store::types::sift_pg_rel_locator_copy;
use core::cell::Cell;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::zero::FromZeros;
#[repr(C)]
pub(super) struct PairDelta {
    cx: *mut sift_abi::HostMemCtx,
    locator: CRelFileLocator,
    ord: i32,
    gen_id: u64,
    stamp: [u8; 48],
    xmin: u32,
    xmax: u32,
    curcid: u32,
    xcnt: u32,
    subxcnt: i32,
    suboverflowed: bool,
    xip: *mut u32,
    subxip: *mut u32,
    written: bool,
    journal_cx: *mut sift_abi::HostMemCtx,
    why: i32,
    cap: u32,
    nraw: u32,
    changed: CConnKeysFull,
    edits: *mut SiftScopePairMapC,
    fallback: *const c_char,
    ckpt: CCkptDiffWire,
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
pub(super) unsafe fn delta_of(
    rel: *mut HostRel,
    ord: i32,
    m: &SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
) -> *mut PairDelta {
    unsafe {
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
        let (xmin, xmax, curcid, xcnt, subxcnt, subovf, xip, subxip) = read_snap_fields(snap);
        if sift_rs_f2b_snapshot_same(
            d.xmin,
            d.xmax,
            d.curcid,
            d.suboverflowed,
            d.xip,
            d.xcnt,
            d.subxip,
            d.subxcnt,
            xmin,
            xmax,
            curcid,
            subovf,
            xip,
            xcnt,
            subxip,
            subxcnt,
        ) {
            d_ptr
        } else {
            ptr::null_mut()
        }
    }
}
pub(super) unsafe fn delta_park(
    rel: *mut HostRel,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    written: bool,
) -> *mut PairDelta {
    unsafe {
        let cur = delta_of(rel, ord, &*m, snap);
        if !cur.is_null() && (*cur).written == written {
            return cur;
        }
        let prev = PARKED.with(|p| p.get());
        if !prev.is_null() {
            {
                if !(*prev).ckpt.cx.is_null() {
                    sift_f2s_checkpoint_diff_free((&raw mut (*prev).ckpt).cast());
                }
                let mut eb = SiftErrBuf::default();
                let _ = sift_host_pg_mcxt_delete((*prev).cx, &mut eb);
            }
        }
        let mg = meta_part_gen(&*m);
        if mg == 0 {
            return ptr::null_mut();
        }
        let mut cx = ptr::null_mut();
        let mut d_ptr: *mut PairDelta = ptr::null_mut();
        let (xmin, xmax, curcid, xcnt, subxcnt, subovf, xip, subxip) = read_snap_fields(snap);
        pg_rs_call(rel, |eb| {
            crate::try_status!(sift_pg_mcxt_create(
                sift_pg_w5b_top_xact_cx(),
                c"sift scope pair delta".as_ptr(),
                false,
                &mut cx,
                eb,
            ));
            d_ptr =
                sift_host_alloc(cx, ptr::null_mut(), size_of::<PairDelta>(), 0, true, eb).cast();
            if d_ptr.is_null() {
                return SiftStatus::ErrOom;
            }
            let xc = sift_host_alloc(
                cx,
                ptr::null_mut(),
                (xcnt.max(1) as usize) * 4,
                0,
                false,
                eb,
            )
            .cast::<u32>();
            let sc = sift_host_alloc(
                cx,
                ptr::null_mut(),
                (subxcnt.max(1) as usize) * 4,
                0,
                false,
                eb,
            )
            .cast::<u32>();
            if xc.is_null() || sc.is_null() {
                return SiftStatus::ErrOom;
            }
            if xcnt > 0 {
                ptr::copy_nonoverlapping(xip, xc, xcnt as usize);
            }
            if subxcnt > 0 {
                ptr::copy_nonoverlapping(subxip, sc, subxcnt as usize);
            }
            let d = &mut *d_ptr;
            d.cx = cx;
            sift_pg_rel_locator_copy(rel, &mut d.locator);
            d.ord = ord;
            d.gen_id = mg;
            d.xmin = xmin;
            d.xmax = xmax;
            d.curcid = curcid;
            d.xcnt = xcnt;
            d.subxcnt = subxcnt;
            d.suboverflowed = subovf;
            d.xip = xc;
            d.subxip = sc;
            d.written = written;
            journal_stamps(rel, ord, m, &mut d.stamp);
            crate::status_of(eb, sift_pg_w5b_mcxt_reg_cb(cx, delta_forget, d_ptr.cast()))
        });
        PARKED.with(|p| p.set(d_ptr));
        d_ptr
    }
}
pub(super) unsafe fn refresh_edits_read(
    rel: *mut HostRel,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    cap: u32,
    changed: *mut CConnKeysFull,
    edits: &mut *mut SiftScopePairMapC,
    allow_write: bool,
    fb: *mut *const c_char,
    why_out: &mut i32,
    nraw_out: &mut u32,
) -> bool {
    unsafe {
        *why_out = pair_changes(
            rel,
            ord,
            m,
            snap,
            cap,
            ptr::null(),
            0,
            ptr::null_mut(),
            changed,
        );
        *nraw_out = (*changed).n;
        if *why_out != SIFT_CONN_OK {
            return false;
        }
        let ed = if sift_pg_w5b_rel_is_scope_am(rel) {
            sift_f2s_changed_pairs(rel.cast(), ord, m, snap, changed, allow_write, fb)
        } else {
            ptr::null_mut()
        };
        *edits = ed;
        let mg = meta_part_gen(&*m);
        if !ed.is_null() && (*changed).n == 0 && mg != 0 && !sift_pg_w5a_in_xact_xid() {
            let mut st = [0u8; 48];
            let mut tw = 0i32;
            pg_rs_call(rel, |eb| {
                crate::status_of(
                    eb,
                    sift_pg_w5b_scope_take(rel, ord, snap, st.as_mut_ptr(), &mut tw),
                )
            });
            if tw == SIFT_CONN_OK {
                let mut loc = CRelFileLocator::default();
                sift_pg_rel_locator_copy(rel, &mut loc);
                sift_rs_f2b_watermark_set(loc, mg, st.as_ptr());
            }
        }
        true
    }
}
pub(crate) unsafe fn sift_f2s_refresh_edits(
    rel: *mut HostRel,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    cap: u32,
    changed: &mut CConnKeysFull,
    edits: &mut *mut SiftScopePairMapC,
    allow_write: bool,
    fb: *mut *const c_char,
    journal_lagged: *mut bool,
) -> bool {
    unsafe {
        sift_pg_base::guard::write_opt(fb, ptr::null());
        let wm_ahead = watermark_ahead_for(rel, ord, m);
        let d_ptr = delta_of(rel, ord, &*m, snap);
        let hit = if !d_ptr.is_null() {
            let d = &*d_ptr;
            let mut stamp = [0u8; 48];
            journal_stamps(rel, ord, m, &mut stamp);
            !d.journal_cx.is_null()
                && !(allow_write && !d.written)
                && stamp == d.stamp
                && sift_f2_scope_store::cur_bridge_alg::delta_journal_answers(
                    d.why == SIFT_CONN_OK,
                    d.why == SIFT_CONN_OVERFLOW,
                    d.nraw,
                    d.cap,
                    cap,
                )
        } else {
            false
        };
        if !hit {
            let (mut why, mut nraw) = (0i32, 0u32);
            let ok = refresh_edits_read(
                rel,
                ord,
                m,
                snap,
                cap,
                changed,
                edits,
                allow_write,
                fb,
                &mut why,
                &mut nraw,
            );
            sift_pg_base::guard::write_opt(journal_lagged, wm_ahead || nraw > 0);
            return ok;
        }
        let d = &mut *d_ptr;
        sift_pg_w5b_mcxt_reparent(d.journal_cx, sift_host_current_mcxt());
        d.journal_cx = ptr::null_mut();
        *changed = d.changed;
        *edits = d.edits;
        sift_pg_base::guard::write_opt(fb, d.fallback);
        sift_pg_base::guard::write_opt(journal_lagged, wm_ahead || d.nraw > 0);
        d.why == SIFT_CONN_OK
    }
}
pub(crate) unsafe fn sift_f2s_pair_journals_current(
    rel: *mut HostRel,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    for_refresh: bool,
    journal_lagged: *mut bool,
) -> bool {
    unsafe {
        let cap = if for_refresh {
            sift_f2s_refresh_member_cap(ptr::null())
        } else {
            SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS
        };
        let wm_ahead = watermark_ahead_for(rel, ord, m);
        let d_ptr = if for_refresh {
            delta_park(rel, ord, m, snap, true)
        } else {
            ptr::null_mut()
        };
        let mut old_cx = sift_host_current_mcxt().cast::<u8>();
        if !d_ptr.is_null() {
            let d = &mut *d_ptr;
            if !d.journal_cx.is_null() {
                let mut eb = SiftErrBuf::default();
                let _ = sift_host_pg_mcxt_delete(d.journal_cx, &mut eb);
            }
            pg_rs_call(rel, |eb| {
                sift_pg_mcxt_create(
                    d.cx,
                    c"sift scope pair delta journal".as_ptr(),
                    false,
                    &mut d.journal_cx,
                    eb,
                )
            });
            old_cx = sift_pg_mcxt_switch(d.journal_cx).cast();
        }
        let mut changed = CConnKeysFull::default();
        let (mut edits, mut fb) = (ptr::null_mut::<SiftScopePairMapC>(), ptr::null::<c_char>());
        let (mut why, mut nraw) = (0i32, 0u32);
        let ok = refresh_edits_read(
            rel,
            ord,
            m,
            snap,
            cap,
            &mut changed,
            &mut edits,
            for_refresh,
            &mut fb,
            &mut why,
            &mut nraw,
        );
        let current = ok && changed.n == 0;
        let _ = sift_pg_mcxt_switch(old_cx.cast());
        sift_pg_base::guard::write_opt(journal_lagged, wm_ahead || nraw > 0);
        if !d_ptr.is_null() {
            let d = &mut *d_ptr;
            d.why = why;
            d.cap = cap;
            d.nraw = nraw;
            d.changed = changed;
            d.edits = edits;
            d.fallback = fb;
            return current;
        }
        if !edits.is_null() {
            let mut eb = SiftErrBuf::default();
            let _ = crate::status_of(&mut eb, sift_rs_f2a_spm_free(edits));
        }
        sift_pg_w5b_conn_keys_free(&mut changed);
        current
    }
}
pub(crate) unsafe fn sift_f2s_checkpoint_changed(
    owner: *mut sift_abi::HostRel,
    heap: *mut HostRel,
    cfg_ptr: *const CScopeCfgFull,
    old: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    park: bool,
) -> bool {
    unsafe {
        let parkable = ((*old).hdr.flags & SIFT_SMETA_CODED_MEM) == 0;
        let d_ptr = if park && parkable {
            delta_park(owner.cast(), (*cfg_ptr).ord, old, snap, true)
        } else {
            ptr::null_mut()
        };
        let mut diff: CCkptDiffWire = FromZeros::new_zeroed();
        let cap = sift_f2s_refresh_member_cap(ptr::null());
        let exact = sift_f2s_checkpoint_diff(
            heap,
            owner,
            cfg_ptr.cast(),
            snap,
            old.cast(),
            !d_ptr.is_null(),
            cap,
            (&raw mut diff).cast(),
        );
        let diff_n = *(&raw const diff.raw).byte_add(24).cast::<u32>();
        let changed = !exact || diff_n > 0;
        if !d_ptr.is_null() {
            let d = &mut *d_ptr;
            if !d.ckpt.cx.is_null() {
                sift_f2s_checkpoint_diff_free((&raw mut d.ckpt).cast());
            }
            if exact {
                sift_pg_w5b_mcxt_reparent(diff.cx, d.cx);
                d.ckpt = diff;
            } else {
                d.ckpt.cx = ptr::null_mut();
            }
        } else if exact {
            sift_f2s_checkpoint_diff_free((&raw mut diff).cast());
        }
        changed
    }
}
pub(crate) unsafe fn sift_f2s_checkpoint_changes(
    owner: *mut sift_abi::HostRel,
    heap: *mut HostRel,
    cfg_ptr: *const CScopeCfgFull,
    old: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    out: *mut CCkptDiffWire,
) -> bool {
    unsafe {
        let parkable = ((*old).hdr.flags & SIFT_SMETA_CODED_MEM) == 0;
        let d_ptr = if parkable {
            delta_of(owner.cast(), (*cfg_ptr).ord, &*old, snap)
        } else {
            ptr::null_mut()
        };
        if d_ptr.is_null() || { (*d_ptr).ckpt.cx.is_null() } {
            let cap = sift_f2s_refresh_member_cap(ptr::null());
            return sift_f2s_checkpoint_diff(
                heap,
                owner,
                cfg_ptr.cast(),
                snap,
                old.cast(),
                true,
                cap,
                out.cast(),
            );
        }
        let d = &mut *d_ptr;
        sift_pg_w5b_mcxt_reparent(d.ckpt.cx, sift_host_current_mcxt());
        *out = d.ckpt;
        d.ckpt.cx = ptr::null_mut();
        true
    }
}
pub(crate) unsafe fn sift_f2s_range_resume_record(
    owner: *mut sift_abi::HostRel,
    ord: i32,
    part_gen: u64,
    after_member: i64,
    snap: *mut sift_abi::HostSnap,
) {
    unsafe {
        let mut st = [0u8; 48];
        let mut why = -1i32;
        let ok = part_gen != 0 && after_member < i64::MAX && {
            pg_rs_call(owner.cast(), |eb| {
                crate::status_of(
                    eb,
                    sift_pg_w5b_scope_take(owner.cast(), ord, snap, st.as_mut_ptr(), &mut why),
                )
            });
            why == SIFT_CONN_OK
        };
        let mut loc = CRelFileLocator::default();
        sift_pg_rel_locator_copy(owner.cast(), &mut loc);
        sift_rs_f2b_range_resume_record(loc, ord, part_gen, after_member, ok, st.as_ptr());
    }
}
pub(crate) unsafe fn sift_f2s_range_resume_clear(owner: *mut sift_abi::HostRel, ord: i32) {
    let mut loc = CRelFileLocator::default();
    unsafe { sift_pg_rel_locator_copy(owner.cast(), &mut loc) };
    sift_rs_f2b_range_resume_clear(loc, ord);
}
pub(crate) unsafe fn sift_f2s_range_resume_start(
    owner: *mut sift_abi::HostRel,
    ord: i32,
    old: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    start_out: &mut i64,
) -> bool {
    unsafe {
        let mut loc = CRelFileLocator::default();
        let mut st = [0u8; 48];
        let mut start = 0i64;
        sift_pg_rel_locator_copy(owner.cast(), &mut loc);
        if !(sift_rs_f2b_range_resume_match(
            loc,
            ord,
            meta_part_gen(&*old),
            &mut start,
            st.as_mut_ptr(),
        )) {
            return false;
        }
        let mut probe = CConnKeysFull::default();
        let mut why = 0i32;
        {
            pg_rs_call(owner.cast(), |eb| {
                crate::status_of(
                    eb,
                    sift_pg_w5b_scope_changed(
                        owner.cast(),
                        ord,
                        st.as_ptr(),
                        snap,
                        1,
                        ptr::null(),
                        0,
                        ptr::null_mut(),
                        &mut probe,
                        &mut why,
                    ),
                )
            });
            let unchanged = why == SIFT_CONN_OK && probe.n == 0;
            sift_pg_w5b_conn_keys_free(&mut probe);
            if !unchanged {
                sift_rs_f2b_range_resume_invalidate();
                return false;
            }
            *start_out = start;
        }
        true
    }
}
pub(crate) use super::super::scope_open_rt::schema_matches_store as sift_f2s_schema_matches;
pub unsafe extern "C" fn sift_f2s_fresh_snapshot() -> *mut sift_abi::HostSnap {
    let mut snap = ptr::null_mut();
    unsafe { pg_global::call(|eb| crate::status_of(eb, sift_pg_w5b_maint_snap(true, &mut snap))) };
    snap
}
pub unsafe extern "C" fn sift_f2_scope_current(rel: *mut HostRel, ord: i32) -> bool {
    unsafe {
        let snap = sift_f2s_fresh_snapshot();
        if snap.is_null() {
            return false;
        }
        let mut store_raw = ptr::null_mut();
        pg_rs_call(rel, |eb| {
            crate::status_of(eb, sift_pg_f2_store_open(rel, &mut store_raw))
        });
        let store = store_raw.cast::<CF2Store>();
        let mut ok = false;
        pg_rs_call(rel, |eb| {
            let s1 = crate::status_of(eb, sift_pg_w4_horizon_begin(rel));
            if s1 != SiftStatus::Ok {
                sift_pg_w5b_unreg_snap(snap);
                return s1;
            }
            if sift_f2s_supported(rel.cast(), store_raw, ord) {
                let mut plan_raw = ptr::null();
                let s2 = crate::status_of(eb, sift_pg_w4_plan_cache_get(rel, &mut plan_raw));
                if s2 != SiftStatus::Ok {
                    sift_pg_w5b_unreg_snap(snap);
                    sift_pg_w4_horizon_end(rel);
                    return s2;
                }
                let sref = sift_pg_w4_scope_ref(plan_raw, ord);
                if !sref.is_null() {
                    let mut cfg = CScopeCfgFull::default();
                    let mut m: SiftScopeMetaC = FromZeros::new_zeroed();
                    sift_f2s_cfg(rel, store_raw, ord, (&raw mut cfg).cast());
                    sift_f2_scope_open_ref(
                        rel,
                        sref,
                        (&raw mut m).cast(),
                        SIFT_SMETA_OPEN_LAZY_TOPK,
                    );
                    ok = sift_f2s_schema_matches(store, &m)
                        && sift_f2s_base_bins_match(&cfg, &m)
                        && sift_f2s_lists_buckets_match(&*store, &cfg, &m)
                        && sift_f2s_map_cuts_match(
                            (&raw const cfg).cast(),
                            (&raw const m.map_meas).cast(),
                        )
                        && parts_match(&*plan_raw.cast::<CPlanSnapshot>(), &m, snap, false)
                        && sift_f2s_pairs_unchanged(rel, ord, &m, snap);
                    sift_scope_meta_close(&mut m);
                }
            }
            sift_pg_w5b_unreg_snap(snap);
            sift_pg_w4_horizon_end(rel);
            SiftStatus::Ok
        });
        ok
    }
}
pub(crate) unsafe fn sift_f2s_scope_tables_lock_nowait(
    rel: *mut HostRel,
    ord: i32,
    locks: &mut *mut c_void,
) -> bool {
    let mut locked = false;
    unsafe {
        pg_rs_call(rel, |eb| {
            crate::status_of(
                eb,
                sift_pg_w5b_scope_tables_lock_nowait(rel, ord, locks, &mut locked),
            )
        })
    };
    locked
}
pub(crate) unsafe fn sift_derived_lock_inputs(
    heap: *mut HostRel,
    index: *mut HostRel,
    locks: &mut *mut c_void,
) -> bool {
    let mut locked = false;
    unsafe {
        pg_rs_call(index, |eb| {
            crate::status_of(
                eb,
                sift_pg_w5b_derived_lock_inputs(heap, index, locks, &mut locked),
            )
        })
    };
    locked
}
pub(crate) unsafe fn sift_f2s_scope_tables_unlock(locks: *mut sift_abi::PgList) {
    unsafe { sift_pg_w5b_scope_tables_unlock(locks.cast()) };
}
pub unsafe extern "C" fn sift_f2_scope_current_nowait(
    rel: *mut HostRel,
    ord: i32,
    current: *mut bool,
) -> bool {
    unsafe {
        let mut locks = ptr::null_mut();
        let locked = sift_f2s_scope_tables_lock_nowait(rel, ord, &mut locks);
        if locked {
            *current = sift_f2_scope_current(rel, ord);
        }
        sift_f2s_scope_tables_unlock(locks.cast());
        locked
    }
}
pub unsafe extern "C" fn sift_f2s_readiness(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
) -> i32 {
    unsafe { sift_f2s_readiness_memo(rel, snap.cast()) }
}
unsafe fn read_snap_fields(
    snap: *mut sift_abi::HostSnap,
) -> (u32, u32, u32, u32, i32, bool, *const u32, *const u32) {
    let (mut xmin, mut xmax, mut curcid, mut xcnt, mut subxcnt, mut subovf) =
        (0, 0, 0, 0, 0, false);
    let (mut xip, mut subxip) = (ptr::null(), ptr::null());
    unsafe {
        sift_pg_w5b_snap_fields(
            snap,
            &mut xmin,
            &mut xmax,
            &mut curcid,
            &mut xcnt,
            &mut subxcnt,
            &mut subovf,
            &mut xip,
            &mut subxip,
        );
    }
    (xmin, xmax, curcid, xcnt, subxcnt, subovf, xip, subxip)
}
unsafe fn watermark_ahead_for(rel: *mut HostRel, ord: i32, m: *const SiftScopeMetaC) -> bool {
    unsafe {
        let mut loc = CRelFileLocator::default();
        sift_pg_rel_locator_copy(rel, &mut loc);
        let mg = meta_part_gen(&*m);
        mg != 0
            && sift_rs_f2b_watermark_ahead(
                loc,
                mg,
                (*m).hdr.stamps.as_ptr().cast(),
                crate::scope::store::rt::sift_pg_scope_njournals(
                    crate::scope::store::cfg::structs::sift_pg_scope_spec_at(rel, ord).cast(),
                ) as u32,
            )
    }
}

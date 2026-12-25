//! Pure-Rust summary currency, watermark/delta checks, parked pair deltas,
//! and scope table locking runtime (replaces 100% of `src/col/f2/scope/cur.c`).

#![allow(unused_imports)]
#![allow(private_interfaces)]

use super::super::pg_host::{
    sift_pg_phase_visit_w5b, sift_pg_plan_cache_get, sift_pg_plan_ensure_inputs,
    sift_pg_w4_table_close_nolock, sift_pg_w4_table_open_fact, sift_pg_w4_xs_fallback,
    sift_pg_w5b_bms_to_bloom, sift_pg_w5b_deltas_clear_ex, sift_pg_w5b_derived_lock_inputs,
    sift_pg_w5b_maint_snap, sift_pg_w5b_mcxt_reg_cb, sift_pg_w5b_refresh_for_edits,
    sift_pg_w5b_rel_is_scope_am, sift_pg_w5b_scope_changed, sift_pg_w5b_scope_stamp_key_of,
    sift_pg_w5b_scope_tables_lock_nowait, sift_pg_w5b_scope_tables_unlock, sift_pg_w5b_snap_fields,
};
use core::cell::Cell;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2a_cube_ffi::abi::{SiftScopeMetaC, SiftScopePairMapC, SiftScopePartMapEntryC};
use crate::f2a_cube_ffi::pairmap::sift_rs_f2a_spm_free;
use crate::f2a_cube_ffi::route_api::object::sift_scope_meta_close;
use crate::f2a_cube_ffi::route_api::sift_scope_member_keys_exact;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::INVALID_BLOCK_NUMBER;
use super::super::absorb_rt::sift_pg_f2_store_open;
use super::super::build_cur_bridge_ffi::{
    sift_rs_f2b_delta_journal_answers, sift_rs_f2b_snapshot_same,
};
use super::super::cfg_maps_ffi::{
    sift_f2s_kept, sift_f2s_map_cuts_match, sift_f2s_map_reads, sift_f2s_supported,
};
use super::super::cfg_structs::{
    CF2Store, CScopeCfgFull, sift_pg_f2_delta_attnum, sift_pg_scope_spec_at, sift_pg_store_is_table,
};
use super::super::chunk_tree_types::CScopeChunkReader;
use super::super::cur_twohop_ffi::{
    sift_rs_f2b_cur_filter_edits, sift_rs_f2b_range_resume_clear,
    sift_rs_f2b_range_resume_invalidate, sift_rs_f2b_range_resume_match,
    sift_rs_f2b_range_resume_record, sift_rs_f2b_watermark_ahead, sift_rs_f2b_watermark_resolve,
    sift_rs_f2b_watermark_set,
};
use super::super::impact_members::sift_f2s_sorted_members;
use super::super::list_meas_rt::{sift_f2s_list_reads, sift_f2s_lists_buckets_match};
use super::super::mem_replace::sift_f2s_mem_map;
use super::super::pack_open::CSiftManifestScopeRef;
use super::super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_debug1, sift_pg_mcxt_create,
    sift_pg_mcxt_switch,
};
use super::super::query_rt::{sift_pg_vis_part_inserts_settled, sift_pg_vis_snap_xmin};
use super::super::refresh_budget::sift_f2s_refresh_member_cap;
use super::super::refresh_parts_ffi::sift_f2s_checkpoint_diff_free;
use super::super::scan_storage_ffi::CSiftScopeStorage;
use super::super::scope_cfg_api::{sift_f2s_cfg, sift_f2s_index_attrs, sift_f2s_route_attrs};
use super::super::scope_cow_api::sift_f2_scope_open_ref;
use super::super::scope_lineage_api::sift_f2s_checkpoint_diff;
use super::super::scope_open_rt::{
    CScopeLayoutFull, sift_f2_scope_layout, sift_f2s_base_bins_match, sift_f2s_reads_leaf,
    sift_f2s_storage_cfg,
};
use super::super::scope_ops_api::{
    sift_f2s_mem_open, sift_f2s_mem_translate, sift_f2s_mem_translate_stored,
};
use super::super::scope_storage_api::{sift_f2s_key_map, sift_f2s_readiness_memo};
use super::super::scope_structs::CScopeParts;
use super::super::slot_rt::{sift_f2s_gen_map_find, sift_f2s_gen_map_init, sift_f2s_gen_map_put};
use super::super::store_structs::{CGenMap, CSiftPart, sift_pg_rel_locator_copy};
use super::super::twohop_rt::{CConnKeysFull, sift_f2s_probe_edited};
use super::super::v3_rt::sift_pg_pairs_multiset;
use super::super::w5a_structs::{CPlanSnapshot, sift_pg_w5a_in_xact_xid};
use super::super::w6_externs::scope_part_at as sift_scope_part_at;

#[allow(unused_imports)]
use super::*;

#[repr(C)]
pub(super) struct PairDelta {
    cx: *mut c_void,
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
    journal_cx: *mut c_void,
    why: i32,
    cap: u32,
    nraw: u32,
    changed: CConnKeysFull,
    edits: *mut SiftScopePairMapC,
    fallback: *const c_char,
    ckpt: CCkptDiffWire,
}

thread_local! {
    static PARKED: Cell<*mut PairDelta> = const { Cell::new(ptr::null_mut()) };
}

pub(super) unsafe extern "C" fn delta_forget(arg: *mut c_void) {
    PARKED.with(|p| {
        if p.get().cast::<c_void>() == arg {
            p.set(ptr::null_mut());
        }
    });
}

pub(super) unsafe fn delta_of(
    rel: *mut c_void,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut c_void,
) -> *mut PairDelta {
    let d_ptr = PARKED.with(|p| p.get());
    let mg = unsafe { meta_part_gen(m) };
    if d_ptr.is_null() || mg == 0 {
        return ptr::null_mut();
    }
    let d = unsafe { &*d_ptr };
    let mut loc = CRelFileLocator::default();
    unsafe { sift_pg_rel_locator_copy(rel, &mut loc) };
    if d.gen_id != mg || d.ord != ord || d.locator != loc {
        return ptr::null_mut();
    }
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
        )
    };
    if unsafe {
        sift_rs_f2b_snapshot_same(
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
        )
    } {
        d_ptr
    } else {
        ptr::null_mut()
    }
}

pub(super) unsafe fn delta_park(
    rel: *mut c_void,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut c_void,
    written: bool,
) -> *mut PairDelta {
    let cur = unsafe { delta_of(rel, ord, m, snap) };
    if !cur.is_null() && unsafe { (*cur).written == written } {
        return cur;
    }
    let prev = PARKED.with(|p| p.get());
    if !prev.is_null() {
        unsafe {
            if !(*prev).ckpt.cx.is_null() {
                sift_f2s_checkpoint_diff_free((&raw mut (*prev).ckpt).cast());
            }
            let mut eb = SiftErrBuf::zeroed();
            let _ = sift_host_pg_mcxt_delete((*prev).cx.cast(), &mut eb);
        }
    }
    let mg = unsafe { meta_part_gen(m) };
    if mg == 0 {
        return ptr::null_mut();
    }
    let mut cx: *mut c_void = ptr::null_mut();
    let mut d_ptr: *mut PairDelta = ptr::null_mut();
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
        pg_rs_call(rel, |eb| {
            let rs = sift_pg_mcxt_create(
                sift_pg_w5b_top_xact_cx(),
                c"sift scope pair delta".as_ptr(),
                false,
                &mut cx,
                eb,
            );
            if rs != SiftStatus::Ok {
                return rs;
            }
            d_ptr = sift_host_alloc(
                cx.cast(),
                ptr::null_mut(),
                size_of::<PairDelta>(),
                0,
                true,
                eb,
            )
            .cast();
            if d_ptr.is_null() {
                return SiftStatus::ErrOom;
            }
            let xc = sift_host_alloc(
                cx.cast(),
                ptr::null_mut(),
                (xcnt.max(1) as usize) * 4,
                0,
                false,
                eb,
            )
            .cast::<u32>();
            let sc = sift_host_alloc(
                cx.cast(),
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
            sift_pg_w5b_mcxt_reg_cb(cx, delta_forget, d_ptr.cast(), eb)
        });
    }
    PARKED.with(|p| p.set(d_ptr));
    d_ptr
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn refresh_edits_read(
    rel: *mut c_void,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut c_void,
    cap: u32,
    changed: *mut CConnKeysFull,
    edits: *mut *mut SiftScopePairMapC,
    allow_write: bool,
    fb: *mut *const c_char,
    why_out: &mut i32,
    nraw_out: &mut u32,
) -> bool {
    *why_out = unsafe {
        pair_changes(
            rel,
            ord,
            m,
            snap,
            cap,
            ptr::null(),
            0,
            ptr::null_mut(),
            changed,
        )
    };
    *nraw_out = unsafe { (*changed).n };
    if *why_out != SIFT_CONN_OK {
        return false;
    }
    let ed = if unsafe { sift_pg_w5b_rel_is_scope_am(rel) } {
        unsafe { sift_f2s_changed_pairs(rel, ord, m, snap, changed, allow_write, fb) }
    } else {
        ptr::null_mut()
    };
    unsafe { *edits = ed };
    let mg = unsafe { meta_part_gen(m) };
    if !ed.is_null()
        && unsafe { (*changed).n } == 0
        && mg != 0
        && !unsafe { sift_pg_w5a_in_xact_xid() }
    {
        let mut st = [0u8; 48];
        let mut tw = 0i32;
        unsafe {
            pg_rs_call(rel, |eb| {
                sift_pg_w5b_scope_take(rel, ord, snap, st.as_mut_ptr(), &mut tw, eb)
            });
            if tw == SIFT_CONN_OK {
                let mut loc = CRelFileLocator::default();
                sift_pg_rel_locator_copy(rel, &mut loc);
                sift_rs_f2b_watermark_set(loc, mg, st.as_ptr());
            }
        }
    }
    true
}

/// Replaces `sift_f2s_refresh_edits` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_refresh_edits(
    rel: *mut c_void,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut c_void,
    cap: u32,
    changed: *mut CConnKeysFull,
    edits: *mut *mut SiftScopePairMapC,
    allow_write: bool,
    fb: *mut *const c_char,
    journal_lagged: *mut bool,
) -> bool {
    if !fb.is_null() {
        unsafe { *fb = ptr::null() };
    }
    let mut loc = CRelFileLocator::default();
    unsafe { sift_pg_rel_locator_copy(rel, &mut loc) };
    let mg = unsafe { meta_part_gen(m) };
    let wm_ahead = mg != 0
        && unsafe {
            sift_rs_f2b_watermark_ahead(
                loc,
                mg,
                (*m).hdr.stamps.as_ptr().cast(),
                super::super::w6_externs::sift_pg_scope_njournals(
                    super::super::cfg_structs::sift_pg_scope_spec_at(rel, ord).cast(),
                ) as u32,
            )
        };
    let d_ptr = unsafe { delta_of(rel, ord, m, snap) };
    let hit = if !d_ptr.is_null() {
        let d = unsafe { &*d_ptr };
        let mut stamp = [0u8; 48];
        unsafe { journal_stamps(rel, ord, m, &mut stamp) };
        !d.journal_cx.is_null()
            && !(allow_write && !d.written)
            && stamp == d.stamp
            && sift_rs_f2b_delta_journal_answers(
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
        let ok = unsafe {
            refresh_edits_read(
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
            )
        };
        if !journal_lagged.is_null() {
            unsafe { *journal_lagged = wm_ahead || nraw > 0 };
        }
        return ok;
    }
    let d = unsafe { &mut *d_ptr };
    unsafe {
        sift_pg_w5b_mcxt_reparent(d.journal_cx, sift_host_current_mcxt().cast());
        d.journal_cx = ptr::null_mut();
        *changed = d.changed;
        *edits = d.edits;
        if !fb.is_null() {
            *fb = d.fallback;
        }
        if !journal_lagged.is_null() {
            *journal_lagged = wm_ahead || d.nraw > 0;
        }
    }
    d.why == SIFT_CONN_OK
}

/// Replaces `sift_f2s_pair_journals_current` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_pair_journals_current(
    rel: *mut c_void,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut c_void,
    for_refresh: bool,
    journal_lagged: *mut bool,
) -> bool {
    let cap = if for_refresh {
        unsafe { sift_f2s_refresh_member_cap(ptr::null()) }
    } else {
        SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS
    };
    let mut loc = CRelFileLocator::default();
    unsafe { sift_pg_rel_locator_copy(rel, &mut loc) };
    let mg = unsafe { meta_part_gen(m) };
    let wm_ahead = mg != 0
        && unsafe {
            sift_rs_f2b_watermark_ahead(
                loc,
                mg,
                (*m).hdr.stamps.as_ptr().cast(),
                super::super::w6_externs::sift_pg_scope_njournals(
                    super::super::cfg_structs::sift_pg_scope_spec_at(rel, ord).cast(),
                ) as u32,
            )
        };
    let d_ptr = if for_refresh {
        unsafe { delta_park(rel, ord, m, snap, true) }
    } else {
        ptr::null_mut()
    };
    let mut old_cx = unsafe { sift_host_current_mcxt() }.cast::<c_void>();
    if !d_ptr.is_null() {
        let d = unsafe { &mut *d_ptr };
        if !d.journal_cx.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let _ = unsafe { sift_host_pg_mcxt_delete(d.journal_cx.cast(), &mut eb) };
        }
        unsafe {
            pg_rs_call(rel, |eb| {
                sift_pg_mcxt_create(
                    d.cx,
                    c"sift scope pair delta journal".as_ptr(),
                    false,
                    &mut d.journal_cx,
                    eb,
                )
            });
            old_cx = sift_pg_mcxt_switch(d.journal_cx);
        }
    }
    let mut changed: CConnKeysFull = unsafe { core::mem::zeroed() };
    let (mut edits, mut fb) = (ptr::null_mut::<SiftScopePairMapC>(), ptr::null::<c_char>());
    let (mut why, mut nraw) = (0i32, 0u32);
    let ok = unsafe {
        refresh_edits_read(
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
        )
    };
    let current = ok && changed.n == 0;
    let _ = unsafe { sift_pg_mcxt_switch(old_cx) };
    if !journal_lagged.is_null() {
        unsafe { *journal_lagged = wm_ahead || nraw > 0 };
    }
    if !d_ptr.is_null() {
        let d = unsafe { &mut *d_ptr };
        d.why = why;
        d.cap = cap;
        d.nraw = nraw;
        d.changed = changed;
        d.edits = edits;
        d.fallback = fb;
        return current;
    }
    unsafe {
        if !edits.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let _ = sift_rs_f2a_spm_free(edits, &mut eb);
        }
        sift_pg_w5b_conn_keys_free(&mut changed);
    }
    current
}

/// Replaces `sift_f2s_checkpoint_changed` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_checkpoint_changed(
    owner: *mut c_void,
    heap: *mut c_void,
    cfg_ptr: *const CScopeCfgFull,
    old: *const SiftScopeMetaC,
    snap: *mut c_void,
    park: bool,
) -> bool {
    let parkable = (unsafe { (*old).hdr.flags } & SIFT_SMETA_CODED_MEM) == 0;
    let d_ptr = if park && parkable {
        unsafe { delta_park(owner, (*cfg_ptr).ord, old, snap, true) }
    } else {
        ptr::null_mut()
    };
    let mut diff: CCkptDiffWire = unsafe { core::mem::zeroed() };
    let cap = unsafe { sift_f2s_refresh_member_cap(ptr::null()) };
    let exact = unsafe {
        sift_f2s_checkpoint_diff(
            heap,
            owner,
            cfg_ptr.cast(),
            snap,
            old.cast(),
            !d_ptr.is_null(),
            cap,
            (&raw mut diff).cast(),
        )
    };
    let diff_n = unsafe { *(&raw const diff.raw).cast::<u8>().add(24).cast::<u32>() };
    let changed = !exact || diff_n > 0;
    if !d_ptr.is_null() {
        let d = unsafe { &mut *d_ptr };
        if !d.ckpt.cx.is_null() {
            unsafe { sift_f2s_checkpoint_diff_free((&raw mut d.ckpt).cast()) };
        }
        if exact {
            unsafe { sift_pg_w5b_mcxt_reparent(diff.cx, d.cx) };
            d.ckpt = diff;
        } else {
            d.ckpt.cx = ptr::null_mut();
        }
    } else if exact {
        unsafe { sift_f2s_checkpoint_diff_free((&raw mut diff).cast()) };
    }
    changed
}

/// Replaces `sift_f2s_checkpoint_changes` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_checkpoint_changes(
    owner: *mut c_void,
    heap: *mut c_void,
    cfg_ptr: *const CScopeCfgFull,
    old: *const SiftScopeMetaC,
    snap: *mut c_void,
    out: *mut CCkptDiffWire,
) -> bool {
    let parkable = (unsafe { (*old).hdr.flags } & SIFT_SMETA_CODED_MEM) == 0;
    let d_ptr = if parkable {
        unsafe { delta_of(owner, (*cfg_ptr).ord, old, snap) }
    } else {
        ptr::null_mut()
    };
    if d_ptr.is_null() || unsafe { (*d_ptr).ckpt.cx.is_null() } {
        let cap = unsafe { sift_f2s_refresh_member_cap(ptr::null()) };
        return unsafe {
            sift_f2s_checkpoint_diff(
                heap,
                owner,
                cfg_ptr.cast(),
                snap,
                old.cast(),
                true,
                cap,
                out.cast(),
            )
        };
    }
    let d = unsafe { &mut *d_ptr };
    unsafe {
        sift_pg_w5b_mcxt_reparent(d.ckpt.cx, sift_host_current_mcxt().cast());
        *out = d.ckpt;
    }
    d.ckpt.cx = ptr::null_mut();
    true
}

/// Replaces `sift_f2s_range_resume_record` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_range_resume_record(
    owner: *mut c_void,
    ord: i32,
    part_gen: u64,
    after_member: i64,
    snap: *mut c_void,
) {
    let mut st = [0u8; 48];
    let mut why = -1i32;
    let ok = part_gen != 0 && after_member < i64::MAX && {
        unsafe {
            pg_rs_call(owner, |eb| {
                sift_pg_w5b_scope_take(owner, ord, snap, st.as_mut_ptr(), &mut why, eb)
            })
        };
        why == SIFT_CONN_OK
    };
    let mut loc = CRelFileLocator::default();
    unsafe {
        sift_pg_rel_locator_copy(owner, &mut loc);
        sift_rs_f2b_range_resume_record(loc, ord, part_gen, after_member, ok, st.as_ptr());
    }
}

/// Replaces `sift_f2s_range_resume_clear` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_range_resume_clear(owner: *mut c_void, ord: i32) {
    let mut loc = CRelFileLocator::default();
    unsafe { sift_pg_rel_locator_copy(owner, &mut loc) };
    sift_rs_f2b_range_resume_clear(loc, ord);
}

/// Replaces `sift_f2s_range_resume_start` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_range_resume_start(
    owner: *mut c_void,
    ord: i32,
    old: *const SiftScopeMetaC,
    snap: *mut c_void,
    start_out: *mut i64,
) -> bool {
    let mut loc = CRelFileLocator::default();
    let mut st = [0u8; 48];
    let mut start = 0i64;
    unsafe { sift_pg_rel_locator_copy(owner, &mut loc) };
    if !unsafe {
        sift_rs_f2b_range_resume_match(loc, ord, meta_part_gen(old), &mut start, st.as_mut_ptr())
    } {
        return false;
    }
    let mut probe: CConnKeysFull = unsafe { core::mem::zeroed() };
    let mut why = 0i32;
    unsafe {
        pg_rs_call(owner, |eb| {
            sift_pg_w5b_scope_changed(
                owner,
                ord,
                st.as_ptr(),
                snap,
                1,
                ptr::null(),
                0,
                ptr::null_mut(),
                &mut probe,
                &mut why,
                eb,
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

/// Replaces `sift_f2s_schema_matches` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_schema_matches(
    store: *const CF2Store,
    m: *const SiftScopeMetaC,
) -> bool {
    unsafe { super::super::scope_open_rt::schema_matches_store(store, m) }
}

/// Replaces `sift_f2s_fresh_snapshot` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_fresh_snapshot() -> *mut c_void {
    let mut snap = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_pg_w5b_maint_snap(true, &mut snap, eb)
        })
    };
    snap
}

/// Replaces `sift_f2_scope_current` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_current(rel: *mut c_void, ord: i32) -> bool {
    let snap = unsafe { sift_f2s_fresh_snapshot() };
    if snap.is_null() {
        return false;
    }
    let mut store_raw = ptr::null_mut();
    unsafe { pg_rs_call(rel, |eb| sift_pg_f2_store_open(rel, &mut store_raw, eb)) };
    let store = store_raw.cast::<CF2Store>();
    let mut ok = false;
    unsafe {
        pg_rs_call(rel, |eb| {
            let s1 = sift_pg_w4_horizon_begin(rel, eb);
            if s1 != SiftStatus::Ok {
                sift_pg_w5b_unreg_snap(snap);
                return s1;
            }
            if sift_f2s_supported(rel, store_raw, ord) {
                let mut plan_raw: *const c_void = ptr::null();
                let s2 = sift_pg_w4_plan_cache_get(rel, &mut plan_raw, eb);
                if s2 != SiftStatus::Ok {
                    sift_pg_w5b_unreg_snap(snap);
                    sift_pg_w4_horizon_end(rel);
                    return s2;
                }
                let sref = sift_pg_w4_scope_ref(plan_raw, ord);
                if !sref.is_null() {
                    let mut cfg: CScopeCfgFull = core::mem::zeroed();
                    let mut m: SiftScopeMetaC = core::mem::zeroed();
                    sift_f2s_cfg(rel, store_raw, ord, (&raw mut cfg).cast());
                    sift_f2_scope_open_ref(
                        rel,
                        sref,
                        (&raw mut m).cast(),
                        SIFT_SMETA_OPEN_LAZY_TOPK,
                    );
                    ok = sift_f2s_schema_matches(store, &m)
                        && sift_f2s_base_bins_match(&cfg, &m)
                        && sift_f2s_lists_buckets_match(store, &cfg, &m)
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
    }
    ok
}

/// Replaces `sift_f2s_scope_tables_lock_nowait` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_scope_tables_lock_nowait(
    rel: *mut c_void,
    ord: i32,
    locks: *mut *mut c_void,
) -> bool {
    let mut locked = false;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_w5b_scope_tables_lock_nowait(rel, ord, locks, &mut locked, eb)
        })
    };
    locked
}

/// Replaces `sift_derived_lock_inputs` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_lock_inputs(
    heap: *mut c_void,
    index: *mut c_void,
    locks: *mut *mut c_void,
) -> bool {
    let mut locked = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_pg_w5b_derived_lock_inputs(heap, index, locks, &mut locked, eb)
        })
    };
    locked
}

/// Replaces `sift_f2s_scope_tables_unlock` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_scope_tables_unlock(locks: *mut c_void) {
    unsafe { sift_pg_w5b_scope_tables_unlock(locks) };
}

/// Replaces `sift_f2_scope_current_nowait` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_current_nowait(
    rel: *mut c_void,
    ord: i32,
    current: *mut bool,
) -> bool {
    let mut locks = ptr::null_mut();
    let locked = unsafe { sift_f2s_scope_tables_lock_nowait(rel, ord, &mut locks) };
    if locked {
        unsafe { *current = sift_f2_scope_current(rel, ord) };
    }
    unsafe { sift_f2s_scope_tables_unlock(locks) };
    locked
}

/// Replaces `sift_f2s_readiness` (`src/col/f2/scope/cur.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_readiness(rel: *mut c_void, snap: *mut c_void) -> i32 {
    unsafe { sift_f2s_readiness_memo(rel, snap) }
}

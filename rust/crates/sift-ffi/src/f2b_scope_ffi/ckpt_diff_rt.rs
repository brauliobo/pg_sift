//! Pure-Rust checkpoint diff & pair reconciliation runtime (split from `v3_rt.rs`).

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_check_interrupts, sift_host_realloc};
use crate::f2a_cube_ffi::abi::{
    SiftPairCkptV2HdrC, SiftScopeMemberKeyC, SiftScopeMemberSpanC, SiftScopeMetaC,
    SiftScopePairMapC,
};
use crate::f2a_cube_ffi::pair_ckpt::sift_rs_f2a_pck2_read_hdr;
use crate::f2a_cube_ffi::pairmap::{
    sift_rs_f2a_spm_free, sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_member_at,
    sift_rs_f2a_spm_member_lower_bound, sift_rs_f2a_spm_ordinal_at, sift_spm_build,
};
use crate::f2a_cube_ffi::route_api::sift_scope_member_keys_exact;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::cfg_structs::CScopeCfgFull;
use super::mem_replace::sift_rs_f2b_mem_open;
use super::pairs_probe_ffi::{sift_rs_f2b_build_pairs, sift_rs_f2b_key_map};
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::refresh_budget::{
    CSiftScopeRefreshBudget, sift_f2s_refresh_member_cap, sift_f2s_refresh_pair_cap,
};
use super::scan_storage_ffi::CSiftScopeStorage;
use super::store_structs::sift_pg_scope_am_owner;
use super::v3_rt::{
    CReconcileCost, SIFT_SMETA_CODED_MEM, sift_pg_pairs_multiset, sift_pg_pck2_iter_diff_live,
    sift_pg_phase_visit_v3, sift_pg_reconcile_should_rebuild, sift_pg_v3_checkpoint_changes,
    sift_pg_v3_load_pairs, sift_pg_v3_range_resume_start,
};

#[repr(C)]
struct CCkptDiff {
    members: *mut i64,
    n: u32,
    cap: u32,
    limit: u32,
    more: bool,
    have_last_diff: bool,
    resumed: bool,
    _pad0: u8,
    last_diff_member: i64,
    total_changed_members: u64,
    ckpt_members: u64,
    ckpt_pairs: u64,
    live: *mut SiftScopePairMapC,
    cx: *mut c_void,
}

#[repr(C)]
struct CConnKeys {
    keys: *mut i64,
    _pad0: [u8; 16],
    n: u32,
    _pad1: [u8; 12],
}

const _: () = {
    assert!(size_of::<CCkptDiff>() == 72);
    assert!(size_of::<CConnKeys>() == 40);
};

pub(crate) unsafe fn sift_f2b_hook_checkpoint_diff_free(d_ptr: *mut c_void) {
    let d = unsafe { &mut *d_ptr.cast::<CCkptDiff>() };
    let mut eb = SiftErrBuf::zeroed();
    unsafe {
        if !d.live.is_null() {
            let _ = sift_rs_f2a_spm_free(d.live, &mut eb);
        }
        if !d.cx.is_null() {
            let _ = sift_host_pg_mcxt_delete(d.cx.cast(), &mut eb);
            d.cx = ptr::null_mut();
        }
    }
}

unsafe extern "C" fn cdiff_cb(arg: *mut c_void, m: i64, _k: i64, _om: u64, _nm: u64) {
    unsafe { sift_pg_phase_visit_v3(1) };
    let d = unsafe { &mut *arg.cast::<CCkptDiff>() };
    if d.have_last_diff && d.last_diff_member == m {
        return;
    }
    d.have_last_diff = true;
    d.last_diff_member = m;
    d.total_changed_members += 1;
    if d.more {
        return;
    }
    if d.n == d.limit {
        d.more = true;
        return;
    }
    if d.n == d.cap {
        let cp = if d.cap != 0 { d.cap * 2 } else { 32 }.min(d.limit);
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                let nb = (cp as usize) * 8;
                let np = if d.members.is_null() {
                    sift_host_alloc(ptr::null_mut(), ptr::null_mut(), nb, 0, false, eb)
                } else {
                    sift_host_realloc(d.members.cast(), ptr::null_mut(), nb, eb)
                };
                if np.is_null() {
                    return SiftStatus::ErrOom;
                }
                d.members = np.cast();
                d.cap = cp;
                SiftStatus::Ok
            });
        }
    }
    unsafe { *d.members.add(d.n as usize) = m };
    d.n += 1;
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_checkpoint_diff_run(
    h: *mut c_void,
    ow: *mut c_void,
    cfg_ptr: *const c_void,
    sn: *mut c_void,
    old_ptr: *const c_void,
    wr: bool,
    lim: u32,
    out_ptr: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let out = unsafe { &mut *out_ptr.cast::<CCkptDiff>() };
    unsafe {
        ptr::write_bytes(out, 0, 1);
        out.limit = lim.max(1);
        *ok_out = false;
    }
    #[cfg(feature = "testing")]
    if super::refresh_parts_ffi::sift_test_scope_no_checkpoint_diff
        .load(core::sync::atomic::Ordering::Relaxed)
    {
        return SiftStatus::Ok;
    }
    let old = unsafe { &*old_ptr.cast::<SiftScopeMetaC>() };
    if old.hdr.nkeys > 0 && !unsafe { sift_scope_member_keys_exact(old_ptr.cast()) } {
        return SiftStatus::Ok;
    }
    let cfg = unsafe { &*cfg_ptr.cast::<CScopeCfgFull>() };
    let mut sm = 0i64;
    let mut res = false;
    if old.pair_ckpt_v2.len > 0 {
        let mut hd: SiftPairCkptV2HdrC = unsafe { core::mem::zeroed() };
        let mut got_hd = false;
        let rs = unsafe { sift_rs_f2a_pck2_read_hdr(&old.pair_ckpt_v2, &mut hd, &mut got_hd, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        if got_hd {
            out.ckpt_members = hd.nmembers;
            out.ckpt_pairs = hd.npairs;
            if (old.hdr.flags & SIFT_SMETA_CODED_MEM) == 0 {
                let rs = unsafe {
                    sift_pg_v3_range_resume_start(ow, cfg.ord, old_ptr, sn, &mut sm, &mut res, err)
                };
                if rs != SiftStatus::Ok {
                    return rs;
                }
            }
        }
    }
    let parent_cx = unsafe { sift_host_current_mcxt() };
    let rs = unsafe {
        sift_pg_mcxt_create(
            parent_cx.cast(),
            c"sift scope pair delta checkpoint".as_ptr(),
            false,
            &mut out.cx,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let pv = unsafe { sift_pg_mcxt_switch(out.cx) };
    let mut km: *mut c_void = ptr::null_mut();
    let mut status = unsafe { sift_rs_f2b_key_map(h, ow, cfg.spec.cast(), wr, &mut km, err) };
    if status == SiftStatus::Ok {
        status = if wr {
            let mut pm: *mut c_void = ptr::null_mut();
            let s = unsafe { sift_rs_f2b_build_pairs(h, ow, cfg_ptr, sn, km, &mut pm, err) };
            out.live = pm.cast();
            s
        } else {
            unsafe { sift_pg_v3_load_pairs(h, ow, cfg_ptr, sn, km, false, &mut out.live, err) }
        };
    }
    let (mut op, mut np) = (0u64, 0u64);
    let mut has_iter = false;
    if status == SiftStatus::Ok {
        status = unsafe {
            sift_pg_pck2_iter_diff_live(
                old_ptr,
                out.live,
                res,
                sm,
                cdiff_cb,
                out_ptr,
                &mut op,
                &mut np,
                &mut has_iter,
                err,
            )
        };
    }
    let _ = unsafe { sift_pg_mcxt_switch(pv) };
    if status != SiftStatus::Ok {
        let _ = unsafe { sift_host_pg_mcxt_delete(out.cx.cast(), err) };
        out.cx = ptr::null_mut();
        return status;
    }
    if !has_iter {
        let _ = unsafe { sift_host_pg_mcxt_delete(out.cx.cast(), err) };
        out.cx = ptr::null_mut();
        return SiftStatus::Ok;
    }
    if out.ckpt_pairs == 0 {
        out.ckpt_pairs = op;
    }
    if out.ckpt_members == 0 {
        out.ckpt_members = u64::from(unsafe { (*out.live).nmembers });
    }
    out.resumed = res;
    unsafe { *ok_out = true };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_checkpoint_diff_pairs_run(
    st_ptr: *const c_void,
    h: *mut c_void,
    store: *mut c_void,
    cfg_ptr: *mut c_void,
    sn: *mut c_void,
    old_ptr: *const c_void,
    rb_ptr: *const c_void,
    lr: u64,
    rs_steps: u64,
    ch_ptr: *mut c_void,
    eo: *mut *mut c_void,
    rg: *mut bool,
    fb: *mut *const c_char,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ow = unsafe { sift_pg_scope_am_owner(st_ptr.cast::<CSiftScopeStorage>()) };
    if !fb.is_null() {
        unsafe { *fb = ptr::null() };
    }
    unsafe { *ok_out = false };
    let cfg = unsafe { &mut *cfg_ptr.cast::<CScopeCfgFull>() };
    let mut mem_p: *mut super::mem_replace::CSiftF2Mem = ptr::null_mut();
    let rs = unsafe { sift_rs_f2b_mem_open(h, ow, store, cfg_ptr, true, &mut mem_p, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    cfg.mem = mem_p.cast();
    let mut d: CCkptDiff = unsafe { core::mem::zeroed() };
    let mut got_ch = false;
    let rs = unsafe {
        sift_pg_v3_checkpoint_changes(
            ow,
            h,
            cfg_ptr,
            old_ptr,
            sn,
            (&raw mut d).cast(),
            &mut got_ch,
            err,
        )
    };
    if rs != SiftStatus::Ok || !got_ch {
        return rs;
    }
    let old = unsafe { &*old_ptr.cast::<SiftScopeMetaC>() };
    let rb = rb_ptr.cast::<CSiftScopeRefreshBudget>();
    let mut ed: *mut SiftScopePairMapC = ptr::null_mut();
    let mut tk = 0u32;
    if d.n > 0 {
        let lim = d.n.min(unsafe { sift_f2s_refresh_member_cap(rb) });
        let pcap = unsafe { sift_f2s_refresh_pair_cap(rb) };
        let mut fl: Vec<SiftScopeMemberKeyC> = Vec::new();
        while tk < lim {
            let rs = unsafe { sift_host_check_interrupts(err) };
            if rs != SiftStatus::Ok {
                unsafe { sift_f2b_hook_checkpoint_diff_free((&raw mut d).cast()) };
                return rs;
            }
            let m_id = unsafe { *d.members.add(tk as usize) };
            let mut pos = 0u32;
            let rs = unsafe { sift_rs_f2a_spm_member_lower_bound(d.live, m_id, &mut pos, err) };
            if rs != SiftStatus::Ok {
                unsafe { sift_f2b_hook_checkpoint_diff_free((&raw mut d).cast()) };
                return rs;
            }
            let live_nmem = unsafe { (*d.live).nmembers };
            let mut sp: SiftScopeMemberSpanC = unsafe { core::mem::zeroed() };
            let w = if pos < live_nmem {
                let rs = unsafe { sift_rs_f2a_spm_member_at(d.live, pos, &mut sp, err) };
                if rs != SiftStatus::Ok {
                    unsafe { sift_f2b_hook_checkpoint_diff_free((&raw mut d).cast()) };
                    return rs;
                }
                if sp.id == m_id { sp.end - sp.first } else { 0 }
            } else {
                0
            };
            if tk > 0 && pcap > 0 && (fl.len() as u64) + w > pcap {
                break;
            }
            for q in sp.first..(sp.first + w) {
                let mut ord = 0u32;
                let mut key = 0i64;
                let rs = unsafe { sift_rs_f2a_spm_ordinal_at(d.live, q, &mut ord, err) };
                if rs != SiftStatus::Ok {
                    unsafe { sift_f2b_hook_checkpoint_diff_free((&raw mut d).cast()) };
                    return rs;
                }
                let rs = unsafe { sift_rs_f2a_spm_key_of(d.live, ord, &mut key, err) };
                if rs != SiftStatus::Ok {
                    unsafe { sift_f2b_hook_checkpoint_diff_free((&raw mut d).cast()) };
                    return rs;
                }
                fl.push(SiftScopeMemberKeyC { member: m_id, key });
            }
            tk += 1;
        }
        let ms = unsafe { sift_pg_pairs_multiset(ow, cfg.spec.cast()) };
        ed = unsafe { sift_spm_build(fl.as_mut_ptr(), fl.len() as u64, ms) };
    }
    let is_rg = d.more || tk < d.n;
    unsafe { *rg = is_rg };
    if is_rg && tk > 0 {
        let live_r = unsafe { &*d.live };
        let cost = CReconcileCost {
            changed_members: d.total_changed_members,
            total_members: d.ckpt_members.max(u64::from(live_r.nmembers)),
            ckpt_pairs: d.ckpt_pairs,
            live_pairs: live_r.npairs,
            granules: if lr != 0 {
                lr
            } else {
                old.hdr.total_granules.max(1)
            },
            rounds: (d.total_changed_members + u64::from(tk) - 1) / u64::from(tk).max(2),
            rebuild_steps: rs_steps,
            can_resume: old.pair_ckpt_v2.len > 0 && (old.hdr.flags & SIFT_SMETA_CODED_MEM) == 0,
            _pad: [0; 7],
        };
        if unsafe { sift_pg_reconcile_should_rebuild(&cost) } {
            if !ed.is_null() {
                let _ = unsafe { sift_rs_f2a_spm_free(ed, err) };
            }
            unsafe { sift_f2b_hook_checkpoint_diff_free((&raw mut d).cast()) };
            if !fb.is_null() {
                unsafe { *fb = c"reconcile_cost".as_ptr() };
            }
            return SiftStatus::Ok;
        }
    }
    let keys_copy = if tk > 0 {
        let p = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                (tk as usize) * 8,
                0,
                false,
                err,
            )
        }
        .cast::<i64>();
        if p.is_null() {
            unsafe { sift_f2b_hook_checkpoint_diff_free((&raw mut d).cast()) };
            return SiftStatus::ErrOom;
        }
        unsafe { ptr::copy_nonoverlapping(d.members, p, tk as usize) };
        p
    } else {
        ptr::null_mut()
    };
    unsafe {
        *eo = ed.cast();
        ptr::write_bytes(ch_ptr.cast::<CConnKeys>(), 0, 1);
        (*ch_ptr.cast::<CConnKeys>()).keys = keys_copy;
        (*ch_ptr.cast::<CConnKeys>()).n = tk;
        sift_f2b_hook_checkpoint_diff_free((&raw mut d).cast());
        *ok_out = true;
    }
    SiftStatus::Ok
}

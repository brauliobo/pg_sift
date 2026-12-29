//! Pure-Rust checkpoint diff & pair reconciliation runtime (split from `v3_rt.rs`).
use super::mem_replace::sift_rs_f2b_mem_open;
use super::pairs_probe::{sift_rs_f2b_build_pairs, sift_rs_f2b_key_map};
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::scan_storage::CSiftScopeStorage;
use super::v3_rt::{
    CReconcileCost, SIFT_SMETA_CODED_MEM, sift_pg_pairs_multiset, sift_pg_pck2_iter_diff_live,
    sift_pg_reconcile_should_rebuild, sift_pg_v3_checkpoint_changes, sift_pg_v3_load_pairs,
    sift_pg_v3_range_resume_start,
};
use crate::c::{sift_host_check_interrupts, sift_host_realloc};
use crate::f2::cube::abi::{
    SiftPairCkptV2HdrC, SiftScopeMemberKeyC, SiftScopeMemberSpanC, SiftScopeMetaC,
    SiftScopePairMapC,
};
use crate::f2::cube::pair_ckpt::sift_rs_f2a_pck2_read_hdr;
use crate::f2::cube::pairmap::{
    sift_rs_f2a_spm_free, sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_member_at,
    sift_rs_f2a_spm_member_lower_bound, sift_rs_f2a_spm_ordinal_at, sift_spm_build,
};
use crate::f2::cube::route_api::sift_scope_member_keys_exact;
use crate::scope::store::Phase;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::refresh::budget::{
    CSiftScopeRefreshBudget, sift_f2s_refresh_member_cap, sift_f2s_refresh_pair_cap,
};
use crate::scope::store::types::sift_pg_scope_am_owner;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
#[repr(C)]
pub(crate) struct CCkptDiff {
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
    cx: *mut sift_abi::HostMemCtx,
}
use crate::shared::CConnKeys;
const _: () = {
    assert!(size_of::<CCkptDiff>() == 72);
    assert!(size_of::<CConnKeys>() == 40);
};
pub(crate) unsafe fn sift_f2b_hook_checkpoint_diff_free(d_ptr: *mut CCkptDiff) {
    let d = unsafe { &mut *d_ptr };
    let mut eb = SiftErrBuf::default();
    unsafe {
        if !d.live.is_null() {
            let _ = crate::status_of(&mut eb, sift_rs_f2a_spm_free(d.live));
        }
        if !d.cx.is_null() {
            let _ = sift_host_pg_mcxt_delete(d.cx, &mut eb);
            d.cx = ptr::null_mut();
        }
    }
}
unsafe extern "C" fn cdiff_cb(arg: *mut c_void, m: i64, _k: i64, _om: u64, _nm: u64) {
    Phase::CkptDiffCb.visit();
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
            pg_global::call(|eb| {
                let nb = (cp as usize) * 8;
                let np = if d.members.is_null() {
                    crate::f2::scope::store::common::host_alloc_cur(nb, false, eb)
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
pub(crate) unsafe fn sift_f2b_hook_checkpoint_diff_run(
    h: *mut c_void,
    ow: *mut c_void,
    cfg_ptr: *const CScopeCfgFull,
    sn: *mut HostSnap,
    old_ptr: *const SiftScopeMetaC,
    wr: bool,
    lim: u32,
    out_ptr: *mut CCkptDiff,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let out = &mut *out_ptr.cast::<CCkptDiff>();
            ptr::write_bytes(out, 0, 1);
            out.limit = lim.max(1);
            *ok_out = false;
            #[cfg(feature = "testing")]
            if crate::scope::store::refresh::parts::sift_test_scope_no_checkpoint_diff
                .load(core::sync::atomic::Ordering::Relaxed)
            {
                return SiftStatus::Ok;
            }
            let old = &*old_ptr.cast::<SiftScopeMetaC>();
            if old.hdr.nkeys > 0 && !sift_scope_member_keys_exact(old_ptr.cast()) {
                return SiftStatus::Ok;
            }
            let cfg = &*cfg_ptr.cast::<CScopeCfgFull>();
            let mut sm = 0i64;
            let mut res = false;
            if old.pair_ckpt_v2.len > 0 {
                let mut hd = SiftPairCkptV2HdrC::default();
                let mut got_hd = false;
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_pck2_read_hdr(&old.pair_ckpt_v2, &mut hd, &mut got_hd)
                ));
                if got_hd {
                    out.ckpt_members = hd.nmembers;
                    out.ckpt_pairs = hd.npairs;
                    if (old.hdr.flags & SIFT_SMETA_CODED_MEM) == 0 {
                        crate::try_status!(crate::status_of(
                            err,
                            sift_pg_v3_range_resume_start(
                                ow,
                                cfg.ord,
                                old_ptr.cast(),
                                sn,
                                &mut sm,
                                &mut res
                            )
                        ));
                    }
                }
            }
            let parent_cx = sift_host_current_mcxt();
            crate::try_status!(sift_pg_mcxt_create(
                parent_cx,
                c"sift scope pair delta checkpoint".as_ptr(),
                false,
                &mut out.cx,
                err,
            ));
            let pv = sift_pg_mcxt_switch(out.cx);
            let mut km = ptr::null_mut();
            let mut status = crate::status_of(
                err,
                sift_rs_f2b_key_map(h.cast(), ow.cast(), cfg.spec.cast(), wr, &mut km),
            );
            if status == SiftStatus::Ok {
                status = if wr {
                    let mut pm = ptr::null_mut();
                    let s = crate::status_of(
                        err,
                        sift_rs_f2b_build_pairs(
                            h.cast(),
                            ow.cast(),
                            cfg_ptr.cast(),
                            sn,
                            km,
                            &mut pm,
                        ),
                    );
                    out.live = pm.cast();
                    s
                } else {
                    crate::status_of(
                        err,
                        sift_pg_v3_load_pairs(
                            h.cast(),
                            ow.cast(),
                            cfg_ptr.cast(),
                            sn,
                            km,
                            false,
                            &mut out.live,
                        ),
                    )
                };
            }
            let (mut op, mut np) = (0u64, 0u64);
            let mut has_iter = false;
            if status == SiftStatus::Ok {
                status = crate::status_of(
                    err,
                    sift_pg_pck2_iter_diff_live(
                        old_ptr.cast(),
                        out.live,
                        res,
                        sm,
                        cdiff_cb,
                        out_ptr.cast(),
                        &mut op,
                        &mut np,
                        &mut has_iter,
                    ),
                );
            }
            let _ = sift_pg_mcxt_switch(pv);
            if status != SiftStatus::Ok {
                let _ = sift_host_pg_mcxt_delete(out.cx, err);
                out.cx = ptr::null_mut();
                return status;
            }
            if !has_iter {
                let _ = sift_host_pg_mcxt_delete(out.cx, err);
                out.cx = ptr::null_mut();
                return SiftStatus::Ok;
            }
            if out.ckpt_pairs == 0 {
                out.ckpt_pairs = op;
            }
            if out.ckpt_members == 0 {
                out.ckpt_members = u64::from((*out.live).nmembers);
            }
            out.resumed = res;
            *ok_out = true;
            SiftStatus::Ok
        }
    })
}
pub(crate) unsafe fn sift_f2b_hook_checkpoint_diff_pairs_run(
    st_ptr: *const CSiftScopeStorage,
    h: *mut c_void,
    store: *mut sift_pg_table::types::CSiftF2Store,
    cfg_ptr: *mut CScopeCfgFull,
    sn: *mut HostSnap,
    old_ptr: *const SiftScopeMetaC,
    rb_ptr: *const CSiftScopeRefreshBudget,
    lr: u64,
    rs_steps: u64,
    ch_ptr: *mut CConnKeys,
    eo: *mut *mut c_void,
    rg: &mut bool,
    fb: &mut *const c_char,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let ow = sift_pg_scope_am_owner(st_ptr);
            *fb = ptr::null();
            *ok_out = false;
            let cfg = &mut *cfg_ptr.cast::<CScopeCfgFull>();
            let mut mem_p = ptr::null_mut();
            crate::try_status!(crate::guard::run_ffi(err, || {
                sift_rs_f2b_mem_open(h.cast(), ow.cast(), store, cfg_ptr.cast(), true, &mut mem_p)
            }));
            cfg.mem = mem_p.cast();
            let mut d: CCkptDiff = core::mem::zeroed();
            let mut got_ch = false;
            let rs = crate::status_of(
                err,
                sift_pg_v3_checkpoint_changes(
                    ow.cast(),
                    h,
                    cfg_ptr.cast(),
                    old_ptr.cast(),
                    sn,
                    (&raw mut d).cast(),
                    &mut got_ch,
                ),
            );
            if rs != SiftStatus::Ok || !got_ch {
                return rs;
            }
            let old = &*old_ptr.cast::<SiftScopeMetaC>();
            let rb = rb_ptr;
            let mut ed: *mut SiftScopePairMapC = ptr::null_mut();
            let mut tk = 0u32;
            if d.n > 0 {
                let lim = d.n.min(sift_f2s_refresh_member_cap(rb));
                let pcap = sift_f2s_refresh_pair_cap(rb);
                let mut fl: Vec<SiftScopeMemberKeyC> = Vec::new();
                while tk < lim {
                    let rs = sift_host_check_interrupts(err);
                    if rs != SiftStatus::Ok {
                        sift_f2b_hook_checkpoint_diff_free(&raw mut d);
                        return rs;
                    }
                    let m_id = *d.members.add(tk as usize);
                    let mut pos = 0u32;
                    let rs = crate::status_of(
                        err,
                        sift_rs_f2a_spm_member_lower_bound(&*d.live, m_id, &mut pos),
                    );
                    if rs != SiftStatus::Ok {
                        sift_f2b_hook_checkpoint_diff_free(&raw mut d);
                        return rs;
                    }
                    let live_nmem = (*d.live).nmembers;
                    let mut sp = SiftScopeMemberSpanC::default();
                    let w = if pos < live_nmem {
                        let rs = crate::status_of(
                            err,
                            sift_rs_f2a_spm_member_at(&*d.live, pos, &mut sp),
                        );
                        if rs != SiftStatus::Ok {
                            sift_f2b_hook_checkpoint_diff_free(&raw mut d);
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
                        let rs = crate::status_of(
                            err,
                            sift_rs_f2a_spm_ordinal_at(&*d.live, q, &mut ord),
                        );
                        if rs != SiftStatus::Ok {
                            sift_f2b_hook_checkpoint_diff_free(&raw mut d);
                            return rs;
                        }
                        let rs =
                            crate::status_of(err, sift_rs_f2a_spm_key_of(d.live, ord, &mut key));
                        if rs != SiftStatus::Ok {
                            sift_f2b_hook_checkpoint_diff_free(&raw mut d);
                            return rs;
                        }
                        fl.push(SiftScopeMemberKeyC { member: m_id, key });
                    }
                    tk += 1;
                }
                let ms = sift_pg_pairs_multiset(ow.cast(), cfg.spec.cast());
                ed = sift_spm_build(fl.as_mut_ptr(), fl.len() as u64, ms);
            }
            let is_rg = d.more || tk < d.n;
            *rg = is_rg;
            if is_rg && tk > 0 {
                let live_r = &*d.live;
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
                    can_resume: old.pair_ckpt_v2.len > 0
                        && (old.hdr.flags & SIFT_SMETA_CODED_MEM) == 0,
                    _pad: [0; 7],
                };
                if sift_pg_reconcile_should_rebuild(&cost) {
                    if !ed.is_null() {
                        let _ = crate::status_of(err, sift_rs_f2a_spm_free(ed));
                    }
                    sift_f2b_hook_checkpoint_diff_free(&raw mut d);

                    *fb = c"reconcile_cost".as_ptr();

                    return SiftStatus::Ok;
                }
            }
            let keys_copy = if tk > 0 {
                let p =
                    crate::f2::scope::store::common::host_alloc_cur((tk as usize) * 8, false, err)
                        .cast::<i64>();
                if p.is_null() {
                    sift_f2b_hook_checkpoint_diff_free(&raw mut d);
                    return SiftStatus::ErrOom;
                }
                ptr::copy_nonoverlapping(d.members, p, tk as usize);
                p
            } else {
                ptr::null_mut()
            };
            *eo = ed.cast();
            ptr::write_bytes(ch_ptr, 0, 1);
            (*ch_ptr).keys = keys_copy;
            (*ch_ptr).n = tk;
            sift_f2b_hook_checkpoint_diff_free(&raw mut d);
            *ok_out = true;
            SiftStatus::Ok
        }
    })
}

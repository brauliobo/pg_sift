//! Pure-Rust checkpoint diff & pair reconciliation runtime (split from `v3_rt.rs`).
use super::mem_replace::sift_rs_f2b_mem_open;

use super::cur_rt::PairJournal;
use super::pg_leaf::{sift_host_current_mcxt, sift_pg_mcxt_create};
use super::v3_rt::{
    CReconcileCost, SIFT_SMETA_CODED_MEM, sift_pg_pairs_multiset, sift_pg_pck2_iter_diff_live,
    sift_pg_reconcile_should_rebuild,
};
use crate::c::sift_host_realloc;
use crate::f2::cube::abi::{
    SiftPairCkptV2HdrC, SiftScopeMemberKeyC, SiftScopeMemberSpanC, SiftScopeMetaC, SiftScopePairMapC,
};
use crate::f2::cube::pair_ckpt::sift_rs_f2a_pck2_read_hdr;
use crate::f2::cube::pairmap::{
    sift_rs_f2a_spm_free, sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_member_at, sift_rs_f2a_spm_member_lower_bound,
    sift_rs_f2a_spm_ordinal_at, sift_spm_build,
};
use crate::f2::cube::route_api::sift_scope_member_keys_exact;
use crate::scope::store::Phase;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::refresh::budget::CSiftScopeRefreshBudget;
use crate::shared::SiftConnKeysC;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostSnap, SiftStatus};
use sift_f2_scope_store::refresh::CheckpointDiff;
#[repr(C)]
pub(crate) struct CCkptDiff {
    members: *mut i64,
    pub(super) n: u32,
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
    pub(super) cx: *mut sift_abi::HostMemCtx,
}
sift_pg_base::from_zeros!(CCkptDiff);
const _: () = {
    assert!(size_of::<CCkptDiff>() == 72);
};
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_scope_no_checkpoint_diff: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
crate::scope::store::pg::pg_safe_fns! {
    pub(super) free_checkpoint(d: &mut CCkptDiff) -> Result<(), sift_host::SiftError> => { let res = if !d.live.is_null() { sift_rs_f2a_spm_free(d.live) } else { Ok(()) }; if !d.cx.is_null() { sift_pg_base::pg::mcxt::pg_mcxt_delete((d.cx).cast()); d.cx = ptr::null_mut(); } res };
}
crate::scope::store::pg::pg_safe_fns! {
    note_changed_member(d: &mut CCkptDiff, m: i64) -> Result<(), sift_host::SiftError> => {
        Phase::CkptDiffCb.visit();
        if d.have_last_diff && d.last_diff_member == m {
            return Ok(());
        }
        d.have_last_diff = true;
        d.last_diff_member = m;
        d.total_changed_members += 1;
        if d.more {
            return Ok(());
        }
        if d.n == d.limit {
            d.more = true;
            return Ok(());
        }
        if d.n == d.cap {
            let cp = if d.cap != 0 { d.cap * 2 } else { 32 }.min(d.limit);
            {
                sift_pg_base::guard::call_host(|eb| {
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
                })?;
            }
        }
        {
            *d.members.add(d.n as usize) = m
        };
        d.n += 1;
        Ok(())
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) checkpoint_diff(
    heap: &sift_abi::HostRel,
    owner: &sift_abi::HostRel,
    cfg: &CScopeCfgFull,
    snap: &HostSnap,
    old: &SiftScopeMetaC,
    write: bool,
) -> Result<Option<CCkptDiff>, sift_host::SiftError> => {
        let mut out: CCkptDiff = sift_pg_base::zero::FromZeros::new_zeroed();
        out.limit = CSiftScopeRefreshBudget::default().member_cap().max(1);
        #[cfg(feature = "testing")]
        if sift_test_scope_no_checkpoint_diff.load(core::sync::atomic::Ordering::Relaxed) {
            return Ok(None);
        }
        if old.hdr.nkeys > 0 && !sift_scope_member_keys_exact(old) {
            return Ok(None);
        }
        let mut resume = None;
        if old.pair_ckpt_v2.len() > 0 {
            let mut hd = SiftPairCkptV2HdrC::default();
            let mut got_hd = false;
            sift_rs_f2a_pck2_read_hdr(old.pair_ckpt_v2.get(), &mut hd, &mut got_hd)?;
            if got_hd {
                out.ckpt_members = hd.nmembers;
                out.ckpt_pairs = hd.npairs;
                if (old.hdr.flags & SIFT_SMETA_CODED_MEM) == 0 {
                    resume = PairJournal::new(owner, cfg.ord, old, snap).resume_start()?;
                }
            }
        }
        let parent_cx = sift_host_current_mcxt();
        sift_pg_base::guard::call_host(|err| {
            sift_pg_mcxt_create(
                sift_pg_base::pg::context(parent_cx),
                c"sift scope pair delta checkpoint".as_ptr(),
                false,
                &mut out.cx,
                err,
            )
        })?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(out.cx);
        let (mut op, mut np) = (0u64, 0u64);
        let mut has_iter = false;
        let diff_res: Result<(), sift_host::SiftError> = (|| {
            out.live = if write {
                super::pair_pages_rt::build_pairs(heap, owner, cfg, &*snap.as_ptr())?
            } else {
                let km = super::pairs_rt::key_map(heap.as_ptr(), owner.as_ptr(), &*cfg.spec, false)?;
                super::twohop_rt::load_pairs(heap, owner, cfg, &*snap.as_ptr(), km.as_mut(), false)?
            };
            sift_pg_pck2_iter_diff_live(
                old,
                &*out.live,
                resume.is_some(),
                resume.unwrap_or_default(),
                &mut |member| note_changed_member(&mut out, member),
                &mut op,
                &mut np,
                &mut has_iter,
            )
        })();
        drop(_mcxt);
        if let Err(e) = diff_res {
            sift_pg_base::pg::mcxt::pg_mcxt_delete((out.cx).cast());
            return Err(e);
        }
        if !has_iter {
            sift_pg_base::pg::mcxt::pg_mcxt_delete((out.cx).cast());
            return Ok(None);
        }
        if out.ckpt_pairs == 0 {
            out.ckpt_pairs = op;
        }
        if out.ckpt_members == 0 {
            out.ckpt_members = u64::from((*out.live).nmembers);
        }
        out.resumed = resume.is_some();
        Ok(Some(out))
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) checkpoint_pairs(owner: &sift_abi::HostRel, heap: &sift_abi::HostRel, store: Option<&sift_pg_table::types::CSiftF2Store>, cfg: &mut CScopeCfgFull, snap: &HostSnap, old: &SiftScopeMetaC, budget: &CSiftScopeRefreshBudget, live_rows: u64, rebuild_steps: u64, changed: &mut SiftConnKeysC, edits: &mut Option<&mut SiftScopePairMapC>,) -> Result<CheckpointDiff, sift_host::SiftError> => { let mut mem = ptr::null_mut(); sift_rs_f2b_mem_open(&*heap.as_ptr(), &*owner.as_ptr(), store, cfg, true, &mut mem)?; cfg.mem = mem.cast(); let journal = PairJournal::new(owner, cfg.ord, old, snap); let Some(mut d) = journal.checkpoint_changes(heap, cfg)? else { return Ok(CheckpointDiff::Failed(None)); }; let result = reconcile(&d, owner, cfg, old, budget, live_rows, rebuild_steps, changed, edits); let free_r = free_checkpoint(&mut d); let out = result?; free_r?; Ok(out) };
}
crate::scope::store::pg::pg_safe_fns! {
    reconcile(
    d: &CCkptDiff,
    owner: &sift_abi::HostRel,
    cfg: &CScopeCfgFull,
    old: &SiftScopeMetaC,
    budget: &CSiftScopeRefreshBudget,
    live_rows: u64,
    rebuild_steps: u64,
    changed: &mut SiftConnKeysC,
    edits: &mut Option<&mut SiftScopePairMapC>,
) -> Result<CheckpointDiff, sift_host::SiftError> => {
        let mut ed: *mut SiftScopePairMapC = ptr::null_mut();
        let mut tk = 0u32;
        if d.n > 0 {
            let lim = d.n.min(budget.member_cap());
            let pcap = budget.pair_cap();
            let mut fl: Vec<SiftScopeMemberKeyC> = Vec::new();
            for &m_id in sift_pg_base::guard::opt_slice(d.members, lim as usize) {
                sift_pg_base::pg::check_interrupts()?;
                let mut pos = 0u32;
                sift_rs_f2a_spm_member_lower_bound(&*d.live, m_id, &mut pos)?;
                let live_nmem = (*d.live).nmembers;
                let mut sp = SiftScopeMemberSpanC::default();
                let w = if pos < live_nmem {
                    sift_rs_f2a_spm_member_at(&*d.live, pos, &mut sp)?;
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
                    sift_rs_f2a_spm_ordinal_at(&*d.live, q, &mut ord)?;
                    sift_rs_f2a_spm_key_of(&*d.live, ord, &mut key)?;
                    fl.push(SiftScopeMemberKeyC { member: m_id, key });
                }
                tk += 1;
            }
            let ms = sift_pg_pairs_multiset(&*owner.as_ptr().cast(), &*cfg.spec.cast());
            ed = sift_spm_build(fl.as_mut_ptr(), fl.len() as u64, ms);
        }
        let ranged = d.more || tk < d.n;
        if ranged && tk > 0 {
            let live_r = &*d.live;
            let cost = CReconcileCost {
                changed_members: d.total_changed_members,
                total_members: d.ckpt_members.max(u64::from(live_r.nmembers)),
                ckpt_pairs: d.ckpt_pairs,
                live_pairs: live_r.npairs,
                granules: if live_rows != 0 { live_rows } else { old.hdr.total_granules.max(1) },
                rounds: (d.total_changed_members + u64::from(tk) - 1) / u64::from(tk).max(2),
                rebuild_steps,
                can_resume: old.pair_ckpt_v2.len() > 0 && (old.hdr.flags & SIFT_SMETA_CODED_MEM) == 0,
                _pad: [0; 7],
            };
            if sift_pg_reconcile_should_rebuild(&cost) {
                if !ed.is_null() {
                    sift_rs_f2a_spm_free(ed)?;
                }
                return Ok(CheckpointDiff::Failed(Some(c"reconcile_cost")));
            }
        }
        let keys_copy = if tk > 0 {
            let p = crate::f2::scope::store::common::host_palloc((tk as usize) * 8, false)?.cast::<i64>();
            sift_pg_base::guard::copy_opt(d.members, p, tk as usize);
            p
        } else {
            ptr::null_mut()
        };
        *edits = ed.as_mut();
        *changed = SiftConnKeysC { keys: keys_copy, n: tk, ..Default::default() };
        Ok(if ranged { CheckpointDiff::Range { changed: tk } } else { CheckpointDiff::Whole { changed: tk } })
    };
}

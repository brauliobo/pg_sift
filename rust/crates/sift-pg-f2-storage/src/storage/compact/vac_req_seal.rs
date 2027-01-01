use crate::f2::storage::abi::base::{CPartDesc, pg_free};
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};

pub use crate::f2::storage::compact::runner::pg_try::CSiftCompactGroup;
use crate::f2::storage::l0::delvec::dv_delta_exports::sift_r3_dv_refresh_desc;
use crate::f2::storage::l0::delvec::dv_exports::{dv_settle_part_impl, sift_dv_settle_due};
use crate::f2::storage::part::vis::{sift_part_seal_due, sift_rs_part_try_seal};
use crate::f2::storage::root::pg_prims::{
    VacReadGuard, meta_manifest_version, mf_find_entry, mf_read_parts, mf_read_range, pace_pay,
    sift_f2_pg_maint_step_budget_spent, sift_f2_pg_mf_commit_update_try, vac_delay_point,
};
use crate::guard::opt_slice;
use core::cell::RefCell;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_compact::vac::request::{
    AskedKey, MaintReqQueue, SealPartSummary, VacSealHost, apply_settle_or_seal_parts, find_hopeless_light_groups,
    scan_unsealed_parts, select_settled_l0_indices,
};
use sift_host::SiftError;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::{LockMode, PartLock};

const _: () = assert!(core::mem::size_of::<CSiftCompactGroup>() == 24);
use crate::f2::storage::compact::runner::vac::req_plan_api::vac_maint_enq_one_try;
use crate::host::CMaintReq;
sift_pg_base::pg_backend_local! {
    static REQ_QUEUE: RefCell<MaintReqQueue<CMaintReq>> = RefCell::new(MaintReqQueue::new());
}
/* ---- 1. vacuum/request.c ---- */
pub(crate) fn sift_rs_vac_req_push(req: CMaintReq) -> bool {
    let key = AskedKey { rel: req.rel, kind: req.kind as i32, part_id: req.part_id };
    REQ_QUEUE.with(|q| q.borrow_mut().insert_or_merge(key, req, CMaintReq::merge))
}
pub(crate) fn sift_rs_vac_req_drain(mode: c_int) -> Result<(), SiftError> {
    if mode == 0 {
        REQ_QUEUE.with(|q| q.borrow_mut().clear_all());
        return Ok(());
    }
    let items = REQ_QUEUE.with(|q| q.borrow_mut().drain_all());
    let is_prepare = mode == 2;
    for mut item in items {
        unsafe {
            vac_maint_enq_one_try(&mut item.request, is_prepare)?;
        }
    }
    Ok(())
}
pub fn sift_f2_vac_clear_asked_rel(relid: u32) {
    REQ_QUEUE.with(|q| q.borrow_mut().clear_rel(relid));
}
#[cfg(feature = "testing")]
pub fn sift_f2_vac_asked(relid: u32, kind: c_int) -> c_int {
    REQ_QUEUE.with(|q| q.borrow().count_asked(relid, kind))
}
/* ---- 2. Direct Rust vacuum/seal.c (replaces src/col/f2/vacuum/seal.c) ---- */
use sift_abi::format::SIFT_PART_FLAG_ALL_VISIBLE;
struct RustSealHost<'a> {
    rel: &'a HostRel,
    part_id: u32,
    dv_horizon: u64,
    hc: Option<&'a mut crate::host::CXidHorizonCache>,
    parts: &'a [CPartDesc],
    work: Vec<CPartDesc>,
    update: Vec<CPartDesc>,
    expect: Vec<CPartDesc>,
    release: crate::storage::compact::Released,
}
impl Drop for RustSealHost<'_> {
    fn drop(&mut self) {
        if !self.release.ext.is_null() {
            unsafe { pg_free(self.release.ext) };
        }
    }
}
impl VacSealHost for RustSealHost<'_> {
    fn try_seal_part(&mut self, part_idx: usize) -> Result<bool, SiftError> {
        let hc = self.hc.as_deref_mut().map(|h| unsafe { &mut *ptr::from_mut(h).cast() });
        unsafe { sift_rs_part_try_seal(self.rel, self.part_id, &mut self.work[part_idx], hc) }
    }
    fn dv_refresh_and_settle_due(&mut self, part_idx: usize) -> Result<bool, SiftError> {
        let mut cur = self.work[part_idx];
        let mut len_out = 0u32;
        unsafe { sift_r3_dv_refresh_desc(self.rel, &mut cur, &mut len_out) }?;
        let due = unsafe { sift_dv_settle_due(&cur, self.dv_horizon) };
        if due {
            self.work[part_idx] = cur;
        }
        Ok(due)
    }
    fn dv_settle_part(&mut self, part_idx: usize) -> Result<(), SiftError> {
        unsafe {
            dv_settle_part_impl(
                self.rel,
                self.part_id,
                &mut self.work[part_idx],
                self.dv_horizon,
                &mut self.release.ext,
                &mut self.release.n,
            )
        }?;
        Ok(())
    }
    fn seal_due(&mut self, part_idx: usize) -> Result<bool, SiftError> {
        Ok(sift_part_seal_due(&self.work[part_idx], self.dv_horizon))
    }
    fn mark_all_visible(&mut self, part_idx: usize) {
        self.work[part_idx].flags |= SIFT_PART_FLAG_ALL_VISIBLE as u16;
    }
    fn record_update(&mut self, part_idx: usize) {
        self.expect.push(self.parts[part_idx]);
        self.update.push(self.work[part_idx]);
    }
}
fn summarize_parts(parts: &[CPartDesc]) -> Vec<SealPartSummary> {
    parts
        .iter()
        .map(|p| SealPartSummary { part_gen: p.part_gen, header_blk: p.header_blk, dv_blk: p.dv_blk, flags: p.flags })
        .collect()
}

fn settle_or_seal_parts_impl(
    rel: &HostRel,
    cand: &CSiftPartitionEntry,
    all: bool,
    gens: &[u64],
    settle_dv: bool,
    dv_horizon: u64,
    seal_hc: Option<&mut crate::host::CXidHorizonCache>,
    prechecked: &[(u64, u32)],
) -> Result<(), SiftError> {
    unsafe {
        if !all && gens.is_empty() {
            return Ok(());
        }
        let _lock = PartLock::Change.of(rel, cand.part_id).hold(LockMode::EXCLUSIVE)?;
        let Some(e) = mf_find_entry(rel, cand.part_id, &cand.key_lo)? else {
            return Ok(());
        };
        let own = mf_read_parts(rel, &e)?;
        let ptr: *const CPartDesc = own.as_ptr().cast();
        let parts = opt_slice(ptr, own.len());
        let sums = summarize_parts(parts);
        let has_hc = seal_hc.is_some();
        let mut host = RustSealHost {
            rel,
            part_id: e.part_id as u32,
            dv_horizon,
            hc: seal_hc,
            parts,
            work: parts.to_vec(),
            update: Vec::new(),
            expect: Vec::new(),
            release: Default::default(),
        };
        let nupd = apply_settle_or_seal_parts(&mut host, &sums, all, gens, settle_dv, has_hc, prechecked)?;
        if nupd > 0 {
            sift_pg_base::host_result!(sift_f2_pg_mf_commit_update_try(
                rel.as_ptr(),
                e.part_id,
                e.key_lo.as_ptr(),
                host.update.as_ptr(),
                host.expect.as_ptr(),
                host.update.len() as i32,
                host.release.ext,
                host.release.n
            ))?;
        }
        Ok(())
    }
}
fn seal_one_partition(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    horizon: u64,
    hc: &mut crate::host::CXidHorizonCache,
) -> Result<bool, SiftError> {
    unsafe {
        vac_delay_point()?;
        let own = mf_read_parts(rel, entry)?;
        let ptr: *const CPartDesc = own.as_ptr().cast();
        let parts = opt_slice(ptr, own.len());
        let sums = summarize_parts(parts);
        let mut host = RustSealHost {
            rel,
            part_id: entry.part_id as u32,
            dv_horizon: horizon,
            hc: Some(hc),
            parts,
            work: parts.to_vec(),
            update: Vec::new(),
            expect: Vec::new(),
            release: Default::default(),
        };
        let scan = scan_unsealed_parts(&mut host, &sums)?;
        drop(host);
        if scan.needs_commit {
            settle_or_seal_parts_impl(rel, entry, true, &[], true, horizon, None, &scan.sealable)?;
        }
        pace_pay()?;
        Ok(scan.all_settled)
    }
}

pub fn settle_or_seal_parts_entry(
    rel: &HostRel,
    cand: &CSiftPartitionEntry,
    only: Option<&[u64]>,
    horizon: u64,
    seal: &mut crate::host::CXidHorizonCache,
) -> Result<(), SiftError> {
    settle_or_seal_parts_impl(
        rel,
        cand,
        only.is_none(),
        only.unwrap_or_default(),
        only.is_some(),
        horizon,
        Some(seal),
        &[],
    )
}
fn seal_parts_entry(
    rel: &HostRel,
    horizon: u64,
    target: Option<&CSiftPartitionEntry>,
    settled_version: Option<&mut u64>,
) -> Result<(), SiftError> {
    unsafe {
        let _vguard = VacReadGuard::begin(rel)?;
        let mut hc: crate::host::CXidHorizonCache = sift_pg_base::zero::FromZeros::new_zeroed();
        (crate::host::bindings().crt.sift_xid_horizon_init)(
            &mut hc,
            sift_pg_core::sys::common::CFullTransactionId { value: horizon },
        );
        match target {
            None => {
                let mr = mf_read_range(rel, None, None)?;
                let mut all_settled = true;
                for entry in mr.iter() {
                    if sift_f2_pg_maint_step_budget_spent() {
                        all_settled = false;
                        break;
                    }
                    all_settled &= seal_one_partition(rel, entry, horizon, &mut hc)?;
                }
                if all_settled
                    && let Some(ver) = settled_version
                    && meta_manifest_version(rel)? == mr.version()
                {
                    *ver = mr.version();
                }
            }
            Some(t) => {
                if !sift_f2_pg_maint_step_budget_spent()
                    && let Some(fresh) = mf_find_entry(rel, t.part_id, &t.key_lo)?
                {
                    let _ = seal_one_partition(rel, &fresh, horizon, &mut hc)?;
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_f2_vac_seal_parts(rel: &HostRel, horizon: u64, target: Option<&CSiftPartitionEntry>) -> u64 {
    let mut settled = 0;
    unsafe { pg_result(rel.as_ptr(), || seal_parts_entry(rel, horizon, target, Some(&mut settled))) };
    settled
}
pub(crate) fn sift_rs_vac_filter_settled_l0(
    parts: &[CSiftPartDesc],
    settled: &[bool],
    l0_max: u32,
) -> Option<(Vec<CSiftPartDesc>, bool)> {
    let levels: Vec<_> = parts.iter().map(|p| p.level).collect();
    let (indices, crowded) = select_settled_l0_indices(&levels, settled, l0_max)?;
    Some((indices.into_iter().map(|i| parts[i]).collect(), crowded))
}
pub(crate) unsafe fn sift_rs_vac_drop_hopeless_light(
    mode: c_int,
    compact_flags: u8,
    gs: &mut [CSiftCompactGroup],
    parts: &[CSiftPartDesc],
    settled: &[bool],
) -> usize {
    unsafe {
        let ng = gs.len();
        if ng == 0 {
            return 0;
        }
        let (ps, ss) = (parts, settled);
        let g_sums: Vec<(bool, usize, u64)> = gs
            .iter()
            .map(|g| {
                let gen0 = if g.n > 0 && !g.gens.is_null() { *g.gens } else { 0 };
                (g.join, g.n.max(0) as usize, gen0)
            })
            .collect();
        let p_settled: Vec<(u64, bool)> = ps.iter().zip(ss.iter()).map(|(p, &s)| (p.part_gen, s)).collect();
        let keep = find_hopeless_light_groups(mode, compact_flags, &g_sums, &p_settled);
        let mut out_idx = 0usize;
        for k in 0..ng {
            if keep[k] {
                gs[out_idx] = gs[k];
                out_idx += 1;
            } else if !gs[k].gens.is_null() {
                pg_free(gs[k].gens);
            }
        }
        out_idx
    }
}

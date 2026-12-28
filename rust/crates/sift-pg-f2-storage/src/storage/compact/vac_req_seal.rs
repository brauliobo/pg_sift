use crate::f2::storage::abi::base::{CExtent, CPartDesc, pg_free};
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::{PgFreePtr, invalid_err};
use crate::f2::storage::compact::xform::ops::pg_dup_array;
use crate::f2::storage::l0::delvec::dv_delta_exports::sift_r3_dv_refresh_desc;
use crate::f2::storage::l0::delvec::dv_exports::{sift_dv_settle_due, sift_r3_dv_settle_part};
use crate::f2::storage::part::vis::{sift_part_seal_due, sift_rs_part_try_seal};
use crate::f2::storage::root::pg_prims::{
    PartChangeLockGuard, VacReadGuard, meta_manifest_version, mf_find_entry, mf_read_parts,
    mf_read_range, pace_pay, sift_f2_pg_maint_step_budget_spent, sift_f2_pg_mf_commit_update_try,
    vac_delay_point,
};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::sift_xid_horizon_init;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_compact::vac::request::{
    AskedKey, MaintReqQueue, SealPartSummary, VacSealHost, apply_settle_or_seal_parts,
    find_hopeless_light_groups, scan_unsealed_parts, select_settled_l0_indices,
};
use sift_host::SiftError;
use sift_pg_base::pg::frame::pg_result;
/// C-ABI mirror of `SiftVacSealable` (`src/col/f2/vacuum/int.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftVacSealable {
    pub part_gen: u64,
    pub header_blk: u32,
    pub _pad: u32,
}
pub use crate::f2::storage::compact::runner::pg_try::CSiftCompactGroup;
const _: () = assert!(core::mem::size_of::<CSiftVacSealable>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftCompactGroup>() == 24);
use crate::f2::storage::compact::runner::vac::req_plan_api::vac_maint_enq_one_try;
use crate::host::sift_maint_req_merge;
sift_pg_base::pg_backend_local! {
    static REQ_QUEUE: RefCell<MaintReqQueue> = RefCell::new(MaintReqQueue::new());
}
/* ---- 1. vacuum/request.c ---- */
pub(crate) unsafe fn sift_rs_vac_req_push(
    db: u32,
    rel: u32,
    kind: c_int,
    part_id: u64,
    req_bytes: *const u8,
    req_size: usize,
    inserted_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        if req_bytes.is_null() || req_size == 0 {
            return Err(invalid_err("null req_bytes"));
        }
        let slice = opt_slice(req_bytes, req_size);
        let key = AskedKey { rel, kind, part_id };
        let inserted = REQ_QUEUE.with(|q| {
            q.borrow_mut()
                .insert_or_merge(key, db, slice.to_vec(), |prev, incoming| {
                    sift_maint_req_merge(prev.as_mut_ptr().cast(), incoming.as_ptr().cast());
                })
        });
        sift_pg_base::guard::write_opt(inserted_out, inserted);
        Ok(())
    }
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
            vac_maint_enq_one_try(
                item.raw.as_mut_ptr().cast(),
                item.key.kind,
                item.db,
                is_prepare,
            )?;
        }
    }
    Ok(())
}
pub(crate) fn sift_f2_vac_clear_asked_rel(relid: u32) {
    REQ_QUEUE.with(|q| q.borrow_mut().clear_rel(relid));
}
#[cfg(feature = "testing")]
pub(crate) fn sift_f2_vac_asked(relid: u32, kind: c_int) -> c_int {
    REQ_QUEUE.with(|q| q.borrow().count_asked(relid, kind))
}
/* ---- 2. Direct Rust vacuum/seal.c (replaces src/col/f2/vacuum/seal.c) ---- */
use sift_abi::format::SIFT_PART_FLAG_ALL_VISIBLE;
struct RustSealHost<'a> {
    rel: *mut HostRel,
    part_id: u32,
    dv_horizon: u64,
    hc: *mut c_void,
    parts: &'a [CPartDesc],
    work: Vec<CPartDesc>,
    update: Vec<CPartDesc>,
    expect: Vec<CPartDesc>,
    release: *mut CExtent,
    nrelease: c_int,
}
impl Drop for RustSealHost<'_> {
    fn drop(&mut self) {
        if !self.release.is_null() {
            unsafe { pg_free(self.release) };
            self.release = ptr::null_mut();
        }
    }
}
impl VacSealHost for RustSealHost<'_> {
    fn try_seal_part(&mut self, part_idx: usize) -> Result<bool, SiftError> {
        let mut out = false;
        unsafe {
            sift_rs_part_try_seal(
                self.rel,
                self.part_id,
                &mut self.work[part_idx],
                self.hc,
                &mut out,
            )
        }?;
        Ok(out)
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
            sift_r3_dv_settle_part(
                self.rel,
                self.part_id,
                &mut self.work[part_idx],
                self.dv_horizon,
                &mut self.release,
                &mut self.nrelease,
            )
        }?;
        Ok(())
    }
    fn seal_due(&mut self, part_idx: usize) -> Result<bool, SiftError> {
        Ok(unsafe { sift_part_seal_due(&self.work[part_idx], self.dv_horizon) })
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
        .map(|p| SealPartSummary {
            part_gen: p.part_gen,
            header_blk: p.header_blk,
            dv_blk: p.dv_blk,
            flags: p.flags,
        })
        .collect()
}
struct SettleOrSealPartsImplArgs<'a0, 'a1, 'a2> {
    rel: *mut HostRel,
    cand: &'a0 CSiftPartitionEntry,
    all: bool,
    gens: &'a1 [u64],
    settle_dv: bool,
    dv_horizon: u64,
    seal_hc: *mut c_void,
    prechecked: &'a2 [(u64, u32)],
}
fn settle_or_seal_parts_impl(
    SettleOrSealPartsImplArgs {
        rel,
        cand,
        all,
        gens,
        settle_dv,
        dv_horizon,
        seal_hc,
        prechecked,
    }: SettleOrSealPartsImplArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        if !all && gens.is_empty() {
            return Ok(());
        }
        let _lock = PartChangeLockGuard::acquire(rel, cand.part_id)?;
        let Some(e) = mf_find_entry(rel, cand.part_id, cand.key_lo.as_ptr())? else {
            return Ok(());
        };
        let (parts_ptr, np) = mf_read_parts(rel, &e)?;
        let _parts_guard = PgFreePtr(parts_ptr.cast());
        let parts = opt_slice(parts_ptr, np.max(0) as usize);
        let sums = summarize_parts(parts);
        let mut host = RustSealHost {
            rel,
            part_id: e.part_id as u32,
            dv_horizon,
            hc: seal_hc,
            parts,
            work: parts.to_vec(),
            update: Vec::new(),
            expect: Vec::new(),
            release: ptr::null_mut(),
            nrelease: 0,
        };
        let nupd = apply_settle_or_seal_parts(
            &mut host,
            &sums,
            all,
            gens,
            settle_dv,
            !seal_hc.is_null(),
            prechecked,
        )?;
        if nupd > 0 {
            let mut eb = SiftErrBuf::default();
            let st = sift_f2_pg_mf_commit_update_try(
                rel,
                e.part_id,
                e.key_lo.as_ptr(),
                host.update.as_ptr(),
                host.expect.as_ptr(),
                host.update.len() as i32,
                host.release,
                host.nrelease,
                &mut eb,
            );
            sift_pg_base::pg::error::check_status(st, &eb)?;
        }
        Ok(())
    }
}
fn seal_one_partition(
    rel: *mut HostRel,
    entry: &CSiftPartitionEntry,
    horizon: u64,
    hc: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        vac_delay_point()?;
        let (parts_ptr, np) = mf_read_parts(rel, entry)?;
        let _parts_guard = PgFreePtr(parts_ptr.cast());
        let parts = opt_slice(parts_ptr, np.max(0) as usize);
        let sums = summarize_parts(parts);
        let mut host = RustSealHost {
            rel,
            part_id: entry.part_id as u32,
            dv_horizon: horizon,
            hc,
            parts,
            work: parts.to_vec(),
            update: Vec::new(),
            expect: Vec::new(),
            release: ptr::null_mut(),
            nrelease: 0,
        };
        let scan = scan_unsealed_parts(&mut host, &sums)?;
        drop(host);
        drop(_parts_guard);
        if scan.needs_commit {
            settle_or_seal_parts_impl(SettleOrSealPartsImplArgs {
                rel,
                cand: entry,
                all: true,
                gens: &[],
                settle_dv: true,
                dv_horizon: horizon,
                seal_hc: ptr::null_mut(),
                prechecked: &scan.sealable,
            })?;
        }
        pace_pay()?;
        Ok(scan.all_settled)
    }
}
struct SettleOrSealPartsEntryArgs<'a0, 'a1> {
    rel: *mut HostRel,
    cand: &'a0 CSiftPartitionEntry,
    all: bool,
    gens: *const u64,
    ngens: c_int,
    settle_dv: bool,
    dv_horizon: u64,
    seal_hc: *mut c_void,
    prechecked: &'a1 [CSiftVacSealable],
}
fn settle_or_seal_parts_entry(
    SettleOrSealPartsEntryArgs {
        rel,
        cand,
        all,
        gens,
        ngens,
        settle_dv,
        dv_horizon,
        seal_hc,
        prechecked,
    }: SettleOrSealPartsEntryArgs<'_, '_>,
) -> Result<(), SiftError> {
    let (c, gs, pcs) = unsafe {
        (
            cand,
            if all {
                &[]
            } else {
                opt_slice(gens, ngens.max(0) as usize)
            },
            prechecked,
        )
    };
    let pre_pairs: Vec<(u64, u32)> = pcs.iter().map(|s| (s.part_gen, s.header_blk)).collect();
    settle_or_seal_parts_impl(SettleOrSealPartsImplArgs {
        rel,
        cand: c,
        all,
        gens: gs,
        settle_dv,
        dv_horizon,
        seal_hc,
        prechecked: &pre_pairs,
    })
}
fn seal_parts_entry(
    rel: *mut HostRel,
    horizon: u64,
    target: *const CSiftPartitionEntry,
    settled_version: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let _vguard = VacReadGuard::begin(rel)?;
        let mut hc_buf = [0u64; 66];
        sift_xid_horizon_init(
            hc_buf.as_mut_ptr().cast(),
            sift_pg_core::sys::common::CFullTransactionId { value: horizon },
        );
        let hc_ptr = hc_buf.as_mut_ptr().cast::<c_void>();
        if target.is_null() {
            let mr = mf_read_range(rel, ptr::null(), ptr::null())?;
            let _entries_guard = PgFreePtr(mr.entries.cast());
            let entries = opt_slice(mr.entries, mr.n.max(0) as usize);
            let mut all_settled = true;
            for entry in entries {
                if sift_f2_pg_maint_step_budget_spent() {
                    all_settled = false;
                    break;
                }
                all_settled &= seal_one_partition(rel, entry, horizon, hc_ptr)?;
            }
            if all_settled
                && !settled_version.is_null()
                && meta_manifest_version(rel)? == mr.version
            {
                *settled_version = mr.version;
            }
        } else if !sift_f2_pg_maint_step_budget_spent() {
            let t = &*target;
            if let Some(fresh) = mf_find_entry(rel, t.part_id, t.key_lo.as_ptr())? {
                let _ = seal_one_partition(rel, &fresh, horizon, hc_ptr)?;
            }
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftF2VacSettleOrSealPartsArgs {
    pub rel: *mut HostRel,
    pub cand: *const CSiftPartitionEntry,
    pub all: bool,
    pub gens: *const u64,
    pub ngens: c_int,
    pub settle_dv: bool,
    pub dv_horizon: u64,
    pub seal_hc: *mut c_void,
    pub prechecked: *const CSiftVacSealable,
    pub nprechecked: c_int,
}
pub unsafe fn sift_f2_vac_settle_or_seal_parts(
    SiftF2VacSettleOrSealPartsArgs {
        rel,
        cand,
        all,
        gens,
        ngens,
        settle_dv,
        dv_horizon,
        seal_hc,
        prechecked,
        nprechecked,
    }: SiftF2VacSettleOrSealPartsArgs,
) {
    unsafe {
        pg_result(rel, || {
            settle_or_seal_parts_entry(SettleOrSealPartsEntryArgs {
                rel,
                cand: &*cand,
                all,
                gens,
                ngens,
                settle_dv,
                dv_horizon,
                seal_hc,
                prechecked: opt_slice(prechecked, nprechecked.max(0) as usize),
            })
        });
    }
}
pub unsafe fn sift_f2_vac_seal_parts(
    rel: *mut HostRel,
    horizon: u64,
    target: *const CSiftPartitionEntry,
    settled_version: *mut u64,
) {
    unsafe {
        sift_pg_base::guard::write_opt(settled_version, 0);
        pg_result(rel, || {
            seal_parts_entry(rel, horizon, target, settled_version)
        });
    }
}
/* ---- 3. vacuum/plan.c ---- */
pub(crate) struct SiftRsVacFilterSettledL0Args {
    pub(crate) parts: *const CSiftPartDesc,
    pub(crate) settled: *const bool,
    pub(crate) np: c_int,
    pub(crate) l0_max: u32,
    pub(crate) filtered_out: *mut *mut CSiftPartDesc,
    pub(crate) nfiltered_out: *mut c_int,
    pub(crate) crowded_out: *mut bool,
    pub(crate) applied_out: *mut bool,
}
pub(crate) unsafe fn sift_rs_vac_filter_settled_l0(
    SiftRsVacFilterSettledL0Args {
        parts,
        settled,
        np,
        l0_max,
        filtered_out,
        nfiltered_out,
        crowded_out,
        applied_out,
    }: SiftRsVacFilterSettledL0Args,
) -> Result<(), SiftError> {
    unsafe {
        let (f_out, nf_out, cr_out, ap_out) = (
            filtered_out.as_mut(),
            nfiltered_out.as_mut(),
            crowded_out.as_mut(),
            applied_out.as_mut(),
        );
        let (Some(f_out), Some(nf_out), Some(cr_out), Some(ap_out)) =
            (f_out, nf_out, cr_out, ap_out)
        else {
            return Err(invalid_err("null filter_settled_l0 arg"));
        };
        let n = np.max(0) as usize;
        let (ps, ss) = (opt_slice(parts, n), opt_slice(settled, n));
        let levels: Vec<u8> = ps.iter().map(|p| p.level).collect();
        if let Some((indices, crowded)) = select_settled_l0_indices(&levels, ss, l0_max) {
            let kept: Vec<CSiftPartDesc> = indices.into_iter().map(|i| ps[i]).collect();
            *f_out = pg_dup_array(&kept)?;
            *nf_out = kept.len() as i32;
            *cr_out = crowded;
            *ap_out = true;
        } else {
            *f_out = ptr::null_mut();
            *nf_out = 0;
            *cr_out = false;
            *ap_out = false;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_vac_drop_hopeless_light(
    mode: c_int,
    compact_flags: u8,
    groups: *mut CSiftCompactGroup,
    ngroups_inout: &mut c_int,
    parts: &[CSiftPartDesc],
    settled: &[bool],
) -> Result<(), SiftError> {
    unsafe {
        let ng = (*ngroups_inout).max(0) as usize;
        if ng == 0 {
            return Ok(());
        }
        let (gs, ps, ss) = (opt_slice_mut(groups, ng), parts, settled);
        let g_sums: Vec<(bool, usize, u64)> = gs
            .iter()
            .map(|g| {
                let gen0 = if g.n > 0 && !g.gens.is_null() {
                    *g.gens
                } else {
                    0
                };
                (g.join, g.n.max(0) as usize, gen0)
            })
            .collect();
        let p_settled: Vec<(u64, bool)> = ps
            .iter()
            .zip(ss.iter())
            .map(|(p, &s)| (p.part_gen, s))
            .collect();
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
        *ngroups_inout = out_idx as i32;
        Ok(())
    }
}

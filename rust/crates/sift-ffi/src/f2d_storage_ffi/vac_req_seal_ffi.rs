//! FFI bridge for `sift-f2-compact::vac_request` backing
//! `src/col/f2/vacuum/{request,seal,plan}.c`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::vac_request::{
    AskedKey, MaintReqQueue, SealPartSummary, VacSealHost, apply_settle_or_seal_parts,
    find_hopeless_light_groups, scan_unsealed_parts, select_settled_l0_indices,
};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{CExtent, CPartDesc, pg_free};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2d_storage_ffi::part_vis_ffi::{sift_part_seal_due, sift_rs_part_try_seal};
use crate::f2d_storage_ffi::pg_prims::{
    PartChangeLockGuard, VacReadGuard, meta_manifest_version, mf_find_entry, mf_read_parts,
    mf_read_range, pace_pay, sift_f2_pg_maint_step_budget_spent, sift_f2_pg_mf_commit_update_try,
    vac_delay_point,
};
use crate::f2d_storage_ffi::xform_ops_ffi::pg_dup_array;
use crate::f2d_storage_ffi::{err_from_buf, invalid_err};
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_core_ffi::xid_cache::sift_xid_horizon_init;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_delta_exports::sift_r3_dv_refresh_desc;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::{sift_dv_settle_due, sift_r3_dv_settle_part};
use crate::r3_f2_pc_ffi::pg_rs_call;

/// C-ABI mirror of `SiftVacSealable` (`src/col/f2/vacuum/int.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftVacSealable {
    pub part_gen: u64,
    pub header_blk: u32,
    pub _pad: u32,
}

/// C-ABI mirror of `SiftCompactGroup` (`src/col/f2/compact/compact.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactGroup {
    pub gens: *mut u64,
    pub output_bytes: u64,
    pub n: c_int,
    pub join: bool,
    pub drain_l1: bool,
    pub keep_level: bool,
    pub _pad: u8,
}

const _: () = assert!(core::mem::size_of::<CSiftVacSealable>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftCompactGroup>() == 24);

use crate::f2d_storage_ffi::compact_core_ffi::vac_req_plan_api::vac_maint_enq_one_try;
use crate::tbc_rest_ffi::maint_jobs::sift_maint_req_merge;

thread_local! {
    static REQ_QUEUE: RefCell<MaintReqQueue> = RefCell::new(MaintReqQueue::new());
}

/* ---- 1. vacuum/request.c ---- */

/// Inserts or merges a maintenance request into the per-backend transaction queue.
///
/// # Safety
/// `req_bytes` must hold `req_size` bytes of a `SiftMaintReq`.
pub(crate) unsafe extern "C" fn sift_rs_vac_req_push(
    db: u32,
    rel: u32,
    kind: c_int,
    part_id: u64,
    req_bytes: *const u8,
    req_size: usize,
    inserted_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if req_bytes.is_null() || req_size == 0 {
            return Err(invalid_err("null req_bytes"));
        }
        // SAFETY: `req_bytes` holds `req_size` bytes.
        let slice = unsafe { opt_slice(req_bytes, req_size) };
        let key = AskedKey { rel, kind, part_id };
        let inserted = REQ_QUEUE.with(|q| {
            q.borrow_mut()
                .insert_or_merge(key, db, slice.to_vec(), |prev, incoming| {
                    // SAFETY: both buffers hold a valid `SiftMaintReq`.
                    unsafe {
                        sift_maint_req_merge(prev.as_mut_ptr().cast(), incoming.as_ptr().cast());
                    }
                })
        });
        if !inserted_out.is_null() {
            // SAFETY: caller provides writable `inserted_out` when non-null.
            unsafe { *inserted_out = inserted };
        }
        Ok(())
    })
}

/// Drains the per-backend transaction queue on COMMIT / PREPARE / ABORT (`ask_queue`).
///
/// `mode`: 0 = abort (clear only), 1 = commit, 2 = prepare.
///
/// # Safety
/// Always safe to call on a PG backend thread.
pub(crate) unsafe extern "C" fn sift_rs_vac_req_drain(
    mode: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if mode == 0 {
            REQ_QUEUE.with(|q| q.borrow_mut().clear_all());
            return Ok(());
        }
        let items = REQ_QUEUE.with(|q| q.borrow_mut().drain_all());
        let is_prepare = mode == 2;
        for mut item in items {
            // SAFETY: enqueues `item.raw` directly in Rust via `vac_maint_enq_one_try`.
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
    })
}

/// Direct C-ABI export of `sift_f2_vac_clear_asked_rel` (`vacuum/request.c`).
///
/// # Safety
/// Always safe to call on a PG backend thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_vac_clear_asked_rel(relid: u32) {
    REQ_QUEUE.with(|q| q.borrow_mut().clear_rel(relid));
}

/// Direct C-ABI export of `sift_f2_vac_asked` (`vacuum/request.c`).
///
/// # Safety
/// Always safe to call on a PG backend thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_vac_asked(relid: u32, kind: c_int) -> c_int {
    REQ_QUEUE.with(|q| q.borrow().count_asked(relid, kind))
}

/* ---- 2. Direct Rust vacuum/seal.c (replaces src/col/f2/vacuum/seal.c) ---- */

use sift_abi::format::SIFT_PART_FLAG_ALL_VISIBLE;

struct RustSealHost<'a> {
    rel: *mut c_void,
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
            // SAFETY: `self.release` was PG-allocated by `sift_r3_dv_settle_part`.
            unsafe { pg_free(self.release.cast()) };
            self.release = ptr::null_mut();
        }
    }
}

impl VacSealHost for RustSealHost<'_> {
    fn try_seal_part(&mut self, part_idx: usize) -> Result<bool, SiftError> {
        let mut out = false;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: direct Rust-to-Rust call to `sift_rs_part_try_seal`.
        let st = unsafe {
            sift_rs_part_try_seal(
                self.rel,
                self.part_id,
                &mut self.work[part_idx],
                self.hc,
                &mut out,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(out)
    }

    fn dv_refresh_and_settle_due(&mut self, part_idx: usize) -> Result<bool, SiftError> {
        let mut cur = self.work[part_idx];
        let mut len_out = 0u32;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: direct Rust-to-Rust call to `sift_r3_dv_refresh_desc` and `sift_dv_settle_due`.
        let st = unsafe { sift_r3_dv_refresh_desc(self.rel, &mut cur, &mut len_out, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: pure Rust predicate on `CPartDesc`.
        let due = unsafe { sift_dv_settle_due(&cur, self.dv_horizon) };
        if due {
            self.work[part_idx] = cur;
        }
        Ok(due)
    }

    fn dv_settle_part(&mut self, part_idx: usize) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: direct Rust-to-Rust call to `sift_r3_dv_settle_part`.
        let st = unsafe {
            sift_r3_dv_settle_part(
                self.rel,
                self.part_id,
                &mut self.work[part_idx],
                self.dv_horizon,
                &mut self.release,
                &mut self.nrelease,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    }

    fn seal_due(&mut self, part_idx: usize) -> Result<bool, SiftError> {
        // SAFETY: pure Rust predicate on `CPartDesc`.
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

struct PgFreePtr(*mut c_void);

impl Drop for PgFreePtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owned PG allocation freed on scope exit.
            unsafe { pg_free(self.0) };
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn settle_or_seal_parts_impl(
    rel: *mut c_void,
    cand: &CSiftPartitionEntry,
    all: bool,
    gens: &[u64],
    settle_dv: bool,
    dv_horizon: u64,
    seal_hc: *mut c_void,
    prechecked: &[(u64, u32)],
) -> Result<(), SiftError> {
    if !all && gens.is_empty() {
        return Ok(());
    }
    // SAFETY: acquires exclusive `SIFT_PART_CHANGE` lock released automatically on drop.
    let _lock = unsafe { PartChangeLockGuard::acquire(rel, cand.part_id)? };
    // SAFETY: reads manifest entry under partition lock.
    let Some(e) = (unsafe { mf_find_entry(rel, cand.part_id, cand.key_lo.as_ptr())? }) else {
        return Ok(());
    };
    // SAFETY: reads part descriptors of entry `e`.
    let (parts_ptr, np) = unsafe { mf_read_parts(rel, &e)? };
    let _parts_guard = PgFreePtr(parts_ptr.cast());
    // SAFETY: `parts_ptr` holds `np` entries.
    let parts = unsafe { opt_slice(parts_ptr, np.max(0) as usize) };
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
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: commits part descriptor updates & released extents via `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_f2_pg_mf_commit_update_try(
                rel,
                e.part_id,
                e.key_lo.as_ptr(),
                host.update.as_ptr(),
                host.expect.as_ptr(),
                host.update.len() as c_int,
                host.release,
                host.nrelease,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    Ok(())
}

fn seal_one_partition(
    rel: *mut c_void,
    entry: &CSiftPartitionEntry,
    horizon: u64,
    hc: *mut c_void,
) -> Result<bool, SiftError> {
    vac_delay_point()?;
    // SAFETY: reads part descriptors for `entry`.
    let (parts_ptr, np) = unsafe { mf_read_parts(rel, entry)? };
    let _parts_guard = PgFreePtr(parts_ptr.cast());
    // SAFETY: `parts_ptr` holds `np` entries.
    let parts = unsafe { opt_slice(parts_ptr, np.max(0) as usize) };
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
        settle_or_seal_parts_impl(
            rel,
            entry,
            true,
            &[],
            true,
            horizon,
            ptr::null_mut(),
            &scan.sealable,
        )?;
    }
    pace_pay()?;
    Ok(scan.all_settled)
}

#[allow(clippy::too_many_arguments)]
fn settle_or_seal_parts_entry(
    rel: *mut c_void,
    cand: *const CSiftPartitionEntry,
    all: bool,
    gens: *const u64,
    ngens: c_int,
    settle_dv: bool,
    dv_horizon: u64,
    seal_hc: *mut c_void,
    prechecked: *const CSiftVacSealable,
    nprechecked: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `cand`, `gens`, and `prechecked` satisfy caller C-ABI contracts.
        let (c, gs, pcs) = unsafe {
            (
                &*cand,
                if all {
                    &[]
                } else {
                    opt_slice(gens, ngens.max(0) as usize)
                },
                opt_slice(prechecked, nprechecked.max(0) as usize),
            )
        };
        let pre_pairs: Vec<(u64, u32)> = pcs.iter().map(|s| (s.part_gen, s.header_blk)).collect();
        settle_or_seal_parts_impl(rel, c, all, gs, settle_dv, dv_horizon, seal_hc, &pre_pairs)
    })
}

fn seal_parts_entry(
    rel: *mut c_void,
    horizon: u64,
    target: *const CSiftPartitionEntry,
    settled_version: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `rel` is a valid open relation; `hc_buf` holds `SiftXidHorizonCache`.
        let _vguard = unsafe { VacReadGuard::begin(rel)? };
        let mut hc_buf = [0u64; 66];
        // SAFETY: `hc_buf` is 528 bytes aligned for `CXidHorizonCache`.
        unsafe {
            sift_xid_horizon_init(
                hc_buf.as_mut_ptr().cast(),
                crate::r3_core_ffi::CFullTransactionId { value: horizon },
            );
        }
        let hc_ptr = hc_buf.as_mut_ptr().cast::<c_void>();
        if target.is_null() {
            // SAFETY: reads full manifest range on `rel`.
            let mr = unsafe { mf_read_range(rel, ptr::null(), ptr::null())? };
            let _entries_guard = PgFreePtr(mr.entries.cast());
            // SAFETY: `mr.entries` holds `mr.n` entries.
            let entries = unsafe { opt_slice(mr.entries, mr.n.max(0) as usize) };
            let mut all_settled = true;
            for entry in entries {
                // SAFETY: pure budget flag query.
                if unsafe { sift_f2_pg_maint_step_budget_spent() } {
                    all_settled = false;
                    break;
                }
                all_settled &= seal_one_partition(rel, entry, horizon, hc_ptr)?;
            }
            // SAFETY: checks manifest version and writes optional output.
            if all_settled
                && !settled_version.is_null()
                && unsafe { meta_manifest_version(rel)? } == mr.version
            {
                // SAFETY: `settled_version` checked non-null.
                unsafe { *settled_version = mr.version };
            }
        } else if !unsafe { sift_f2_pg_maint_step_budget_spent() } {
            // SAFETY: `target` is valid when non-null.
            let t = unsafe { &*target };
            // SAFETY: looks up fresh entry under `SIFT_HOST_TRY`.
            if let Some(fresh) = unsafe { mf_find_entry(rel, t.part_id, t.key_lo.as_ptr())? } {
                let _ = seal_one_partition(rel, &fresh, horizon, hc_ptr)?;
            }
        }
        Ok(())
    })
}

/// Direct C-ABI export replacing `sift_f2_vac_settle_or_seal_parts` (`src/col/f2/vacuum/seal.c`).
///
/// # Safety
/// `rel`, `cand`, `gens`, and `prechecked` must be valid per C contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_vac_settle_or_seal_parts(
    rel: *mut c_void,
    cand: *const CSiftPartitionEntry,
    all: bool,
    gens: *const u64,
    ngens: c_int,
    settle_dv: bool,
    dv_horizon: u64,
    seal_hc: *mut c_void,
    prechecked: *const CSiftVacSealable,
    nprechecked: c_int,
) {
    // SAFETY: zero live `Drop` locals across `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |err| {
            settle_or_seal_parts_entry(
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
                err,
            )
        });
    }
}

/// Direct C-ABI export replacing `sift_f2_vac_seal_parts` (`src/col/f2/vacuum/seal.c`).
///
/// # Safety
/// `rel`, optional `target`, and optional `settled_version` must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_vac_seal_parts(
    rel: *mut c_void,
    horizon: u64,
    target: *const CSiftPartitionEntry,
    settled_version: *mut u64,
) {
    if !settled_version.is_null() {
        // SAFETY: `settled_version` is valid writable storage when non-null.
        unsafe { *settled_version = 0 };
    }
    // SAFETY: zero live `Drop` locals across `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |err| {
            seal_parts_entry(rel, horizon, target, settled_version, err)
        });
    }
}

/* ---- 3. vacuum/plan.c ---- */

/// Filters `parts[0..np)` to settled L0 + non-L0 subset (`select_settled_l0` in `plan.c`).
///
/// # Safety
/// `parts` and `settled` hold `np` entries; output pointers writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_vac_filter_settled_l0(
    parts: *const CSiftPartDesc,
    settled: *const bool,
    np: c_int,
    l0_max: u32,
    filtered_out: *mut *mut CSiftPartDesc,
    nfiltered_out: *mut c_int,
    crowded_out: *mut bool,
    applied_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validate required output pointers via `as_mut()`.
        let (f_out, nf_out, cr_out, ap_out) = unsafe {
            (
                filtered_out.as_mut(),
                nfiltered_out.as_mut(),
                crowded_out.as_mut(),
                applied_out.as_mut(),
            )
        };
        let (Some(f_out), Some(nf_out), Some(cr_out), Some(ap_out)) =
            (f_out, nf_out, cr_out, ap_out)
        else {
            return Err(invalid_err("null filter_settled_l0 arg"));
        };
        let n = np.max(0) as usize;
        // SAFETY: `parts` and `settled` hold `n` entries.
        let (ps, ss) = unsafe { (opt_slice(parts, n), opt_slice(settled, n)) };
        let levels: Vec<u8> = ps.iter().map(|p| p.level).collect();
        if let Some((indices, crowded)) = select_settled_l0_indices(&levels, ss, l0_max) {
            let kept: Vec<CSiftPartDesc> = indices.into_iter().map(|i| ps[i]).collect();
            // SAFETY: allocates filtered parts in PG MemoryContext.
            *f_out = unsafe { pg_dup_array(&kept)? };
            *nf_out = kept.len() as c_int;
            *cr_out = crowded;
            *ap_out = true;
        } else {
            *f_out = ptr::null_mut();
            *nf_out = 0;
            *cr_out = false;
            *ap_out = false;
        }
        Ok(())
    })
}

/// Drops hopeless single-part unsettled groups in `SIFT_COMPACT_LIGHT` mode (`plan.c`).
///
/// # Safety
/// `groups` holds `*ngroups_inout` entries; `parts` and `settled` hold `np` entries.
pub(crate) unsafe extern "C" fn sift_rs_vac_drop_hopeless_light(
    mode: c_int,
    compact_flags: u8,
    groups: *mut CSiftCompactGroup,
    ngroups_inout: *mut c_int,
    parts: *const CSiftPartDesc,
    settled: *const bool,
    np: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if ngroups_inout.is_null() {
            return Err(invalid_err("null ngroups_inout"));
        }
        // SAFETY: `ngroups_inout` is non-null.
        let ng = unsafe { *ngroups_inout }.max(0) as usize;
        if ng == 0 {
            return Ok(());
        }
        // SAFETY: `groups` holds `ng` entries.
        let gs = unsafe { opt_slice_mut(groups, ng) };
        // SAFETY: `parts` and `settled` hold `np` entries.
        let ps = unsafe { opt_slice(parts, np.max(0) as usize) };
        // SAFETY: `settled` holds `np` entries.
        let ss = unsafe { opt_slice(settled, np.max(0) as usize) };
        let g_sums: Vec<(bool, usize, u64)> = gs
            .iter()
            .map(|g| {
                let gen0 = if g.n > 0 && !g.gens.is_null() {
                    // SAFETY: `g.gens` has at least 1 element when `g.n > 0`.
                    unsafe { *g.gens }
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
                // SAFETY: frees PG-allocated `gens` array of dropped group.
                unsafe { pg_free(gs[k].gens.cast()) };
            }
        }
        // SAFETY: `ngroups_inout` is non-null.
        unsafe { *ngroups_inout = out_idx as c_int };
        Ok(())
    })
}

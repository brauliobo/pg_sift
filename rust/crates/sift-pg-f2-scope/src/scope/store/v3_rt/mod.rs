//! Pure-Rust V3 partition-scoped diff/run-index, lazy slot load, checkpoint
//! diff, and refresh_parts runtime orchestration (replaces part 1 of
//! `src/host_pg/f2_scope_pg_v3.c`).

pub(crate) use crate::scope::store::pg::sift_pg_mem_delete_release;
pub(crate) use crate::scope::store::pg::sift_pg_partentry_at_watermark;
pub(crate) use crate::scope::store::pg::sift_pg_pck2_iter_diff_live;
pub(crate) use crate::scope::store::pg::sift_pg_reconcile_should_rebuild;
pub(crate) use crate::scope::store::pg::sift_pg_v3_checkpoint_changes;
pub(crate) use crate::scope::store::pg::sift_pg_v3_load_pairs;
pub(crate) use crate::scope::store::pg::sift_pg_v3_range_resume_start;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c::sift_host_free;
use crate::f2::cube::abi::SiftScopeMetaC;

use super::absorb_rt::sift_pg_manifest_read_parts;
use super::hooks_exec2::{CScopePartitionV3, V3ManifestItemC, sift_rs_f2b_v3_scan_plan};
use super::pg_leaf::{sift_f2b_hook_bytes_read, sift_pg_invariant_fail};
use super::query_rt::sift_pg_over_slot_of;
use super::structs::CScopeSlot;
use crate::scope::store::dims::lin_rt::sift_pg_gen_map_find;
use crate::scope::store::lineage::remap::CScopeGenerationRunV3;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::types::CGenMap;
use crate::scope::store::types::CManifestRead;
use crate::scope::store::types::sift_pg_gen_map_init;
use crate::scope::store::types::sift_pg_gen_map_put;
use crate::scope::store::types::sift_pg_scan_parts_add;

mod lazy_run_index;
pub(crate) use self::lazy_run_index::*;

pub(crate) use crate::f2::consts::SIFT_SMETA_CODED_MEM;
pub(super) use crate::f2::consts::SIFT_SMETA_L2_ONLY;
pub(super) use crate::f2::scope::common::SIFT_SMETA_NATIVE_V3;

#[repr(C)]
pub(crate) struct CV3DiffPlan {
    pub mr_dirty: *mut bool,
    pub runs: *mut CScopeGenerationRunV3,
    pub nruns: u32,
    pub _pad0: u32,
    pub named: CGenMap,
    pub dirty_parts: u32,
    pub skipped_parts: u32,
    pub dirty_nman: u32,
    pub _pad1: u32,
}

#[repr(C)]
pub(crate) struct CV3RunIndex {
    runs: *mut CScopeGenerationRunV3,
    nruns: u32,
    _pad0: u32,
    next: *mut u32,
    head: CGenMap,
}

#[repr(C)]
pub(crate) struct CReconcileCost {
    pub changed_members: u64,
    pub total_members: u64,
    pub ckpt_pairs: u64,
    pub live_pairs: u64,
    pub granules: u64,
    pub rounds: u64,
    pub rebuild_steps: u64,
    pub can_resume: bool,
    pub _pad: [u8; 7],
}

pub(super) use crate::f2::scope::store::common::CScopeNewPart;

const _: () = {
    assert!(size_of::<CV3DiffPlan>() == 64);
    assert!(size_of::<CV3RunIndex>() == 48);
};

#[inline]
pub(crate) unsafe fn sift_pg_mem_delete_release_of(
    ptr: *mut crate::scope::store::structs::CScopeParts,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_mem_delete_release(crate::scope::store::delta::rt::sift_pg_mcxt_of(ptr), err) }
}

pub(crate) use sift_scope_pairs_multiset as sift_pg_pairs_multiset;

pub(crate) use crate::f2::scope::common::sift_scope_pairs_multiset;

/* ---- Direct C-ABI trampoline moved from f2_scope_pg_v3.c ---- */

#[inline]
pub(super) fn is_native_v3(m: &SiftScopeMetaC) -> bool {
    (m.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0 && m.part_dir.len > 0
}

pub(super) unsafe fn v3_can_skip(
    old: &SiftScopeMetaC,
    mr: &CManifestRead,
    ask: bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if !ask || !is_native_v3(old) || old.hdr.max_part_gen == 0 || old.root_v3.npartitions == 0 {
        return Ok(false);
    }
    let mut p0 = CScopePartitionV3::default();
    crate::check_status(unsafe {
        sift_f2b_hook_bytes_read(
            (&raw const old.part_dir).cast(),
            old.root_v3.directory_off,
            size_of::<CScopePartitionV3>() as u64,
            (&raw mut p0).cast(),
            err,
        )
    })?;
    let single_zero =
        p0.partition_id == 0 && (mr.n > 1 || (mr.n == 1 && unsafe { (*mr.entries).part_id } != 0));
    Ok(!single_zero)
}

pub(super) struct V3ScanOut {
    md: *mut bool,
    runs: *mut CScopeGenerationRunV3,
    nruns: u32,
    dp: u32,
    sp: u32,
    dn: u32,
    sr: u64,
    snp: u64,
}

pub(super) unsafe fn v3_scan(
    old: &SiftScopeMetaC,
    mr: &CManifestRead,
    fp: *const u64,
    nfp: u32,
    err: *mut SiftErrBuf,
) -> Result<V3ScanOut, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let npd = old.root_v3.npartitions as usize;
        let mut pd = vec![core::mem::zeroed::<CScopePartitionV3>(); npd];
        crate::check_status(sift_f2b_hook_bytes_read(
            (&raw const old.part_dir).cast(),
            old.root_v3.directory_off,
            (npd * size_of::<CScopePartitionV3>()) as u64,
            pd.as_mut_ptr().cast(),
            err,
        ))?;
        let mr_n = mr.n.max(0) as usize;
        let mut mi = Vec::with_capacity(mr_n.max(1));
        for k in 0..mr_n {
            let e = &*mr.entries.add(k);
            mi.push(V3ManifestItemC {
                part_id: e.part_id,
                manifest_gen: e.manifest_gen,
                total_rows: e.total_rows,
                nparts: e.nparts,
                at_watermark: sift_pg_partentry_at_watermark(mr.entries.add(k).cast()),
                pad: [0; 3],
            });
        }
        let md =
            crate::f2::scope::store::common::host_alloc_cur(mr_n.max(1), true, err).cast::<bool>();
        if md.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        let mut batches = ptr::null_mut();
        let (mut nb, mut nruns, mut dp, mut sp, mut dn) = (0u32, 0u32, 0u32, 0u32, 0u32);
        let (mut sr, mut snp) = (0u64, 0u64);
        crate::check_status(crate::guard::run_ffi(err, || {
            sift_rs_f2b_v3_scan_plan(
                pd.as_ptr(),
                npd as u32,
                mi.as_ptr(),
                mr_n as u32,
                fp,
                nfp,
                (old.hdr.flags & SIFT_SMETA_L2_ONLY) != 0,
                old.hdr.max_part_gen,
                md,
                &mut batches,
                &mut nb,
                &mut nruns,
                &mut dp,
                &mut sp,
                &mut dn,
                &mut sr,
                &mut snp,
            )
        }))?;
        let runs = if nruns > 0 {
            let bytes = (nruns as usize) * size_of::<CScopeGenerationRunV3>();
            let p = crate::f2::scope::store::common::host_alloc_cur(bytes, false, err)
                .cast::<CScopeGenerationRunV3>();
            if p.is_null() {
                sift_pg_base::guard::free_opt(batches);
                return Err(SiftStatus::ErrOom);
            }
            p
        } else {
            ptr::null_mut()
        };
        let mut off = 0usize;
        let mut status = SiftStatus::Ok;
        for &bt in sift_pg_base::guard::opt_slice(batches, nb as usize) {
            status = sift_f2b_hook_bytes_read(
                (&raw const old.part_dir).cast(),
                bt.runs_off,
                u64::from(bt.runs_cnt) * (size_of::<CScopeGenerationRunV3>() as u64),
                runs.add(off).cast(),
                err,
            );
            if status != SiftStatus::Ok {
                break;
            }
            off += bt.runs_cnt as usize;
        }
        sift_pg_base::guard::free_opt(batches);
        if status != SiftStatus::Ok {
            return Err(status);
        }
        Ok(V3ScanOut {
            md,
            runs,
            nruns,
            dp,
            sp,
            dn,
            sr,
            snp,
        })
    }
}

pub(crate) unsafe fn sift_f2b_hook_v3_plan_diff_run(
    old_ptr: *const SiftScopeMetaC,
    mr_ptr: *const CManifestRead,
    ask: bool,
    pl_ptr: *mut CV3DiffPlan,
    d_ptr: *mut CSiftF2PartDiff,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { ptr::write_bytes(pl_ptr, 0, 1) };
    let (old, mr) = unsafe { (&*old_ptr, &*mr_ptr) };
    let ok = match unsafe { v3_can_skip(old, mr, ask, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    unsafe { *ok_out = ok };
    if !ok {
        return SiftStatus::Ok;
    }
    let sc = match unsafe { v3_scan(old, mr, ptr::null(), 0, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let (d, pl) = unsafe { (&mut *d_ptr, &mut *pl_ptr) };
    d.kept_rows += sc.sr;
    d.nkept += sc.snp as u32;
    pl.mr_dirty = sc.md;
    pl.runs = sc.runs;
    pl.nruns = sc.nruns;
    pl.dirty_parts = sc.dp;
    pl.skipped_parts = sc.sp;
    pl.dirty_nman = sc.dn;
    crate::try_status!(unsafe { sift_pg_gen_map_init(&mut pl.named, sc.nruns.max(1), err) });
    for r in 0..sc.nruns {
        let g = unsafe { (*pl.runs.add(r as usize)).part_gen };
        let mut hv = 0u32;
        if g != 0 && !unsafe { sift_pg_gen_map_find((&raw const pl.named).cast(), g, &mut hv) } {
            unsafe { sift_pg_gen_map_put(&mut pl.named, g, r) };
        }
    }
    SiftStatus::Ok
}

unsafe fn free_ptrs_and_gen_map(a: *mut c_void, b: *mut c_void, gm: &CGenMap) {
    // SAFETY: frees non-null PG allocations in `a`, `b`, and `gm`.
    unsafe {
        crate::f2::scope::store::common::free_nonnull_ptrs(&[
            a,
            b,
            gm.gen_arr.cast(),
            gm.val_arr.cast(),
        ]);
    }
}

pub(crate) unsafe fn sift_f2b_hook_v3_plan_diff_free(p_ptr: *mut CV3DiffPlan) {
    // SAFETY: frees heap arrays owned by `CV3DiffPlan`.
    let p = unsafe { &*p_ptr };
    unsafe { free_ptrs_and_gen_map(p.mr_dirty.cast(), p.runs.cast(), &p.named) };
}

pub(crate) unsafe fn sift_f2b_hook_v3_runs_free(i_ptr: *mut CV3RunIndex) {
    // SAFETY: frees heap arrays owned by `CV3RunIndex`.
    let i = unsafe { &*i_ptr };
    unsafe { free_ptrs_and_gen_map(i.runs.cast(), i.next.cast(), &i.head) };
}

pub(crate) unsafe fn sift_f2b_hook_refresh_parts_free(
    p: *mut crate::scope::store::structs::CScopeParts,
) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_pg_mem_delete_release_of(p, &mut eb) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_v3_runs_build_run(
    old_ptr: *const SiftScopeMetaC,
    mr_ptr: *const CManifestRead,
    fp: *const u64,
    nfp: u32,
    al: bool,
    idx_ptr: *mut CV3RunIndex,
    mdo: *mut *mut bool,
    lro: *mut u64,
    lpo: *mut u32,
    zpo: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let idx = &mut *idx_ptr;
        ptr::write_bytes(idx, 0, 1);
        let (old, mr) = (&*old_ptr, &*mr_ptr);
        let can = match v3_can_skip(old, mr, al, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let (md, nr, ld, lz, lr) = if can {
            let sc = match v3_scan(old, mr, fp, nfp, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            idx.runs = sc.runs;
            idx.nruns = sc.nruns;
            (sc.md, sc.nruns, sc.dp, sc.sp, sc.sr)
        } else {
            let ro = old.root_v3.directory_off
                + old.root_v3.npartitions * (size_of::<CScopePartitionV3>() as u64);
            let nr = old.hdr.nparts;
            idx.nruns = nr;
            if nr > 0 {
                let bytes = (nr as usize) * size_of::<CScopeGenerationRunV3>();
                let p = crate::f2::scope::store::common::host_alloc_cur(bytes, false, err)
                    .cast::<CScopeGenerationRunV3>();
                if p.is_null() {
                    return SiftStatus::ErrOom;
                }
                idx.runs = p;
                crate::try_status!(sift_f2b_hook_bytes_read(
                    (&raw const old.part_dir).cast(),
                    ro,
                    bytes as u64,
                    p.cast(),
                    err,
                ));
            }
            (ptr::null_mut(), nr, mr.n as u32, 0u32, 0u64)
        };
        if nr > 0 {
            idx.next =
                crate::f2::scope::store::common::host_alloc_cur((nr as usize) * 4, false, err)
                    .cast();
            if idx.next.is_null() {
                return SiftStatus::ErrOom;
            }
        }
        crate::try_status!(sift_pg_gen_map_init(&mut idx.head, nr.max(1), err));
        for r in (0..nr).rev() {
            let g = (*idx.runs.add(r as usize)).part_gen;
            if g == 0 {
                continue;
            }
            let mut pv = 0u32;
            let next_v = if sift_pg_gen_map_find((&raw const idx.head).cast(), g, &mut pv) {
                pv
            } else {
                u32::MAX
            };

            *idx.next.add(r as usize) = next_v;
            sift_pg_gen_map_put(&mut idx.head, g, r);
        }

        if !mdo.is_null() {
            *mdo = md;
        } else if !md.is_null() {
            sift_host_free(md);
        }
        sift_pg_base::guard::write_opt(lro, lr);
        sift_pg_base::guard::write_opt(lpo, ld);
        sift_pg_base::guard::write_opt(zpo, lz);

        SiftStatus::Ok
    }
}

#[inline]
pub(super) unsafe fn read_v3_run_at(
    m: &SiftScopeMetaC,
    runs_off: u64,
    idx: u64,
    err: *mut SiftErrBuf,
) -> Result<CScopeGenerationRunV3, SiftStatus> {
    let mut rn = CScopeGenerationRunV3::default();
    let rs = unsafe {
        sift_f2b_hook_bytes_read(
            (&raw const m.part_dir).cast(),
            runs_off + idx * (size_of::<CScopeGenerationRunV3>() as u64),
            size_of::<CScopeGenerationRunV3>() as u64,
            (&raw mut rn).cast(),
            err,
        )
    };
    if rs != SiftStatus::Ok {
        Err(rs)
    } else {
        Ok(rn)
    }
}

pub(crate) unsafe fn sift_f2b_hook_lazy_slot_load_run(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    gidx: u32,
    g: *mut u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = &mut *p_ptr;
        let m = &*p.lazy_old;
        let mut sp = CScopePartitionV3::default();
        let mut fnd = false;
        for pi in 0..m.root_v3.npartitions {
            if fnd {
                break;
            }
            crate::try_status!(sift_f2b_hook_bytes_read(
                (&raw const m.part_dir).cast(),
                m.root_v3.directory_off + pi * (size_of::<CScopePartitionV3>() as u64),
                size_of::<CScopePartitionV3>() as u64,
                (&raw mut sp).cast(),
                err,
            ));
            let (mut lo, mut hi) = (0u64, sp.generation_runs_count);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let rn = match read_v3_run_at(m, sp.generation_runs_off, mid, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                if rn.local_base + u64::from(rn.granule_count) <= u64::from(gidx) {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo < sp.generation_runs_count {
                let rn = match read_v3_run_at(m, sp.generation_runs_off, lo, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                if u64::from(gidx) >= rn.local_base
                    && u64::from(gidx) < rn.local_base + u64::from(rn.granule_count)
                {
                    fnd = true;
                }
            }
        }
        let rcnt = if fnd {
            sp.generation_runs_count as u32
        } else {
            0
        };
        let mut mri = 0u32;
        if rcnt == 0
            || !sift_pg_gen_map_find(
                (&raw const p.part_id_map).cast(),
                sp.partition_id + 1,
                &mut mri,
            )
        {
            return sift_pg_invariant_fail(c"lazy v3 scope slot partition missing".as_ptr(), err);
        }
        if *p.lazy_loaded.add(mri as usize) {
            return sift_pg_invariant_fail(c"lazy v3 scope partition already loaded".as_ptr(), err);
        }
        *p.lazy_loaded.add(mri as usize) = true;
        let mut pts = ptr::null_mut();
        let mut np = 0i32;
        let entry = p
            .mr_entries
            .cast::<crate::shared::CSiftPartitionEntry>()
            .add(mri as usize);
        crate::try_status!(sift_pg_manifest_read_parts(
            p.rel, entry, &mut pts, &mut np, err
        ));
        let mut pdm = CGenMap {
            gen_arr: ptr::null_mut(),
            val_arr: ptr::null_mut(),
            mask: 0,
            _pad: 0,
        };
        crate::try_status!(sift_pg_gen_map_init(&mut pdm, (np.max(1)) as u32, err));
        for j in 0..np.max(0) as usize {
            let pg = (*pts.add(j)).part_gen;
            if pg != 0 {
                sift_pg_gen_map_put(&mut pdm, pg, j as u32);
            }
        }
        let mut rns = vec![core::mem::zeroed::<CScopeGenerationRunV3>(); rcnt as usize];
        let rs = sift_f2b_hook_bytes_read(
            (&raw const m.part_dir).cast(),
            sp.generation_runs_off,
            u64::from(rcnt) * (size_of::<CScopeGenerationRunV3>() as u64),
            rns.as_mut_ptr().cast(),
            err,
        );
        if rs == SiftStatus::Ok {
            for rn in &rns {
                let mut pj = 0u32;
                if rn.part_gen == 0
                    || !sift_pg_gen_map_find((&raw const pdm).cast(), rn.part_gen, &mut pj)
                {
                    continue;
                }
                let idx = p.n;
                let mut pos = idx as usize;
                let mut sl_ptr = ptr::null_mut();
                crate::try_status!(sift_pg_scan_parts_add(
                    p_ptr,
                    pts.add(pj as usize),
                    sp.partition_id,
                    rn.local_base as u32,
                    rn.granule_count,
                    &mut sl_ptr,
                    err,
                ));
                let sl = &mut *sl_ptr.cast::<CScopeSlot>();
                sl.phys_first = rn.physical_first;
                while pos > 0 && (*p.s.add(*p.slot_order.add(pos - 1) as usize)).base > sl.base {
                    *p.slot_order.add(pos) = *p.slot_order.add(pos - 1);
                    pos -= 1;
                }
                *p.slot_order.add(pos) = idx;
            }
        }

        if !pdm.gen_arr.is_null() {
            sift_host_free(pdm.gen_arr);
        }
        if !pdm.val_arr.is_null() {
            sift_host_free(pdm.val_arr);
        }
        sift_pg_base::guard::free_opt(pts);

        if rs != SiftStatus::Ok {
            return rs;
        }
        sift_pg_over_slot_of(p_ptr, gidx, out, g, err)
    }
}

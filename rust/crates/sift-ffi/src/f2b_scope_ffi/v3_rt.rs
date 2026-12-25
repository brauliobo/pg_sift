//! Pure-Rust V3 partition-scoped diff/run-index, lazy slot load, checkpoint
//! diff, and refresh_parts runtime orchestration (replaces part 1 of
//! `src/host_pg/f2_scope_pg_v3.c`).

#![allow(unused_imports)]
pub(crate) use super::pg_host::{
    sift_pg_mem_delete_release, sift_pg_partentry_at_watermark, sift_pg_pck2_iter_diff_live,
    sift_pg_phase_visit_v3, sift_pg_reconcile_should_rebuild, sift_pg_v3_checkpoint_changes,
    sift_pg_v3_load_pairs, sift_pg_v3_range_resume_start,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2a_cube_ffi::abi::{
    SiftScopeMetaC, SiftScopePairMapC, SiftScopePartMapEntryC, sift_f2a_scope_part_at,
};
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::absorb_rt::sift_pg_manifest_read_parts;
use super::dims_lin_rt::sift_pg_gen_map_find;
use super::hooks_exec2_ffi::{
    CScopePartitionV3, V3ManifestItemC, V3ReadBatchC, sift_rs_f2b_v3_scan_plan,
};
use super::lineage_remap_ffi::CScopeGenerationRunV3;
use super::pg_leaf::{
    sift_f2b_hook_bytes_read, sift_host_current_mcxt, sift_pg_debug1, sift_pg_invariant_fail,
    sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::prebuilt_lineage_ffi::{CSiftLineageFoldBuf, sift_rs_f2b_lineage_prepare};
use super::query_rt::sift_pg_over_slot_of;
use super::refresh_budget::CSiftF2PartDiff;
use super::refresh_rt::sift_f2b_hook_part_shape_run;
use super::scope_structs::{CScopeParts, CScopeSlot};
use super::store_structs::{
    CGenMap, CManifestRead, sift_pg_gen_map_init, sift_pg_gen_map_put, sift_pg_limit_exceeded_err,
    sift_pg_meta_map, sift_pg_scan_parts_add, sift_pg_scan_parts_new,
};

#[allow(unused_imports)]
#[path = "v3_rt_b.rs"]
mod b;
#[allow(unused_imports)]
pub use self::b::*;

pub(crate) const SIFT_SMETA_CODED_MEM: u32 = 1 << 1;
pub(super) const SIFT_SMETA_L2_ONLY: u32 = 1 << 22;
pub(super) const SIFT_SMETA_NATIVE_V3: u32 = 1 << 24;

#[repr(C)]
pub(super) struct CV3DiffPlan {
    mr_dirty: *mut bool,
    runs: *mut CScopeGenerationRunV3,
    nruns: u32,
    _pad0: u32,
    named: CGenMap,
    dirty_parts: u32,
    skipped_parts: u32,
    dirty_nman: u32,
    _pad1: u32,
}

#[repr(C)]
pub(super) struct CV3RunIndex {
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

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CScopeNewPart {
    part_gen: u64,
    ngranules: u32,
    _pad0: u32,
    part_id: u64,
    phys_first: u32,
    _pad1: u32,
}

pub(super) const _: () = {
    assert!(size_of::<CV3DiffPlan>() == 64);
    assert!(size_of::<CV3RunIndex>() == 48);
};

#[inline]
pub(crate) unsafe fn sift_pg_mem_delete_release_of(
    ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_mem_delete_release(super::delta_rt::sift_pg_mcxt_of(ptr), err) }
}

pub(crate) use sift_scope_pairs_multiset as sift_pg_pairs_multiset;

#[allow(dead_code)]
unsafe extern "C" {
    pub(crate) fn sift_scope_pairs_multiset(rel: *mut c_void, spec: *const c_void) -> bool;

}

/* ---- Direct C-ABI trampoline moved from f2_scope_pg_v3.c ---- */

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLineagePreparedRet {
    pub raw: [u64; 10],
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_lineage_prepare(
    r: *mut c_void,
    pid: u64,
    i: *const u8,
    st: usize,
    no: i32,
    o: *const c_void,
    nn: i32,
    pgo: bool,
    dd: u64,
    ad: u64,
    fd: bool,
    fb: *const CSiftLineageFoldBuf,
) -> CLineagePreparedRet {
    let mut p = CLineagePreparedRet { raw: [0; 10] };
    unsafe {
        pg_rs_call(r, |eb| {
            sift_rs_f2b_lineage_prepare(
                r,
                pid,
                i,
                st,
                no,
                o,
                nn,
                pgo,
                dd,
                ad,
                fd,
                fb,
                (&raw mut p).cast(),
                eb,
            )
        });
    }
    p
}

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
    let mut p0: CScopePartitionV3 = unsafe { core::mem::zeroed() };
    let rs = unsafe {
        sift_f2b_hook_bytes_read(
            (&raw const old.part_dir).cast(),
            old.root_v3.directory_off,
            size_of::<CScopePartitionV3>() as u64,
            (&raw mut p0).cast(),
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return Err(rs);
    }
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
    let npd = old.root_v3.npartitions as usize;
    let mut pd = vec![unsafe { core::mem::zeroed::<CScopePartitionV3>() }; npd];
    let rs = unsafe {
        sift_f2b_hook_bytes_read(
            (&raw const old.part_dir).cast(),
            old.root_v3.directory_off,
            (npd * size_of::<CScopePartitionV3>()) as u64,
            pd.as_mut_ptr().cast(),
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return Err(rs);
    }
    let mr_n = mr.n.max(0) as usize;
    let mut mi = Vec::with_capacity(mr_n.max(1));
    for k in 0..mr_n {
        let e = unsafe { &*mr.entries.add(k) };
        mi.push(V3ManifestItemC {
            part_id: e.part_id,
            manifest_gen: e.manifest_gen,
            total_rows: e.total_rows,
            nparts: e.nparts,
            at_watermark: unsafe { sift_pg_partentry_at_watermark(mr.entries.add(k).cast()) },
            pad: [0; 3],
        });
    }
    let md =
        unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), mr_n.max(1), 0, true, err) }
            .cast::<bool>();
    if md.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    let mut batches: *mut V3ReadBatchC = ptr::null_mut();
    let (mut nb, mut nruns, mut dp, mut sp, mut dn) = (0u32, 0u32, 0u32, 0u32, 0u32);
    let (mut sr, mut snp) = (0u64, 0u64);
    let rs = unsafe {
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
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return Err(rs);
    }
    let runs = if nruns > 0 {
        let bytes = (nruns as usize) * size_of::<CScopeGenerationRunV3>();
        let p = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, false, err) }
            .cast::<CScopeGenerationRunV3>();
        if p.is_null() {
            if !batches.is_null() {
                unsafe { sift_host_free(batches.cast()) };
            }
            return Err(SiftStatus::ErrOom);
        }
        p
    } else {
        ptr::null_mut()
    };
    let mut off = 0usize;
    let mut status = SiftStatus::Ok;
    for b in 0..(nb as usize) {
        let bt = unsafe { *batches.add(b) };
        status = unsafe {
            sift_f2b_hook_bytes_read(
                (&raw const old.part_dir).cast(),
                bt.runs_off,
                u64::from(bt.runs_cnt) * (size_of::<CScopeGenerationRunV3>() as u64),
                runs.add(off).cast(),
                err,
            )
        };
        if status != SiftStatus::Ok {
            break;
        }
        off += bt.runs_cnt as usize;
    }
    if !batches.is_null() {
        unsafe { sift_host_free(batches.cast()) };
    }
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

pub(crate) unsafe fn sift_f2b_hook_v3_plan_diff_run(
    old_ptr: *const c_void,
    mr_ptr: *const c_void,
    ask: bool,
    pl_ptr: *mut c_void,
    d_ptr: *mut CSiftF2PartDiff,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { ptr::write_bytes(pl_ptr.cast::<CV3DiffPlan>(), 0, 1) };
    let old = unsafe { &*old_ptr.cast::<SiftScopeMetaC>() };
    let mr = unsafe { &*mr_ptr.cast::<CManifestRead>() };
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
    let d = unsafe { &mut *d_ptr };
    let pl = unsafe { &mut *pl_ptr.cast::<CV3DiffPlan>() };
    d.kept_rows += sc.sr;
    d.nkept += sc.snp as u32;
    pl.mr_dirty = sc.md;
    pl.runs = sc.runs;
    pl.nruns = sc.nruns;
    pl.dirty_parts = sc.dp;
    pl.skipped_parts = sc.sp;
    pl.dirty_nman = sc.dn;
    let rs = unsafe { sift_pg_gen_map_init(&mut pl.named, sc.nruns.max(1), err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    for r in 0..sc.nruns {
        let g = unsafe { (*pl.runs.add(r as usize)).part_gen };
        let mut hv = 0u32;
        if g != 0 && !unsafe { sift_pg_gen_map_find((&raw const pl.named).cast(), g, &mut hv) } {
            unsafe { sift_pg_gen_map_put(&mut pl.named, g, r) };
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_v3_plan_diff_free(p_ptr: *mut c_void) {
    let p = unsafe { &*p_ptr.cast::<CV3DiffPlan>() };
    unsafe {
        if !p.mr_dirty.is_null() {
            sift_host_free(p.mr_dirty.cast());
        }
        if !p.runs.is_null() {
            sift_host_free(p.runs.cast());
        }
        if !p.named.gen_arr.is_null() {
            sift_host_free(p.named.gen_arr.cast());
        }
        if !p.named.val_arr.is_null() {
            sift_host_free(p.named.val_arr.cast());
        }
    }
}

pub(crate) unsafe fn sift_f2b_hook_v3_runs_free(i_ptr: *mut c_void) {
    let i = unsafe { &*i_ptr.cast::<CV3RunIndex>() };
    unsafe {
        if !i.runs.is_null() {
            sift_host_free(i.runs.cast());
        }
        if !i.next.is_null() {
            sift_host_free(i.next.cast());
        }
        if !i.head.gen_arr.is_null() {
            sift_host_free(i.head.gen_arr.cast());
        }
        if !i.head.val_arr.is_null() {
            sift_host_free(i.head.val_arr.cast());
        }
    }
}

pub(crate) unsafe fn sift_f2b_hook_refresh_parts_free(p: *mut c_void) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_pg_mem_delete_release_of(p, &mut eb) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_v3_runs_build_run(
    old_ptr: *const c_void,
    mr_ptr: *const c_void,
    fp: *const u64,
    nfp: u32,
    al: bool,
    idx_ptr: *mut c_void,
    mdo: *mut *mut bool,
    lro: *mut u64,
    lpo: *mut u32,
    zpo: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let idx = unsafe { &mut *idx_ptr.cast::<CV3RunIndex>() };
    unsafe { ptr::write_bytes(idx, 0, 1) };
    let old = unsafe { &*old_ptr.cast::<SiftScopeMetaC>() };
    let mr = unsafe { &*mr_ptr.cast::<CManifestRead>() };
    let can = match unsafe { v3_can_skip(old, mr, al, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let (md, nr, ld, lz, lr) = if can {
        let sc = match unsafe { v3_scan(old, mr, fp, nfp, err) } {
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
            let p =
                unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, false, err) }
                    .cast::<CScopeGenerationRunV3>();
            if p.is_null() {
                return SiftStatus::ErrOom;
            }
            idx.runs = p;
            let rs = unsafe {
                sift_f2b_hook_bytes_read(
                    (&raw const old.part_dir).cast(),
                    ro,
                    bytes as u64,
                    p.cast(),
                    err,
                )
            };
            if rs != SiftStatus::Ok {
                return rs;
            }
        }
        (ptr::null_mut(), nr, mr.n as u32, 0u32, 0u64)
    };
    if nr > 0 {
        idx.next = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                (nr as usize) * 4,
                0,
                false,
                err,
            )
        }
        .cast();
        if idx.next.is_null() {
            return SiftStatus::ErrOom;
        }
    }
    let rs = unsafe { sift_pg_gen_map_init(&mut idx.head, nr.max(1), err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    for r in (0..nr).rev() {
        let g = unsafe { (*idx.runs.add(r as usize)).part_gen };
        if g == 0 {
            continue;
        }
        let mut pv = 0u32;
        let next_v = if unsafe { sift_pg_gen_map_find((&raw const idx.head).cast(), g, &mut pv) } {
            pv
        } else {
            u32::MAX
        };
        unsafe {
            *idx.next.add(r as usize) = next_v;
            sift_pg_gen_map_put(&mut idx.head, g, r);
        }
    }
    unsafe {
        if !mdo.is_null() {
            *mdo = md;
        } else if !md.is_null() {
            sift_host_free(md.cast());
        }
        if !lro.is_null() {
            *lro = lr;
        }
        if !lpo.is_null() {
            *lpo = ld;
        }
        if !zpo.is_null() {
            *zpo = lz;
        }
    }
    SiftStatus::Ok
}

#[inline]
pub(super) unsafe fn read_v3_run_at(
    m: &SiftScopeMetaC,
    runs_off: u64,
    idx: u64,
    err: *mut SiftErrBuf,
) -> Result<CScopeGenerationRunV3, SiftStatus> {
    let mut rn: CScopeGenerationRunV3 = unsafe { core::mem::zeroed() };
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
    p_ptr: *mut c_void,
    gidx: u32,
    g: *mut u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &mut *p_ptr.cast::<CScopeParts>() };
    let m = unsafe { &*p.lazy_old.cast::<SiftScopeMetaC>() };
    let mut sp: CScopePartitionV3 = unsafe { core::mem::zeroed() };
    let mut fnd = false;
    for pi in 0..m.root_v3.npartitions {
        if fnd {
            break;
        }
        let rs = unsafe {
            sift_f2b_hook_bytes_read(
                (&raw const m.part_dir).cast(),
                m.root_v3.directory_off + pi * (size_of::<CScopePartitionV3>() as u64),
                size_of::<CScopePartitionV3>() as u64,
                (&raw mut sp).cast(),
                err,
            )
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let (mut lo, mut hi) = (0u64, sp.generation_runs_count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rn = match unsafe { read_v3_run_at(m, sp.generation_runs_off, mid, err) } {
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
            let rn = match unsafe { read_v3_run_at(m, sp.generation_runs_off, lo, err) } {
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
        || !unsafe {
            sift_pg_gen_map_find(
                (&raw const p.part_id_map).cast(),
                sp.partition_id + 1,
                &mut mri,
            )
        }
    {
        return unsafe {
            sift_pg_invariant_fail(c"lazy v3 scope slot partition missing".as_ptr(), err)
        };
    }
    if unsafe { *p.lazy_loaded.add(mri as usize) } {
        return unsafe {
            sift_pg_invariant_fail(c"lazy v3 scope partition already loaded".as_ptr(), err)
        };
    }
    unsafe { *p.lazy_loaded.add(mri as usize) = true };
    let mut pts: *mut CSiftPartDesc = ptr::null_mut();
    let mut np = 0i32;
    let entry = unsafe {
        p.mr_entries
            .cast::<crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry>()
            .add(mri as usize)
    };
    let rs = unsafe { sift_pg_manifest_read_parts(p.rel, entry, &mut pts, &mut np, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let mut pdm = CGenMap {
        gen_arr: ptr::null_mut(),
        val_arr: ptr::null_mut(),
        mask: 0,
        _pad: 0,
    };
    let rs = unsafe { sift_pg_gen_map_init(&mut pdm, (np.max(1)) as u32, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    for j in 0..np.max(0) as usize {
        let pg = unsafe { (*pts.add(j)).part_gen };
        if pg != 0 {
            unsafe { sift_pg_gen_map_put(&mut pdm, pg, j as u32) };
        }
    }
    let mut rns = vec![unsafe { core::mem::zeroed::<CScopeGenerationRunV3>() }; rcnt as usize];
    let rs = unsafe {
        sift_f2b_hook_bytes_read(
            (&raw const m.part_dir).cast(),
            sp.generation_runs_off,
            u64::from(rcnt) * (size_of::<CScopeGenerationRunV3>() as u64),
            rns.as_mut_ptr().cast(),
            err,
        )
    };
    if rs == SiftStatus::Ok {
        for rn in &rns {
            let mut pj = 0u32;
            if rn.part_gen == 0
                || !unsafe { sift_pg_gen_map_find((&raw const pdm).cast(), rn.part_gen, &mut pj) }
            {
                continue;
            }
            let idx = p.n;
            let mut pos = idx as usize;
            let mut sl_ptr: *mut c_void = ptr::null_mut();
            let rs = unsafe {
                sift_pg_scan_parts_add(
                    p_ptr,
                    pts.add(pj as usize),
                    sp.partition_id,
                    rn.local_base as u32,
                    rn.granule_count,
                    &mut sl_ptr,
                    err,
                )
            };
            if rs != SiftStatus::Ok {
                return rs;
            }
            let sl = unsafe { &mut *sl_ptr.cast::<CScopeSlot>() };
            sl.phys_first = rn.physical_first;
            while pos > 0
                && unsafe { (*p.s.add(*p.slot_order.add(pos - 1) as usize)).base } > sl.base
            {
                unsafe { *p.slot_order.add(pos) = *p.slot_order.add(pos - 1) };
                pos -= 1;
            }
            unsafe { *p.slot_order.add(pos) = idx };
        }
    }
    unsafe {
        if !pdm.gen_arr.is_null() {
            sift_host_free(pdm.gen_arr.cast());
        }
        if !pdm.val_arr.is_null() {
            sift_host_free(pdm.val_arr.cast());
        }
        if !pts.is_null() {
            sift_host_free(pts.cast());
        }
    }
    if rs != SiftStatus::Ok {
        return rs;
    }
    unsafe { sift_pg_over_slot_of(p_ptr, gidx, out, g, err) }
}

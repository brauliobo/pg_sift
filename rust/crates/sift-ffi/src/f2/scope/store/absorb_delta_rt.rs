//! Pure-Rust absorbed-delta verification, counted-cell patching, and
//! unread-delta planning (split from `absorb_rt.rs`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_free, sift_host_realloc};
use crate::f2::cube::abi::{
    SiftScopeAbsorbedC, SiftScopeAbsorbedCellC, SiftScopeMetaC, SiftScopeRowsFullC,
};
use crate::f2::cube::absorbed::{
    sift_rs_f2a_scope_absorbed_read, sift_scope_absorbed_cells, sift_scope_absorbed_delta,
    sift_scope_absorbed_rows, sift_scope_absorbed_set_cells, sift_scope_absorbed_span_rows,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartitionEntry};

use super::absorb::{CSiftScopeAbsorbedCell, CSiftScopeRowHits, sift_rs_f2b_moved};
use super::absorb_rt::{
    absorbs_flags, part_at_wm, sift_f2b_hook_absorbable_rows, sift_f2b_hook_view_absorbed,
    sift_pg_cd_gran_cells, sift_pg_cd_part_map_free, sift_pg_cd_settled_part_map,
    sift_pg_deltas_unread_part, sift_pg_dv_granule, sift_pg_dv_read_for_part,
    sift_pg_f2_store_open, sift_pg_f24_ext_write_allowed, sift_pg_gran_counted_check,
    sift_pg_horizon_u64, sift_pg_manifest_find_part_descs, sift_pg_phase_visit_abs,
    sift_pg_storage_cfg_build,
};
use super::cfg_structs::{
    CScopeCfgFull, base_measures_of, sift_pg_f2_delta_attnum, sift_pg_slot_phys_direct,
};
use super::delta_rt::{sift_host_pg_mcxt_reset, sift_pg_over_slot_part};
use super::dims_lin_rt::sift_pg_gen_map_find;
use super::hooks_exec2::{
    sift_rs_f2b_diff_absorbed_cells, sift_rs_f2b_plain_meas_leaf,
    sift_rs_f2b_verify_absorbed_subset,
};
use super::pg_leaf::{
    create_temp_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_switch, sift_pg_part_open_desc,
    sift_pg_seg_corrupt,
};
use super::refresh_budget::CSiftF2PartDiff;
use super::scan_storage::CSiftScopeStorage;
use super::store_structs::{CGenMap, CManifestRead, CSiftPart, sift_pg_meta_map};
use super::structs::{CScopeDv, CScopeParts, CScopeSlot};

#[allow(unused_imports)]
use crate::abi::consts::SIFT_CDCOL_HAS_TAG;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CDCOL_IS_NULL;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_CDCOL_KEY_ABSENT;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_SMETA_DUAL_EXCL;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_SMETA_NULL_FILTERED;

pub(crate) unsafe fn sift_f2b_hook_absorbed_verify_run(
    index: *mut c_void,
    base: *mut c_void,
    m_ptr: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_phase_visit_abs(8) };
    let m = unsafe { &*m_ptr.cast::<SiftScopeMetaC>() };
    let mut a: SiftScopeAbsorbedC = unsafe { core::mem::zeroed() };
    let rs =
        unsafe { sift_rs_f2a_scope_absorbed_read((&raw const m.absorbed).cast(), &mut a, err) };
    if rs != SiftStatus::Ok || a.nentries == 0 {
        return rs;
    }
    let mut gens: Vec<u64> = Vec::new();
    for i in 0..(a.nentries as usize) {
        let g = unsafe { (*a.ent.add(i)).part_gen };
        if gens.last().copied() != Some(g) {
            gens.push(g);
        }
    }
    let mut descs = vec![unsafe { core::mem::zeroed::<CSiftPartDesc>() }; gens.len()];
    let mut pids = vec![0u32; gens.len()];
    let mut found = vec![false; gens.len()];
    let rs = unsafe {
        sift_pg_manifest_find_part_descs(
            base,
            gens.as_ptr(),
            gens.len() as u32,
            descs.as_mut_ptr(),
            pids.as_mut_ptr(),
            found.as_mut_ptr(),
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    for i in 0..gens.len() {
        if !found[i] {
            continue;
        }
        let mut part_ptr: *mut c_void = ptr::null_mut();
        let rs = unsafe {
            sift_pg_part_open_desc(
                base,
                (&raw const descs[i]).cast(),
                pids[i],
                &mut part_ptr,
                err,
            )
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        unsafe { sift_pg_phase_visit_abs(9) };
        let mut dv_ptr: *mut CScopeDv = ptr::null_mut();
        let rs = unsafe {
            sift_pg_dv_read_for_part(base, &descs[i], pids[i], part_ptr, &mut dv_ptr, err)
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let ngran = unsafe { (*part_ptr.cast::<CSiftPart>()).hdr.ngranules };
        for g in 0..ngran {
            let mut n = 0u32;
            let mut bad = 0u16;
            let rows = unsafe { sift_scope_absorbed_rows(&a, gens[i], g, &mut n) };
            let dg = if n > 0 && !dv_ptr.is_null() {
                unsafe { sift_pg_dv_granule(dv_ptr, g) }
            } else {
                ptr::null()
            };
            let (d_rows, d_n) = if dg.is_null() {
                (ptr::null(), 0u32)
            } else {
                unsafe { ((*dg).rows.cast_const(), (*dg).ndead as u32) }
            };
            if n > 0
                && !unsafe { sift_rs_f2b_verify_absorbed_subset(rows, n, d_rows, d_n, &mut bad) }
            {
                let msg = std::ffi::CString::new(format!(
                    "The scope summary leaves out row {bad} which is not deleted."
                ))
                .unwrap_or_default();
                return unsafe { sift_pg_seg_corrupt(index, gens[i], msg.as_ptr(), err) };
            }
        }
        if unsafe { sift_scope_absorbed_span_rows(&a, gens[i], ngran, u32::MAX) } > 0 {
            return unsafe {
                sift_pg_seg_corrupt(
                    index,
                    gens[i],
                    c"The scope summary leaves out rows past the last granule of a part.".as_ptr(),
                    err,
                )
            };
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_patch_counted_info(
    p_ptr: *mut c_void,
    s_ptr: *mut c_void,
    g: u32,
    bm: *mut i32,
    nc: *mut u32,
    cells: *mut *const CSiftScopeAbsorbedCell,
) {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let ab = unsafe { sift_f2b_hook_view_absorbed(p_ptr) };
    let pg = unsafe { (*s_ptr.cast::<CScopeSlot>()).part_gen };
    unsafe {
        sift_pg_phase_visit_abs(10);
        *bm = base_measures_of(sc);
        *cells = sift_scope_absorbed_cells(ab.cast(), pg, g, nc).cast();
    }
}

pub(crate) unsafe fn sift_f2b_hook_patch_counted_meas_ptrs(
    p_ptr: *mut c_void,
    r_ptr: *mut c_void,
    m: i32,
    att: *mut i16,
    mp: *mut *mut u64,
    np: *mut *mut u8,
) {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let r = unsafe { &*r_ptr.cast::<SiftScopeRowsFullC>() };
    unsafe {
        *att = sift_pg_f2_delta_attnum(p.store, sc.meas_leaf[m as usize]);
        *mp = r.meas[m as usize].cast_mut().cast();
        *np = r.meas_null[m as usize].cast_mut();
    }
}

pub(crate) unsafe fn sift_f2b_hook_gran_counted_run(
    p_ptr: *mut c_void,
    s_ptr: *mut c_void,
    gm_ptr: *const c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_phase_visit_abs(11) };
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let pg = unsafe { (*s_ptr.cast::<CScopeSlot>()).part_gen };
    let gid = unsafe { *gm_ptr.cast::<u32>() };
    let mut nc = 0u32;
    let c = unsafe { sift_scope_absorbed_cells(p.absorbed.cast(), pg, gid, &mut nc) };
    unsafe { sift_pg_gran_counted_check(c, nc, gm_ptr, ok_out, err) }
}

unsafe fn is_plain_meas(sc: &CScopeCfgFull, excl: i32, leaf: i32) -> bool {
    unsafe {
        sift_pg_phase_visit_abs(12);
        sift_rs_f2b_plain_meas_leaf(
            leaf,
            sc.member_leaf,
            sc.time_leaf,
            excl,
            sc.ring_leaf.as_ptr(),
            (sc.nrings - 1).max(0) as u32,
            sc.dim_leaf.as_ptr(),
            u32::from(sc.shape.ndims),
        )
    }
}

unsafe fn counted_bloom(store: *const c_void, sc: &CScopeCfgFull, meta: &SiftScopeMetaC) -> u64 {
    let excl = if (meta.hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 {
        meta.hdr.reserved[1] as i32
    } else {
        -1
    };
    let mut bloom = 0u64;
    unsafe { sift_pg_phase_visit_abs(13) };
    let bm = unsafe { base_measures_of(sc) };
    for m in 0..bm.max(0) {
        if m != sc.dset_filter_meas && unsafe { is_plain_meas(sc, excl, sc.meas_leaf[m as usize]) }
        {
            let att = unsafe { sift_pg_f2_delta_attnum(store, sc.meas_leaf[m as usize]) };
            if att > 0 {
                bloom |= 1u64 << ((att as u32) & 63);
            }
        }
    }
    bloom
}

pub(crate) unsafe fn sift_f2b_hook_absorb_deltas_run(
    p_ptr: *mut c_void,
    a_ptr: *mut c_void,
    horizon_u64: u64,
    hits: *mut CSiftScopeRowHits,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_phase_visit_abs(14) };
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let a = unsafe { &mut *a_ptr.cast::<SiftScopeAbsorbedC>() };
    let cx = match unsafe { create_temp_mcxt(c"sift scope counted cells".as_ptr(), err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let bm = unsafe { base_measures_of(sc) };
    let mut status = SiftStatus::Ok;
    for i in 0..p.n.max(0) as usize {
        let s_ptr = unsafe { p.s.add(i) };
        let s = unsafe { &*s_ptr };
        if s.part_gen == 0 || s.pruned {
            continue;
        }
        let old = unsafe { sift_scope_absorbed_delta(p.absorbed_old.cast(), s.part_gen) };
        let was = unsafe { sift_pg_mcxt_switch(cx) };
        let mut dummy_phys = -1i32;
        unsafe { sift_pg_phase_visit_abs(26) };
        status = unsafe {
            sift_pg_slot_phys_direct(
                p_ptr,
                s_ptr.cast(),
                sc.member_leaf,
                false,
                &mut dummy_phys,
                err,
            )
        };
        let mut pe: *const CSiftPartitionEntry = ptr::null();
        if status == SiftStatus::Ok {
            unsafe { sift_pg_phase_visit_abs(27) };
            let entries = p.mr_entries.cast::<CSiftPartitionEntry>();
            for k in 0..p.mr_n.max(0) as usize {
                if unsafe { (*entries.add(k)).part_id } == s.part_id {
                    pe = unsafe { entries.add(k) };
                    break;
                }
            }
            if pe.is_null() {
                status = unsafe {
                    sift_pg_seg_corrupt(
                        p.rel,
                        s.part_gen,
                        c"The scope summary counts column deltas of a part no partition holds."
                            .as_ptr(),
                        err,
                    )
                };
            }
        }
        let mut pcv: Vec<SiftScopeAbsorbedCellC> = Vec::new();
        let mut cnt = false;
        if status == SiftStatus::Ok {
            let mut part_ptr: *mut c_void = ptr::null_mut();
            status = unsafe { sift_pg_over_slot_part(p_ptr, s_ptr.cast(), &mut part_ptr, err) };
            let mut map: *mut c_void = ptr::null_mut();
            let ng = if status == SiftStatus::Ok {
                unsafe { (*part_ptr.cast::<CSiftPart>()).hdr.ngranules }
            } else {
                0
            };
            if status == SiftStatus::Ok {
                status = unsafe {
                    sift_pg_cd_settled_part_map(
                        p.rel,
                        pe,
                        p.mr_version,
                        s.part_gen,
                        ng,
                        horizon_u64,
                        &mut map,
                        err,
                    )
                };
            }
            if status == SiftStatus::Ok && !map.is_null() {
                cnt = true;
                for g in 0..ng {
                    if !cnt {
                        break;
                    }
                    let mut gcells: *mut SiftScopeAbsorbedCellC = ptr::null_mut();
                    let mut gn = 0u32;
                    status = unsafe { sift_pg_cd_gran_cells(map, g, &mut gcells, &mut gn, err) };
                    if status != SiftStatus::Ok {
                        break;
                    }
                    for ci in 0..(gn as usize) {
                        let cell = unsafe { *gcells.add(ci) };
                        let mut okc = false;
                        unsafe { sift_pg_phase_visit_abs(28) };
                        if (cell.flags & (SIFT_CDCOL_HAS_TAG | SIFT_CDCOL_KEY_ABSENT)) == 0 {
                            for m in 0..bm.max(0) {
                                if m != sc.dset_filter_meas
                                    && sc.meas_leaf[m as usize] >= 0
                                    && cell.attnum
                                        == unsafe {
                                            sift_pg_f2_delta_attnum(
                                                p.store,
                                                sc.meas_leaf[m as usize],
                                            )
                                        }
                                {
                                    let is_flt = (sc.shape.float_meas.w[(m as usize) >> 6]
                                        & (1u64 << ((m as usize) & 63)))
                                        != 0;
                                    let want_k = if is_flt {
                                        SIFT_CELL_F8 as u8
                                    } else {
                                        SIFT_CELL_INT as u8
                                    };
                                    let kind = (cell.flags >> 1) & 0x03;
                                    okc = unsafe {
                                        is_plain_meas(sc, p.excl_leaf, sc.meas_leaf[m as usize])
                                    } && ((cell.flags & SIFT_CDCOL_IS_NULL) != 0
                                        || kind == want_k);
                                    break;
                                }
                            }
                        }
                        if !okc {
                            cnt = false;
                            break;
                        }
                        pcv.push(cell);
                    }
                }
                unsafe { sift_pg_cd_part_map_free(map) };
            }
            cnt = cnt && s.map.is_null();
        }
        let _ = unsafe { sift_pg_mcxt_switch(was) };
        if status != SiftStatus::Ok {
            break;
        }
        a.seen = horizon_u64;
        if cnt {
            let (wc, nw) = if old.is_null() {
                (ptr::null(), 0u32)
            } else {
                let ao = unsafe { &*p.absorbed_old.cast::<SiftScopeAbsorbedC>() };
                let od = unsafe { &*old };
                (
                    unsafe { ao.cells.add(od.off as usize) }.cast_const(),
                    od.n as u32,
                )
            };
            let mut mv: *mut u64 = ptr::null_mut();
            let mut nm = 0u32;
            unsafe { sift_pg_phase_visit_abs(15) };
            status = unsafe {
                sift_rs_f2b_diff_absorbed_cells(
                    wc.cast(),
                    nw,
                    pcv.as_ptr().cast(),
                    pcv.len() as u32,
                    &mut mv,
                    &mut nm,
                    err,
                )
            };
            if status != SiftStatus::Ok {
                break;
            }
            if nm > 0 {
                unsafe {
                    sift_scope_absorbed_set_cells(a, s.part_gen, pcv.as_ptr(), pcv.len() as u64)
                };
                status = unsafe { sift_rs_f2b_moved(p_ptr, s_ptr.cast(), mv, nm, hits, err) };
                unsafe { sift_host_free(mv.cast()) };
                if status != SiftStatus::Ok {
                    break;
                }
            }
        }
        status = unsafe { sift_host_pg_mcxt_reset(cx.cast(), err) };
        if status != SiftStatus::Ok {
            break;
        }
    }
    let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), err) };
    status
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_diff_deltas_run(
    rel: *mut c_void,
    store: *const c_void,
    sc_ptr: *const c_void,
    old_ptr: *const c_void,
    mr_ptr: *const c_void,
    d_ptr: *mut CSiftF2PartDiff,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sc = unsafe { &*sc_ptr.cast::<CScopeCfgFull>() };
    let old = unsafe { &*old_ptr.cast::<SiftScopeMetaC>() };
    let mr = unsafe { &*mr_ptr.cast::<CManifestRead>() };
    let d = unsafe { &mut *d_ptr };
    let bloom = unsafe { counted_bloom(store, sc, old) };
    unsafe { sift_pg_phase_visit_abs(16) };
    if !(absorbs_flags(old.hdr.flags) && unsafe { sift_pg_f24_ext_write_allowed() } && bloom != 0) {
        return SiftStatus::Ok;
    }
    let mut a: SiftScopeAbsorbedC = unsafe { core::mem::zeroed() };
    let rs =
        unsafe { sift_rs_f2a_scope_absorbed_read((&raw const old.absorbed).cast(), &mut a, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let mut hz = 0u64;
    let rs = unsafe { sift_pg_horizon_u64(rel, &mut hz, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let new_cap = (d.nabsorbing as usize) + (mr.n.max(0) as usize);
    let nb = new_cap.max(1) * size_of::<u64>();
    let arr = if d.absorbing.is_null() {
        unsafe { crate::f2::scope::store::common::host_alloc_cur(nb, false, err) }
    } else {
        unsafe { sift_host_realloc(d.absorbing.cast(), ptr::null_mut(), nb, err) }
    }
    .cast::<u64>();
    if arr.is_null() {
        return SiftStatus::ErrOom;
    }
    d.absorbing = arr;
    for k in 0..mr.n.max(0) as usize {
        let e = unsafe { &*mr.entries.add(k) };
        let mut unread = false;
        let rs = unsafe {
            sift_pg_deltas_unread_part(rel, e, mr.version, a.seen, hz, bloom, &mut unread, err)
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        if unread {
            d.delta_partitions += 1;
            unsafe { *d.absorbing.add(d.nabsorbing as usize) = e.part_id };
            d.nabsorbing += 1;
        }
    }
    if d.nabsorbing > 1 {
        let sl = unsafe { slice::from_raw_parts_mut(d.absorbing, d.nabsorbing as usize) };
        sl.sort_unstable();
        let mut w = 0usize;
        for r in 0..sl.len() {
            if w == 0 || sl[r] != sl[w - 1] {
                sl[w] = sl[r];
                w += 1;
            }
        }
        d.nabsorbing = w as u32;
    }
    SiftStatus::Ok
}

use super::w5a_structs::CPlanPartList;

#[repr(C)]
struct PlanSnapAbsPrefix {
    _pad0: [u8; 16],
    manifest_version: u64,
    _pad1: [u8; 16],
    total_dead: u64,
    _pad2: [u8; 36],
    npartitions: i32,
    partitions: *const CSiftPartitionEntry,
    partlists: *const CPlanPartList,
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_plan_deltas_unread_run(
    base: *mut c_void,
    index: *mut c_void,
    meta_ptr: *const c_void,
    plan_ptr: *const c_void,
    min_absorb: u64,
    unread_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_phase_visit_abs(17);
        *unread_out = false;
    }
    let meta = unsafe { &*meta_ptr.cast::<SiftScopeMetaC>() };
    if !(absorbs_flags(meta.hdr.flags) && unsafe { sift_pg_f24_ext_write_allowed() }) {
        return SiftStatus::Ok;
    }
    let st = CSiftScopeStorage {
        base,
        summaries: index,
        summary_gen: 0,
        rest: [0; 2],
    };
    let mut store: *mut c_void = ptr::null_mut();
    let rs = unsafe { sift_pg_f2_store_open(base, &mut store, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let mut hz = 0u64;
    let rs = unsafe { sift_pg_horizon_u64(base, &mut hz, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let mut cfg: CScopeCfgFull = unsafe { core::mem::zeroed() };
    let rs = unsafe { sift_pg_storage_cfg_build(&st, store, 0, (&raw mut cfg).cast(), err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let bloom = unsafe { counted_bloom(store, &cfg, meta) };
    let mut a: SiftScopeAbsorbedC = unsafe { core::mem::zeroed() };
    let rs =
        unsafe { sift_rs_f2a_scope_absorbed_read((&raw const meta.absorbed).cast(), &mut a, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let plan = unsafe { &*plan_ptr.cast::<PlanSnapAbsPrefix>() };
    let mut unread = false;
    if bloom != 0 {
        for i in 0..plan.npartitions.max(0) as usize {
            if unread {
                break;
            }
            let e = unsafe { &*plan.partitions.add(i) };
            let rs = unsafe {
                sift_pg_deltas_unread_part(
                    base,
                    e,
                    plan.manifest_version,
                    a.seen,
                    hz,
                    bloom,
                    &mut unread,
                    err,
                )
            };
            if rs != SiftStatus::Ok {
                return rs;
            }
        }
    }
    if !unread && min_absorb > 0 && plan.total_dead > 0 && !plan.partlists.is_null() {
        let mut named = CGenMap {
            gen_arr: ptr::null_mut(),
            val_arr: ptr::null_mut(),
            mask: 0,
            _pad: 0,
        };
        let mut hn = false;
        let mut ab = 0u64;
        for i in 0..plan.npartitions.max(0) as usize {
            if ab >= min_absorb {
                break;
            }
            if unsafe { (*plan.partitions.add(i)).total_dead } == 0 {
                continue;
            }
            let pl = unsafe { &*plan.partlists.add(i) };
            for j in 0..pl.nparts.max(0) as usize {
                if ab >= min_absorb {
                    break;
                }
                let d = unsafe { &*pl.parts.add(j) };
                if !part_at_wm(d, meta.hdr.flags) {
                    continue;
                }
                let r = unsafe {
                    sift_f2b_hook_absorbable_rows(
                        (d as *const CSiftPartDesc).cast(),
                        (&raw const a).cast(),
                        hz,
                    )
                };
                if r == 0 {
                    continue;
                }
                if !hn {
                    let rs = unsafe { sift_pg_meta_map(meta_ptr, &mut named, err) };
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    hn = true;
                }
                let mut at = 0u32;
                if unsafe { sift_pg_gen_map_find((&raw const named).cast(), d.part_gen, &mut at) } {
                    ab += r;
                }
            }
        }
        if hn {
            unsafe {
                if !named.gen_arr.is_null() {
                    sift_host_free(named.gen_arr.cast());
                }
                if !named.val_arr.is_null() {
                    sift_host_free(named.val_arr.cast());
                }
            }
        }
        unread = ab >= min_absorb;
    }
    unsafe { *unread_out = unread };
    SiftStatus::Ok
}

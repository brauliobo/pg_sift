use super::absorb::{CSiftScopeAbsorbedCell, CSiftScopeRowHits, sift_rs_f2b_moved};
use super::absorb_rt::{
    absorbs_flags, part_at_wm, sift_f2b_hook_absorbable_rows, sift_f2b_hook_view_absorbed,
    sift_pg_cd_gran_cells, sift_pg_cd_part_map_free, sift_pg_cd_settled_part_map,
    sift_pg_deltas_unread_part, sift_pg_dv_granule, sift_pg_dv_read_for_part,
    sift_pg_f2_store_open, sift_pg_f24_ext_write_allowed, sift_pg_gran_counted_check,
    sift_pg_horizon_u64, sift_pg_manifest_find_part_descs, sift_pg_storage_cfg_build,
};
use super::hooks_exec2::{
    sift_rs_f2b_diff_absorbed_cells, sift_rs_f2b_plain_meas_leaf,
    sift_rs_f2b_verify_absorbed_subset,
};
use super::pg_leaf::{
    create_temp_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_switch, sift_pg_part_open_desc,
    sift_pg_seg_corrupt,
};
use super::scan_storage::CSiftScopeStorage;
use super::structs::{CScopeParts, CScopeSlot};
use crate::abi::consts::{SIFT_CDCOL_HAS_TAG, SIFT_CDCOL_IS_NULL};
use crate::c::{sift_host_free, sift_host_realloc};
use crate::f2::consts::{SIFT_CDCOL_KEY_ABSENT, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_NULL_FILTERED};
use crate::f2::cube::abi::{
    SiftScopeAbsorbedC, SiftScopeAbsorbedCellC, SiftScopeMetaC, SiftScopeRowsFullC,
};
use crate::f2::cube::absorbed::{
    sift_rs_f2a_scope_absorbed_read, sift_scope_absorbed_cells, sift_scope_absorbed_delta,
    sift_scope_absorbed_rows, sift_scope_absorbed_set_cells, sift_scope_absorbed_span_rows,
};
use crate::scope::store::Phase;
use crate::scope::store::cfg::structs::{
    CScopeCfgFull, base_measures_of, sift_pg_f2_delta_attnum, sift_pg_slot_phys_direct,
};
use crate::scope::store::delta::rt::{sift_host_pg_mcxt_reset, sift_pg_over_slot_part};
use crate::scope::store::dims::lin_rt::sift_pg_gen_map_find;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::types::{CGenMap, CManifestRead, sift_pg_meta_map};
use crate::shared::CSiftPartitionEntry;
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::{HostRel, SiftStatus};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn sift_f2b_hook_absorbed_verify_run(
    index: *mut HostRel,
    base: *mut sift_abi::HostRel,
    m_ptr: *const SiftScopeMetaC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        Phase::AbsorbedVerify.visit();
        let m = &*m_ptr;
        let mut a = SiftScopeAbsorbedC::default();
        let rs = crate::status_of(
            err,
            sift_rs_f2a_scope_absorbed_read((&raw const m.absorbed), &mut a),
        );
        if rs != SiftStatus::Ok || a.nentries == 0 {
            return rs;
        }
        let mut gens: Vec<u64> = Vec::new();
        for i in 0..(a.nentries as usize) {
            let g = (*a.ent.add(i)).part_gen;
            if gens.last().copied() != Some(g) {
                gens.push(g);
            }
        }
        let mut descs = vec![<CSiftPartDesc as FromZeros>::new_zeroed(); gens.len()];
        let mut pids = vec![0u32; gens.len()];
        let mut found = vec![false; gens.len()];
        crate::try_status!(crate::status_of(
            err,
            sift_pg_manifest_find_part_descs(
                base,
                gens.as_ptr(),
                gens.len() as u32,
                descs.as_mut_ptr(),
                pids.as_mut_ptr(),
                found.as_mut_ptr()
            )
        ));
        for i in 0..gens.len() {
            if !found[i] {
                continue;
            }
            let mut part_ptr = ptr::null_mut();
            crate::try_status!(crate::status_of(
                err,
                sift_pg_part_open_desc(
                    base.cast(),
                    (&raw const descs[i]).cast(),
                    pids[i],
                    &mut part_ptr
                )
            ));
            Phase::VerifyPartRows.visit();
            let mut dv_ptr = ptr::null_mut();
            crate::try_status!(crate::status_of(
                err,
                sift_pg_dv_read_for_part(base, &descs[i], pids[i], part_ptr, &mut dv_ptr)
            ));
            let ngran = (*part_ptr).hdr.ngranules;
            for g in 0..ngran {
                let (mut n, mut bad) = (0u32, 0u16);
                let rows = sift_scope_absorbed_rows(&a, gens[i], g, &mut n);
                let dg = if n > 0 && !dv_ptr.is_null() {
                    sift_pg_dv_granule(dv_ptr, g)
                } else {
                    ptr::null()
                };
                let (d_rows, d_n) = if dg.is_null() {
                    (ptr::null(), 0u32)
                } else {
                    ((*dg).rows.cast_const(), (*dg).ndead as u32)
                };
                if n > 0
                    && !sift_rs_f2b_verify_absorbed_subset(
                        opt_slice(rows, n as usize),
                        opt_slice(d_rows, d_n as usize),
                        &mut bad,
                    )
                {
                    let msg = std::ffi::CString::new(format!(
                        "The scope summary leaves out row {bad} which is not deleted."
                    ))
                    .unwrap_or_default();
                    return crate::status_of(
                        err,
                        sift_pg_seg_corrupt(index, gens[i], msg.as_ptr()),
                    );
                }
            }
            if sift_scope_absorbed_span_rows(&a, gens[i], ngran, u32::MAX) > 0 {
                return crate::status_of(
                    err,
                    sift_pg_seg_corrupt(
                        index,
                        gens[i],
                        c"The scope summary leaves out rows past the last granule of a part."
                            .as_ptr(),
                    ),
                );
            }
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_patch_counted_info(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    bm: &mut i32,
    nc: &mut u32,
    cells: &mut *const CSiftScopeAbsorbedCell,
) {
    unsafe {
        let p = &*p_ptr.cast::<CScopeParts>();
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        let ab = sift_f2b_hook_view_absorbed(&*p_ptr.cast::<CScopeParts>());
        let pg = (*s_ptr).part_gen;
        Phase::PatchCounted.visit();
        *bm = base_measures_of(sc);
        *cells = sift_scope_absorbed_cells(ab.cast(), pg, g, nc).cast();
    }
}
pub(crate) unsafe fn sift_f2b_hook_patch_counted_meas_ptrs(
    p_ptr: *mut CScopeParts,
    r_ptr: *mut SiftScopeRowsFullC,
    m: i32,
    att: &mut i16,
    mp: &mut *mut u64,
    np: &mut *mut u8,
) {
    unsafe {
        let p = &*p_ptr;
        let (sc, r) = (&*p.sc.cast::<CScopeCfgFull>(), &*r_ptr);
        *att = sift_pg_f2_delta_attnum(p.store, sc.meas_leaf[m as usize]);
        *mp = r.meas[m as usize].cast_mut().cast();
        *np = r.meas_null[m as usize].cast_mut();
    }
}
pub(crate) unsafe fn sift_f2b_hook_gran_counted_run(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    gm_ptr: *const c_void,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        Phase::GranCounted.visit();
        let (p, pg, gid) = (&*p_ptr, (*s_ptr).part_gen, *gm_ptr.cast::<u32>());
        let mut nc = 0u32;
        let c = sift_scope_absorbed_cells(p.absorbed.cast(), pg, gid, &mut nc);
        sift_pg_gran_counted_check(c, nc, gm_ptr, ok_out)
    }
}
fn is_plain_meas(sc: &CScopeCfgFull, excl: i32, leaf: i32) -> bool {
    Phase::PlainMeasure.visit();
    sift_rs_f2b_plain_meas_leaf(
        leaf,
        sc.member_leaf,
        sc.time_leaf,
        excl,
        &sc.ring_leaf[..(sc.nrings - 1).max(0) as usize],
        &sc.dim_leaf[..usize::from(sc.shape.ndims)],
    )
}
unsafe fn counted_bloom(
    store: *const sift_pg_table::types::CSiftF2Store,
    sc: &CScopeCfgFull,
    meta: &SiftScopeMetaC,
) -> u64 {
    let excl = if (meta.hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 {
        meta.hdr.reserved[1] as i32
    } else {
        -1
    };
    let mut bloom = 0u64;
    Phase::CountedBloom.visit();
    let bm = base_measures_of(sc);
    for m in 0..bm.max(0) {
        if m != sc.dset_filter_meas && is_plain_meas(sc, excl, sc.meas_leaf[m as usize]) {
            let att = unsafe { sift_pg_f2_delta_attnum(store, sc.meas_leaf[m as usize]) };
            if att > 0 {
                bloom |= 1u64 << ((att as u32) & 63);
            }
        }
    }
    bloom
}
pub(crate) unsafe fn sift_f2b_hook_absorb_deltas_run(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    a_ptr: *mut SiftScopeAbsorbedC,
    horizon_u64: u64,
    hits: &mut CSiftScopeRowHits,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        Phase::AbsorbDeltas.visit();
        let p = &*p_ptr;
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        let a = &mut *a_ptr.cast::<SiftScopeAbsorbedC>();
        let cx = match create_temp_mcxt(c"sift scope counted cells".as_ptr(), err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let bm = base_measures_of(sc);
        let mut status = SiftStatus::Ok;
        for i in 0..p.n.max(0) as usize {
            let s_ptr = p.s.add(i);
            let s = &*s_ptr;
            if s.part_gen == 0 || s.pruned {
                continue;
            }
            let old = sift_scope_absorbed_delta(p.absorbed_old.cast(), s.part_gen);
            let was = sift_pg_mcxt_switch(cx);
            let mut dummy_phys = -1i32;
            Phase::ReadPart.visit();
            status = crate::status_of(
                err,
                sift_pg_slot_phys_direct(
                    p_ptr,
                    s_ptr.cast(),
                    sc.member_leaf,
                    false,
                    &mut dummy_phys,
                ),
            );
            let mut pe: *const CSiftPartitionEntry = ptr::null();
            if status == SiftStatus::Ok {
                Phase::SlotEntry.visit();
                let entries = p.mr_entries.cast::<CSiftPartitionEntry>();
                for k in 0..p.mr_n.max(0) as usize {
                    if (*entries.add(k)).part_id == s.part_id {
                        pe = entries.add(k);
                        break;
                    }
                }
                if pe.is_null() {
                    status = crate::status_of(
                        err,
                        sift_pg_seg_corrupt(
                            p.rel,
                            s.part_gen,
                            c"The scope summary counts column deltas of a part no partition holds."
                                .as_ptr(),
                        ),
                    );
                }
            }
            let mut pcv: Vec<SiftScopeAbsorbedCellC> = Vec::new();
            let mut cnt = false;
            if status == SiftStatus::Ok {
                let mut part_ptr = ptr::null_mut();
                status = crate::status_of(err, sift_pg_over_slot_part(p_ptr, s_ptr, &mut part_ptr));
                let mut map = ptr::null_mut();
                let ng = if status == SiftStatus::Ok {
                    (*part_ptr).hdr.ngranules
                } else {
                    0
                };
                if status == SiftStatus::Ok {
                    status = crate::status_of(
                        err,
                        sift_pg_cd_settled_part_map(
                            p.rel,
                            pe,
                            p.mr_version,
                            s.part_gen,
                            ng,
                            horizon_u64,
                            &mut map,
                        ),
                    );
                }
                if status == SiftStatus::Ok && !map.is_null() {
                    cnt = true;
                    for g in 0..ng {
                        if !cnt {
                            break;
                        }
                        let (mut gcells, mut gn) = (ptr::null_mut(), 0u32);
                        status = crate::status_of(
                            err,
                            sift_pg_cd_gran_cells(map, g, &mut gcells, &mut gn),
                        );
                        if status != SiftStatus::Ok {
                            break;
                        }
                        for &cell in opt_slice(gcells, gn as usize) {
                            let mut okc = false;
                            Phase::CountableCol.visit();
                            if (cell.flags & (SIFT_CDCOL_HAS_TAG | SIFT_CDCOL_KEY_ABSENT)) == 0 {
                                for m in 0..bm.max(0) {
                                    if m != sc.dset_filter_meas
                                        && sc.meas_leaf[m as usize] >= 0
                                        && cell.attnum
                                            == sift_pg_f2_delta_attnum(
                                                p.store,
                                                sc.meas_leaf[m as usize],
                                            )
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
                                        okc = is_plain_meas(
                                            sc,
                                            p.excl_leaf,
                                            sc.meas_leaf[m as usize],
                                        ) && ((cell.flags & SIFT_CDCOL_IS_NULL) != 0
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
                    sift_pg_cd_part_map_free(map);
                }
                cnt = cnt && s.map.is_null();
            }
            let _ = sift_pg_mcxt_switch(was);
            if status != SiftStatus::Ok {
                break;
            }
            a.seen = horizon_u64;
            if cnt {
                let (wc, nw) = if old.is_null() {
                    (ptr::null(), 0u32)
                } else {
                    let (ao, od) = (&*p.absorbed_old.cast::<SiftScopeAbsorbedC>(), &*old);
                    (ao.cells.add(od.off as usize).cast_const(), od.n as u32)
                };
                let (mut mv, mut nm) = (ptr::null_mut(), 0u32);
                Phase::MovedRows.visit();
                status = crate::guard::run_ffi(err, || {
                    sift_rs_f2b_diff_absorbed_cells(
                        opt_slice(wc.cast(), nw as usize),
                        opt_slice(pcv.as_ptr().cast(), (pcv.len() as u32) as usize),
                        &mut mv,
                        &mut nm,
                    )
                });
                if status != SiftStatus::Ok {
                    break;
                }
                if nm > 0 {
                    sift_scope_absorbed_set_cells(a, s.part_gen, pcv.as_ptr(), pcv.len() as u64);
                    status = crate::status_of(
                        err,
                        sift_rs_f2b_moved(p_ptr, s_ptr.cast(), mv, nm, &mut *hits),
                    );
                    sift_host_free(mv);
                    if status != SiftStatus::Ok {
                        break;
                    }
                }
            }
            status = sift_host_pg_mcxt_reset(cx, err);
            if status != SiftStatus::Ok {
                break;
            }
        }
        let _ = sift_host_pg_mcxt_delete(cx, err);
        status
    })
}
pub(crate) unsafe fn sift_f2b_hook_diff_deltas_run(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    sc_ptr: *const CScopeCfgFull,
    old_ptr: *const SiftScopeMetaC,
    mr_ptr: *const CManifestRead,
    d_ptr: *mut CSiftF2PartDiff,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (sc, old, mr, d) = (&*sc_ptr, &*old_ptr, &*mr_ptr, &mut *d_ptr);
        let bloom = counted_bloom(store, sc, old);
        Phase::DiffDeltas.visit();
        if !(absorbs_flags(old.hdr.flags) && sift_pg_f24_ext_write_allowed() && bloom != 0) {
            return SiftStatus::Ok;
        }
        let mut a = SiftScopeAbsorbedC::default();
        let rs = crate::status_of(
            err,
            sift_rs_f2a_scope_absorbed_read((&raw const old.absorbed), &mut a),
        );
        sift_pg_base::try_status!(rs);
        let mut hz = 0u64;
        crate::try_status!(crate::status_of(err, sift_pg_horizon_u64(rel, &mut hz)));
        let new_cap = (d.nabsorbing as usize) + (mr.n.max(0) as usize);
        let nb = new_cap.max(1) * size_of::<u64>();
        let arr = if d.absorbing.is_null() {
            crate::f2::scope::store::common::host_alloc_cur(nb, false, err)
        } else {
            sift_host_realloc(d.absorbing.cast(), ptr::null_mut(), nb, err)
        }
        .cast::<u64>();
        if arr.is_null() {
            return SiftStatus::ErrOom;
        }
        d.absorbing = arr;
        for e in opt_slice(mr.entries, mr.n.max(0) as usize) {
            let mut unread = false;
            crate::try_status!(crate::status_of(
                err,
                sift_pg_deltas_unread_part(rel, e, mr.version, a.seen, hz, bloom, &mut unread)
            ));
            if unread {
                d.delta_partitions += 1;
                *d.absorbing.add(d.nabsorbing as usize) = e.part_id;
                d.nabsorbing += 1;
            }
        }
        if d.nabsorbing > 1 {
            let sl = slice::from_raw_parts_mut(d.absorbing, d.nabsorbing as usize);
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
    })
}
use super::slot_abi::CPlanPartList;
#[repr(C)]
pub(crate) struct PlanSnapAbsPrefix {
    _pad0: [u8; 16],
    manifest_version: u64,
    _pad1: [u8; 16],
    total_dead: u64,
    _pad2: [u8; 36],
    npartitions: i32,
    partitions: *const CSiftPartitionEntry,
    partlists: *const CPlanPartList,
}
pub(crate) unsafe fn sift_f2b_hook_plan_deltas_unread_run(
    base: *mut sift_abi::HostRel,
    index: *mut HostRel,
    meta_ptr: *const crate::cube::abi::SiftScopeMetaC,
    plan_ptr: *const PlanSnapAbsPrefix,
    min_absorb: u64,
    unread_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        Phase::PlanDeltasUnread.visit();
        *unread_out = false;

        let meta = unsafe { &*meta_ptr };
        if !(absorbs_flags(meta.hdr.flags) && sift_pg_f24_ext_write_allowed()) {
            return SiftStatus::Ok;
        }
        let st = CSiftScopeStorage::new(base.cast(), index.cast());
        let mut store = ptr::null_mut();
        crate::try_status!(unsafe {
            crate::status_of(err, sift_pg_f2_store_open(base.cast(), &mut store))
        });
        let mut hz = 0u64;
        crate::try_status!(unsafe {
            crate::status_of(err, sift_pg_horizon_u64(base.cast(), &mut hz))
        });
        let mut cfg = CScopeCfgFull::default();
        crate::try_status!(unsafe {
            crate::status_of(
                err,
                sift_pg_storage_cfg_build(&st, store, 0, (&raw mut cfg).cast()),
            )
        });
        let bloom = unsafe { counted_bloom(store, &cfg, meta) };
        let mut a = SiftScopeAbsorbedC::default();
        let rs = unsafe {
            crate::status_of(
                err,
                sift_rs_f2a_scope_absorbed_read((&raw const meta.absorbed), &mut a),
            )
        };
        sift_pg_base::try_status!(rs);
        let plan = unsafe { &*plan_ptr };
        let mut unread = false;
        if bloom != 0 {
            for i in 0..plan.npartitions.max(0) as usize {
                if unread {
                    break;
                }
                let e = unsafe { &*plan.partitions.add(i) };
                crate::try_status!(unsafe {
                    crate::status_of(
                        err,
                        sift_pg_deltas_unread_part(
                            base.cast(),
                            e,
                            plan.manifest_version,
                            a.seen,
                            hz,
                            bloom,
                            &mut unread,
                        ),
                    )
                });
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
                            &*(d as *const CSiftPartDesc),
                            (&raw const a).cast(),
                            hz,
                        )
                    };
                    if r == 0 {
                        continue;
                    }
                    if !hn {
                        crate::try_status!(unsafe {
                            crate::status_of(err, sift_pg_meta_map(meta_ptr, &mut named))
                        });
                        hn = true;
                    }
                    let mut at = 0u32;
                    if unsafe {
                        sift_pg_gen_map_find((&raw const named).cast(), d.part_gen, &mut at)
                    } {
                        ab += r;
                    }
                }
            }
            if hn {
                unsafe {
                    if !named.gen_arr.is_null() {
                        sift_host_free(named.gen_arr);
                    }
                    if !named.val_arr.is_null() {
                        sift_host_free(named.val_arr);
                    }
                }
            }
            unread = ab >= min_absorb;
        }
        *unread_out = unread;
        SiftStatus::Ok
    })
}

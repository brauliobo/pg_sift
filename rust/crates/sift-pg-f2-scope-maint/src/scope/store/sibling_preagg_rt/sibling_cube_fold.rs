use super::super::INVALID_BLOCK_NUMBER;
use super::super::pg_leaf::sift_pg_mcxt_switch;
use super::super::query_rt::sift_pg_over_slot_of;
use super::super::sibling_preagg::{PreaggGranWireFfi, sift_rs_f2b_preagg_decode_gran};
use super::super::structs::{CScopeParts, CScopeSlot};
use super::*;
use crate::f2::cube::abi::SiftScopePreaggCellC;
use crate::scope::store::cfg::structs::{
    CPartDict, CScopeCfgFull, sift_pg_part_dict_load, sift_pg_slot_leaf_exact,
    sift_pg_slot_phys_direct,
};
use crate::scope::store::delta::rt::{sift_host_pg_mcxt_reset, sift_pg_over_slot_part};
use crate::scope::store::dims::decode_rt::sift_f2s_dim_canon_str;
use crate::scope::store::list::lineage::sift_rs_f2b_preagg_step_gran;
use crate::scope::store::pg::sift_pg_w4_derived_granule_span;
use crate::scope::store::pg::{
    sift_pg_w4_derived_is_slice, sift_pg_w4_derived_payload_slot, sift_pg_w4_pag_cell_size,
    sift_pg_w4_preagg_dv_current, sift_pg_w4_preagg_gran_read, sift_pg_w4_preagg_gran_rec,
    sift_pg_w4_preagg_open_part_sec, sift_pg_w4_preagg_stored_part,
};
use crate::shared::SiftMeasMaskC;
use core::ffi::c_void;
use core::{ptr, slice};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::pg::frame::pg_rs_call;
pub(super) unsafe fn leaf_direct_exact(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    leaf: i32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut ph = -1i32;
        crate::check_status(crate::status_of(
            err,
            sift_pg_slot_phys_direct(p, s.cast(), leaf, false, &mut ph),
        ))?;
        if ph != leaf {
            return Ok(false);
        }
        let mut ex = false;
        let rs = crate::status_of(err, sift_pg_slot_leaf_exact(p, s.cast(), leaf, &mut ex));
        if rs != SiftStatus::Ok {
            Err(rs)
        } else {
            Ok(ex)
        }
    }
}
pub(super) unsafe fn slot_leaves_direct_exact(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    sp: &CSiblingPreagg,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let sc = &*(*p).sc.cast::<CScopeCfgFull>();
        if !leaf_direct_exact(p, s, sc.member_leaf, err)? {
            return Ok(false);
        }
        if sc.time_leaf >= 0 && !leaf_direct_exact(p, s, sc.time_leaf, err)? {
            return Ok(false);
        }
        for d in 0..usize::from(sc.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
            if !leaf_direct_exact(p, s, i32::from(sc.dim_desc[d].leaf), err)? {
                return Ok(false);
            }
        }
        for m in 0..usize::from(sc.shape.nmeas).min(SIFT_SCOPE_MEAS_CAP) {
            if !leaf_direct_exact(p, s, sc.meas_leaf[m], err)? {
                return Ok(false);
            }
        }
        if sp.has_maps {
            if !leaf_direct_exact(p, s, sp.map_group_leaf, err)?
                || !leaf_direct_exact(p, s, sp.map_key_leaf, err)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub(super) struct PreaggDimMaps {
    code: [Vec<i64>; SIFT_SCOPE_DIMS_CAP],
    key_to_slot: Vec<i16>,
}
pub(super) unsafe fn load_dim_maps(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    sp: &CSiblingPreagg,
    index: *mut HostRel,
    ppart: *mut sift_pg_col::host::types::CSiftPart,
    cd: &CPreaggCubeFull,
    cand: &SiblingPreaggCand,
    err: *mut SiftErrBuf,
) -> Result<Option<PreaggDimMaps>, SiftStatus> {
    unsafe {
        let sc = &*(*p).sc.cast::<CScopeCfgFull>();
        let mut dm = PreaggDimMaps {
            code: core::array::from_fn(|_| Vec::new()),
            key_to_slot: Vec::new(),
        };
        let mut base_part = ptr::null_mut();
        let load_dict = |leaf: i32,
                         base_part: &mut *mut sift_pg_col::host::types::CSiftPart|
         -> Result<*const CPartDict, SiftStatus> {
            let mut dict = ptr::null();
            crate::check_status(crate::status_of(
                &mut *err,
                sift_pg_part_dict_load(index, ppart, leaf, &mut dict),
            ))?;
            if dict.is_null() {
                if base_part.is_null() {
                    crate::check_status(crate::status_of(
                        &mut *err,
                        sift_pg_over_slot_part(p, s, base_part),
                    ))?;
                }
                crate::check_status(crate::status_of(
                    &mut *err,
                    sift_pg_part_dict_load((*p).rel, *base_part, leaf, &mut dict),
                ))?;
            }
            Ok(dict)
        };
        for d in 0..usize::from(sc.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
            if sc.dim_desc[d].kind != SIFT_SDIM_DICT {
                continue;
            }
            let leaf = i32::from(cd.dim_leaf[cand.dim_map[d] as usize]);
            let dict = load_dict(leaf, &mut base_part)?;
            if dict.is_null() {
                return Ok(None);
            }
            let dr = &*dict;
            dm.code[d].reserve(dr.n as usize);
            for c in 0..dr.n as usize {
                let (o0, o1) = (*dr.off.add(c), *dr.off.add(c + 1));
                let canon = sift_f2s_dim_canon_str(p, dr.bytes.add(o0 as usize), o1 - o0);
                dm.code[d].push(if canon >= 0 {
                    canon
                } else {
                    SIFT_SCOPE_DIM_DICT_UNSEEN
                });
            }
        }
        if sp.has_maps {
            let kdict = load_dict(sp.map_key_leaf, &mut base_part)?;
            if kdict.is_null() {
                return Ok(None);
            }
            let (kd, mm) = (&*kdict, &*sc.map_meas);
            dm.key_to_slot.reserve(kd.n as usize);
            for c in 0..kd.n as usize {
                let (o0, o1) = (*kd.off.add(c), *kd.off.add(c + 1));
                let ks = slice::from_raw_parts(
                    kd.bytes.add(o0 as usize).cast::<u8>(),
                    (o1 - o0) as usize,
                );
                let mut slot = -1i16;
                for mi in 0..usize::from(mm.n).min(SIFT_SCOPE_MEAS_CAP) {
                    let e = &mm.entry[mi];
                    let klen = e.key.iter().position(|&b| b == 0).unwrap_or(e.key.len());
                    let eb = slice::from_raw_parts(e.key.as_ptr(), klen);
                    if eb == ks {
                        slot = e.slot as i16;
                        break;
                    }
                }
                dm.key_to_slot.push(slot);
            }
        }
        Ok(Some(dm))
    }
}
#[derive(Copy, Clone)]
pub(super) struct PreaggRecSpan {
    rec: CDerivedRecord,
    phys_g0: u32,
    ngrans: u32,
}
pub(super) unsafe fn collect_part_records(
    stored: &mut CPreaggStored,
    desc: &CSiftPartDesc,
    phys_lo: u32,
    phys_hi: u32,
    whole_part: bool,
    recs: &mut Vec<PreaggRecSpan>,
    preagg_bytes_out: &mut u64,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        recs.clear();
        if stored.has_lookup || (!whole_part && stored.granularity != SIFT_PREAGG_GRANULE as u8) {
            return Ok(false);
        }
        if stored.ledger_link_mode != SIFT_DERIVED_GRANULE_LINKS {
            if !whole_part {
                return Ok(false);
            }
            let mut rec_p: *const CDerivedRecord = ptr::null();
            crate::check_status(crate::status_of(
                err,
                sift_pg_w4_preagg_stored_part(stored, desc, &mut rec_p),
            ))?;
            if rec_p.is_null() {
                return Ok(false);
            }
            let rec = *rec_p;
            if rec.link.src_dv_gen != 0
                || rec.link.src_ndead != 0
                || (rec.link.link_flags & (SIFT_DERIVED_BATCH_CD | SIFT_DERIVED_SRC_PATCHED)) != 0
            {
                return Ok(false);
            }
            recs.push(PreaggRecSpan {
                rec,
                phys_g0: 0,
                ngrans: desc.ngranules,
            });
            *preagg_bytes_out = rec.part.nbytes;
            return Ok(true);
        }
        let (mut g, mut bytes) = (phys_lo, 0u64);
        while g < phys_hi {
            let mut rec_p: *const CDerivedRecord = ptr::null();
            crate::check_status(crate::status_of(
                err,
                sift_pg_w4_preagg_gran_rec(stored, desc.part_gen, g, &mut rec_p),
            ))?;
            if rec_p.is_null() {
                return Ok(false);
            }
            let rec = *rec_p;
            let (mut take, mut step_bytes) = (0u32, 0u64);
            let ok = rec.link.derived_gen != 0
                && sift_pg_w4_preagg_dv_current(rec_p, desc)
                && rec.link.src_dv_gen == 0
                && rec.link.src_ndead == 0
                && (rec.link.link_flags & (SIFT_DERIVED_BATCH_CD | SIFT_DERIVED_SRC_PATCHED)) == 0
                && recs.len() < SIFT_SCOPE_L1_CAP
                && sift_rs_f2b_preagg_step_gran(
                    g,
                    phys_hi,
                    desc.ngranules,
                    rec.granule,
                    sift_pg_w4_derived_granule_span(rec_p),
                    rec.part.nbytes,
                    rec.part.ngranules,
                    &mut take,
                    &mut step_bytes,
                );
            if !ok {
                return Ok(false);
            }
            recs.push(PreaggRecSpan {
                rec,
                phys_g0: g,
                ngrans: take,
            });
            bytes += step_bytes;
            g += take;
        }
        *preagg_bytes_out = bytes;
        Ok(!recs.is_empty())
    }
}
pub(crate) unsafe extern "C" fn sift_f2s_part_preagg(
    arg: *mut c_void,
    base_gidx: u32,
    ngranules: u32,
    emit: unsafe extern "C" fn(*mut c_void, *const SiftScopePreaggCellC),
    ctx: *mut c_void,
) -> bool {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let p = &*p_ptr;
        if p.sibling_preagg.is_null()
            || p.view != SIFT_F2S_VIEW_NEW
            || p.excl_leaf >= 0
            || ngranules == 0
        {
            return false;
        }
        let sp = &*p.sibling_preagg.cast::<CSiblingPreagg>();
        if sp.ncands == 0 {
            return false;
        }
        let mut handled = false;
        pg_rs_call(p.rel, |eb| {
            let (mut s_raw, mut g0) = (ptr::null_mut(), 0u32);
            let rs = crate::status_of(
                eb,
                sift_pg_over_slot_of(p_ptr, base_gidx, &mut s_raw, &mut g0),
            );
            if rs != SiftStatus::Ok || s_raw.is_null() {
                return rs;
            }
            let s_ptr = s_raw.cast::<CScopeSlot>();
            let s = &*s_ptr;
            if g0 + ngranules > s.ng {
                return SiftStatus::Ok;
            }
            let phys_lo = s.phys_first + g0;
            let phys_hi = phys_lo + ngranules;
            if phys_hi > s.d.ngranules
                || s.d.level == 0
                || s.d.ndead != 0
                || s.d.dv_blk != INVALID_BLOCK_NUMBER
                || s.d.col_delta_blk != INVALID_BLOCK_NUMBER
                || sift_pg_w4_view_counts_cells(p_ptr, s_ptr)
            {
                return SiftStatus::Ok;
            }
            match slot_leaves_direct_exact(p_ptr, s_ptr, sp, eb) {
                Ok(true) => {}
                Ok(false) => return SiftStatus::Ok,
                Err(st) => return st,
            }
            let whole_part = phys_lo == 0 && phys_hi == s.d.ngranules;
            let base_bytes = if whole_part {
                s.d.nbytes
            } else {
                (s.d.nbytes * u64::from(ngranules)) / u64::from(s.d.ngranules.max(1))
            };
            let sub_nrows = if whole_part {
                s.d.nrows
            } else {
                (s.d.nrows * u64::from(ngranules)) / u64::from(s.d.ngranules.max(1))
            };
            let sc = &*p.sc.cast::<CScopeCfgFull>();
            let mut recs = Vec::with_capacity(SIFT_SCOPE_L1_CAP);
            for i in 0..sp.ncands as usize {
                let cand = &mut *sp.cands.add(i);
                let mut preagg_bytes = 0u64;
                let got = match collect_part_records(
                    &mut cand.stored,
                    &s.d,
                    phys_lo,
                    phys_hi,
                    whole_part,
                    &mut recs,
                    &mut preagg_bytes,
                    eb,
                ) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                if !got || (base_bytes > 0 && preagg_bytes >= base_bytes) {
                    continue;
                }
                crate::try_status!(sift_host_pg_mcxt_reset(sp.read_cx, eb));
                let old = sift_pg_mcxt_switch(sp.read_cx);
                let mut all_grans: Vec<(*mut SiftScopePreaggCellC, u32)> = Vec::new();
                let (mut total_cells, mut ok) = (0u64, true);
                let mut err_st = SiftStatus::Ok;
                for rs_rec in &recs {
                    let sliced = sift_pg_w4_derived_is_slice(&rs_rec.rec);
                    let use_rollup = (!whole_part || sliced)
                        && (rs_rec.rec.link.link_flags & SIFT_DERIVED_PART_PARTIALS) != 0;
                    let (mut ppart, mut pp_ptr) = (ptr::null_mut(), ptr::null_mut::<CPreaggPart>());
                    let rs = crate::status_of(
                        eb,
                        sift_pg_w4_preagg_open_part_sec(
                            cand.stored.index,
                            (&raw const rs_rec.rec.part).cast(),
                            if use_rollup {
                                SEC_PREAGG_ROLLUP
                            } else {
                                SEC_PREAGG
                            },
                            &mut ppart,
                            &mut pp_ptr,
                        ),
                    );
                    if rs != SiftStatus::Ok {
                        err_st = rs;
                        break;
                    }
                    if pp_ptr.is_null() {
                        ok = false;
                        break;
                    }
                    let pp = &*pp_ptr;
                    let per_gran = cand.stored.granularity == SIFT_PREAGG_GRANULE as u8
                        || sliced
                        || use_rollup;
                    let rg0 = if per_gran {
                        sift_pg_w4_derived_payload_slot(&rs_rec.rec, rs_rec.phys_g0)
                    } else {
                        0
                    };
                    let rg1 = if per_gran {
                        rg0 + rs_rec.ngrans
                    } else {
                        pp.hdr.ngranules
                    };
                    let ci = cand.cube as usize;
                    if rg1 > pp.hdr.ngranules
                        || ci >= usize::from(pp.hdr.ncubes)
                        || !sift_pg_w4_preagg_same_cube(&cand.stored.plan_cubes[ci], &pp.cube[ci])
                    {
                        ok = false;
                        break;
                    }
                    let dmaps = match load_dim_maps(
                        p_ptr,
                        s_ptr,
                        sp,
                        cand.stored.index,
                        ppart,
                        &pp.cube[ci],
                        cand,
                        eb,
                    ) {
                        Ok(Some(dm)) => dm,
                        Ok(None) => {
                            ok = false;
                            break;
                        }
                        Err(st) => {
                            err_st = st;
                            break;
                        }
                    };
                    let dc_ptrs: [*const i64; SIFT_SCOPE_DIMS_CAP] = core::array::from_fn(|d| {
                        if dmaps.code[d].is_empty() {
                            ptr::null()
                        } else {
                            dmaps.code[d].as_ptr()
                        }
                    });
                    let dc_lens: [u32; SIFT_SCOPE_DIMS_CAP] =
                        core::array::from_fn(|d| dmaps.code[d].len() as u32);
                    let cd = &pp.cube[ci];
                    let mut wire = PreaggGranWireFfi {
                        cell_size: sift_pg_w4_pag_cell_size(cd),
                        cd_ndims: u32::from(cd.ndims),
                        cd_nmeasures: u32::from(cd.nmeasures),
                        member_dim: cand.member_dim as u32,
                        time_dim: cand.time_dim.max(0) as u32,
                        key_dim: cand.key_dim.max(0) as u32,
                        map_meas_idx: cand.map_meas_idx,
                        scope_ndims: u32::from(sc.shape.ndims),
                        scope_nmeas: u32::from(sc.shape.nmeas),
                        has_maps: sp.has_maps,
                        has_time: sc.time_leaf >= 0,
                        pad0: [0; 2],
                        time_unit: sc.time_unit,
                        float_meas: sc.shape.float_meas,
                        bin_meas: sc.shape.bin_meas,
                        map_slot_mask: SiftMeasMaskC {
                            w: sp.map_slot_mask.w,
                        },
                        dim_map: cand.dim_map,
                        dim_kinds: core::array::from_fn(|d| sc.dim_desc[d].kind),
                        meas_map: cand.meas_map,
                        meas_from_dim: cand.meas_from_dim,
                    };
                    for g in rg0..rg1 {
                        let mut gran = CPreaggGran::default();
                        let rs = crate::status_of(
                            eb,
                            sift_pg_w4_preagg_gran_read(
                                cand.stored.index,
                                pp_ptr,
                                cand.cube,
                                g,
                                &mut gran,
                            ),
                        );
                        if rs != SiftStatus::Ok {
                            err_st = rs;
                            break;
                        }
                        total_cells += u64::from(gran.ncells);
                        let (mut dec_ok, mut cells_p, mut ncells) = (false, ptr::null_mut(), 0u32);
                        if total_cells * 4 > sub_nrows {
                            ok = false;
                            break;
                        }
                        let rs = crate::guard::run_ffi(eb, || {
                            sift_rs_f2b_preagg_decode_gran(
                                gran.cells.cast(),
                                gran.ncells,
                                &mut wire,
                                dc_ptrs.as_ptr(),
                                dc_lens.as_ptr(),
                                if dmaps.key_to_slot.is_empty() {
                                    ptr::null()
                                } else {
                                    dmaps.key_to_slot.as_ptr()
                                },
                                dmaps.key_to_slot.len() as u32,
                                &mut dec_ok,
                                &mut cells_p,
                                &mut ncells,
                            )
                        });
                        if rs != SiftStatus::Ok {
                            err_st = rs;
                            break;
                        }
                        if !dec_ok {
                            ok = false;
                            break;
                        }
                        all_grans.push((cells_p, ncells));
                    }
                    if err_st != SiftStatus::Ok || !ok {
                        break;
                    }
                }
                let _ = sift_pg_mcxt_switch(old);
                sift_pg_base::try_status!(err_st);
                if !ok {
                    continue;
                }
                for (cells_p, ncells) in all_grans {
                    for c in 0..ncells as usize {
                        emit(ctx, cells_p.add(c));
                    }
                }
                let _ = sift_host_pg_mcxt_reset(sp.read_cx, eb);
                handled = true;
                return SiftStatus::Ok;
            }
            SiftStatus::Ok
        });
        handled
    }
}

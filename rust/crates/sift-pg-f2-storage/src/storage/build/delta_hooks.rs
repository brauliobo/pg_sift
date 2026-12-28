use crate::f2::consts::SIFT_MAX_PART_LEVEL;
use crate::f2::storage::abi::base::{
    CExtent, SEC_PREAGG, SEC_ZONES, pg_alloc, pg_free, sift_f2d_fsm_release_try,
    sift_f2d_part_granule_dir_try, sift_f2d_part_read_sec_try, sift_f2d_part_section,
    sift_f2d_xid_horizon_status,
};
use crate::f2::storage::abi::consts::{
    SEC_KLL, SIFT_F24_LOGICAL_LINEAGE, SIFT_H_COMMITTED_OLD, SIFT_PARTENTRY_HAS_COL_DELTA,
    SIFT_PARTENTRY_TAIL_BACKED,
};
use crate::f2::storage::abi::granule::CZone;
use crate::f2::storage::abi::structs::{
    CSiftCompactCut, CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry, CSiftRowBuf,
};
use crate::f2::storage::build::compact_hooks::{ScratchCx, open_maint_part};
use crate::f2::storage::build::hooks::sift_f2d_dv_read_try;
use crate::f2::storage::build::pruning_hooks::{
    read_col_meta_page, sift_f2d_compact_release_part_try,
};
use crate::f2::storage::l0::delvec::sift_r3_dv_write;
use crate::f2::storage::root::entry::{
    CDvJoinIn, sift_dv_concat_shifted, sift_dv_join_keeps_sketch, sift_dv_join_sparse,
    sift_f2_spec_key_sig, sift_rs_f2_part_key_sig,
};
use crate::host::sift_maint_objects;
use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use sift_abi::format::{
    SIFT_F2_FMT_2_4, SIFT_PART_FLAG_TIME_COLD, SIFT_PART_FLAG_TIME_HOT, SIFT_PART_FLAG_UNFROZEN,
};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
const SIFT_F24_COMPAT_LATEST: c_int = 1;
#[repr(C)]
struct CCompactResult {
    new_gen: u64,
    rows_in: u64,
    rows_out: u64,
    dead_dropped: u64,
    aborted_dropped: u64,
    frozen: u64,
    stripped: u64,
    granules_copied: u64,
    granules_written: u64,
    bytes_out: u64,
    writer_bytes: u64,
    dict_cols_remapped: u64,
    dict_codes_remapped: u64,
    nparts_in: c_int,
    nparts_out: c_int,
    promoted: bool,
}
use sift_pg_base::pg::externs::{sift_dead_rewrite_pct, sift_format_write_ceiling};
unsafe extern "C" {
    static sift_format_24_compat: c_int;
}
use crate::f2::storage::compact::runner::f2cv_op::sift_transform_has_preagg;
#[derive(Debug)]
pub struct SiftF2dCompactJoinOutputsTryArgs {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub out: *mut u8,
    pub slots: *const c_int,
    pub n: c_int,
    pub spec: *const sift_pg_base::abi::CSiftPartSpec,
    pub cut: *const c_void,
    pub bounds_hold: bool,
    pub horizon: u64,
    pub res: *mut u8,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_f2d_compact_join_outputs_try(
    SiftF2dCompactJoinOutputsTryArgs {
        rel,
        part_id,
        out,
        slots,
        mut n,
        spec,
        cut,
        bounds_hold,
        horizon,
        res,
        err,
    }: SiftF2dCompactJoinOutputsTryArgs,
) -> SiftStatus {
    unsafe {
        let mut joined: CSiftPartDesc = zeroed();
        let mut result: CCompactResult = zeroed();
        let mut done = false;
        {
            let _sc = match ScratchCx::enter(c"sift compact output join".as_ptr(), err) {
                Ok(s) => s,
                Err(st) => return st,
            };
            let out_p = out.cast::<CSiftPartDesc>();
            let at: Vec<*const c_void> = (0..n.max(0) as usize)
                .map(|i| out_p.add(*slots.add(i) as usize).cast_const().cast())
                .collect();
            let mut given =
                pg_alloc(ptr::null_mut(), core::mem::size_of::<CExtent>(), false).cast::<CExtent>();
            let mut ngiven = 0;
            let allow_micro = n > 0
                && u32::from((*at[0].cast::<CSiftPartDesc>()).flags)
                    & sift_abi::format::SIFT_PART_FLAG_UNKEYED
                    != 0;
            let try_join = |cnt: c_int,
                            given_p: &mut *mut CExtent,
                            ngiven_p: &mut c_int,
                            res_cur: &mut CCompactResult,
                            joined_cur: &mut CSiftPartDesc,
                            done_cur: &mut bool|
             -> SiftStatus {
                crate::f2::storage::compact::runner::sift_rs_compact_join_parts(
                    crate::f2::storage::compact::runner::SiftRsCompactJoinPartsArgs {
                        rel,
                        part_id,
                        at: at.as_ptr(),
                        n: cnt,
                        spec,
                        cut,
                        bounds_hold,
                        horizon,
                        keep_level: false,
                        allow_micro,
                        rel_ext: given_p,
                        nrel: ngiven_p,
                        res: core::ptr::from_mut(res_cur).cast(),
                        out: core::ptr::from_mut(joined_cur).cast(),
                        joined_out: done_cur,
                        err: &mut *err,
                    },
                )
            };
            sift_pg_base::try_status!(try_join(
                n,
                &mut given,
                &mut ngiven,
                &mut result,
                &mut joined,
                &mut done,
            ));
            if !done && n > 2 {
                ngiven = 0;
                result = zeroed();
                sift_pg_base::try_status!(try_join(
                    n - 1,
                    &mut given,
                    &mut ngiven,
                    &mut result,
                    &mut joined,
                    &mut done,
                ));
                if done {
                    n -= 1;
                }
            }
            if done {
                sift_pg_base::try_status!(sift_f2d_fsm_release_try(
                    rel,
                    opt_slice(given, ngiven as usize),
                    ngiven,
                    &mut *err
                ));
            }
        }
        if done {
            let rr = &mut *res.cast::<CCompactResult>();
            rr.bytes_out += joined.nbytes;
            rr.granules_written += result.granules_written;
            let out_p = out.cast::<CSiftPartDesc>();
            *out_p.add(*slots as usize) = joined;
            for i in 1..n as usize {
                let s = &mut *out_p.add(*slots.add(i) as usize);
                s.nrows = 0;
                s.header_blk = INVALID_BLOCK_NUMBER;
            }
        }
        SiftStatus::Ok
    }
}
#[inline]
pub unsafe fn sift_f2d_partentry_idle(e: *const CSiftPartitionEntry) -> bool {
    let er = unsafe { &*e.cast::<CSiftPartitionEntry>() };
    if (er.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
        return er.pend_del_blk == INVALID_BLOCK_NUMBER;
    }
    er.l0_slab_blk == INVALID_BLOCK_NUMBER
        && er.pend_del_blk == INVALID_BLOCK_NUMBER
        && (er.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0
}
pub(crate) use crate::f2::storage::granule::part::join::sift_r3_parts_joinable as sift_f2d_parts_joinable_try;
fn w4b_can_freeze(part: &CSiftPartDesc, horizon: u64) -> bool {
    unsafe {
        if (part.flags & (SIFT_PART_FLAG_UNFROZEN as u16)) == 0
            || part.dv_blk != INVALID_BLOCK_NUMBER
            || part.min_xid != part.max_xid
            || part.max_xid >= horizon
        {
            return false;
        }
        let mut hc = [0u64; 70];
        crate::host::sift_xid_horizon_init(
            hc.as_mut_ptr().cast(),
            sift_pg_core::sys::common::CFullTransactionId { value: horizon },
        );
        let hs = sift_f2d_xid_horizon_status(hc.as_mut_ptr().cast(), part.max_xid as u32);
        hs == SIFT_H_COMMITTED_OLD
    }
}
unsafe fn w4b_mixed_time_nulls(
    rel: *mut HostRel,
    d: &CSiftPartDesc,
    part: *const CSiftPart,
    spec: &CSiftPartSpec,
    cut: &CSiftCompactCut,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let slot = cut.slot as usize;
        let tc = c_int::from(spec.time_cols[slot]) - 1;
        if tc < 0 || d.time_min[slot] > d.time_max[slot] {
            return Ok(false);
        }
        let (mut zlen, mut zptr) = (0u64, ptr::null_mut());
        let st = sift_f2d_part_read_sec_try(rel, part, SEC_ZONES, &mut zlen, &mut zptr, err);
        st.into_result()?;
        if zptr.is_null() {
            return Ok(true);
        }
        let zones = zptr.cast::<CZone>();
        let ng = ((*part).hdr.ngranules) as usize;
        let mut mixed = false;
        for g in 0..ng {
            if (*zones.add((tc as usize) * ng + g)).nnull > 0 {
                mixed = true;
                break;
            }
        }
        pg_free(zptr);
        Ok(mixed)
    }
}
#[derive(Debug)]
pub struct SiftF2dCompactJoinScratchTryArgs<'a0> {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub at_in: *const *const c_void,
    pub n: c_int,
    pub spec_p: *const sift_pg_base::abi::CSiftPartSpec,
    pub cut_p: *const CSiftCompactCut,
    pub bounds_hold: bool,
    pub horizon: u64,
    pub keep_level: bool,
    pub allow_micro: bool,
    pub rel_ext: *mut *mut CExtent,
    pub nrel: *mut c_int,
    pub res_p: *mut u8,
    pub out_p: *mut u8,
    pub joined_out: *mut bool,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_f2d_compact_join_scratch_try(
    SiftF2dCompactJoinScratchTryArgs {
        rel,
        part_id,
        at_in,
        n,
        spec_p,
        cut_p,
        bounds_hold,
        horizon,
        keep_level,
        allow_micro,
        rel_ext,
        nrel,
        res_p,
        out_p,
        joined_out,
        err,
    }: SiftF2dCompactJoinScratchTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        *joined_out = false;
        let _sc = match ScratchCx::enter(c"sift compact join inputs".as_ptr(), err) {
            Ok(s) => s,
            Err(st) => return st,
        };
        let n_us = n.max(0) as usize;
        if n_us == 0 {
            return SiftStatus::Ok;
        }
        let mut at: Vec<*const CSiftPartDesc> = (0..n_us)
            .map(|i| (*at_in.add(i)).cast::<CSiftPartDesc>())
            .collect();
        let spec = &*spec_p;
        let cut = &*cut_p.cast::<CSiftCompactCut>();
        let split =
            crate::f2::storage::compact::epoch::sift_epoch_cut_splits(cut_p.cast(), spec_p.cast());
        let mut ep0 = 0i64;
        if split
            && !crate::f2::storage::compact::epoch::sift_epoch_of_part(
                at[0].cast(),
                cut_p.cast(),
                bounds_hold,
                &mut ep0,
            )
        {
            return SiftStatus::Ok;
        }
        let tier_mask = (SIFT_PART_FLAG_TIME_HOT | SIFT_PART_FLAG_TIME_COLD) as u16;
        let tier0 = (*at[0]).flags & tier_mask;
        let freeze = n == 1 && w4b_can_freeze(&*at[0], horizon);
        let side = if split {
            (crate::f2::storage::compact::epoch::sift_epoch_part_flag(cut_p.cast(), ep0)) as u16
        } else {
            0
        };
        sift_host::sort::sort_by(&mut at[..], &mut |&a, &b| (*a).key_lo.cmp(&(*b).key_lo));
        let mut src: Vec<*mut c_void> = Vec::with_capacity(n_us);
        let mut sorted: Vec<CSiftPartDesc> = Vec::with_capacity(n_us);
        let mut nrows: Vec<u64> = Vec::with_capacity(n_us);
        let mut ndead: Vec<u64> = Vec::with_capacity(n_us);
        let mut level = 0u16;
        for i in 0..n_us {
            let d = &*at[i];
            let tier = d.flags & tier_mask;
            let mut ep = 0i64;
            if (i > 0
                && !crate::f2::storage::compact::runner::sift_compact_part_follows(
                    at[i - 1].cast(),
                    at[i].cast(),
                ))
                || (split
                    && (!crate::f2::storage::compact::epoch::sift_epoch_of_part(
                        at[i].cast(),
                        cut_p.cast(),
                        bounds_hold,
                        &mut ep,
                    ) || ep != ep0))
                || (if split && cut.tier && cut.at != i64::MIN {
                    tier != 0 && tier != side
                } else {
                    tier != tier0
                })
            {
                return SiftStatus::Ok;
            }
            let mut sd = *d;
            sd.flags = (sd.flags & !tier_mask) | side;
            sd.dv_blk = INVALID_BLOCK_NUMBER;
            let mut part = ptr::null_mut();
            let st = open_maint_part(rel, d, part_id as u32, &mut part, err);
            sift_pg_base::try_status!(st);
            if split && cut.epoch_kind != 0 {
                match w4b_mixed_time_nulls(rel, d, part, spec, cut, err) {
                    Ok(true) => return SiftStatus::Ok,
                    Ok(false) => {}
                    Err(st) => return st,
                }
            }
            level = level.max(u16::from(d.level));
            nrows.push(d.nrows);
            ndead.push(d.ndead);
            sorted.push(sd);
            src.push(part.cast());
        }
        let at_void: Vec<*const c_void> = at.iter().map(|p| p.cast()).collect();
        let mut joinable = false;
        let st = crate::guard::run_ffi(err, || {
            crate::f2::storage::compact::runner::sift_rs_compact_parts_joinable(
                rel,
                src.as_ptr().cast(),
                at_void.as_ptr(),
                n,
                freeze,
                allow_micro,
                &mut joinable,
            )
        });
        if st != SiftStatus::Ok || !joinable {
            return st;
        }
        let mut p0_sig = 0u32;
        let st = sift_rs_f2_part_key_sig(rel, src[0].cast(), &mut p0_sig, err);
        sift_pg_base::try_status!(st);
        if p0_sig != sift_f2_spec_key_sig(spec_p)
            || (spec.preagg && sift_f2d_part_section(src[0].cast(), SEC_PREAGG).is_null())
            || !sift_dv_join_sparse(
                opt_slice(nrows.as_ptr(), n.max(0) as usize),
                ndead.as_ptr(),
                sift_dead_rewrite_pct,
            )
        {
            return SiftStatus::Ok;
        }
        let res = &mut *res_p.cast::<CCompactResult>();
        let st = crate::f2::storage::build::core::build::sift_r3_bld_manifest_new_gen_try(
            rel,
            1,
            &mut res.new_gen,
            err,
        );
        sift_pg_base::try_status!(st);
        let mut kll = ptr::null_mut();
        if !spec.kll.is_null()
            && !sift_f2d_part_section(src[0].cast(), SEC_KLL).is_null()
            && sift_dv_join_keeps_sketch(nrows.as_ptr(), ndead.as_ptr(), n)
        {
            let cur_cx = crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current();
            let st = crate::guard::run_ffi(err, || {
                crate::host::sift_rs_f2_kll_begin(cur_cx, spec.kll.cast(), res.new_gen, &mut kll)
            });
            sift_pg_base::try_status!(st);
            for i in 0..n_us {
                let mut ok = false;
                let st = crate::guard::run_ffi(err, || {
                    crate::host::sift_rs_f2_kll_merge_part(
                        kll,
                        rel,
                        src[i].cast(),
                        at[i].cast(),
                        &mut ok,
                    )
                });
                if st != SiftStatus::Ok || !ok {
                    crate::host::sift_f2_kll_free(kll);
                    return st;
                }
            }
        }
        let mut ngranules = 0u64;
        let mut writer_bytes = 0u64;
        let out_level = if keep_level {
            level
        } else {
            (level + 1).min(SIFT_MAX_PART_LEVEL)
        };
        let st = crate::guard::run_ffi(err, || {
            crate::f2::storage::granule::part::sift_r3_part_write_joined(
                crate::f2::storage::granule::part::SiftR3PartWriteJoinedArgs {
                    rel,
                    part_id: part_id as u32,
                    part_gen: res.new_gen,
                    level: out_level,
                    src: src.as_ptr().cast(),
                    sdesc: sorted.as_ptr().cast(),
                    n,
                    freeze,
                    preagg_decl: spec.preagg_decl,
                    kll: kll.cast(),
                    granules_out: &mut ngranules,
                    writer_bytes_out: &mut writer_bytes,
                    out: out_p.cast(),
                },
            )
        });
        sift_pg_base::try_status!(st);
        let out_desc = &mut *out_p.cast::<CSiftPartDesc>();
        let mut dvin: Vec<CDvJoinIn> = Vec::with_capacity(n_us);
        for i in 0..n_us {
            let d = &*at[i];
            res.rows_in += d.nrows;
            let st = sift_f2d_compact_release_part_try(src[i].cast(), rel_ext, nrel, err);
            sift_pg_base::try_status!(st);
            let mut dir = ptr::null_mut();
            let st = sift_f2d_part_granule_dir_try(rel, src[i].cast(), &mut dir, err);
            sift_pg_base::try_status!(st);
            let ng = (*src[i].cast::<CSiftPart>()).hdr.ngranules;
            let grows: Vec<u16> = (0..ng as usize).map(|g| (*dir.add(g)).nrows).collect();
            let mut dv = ptr::null_mut();
            if d.dv_blk != INVALID_BLOCK_NUMBER {
                let st = sift_f2d_dv_read_try(
                    rel,
                    at[i].cast(),
                    part_id as u32,
                    grows.as_ptr(),
                    &mut dv,
                    err,
                );
                sift_pg_base::try_status!(st);
            }
            dvin.push(CDvJoinIn {
                dv: dv,
                ngranules: ng,
                _pad: 0,
            });
        }
        let mut dv_gen = 0u64;
        let st = crate::f2::storage::build::core::build::sift_r3_bld_manifest_new_gen_try(
            rel,
            1,
            &mut dv_gen,
            err,
        );
        sift_pg_base::try_status!(st);
        let mut stripped = 0u64;
        let dv = sift_dv_concat_shifted(
            opt_slice(dvin.as_ptr(), n as usize),
            n,
            out_desc.part_gen,
            dv_gen,
            horizon,
            &mut stripped,
        );
        if !dv.is_null() {
            let mut ext_ign = CExtent::default();
            let st = crate::guard::run_ffi(err, || {
                sift_r3_dv_write(rel, dv, part_id as u32, out_p.cast(), &mut ext_ign)
            });
            if st != SiftStatus::Ok {
                return st;
            }
        }
        if stripped > res.stripped {
            res.stripped = stripped;
        }
        if freeze {
            let mx = (*at[0]).max_xid;
            if mx > res.stripped {
                res.stripped = mx;
            }
            res.frozen = (*at[0]).nrows;
        }
        res.rows_out = res.rows_in;
        res.granules_copied = ngranules;
        res.granules_written = ngranules;
        res.writer_bytes = writer_bytes;
        res.bytes_out = out_desc.nbytes;
        sift_maint_objects(out_desc.nbytes);
        *joined_out = true;
        SiftStatus::Ok
    }
}
/* ---- Dict / Digest / CorrRow tiny hooks ---- */
#[inline]
pub unsafe fn sift_f2d_part_dict_load_str_try(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    phys_col: c_int,
    out_dict: &mut *const crate::f2::storage::compact::dict::CPartDict,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::granule::part::read_exports::sift_r3_part_dict_load(
            rel, part, phys_col, 0, out_dict, err,
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_rowbuf_values(rb: *const CSiftRowBuf, c: c_int) -> u32 {
    let r = unsafe { &*rb.cast::<CSiftRowBuf>() };
    if !r.parent.is_null() {
        let p = unsafe { *r.parent.add(c as usize) };
        if p >= 0 {
            return unsafe { *r.nelem.add(p as usize) };
        }
    }
    r.n as u32
}
#[inline]
pub unsafe fn sift_f2d_f24_ext_write_allowed() -> bool {
    unsafe {
        sift_format_write_ceiling >= c_int::from(SIFT_F2_FMT_2_4)
            && sift_format_24_compat >= SIFT_F24_COMPAT_LATEST
    }
}
#[inline]
pub fn sift_f2d_cd_att_bit(attnum: i16) -> u64 {
    1u64 << ((attnum as u32) & 63)
}
pub unsafe fn sift_f2d_corr_row_enabled_try(
    rel: *mut HostRel,
    enabled_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *enabled_out = false;
        if rel.is_null() {
            return SiftStatus::Ok;
        }
        let mut meta = sift_f2_manifest::wire::SiftColMetaPageData::default();
        let st = read_col_meta_page(rel, &mut meta, err);
        sift_pg_base::try_status!(st);
        *enabled_out = (meta.common.compat_flags & SIFT_F24_LOGICAL_LINEAGE) != 0
            && sift_transform_has_preagg(rel);
        SiftStatus::Ok
    }
}

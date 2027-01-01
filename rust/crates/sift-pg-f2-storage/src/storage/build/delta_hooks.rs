use crate::f2::consts::SIFT_MAX_PART_LEVEL;
use crate::f2::storage::abi::base::{
    CExtent, SEC_PREAGG, SEC_ZONES, sift_f2d_fsm_release_try, sift_f2d_part_read_sec_try, sift_f2d_xid_horizon_status,
};
use crate::f2::storage::abi::consts::{
    SEC_KLL, SIFT_F24_LOGICAL_LINEAGE, SIFT_H_COMMITTED_OLD, SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_TAIL_BACKED,
};
use crate::f2::storage::abi::granule::CZone;
use crate::f2::storage::abi::plain::records;
use crate::f2::storage::abi::structs::{
    CSiftCompactCut, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry, CSiftRowBuf,
};
use crate::f2::storage::build::compact_hooks::{ScratchCx, open_maint_part};
use crate::f2::storage::compact::epoch;
use crate::f2::storage::l0::delvec::sift_r3_dv_write;
use crate::f2::storage::root::entry::{
    CDvJoinIn, sift_dv_concat_shifted, sift_dv_join_keeps_sketch, sift_dv_join_sparse, sift_f2_spec_key_sig,
    sift_rs_f2_part_key_sig,
};
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::{SIFT_F2_FMT_2_4, SIFT_PART_FLAG_TIME_COLD, SIFT_PART_FLAG_TIME_HOT, SIFT_PART_FLAG_UNFROZEN};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
const SIFT_F24_COMPAT_LATEST: c_int = 1;
use crate::storage::abi::PartViewRef;
use crate::storage::compact::exec::CSiftCompactResult;
use sift_pg_base::pg::externs::{sift_dead_rewrite_pct, sift_format_write_ceiling};
use sift_pg_col::host::types::{OpenPart, PartReader};
unsafe extern "C" {
    static sift_format_24_compat: c_int;
}
use crate::f2::storage::compact::runner::f2cv_op::sift_transform_has_preagg;

pub unsafe fn sift_f2d_compact_join_outputs_try(
    rel: &HostRel,
    part_id: u64,
    out: &mut [CSiftPartDesc],
    slots: &[usize],
    spec: &CSiftPartSpec,
    cut: &CSiftCompactCut,
    bounds_hold: bool,
    horizon: u64,
    res: &mut CSiftCompactResult,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _sc = ScratchCx::enter(c"sift compact output join".as_ptr())?;
        let mut at: Vec<_> = slots.iter().map(|&i| &out[i]).collect();
        let allow_micro =
            at.first().is_some_and(|d| u32::from(d.flags) & sift_abi::format::SIFT_PART_FLAG_UNKEYED != 0);
        let mut given = Vec::new();
        loop {
            let mut joined = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut result = sift_pg_base::zero::FromZeros::new_zeroed();
            if sift_f2d_compact_join_scratch_try(
                rel,
                part_id,
                &at,
                spec,
                cut,
                bounds_hold,
                horizon,
                false,
                allow_micro,
                &mut given,
                &mut result,
                &mut joined,
            )? {
                sift_f2d_fsm_release_try(rel, &given)?;
                res.bytes_out += joined.nbytes;
                res.granules_written += result.granules_written;
                let n = at.len();
                out[slots[0]] = joined;
                for &i in &slots[1..n] {
                    out[i].nrows = 0;
                    out[i].header_blk = INVALID_BLOCK_NUMBER;
                }
                return Ok(());
            }
            if at.len() <= 2 || at.len() < slots.len() {
                return Ok(());
            }
            at.pop();
        }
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
        (crate::host::bindings().crt.sift_xid_horizon_init)(
            hc.as_mut_ptr().cast(),
            sift_pg_core::sys::common::CFullTransactionId { value: horizon },
        );
        let hs = sift_f2d_xid_horizon_status(hc.as_mut_ptr().cast(), part.max_xid as u32);
        hs == SIFT_H_COMMITTED_OLD
    }
}
unsafe fn w4b_mixed_time_nulls(
    rel: &HostRel,
    d: &CSiftPartDesc,
    part: OpenPart<'_>,
    spec: &CSiftPartSpec,
    cut: &CSiftCompactCut,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let slot = cut.slot as usize;
        let tc = c_int::from(spec.time_cols[slot]) - 1;
        if tc < 0 || d.time_min[slot] > d.time_max[slot] {
            return Ok(false);
        }
        let section = sift_f2d_part_read_sec_try(PartReader { rel, part }, SEC_ZONES)?;
        let Some(section) = section else { return Ok(true) };
        let ng = PartViewRef::from(part).ngranules() as usize;
        let zones = records::<CZone>(&section)?;
        let mixed = zones[(tc as usize) * ng..][..ng].iter().any(|zone| zone.nnull > 0);
        Ok(mixed)
    }
}

pub unsafe fn sift_f2d_compact_join_scratch_try(
    rel: &HostRel,
    part_id: u64,
    at_in: &[&CSiftPartDesc],
    spec: &CSiftPartSpec,
    cut: &CSiftCompactCut,
    bounds_hold: bool,
    horizon: u64,
    keep_level: bool,
    allow_micro: bool,
    released: &mut Vec<CExtent>,
    res: &mut CSiftCompactResult,
    out_desc: &mut CSiftPartDesc,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let _sc = ScratchCx::enter(c"sift compact join inputs".as_ptr())?;
        let n_us = at_in.len();
        if n_us == 0 {
            return Ok(false);
        }
        let mut at = at_in.to_vec();
        let split = epoch::cut_splits(cut, spec);
        let epoch_of = |d: &CSiftPartDesc| epoch::epoch_of_part(d, cut, bounds_hold);
        let epoch0 = if split { epoch_of(at[0]) } else { Some(0) };
        let Some(ep0) = epoch0 else {
            return Ok(false);
        };
        let tier_mask = (SIFT_PART_FLAG_TIME_HOT | SIFT_PART_FLAG_TIME_COLD) as u16;
        let tier0 = (*at[0]).flags & tier_mask;
        let freeze = n_us == 1 && w4b_can_freeze(&*at[0], horizon);
        let side = if split { epoch::part_flag(cut, ep0) as u16 } else { 0 };
        sift_host::sort::sort_by(&mut at[..], &mut |&a, &b| (*a).key_lo.cmp(&(*b).key_lo));
        let mut src: Vec<OpenPart<'_>> = Vec::with_capacity(n_us);
        let mut sorted: Vec<CSiftPartDesc> = Vec::with_capacity(n_us);
        let mut level = 0u16;
        for i in 0..n_us {
            let d = &*at[i];
            let tier = d.flags & tier_mask;
            if (i > 0 && !crate::f2::storage::compact::runner::sift_compact_part_follows(&*at[i - 1], d))
                || (split && epoch_of(at[i]) != epoch0)
                || (if split && cut.tier && cut.at != i64::MIN { tier != 0 && tier != side } else { tier != tier0 })
            {
                return Ok(false);
            }
            let mut sd = *d;
            sd.flags = (sd.flags & !tier_mask) | side;
            sd.dv_blk = INVALID_BLOCK_NUMBER;
            let part = open_maint_part(rel, d, part_id as u32)?.open();
            if split && cut.epoch_kind != 0 && w4b_mixed_time_nulls(rel, d, part, spec, cut)? {
                return Ok(false);
            }
            level = level.max(u16::from(d.level));
            sorted.push(sd);
            src.push(part);
        }
        if !crate::storage::compact::runner::sift_compact_parts_joinable(rel, &src, &at, freeze, allow_micro)? {
            return Ok(false);
        }
        let first = PartViewRef::from(src[0]);
        if sift_rs_f2_part_key_sig(rel, first)? != sift_f2_spec_key_sig(spec)
            || (spec.preagg && !first.has(SEC_PREAGG))
            || !sift_dv_join_sparse(&sorted, sift_dead_rewrite_pct)
        {
            return Ok(false);
        }
        res.new_gen = crate::f2::storage::build::core::pg::build::sift_r3_bld_manifest_new_gen_try(rel, 1)?;
        let mut kll = None;
        if !spec.kll.is_null() && first.has(SEC_KLL) && sift_dv_join_keeps_sketch(&sorted) {
            let cur_cx = crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current();
            let mut build = crate::host::sift_rs_f2_kll_begin(&*cur_cx, &*spec.kll.cast(), res.new_gen)?;
            for i in 0..n_us {
                if !crate::host::sift_rs_f2_kll_merge_part(
                    &mut build,
                    rel,
                    &*src[i].raw().as_ptr().cast(),
                    &*ptr::from_ref(at[i]).cast(),
                )? {
                    return Ok(false);
                }
            }
            kll = Some(build);
        }
        let mut ngranules = 0u64;
        let mut writer_bytes = 0u64;
        let out_level = if keep_level { level } else { (level + 1).min(SIFT_MAX_PART_LEVEL) };
        crate::f2::storage::granule::part::sift_r3_part_write_joined(
            rel,
            part_id as u32,
            res.new_gen,
            out_level,
            &src,
            &sorted,
            freeze,
            spec.preagg_decl,
            kll.as_deref_mut().map_or(ptr::null_mut(), |b| ptr::from_mut(b).cast()),
            &mut ngranules,
            &mut writer_bytes,
            &mut *ptr::from_mut(out_desc).cast(),
        )?;
        let mut dvin: Vec<CDvJoinIn> = Vec::with_capacity(n_us);
        for i in 0..n_us {
            let d = &*at[i];
            res.rows_in += d.nrows;
            let part = PartViewRef::from(src[i]);
            released.extend(part.blocks());
            let dir = crate::storage::granule::part::read_exports::sift_r3_part_granule_dir(PartReader {
                rel,
                part: src[i],
            })?;
            let ng = part.ngranules();
            let grows: Vec<u16> = dir.iter().map(|g| g.nrows).collect();
            let mut dv = ptr::null_mut();
            if d.dv_blk != INVALID_BLOCK_NUMBER {
                let mut slen = 0u32;
                crate::f2::storage::l0::delvec::sift_r3_dv_read_stream(
                    rel,
                    ptr::from_ref(at[i]).cast(),
                    grows.as_ptr(),
                    &mut slen,
                    &mut dv,
                )?;
            }
            dvin.push(CDvJoinIn { dv, ngranules: ng, _pad: 0 });
        }
        let dv_gen = crate::f2::storage::build::core::pg::build::sift_r3_bld_manifest_new_gen_try(rel, 1)?;
        let mut stripped = 0u64;
        let dv = sift_dv_concat_shifted(&dvin, n_us as c_int, out_desc.part_gen, dv_gen, horizon, &mut stripped);
        if let Some(dv) = dv {
            let mut ext_ign = CExtent::default();
            sift_r3_dv_write(rel, dv, part_id as u32, ptr::from_mut(out_desc).cast(), &mut ext_ign)?;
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
        (crate::host::bindings().maint.sift_maint_objects)(out_desc.nbytes);
        Ok(true)
    }
}
/* ---- Dict / Digest / CorrRow tiny hooks ---- */
#[inline]
pub unsafe fn sift_f2d_rowbuf_values(rb: *const CSiftRowBuf, c: c_int) -> u32 {
    unsafe {
        let r = &*rb.cast::<CSiftRowBuf>();
        if !r.parent.is_null() {
            let p = *r.parent.add(c as usize);
            if p >= 0 {
                return *r.nelem.add(p as usize);
            }
        }
        r.n as u32
    }
}
#[inline]
pub unsafe fn sift_f2d_f24_ext_write_allowed() -> bool {
    unsafe {
        sift_format_write_ceiling >= c_int::from(SIFT_F2_FMT_2_4) && sift_format_24_compat >= SIFT_F24_COMPAT_LATEST
    }
}
#[inline]
pub fn sift_f2d_cd_att_bit(attnum: i16) -> u64 {
    1u64 << ((attnum as u32) & 63)
}
pub unsafe fn sift_f2d_corr_row_enabled_try(rel: &HostRel) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let meta = crate::f2::storage::build::pruning_hooks::read_col_meta_page_res(rel)?;
        Ok((meta.common.compat_flags & SIFT_F24_LOGICAL_LINEAGE) != 0 && sift_transform_has_preagg(rel))
    }
}

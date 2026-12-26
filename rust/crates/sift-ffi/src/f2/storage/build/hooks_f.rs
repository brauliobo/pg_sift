//! Direct Rust replacements for compact join/dict/digest/corr_row hooks formerly in
//! `f2_storage_pg_compact.c`.

use crate::maint_pg_ffi::runtime::sift_maint_objects;
use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::format::{
    SIFT_F2_FMT_2_4, SIFT_PART_FLAG_TIME_COLD, SIFT_PART_FLAG_TIME_HOT, SIFT_PART_FLAG_UNFROZEN,
};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{
    CExtent, CGranuleDesc, SEC_PREAGG, SEC_ZONES, pg_alloc, pg_free, sift_f2d_fsm_release_try,
    sift_f2d_part_granule_dir_try, sift_f2d_part_read_sec_try, sift_f2d_part_section,
    sift_f2d_xid_horizon_status,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftCompactCut, CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry, CSiftRowBuf,
};
use crate::f2d_storage_ffi::f2_root_ffi::{
    CDvJoinIn, sift_dv_concat_shifted, sift_dv_join_keeps_sketch, sift_dv_join_sparse,
    sift_f2_spec_key_sig, sift_rs_f2_part_key_sig,
};
use crate::f2d_storage_ffi::granule_abi::CZone;
use crate::r3_f2_gp_ffi::delvec_ffi::sift_r3_dv_write;
use crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_dv_read_try;
use crate::r3_f2_gp_ffi::f2d_rust_hooks_b::{
    read_col_meta_page, sift_f2d_compact_release_part_try,
};
use crate::r3_f2_gp_ffi::f2d_rust_hooks_e::{ScratchCx, open_maint_part};

const SEC_KLL: u16 = 0x020B;
const SIFT_MAX_PART_LEVEL: u16 = 2;
use crate::f2::storage::abi::consts::SIFT_F24_LOGICAL_LINEAGE;
use crate::f2::storage::abi::consts::SIFT_H_COMMITTED_OLD;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_TAIL_BACKED;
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

unsafe extern "C" {
    static sift_dead_rewrite_pct: c_int;
    static sift_format_write_ceiling: c_int;
    static sift_format_24_compat: c_int;
}
use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::sift_transform_has_preagg;

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2d_compact_join_outputs_try(
    rel: *mut c_void,
    part_id: u64,
    out: *mut u8,
    slots: *const c_int,
    mut n: c_int,
    spec: *const c_void,
    cut: *const c_void,
    bounds_hold: bool,
    horizon: u64,
    res: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut joined: CSiftPartDesc = unsafe { zeroed() };
    let mut result: CCompactResult = unsafe { zeroed() };
    let mut done = false;
    {
        let _sc = match unsafe { ScratchCx::enter(c"sift compact output join".as_ptr(), err) } {
            Ok(s) => s,
            Err(st) => return st,
        };
        let out_p = out.cast::<CSiftPartDesc>();
        let at: Vec<*const c_void> = (0..n.max(0) as usize)
            .map(|i| {
                unsafe { out_p.add(*slots.add(i) as usize) }
                    .cast_const()
                    .cast()
            })
            .collect();
        let mut given =
            unsafe { pg_alloc(ptr::null_mut(), core::mem::size_of::<CExtent>(), false) }
                .cast::<CExtent>();
        let mut ngiven = 0;
        let am = n > 0 && unsafe { ((*at[0].cast::<CSiftPartDesc>()).flags & (1u16 << 9)) != 0 };
        let try_join = |cnt: c_int,
                        given_p: &mut *mut CExtent,
                        ngiven_p: &mut c_int,
                        res_cur: &mut CCompactResult,
                        joined_cur: &mut CSiftPartDesc,
                        done_cur: &mut bool|
         -> SiftStatus {
            unsafe {
                crate::f2d_storage_ffi::compact_core_ffi::sift_rs_compact_join_parts(
                    rel,
                    part_id,
                    at.as_ptr(),
                    cnt,
                    spec,
                    cut,
                    bounds_hold,
                    horizon,
                    false,
                    am,
                    given_p,
                    ngiven_p,
                    (res_cur as *mut CCompactResult).cast(),
                    (joined_cur as *mut CSiftPartDesc).cast(),
                    done_cur,
                    err,
                )
            }
        };
        let st = try_join(
            n,
            &mut given,
            &mut ngiven,
            &mut result,
            &mut joined,
            &mut done,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        if !done && n > 2 {
            ngiven = 0;
            result = unsafe { zeroed() };
            let st = try_join(
                n - 1,
                &mut given,
                &mut ngiven,
                &mut result,
                &mut joined,
                &mut done,
            );
            if st != SiftStatus::Ok {
                return st;
            }
            if done {
                n -= 1;
            }
        }
        if done {
            let st = unsafe { sift_f2d_fsm_release_try(rel, given, ngiven, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    if done {
        let rr = unsafe { &mut *res.cast::<CCompactResult>() };
        rr.bytes_out += joined.nbytes;
        rr.granules_written += result.granules_written;
        let out_p = out.cast::<CSiftPartDesc>();
        unsafe {
            *out_p.add(*slots as usize) = joined;
            for i in 1..n as usize {
                let s = &mut *out_p.add(*slots.add(i) as usize);
                s.nrows = 0;
                s.header_blk = INVALID_BLOCK_NUMBER;
            }
        }
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn sift_f2d_partentry_idle(e: *const c_void) -> bool {
    let er = unsafe { &*e.cast::<CSiftPartitionEntry>() };
    if (er.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
        return er.pend_del_blk == INVALID_BLOCK_NUMBER;
    }
    er.l0_slab_blk == INVALID_BLOCK_NUMBER
        && er.pend_del_blk == INVALID_BLOCK_NUMBER
        && (er.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0
}

#[inline]
pub unsafe fn sift_f2d_parts_joinable_try(
    rel: *mut c_void,
    src: *const *mut c_void,
    n: c_int,
    freeze: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_part_ffi::join::sift_r3_parts_joinable(
            rel, src, n, freeze, ok_out, err,
        )
    }
}

unsafe fn w4b_can_freeze(part: &CSiftPartDesc, horizon: u64) -> bool {
    if (part.flags & (SIFT_PART_FLAG_UNFROZEN as u16)) == 0
        || part.dv_blk != INVALID_BLOCK_NUMBER
        || part.min_xid != part.max_xid
        || part.max_xid >= horizon
    {
        return false;
    }
    let mut hc = [0u64; 70];
    unsafe {
        crate::r3_core_ffi::xid_cache::sift_xid_horizon_init(
            hc.as_mut_ptr().cast(),
            crate::r3_core_ffi::CFullTransactionId { value: horizon },
        );
    }
    let hs = unsafe { sift_f2d_xid_horizon_status(hc.as_mut_ptr().cast(), part.max_xid as u32) };
    hs == SIFT_H_COMMITTED_OLD
}

unsafe fn w4b_mixed_time_nulls(
    rel: *mut c_void,
    d: &CSiftPartDesc,
    part: *const CSiftPart,
    spec: &CSiftPartSpec,
    cut: &CSiftCompactCut,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let slot = cut.slot as usize;
    let tc = c_int::from(spec.time_cols[slot]) - 1;
    if tc < 0 || d.time_min[slot] > d.time_max[slot] {
        return Ok(false);
    }
    let mut zlen = 0u64;
    let mut zptr = ptr::null_mut();
    let st = unsafe {
        sift_f2d_part_read_sec_try(rel, part.cast(), SEC_ZONES, &mut zlen, &mut zptr, err)
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if zptr.is_null() {
        return Ok(true);
    }
    let zones = zptr.cast::<CZone>();
    let ng = unsafe { (*part).hdr.ngranules } as usize;
    let mut mixed = false;
    for g in 0..ng {
        if unsafe { (*zones.add((tc as usize) * ng + g)).nnull } > 0 {
            mixed = true;
            break;
        }
    }
    unsafe { pg_free(zptr) };
    Ok(mixed)
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2d_compact_join_scratch_try(
    rel: *mut c_void,
    part_id: u64,
    at_in: *const *const c_void,
    n: c_int,
    spec_p: *const c_void,
    cut_p: *const c_void,
    bounds_hold: bool,
    horizon: u64,
    keep_level: bool,
    allow_micro: bool,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    res_p: *mut u8,
    out_p: *mut u8,
    joined_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *joined_out = false };
    let _sc = match unsafe { ScratchCx::enter(c"sift compact join inputs".as_ptr(), err) } {
        Ok(s) => s,
        Err(st) => return st,
    };
    let n_us = n.max(0) as usize;
    if n_us == 0 {
        return SiftStatus::Ok;
    }
    let mut at: Vec<*const CSiftPartDesc> = (0..n_us)
        .map(|i| unsafe { (*at_in.add(i)).cast::<CSiftPartDesc>() })
        .collect();
    let spec = unsafe { &*spec_p.cast::<CSiftPartSpec>() };
    let cut = unsafe { &*cut_p.cast::<CSiftCompactCut>() };
    let split = unsafe {
        crate::f2_derived_compact_ffi::compact_epoch::sift_epoch_cut_splits(
            cut_p.cast(),
            spec_p.cast(),
        )
    };
    let mut ep0 = 0i64;
    if split
        && !unsafe {
            crate::f2_derived_compact_ffi::compact_epoch::sift_epoch_of_part(
                at[0].cast(),
                cut_p.cast(),
                bounds_hold,
                &mut ep0,
            )
        }
    {
        return SiftStatus::Ok;
    }
    let tier_mask = (SIFT_PART_FLAG_TIME_HOT | SIFT_PART_FLAG_TIME_COLD) as u16;
    let tier0 = unsafe { (*at[0]).flags } & tier_mask;
    let freeze = n == 1 && unsafe { w4b_can_freeze(&*at[0], horizon) };
    let side = if split {
        (unsafe {
            crate::f2_derived_compact_ffi::compact_epoch::sift_epoch_part_flag(cut_p.cast(), ep0)
        }) as u16
    } else {
        0
    };
    at.sort_by(|&a, &b| unsafe { (*a).key_lo.cmp(&(*b).key_lo) });
    let mut src: Vec<*mut c_void> = Vec::with_capacity(n_us);
    let mut sorted: Vec<CSiftPartDesc> = Vec::with_capacity(n_us);
    let mut nrows: Vec<u64> = Vec::with_capacity(n_us);
    let mut ndead: Vec<u64> = Vec::with_capacity(n_us);
    let mut level = 0u16;
    for i in 0..n_us {
        let d = unsafe { &*at[i] };
        let tier = d.flags & tier_mask;
        let mut ep = 0i64;
        if (i > 0
            && !unsafe {
                crate::f2d_storage_ffi::compact_core_ffi::sift_compact_part_follows(
                    at[i - 1].cast(),
                    at[i].cast(),
                )
            })
            || (split
                && (!unsafe {
                    crate::f2_derived_compact_ffi::compact_epoch::sift_epoch_of_part(
                        at[i].cast(),
                        cut_p.cast(),
                        bounds_hold,
                        &mut ep,
                    )
                } || ep != ep0))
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
        let st = unsafe { open_maint_part(rel, d, part_id as u32, &mut part, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if split && cut.epoch_kind != 0 {
            match unsafe { w4b_mixed_time_nulls(rel, d, part.cast(), spec, cut, err) } {
                Ok(true) => return SiftStatus::Ok,
                Ok(false) => {}
                Err(st) => return st,
            }
        }
        level = level.max(u16::from(d.level));
        nrows.push(d.nrows);
        ndead.push(d.ndead);
        sorted.push(sd);
        src.push(part);
    }
    let at_void: Vec<*const c_void> = at.iter().map(|p| p.cast()).collect();
    let mut joinable = false;
    let st = unsafe {
        crate::f2d_storage_ffi::compact_core_ffi::sift_rs_compact_parts_joinable(
            rel,
            src.as_ptr(),
            at_void.as_ptr(),
            n,
            freeze,
            allow_micro,
            &mut joinable,
            err,
        )
    };
    if st != SiftStatus::Ok || !joinable {
        return st;
    }
    let mut p0_sig = 0u32;
    let st = unsafe { sift_rs_f2_part_key_sig(rel, src[0], &mut p0_sig, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if p0_sig != unsafe { sift_f2_spec_key_sig(spec_p) }
        || (spec.preagg && unsafe { sift_f2d_part_section(src[0], SEC_PREAGG) }.is_null())
        || !unsafe { sift_dv_join_sparse(nrows.as_ptr(), ndead.as_ptr(), n, sift_dead_rewrite_pct) }
    {
        return SiftStatus::Ok;
    }
    let res = unsafe { &mut *res_p.cast::<CCompactResult>() };
    let st = unsafe {
        crate::r3_f2_gp_ffi::build_ffi::build::sift_r3_bld_manifest_new_gen_try(
            rel,
            1,
            &mut res.new_gen,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut kll: *mut crate::r3_col_ffi::kll_f2::CSiftF2KllBuild = ptr::null_mut();
    if !spec.kll.is_null()
        && !unsafe { sift_f2d_part_section(src[0], SEC_KLL) }.is_null()
        && unsafe { sift_dv_join_keeps_sketch(nrows.as_ptr(), ndead.as_ptr(), n) }
    {
        let cur_cx = unsafe { crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_current() };
        let st = unsafe {
            crate::r3_col_ffi::kll_f2::sift_rs_f2_kll_begin(
                cur_cx.cast(),
                spec.kll.cast(),
                res.new_gen,
                &mut kll,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        for i in 0..n_us {
            let mut ok = false;
            let st = unsafe {
                crate::r3_col_ffi::kll_f2::sift_rs_f2_kll_merge_part(
                    kll,
                    rel,
                    src[i],
                    at[i].cast(),
                    &mut ok,
                    err,
                )
            };
            if st != SiftStatus::Ok || !ok {
                unsafe { crate::r3_col_ffi::kll_f2::sift_f2_kll_free(kll) };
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
    let st = unsafe {
        crate::f2::storage::compat::r3_f2_gp_ffi::granule_part_ffi::sift_r3_part_write_joined(
            rel,
            part_id as u32,
            res.new_gen,
            out_level,
            src.as_ptr(),
            sorted.as_ptr().cast(),
            n,
            freeze,
            spec.preagg_decl,
            kll.cast(),
            &mut ngranules,
            &mut writer_bytes,
            out_p.cast(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let out_desc = unsafe { &mut *out_p.cast::<CSiftPartDesc>() };
    let mut dvin: Vec<CDvJoinIn> = Vec::with_capacity(n_us);
    for i in 0..n_us {
        let d = unsafe { &*at[i] };
        res.rows_in += d.nrows;
        let st = unsafe { sift_f2d_compact_release_part_try(src[i], rel_ext, nrel, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let mut dir: *mut CGranuleDesc = ptr::null_mut();
        let st = unsafe { sift_f2d_part_granule_dir_try(rel, src[i], &mut dir, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let ng = unsafe { (*src[i].cast::<CSiftPart>()).hdr.ngranules };
        let grows: Vec<u16> = (0..ng as usize)
            .map(|g| unsafe { (*dir.add(g)).nrows })
            .collect();
        let mut dv = ptr::null_mut();
        if d.dv_blk != INVALID_BLOCK_NUMBER {
            let st = unsafe {
                sift_f2d_dv_read_try(
                    rel,
                    at[i].cast(),
                    part_id as u32,
                    grows.as_ptr(),
                    &mut dv,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        dvin.push(CDvJoinIn {
            dv: dv.cast(),
            ngranules: ng,
            _pad: 0,
        });
    }
    let mut dv_gen = 0u64;
    let st = unsafe {
        crate::r3_f2_gp_ffi::build_ffi::build::sift_r3_bld_manifest_new_gen_try(
            rel,
            1,
            &mut dv_gen,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut stripped = 0u64;
    let dv = unsafe {
        sift_dv_concat_shifted(
            dvin.as_ptr(),
            n,
            out_desc.part_gen,
            dv_gen,
            horizon,
            &mut stripped,
        )
    };
    if !dv.is_null() {
        let mut ext_ign = CExtent::default();
        let st = unsafe {
            sift_r3_dv_write(
                rel,
                dv.cast(),
                part_id as u32,
                out_p.cast(),
                &mut ext_ign,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    if stripped > res.stripped {
        res.stripped = stripped;
    }
    if freeze {
        let mx = unsafe { (*at[0]).max_xid };
        if mx > res.stripped {
            res.stripped = mx;
        }
        res.frozen = unsafe { (*at[0]).nrows };
    }
    res.rows_out = res.rows_in;
    res.granules_copied = ngranules;
    res.granules_written = ngranules;
    res.writer_bytes = writer_bytes;
    res.bytes_out = out_desc.nbytes;
    unsafe {
        sift_maint_objects(out_desc.nbytes);
        *joined_out = true;
    }
    SiftStatus::Ok
}

/* ---- Dict / Digest / CorrRow tiny hooks ---- */

#[inline]
pub unsafe fn sift_f2d_part_dict_load_str_try(
    rel: *mut c_void,
    part: *const c_void,
    phys_col: c_int,
    out_dict: *mut *const crate::f2d_storage_ffi::compact_dict_ffi::CPartDict,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::sift_r3_part_dict_load(
            rel,
            part,
            phys_col,
            0,
            out_dict.cast(),
            err,
        )
    }
}

#[inline]
pub unsafe fn sift_f2d_rowbuf_values(rb: *const c_void, c: c_int) -> u32 {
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
pub unsafe fn sift_f2d_cd_att_bit(attnum: i16) -> u64 {
    1u64 << ((attnum as u32) & 63)
}

pub unsafe fn sift_f2d_corr_row_enabled_try(
    rel: *mut c_void,
    enabled_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *enabled_out = false };
    if rel.is_null() {
        return SiftStatus::Ok;
    }
    let mut meta = sift_f2_manifest::wire::SiftColMetaPageData::default();
    let st = unsafe { read_col_meta_page(rel, &mut meta, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        *enabled_out = (meta.common.compat_flags & SIFT_F24_LOGICAL_LINEAGE) != 0
            && sift_transform_has_preagg(rel);
    }
    SiftStatus::Ok
}

use super::distinct::SiftDictEnc;
use super::ops::SiftPartDictC;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::host_alloc_bytes;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_preagg::cd_stamp::{
    CdDigest, CdFoldedGranMatchesArgs, CdFoldedHeaderCheckArgs, SIFT_GRANULE_STATE_MAGIC,
    SIFT_GRANULE_STATE_VERSION, SIFT_GSTATE_EXACT_DIGEST, SIFT_GSTATE_HAS_DELTA,
    SIFT_GSTATE_HDR_APPLIED, SIFT_GSTATE_NO_DV_SLICE, build_cd_state_entries,
    cd_folded_gran_matches, cd_folded_header_check, decode_legacy_cd_sec, dicts_bytes_equal,
    sorted_u16_subset,
};
use sift_f2_preagg::contrib_tree::{
    ContribChild, ContribKeyBound, ContribNodeStrategy, SIFT_CONTRIB_FANOUT,
    SerializeContribSecArgs, contrib_children_hash, contrib_node_within_budget,
    decode_contrib_children, plan_contrib_level_buckets, plan_contrib_node_diff,
    prev_node_matches_bucket, record_mergeable, serialize_contrib_sec,
};
use sift_f2_preagg::wire::{SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS};
/// C-ABI mirror of `SiftPreaggKeyBound` in `src/col/f2/journal.h` (136 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggKeyBoundC {
    pub dim_null_mask: u32,
    pub ndims: u32,
    pub keys: [i64; SIFT_PREAGG_MAX_DIMS],
}
const _: () = assert!(size_of::<SiftPreaggKeyBoundC>() == 136);
/// C-ABI mirror of `SiftPreaggContribChild` in `src/col/f2/journal.h` (312 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggContribChildC {
    pub logical_id: u64,
    pub derived_gen: u64,
    pub src_gen_lo: u64,
    pub src_gen_hi: u64,
    pub block_ref: u32,
    pub stream_caps: u32,
    pub key_lo: SiftPreaggKeyBoundC,
    pub key_hi: SiftPreaggKeyBoundC,
}
sift_pg_base::from_zeros!(SiftPreaggContribChildC);
const _: () = assert!(size_of::<SiftPreaggContribChildC>() == 312);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftContribBucketC {
    pub start: c_int,
    pub len: c_int,
    pub prev_idx: c_int,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftContribDiffPlanC {
    pub mode: c_int,
    pub nretired: c_int,
    pub nadded: c_int,
    pub retired: [c_int; SIFT_CONTRIB_FANOUT],
    pub added: [c_int; SIFT_CONTRIB_FANOUT],
}
/// C-ABI mirror of `SiftPreaggCdDigest` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggCdDigestC {
    pub delta_cut: u64,
    pub h0: u64,
    pub h1: u64,
}
const _: () = assert!(size_of::<SiftPreaggCdDigestC>() == 24);
/// C-ABI mirror of `SiftGranuleStateHeader` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftGranuleStateHeaderC {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub count: u32,
    pub col_count: u32,
}
const _: () = assert!(size_of::<SiftGranuleStateHeaderC>() == 16);
/// C-ABI mirror of `SiftGranuleState` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftGranuleStateC {
    pub slot: u32,
    pub flags: u32,
    pub dv_gen: u64,
    pub delta_cut: u64,
    pub hash_lo: u64,
    pub hash_hi: u64,
    pub ndead: u32,
    pub dv_slice: u32,
    pub col_off: u32,
    pub col_count: u32,
}
const _: () = assert!(size_of::<SiftGranuleStateC>() == 56);
#[inline]
fn kb_to_rust(k: &SiftPreaggKeyBoundC) -> ContribKeyBound {
    ContribKeyBound {
        dim_null_mask: k.dim_null_mask,
        ndims: k.ndims,
        keys: k.keys,
    }
}
#[inline]
fn kb_to_c(k: &ContribKeyBound) -> SiftPreaggKeyBoundC {
    SiftPreaggKeyBoundC {
        dim_null_mask: k.dim_null_mask,
        ndims: k.ndims,
        keys: k.keys,
    }
}
pub fn sift_rs_preagg_contrib_children_hash(
    src_gens: &[u64],
    derived_gens: &[u64],
    n: c_int,
    out_hash: &mut u64,
) -> Result<(), sift_host::SiftError> {
    let _nu = n.max(0) as usize;
    let pairs: Vec<(u64, u64)> = {
        let sg = src_gens;
        let dg = derived_gens;
        sg.iter().copied().zip(dg.iter().copied()).collect()
    };
    *out_hash = contrib_children_hash(&pairs);
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsPreaggContribSerializeArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub level: u32,
    pub logical_id: u64,
    pub derived_gen: u64,
    pub block_ref: u32,
    pub nbytes: u32,
    pub ncubes: u32,
    pub nmeasures: u32,
    pub cube_mask: u32,
    pub stream_caps: u32,
    pub meas_caps: *const u32,
    pub key_lo: &'a0 SiftPreaggKeyBoundC,
    pub key_hi: &'a1 SiftPreaggKeyBoundC,
    pub children: &'a2 [SiftPreaggContribChildC],
    pub nchildren: c_int,
    pub out_data: &'a3 mut *mut c_void,
    pub out_len: &'a4 mut u64,
}
pub unsafe fn sift_rs_preagg_contrib_serialize(
    SiftRsPreaggContribSerializeArgs {
        level,
        logical_id,
        derived_gen,
        block_ref,
        nbytes,
        ncubes,
        nmeasures,
        cube_mask,
        stream_caps,
        meas_caps,
        key_lo,
        key_hi,
        children,
        nchildren,
        out_data,
        out_len,
    }: SiftRsPreaggContribSerializeArgs<'_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _nc = nchildren.max(0) as usize;
        let raw = {
            let mut mc = [0u32; SIFT_PREAGG_MAX_MEAS];
            mc.copy_from_slice(opt_slice(meas_caps, SIFT_PREAGG_MAX_MEAS));
            let klo = kb_to_rust(&*key_lo);
            let khi = kb_to_rust(&*key_hi);
            let chs: Vec<ContribChild> = children
                .iter()
                .map(|c| ContribChild {
                    logical_id: c.logical_id,
                    derived_gen: c.derived_gen,
                    src_gen_lo: c.src_gen_lo,
                    src_gen_hi: c.src_gen_hi,
                    block_ref: c.block_ref,
                    stream_caps: c.stream_caps,
                    key_lo: kb_to_rust(&c.key_lo),
                    key_hi: kb_to_rust(&c.key_hi),
                })
                .collect();
            serialize_contrib_sec(SerializeContribSecArgs {
                level,
                logical_id,
                derived_gen,
                block_ref,
                nbytes,
                ncubes,
                nmeasures,
                cube_mask,
                stream_caps,
                meas_caps: &mc,
                key_lo: &klo,
                key_hi: &khi,
                children: &chs,
            })
        };
        {
            let dst = host_alloc_bytes(raw.len().max(1), false);
            sift_pg_base::guard::write_slice(dst, raw.as_ref());
            *out_data = dst.cast::<c_void>();
            *out_len = raw.len() as u64;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_preagg_contrib_decode_children(
    raw: *const u8,
    raw_len: u64,
    out_children: *mut SiftPreaggContribChildC,
    out_n: &mut c_int,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let slice = if raw.is_null() || raw_len == 0 {
            &[][..]
        } else {
            opt_slice(raw, raw_len as usize)
        };
        let decoded = decode_contrib_children(slice);
        {
            if let Some(chs) = decoded {
                let dst = opt_slice_mut(out_children, chs.len());
                for (d, c) in dst.iter_mut().zip(chs.iter()) {
                    *d = SiftPreaggContribChildC {
                        logical_id: c.logical_id,
                        derived_gen: c.derived_gen,
                        src_gen_lo: c.src_gen_lo,
                        src_gen_hi: c.src_gen_hi,
                        block_ref: c.block_ref,
                        stream_caps: c.stream_caps,
                        key_lo: kb_to_c(&c.key_lo),
                        key_hi: kb_to_c(&c.key_hi),
                    };
                }
                *out_n = chs.len() as i32;
                *out_ok = true;
            } else {
                *out_n = 0;
                *out_ok = false;
            }
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsPreaggContribDiffChildrenArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub prior_ids: &'a0 [u64],
    pub prior_gens: &'a1 [u64],
    pub nprior: c_int,
    pub cur_ids: &'a2 [u64],
    pub cur_gens: &'a3 [u64],
    pub ncur: c_int,
    pub stream_caps: u32,
    pub out_plan: &'a4 mut SiftContribDiffPlanC,
}
pub fn sift_rs_preagg_contrib_diff_children(
    SiftRsPreaggContribDiffChildrenArgs {
        prior_ids,
        prior_gens,
        nprior,
        cur_ids,
        cur_gens,
        ncur,
        stream_caps,
        out_plan,
    }: SiftRsPreaggContribDiffChildrenArgs<'_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    let _np = nprior.max(0) as usize;
    let _nc = ncur.max(0) as usize;
    let (prior, cur) = {
        let p: Vec<(u64, u64)> = prior_ids
            .iter()
            .copied()
            .zip(prior_gens.iter().copied())
            .collect();
        let c: Vec<(u64, u64)> = cur_ids
            .iter()
            .copied()
            .zip(cur_gens.iter().copied())
            .collect();
        (p, c)
    };
    let mut plan = SiftContribDiffPlanC::default();
    match plan_contrib_node_diff(&prior, &cur, stream_caps) {
        ContribNodeStrategy::FullRebuild => plan.mode = 0,
        ContribNodeStrategy::AppendMerge { added_indices } => {
            plan.mode = 1;
            plan.nadded = added_indices.len() as i32;
            for (i, &idx) in added_indices.iter().enumerate() {
                plan.added[i] = idx as i32;
            }
        }
        ContribNodeStrategy::RetractPatch {
            retired_prior_indices,
            added_indices,
        } => {
            plan.mode = 2;
            plan.nretired = retired_prior_indices.len() as i32;
            plan.nadded = added_indices.len() as i32;
            for (i, &idx) in retired_prior_indices.iter().enumerate() {
                plan.retired[i] = idx as i32;
            }
            for (i, &idx) in added_indices.iter().enumerate() {
                plan.added[i] = idx as i32;
            }
        }
    }
    *out_plan = plan;
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsPreaggContribPlanBucketsArgs<'a0, 'a1, 'a2, 'a3> {
    pub cur_lo: &'a0 [u64],
    pub cur_hi: &'a1 [u64],
    pub ncur: c_int,
    pub prev_hi: &'a2 [u64],
    pub nprev: c_int,
    pub has_prev_root_at_lvl: bool,
    pub out_buckets: *mut SiftContribBucketC,
    pub cap: c_int,
    pub out_nbuckets: &'a3 mut c_int,
}
pub unsafe fn sift_rs_preagg_contrib_plan_buckets(
    SiftRsPreaggContribPlanBucketsArgs {
        cur_lo,
        cur_hi,
        ncur,
        prev_hi,
        nprev,
        has_prev_root_at_lvl,
        out_buckets,
        cap,
        out_nbuckets,
    }: SiftRsPreaggContribPlanBucketsArgs<'_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _nc = ncur.max(0) as usize;
        let _np = nprev.max(0) as usize;
        let buckets = {
            let bounds: Vec<(u64, u64)> =
                cur_lo.iter().copied().zip(cur_hi.iter().copied()).collect();
            let ph = prev_hi;
            plan_contrib_level_buckets(&bounds, ph, has_prev_root_at_lvl)
        };
        let n = buckets.len().min(cap.max(0) as usize);
        {
            let dst = opt_slice_mut(out_buckets, n);
            for (d, b) in dst.iter_mut().zip(buckets.iter().take(n)) {
                *d = SiftContribBucketC {
                    start: b.start as i32,
                    len: b.len as i32,
                    prev_idx: b.prev_idx,
                };
            }
            *out_nbuckets = n as i32;
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsPreaggContribPrevMatchesArgs<'a0, 'a1, 'a2> {
    pub prev_nchildren: u32,
    pub prev_lo: u64,
    pub prev_hi: u64,
    pub prev_chash: u64,
    pub src_gens: &'a0 [u64],
    pub derived_gens: &'a1 [u64],
    pub n: c_int,
    pub cur_lo: u64,
    pub cur_hi: u64,
    pub out_match: &'a2 mut bool,
}
pub fn sift_rs_preagg_contrib_prev_matches(
    SiftRsPreaggContribPrevMatchesArgs {
        prev_nchildren,
        prev_lo,
        prev_hi,
        prev_chash,
        src_gens,
        derived_gens,
        n,
        cur_lo,
        cur_hi,
        out_match,
    }: SiftRsPreaggContribPrevMatchesArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    let _nu = n.max(0) as usize;
    let pairs: Vec<(u64, u64)> = src_gens
        .iter()
        .copied()
        .zip(derived_gens.iter().copied())
        .collect();
    *out_match = prev_node_matches_bucket(
        prev_nchildren,
        prev_lo,
        prev_hi,
        prev_chash,
        &pairs,
        cur_lo,
        cur_hi,
    );
    Ok(())
}
pub fn sift_rs_preagg_contrib_budget_ok(
    budget: u64,
    child_nbytes: &[u64],
    n: c_int,
    fixed_per_child: u64,
    blcksz: u64,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let nu = n.max(0) as usize;
    {
        let sl = child_nbytes;
        *out_ok = contrib_node_within_budget(budget, nu, sl, fixed_per_child, blcksz);
    }
    Ok(())
}
pub fn sift_rs_preagg_record_mergeable(
    derived_gen: u64,
    flags: u32,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *out_ok = record_mergeable(derived_gen, flags);
    Ok(())
}
pub unsafe fn sift_rs_preagg_cd_upgrade_legacy(
    raw: *const u8,
    raw_len: u64,
    out_sec: &mut *mut c_void,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let slice = if raw.is_null() || raw_len == 0 {
            &[][..]
        } else {
            opt_slice(raw, raw_len as usize)
        };
        let decoded = decode_legacy_cd_sec(slice);
        {
            let Some(entries) = decoded else {
                *out_sec = ptr::null_mut();
                *out_ok = false;
                return Ok(());
            };
            let n = entries.len();
            let total = size_of::<SiftGranuleStateHeaderC>() + n * size_of::<SiftGranuleStateC>();
            let buf = host_alloc_bytes(total, true);
            let hdr = SiftGranuleStateHeaderC {
                magic: SIFT_GRANULE_STATE_MAGIC,
                version: SIFT_GRANULE_STATE_VERSION,
                flags: SIFT_GSTATE_HDR_APPLIED,
                count: n as u32,
                col_count: 0,
            };
            ptr::copy_nonoverlapping(
                ptr::from_ref(&hdr).cast::<u8>(),
                buf,
                size_of::<SiftGranuleStateHeaderC>(),
            );
            let dst = opt_slice_mut(
                buf.add(size_of::<SiftGranuleStateHeaderC>())
                    .cast::<SiftGranuleStateC>(),
                n,
            );
            for (d, e) in dst.iter_mut().zip(entries.iter()) {
                *d = SiftGranuleStateC {
                    slot: e.slot,
                    flags: u32::from(SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_EXACT_DIGEST),
                    dv_gen: 0,
                    delta_cut: 0,
                    hash_lo: e.h0,
                    hash_hi: e.h1,
                    ndead: 0,
                    dv_slice: SIFT_GSTATE_NO_DV_SLICE,
                    col_off: 0,
                    col_count: 0,
                };
            }
            *out_sec = buf.cast::<c_void>();
            *out_ok = true;
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsPreaggCdBuildEntriesArgs<'a0, 'a1> {
    pub digests: *const SiftPreaggCdDigestC,
    pub dv_ndead: *const u32,
    pub dv_gen: u64,
    pub dv_settled: bool,
    pub ng: u32,
    pub out_entries: *mut SiftGranuleStateC,
    pub out_count: &'a0 mut u32,
    pub out_has_delta: &'a1 mut bool,
}
pub unsafe fn sift_rs_preagg_cd_build_entries(
    SiftRsPreaggCdBuildEntriesArgs {
        digests,
        dv_ndead,
        dv_gen,
        dv_settled,
        ng,
        out_entries,
        out_count,
        out_has_delta,
    }: SiftRsPreaggCdBuildEntriesArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ngu = ng as usize;
        let (dig_opt, dv_opt): (Option<Vec<CdDigest>>, Option<&[u32]>) = {
            let d = (!digests.is_null()).then(|| {
                opt_slice(digests, ngu)
                    .iter()
                    .map(|x| CdDigest {
                        delta_cut: x.delta_cut,
                        h0: x.h0,
                        h1: x.h1,
                    })
                    .collect()
            });
            let v = (!dv_ndead.is_null()).then(|| opt_slice(dv_ndead, ngu));
            (d, v)
        };
        let (planned, has_delta) =
            build_cd_state_entries(dig_opt.as_deref(), dv_opt, dv_gen, dv_settled, ngu);
        {
            let dst = opt_slice_mut(out_entries, planned.len());
            for (d, p) in dst.iter_mut().zip(planned.iter()) {
                *d = SiftGranuleStateC {
                    slot: p.slot,
                    flags: u32::from(p.flags),
                    dv_gen: p.dv_gen,
                    delta_cut: p.delta_cut,
                    hash_lo: p.hash_lo,
                    hash_hi: p.hash_hi,
                    ndead: p.ndead,
                    dv_slice: p.dv_slice,
                    col_off: 0,
                    col_count: 0,
                };
            }
            *out_count = planned.len() as u32;
            *out_has_delta = has_delta;
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsPreaggCdFoldedHeaderCheckArgs<'a0> {
    pub payload_id: u64,
    pub rec_flags: u32,
    pub rec_is_slice: bool,
    pub logical_start: u32,
    pub range_len: u32,
    pub start_g: u32,
    pub span: u32,
    pub rec_dv_gen: u64,
    pub rec_ndead: u32,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub relevant_fold: bool,
    pub dv_aligned: bool,
    pub has_folded_gs: bool,
    pub out_verdict: &'a0 mut c_int,
}
pub fn sift_rs_preagg_cd_folded_header_check(
    SiftRsPreaggCdFoldedHeaderCheckArgs {
        payload_id,
        rec_flags,
        rec_is_slice,
        logical_start,
        range_len,
        start_g,
        span,
        rec_dv_gen,
        rec_ndead,
        src_dv_gen,
        src_ndead,
        relevant_fold,
        dv_aligned,
        has_folded_gs,
        out_verdict,
    }: SiftRsPreaggCdFoldedHeaderCheckArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    let v = cd_folded_header_check(CdFoldedHeaderCheckArgs {
        payload_id,
        rec_flags,
        rec_is_slice,
        logical_start,
        range_len,
        start_g,
        span,
        rec_dv_gen,
        rec_ndead,
        src_dv_gen,
        src_ndead,
        relevant_fold,
        dv_aligned,
        has_folded_gs,
    });
    *out_verdict = match v {
        Some(true) => 1,
        Some(false) => 0,
        None => -1,
    };
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsPreaggCdFoldedGranMatchesArgs<'a0> {
    pub f_has: bool,
    pub f_flags: u16,
    pub f_delta_cut: u64,
    pub fh0: u64,
    pub fh1: u64,
    pub a_has: bool,
    pub a_flags: u16,
    pub a_delta_cut: u64,
    pub ah0: u64,
    pub ah1: u64,
    pub out_ok: &'a0 mut bool,
}
pub fn sift_rs_preagg_cd_folded_gran_matches(
    SiftRsPreaggCdFoldedGranMatchesArgs {
        f_has,
        f_flags,
        f_delta_cut,
        fh0,
        fh1,
        a_has,
        a_flags,
        a_delta_cut,
        ah0,
        ah1,
        out_ok,
    }: SiftRsPreaggCdFoldedGranMatchesArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    *out_ok = cd_folded_gran_matches(CdFoldedGranMatchesArgs {
        f_has,
        f_flags,
        f_delta_cut,
        fh0,
        fh1,
        a_has,
        a_flags,
        a_delta_cut,
        ah0,
        ah1,
    });
    Ok(())
}
pub unsafe fn sift_rs_preagg_same_dictionary(
    stored: *const SiftPartDictC,
    base: *const SiftDictEnc,
    out_same: &mut bool,
) -> Result<(), sift_host::SiftError> {
    if stored.is_null() || base.is_null() {
        *out_same = stored.is_null() && base.is_null();
        return Ok(());
    }
    let same = unsafe {
        let (s, b) = (&*stored, &*base);
        if s.n != b.n {
            false
        } else {
            let n = s.n as usize;
            let s_off = opt_slice(s.off.cast_const(), n + 1);
            let s_total = s_off[n] as usize;
            let s_bytes = if s_total == 0 {
                &[][..]
            } else {
                opt_slice(s.bytes.cast::<u8>().cast_const(), s_total)
            };
            let b_p = opt_slice(b.p.cast_const(), n);
            let b_len = opt_slice(b.len.cast_const(), n);
            let mut sv = Vec::with_capacity(n);
            let mut bv = Vec::with_capacity(n);
            for i in 0..n {
                sv.push(&s_bytes[s_off[i] as usize..s_off[i + 1] as usize]);
                let bl = b_len[i] as usize;
                bv.push(if bl == 0 || b_p[i].is_null() {
                    &[][..]
                } else {
                    opt_slice(b_p[i].cast::<u8>(), bl)
                });
            }
            dicts_bytes_equal(&sv, &bv)
        }
    };
    *out_same = same;
    Ok(())
}
pub fn sift_rs_preagg_sorted_u16_subset(
    old_rows: &[u16],

    cur_rows: &[u16],

    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    {
        let a = old_rows;
        let b = cur_rows;
        *out_ok = sorted_u16_subset(a, b);
    }
    Ok(())
}

//! `ffi_guard!`-protected C-ABI exports backing:
//! - `src/col/f2/preagg/contrib_tree.c` (`sift-f2-preagg::contrib_tree`)
//! - `src/col/f2/preagg/cd_stamp.c` (`sift-f2-preagg::cd_stamp`)

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::cd_stamp::{
    CdDigest, SIFT_GRANULE_STATE_MAGIC, SIFT_GRANULE_STATE_VERSION, SIFT_GSTATE_EXACT_DIGEST,
    SIFT_GSTATE_HAS_DELTA, SIFT_GSTATE_HDR_APPLIED, SIFT_GSTATE_NO_DV_SLICE,
    build_cd_state_entries, cd_folded_gran_matches, cd_folded_header_check, decode_legacy_cd_sec,
    dicts_bytes_equal, sorted_u16_subset,
};
use sift_f2_preagg::contrib_tree::{
    ContribChild, ContribKeyBound, ContribNodeStrategy, SIFT_CONTRIB_FANOUT, contrib_children_hash,
    contrib_node_within_budget, decode_contrib_children, plan_contrib_level_buckets,
    plan_contrib_node_diff, prev_node_matches_bucket, record_mergeable, serialize_contrib_sec,
};
use sift_f2_preagg::wire::{SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS};

use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use super::preagg_distinct::SiftDictEnc;
use super::preagg_ops::SiftPartDictC;

/// C-ABI mirror of `SiftPreaggKeyBound` in `src/col/f2/preagg/contrib_tree.h` (136 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggKeyBoundC {
    pub dim_null_mask: u32,
    pub ndims: u32,
    pub keys: [i64; SIFT_PREAGG_MAX_DIMS],
}

const _: () = assert!(size_of::<SiftPreaggKeyBoundC>() == 136);

/// C-ABI mirror of `SiftPreaggContribChild` in `src/col/f2/preagg/contrib_tree.h` (312 bytes).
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

const _: () = assert!(size_of::<SiftPreaggContribChildC>() == 312);

/// C-ABI bucket descriptor returned by `sift_rs_preagg_contrib_plan_buckets`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftContribBucketC {
    pub start: c_int,
    pub len: c_int,
    pub prev_idx: c_int,
}

/// C-ABI diff plan returned by `sift_rs_preagg_contrib_diff_children`.
/// `mode`: 0 = FullRebuild, 1 = AppendMerge, 2 = RetractPatch.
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

/// Computes `contrib_children_hash` in safe Rust.
///
/// # Safety
/// `src_gens`, `derived_gens` cover `n` elements; `out_hash` and `err` are valid.
pub unsafe extern "C" fn sift_rs_preagg_contrib_children_hash(
    src_gens: *const u64,
    derived_gens: *const u64,
    n: c_int,
    out_hash: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = n.max(0) as usize;
        // SAFETY: `src_gens` and `derived_gens` cover `nu` items.
        let pairs: Vec<(u64, u64)> = unsafe {
            let sg = opt_slice(src_gens, nu);
            let dg = opt_slice(derived_gens, nu);
            sg.iter().copied().zip(dg.iter().copied()).collect()
        };
        // SAFETY: `out_hash` is writable.
        unsafe {
            *out_hash = contrib_children_hash(&pairs);
        }
        Ok(())
    })
}

/// Serializes `SEC_PREAGG_CONTRIB` into host-allocated memory.
///
/// # Safety
/// All non-null pointers must be valid per C caller contract.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_contrib_serialize(
    level: u32,
    logical_id: u64,
    derived_gen: u64,
    block_ref: u32,
    nbytes: u32,
    ncubes: u32,
    nmeasures: u32,
    cube_mask: u32,
    stream_caps: u32,
    meas_caps: *const u32,
    key_lo: *const SiftPreaggKeyBoundC,
    key_hi: *const SiftPreaggKeyBoundC,
    children: *const SiftPreaggContribChildC,
    nchildren: c_int,
    out_data: *mut *mut c_void,
    out_len: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nc = nchildren.max(0) as usize;
        // SAFETY: `meas_caps[..16]`, `key_lo`, `key_hi`, and `children[..nc]` are readable.
        let raw = unsafe {
            let mut mc = [0u32; SIFT_PREAGG_MAX_MEAS];
            mc.copy_from_slice(opt_slice(meas_caps, SIFT_PREAGG_MAX_MEAS));
            let klo = kb_to_rust(&*key_lo);
            let khi = kb_to_rust(&*key_hi);
            let chs: Vec<ContribChild> = opt_slice(children, nc)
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
            serialize_contrib_sec(
                level,
                logical_id,
                derived_gen,
                block_ref,
                nbytes,
                ncubes,
                nmeasures,
                cube_mask,
                stream_caps,
                &mc,
                &klo,
                &khi,
                &chs,
            )
        };
        // SAFETY: active PG MemoryContext; `out_data` and `out_len` are writable.
        unsafe {
            let dst = host_alloc_bytes(raw.len().max(1), false);
            if !raw.is_empty() {
                ptr::copy_nonoverlapping(raw.as_ptr(), dst, raw.len());
            }
            *out_data = dst.cast::<c_void>();
            *out_len = raw.len() as u64;
        }
        Ok(())
    })
}

/// Decodes `SEC_PREAGG_CONTRIB` children into `out_children[..SIFT_CONTRIB_FANOUT]`.
///
/// # Safety
/// `raw[..raw_len]`, `out_children[..16]`, `out_n`, `out_ok`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_preagg_contrib_decode_children(
    raw: *const u8,
    raw_len: u64,
    out_children: *mut SiftPreaggContribChildC,
    out_n: *mut c_int,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let slice = if raw.is_null() || raw_len == 0 {
            &[][..]
        } else {
            // SAFETY: `raw` covers `raw_len` readable bytes.
            unsafe { opt_slice(raw, raw_len as usize) }
        };
        let decoded = decode_contrib_children(slice);
        // SAFETY: `out_children`, `out_n`, `out_ok` are writable.
        unsafe {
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
                *out_n = chs.len() as c_int;
                *out_ok = true;
            } else {
                *out_n = 0;
                *out_ok = false;
            }
        }
        Ok(())
    })
}

/// Plans incremental vs full rebuild for one contrib tree node.
///
/// # Safety
/// Input arrays cover `nprior`/`ncur` entries; `out_plan` and `err` are valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_contrib_diff_children(
    prior_ids: *const u64,
    prior_gens: *const u64,
    nprior: c_int,
    cur_ids: *const u64,
    cur_gens: *const u64,
    ncur: c_int,
    stream_caps: u32,
    out_plan: *mut SiftContribDiffPlanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let np = nprior.max(0) as usize;
        let nc = ncur.max(0) as usize;
        // SAFETY: input slices cover `np` and `nc` elements.
        let (prior, cur) = unsafe {
            let p: Vec<(u64, u64)> = opt_slice(prior_ids, np)
                .iter()
                .copied()
                .zip(opt_slice(prior_gens, np).iter().copied())
                .collect();
            let c: Vec<(u64, u64)> = opt_slice(cur_ids, nc)
                .iter()
                .copied()
                .zip(opt_slice(cur_gens, nc).iter().copied())
                .collect();
            (p, c)
        };
        let mut plan = SiftContribDiffPlanC::default();
        match plan_contrib_node_diff(&prior, &cur, stream_caps) {
            ContribNodeStrategy::FullRebuild => plan.mode = 0,
            ContribNodeStrategy::AppendMerge { added_indices } => {
                plan.mode = 1;
                plan.nadded = added_indices.len() as c_int;
                for (i, &idx) in added_indices.iter().enumerate() {
                    plan.added[i] = idx as c_int;
                }
            }
            ContribNodeStrategy::RetractPatch {
                retired_prior_indices,
                added_indices,
            } => {
                plan.mode = 2;
                plan.nretired = retired_prior_indices.len() as c_int;
                plan.nadded = added_indices.len() as c_int;
                for (i, &idx) in retired_prior_indices.iter().enumerate() {
                    plan.retired[i] = idx as c_int;
                }
                for (i, &idx) in added_indices.iter().enumerate() {
                    plan.added[i] = idx as c_int;
                }
            }
        }
        // SAFETY: `out_plan` is writable.
        unsafe {
            *out_plan = plan;
        }
        Ok(())
    })
}

/// Partitions current contrib nodes into fence-aligned buckets for one tree level.
///
/// # Safety
/// Input arrays cover `ncur`/`nprev` items; `out_buckets` covers `cap` items.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_contrib_plan_buckets(
    cur_lo: *const u64,
    cur_hi: *const u64,
    ncur: c_int,
    prev_hi: *const u64,
    nprev: c_int,
    has_prev_root_at_lvl: bool,
    out_buckets: *mut SiftContribBucketC,
    cap: c_int,
    out_nbuckets: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nc = ncur.max(0) as usize;
        let np = nprev.max(0) as usize;
        // SAFETY: `cur_lo`/`cur_hi` cover `nc`; `prev_hi` covers `np`.
        let buckets = unsafe {
            let bounds: Vec<(u64, u64)> = opt_slice(cur_lo, nc)
                .iter()
                .copied()
                .zip(opt_slice(cur_hi, nc).iter().copied())
                .collect();
            let ph = opt_slice(prev_hi, np);
            plan_contrib_level_buckets(&bounds, ph, has_prev_root_at_lvl)
        };
        let n = buckets.len().min(cap.max(0) as usize);
        // SAFETY: `out_buckets` covers `n` items; `out_nbuckets` is writable.
        unsafe {
            let dst = opt_slice_mut(out_buckets, n);
            for (d, b) in dst.iter_mut().zip(buckets.iter().take(n)) {
                *d = SiftContribBucketC {
                    start: b.start as c_int,
                    len: b.len as c_int,
                    prev_idx: b.prev_idx,
                };
            }
            *out_nbuckets = n as c_int;
        }
        Ok(())
    })
}

/// Checks bucket match, record mergeability, and node build budget in safe Rust.
///
/// # Safety
/// All non-null pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_contrib_prev_matches(
    prev_nchildren: u32,
    prev_lo: u64,
    prev_hi: u64,
    prev_chash: u64,
    src_gens: *const u64,
    derived_gens: *const u64,
    n: c_int,
    cur_lo: u64,
    cur_hi: u64,
    out_match: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = n.max(0) as usize;
        // SAFETY: `src_gens` and `derived_gens` cover `nu` items.
        let pairs: Vec<(u64, u64)> = unsafe {
            opt_slice(src_gens, nu)
                .iter()
                .copied()
                .zip(opt_slice(derived_gens, nu).iter().copied())
                .collect()
        };
        // SAFETY: `out_match` is writable.
        unsafe {
            *out_match = prev_node_matches_bucket(
                prev_nchildren,
                prev_lo,
                prev_hi,
                prev_chash,
                &pairs,
                cur_lo,
                cur_hi,
            );
        }
        Ok(())
    })
}

/// Evaluates `sift_preagg_record_mergeable` and contrib budget check.
///
/// # Safety
/// `child_nbytes` covers `n` items; `out_ok` and `err` are valid.
pub unsafe extern "C" fn sift_rs_preagg_contrib_budget_ok(
    budget: u64,
    child_nbytes: *const u64,
    n: c_int,
    fixed_per_child: u64,
    blcksz: u64,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = n.max(0) as usize;
        // SAFETY: `child_nbytes` covers `nu` items; `out_ok` is writable.
        unsafe {
            let sl = opt_slice(child_nbytes, nu);
            *out_ok = contrib_node_within_budget(budget, nu, sl, fixed_per_child, blcksz);
        }
        Ok(())
    })
}

/// Evaluates `sift_preagg_record_mergeable` in safe Rust.
///
/// # Safety
/// `out_ok` and `err` must be valid.
pub unsafe extern "C" fn sift_rs_preagg_record_mergeable(
    derived_gen: u64,
    flags: u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_ok` is writable.
        unsafe {
            *out_ok = record_mergeable(derived_gen, flags);
        }
        Ok(())
    })
}

/// Upgrades a legacy `SEC_PREAGG_CD_STAMPS` buffer into a host-allocated `SiftGranuleStateSec`.
///
/// # Safety
/// `raw[..raw_len]`, `out_sec`, `out_ok`, `err` must be valid.
pub unsafe extern "C" fn sift_rs_preagg_cd_upgrade_legacy(
    raw: *const u8,
    raw_len: u64,
    out_sec: *mut *mut c_void,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let slice = if raw.is_null() || raw_len == 0 {
            &[][..]
        } else {
            // SAFETY: `raw` covers `raw_len` readable bytes.
            unsafe { opt_slice(raw, raw_len as usize) }
        };
        let decoded = decode_legacy_cd_sec(slice);
        // SAFETY: active PG MemoryContext; `out_sec` and `out_ok` are writable.
        unsafe {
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
    })
}

/// Builds `SiftGranuleState` entries for `sift_preagg_cd_serialize`.
///
/// # Safety
/// Optional `digests`/`dv_ndead` cover `ng` elements; `out_entries` covers `ng` elements.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_cd_build_entries(
    digests: *const SiftPreaggCdDigestC,
    dv_ndead: *const u32,
    dv_gen: u64,
    dv_settled: bool,
    ng: u32,
    out_entries: *mut SiftGranuleStateC,
    out_count: *mut u32,
    out_has_delta: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ngu = ng as usize;
        // SAFETY: optional inputs cover `ngu` items.
        let (dig_opt, dv_opt): (Option<Vec<CdDigest>>, Option<&[u32]>) = unsafe {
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
        // SAFETY: `out_entries`, `out_count`, `out_has_delta` are writable.
        unsafe {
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
            if !out_has_delta.is_null() {
                *out_has_delta = has_delta;
            }
        }
        Ok(())
    })
}

/// Evaluates `cd_folded_header_check` (`-1` = proceed to granule loop, `0` = false, `1` = true).
///
/// # Safety
/// `out_verdict` and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_cd_folded_header_check(
    payload_id: u64,
    rec_flags: u32,
    rec_is_slice: bool,
    logical_start: u32,
    range_len: u32,
    start_g: u32,
    span: u32,
    rec_dv_gen: u64,
    rec_ndead: u32,
    src_dv_gen: u64,
    src_ndead: u32,
    relevant_fold: bool,
    dv_aligned: bool,
    has_folded_gs: bool,
    out_verdict: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let v = cd_folded_header_check(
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
        );
        // SAFETY: `out_verdict` is writable.
        unsafe {
            *out_verdict = match v {
                Some(true) => 1,
                Some(false) => 0,
                None => -1,
            };
        }
        Ok(())
    })
}

/// Evaluates `cd_folded_gran_matches`.
///
/// # Safety
/// `out_ok` and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_cd_folded_gran_matches(
    f_has: bool,
    f_flags: u16,
    f_delta_cut: u64,
    fh0: u64,
    fh1: u64,
    a_has: bool,
    a_flags: u16,
    a_delta_cut: u64,
    ah0: u64,
    ah1: u64,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_ok` is writable.
        unsafe {
            *out_ok = cd_folded_gran_matches(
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
            );
        }
        Ok(())
    })
}

/// Compares a `SiftPartDict` against a `SiftDictEnc` (`same_dictionary` in `cd_stamp.c`).
///
/// # Safety
/// `stored` and `base` may be null; if non-null must be valid.
pub unsafe extern "C" fn sift_rs_preagg_same_dictionary(
    stored: *const SiftPartDictC,
    base: *const SiftDictEnc,
    out_same: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if stored.is_null() || base.is_null() {
            // SAFETY: `out_same` is writable.
            unsafe {
                *out_same = stored.is_null() && base.is_null();
            }
            return Ok(());
        }
        // SAFETY: both `stored` and `base` are non-null and valid.
        let same = unsafe {
            let s = &*stored;
            let b = &*base;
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
        // SAFETY: `out_same` is writable.
        unsafe {
            *out_same = same;
        }
        Ok(())
    })
}

/// Checks whether sorted `old_rows[..nold]` is a subset of sorted `cur_rows[..ncur]`.
///
/// # Safety
/// Slices cover `nold` and `ncur` items; `out_ok` and `err` are valid.
pub unsafe extern "C" fn sift_rs_preagg_sorted_u16_subset(
    old_rows: *const u16,
    nold: c_int,
    cur_rows: *const u16,
    ncur: c_int,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `old_rows` and `cur_rows` cover `nold` and `ncur` elements.
        unsafe {
            let a = opt_slice(old_rows, nold.max(0) as usize);
            let b = opt_slice(cur_rows, ncur.max(0) as usize);
            *out_ok = sorted_u16_subset(a, b);
        }
        Ok(())
    })
}

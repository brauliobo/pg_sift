//! Batched range reader (`sift_tier_remote_read_ranges`) split from `tier_remote.rs`.

use crate::r3_f2_pc_ffi::tier_cache_api::sift_tier_cache_forget;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_tier::crypto::crc32c_extend;
use sift_f2_tier::wire::SIFT_TIER_MAX_RUN_BYTES;
use sift_host::SiftError;

use crate::f2_storage::tier::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_CORRUPT, SIFT_TIER_OK, SiftTierErrC, write_tier_err,
};
use crate::f2_storage::tier_obj::SiftTierPartRefC;
use crate::ffi_guard;

use super::preagg_v2_wire::range_within;
use super::tier_io::CTierBackend;
use super::tier_prefetch::CTierVia;
use super::tier_remote::{
    range_verified_resident, remote_read_impl, sift_r3_pf_read_try, sift_tier_cache_slot_gen,
    sift_tier_cache_stage_abort, sift_tier_cache_stage_commit, sift_tier_ranges_cover,
};
use super::tier_upload::{
    CByteRange, CTierReadReq, CTierReadStage, CTierRemote, cstr_str, stream_base,
};

const SIFT_TIER_FETCH_BATCH: usize = 8;

use super::tier_policy_ffi::op_dispatch::sift_r3_cache_read_batch_staged_try;

fn verify_batch(
    via: &CTierVia,
    r: &mut CTierRemote,
    reqs: &[CByteRange],
    dst: *mut u8,
    spans: &[(u32, u32)],
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let base = stream_base(r);
    let mut bufs: Vec<Vec<u8>> = Vec::with_capacity(spans.len());
    let mut reads = [CTierReadReq {
        off: 0,
        len: 0,
        dst: ptr::null_mut(),
    }; SIFT_TIER_FETCH_BATCH];
    for (i, &(f, l)) in spans.iter().enumerate() {
        // SAFETY: `f <= l < r.hdr.nranges`.
        let (rf, rl) = unsafe { (*r.ranges.add(f as usize), *r.ranges.add(l as usize)) };
        let len = rl.off + u64::from(rl.len) - rf.off;
        bufs.push(vec![0u8; len as usize]);
        reads[i] = CTierReadReq {
            off: base + rf.off,
            len,
            dst: bufs[i].as_mut_ptr().cast(),
        };
    }
    let mut stage = CTierReadStage::default();
    let mut rc = SIFT_TIER_OK;
    crate::guard::host_try(|eb| {
        // SAFETY: wraps `sift_tier_cache_read_batch_staged` in `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_cache_read_batch_staged_try(
                via.cache,
                via.be,
                r.key.as_ptr(),
                &r.ref_data,
                reads.as_ptr(),
                spans.len() as c_int,
                &mut stage,
                tier_err,
                &mut rc,
                eb,
            )
        }
    })?;
    for (i, &(f, l)) in spans.iter().enumerate() {
        let off = reads[i].off - base;
        for j in f..=l {
            if rc != SIFT_TIER_OK {
                break;
            }
            // SAFETY: `j < r.hdr.nranges`.
            let g = unsafe { *r.ranges.add(j as usize) };
            let rel_o = (g.off - off) as usize;
            if (stage.had_miss || !range_verified_resident(via, r, j))
                && crc32c_extend(0, &bufs[i][rel_o..(rel_o + g.len as usize)]) != g.crc32c
            {
                let ks = cstr_str(r.key.as_ptr());
                // SAFETY: `tier_err` is null or writable.
                rc = unsafe {
                    write_tier_err(
                        tier_err,
                        SIFT_TIER_E_CORRUPT,
                        &format!("range {j} of object {ks} has the wrong checksum"),
                    )
                };
            }
        }
    }
    if rc == SIFT_TIER_OK {
        // SAFETY: non-throwing commit.
        unsafe {
            sift_tier_cache_stage_commit(
                via.cache.cast(),
                (&raw const r.ref_data).cast(),
                &mut stage,
            )
        };
        for (i, &(f, l)) in spans.iter().enumerate() {
            let off = reads[i].off - base;
            if !r.verified_gen.is_null() {
                for j in f..=l {
                    // SAFETY: `j < r.hdr.nranges`.
                    unsafe {
                        let g = *r.ranges.add(j as usize);
                        let sg = sift_tier_cache_slot_gen(
                            via.cache.cast(),
                            (&raw const r.ref_data).cast(),
                            base + g.off,
                            u64::from(g.len),
                        );
                        r.verified_gen.add(j as usize).write(sg);
                    }
                }
            }
            for req in reqs {
                let a = off.max(req.off);
                let z = (off + reads[i].len).min(req.off + u64::from(req.len));
                if a < z {
                    // SAFETY: destination offset lies inside caller's `dst`.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            bufs[i].as_ptr().add((a - off) as usize),
                            dst.add(req.dst_off as usize + (a - req.off) as usize),
                            (z - a) as usize,
                        );
                    }
                }
            }
        }
    } else {
        // SAFETY: non-throwing abort + forget.
        unsafe {
            sift_tier_cache_stage_abort(
                via.cache.cast(),
                (&raw const r.ref_data).cast(),
                &mut stage,
                0,
                0,
            );
            for rd in reads.iter().take(spans.len()) {
                sift_tier_cache_forget(
                    via.cache.cast(),
                    (&raw const r.ref_data).cast(),
                    rd.off,
                    rd.len,
                );
            }
        }
    }
    Ok(rc)
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_tier_remote_read_ranges`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_tier_remote_read_ranges(
    via: *const CTierVia,
    r: *mut CTierRemote,
    reqs: *const CByteRange,
    nreqs: c_int,
    dst: *mut c_char,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `rc_out` is writable.
        unsafe { rc_out.write(SIFT_TIER_OK) };
        if nreqs <= 0 {
            return Ok(());
        }
        // SAFETY: `via`, `r`, and `reqs[..nreqs]` are valid.
        let (v, rem, all_reqs) =
            unsafe { (&*via, &mut *r, slice::from_raw_parts(reqs, nreqs as usize)) };
        let dst_u8 = dst.cast::<u8>();
        if all_reqs.len() == 1 {
            let q = all_reqs[0];
            // SAFETY: `q.dst_off` lies inside caller's `dst`.
            let rc = remote_read_impl(
                v,
                rem,
                q.off,
                u64::from(q.len),
                unsafe { dst_u8.add(q.dst_off as usize) },
                tier_err,
            )?;
            // SAFETY: `rc_out` is writable.
            unsafe { rc_out.write(rc) };
            return Ok(());
        }
        let stream_len = rem.hdr.stream_len;
        let rem_key = rem.key;
        let check_q_range = |off: u64, len: u32| -> bool {
            if range_within(off, u64::from(len), stream_len) {
                return true;
            }
            let ks = cstr_str(rem_key.as_ptr());
            // SAFETY: `tier_err` and `rc_out` are valid.
            unsafe {
                rc_out.write(write_tier_err(
                    tier_err,
                    SIFT_TIER_E_ARG,
                    &format!("a read is outside the stream of object {ks}"),
                ));
            }
            false
        };
        if !rem.pf.is_null() {
            let mut all_handled = true;
            for q in all_reqs {
                if q.len == 0 {
                    continue;
                }
                if !check_q_range(q.off, q.len) {
                    return Ok(());
                }
                let mut handled = false;
                let mut pst = SIFT_TIER_OK;
                crate::guard::host_try(|eb| {
                    // SAFETY: wraps `sift_tier_pf_read` in `SIFT_HOST_TRY`.
                    unsafe {
                        sift_r3_pf_read_try(
                            rem.pf.cast(),
                            q.off,
                            u64::from(q.len),
                            dst_u8.add(q.dst_off as usize).cast(),
                            &mut handled,
                            tier_err,
                            &mut pst,
                            eb,
                        )
                    }
                })?;
                if handled && pst != SIFT_TIER_OK {
                    // SAFETY: `rc_out` is writable.
                    unsafe { rc_out.write(pst) };
                    return Ok(());
                }
                if !handled {
                    all_handled = false;
                    break;
                }
            }
            if all_handled {
                return Ok(());
            }
        }
        if rem.index_levels > 0 {
            for q in all_reqs {
                // SAFETY: `q.dst_off` lies inside caller's `dst`.
                let rc = remote_read_impl(
                    v,
                    rem,
                    q.off,
                    u64::from(q.len),
                    unsafe { dst_u8.add(q.dst_off as usize) },
                    tier_err,
                )?;
                if rc != SIFT_TIER_OK {
                    // SAFETY: `rc_out` is writable.
                    unsafe { rc_out.write(rc) };
                    return Ok(());
                }
            }
            return Ok(());
        }

        let mut pos = 0usize;
        while pos < all_reqs.len() {
            let chunk = &all_reqs[pos..(pos + 64).min(all_reqs.len())];
            let mut covers: Vec<(u32, u32)> = Vec::with_capacity(chunk.len());
            for q in chunk {
                if q.len == 0 {
                    continue;
                }
                if !check_q_range(q.off, q.len) {
                    return Ok(());
                }
                let mut first = 0u32;
                // SAFETY: pure Rust helper.
                let nr = unsafe {
                    sift_tier_ranges_cover(
                        rem.ranges.cast(),
                        rem.hdr.nranges,
                        q.off,
                        u64::from(q.len),
                        &mut first,
                    )
                };
                let mut end = q.off;
                for j in first..(first + nr) {
                    // SAFETY: `j < rem.hdr.nranges`.
                    let g = unsafe { *rem.ranges.add(j as usize) };
                    if g.off > end {
                        break;
                    }
                    end = g.off + u64::from(g.len);
                }
                if end < q.off + u64::from(q.len) {
                    let ks = cstr_str(rem.key.as_ptr());
                    // SAFETY: `tier_err` and `rc_out` are valid.
                    unsafe {
                        rc_out.write(write_tier_err(
                            tier_err,
                            SIFT_TIER_E_CORRUPT,
                            &format!("a read of object {ks} has bytes without a checksum"),
                        ));
                    }
                    return Ok(());
                }
                covers.push((first, first + nr - 1));
            }
            covers.sort_unstable_by_key(|&(f, _)| f);
            let mut spans: Vec<(u32, u32)> = Vec::with_capacity(SIFT_TIER_FETCH_BATCH);
            let mut next = 0u32;
            let mut bytes = 0u64;
            for &(cf, cl) in &covers {
                for j in next.max(cf)..=cl {
                    // SAFETY: `j < rem.hdr.nranges`.
                    let g = unsafe { *rem.ranges.add(j as usize) };
                    let contiguous = !spans.is_empty() && next == j && {
                        // SAFETY: `j >= 1` when `!spans.is_empty() && next == j`.
                        let prev = unsafe { *rem.ranges.add((j - 1) as usize) };
                        prev.off + u64::from(prev.len) == g.off
                    };
                    let mut join = contiguous;
                    if bytes + u64::from(g.len) > u64::from(SIFT_TIER_MAX_RUN_BYTES)
                        || (!join && spans.len() == SIFT_TIER_FETCH_BATCH)
                    {
                        let rc = verify_batch(v, rem, chunk, dst_u8, &spans, tier_err)?;
                        if rc != SIFT_TIER_OK {
                            // SAFETY: `rc_out` is writable.
                            unsafe { rc_out.write(rc) };
                            return Ok(());
                        }
                        spans.clear();
                        bytes = 0;
                        join = false;
                    }
                    if join {
                        if let Some(last) = spans.last_mut() {
                            last.1 = j;
                        }
                    } else {
                        spans.push((j, j));
                    }
                    bytes += u64::from(g.len);
                    next = j + 1;
                }
            }
            if !spans.is_empty() {
                let rc = verify_batch(v, rem, chunk, dst_u8, &spans, tier_err)?;
                if rc != SIFT_TIER_OK {
                    // SAFETY: `rc_out` is writable.
                    unsafe { rc_out.write(rc) };
                    return Ok(());
                }
            }
            pos += chunk.len();
        }
        Ok(())
    })
}

//! Coalesced batch read and prime C-ABI shims split from `tier_cache_io_ffi.rs`.

use core::ffi::{CStr, c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_tier::cache::{TierReadReq, chunk_bytes_of, next_covered_chunk};
use sift_f2_tier::cache_engine::{
    BatchGetRange, CHUNK_TRAILER_LEN, copy_slice_into, prime_target_chunk, try_append_batch_get,
};
use sift_f2_tier::crypto::crc32c_extend;
use sift_f2_tier::wire::{SIFT_TIER_MAX_RUN_BYTES, SIFT_TIER_OBJ_V2, TierRefTail};

use crate::f2::storage::tier::core::{SIFT_TIER_E_ARG, SIFT_TIER_OK, SiftTierErrC, write_tier_err};
use crate::f2::storage::tier::obj::SiftTierPartRefC;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use crate::f2::storage::tier::cache::{
    CSiftTierCache, PHASE_NEXT_CHUNK, PHASE_READ_BATCH, PHASE_SCATTER_CHUNK, check_interrupts,
    drop_entry, evict_for_quota, host_mut, record_fetched, sift_tier_phase_visit, sync_stats,
};
use crate::f2::storage::tier::cache_io::{
    be_get, be_get_batch, ensure_chunk_fd, lookup_chunk, serve_hit, sift_r3_be_has_get_batch,
    stage_push, store_chunk,
};
use crate::f2::storage::tier::io::{CTierBackend, CTierRangeGet};
use crate::f2::storage::tier::upload::{CTierReadReq, CTierReadStage};

/// Coalesced batch read through the local cache (staged when `stage != NULL`).
///
/// # Safety
/// All pointers must be valid per `sift_tier_cache_read_batch_staged` contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_tier_cache_read_batch(
    c: *mut CSiftTierCache,
    be: *mut CTierBackend,
    key: *const c_char,
    ref_p: *const SiftTierPartRefC,
    reqs: *const CTierReadReq,
    nreqs: c_int,
    stage: *mut CTierReadStage,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: phase visit counter + `rc_out` write.
        unsafe {
            sift_tier_phase_visit(PHASE_READ_BATCH);
            rc_out.write(SIFT_TIER_OK);
        }
        // SAFETY: `c` and `ref_p` are valid.
        let (cache, host, r) = unsafe { (&mut *c, host_mut(c), &*ref_p) };
        // SAFETY: `reqs` holds `nreqs` readable entries.
        let creqs = unsafe { opt_slice(reqs, nreqs.max(0) as usize) };
        let treqs: Vec<TierReadReq> = creqs
            .iter()
            .map(|q| TierReadReq {
                off: q.off,
                len: q.len,
            })
            .collect();
        for q in &treqs {
            if q.len > 0 && (q.off > r.byte_len || q.len > r.byte_len - q.off) {
                let ks = if key.is_null() {
                    ""
                } else {
                    // SAFETY: `key` is a valid C string.
                    unsafe { CStr::from_ptr(key) }.to_str().unwrap_or("")
                };
                // SAFETY: `tier_err` and `rc_out` are writable.
                unsafe {
                    let _ = write_tier_err(
                        tier_err,
                        SIFT_TIER_E_ARG,
                        &format!("a read is outside object {ks}"),
                    );
                    rc_out.write(SIFT_TIER_E_ARG);
                }
                return Ok(());
            }
        }
        let scatter = |chunk_bytes: u32, idx: u32, piece: &[u8]| {
            // SAFETY: phase visit counter.
            unsafe { sift_tier_phase_visit(PHASE_SCATTER_CHUNK) };
            for q in creqs {
                if q.len > 0 && !q.dst.is_null() {
                    // SAFETY: `q.dst` holds `q.len` writable bytes.
                    let dst = unsafe { opt_slice_mut(q.dst.cast::<u8>(), q.len as usize) };
                    copy_slice_into(chunk_bytes, q.off, dst, idx, piece);
                }
            }
        };
        let next_c = |chunk_bytes: u32, at: u64| -> Option<u64> {
            // SAFETY: phase visit counter.
            unsafe { sift_tier_phase_visit(PHASE_NEXT_CHUNK) };
            let nxt = next_covered_chunk(&treqs, chunk_bytes, at);
            (nxt != u64::MAX).then_some(nxt)
        };

        let hi = r.obj_hash[0];
        let lo = r.obj_hash[1];
        let cb = cache.chunk_bytes;
        let cb64 = u64::from(cb);
        let mut scratch = Vec::new();
        let mut hit_buf = Vec::new();
        let mut rc = SIFT_TIER_OK;
        let mut at = next_c(cb, 0);
        // SAFETY: non-throwing check for `be->ops->get_batch`.
        let has_batch = unsafe { sift_r3_be_has_get_batch(be) };

        while at.is_some() && rc == SIFT_TIER_OK {
            let mut plans: Vec<BatchGetRange> = Vec::new();
            let mut batch_bytes = 0u64;
            while let Some(cidx) = at {
                check_interrupts()?;
                let cidx32 = cidx as u32;
                let off = cidx * cb64;
                let clen = chunk_bytes_of(cb, r.byte_len, cidx32);
                if lookup_chunk(cache, host, hi, lo, r.byte_len, cidx32)? {
                    hit_buf.resize(clen as usize, 0);
                    if serve_hit(
                        cache,
                        host,
                        (hi, lo, cidx32),
                        0,
                        &mut hit_buf[..clen as usize],
                        &mut scratch,
                    )? {
                        scatter(cb, cidx32, &hit_buf[..clen as usize]);
                        at = next_c(cb, cidx + 1);
                        continue;
                    }
                    drop_entry(cache, host, (hi, lo, cidx32));
                }
                let Some(added) = try_append_batch_get(&mut plans, cb, off, clen, batch_bytes)
                else {
                    break;
                };
                batch_bytes += added;
                at = next_c(cb, cidx + 1);
            }
            if plans.is_empty() {
                break;
            }
            let mut bufs: Vec<Vec<u8>> = plans.iter().map(|p| vec![0u8; p.len as usize]).collect();
            if plans.len() > 1 && has_batch {
                let cgets: Vec<CTierRangeGet> = plans
                    .iter()
                    .zip(bufs.iter_mut())
                    .map(|(p, b)| CTierRangeGet {
                        key,
                        off: p.off,
                        len: p.len,
                        dst: b.as_mut_ptr().cast::<c_void>(),
                    })
                    .collect();
                rc = be_get_batch(be, &cgets, tier_err)?;
                if rc == SIFT_TIER_OK {
                    host.engine.stats.coalesced_batches =
                        host.engine.stats.coalesced_batches.wrapping_add(1);
                }
            } else {
                for (p, b) in plans.iter().zip(bufs.iter_mut()) {
                    if rc != SIFT_TIER_OK {
                        break;
                    }
                    rc = be_get(be, key, p.off, b, tier_err)?;
                }
            }
            if rc == SIFT_TIER_OK {
                for (p, b) in plans.iter().zip(bufs.iter()) {
                    let mut pos = 0u64;
                    while pos < p.len {
                        let idx = ((p.off + pos) / cb64) as u32;
                        let clen = chunk_bytes_of(cb, r.byte_len, idx) as usize;
                        let piece = &b[pos as usize..pos as usize + clen];
                        scatter(cb, idx, piece);
                        host.engine.stats.misses = host.engine.stats.misses.wrapping_add(1);
                        if !stage.is_null() {
                            // SAFETY: `stage` is valid.
                            unsafe { stage_push(stage, idx, piece) };
                        } else if host.engine.find((hi, lo, idx)).is_none()
                            && store_chunk(cache, host, (hi, lo, idx), piece)?
                            && !cache.persistent
                            && next_c(cb, u64::from(idx)) == Some(u64::from(idx))
                        {
                            let _ = ensure_chunk_fd(cache, host, (hi, lo, idx), &mut scratch);
                        }
                        pos += cb64;
                    }
                }
                host.engine.stats.fetches =
                    host.engine.stats.fetches.wrapping_add(plans.len() as u64);
                host.engine.stats.fetched_bytes =
                    host.engine.stats.fetched_bytes.wrapping_add(batch_bytes);
                sync_stats(cache, &host.engine);
                if stage.is_null() {
                    record_fetched(cache, host, batch_bytes)?;
                }
            }
        }
        // SAFETY: `rc_out` is writable.
        unsafe { rc_out.write(rc) };
        Ok(())
    })
}

/// Primes the root/header chunks of `refs[0..n)` into the local cache.
///
/// # Safety
/// `c`, `be`, `keys[0..n)`, `refs[0..n)`, `tier_err`, and `rc_out` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_tier_cache_prime(
    c: *mut CSiftTierCache,
    be: *mut CTierBackend,
    keys: *const *const c_char,
    refs: *const SiftTierPartRefC,
    n: c_int,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `rc_out` is writable.
        unsafe { rc_out.write(SIFT_TIER_OK) };
        // SAFETY: non-throwing backend capability check.
        if !unsafe { sift_r3_be_has_get_batch(be) } {
            return Ok(());
        }
        // SAFETY: `c` is valid.
        let (cache, host) = unsafe { (&mut *c, host_mut(c)) };
        let count_in = n.max(0) as usize;
        // SAFETY: `keys` holds `count_in` readable pointers.
        let kslice = unsafe { opt_slice(keys, count_in) };
        // SAFETY: `refs` holds `count_in` readable entries.
        let rslice = unsafe { opt_slice(refs, count_in) };

        let mut items: Vec<(usize, u32, u64, u32)> = Vec::new();
        let mut total_bytes = 0u64;
        for (i, r) in rslice.iter().enumerate() {
            let is_v2 = (r.flags & SIFT_TIER_OBJ_V2) != 0;
            let (root_off, root_len) = match r.to_wire().tail {
                TierRefTail::V2(v2) => (v2.root_off, v2.root_len),
                _ => (0, 0),
            };
            let Some((first, clen)) =
                prime_target_chunk(cache.chunk_bytes, is_v2, root_off, root_len, r.byte_len)
            else {
                continue;
            };
            if !lookup_chunk(cache, host, r.obj_hash[0], r.obj_hash[1], r.byte_len, first)? {
                items.push((
                    i,
                    first,
                    u64::from(first) * u64::from(cache.chunk_bytes),
                    clen,
                ));
                total_bytes = total_bytes.saturating_add(u64::from(clen));
            }
        }
        let count = items.len();
        if count == 0
            || total_bytes > u64::from(SIFT_TIER_MAX_RUN_BYTES)
            || total_bytes.saturating_add((count as u64) * CHUNK_TRAILER_LEN) > cache.budget
        {
            return Ok(());
        }
        evict_for_quota(
            cache,
            host,
            total_bytes.saturating_add((count as u64) * CHUNK_TRAILER_LEN),
            true,
        )?;
        let mut bufs: Vec<Vec<u8>> = items
            .iter()
            .map(|&(_, _, _, len)| vec![0u8; len as usize])
            .collect();
        let rc = if count == 1 {
            be_get(be, kslice[items[0].0], items[0].2, &mut bufs[0], tier_err)?
        } else {
            let cgets: Vec<CTierRangeGet> = items
                .iter()
                .zip(bufs.iter_mut())
                .map(|(&(ri, _, off, len), b)| CTierRangeGet {
                    key: kslice[ri],
                    off,
                    len: u64::from(len),
                    dst: b.as_mut_ptr().cast::<c_void>(),
                })
                .collect();
            be_get_batch(be, &cgets, tier_err)?
        };
        if rc == SIFT_TIER_OK {
            for (&(ri, idx, off, _), b) in items.iter().zip(bufs.iter()) {
                let r = &rslice[ri];
                let mut ok = true;
                if (r.flags & SIFT_TIER_OBJ_V2) != 0
                    && let TierRefTail::V2(v2) = r.to_wire().tail
                {
                    let rel = v2.root_off.saturating_sub(off) as usize;
                    let rlen = v2.root_len as usize;
                    if rel + rlen <= b.len() {
                        ok = crc32c_extend(0, &b[rel..rel + rlen]) == v2.root_crc32c;
                    }
                }
                if ok {
                    let _ = store_chunk(cache, host, (r.obj_hash[0], r.obj_hash[1], idx), b)?;
                }
            }
            host.engine.stats.misses = host.engine.stats.misses.wrapping_add(count as u64);
            host.engine.stats.fetches = host.engine.stats.fetches.wrapping_add(count as u64);
            host.engine.stats.fetched_bytes =
                host.engine.stats.fetched_bytes.wrapping_add(total_bytes);
            sync_stats(cache, &host.engine);
            record_fetched(cache, host, total_bytes)?;
        }
        // SAFETY: `rc_out` is writable.
        unsafe { rc_out.write(rc) };
        Ok(())
    })
}

use crate::f2::storage::abi::SIFT_TIER_FETCH_BATCH;
use crate::f2::storage::abi::sift_f2st_phase_visit;
use crate::f2::storage::preagg::v2_wire::range_within;
use crate::f2::storage::tier::cache::{Via, settle};
use crate::f2::storage::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_CORRUPT, SIFT_TIER_OK, SiftTierErrC, write_tier_err,
};
use crate::f2::storage::tier::prefetch::{CTierVia, sift_rs_tier_pf_read};
use crate::f2::storage::tier::remote::{range_verified_resident, remote_read_impl};
use crate::f2::storage::tier::upload::{CByteRange, CTierRemote, stream_base};
use core::ffi::{c_char, c_int};
use sift_f2_tier::chunk_cache::{ReadReq, ReadStage};
use sift_f2_tier::crypto::crc32c_extend;
use sift_f2_tier::obj::ranges_cover;
use sift_f2_tier::wire::SIFT_TIER_MAX_RUN_BYTES;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
fn verify_batch(
    via: &mut Via<'_>,
    r: &mut CTierRemote,
    reqs: &[CByteRange],
    dst: &mut [u8],
    spans: &[(u32, u32)],
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let (base, obj) = (stream_base(r), r.ref_data.object());
    // SAFETY: both arrays have one element for each range of the header, or are null, and live as long as `r`.
    let (ranges, gens) =
        unsafe { (opt_slice(r.ranges, r.hdr.nranges as usize), opt_slice_mut(r.verified_gen, r.hdr.nranges as usize)) };
    let span_of = |&(first, last): &(u32, u32)| {
        let (f, l) = (ranges[first as usize], ranges[last as usize]);
        (f.off, (l.off + u64::from(l.len) - f.off) as usize)
    };
    let mut bufs: Vec<Vec<u8>> = spans.iter().map(|s| vec![0u8; span_of(s).1]).collect();
    // SAFETY: only counts.
    unsafe { sift_f2st_phase_visit(4) };
    let mut stage = ReadStage::default();
    let mut reads: Vec<_> =
        spans.iter().zip(&mut bufs).map(|(s, dst)| ReadReq { off: base + span_of(s).0, dst }).collect();
    let done = via.cache.read_batch(&mut via.store, r.name(), obj, &mut reads, Some(&mut stage));
    let mut rc = settle(done, tier_err)?;
    if rc == SIFT_TIER_OK {
        let wrong = spans.iter().zip(&bufs).find_map(|(s, buf)| {
            let start = span_of(s).0;
            (s.0..=s.1).find(|&j| {
                let g = ranges[j as usize];
                let at = (g.off - start) as usize;
                (stage.had_miss() || !range_verified_resident(via.cache, r, j as usize))
                    && crc32c_extend(0, &buf[at..at + g.len as usize]) != g.crc32c
            })
        });
        if let Some(j) = wrong {
            let msg = format!("range {j} of object {} has the wrong checksum", r.name());
            rc = write_tier_err(tier_err, SIFT_TIER_E_CORRUPT, &msg);
        }
    }
    if rc != SIFT_TIER_OK {
        for (s, buf) in spans.iter().zip(&bufs) {
            via.cache.forget(obj, base + span_of(s).0, buf.len() as u64);
        }
        return Ok(rc);
    }
    via.cache.commit(obj, stage)?;
    for (s, buf) in spans.iter().zip(&bufs) {
        for j in s.0 as usize..=s.1 as usize {
            if let Some(seen) = gens.get_mut(j) {
                *seen = via.cache.slot_gen(obj, base + ranges[j].off, u64::from(ranges[j].len));
            }
        }
        let off = span_of(s).0;
        for req in reqs {
            let (a, z) = (off.max(req.off), (off + buf.len() as u64).min(req.off + u64::from(req.len)));
            if a < z {
                let to = req.dst_off as usize + (a - req.off) as usize;
                dst[to..to + (z - a) as usize].copy_from_slice(&buf[(a - off) as usize..(z - off) as usize]);
            }
        }
    }
    Ok(rc)
}
/// Where the bytes of a request go.
fn slot_of(q: &CByteRange) -> core::ops::Range<usize> {
    q.dst_off as usize..q.dst_off as usize + q.len as usize
}
pub(crate) unsafe fn sift_rs_tier_remote_read_ranges(
    via: *const CTierVia,
    r: *mut CTierRemote,
    reqs: *const CByteRange,
    nreqs: c_int,
    dst: *mut c_char,
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        if nreqs <= 0 {
            return Ok(SIFT_TIER_OK);
        }
        let (v, rem, all_reqs) = (&*via, &mut *r, opt_slice(reqs, nreqs.max(0) as usize));
        let slots = all_reqs.iter().map(slot_of);
        let dst = opt_slice_mut(dst.cast::<u8>(), slots.map(|s| s.end).max().unwrap_or(0));
        if let [q] = all_reqs {
            return remote_read_impl(v, rem, q.off, &mut dst[slot_of(q)], tier_err);
        }
        let (stream_len, outside_msg) =
            (rem.hdr.stream_len, format!("a read is outside the stream of object {}", rem.name()));
        let outside = |q: &CByteRange| !range_within(q.off, u64::from(q.len), stream_len);
        let refuse_range = |tier_err: &mut SiftTierErrC| write_tier_err(tier_err, SIFT_TIER_E_ARG, &outside_msg);
        if !rem.pf.is_null() {
            let mut all_handled = true;
            for q in all_reqs {
                if q.len == 0 {
                    continue;
                }
                if outside(q) {
                    return Ok(refuse_range(tier_err));
                }
                match sift_rs_tier_pf_read(rem.pf, q.off, &mut dst[slot_of(q)], tier_err)? {
                    Some(SIFT_TIER_OK) => {}
                    Some(rc) => return Ok(rc),
                    None => {
                        all_handled = false;
                        break;
                    }
                }
            }
            if all_handled {
                return Ok(SIFT_TIER_OK);
            }
        }
        if rem.index_levels > 0 {
            for q in all_reqs {
                let rc = remote_read_impl(v, rem, q.off, &mut dst[slot_of(q)], tier_err)?;
                if rc != SIFT_TIER_OK {
                    return Ok(rc);
                }
            }
            return Ok(SIFT_TIER_OK);
        }
        let mut via = Via::open(v)?;
        let rem_ranges = opt_slice(rem.ranges, rem.hdr.nranges as usize);
        for chunk in all_reqs.chunks(64) {
            let mut covers: Vec<(u32, u32)> = Vec::with_capacity(chunk.len());
            for q in chunk {
                if q.len == 0 {
                    continue;
                }
                if outside(q) {
                    return Ok(refuse_range(tier_err));
                }
                let (first, n) = ranges_cover(rem_ranges, q.off, u64::from(q.len));
                let mut end = q.off;
                for &g in &rem_ranges[first..first + n] {
                    if g.off > end {
                        break;
                    }
                    end = g.off + u64::from(g.len);
                }
                if end < q.off + u64::from(q.len) {
                    let ks = rem.name();
                    return Ok(write_tier_err(
                        tier_err,
                        SIFT_TIER_E_CORRUPT,
                        &format!("a read of object {ks} has bytes without a checksum"),
                    ));
                }
                covers.push((first as u32, (first + n - 1) as u32));
            }
            sift_host::sort::sort_unstable_by_key(&mut covers[..], |&(f, _)| f);
            let mut spans: Vec<(u32, u32)> = Vec::with_capacity(SIFT_TIER_FETCH_BATCH);
            let (mut next, mut bytes) = (0u32, 0u64);
            for &(cf, cl) in &covers {
                for j in next.max(cf)..=cl {
                    let g = rem_ranges[j as usize];
                    let contiguous = !spans.is_empty() && next == j && {
                        let prev = rem_ranges[(j - 1) as usize];
                        prev.off + u64::from(prev.len) == g.off
                    };
                    let mut join = contiguous;
                    if bytes + u64::from(g.len) > u64::from(SIFT_TIER_MAX_RUN_BYTES)
                        || (!join && spans.len() == SIFT_TIER_FETCH_BATCH)
                    {
                        let rc = verify_batch(&mut via, rem, chunk, dst, &spans, tier_err)?;
                        if rc != SIFT_TIER_OK {
                            return Ok(rc);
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
                let rc = verify_batch(&mut via, rem, chunk, dst, &spans, tier_err)?;
                if rc != SIFT_TIER_OK {
                    return Ok(rc);
                }
            }
        }
        Ok(SIFT_TIER_OK)
    }
}

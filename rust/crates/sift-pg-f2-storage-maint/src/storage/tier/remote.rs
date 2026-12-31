use crate::c::sift_host_free;
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::preagg::v2_wire::range_within;
use crate::f2::storage::tier::cache::{TierCache, Via, settle};
pub(crate) use crate::f2::storage::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_CORRUPT, SIFT_TIER_E_MISMATCH, SIFT_TIER_OK, SiftTierErrC, write_tier_err,
};
use crate::f2::storage::tier::io::sift_tier_key_ok;
pub(crate) use crate::f2::storage::tier::obj::{SiftRemotePartHeaderC, SiftTierPartRefC};
pub(crate) use crate::f2::storage::tier::obj_parse::sift_tier_obj_parse_v2_idx_block;
use crate::f2::storage::tier::prefetch::{CTierVia, RemoteRange, sift_rs_tier_pf_read, sift_tier_pf_close};
use crate::f2::storage::tier::upload::{
    CTierIdxLeafCache, CTierRemote, RemoteIdxEntry, RemoteRootMeta, header_names_ref, sift_tier_obj_parse_header,
    sift_tier_obj_parse_tail, sift_tier_obj_parse_v2_root, stream_base,
};
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ops::RangeInclusive;
use core::ptr;
use sift_f2_tier::chunk_cache::ReadStage;
use sift_f2_tier::crypto::crc32c_extend;
use sift_f2_tier::obj::ranges_cover;
use sift_f2_tier::wire::{SIFT_REMOTE_V2_ROOT_MAX, SIFT_TIER_MAX_RUN_BYTES, SIFT_TIER_OBJ_V2};
use sift_host::SiftError;
use sift_pg_base::guard::{cstr_or_empty, opt_slice, opt_slice_mut};
/// Reads bytes of the object and hands them to `verify`; only verified bytes stay in the cache.
fn read_verified(
    via: &mut Via<'_>,
    r: &CTierRemote,
    off: u64,
    out: &mut [u8],
    tier_err: &mut SiftTierErrC,
    verify: impl FnOnce(&[u8], &mut SiftTierErrC) -> c_int,
) -> Result<c_int, SiftError> {
    let (obj, mut stage) = (r.ref_data.object(), ReadStage::default());
    let mut rc = settle(via.cache.read(&mut via.store, r.name(), obj, off, out, Some(&mut stage)), tier_err)?;
    if rc == SIFT_TIER_OK {
        rc = verify(out, tier_err);
    }
    if rc == SIFT_TIER_OK {
        via.cache.commit(obj, stage)?;
    } else {
        via.cache.forget(obj, off, out.len() as u64);
    }
    Ok(rc)
}
fn alloc_verified_gen(r: &mut CTierRemote) -> Result<(), SiftError> {
    if r.hdr.nranges > 0 {
        r.verified_gen = pg_alloc_cur((r.hdr.nranges as usize) * 8, true)?.cast::<u64>();
    }
    Ok(())
}
fn remote_load_v2(via: &mut Via<'_>, r: &mut CTierRemote, tier_err: &mut SiftTierErrC) -> Result<c_int, SiftError> {
    let root_off = u64::from_le_bytes(r.ref_data.tail[0..8].try_into().unwrap_or([0; 8]));
    let root_len = u32::from_le_bytes(r.ref_data.tail[8..12].try_into().unwrap_or([0; 4]));
    if root_len == 0
        || root_len > SIFT_REMOTE_V2_ROOT_MAX
        || root_off.saturating_add(u64::from(root_len)) != r.ref_data.byte_len
    {
        return Ok(write_tier_err(
            tier_err,
            SIFT_TIER_E_MISMATCH,
            "the directory names a v2 object with an invalid metadata root",
        ));
    }
    let (mut root, mut rmeta) = (vec![0u8; root_len as usize], RemoteRootMeta::default());
    let (mut hdr, mut image) = (SiftRemotePartHeaderC::default(), ptr::null_mut());
    let (mut ranges, mut root_entries) = (ptr::null_mut::<RemoteRange>(), ptr::null_mut::<RemoteIdxEntry>());
    let rc = read_verified(via, r, root_off, &mut root, tier_err, |root, tier_err| {
        // SAFETY: the parser reads `root_len` bytes of `root` and writes each result to its own local.
        let rc = unsafe {
            sift_tier_obj_parse_v2_root(
                root.as_ptr().cast(),
                root_len,
                &r.ref_data,
                &mut hdr,
                &mut image,
                (&raw mut rmeta).cast(),
                (&raw mut ranges).cast(),
                (&raw mut root_entries).cast(),
                tier_err,
            )
        };
        if rc == SIFT_TIER_OK { header_names_ref(&hdr, &r.ref_data, r.name(), tier_err) } else { rc }
    })?;
    (r.hdr, r.image, r.ranges, r.root_entries) = (hdr, image, ranges, root_entries);
    if rc == SIFT_TIER_OK {
        r.index_levels = rmeta.index_levels;
        r.root_nentries = rmeta.nentries;
        if r.index_levels == 0 {
            alloc_verified_gen(r)?;
        }
    }
    Ok(rc)
}
fn remote_load(via: &mut Via<'_>, r: &mut CTierRemote, tier_err: &mut SiftTierErrC) -> Result<c_int, SiftError> {
    if (r.ref_data.flags & SIFT_TIER_OBJ_V2) != 0 {
        return remote_load_v2(via, r, tier_err);
    }
    let mut first = [0u8; size_of::<SiftRemotePartHeaderC>()];
    let hdr_sz = first.len() as u64;
    if r.ref_data.byte_len < hdr_sz {
        return Ok(write_tier_err(
            tier_err,
            SIFT_TIER_E_MISMATCH,
            "the directory names an object shorter than its header",
        ));
    }
    let mut hdr = SiftRemotePartHeaderC::default();
    let rc = read_verified(via, r, 0, &mut first, tier_err, |first, tier_err| {
        // SAFETY: `first` is as long as a header.
        let rc = unsafe { sift_tier_obj_parse_header(first.as_ptr().cast(), &mut hdr, tier_err) };
        if rc == SIFT_TIER_OK { header_names_ref(&hdr, &r.ref_data, r.name(), tier_err) } else { rc }
    })?;
    r.hdr = hdr;
    if rc != SIFT_TIER_OK {
        return Ok(rc);
    }
    let img_len = r.hdr.header_len as usize;
    r.image = pg_alloc_cur(img_len, true)?;
    // SAFETY: the image was just allocated with this length, and nothing else refers to it.
    let image = unsafe { opt_slice_mut(r.image, img_len) };
    let rc = read_verified(via, r, hdr_sz, image, tier_err, |image, tier_err| {
        if crc32c_extend(0, image) == r.hdr.image_crc32c {
            return SIFT_TIER_OK;
        }
        let msg = format!("the header image of object {} has the wrong checksum", r.name());
        write_tier_err(tier_err, SIFT_TIER_E_CORRUPT, &msg)
    })?;
    if rc != SIFT_TIER_OK {
        return Ok(rc);
    }
    let mut tail = vec![0u8; (r.hdr.total_len - r.hdr.footer_off) as usize];
    let mut ranges = ptr::null_mut::<RemoteRange>();
    let rc = read_verified(via, r, r.hdr.footer_off, &mut tail, tier_err, |tail, tier_err| {
        // SAFETY: `tail` holds the bytes from the footer to the end that the header counts.
        unsafe { sift_tier_obj_parse_tail(&r.hdr, tail.as_ptr().cast(), (&raw mut ranges).cast(), tier_err) }
    })?;
    r.ranges = ranges;
    if rc == SIFT_TIER_OK {
        alloc_verified_gen(r)?;
    }
    Ok(rc)
}
pub(crate) fn range_verified_resident(cache: &TierCache, r: &CTierRemote, i: usize) -> bool {
    // SAFETY: both arrays have one element for each range of the header, or are null.
    let (gens, ranges) =
        unsafe { (opt_slice(r.verified_gen, r.hdr.nranges as usize), opt_slice(r.ranges, r.hdr.nranges as usize)) };
    let (Some(&seen), Some(g)) = (gens.get(i), ranges.get(i)) else { return false };
    seen != 0 && cache.slot_gen(r.ref_data.object(), stream_base(r) + g.off, u64::from(g.len)) == seen
}

/// Reads `dst` at `from` out of the ranges `run`, which hold all of it, and checks each of them.
fn verify_run_ranges(
    via: &mut Via<'_>,
    r: &mut CTierRemote,
    ranges: &[RemoteRange],
    run: RangeInclusive<usize>,
    track_gen: bool,
    from: u64,
    dst: &mut [u8],
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let (first, run) = (*run.start(), &ranges[run]);
    let (start, last) = (run[0].off, run[run.len() - 1]);
    let bytes = (last.end() - start) as usize;
    let base = stream_base(r);
    let verify = |whole: &[u8], tier_err: &mut SiftTierErrC| {
        for (i, g) in (first..).zip(run) {
            let at = (g.off - start) as usize;
            if crc32c_extend(0, &whole[at..at + g.len as usize]) != g.crc32c {
                let msg = format!("range {i} of object {} has the wrong checksum", r.name());
                return write_tier_err(tier_err, SIFT_TIER_E_CORRUPT, &msg);
            }
        }
        SIFT_TIER_OK
    };
    let rc = if from == start && dst.len() == bytes {
        read_verified(via, r, base + start, dst, tier_err, verify)?
    } else {
        let mut whole = vec![0u8; bytes];
        let rc = read_verified(via, r, base + start, &mut whole, tier_err, verify)?;
        if rc == SIFT_TIER_OK {
            let at = (from - start) as usize;
            dst.copy_from_slice(&whole[at..at + dst.len()]);
        }
        rc
    };
    if rc == SIFT_TIER_OK && track_gen {
        // SAFETY: the array has one element for each range of the header, or is null.
        let gens = unsafe { opt_slice_mut(r.verified_gen, r.hdr.nranges as usize) };
        for (seen, g) in gens.iter_mut().skip(first).zip(run) {
            *seen = via.cache.slot_gen(r.ref_data.object(), base + g.off, u64::from(g.len));
        }
    }
    Ok(rc)
}
fn v2_find_leaf(
    via: &mut Via<'_>,
    r: &mut CTierRemote,
    off: u64,
    tier_err: &mut SiftTierErrC,
) -> Result<(c_int, *const RemoteRange, u32), SiftError> {
    unsafe {
        let (mut ents, mut nents) = (r.root_entries as *const RemoteIdxEntry, r.root_nentries);
        let mut owned: *mut RemoteIdxEntry = ptr::null_mut();
        for lvl in (1..=r.index_levels).rev() {
            let es = sift_pg_base::guard::opt_slice(ents, nents as usize);
            let idx = es.partition_point(|e| e.last_end <= off);
            if idx >= es.len() || es[idx].first_off > off {
                sift_pg_base::guard::free_opt(owned);
                let ks = r.name();
                let rc = write_tier_err(
                    tier_err,
                    SIFT_TIER_E_CORRUPT,
                    &format!("bytes at {off} of v2 object {ks} are in no index leaf"),
                );
                return Ok((rc, ptr::null(), 0));
            }
            let target = es[idx];
            if lvl == 1 {
                for slot in &mut r.leaf_cache {
                    if !slot.ranges.is_null() && slot.blk_off == target.blk_off {
                        r.leaf_clock += 1;
                        slot.used = r.leaf_clock;
                        sift_pg_base::guard::free_opt(owned);
                        return Ok((SIFT_TIER_OK, slot.ranges, slot.nranges));
                    }
                }
            }
            let (mut buf, mut nitems, mut items) = (vec![0u8; target.blk_len as usize], 0u32, ptr::null_mut());
            let rc = read_verified(via, r, target.blk_off, &mut buf, tier_err, |buf, tier_err| {
                sift_tier_obj_parse_v2_idx_block(
                    buf.as_ptr().cast(),
                    target.blk_len,
                    lvl - 1,
                    target.blk_crc32c,
                    r.hdr.stream_len,
                    &mut nitems,
                    &mut items,
                    tier_err,
                )
            })?;
            sift_pg_base::guard::free_opt(owned);
            if rc != SIFT_TIER_OK {
                return Ok((rc, ptr::null(), 0));
            }
            if lvl == 1 {
                let mut best_slot = 0usize;
                for i in 1..r.leaf_cache.len() {
                    if r.leaf_cache[i].used < r.leaf_cache[best_slot].used {
                        best_slot = i;
                    }
                }
                if !r.leaf_cache[best_slot].ranges.is_null() {
                    sift_host_free(r.leaf_cache[best_slot].ranges);
                }
                r.leaf_clock += 1;
                r.leaf_cache[best_slot] = CTierIdxLeafCache {
                    blk_off: target.blk_off,
                    nranges: nitems,
                    _pad: 0,
                    ranges: items.cast::<RemoteRange>(),
                    used: r.leaf_clock,
                };
                return Ok((SIFT_TIER_OK, r.leaf_cache[best_slot].ranges, nitems));
            }
            owned = items.cast::<RemoteIdxEntry>();
            ents = owned;
            nents = nitems;
        }
        let rc = write_tier_err(tier_err, SIFT_TIER_E_CORRUPT, "v2 index traversal failed");
        Ok((rc, ptr::null(), 0))
    }
}
fn uncovered(r: &CTierRemote, at: u64, end: u64, tier_err: &mut SiftTierErrC) -> c_int {
    let msg = format!("bytes {at} to {end} of the stream of object {} are in no range with a checksum", r.name());
    write_tier_err(tier_err, SIFT_TIER_E_CORRUPT, &msg)
}
/// The ranges from `first` that one read takes, and where it ends; `None` when they do not hold the byte at `at`.
fn next_run(
    ranges: &[RemoteRange],
    first: usize,
    (at, stop): (u64, u64),
    joins: impl Fn(usize) -> bool,
) -> Option<(usize, u64)> {
    let start = ranges.get(first).filter(|r| r.off <= at && at < stop)?;
    let (mut last, mut end) = (first, start.end());
    for (i, next) in ranges.iter().enumerate().skip(first + 1) {
        if next.off != end || next.end() - start.off > u64::from(SIFT_TIER_MAX_RUN_BYTES) || !joins(i) {
            break;
        }
        (last, end) = (i, next.end());
    }
    Some((last, stop.min(end)))
}
fn read_indexed(
    via: &mut Via<'_>,
    r: &mut CTierRemote,
    off: u64,
    dst: &mut [u8],
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let (mut at, stop) = (off, off + dst.len() as u64);
    while at != stop {
        let (rc, leaf, nleaf) = v2_find_leaf(via, r, at, tier_err)?;
        if rc != SIFT_TIER_OK {
            return Ok(rc);
        }
        // SAFETY: the leaf stays in its slot of the leaf cache until the next leaf is looked up.
        let leaf = unsafe { opt_slice(leaf, nleaf as usize) };
        let (mut i, n) = ranges_cover(leaf, at, stop - at);
        let (leaf, from) = (&leaf[..i + n], at);
        while let Some((last, to)) = next_run(leaf, i, (at, stop), |_| true) {
            let out = &mut dst[(at - off) as usize..(to - off) as usize];
            let rc = verify_run_ranges(via, r, leaf, i..=last, false, at, out, tier_err)?;
            if rc != SIFT_TIER_OK {
                return Ok(rc);
            }
            (at, i) = (to, last + 1);
        }
        if at == from {
            return Ok(uncovered(r, at, stop, tier_err));
        }
    }
    Ok(SIFT_TIER_OK)
}
/// Reads ranges that were verified while they were in the cache; false when one had to be fetched again.
fn read_resident(
    via: &mut Via<'_>,
    r: &mut CTierRemote,
    ranges: RangeInclusive<usize>,
    at: u64,
    out: &mut [u8],
    tier_err: &mut SiftTierErrC,
) -> Result<(c_int, bool), SiftError> {
    let (obj, at, mut stage) = (r.ref_data.object(), stream_base(r) + at, ReadStage::default());
    let rc = settle(via.cache.read(&mut via.store, r.name(), obj, at, out, Some(&mut stage)), tier_err)?;
    if rc != SIFT_TIER_OK || stage.had_miss() {
        via.cache.forget(obj, at, out.len() as u64);
    }
    if rc == SIFT_TIER_OK && stage.had_miss() {
        // SAFETY: the array has one element for each range of the header, or is null.
        let gens = unsafe { opt_slice_mut(r.verified_gen, r.hdr.nranges as usize) };
        gens[ranges].fill(0);
        return Ok((rc, false));
    }
    Ok((rc, true))
}
fn read_ranges(
    via: &mut Via<'_>,
    r: &mut CTierRemote,
    off: u64,
    dst: &mut [u8],
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    // SAFETY: the array has one element for each range of the header, and lives as long as `r`.
    let ranges = unsafe { opt_slice(r.ranges, r.hdr.nranges as usize) };
    let (mut at, stop) = (off, off + dst.len() as u64);
    let (mut i, n) = ranges_cover(ranges, off, stop - off);
    let covered = &ranges[..i + n];
    loop {
        let resident = range_verified_resident(via.cache, r, i);
        let same = |k| range_verified_resident(via.cache, r, k) == resident;
        let Some((last, to)) = next_run(covered, i, (at, stop), same) else { break };
        let out = &mut dst[(at - off) as usize..(to - off) as usize];
        let (mut rc, mut done) = (SIFT_TIER_OK, false);
        if resident {
            (rc, done) = read_resident(via, r, i..=last, at, out, tier_err)?;
        }
        if !done {
            rc = verify_run_ranges(via, r, ranges, i..=last, true, at, out, tier_err)?;
        }
        if rc != SIFT_TIER_OK {
            return Ok(rc);
        }
        (at, i) = (to, last + 1);
    }
    Ok(if at < stop { uncovered(r, at, stop, tier_err) } else { SIFT_TIER_OK })
}
/// # Safety
/// The store and the cache of `via` are open and the ones that `r` was opened with, and nothing else uses them during the call.
pub(crate) unsafe fn remote_read_impl(
    via: &CTierVia,
    r: &mut CTierRemote,
    off: u64,
    dst: &mut [u8],
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let len = dst.len() as u64;
    if !range_within(off, len, r.hdr.stream_len) {
        let msg = format!("the range [{off}, +{len}) is outside the stream of {} bytes", r.hdr.stream_len);
        return Ok(write_tier_err(tier_err, SIFT_TIER_E_ARG, &msg));
    }
    // SAFETY: the prefetcher of `r` is open or null, and done with the store and the cache before `Via` borrows them.
    unsafe {
        if let Some(rc) = sift_rs_tier_pf_read(r.pf, off, dst, tier_err)? {
            return Ok(rc);
        }
        let mut via = Via::open(via)?;
        if r.index_levels > 0 {
            read_indexed(&mut via, r, off, dst, tier_err)
        } else {
            read_ranges(&mut via, r, off, dst, tier_err)
        }
    }
}
pub(crate) unsafe fn sift_tier_remote_close(r: *mut CTierRemote) {
    unsafe {
        let rem = &mut *r;
        if !rem.pf.is_null() {
            sift_tier_pf_close(rem.pf);
        }
        for ptr_free in [rem.image.cast::<u8>(), rem.ranges.cast(), rem.verified_gen.cast(), rem.root_entries.cast()] {
            sift_pg_base::guard::free_opt(ptr_free);
        }
        for slot in &rem.leaf_cache {
            if !slot.ranges.is_null() {
                sift_host_free(slot.ranges);
            }
        }
        sift_host_free(r);
    }
}
pub unsafe fn sift_rs_tier_remote_open(
    via: *const CTierVia,
    key: *const c_char,
    rref: *const SiftTierPartRefC,
    out_r: *mut *mut CTierRemote,
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        out_r.write(ptr::null_mut());
        if !sift_tier_key_ok(key) {
            let ks = cstr_or_empty(key);
            return Ok(write_tier_err(tier_err, SIFT_TIER_E_ARG, &format!("{ks} is not an object name")));
        }
        let raw = pg_alloc_cur(size_of::<CTierRemote>(), true)?.cast::<CTierRemote>();
        let (rem, v, rf) = (&mut *raw, &*via, *rref);
        let kb = cstr_or_empty(key).as_bytes();
        let kn = kb.len().min(rem.key.len() - 1);
        for (dst, &b) in rem.key[..kn].iter_mut().zip(&kb[..kn]) {
            *dst = b as c_char;
        }
        rem.ref_data = rf;
        let rc = match Via::open(v).and_then(|mut via| remote_load(&mut via, rem, tier_err)) {
            Ok(rc) => rc,
            Err(e) => {
                sift_tier_remote_close(raw);
                return Err(e);
            }
        };
        if rc != SIFT_TIER_OK {
            sift_tier_remote_close(raw);
        } else {
            out_r.write(raw);
        }
        Ok(rc)
    }
}

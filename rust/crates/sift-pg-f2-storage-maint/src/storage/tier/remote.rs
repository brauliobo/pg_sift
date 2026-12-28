use crate::c::sift_host_free;
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::preagg::v2_wire::range_within;
pub(crate) use crate::f2::storage::tier::cache_api::{
    sift_tier_cache_slot_gen, sift_tier_cache_stage_abort, sift_tier_cache_stage_commit,
};
pub(crate) use crate::f2::storage::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_CORRUPT, SIFT_TIER_E_MISMATCH, SIFT_TIER_OK, SiftTierErrC,
    write_tier_err,
};
use crate::f2::storage::tier::io::sift_tier_key_ok;
pub(crate) use crate::f2::storage::tier::obj::{SiftRemotePartHeaderC, SiftTierPartRefC};
pub(crate) use crate::f2::storage::tier::obj_parse::{
    SiftTierObjParseV2IdxBlockArgs, sift_tier_obj_parse_v2_idx_block, sift_tier_ranges_cover,
};
use crate::f2::storage::tier::policy::op_dispatch::{
    SiftR3CacheReadStagedTryArgs, sift_r3_cache_read_staged_try,
};
pub(crate) use crate::f2::storage::tier::policy::op_dispatch::{
    SiftR3PfReadTryArgs, sift_r3_pf_read_try,
};
use crate::f2::storage::tier::prefetch::{CRemoteRange, CTierVia, sift_tier_pf_close};
use crate::f2::storage::tier::upload::{
    CRemoteIdxEntry, CRemoteRootMeta, CTierIdxLeafCache, CTierReadStage, CTierRemote,
    SiftTierObjParseV2RootArgs, cstr_str, header_names_ref, sift_tier_obj_parse_header,
    sift_tier_obj_parse_tail, sift_tier_obj_parse_v2_root, stream_base,
};
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::{ptr, slice};
use sift_f2_tier::crypto::crc32c_extend;
use sift_f2_tier::wire::{SIFT_REMOTE_V2_ROOT_MAX, SIFT_TIER_MAX_RUN_BYTES, SIFT_TIER_OBJ_V2};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
fn cache_read_staged(
    via: &CTierVia,
    r: &CTierRemote,
    off: u64,
    len: u64,
    dst: *mut u8,
    stage: &mut CTierReadStage,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    sift_pg_base::guard::host_out(SIFT_TIER_OK, |output, eb| unsafe {
        sift_r3_cache_read_staged_try(SiftR3CacheReadStagedTryArgs {
            cache: via.cache.cast(),
            be: via.be,
            key: r.key.as_ptr(),
            rref: &r.ref_data,
            off,
            len,
            dst: dst.cast(),
            stage,
            tier_err,
            rc_out: output,
            err: eb,
        })
    })
}
fn remote_load_v2(
    via: &CTierVia,
    r: &mut CTierRemote,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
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
        let mut root = vec![0u8; root_len as usize];
        let mut stage = CTierReadStage::default();
        let mut rc = cache_read_staged(
            via,
            r,
            root_off,
            u64::from(root_len),
            root.as_mut_ptr(),
            &mut stage,
            tier_err,
        )?;
        let mut rmeta = CRemoteRootMeta::default();
        if rc == SIFT_TIER_OK {
            rc = sift_tier_obj_parse_v2_root(SiftTierObjParseV2RootArgs {
                buf: root.as_ptr().cast(),
                len: root_len,
                ref_p: (&raw const r.ref_data),
                hdr: &mut r.hdr,
                image: &mut r.image,
                rmeta: (&raw mut rmeta).cast(),
                inline_ranges: (&raw mut r.ranges).cast(),
                root_entries: (&raw mut r.root_entries).cast(),
                err: tier_err,
            });
        }
        if rc == SIFT_TIER_OK {
            let ks = cstr_str(r.key.as_ptr());
            rc = header_names_ref(&r.hdr, &r.ref_data, ks, tier_err);
        }
        if rc == SIFT_TIER_OK {
            sift_tier_cache_stage_commit(via.cache.cast(), (&raw const r.ref_data), &mut stage);
            r.index_levels = rmeta.index_levels;
            r.root_nentries = rmeta.nentries;
            if r.index_levels == 0 && r.hdr.nranges > 0 {
                r.verified_gen = pg_alloc_cur((r.hdr.nranges as usize) * 8, true)?.cast::<u64>();
            }
        } else {
            sift_tier_cache_stage_abort(
                via.cache.cast(),
                (&raw const r.ref_data),
                &mut stage,
                root_off,
                u64::from(root_len),
            );
        }
        Ok(rc)
    }
}
fn remote_load(
    via: &CTierVia,
    r: &mut CTierRemote,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        if (r.ref_data.flags & SIFT_TIER_OBJ_V2) != 0 {
            return remote_load_v2(via, r, tier_err);
        }
        let hdr_sz = size_of::<SiftRemotePartHeaderC>() as u64;
        if r.ref_data.byte_len < hdr_sz {
            return Ok(write_tier_err(
                tier_err,
                SIFT_TIER_E_MISMATCH,
                "the directory names an object shorter than its header",
            ));
        }
        let mut first = [0u8; size_of::<SiftRemotePartHeaderC>()];
        let mut stage = CTierReadStage::default();
        let mut rc =
            cache_read_staged(via, r, 0, hdr_sz, first.as_mut_ptr(), &mut stage, tier_err)?;
        if rc == SIFT_TIER_OK {
            rc = sift_tier_obj_parse_header(first.as_ptr().cast(), &mut r.hdr, tier_err);
        }
        if rc == SIFT_TIER_OK {
            let ks = cstr_str(r.key.as_ptr());
            rc = header_names_ref(&r.hdr, &r.ref_data, ks, tier_err);
        }
        if rc != SIFT_TIER_OK {
            sift_tier_cache_stage_abort(
                via.cache.cast(),
                (&raw const r.ref_data),
                &mut stage,
                0,
                hdr_sz,
            );
            return Ok(rc);
        }
        sift_tier_cache_stage_commit(via.cache.cast(), (&raw const r.ref_data), &mut stage);
        let img_len = u64::from(r.hdr.header_len);
        r.image = pg_alloc_cur(img_len as usize, false)?;
        stage = CTierReadStage::default();
        rc = cache_read_staged(via, r, hdr_sz, img_len, r.image, &mut stage, tier_err)?;
        if rc == SIFT_TIER_OK {
            let img_s = slice::from_raw_parts(r.image, img_len as usize);
            if crc32c_extend(0, img_s) != r.hdr.image_crc32c {
                let ks = cstr_str(r.key.as_ptr());
                rc = write_tier_err(
                    tier_err,
                    SIFT_TIER_E_CORRUPT,
                    &format!("the header image of object {ks} has the wrong checksum"),
                );
            }
        }
        if rc != SIFT_TIER_OK {
            sift_tier_cache_stage_abort(
                via.cache.cast(),
                (&raw const r.ref_data),
                &mut stage,
                hdr_sz,
                img_len,
            );
            return Ok(rc);
        }
        sift_tier_cache_stage_commit(via.cache.cast(), (&raw const r.ref_data), &mut stage);
        let tail_len = r.hdr.total_len - r.hdr.footer_off;
        let mut tail = vec![0u8; tail_len as usize];
        stage = CTierReadStage::default();
        rc = cache_read_staged(
            via,
            r,
            r.hdr.footer_off,
            tail_len,
            tail.as_mut_ptr(),
            &mut stage,
            tier_err,
        )?;
        if rc == SIFT_TIER_OK {
            rc = sift_tier_obj_parse_tail(
                &r.hdr,
                tail.as_ptr().cast(),
                (&raw mut r.ranges).cast(),
                tier_err,
            );
        }
        if rc == SIFT_TIER_OK {
            sift_tier_cache_stage_commit(via.cache.cast(), (&raw const r.ref_data), &mut stage);
            if r.hdr.nranges > 0 {
                r.verified_gen = pg_alloc_cur((r.hdr.nranges as usize) * 8, true)?.cast::<u64>();
            }
        } else {
            sift_tier_cache_stage_abort(
                via.cache.cast(),
                (&raw const r.ref_data),
                &mut stage,
                r.hdr.footer_off,
                tail_len,
            );
        }
        Ok(rc)
    }
}
pub(crate) fn range_verified_resident(via: &CTierVia, r: &CTierRemote, i: u32) -> bool {
    unsafe {
        if r.verified_gen.is_null() {
            return false;
        }
        let vg = *r.verified_gen.add(i as usize);
        if vg == 0 {
            return false;
        }
        let g = *r.ranges.add(i as usize);
        let cur = sift_tier_cache_slot_gen(
            via.cache.cast(),
            (&raw const r.ref_data),
            stream_base(r) + g.off,
            u64::from(g.len),
        );
        cur != 0 && cur == vg
    }
}
struct VerifyRunRangesArgs<'a0, 'a1> {
    via: &'a0 CTierVia,
    r: &'a1 mut CTierRemote,
    ranges: *const CRemoteRange,
    first: u32,
    last: u32,
    track_gen: bool,
    from: u64,
    to: u64,
    dst: *mut u8,
    tier_err: *mut SiftTierErrC,
}
fn verify_run_ranges(
    VerifyRunRangesArgs {
        via,
        r,
        ranges,
        first,
        last,
        track_gen,
        from,
        to,
        dst,
        tier_err,
    }: VerifyRunRangesArgs<'_, '_>,
) -> Result<c_int, SiftError> {
    unsafe {
        let (r_first, r_last) = (*ranges.add(first as usize), *ranges.add(last as usize));
        let start = r_first.off;
        let bytes = r_last.off + u64::from(r_last.len) - start;
        let direct = from == start && to - from == bytes;
        let mut owned_buf = if direct {
            Vec::new()
        } else {
            vec![0u8; bytes as usize]
        };
        let whole_ptr = if direct { dst } else { owned_buf.as_mut_ptr() };
        let base = stream_base(r);
        let mut stage = CTierReadStage::default();
        let mut rc =
            cache_read_staged(via, r, base + start, bytes, whole_ptr, &mut stage, tier_err)?;
        for i in first..=last {
            if rc != SIFT_TIER_OK {
                break;
            }
            let g = *ranges.add(i as usize);
            let slice_b =
                slice::from_raw_parts(whole_ptr.add((g.off - start) as usize), g.len as usize);
            if crc32c_extend(0, slice_b) != g.crc32c {
                let ks = cstr_str(r.key.as_ptr());
                rc = write_tier_err(
                    tier_err,
                    SIFT_TIER_E_CORRUPT,
                    &format!("range {i} of object {ks} has the wrong checksum"),
                );
            }
        }
        if rc == SIFT_TIER_OK {
            sift_tier_cache_stage_commit(via.cache.cast(), (&raw const r.ref_data), &mut stage);
            if track_gen && !r.verified_gen.is_null() {
                for i in first..=last {
                    {
                        let g = *ranges.add(i as usize);
                        let sg = sift_tier_cache_slot_gen(
                            via.cache.cast(),
                            (&raw const r.ref_data),
                            base + g.off,
                            u64::from(g.len),
                        );
                        r.verified_gen.add(i as usize).write(sg);
                    }
                }
            }
            if !direct {
                ptr::copy_nonoverlapping(
                    whole_ptr.add((from - start) as usize),
                    dst,
                    (to - from) as usize,
                );
            }
        } else {
            sift_tier_cache_stage_abort(
                via.cache.cast(),
                (&raw const r.ref_data),
                &mut stage,
                base + start,
                bytes,
            );
        }
        Ok(rc)
    }
}
fn v2_find_leaf(
    via: &CTierVia,
    r: &mut CTierRemote,
    off: u64,
    tier_err: *mut SiftTierErrC,
) -> Result<(c_int, *const CRemoteRange, u32), SiftError> {
    unsafe {
        let (mut ents, mut nents) = (r.root_entries as *const CRemoteIdxEntry, r.root_nentries);
        let mut owned: *mut CRemoteIdxEntry = ptr::null_mut();
        for lvl in (1..=r.index_levels).rev() {
            let es = slice::from_raw_parts(ents, nents as usize);
            let idx = es.partition_point(|e| e.last_end <= off);
            if idx >= es.len() || es[idx].first_off > off {
                sift_pg_base::guard::free_opt(owned);
                let ks = cstr_str(r.key.as_ptr());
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
            let mut buf = vec![0u8; target.blk_len as usize];
            let mut stage = CTierReadStage::default();
            let mut rc = cache_read_staged(
                via,
                r,
                target.blk_off,
                u64::from(target.blk_len),
                buf.as_mut_ptr(),
                &mut stage,
                tier_err,
            )?;
            let (mut nitems, mut items) = (0u32, ptr::null_mut());
            if rc == SIFT_TIER_OK {
                rc = sift_tier_obj_parse_v2_idx_block(SiftTierObjParseV2IdxBlockArgs {
                    buf: buf.as_ptr().cast(),
                    len: target.blk_len,
                    expected_level: lvl - 1,
                    expected_crc: target.blk_crc32c,
                    stream_len: r.hdr.stream_len,
                    nentries: &mut nitems,
                    items_out: &mut items,
                    err: tier_err,
                });
            }
            if rc == SIFT_TIER_OK {
                sift_tier_cache_stage_commit(via.cache.cast(), (&raw const r.ref_data), &mut stage);
            } else {
                sift_tier_cache_stage_abort(
                    via.cache.cast(),
                    (&raw const r.ref_data),
                    &mut stage,
                    target.blk_off,
                    u64::from(target.blk_len),
                );
            }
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
                    ranges: items.cast::<CRemoteRange>(),
                    used: r.leaf_clock,
                };
                return Ok((SIFT_TIER_OK, r.leaf_cache[best_slot].ranges, nitems));
            }
            owned = items.cast::<CRemoteIdxEntry>();
            ents = owned;
            nents = nitems;
        }
        let rc = write_tier_err(tier_err, SIFT_TIER_E_CORRUPT, "v2 index traversal failed");
        Ok((rc, ptr::null(), 0))
    }
}
pub(crate) fn remote_read_impl(
    via: &CTierVia,
    r: &mut CTierRemote,
    off: u64,
    len: u64,
    dst: *mut u8,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        if !range_within(off, len, r.hdr.stream_len) {
            return Ok(write_tier_err(
                tier_err,
                SIFT_TIER_E_ARG,
                &format!(
                    "the range [{off}, +{len}) is outside the stream of {} bytes",
                    r.hdr.stream_len
                ),
            ));
        }
        if !r.pf.is_null() {
            let mut handled = false;
            let pst = sift_pg_base::guard::host_out(SIFT_TIER_OK, |output, eb| {
                sift_r3_pf_read_try(SiftR3PfReadTryArgs {
                    pf: r.pf.cast(),
                    off,
                    len,
                    dst: dst.cast(),
                    handled: &mut handled,
                    tier_err,
                    rc_out: output,
                    err: eb,
                })
            })?;
            if handled {
                return Ok(pst);
            }
        }
        if r.index_levels > 0 {
            let mut at = off;
            while at < off + len {
                let (lrc, leaf, nleaf) = v2_find_leaf(via, r, at, tier_err)?;
                if lrc != SIFT_TIER_OK {
                    return Ok(lrc);
                }
                let mut first = 0u32;
                let n = sift_tier_ranges_cover(
                    opt_slice(leaf.cast(), nleaf as usize),
                    nleaf,
                    at,
                    off + len - at,
                    &mut first,
                );
                if n == 0 || (*leaf.add(first as usize)).off > at {
                    let ks = cstr_str(r.key.as_ptr());
                    return Ok(write_tier_err(
                        tier_err,
                        SIFT_TIER_E_CORRUPT,
                        &format!(
                            "bytes {at} to {} of the stream of object {ks} are in no range with a checksum",
                            off + len
                        ),
                    ));
                }
                let mut i = first;
                while i < first + n && at < off + len {
                    let ri = *leaf.add(i as usize);
                    if ri.off > at {
                        break;
                    }
                    let (mut last, mut end) = (i, ri.off + u64::from(ri.len));
                    while last + 1 < first + n {
                        let rn = *leaf.add((last + 1) as usize);
                        if rn.off != end
                            || end + u64::from(rn.len) - ri.off > u64::from(SIFT_TIER_MAX_RUN_BYTES)
                        {
                            break;
                        }
                        last += 1;
                        end += u64::from(rn.len);
                    }
                    let to = (off + len).min(end);
                    let rc = verify_run_ranges(VerifyRunRangesArgs {
                        via,
                        r,
                        ranges: leaf,
                        first: i,
                        last,
                        track_gen: false,
                        from: at,
                        to,
                        dst: dst.add((at - off) as usize),
                        tier_err,
                    })?;
                    if rc != SIFT_TIER_OK {
                        return Ok(rc);
                    }
                    at = to;
                    i = last + 1;
                }
            }
            return Ok(SIFT_TIER_OK);
        }
        let mut first = 0u32;
        let n = sift_tier_ranges_cover(
            opt_slice(r.ranges.cast(), r.hdr.nranges as usize),
            r.hdr.nranges,
            off,
            len,
            &mut first,
        );
        let (mut at, mut i) = (off, first);
        while i < first + n && at < off + len {
            let ri = *r.ranges.add(i as usize);
            if ri.off > at {
                break;
            }
            let (mut last, mut end) = (i, ri.off + u64::from(ri.len));
            let verified = range_verified_resident(via, r, i);
            while last + 1 < first + n {
                let rn = *r.ranges.add((last + 1) as usize);
                if range_verified_resident(via, r, last + 1) != verified
                    || rn.off != end
                    || end + u64::from(rn.len) - ri.off > u64::from(SIFT_TIER_MAX_RUN_BYTES)
                {
                    break;
                }
                last += 1;
                end += u64::from(rn.len);
            }
            let to = (off + len).min(end);
            let out_p = dst.add((at - off) as usize);
            let rc = if verified {
                let base = stream_base(r);
                let mut stage = CTierReadStage::default();
                let mut rc_v =
                    cache_read_staged(via, r, base + at, to - at, out_p, &mut stage, tier_err)?;
                if rc_v == SIFT_TIER_OK && stage.had_miss {
                    sift_tier_cache_stage_abort(
                        via.cache.cast(),
                        (&raw const r.ref_data),
                        &mut stage,
                        base + at,
                        to - at,
                    );
                    for k in i..=last {
                        r.verified_gen.add(k as usize).write(0);
                    }
                    rc_v = {
                        let ranges = r.ranges;
                        verify_run_ranges(VerifyRunRangesArgs {
                            via,
                            r,
                            ranges,
                            first: i,
                            last,
                            track_gen: true,
                            from: at,
                            to,
                            dst: out_p,
                            tier_err,
                        })
                    }?;
                } else if rc_v != SIFT_TIER_OK {
                    sift_tier_cache_stage_abort(
                        via.cache.cast(),
                        (&raw const r.ref_data),
                        &mut stage,
                        base + at,
                        to - at,
                    );
                }
                rc_v
            } else {
                {
                    let ranges = r.ranges;
                    verify_run_ranges(VerifyRunRangesArgs {
                        via,
                        r,
                        ranges,
                        first: i,
                        last,
                        track_gen: true,
                        from: at,
                        to,
                        dst: out_p,
                        tier_err,
                    })
                }?
            };
            if rc != SIFT_TIER_OK {
                return Ok(rc);
            }
            at = to;
            i = last + 1;
        }
        if at < off + len {
            let ks = cstr_str(r.key.as_ptr());
            return Ok(write_tier_err(
                tier_err,
                SIFT_TIER_E_CORRUPT,
                &format!(
                    "bytes {at} to {} of the stream of object {ks} are in no range with a checksum",
                    off + len
                ),
            ));
        }
        Ok(SIFT_TIER_OK)
    }
}
pub(crate) unsafe fn sift_tier_remote_close(r: *mut CTierRemote) {
    unsafe {
        let rem = &mut *r;
        if !rem.pf.is_null() {
            sift_tier_pf_close(rem.pf);
        }
        for ptr_free in [
            rem.image.cast::<u8>(),
            rem.ranges.cast(),
            rem.verified_gen.cast(),
            rem.root_entries.cast(),
        ] {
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
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        out_r.write(ptr::null_mut());
        if !sift_tier_key_ok(key) {
            let ks = cstr_str(key);
            rc_out.write(write_tier_err(
                tier_err,
                SIFT_TIER_E_ARG,
                &format!("{ks} is not an object name"),
            ));
            return Ok(());
        }
        let raw = pg_alloc_cur(size_of::<CTierRemote>(), true)?.cast::<CTierRemote>();
        let (rem, v, rf) = (&mut *raw, &*via, *rref);
        let kb = cstr_str(key).as_bytes();
        let kn = kb.len().min(rem.key.len() - 1);
        for (dst, &b) in rem.key[..kn].iter_mut().zip(&kb[..kn]) {
            *dst = b as c_char;
        }
        rem.ref_data = rf;
        let rc = match remote_load(v, rem, tier_err) {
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
        rc_out.write(rc);
        Ok(())
    }
}
pub unsafe fn sift_rs_tier_remote_read(
    via: &CTierVia,
    r: &mut CTierRemote,
    off: u64,
    len: u64,
    dst: *mut u8,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let rc = remote_read_impl(via, &mut *r, off, len, dst.cast(), tier_err)?;
        rc_out.write(rc);
        Ok(())
    }
}

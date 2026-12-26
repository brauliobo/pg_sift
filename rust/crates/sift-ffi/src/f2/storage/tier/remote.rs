//! Remote tiered part reader (`sift_tier_remote_{open,close,read}`), backed by `sift-f2-tier`.

pub(crate) use crate::f2_store::tier::cache_api::sift_tier_cache_slot_gen;
pub(crate) use crate::f2_store::tier::cache_api::sift_tier_cache_stage_abort;
pub(crate) use crate::f2_store::tier::cache_api::sift_tier_cache_stage_commit;
pub(crate) use crate::f2_store::tier::obj_parse::sift_tier_obj_parse_v2_idx_block;
pub(crate) use crate::f2_store::tier::obj_parse::sift_tier_ranges_cover;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_tier::crypto::crc32c_extend;
use sift_f2_tier::wire::{SIFT_REMOTE_V2_ROOT_MAX, SIFT_TIER_MAX_RUN_BYTES, SIFT_TIER_OBJ_V2};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
pub(crate) use crate::f2_store::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_CORRUPT, SIFT_TIER_E_MISMATCH, SIFT_TIER_OK, SiftTierErrC,
    write_tier_err,
};
pub(crate) use crate::f2_store::tier::obj::{SiftRemotePartHeaderC, SiftTierPartRefC};
use crate::ffi_guard;

use crate::f2_store::common::pg_alloc_cur;
use crate::f2_store::preagg::v2_wire::range_within;
use crate::f2_store::tier::io::sift_tier_key_ok;
use crate::f2_store::tier::prefetch::{CRemoteRange, CTierVia, sift_tier_pf_close};
use crate::f2_store::tier::upload::{
    CRemoteIdxEntry, CRemoteRootMeta, CTierIdxLeafCache, CTierReadStage, CTierRemote, cstr_str,
    header_names_ref, sift_tier_obj_parse_header, sift_tier_obj_parse_tail,
    sift_tier_obj_parse_v2_root, stream_base,
};

use crate::f2_store::tier::policy::op_dispatch::sift_r3_cache_read_staged_try;
pub(crate) use crate::f2_store::tier::policy::op_dispatch::sift_r3_pf_read_try;

fn cache_read_staged(
    via: &CTierVia,
    r: &CTierRemote,
    off: u64,
    len: u64,
    dst: *mut u8,
    stage: &mut CTierReadStage,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let mut rc = SIFT_TIER_OK;
    crate::guard::host_try(|eb| {
        // SAFETY: wraps `sift_tier_cache_read_staged` in `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_cache_read_staged_try(
                via.cache,
                via.be,
                r.key.as_ptr(),
                &r.ref_data,
                off,
                len,
                dst.cast(),
                stage,
                tier_err,
                &mut rc,
                eb,
            )
        }
    })?;
    Ok(rc)
}

fn remote_load_v2(
    via: &CTierVia,
    r: &mut CTierRemote,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let root_off = u64::from_le_bytes(r.ref_data.tail[0..8].try_into().unwrap_or([0; 8]));
    let root_len = u32::from_le_bytes(r.ref_data.tail[8..12].try_into().unwrap_or([0; 4]));
    if root_len == 0
        || root_len > SIFT_REMOTE_V2_ROOT_MAX
        || root_off.saturating_add(u64::from(root_len)) != r.ref_data.byte_len
    {
        // SAFETY: `tier_err` is null or writable.
        return Ok(unsafe {
            write_tier_err(
                tier_err,
                SIFT_TIER_E_MISMATCH,
                "the directory names a v2 object with an invalid metadata root",
            )
        });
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
        // SAFETY: pure Rust parser.
        rc = unsafe {
            sift_tier_obj_parse_v2_root(
                root.as_ptr().cast(),
                root_len,
                (&raw const r.ref_data).cast(),
                &mut r.hdr,
                &mut r.image,
                (&raw mut rmeta).cast(),
                (&raw mut r.ranges).cast(),
                (&raw mut r.root_entries).cast(),
                tier_err,
            )
        };
    }
    if rc == SIFT_TIER_OK {
        let ks = cstr_str(r.key.as_ptr());
        rc = header_names_ref(&r.hdr, &r.ref_data, ks, tier_err);
    }
    if rc == SIFT_TIER_OK {
        // SAFETY: non-throwing cache stage commit.
        unsafe {
            sift_tier_cache_stage_commit(
                via.cache.cast(),
                (&raw const r.ref_data).cast(),
                &mut stage,
            )
        };
        r.index_levels = rmeta.index_levels;
        r.root_nentries = rmeta.nentries;
        if r.index_levels == 0 && r.hdr.nranges > 0 {
            r.verified_gen = pg_alloc_cur((r.hdr.nranges as usize) * 8, true)?.cast::<u64>();
        }
    } else {
        // SAFETY: non-throwing cache stage abort.
        unsafe {
            sift_tier_cache_stage_abort(
                via.cache.cast(),
                (&raw const r.ref_data).cast(),
                &mut stage,
                root_off,
                u64::from(root_len),
            );
        }
    }
    Ok(rc)
}

fn remote_load(
    via: &CTierVia,
    r: &mut CTierRemote,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    if (r.ref_data.flags & SIFT_TIER_OBJ_V2) != 0 {
        return remote_load_v2(via, r, tier_err);
    }
    let hdr_sz = size_of::<SiftRemotePartHeaderC>() as u64;
    if r.ref_data.byte_len < hdr_sz {
        // SAFETY: `tier_err` is null or writable.
        return Ok(unsafe {
            write_tier_err(
                tier_err,
                SIFT_TIER_E_MISMATCH,
                "the directory names an object shorter than its header",
            )
        });
    }
    let mut first = [0u8; size_of::<SiftRemotePartHeaderC>()];
    let mut stage = CTierReadStage::default();
    let mut rc = cache_read_staged(via, r, 0, hdr_sz, first.as_mut_ptr(), &mut stage, tier_err)?;
    if rc == SIFT_TIER_OK {
        // SAFETY: pure Rust parser.
        rc = unsafe { sift_tier_obj_parse_header(first.as_ptr().cast(), &mut r.hdr, tier_err) };
    }
    if rc == SIFT_TIER_OK {
        let ks = cstr_str(r.key.as_ptr());
        rc = header_names_ref(&r.hdr, &r.ref_data, ks, tier_err);
    }
    if rc != SIFT_TIER_OK {
        // SAFETY: non-throwing abort.
        unsafe {
            sift_tier_cache_stage_abort(
                via.cache.cast(),
                (&raw const r.ref_data).cast(),
                &mut stage,
                0,
                hdr_sz,
            )
        };
        return Ok(rc);
    }
    // SAFETY: non-throwing commit.
    unsafe {
        sift_tier_cache_stage_commit(via.cache.cast(), (&raw const r.ref_data).cast(), &mut stage)
    };

    let img_len = u64::from(r.hdr.header_len);
    r.image = pg_alloc_cur(img_len as usize, false)?;
    stage = CTierReadStage::default();
    rc = cache_read_staged(via, r, hdr_sz, img_len, r.image, &mut stage, tier_err)?;
    if rc == SIFT_TIER_OK {
        // SAFETY: `r.image` holds `img_len` bytes.
        let img_s = unsafe { slice::from_raw_parts(r.image, img_len as usize) };
        if crc32c_extend(0, img_s) != r.hdr.image_crc32c {
            let ks = cstr_str(r.key.as_ptr());
            // SAFETY: `tier_err` is null or writable.
            rc = unsafe {
                write_tier_err(
                    tier_err,
                    SIFT_TIER_E_CORRUPT,
                    &format!("the header image of object {ks} has the wrong checksum"),
                )
            };
        }
    }
    if rc != SIFT_TIER_OK {
        // SAFETY: non-throwing abort.
        unsafe {
            sift_tier_cache_stage_abort(
                via.cache.cast(),
                (&raw const r.ref_data).cast(),
                &mut stage,
                hdr_sz,
                img_len,
            )
        };
        return Ok(rc);
    }
    // SAFETY: non-throwing commit.
    unsafe {
        sift_tier_cache_stage_commit(via.cache.cast(), (&raw const r.ref_data).cast(), &mut stage)
    };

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
        // SAFETY: pure Rust parser.
        rc = unsafe {
            sift_tier_obj_parse_tail(
                &r.hdr,
                tail.as_ptr().cast(),
                (&raw mut r.ranges).cast(),
                tier_err,
            )
        };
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
        if r.hdr.nranges > 0 {
            r.verified_gen = pg_alloc_cur((r.hdr.nranges as usize) * 8, true)?.cast::<u64>();
        }
    } else {
        // SAFETY: non-throwing abort.
        unsafe {
            sift_tier_cache_stage_abort(
                via.cache.cast(),
                (&raw const r.ref_data).cast(),
                &mut stage,
                r.hdr.footer_off,
                tail_len,
            );
        }
    }
    Ok(rc)
}

pub(crate) fn range_verified_resident(via: &CTierVia, r: &CTierRemote, i: u32) -> bool {
    if r.verified_gen.is_null() {
        return false;
    }
    // SAFETY: `i < r.hdr.nranges`.
    let vg = unsafe { *r.verified_gen.add(i as usize) };
    if vg == 0 {
        return false;
    }
    // SAFETY: `i < r.hdr.nranges`.
    let g = unsafe { *r.ranges.add(i as usize) };
    // SAFETY: non-throwing cache slot-gen query.
    let cur = unsafe {
        sift_tier_cache_slot_gen(
            via.cache.cast(),
            (&raw const r.ref_data).cast(),
            stream_base(r) + g.off,
            u64::from(g.len),
        )
    };
    cur != 0 && cur == vg
}

#[allow(clippy::too_many_arguments)]
fn verify_run_ranges(
    via: &CTierVia,
    r: &mut CTierRemote,
    ranges: *const CRemoteRange,
    first: u32,
    last: u32,
    track_gen: bool,
    from: u64,
    to: u64,
    dst: *mut u8,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    // SAFETY: `first <= last` within `ranges`.
    let (r_first, r_last) = unsafe { (*ranges.add(first as usize), *ranges.add(last as usize)) };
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
    let mut rc = cache_read_staged(via, r, base + start, bytes, whole_ptr, &mut stage, tier_err)?;
    for i in first..=last {
        if rc != SIFT_TIER_OK {
            break;
        }
        // SAFETY: `i` in `first..=last` within `ranges`.
        let g = unsafe { *ranges.add(i as usize) };
        // SAFETY: `g.off - start + g.len <= bytes` within `whole_ptr`.
        let slice_b = unsafe {
            slice::from_raw_parts(whole_ptr.add((g.off - start) as usize), g.len as usize)
        };
        if crc32c_extend(0, slice_b) != g.crc32c {
            let ks = cstr_str(r.key.as_ptr());
            // SAFETY: `tier_err` is null or writable.
            rc = unsafe {
                write_tier_err(
                    tier_err,
                    SIFT_TIER_E_CORRUPT,
                    &format!("range {i} of object {ks} has the wrong checksum"),
                )
            };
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
        if track_gen && !r.verified_gen.is_null() {
            for i in first..=last {
                // SAFETY: `i <= last` within `ranges` and `verified_gen`.
                unsafe {
                    let g = *ranges.add(i as usize);
                    let sg = sift_tier_cache_slot_gen(
                        via.cache.cast(),
                        (&raw const r.ref_data).cast(),
                        base + g.off,
                        u64::from(g.len),
                    );
                    r.verified_gen.add(i as usize).write(sg);
                }
            }
        }
        if !direct {
            // SAFETY: `from - start + (to - from) <= bytes` and `dst` holds `to - from` bytes.
            unsafe {
                ptr::copy_nonoverlapping(
                    whole_ptr.add((from - start) as usize),
                    dst,
                    (to - from) as usize,
                );
            }
        }
    } else {
        // SAFETY: non-throwing abort.
        unsafe {
            sift_tier_cache_stage_abort(
                via.cache.cast(),
                (&raw const r.ref_data).cast(),
                &mut stage,
                base + start,
                bytes,
            );
        }
    }
    Ok(rc)
}

fn v2_find_leaf(
    via: &CTierVia,
    r: &mut CTierRemote,
    off: u64,
    tier_err: *mut SiftTierErrC,
) -> Result<(c_int, *const CRemoteRange, u32), SiftError> {
    let mut ents = r.root_entries as *const CRemoteIdxEntry;
    let mut nents = r.root_nentries;
    let mut owned: *mut CRemoteIdxEntry = ptr::null_mut();

    for lvl in (1..=r.index_levels).rev() {
        // SAFETY: `ents` holds `nents` entries.
        let es = unsafe { slice::from_raw_parts(ents, nents as usize) };
        let idx = es.partition_point(|e| e.last_end <= off);
        if idx >= es.len() || es[idx].first_off > off {
            if !owned.is_null() {
                // SAFETY: frees temp interior block.
                unsafe { sift_host_free(owned.cast()) };
            }
            let ks = cstr_str(r.key.as_ptr());
            // SAFETY: `tier_err` is null or writable.
            let rc = unsafe {
                write_tier_err(
                    tier_err,
                    SIFT_TIER_E_CORRUPT,
                    &format!("bytes at {off} of v2 object {ks} are in no index leaf"),
                )
            };
            return Ok((rc, ptr::null(), 0));
        }
        let target = es[idx];
        if lvl == 1 {
            for slot in &mut r.leaf_cache {
                if !slot.ranges.is_null() && slot.blk_off == target.blk_off {
                    r.leaf_clock += 1;
                    slot.used = r.leaf_clock;
                    if !owned.is_null() {
                        // SAFETY: frees temp interior block.
                        unsafe { sift_host_free(owned.cast()) };
                    }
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
        let mut nitems = 0u32;
        let mut items: *mut c_void = ptr::null_mut();
        if rc == SIFT_TIER_OK {
            // SAFETY: pure Rust index-block parser.
            rc = unsafe {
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
            };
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
        } else {
            // SAFETY: non-throwing abort.
            unsafe {
                sift_tier_cache_stage_abort(
                    via.cache.cast(),
                    (&raw const r.ref_data).cast(),
                    &mut stage,
                    target.blk_off,
                    u64::from(target.blk_len),
                );
            }
        }
        if !owned.is_null() {
            // SAFETY: frees temp interior block.
            unsafe { sift_host_free(owned.cast()) };
        }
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
                // SAFETY: evicts LRU leaf.
                unsafe { sift_host_free(r.leaf_cache[best_slot].ranges.cast()) };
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
    // SAFETY: `tier_err` is null or writable.
    let rc = unsafe { write_tier_err(tier_err, SIFT_TIER_E_CORRUPT, "v2 index traversal failed") };
    Ok((rc, ptr::null(), 0))
}

pub(crate) fn remote_read_impl(
    via: &CTierVia,
    r: &mut CTierRemote,
    off: u64,
    len: u64,
    dst: *mut u8,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    if !range_within(off, len, r.hdr.stream_len) {
        // SAFETY: `tier_err` is null or writable.
        return Ok(unsafe {
            write_tier_err(
                tier_err,
                SIFT_TIER_E_ARG,
                &format!(
                    "the range [{off}, +{len}) is outside the stream of {} bytes",
                    r.hdr.stream_len
                ),
            )
        });
    }
    if !r.pf.is_null() {
        let mut handled = false;
        let mut pst = SIFT_TIER_OK;
        crate::guard::host_try(|eb| {
            // SAFETY: wraps `sift_tier_pf_read` in `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_pf_read_try(
                    r.pf.cast(),
                    off,
                    len,
                    dst.cast(),
                    &mut handled,
                    tier_err,
                    &mut pst,
                    eb,
                )
            }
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
            // SAFETY: pure Rust helper.
            let n = unsafe {
                sift_tier_ranges_cover(leaf.cast(), nleaf, at, off + len - at, &mut first)
            };
            // SAFETY: `first < nleaf` when `n > 0`.
            if n == 0 || unsafe { (*leaf.add(first as usize)).off } > at {
                let ks = cstr_str(r.key.as_ptr());
                // SAFETY: `tier_err` is null or writable.
                return Ok(unsafe {
                    write_tier_err(
                        tier_err,
                        SIFT_TIER_E_CORRUPT,
                        &format!(
                            "bytes {at} to {} of the stream of object {ks} are in no range with a checksum",
                            off + len
                        ),
                    )
                });
            }
            let mut i = first;
            while i < first + n && at < off + len {
                // SAFETY: `i < nleaf`.
                let ri = unsafe { *leaf.add(i as usize) };
                if ri.off > at {
                    break;
                }
                let mut last = i;
                let mut end = ri.off + u64::from(ri.len);
                while last + 1 < first + n {
                    // SAFETY: `last + 1 < nleaf`.
                    let rn = unsafe { *leaf.add((last + 1) as usize) };
                    if rn.off != end
                        || end + u64::from(rn.len) - ri.off > u64::from(SIFT_TIER_MAX_RUN_BYTES)
                    {
                        break;
                    }
                    last += 1;
                    end += u64::from(rn.len);
                }
                let to = (off + len).min(end);
                // SAFETY: `at - off < len`.
                let rc = verify_run_ranges(
                    via,
                    r,
                    leaf,
                    i,
                    last,
                    false,
                    at,
                    to,
                    unsafe { dst.add((at - off) as usize) },
                    tier_err,
                )?;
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
    // SAFETY: pure Rust helper.
    let n = unsafe { sift_tier_ranges_cover(r.ranges.cast(), r.hdr.nranges, off, len, &mut first) };
    let mut at = off;
    let mut i = first;
    while i < first + n && at < off + len {
        // SAFETY: `i < r.hdr.nranges`.
        let ri = unsafe { *r.ranges.add(i as usize) };
        if ri.off > at {
            break;
        }
        let mut last = i;
        let mut end = ri.off + u64::from(ri.len);
        let verified = range_verified_resident(via, r, i);
        while last + 1 < first + n {
            // SAFETY: `last + 1 < r.hdr.nranges`.
            let rn = unsafe { *r.ranges.add((last + 1) as usize) };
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
        // SAFETY: `at - off < len`.
        let out_p = unsafe { dst.add((at - off) as usize) };
        let rc = if verified {
            let base = stream_base(r);
            let mut stage = CTierReadStage::default();
            let mut rc_v =
                cache_read_staged(via, r, base + at, to - at, out_p, &mut stage, tier_err)?;
            if rc_v == SIFT_TIER_OK && stage.had_miss {
                // SAFETY: non-throwing abort.
                unsafe {
                    sift_tier_cache_stage_abort(
                        via.cache.cast(),
                        (&raw const r.ref_data).cast(),
                        &mut stage,
                        base + at,
                        to - at,
                    );
                    for k in i..=last {
                        r.verified_gen.add(k as usize).write(0);
                    }
                }
                rc_v = verify_run_ranges(via, r, r.ranges, i, last, true, at, to, out_p, tier_err)?;
            } else if rc_v != SIFT_TIER_OK {
                // SAFETY: non-throwing abort.
                unsafe {
                    sift_tier_cache_stage_abort(
                        via.cache.cast(),
                        (&raw const r.ref_data).cast(),
                        &mut stage,
                        base + at,
                        to - at,
                    );
                }
            }
            rc_v
        } else {
            verify_run_ranges(via, r, r.ranges, i, last, true, at, to, out_p, tier_err)?
        };
        if rc != SIFT_TIER_OK {
            return Ok(rc);
        }
        at = to;
        i = last + 1;
    }
    if at < off + len {
        let ks = cstr_str(r.key.as_ptr());
        // SAFETY: `tier_err` is null or writable.
        return Ok(unsafe {
            write_tier_err(
                tier_err,
                SIFT_TIER_E_CORRUPT,
                &format!(
                    "bytes {at} to {} of the stream of object {ks} are in no range with a checksum",
                    off + len
                ),
            )
        });
    }
    Ok(SIFT_TIER_OK)
}

/// Closes a `SiftTierRemote` and frees all owned buffers.
///
/// # Safety
/// `r` must be a valid `CTierRemote` opened by `sift_tier_remote_open`.
pub(crate) unsafe fn sift_tier_remote_close(r: *mut CTierRemote) {
    // SAFETY: `r` is valid per caller contract.
    let rem = unsafe { &mut *r };
    if !rem.pf.is_null() {
        // SAFETY: closes prefetch pipeline.
        unsafe { sift_tier_pf_close(rem.pf) };
    }
    for ptr_free in [
        rem.image.cast::<c_void>(),
        rem.ranges.cast::<c_void>(),
        rem.verified_gen.cast::<c_void>(),
        rem.root_entries.cast::<c_void>(),
    ] {
        if !ptr_free.is_null() {
            // SAFETY: allocated in PG memory context.
            unsafe { sift_host_free(ptr_free) };
        }
    }
    for slot in &rem.leaf_cache {
        if !slot.ranges.is_null() {
            // SAFETY: allocated in PG memory context.
            unsafe { sift_host_free(slot.ranges.cast()) };
        }
    }
    // SAFETY: `r` itself was allocated in PG memory context.
    unsafe { sift_host_free(r.cast()) };
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_tier_remote_open`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_tier_remote_open(
    via: *const CTierVia,
    key: *const c_char,
    rref: *const SiftTierPartRefC,
    out_r: *mut *mut CTierRemote,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_r` is writable.
        unsafe { out_r.write(ptr::null_mut()) };
        // SAFETY: pure Rust check.
        if !unsafe { sift_tier_key_ok(key) } {
            let ks = cstr_str(key);
            // SAFETY: `tier_err` and `rc_out` are valid.
            unsafe {
                rc_out.write(write_tier_err(
                    tier_err,
                    SIFT_TIER_E_ARG,
                    &format!("{ks} is not an object name"),
                ));
            }
            return Ok(());
        }
        let raw = pg_alloc_cur(size_of::<CTierRemote>(), true)?.cast::<CTierRemote>();
        // SAFETY: `raw` is zeroed writable `CTierRemote`; `via` and `rref` are valid.
        let (rem, v, rf) = unsafe { (&mut *raw, &*via, *rref) };
        let kb = cstr_str(key).as_bytes();
        let kn = kb.len().min(rem.key.len() - 1);
        for (dst, &b) in rem.key[..kn].iter_mut().zip(&kb[..kn]) {
            *dst = b as c_char;
        }
        rem.ref_data = rf;
        let rc = match remote_load(v, rem, tier_err) {
            Ok(rc) => rc,
            Err(e) => {
                // SAFETY: cleans up partially loaded `raw`.
                unsafe { sift_tier_remote_close(raw) };
                return Err(e);
            }
        };
        if rc != SIFT_TIER_OK {
            // SAFETY: cleans up `raw` on non-OK status.
            unsafe { sift_tier_remote_close(raw) };
        } else {
            // SAFETY: `out_r` is writable.
            unsafe { out_r.write(raw) };
        }
        // SAFETY: `rc_out` is writable.
        unsafe { rc_out.write(rc) };
        Ok(())
    })
}
/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_tier_remote_read`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_tier_remote_read(
    via: *const CTierVia,
    r: *mut CTierRemote,
    off: u64,
    len: u64,
    dst: *mut c_void,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `via` and `r` are valid.
        let rc = remote_read_impl(
            unsafe { &*via },
            unsafe { &mut *r },
            off,
            len,
            dst.cast(),
            tier_err,
        )?;
        // SAFETY: `rc_out` is writable.
        unsafe { rc_out.write(rc) };
        Ok(())
    })
}

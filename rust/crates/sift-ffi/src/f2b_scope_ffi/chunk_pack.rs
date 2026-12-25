//! Plane transposition and chunk-packing helpers replacing the first half of
//! `src/col/f2/scope/chunk_pack.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::{
    SIFT_SCOPE_BULK_LEVEL, SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_COMPACT_BYTES,
    SIFT_SCOPE_CTREE_MAX_CHUNKS, SIFT_SCOPE_PACK_LEVEL, SIFT_SCOPE_SUB_L1_DELTA,
    SIFT_SCOPE_SUB_PLANES,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use super::chunk_cow::sift_scope_cow_has_range;
use super::chunk_part_pack::{
    sift_f2b_hook_chunk_raw_read, sift_f2b_hook_write_mark, sift_scope_l1_exact_delta,
};
use super::chunk_part_plan::CScopeStreamSeg;
use super::chunk_planes_io::{
    sift_f2b_hook_scope_write, sift_f2b_hook_scpool_same_source, sift_f2b_hook_write_meta,
    sift_rs_f2b_align_chunk_out, sift_rs_f2b_copy_reused_chunk,
};
use super::chunk_tree_types::{
    CScopeChunkReader, CScopeStreamChunkPlan, CScopeSubChunk, CScopeSubIndexPatch,
};
use super::impact_members::CScopeKeyRangeChunk;
use super::{
    CScopePlaneSpan, CSiftScopeSection, SEC_SCOPE_COW_CHUNK, SIFT_PAGE_PAYLOAD,
    SIFT_SCOPE_EXTENT_BIT, SIFT_SCOPE_SECTIONS_CAP,
};
use crate::c_host::{sift_host_colz_bound, sift_host_zstd_compress};

use sift_abi::format::SIFT_CC_ALG_ZSTD;
pub(crate) const SIFT_SCOPE_DERIVED_LEVEL: i32 = 9;

pub(crate) use super::pg_leaf::sift_f2b_hook_write_at_or_si;
pub(crate) use super::pg_leaf::sift_f2b_hook_write_stopped;
pub(crate) use super::pg_leaf::sift_pg_opt_stats_set as sift_f2b_hook_opt_stats_set;

#[inline]
fn clip_span(s: CScopePlaneSpan, off: u64, len: u32) -> Option<(u32, u32)> {
    let s_off = u64::from(s.off);
    let w = u64::from(s.width);
    if off + u64::from(len) <= s_off || off >= s_off + u64::from(s.nrec) * w {
        return None;
    }
    let first = if off <= s_off {
        0
    } else {
        (off - s_off).div_ceil(w) as u32
    };
    let end = u64::from(s.nrec).min((off + u64::from(len) - s_off) / w) as u32;
    (end > first && end - first >= 2).then_some((first, end))
}

/// Replaces `sift_scope_chunk_planes` (`src/col/f2/scope/chunk_pack.c`),
/// delegating transposition directly to `sift_f2_scope_store::chunk_planes::planes_move`.
///
/// # Safety
/// `to` and `from` must cover `len` non-overlapping bytes; `spans` holds `nspans` entries.
pub unsafe extern "C" fn sift_scope_chunk_planes(
    to: *mut u8,
    from: *const u8,
    off: u64,
    len: u32,
    spans_ptr: *const CScopePlaneSpan,
    nspans: u32,
    put: bool,
) -> bool {
    if to.is_null() || from.is_null() || spans_ptr.is_null() || nspans == 0 {
        return false;
    }
    // SAFETY: `spans_ptr`, `to`, and `from` have caller-guaranteed valid lengths.
    let (spans, to_s, from_s) = unsafe {
        (
            slice::from_raw_parts(spans_ptr, nspans as usize),
            slice::from_raw_parts_mut(to, len as usize),
            slice::from_raw_parts(from, len as usize),
        )
    };
    let wire_spans: Vec<sift_f2_scope_store::chunk_planes::ScopePlaneSpan> = spans
        .iter()
        .map(|s| sift_f2_scope_store::chunk_planes::ScopePlaneSpan {
            off: s.off,
            nrec: s.nrec,
            width: s.width,
        })
        .collect();
    sift_f2_scope_store::chunk_planes::chunk_planes(to_s, from_s, off, len, &wire_spans, put)
}

#[derive(Copy, Clone, Eq, PartialEq)]
struct ClipSpan {
    at: u32,
    nrec: u32,
    width: u32,
}

fn collect_clipped(off: u64, len: u32, spans: &[CScopePlaneSpan]) -> Vec<ClipSpan> {
    let mut out = Vec::with_capacity(SIFT_SCOPE_SECTIONS_CAP);
    for &s in spans {
        if let Some((first, end)) = clip_span(s, off, len) {
            out.push(ClipSpan {
                at: (u64::from(s.off) + u64::from(first) * u64::from(s.width) - off) as u32,
                nrec: end - first,
                width: s.width,
            });
        }
    }
    out
}

pub(crate) fn spans_match_relative(
    old_off: u64,
    new_off: u64,
    len: u32,
    old_spans: &[CScopePlaneSpan],
    new_spans: &[CScopePlaneSpan],
) -> bool {
    collect_clipped(old_off, len, old_spans) == collect_clipped(new_off, len, new_spans)
}

#[inline]
pub(crate) fn small_stream(len: u64) -> bool {
    len <= SIFT_SCOPE_COMPACT_BYTES as u64
}

#[inline]
pub(crate) fn stream_level(len: u64) -> i32 {
    if small_stream(len) {
        SIFT_SCOPE_PACK_LEVEL
    } else {
        SIFT_SCOPE_BULK_LEVEL
    }
}

pub(crate) fn write_chunk(out: *mut c_void, data: &[u8]) -> Result<u64, SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: calls our own align helper.
        unsafe { sift_rs_f2b_align_chunk_out(out, data.len() as u32, eb) }
    })?;
    crate::guard::host_try(|eb| {
        // SAFETY: guarded write.
        unsafe { sift_f2b_hook_scope_write(out, data.as_ptr().cast(), data.len() as u64, eb) }
    })?;
    let mut cur_len = 0u64;
    let (mut hm, mut hmr, mut rr) = (false, false, false);
    // SAFETY: reads `out->len`.
    unsafe { sift_f2b_hook_write_meta(out, &mut cur_len, &mut hm, &mut hmr, &mut rr) };
    Ok(cur_len - data.len() as u64)
}

pub(crate) fn hot_chunks(
    raw_obj: *const CSiftScopeSection,
    start: u64,
    len: u64,
    spans: &[CScopePlaneSpan],
) -> Result<u64, SiftError> {
    if len > SIFT_SCOPE_CHUNK_BYTES as u64 {
        return Ok(len.div_ceil(SIFT_PAGE_PAYLOAD as u64));
    }
    let whole_len = super::pack_par::pack_subs_core(
        raw_obj,
        start,
        len,
        spans.as_ptr(),
        spans.len() as u32,
        SIFT_SCOPE_PACK_LEVEL,
        None,
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
    )?;
    if whole_len <= (SIFT_PAGE_PAYLOAD as u64) {
        Ok(1)
    } else {
        Ok(len
            .div_ceil(SIFT_PAGE_PAYLOAD as u64)
            .min((whole_len + whole_len / 4).div_ceil(SIFT_PAGE_PAYLOAD as u64)))
    }
}

pub(crate) fn choose_nchunks(hot: u64, cold_bytes: u64, max_chunks: u32) -> u32 {
    let by_cold = if cold_bytes <= SIFT_SCOPE_COMPACT_BYTES as u64 {
        1
    } else {
        cold_bytes.div_ceil(SIFT_SCOPE_CHUNK_BYTES as u64)
    };
    hot.max(by_cold).min(u64::from(max_chunks)).max(1) as u32
}

pub(crate) fn pack_single_blob(
    raw_obj: *const CSiftScopeSection,
    start: u64,
    rlen: u32,
    cold_end: u64,
    spans: &[CScopePlaneSpan],
    level: i32,
) -> Result<(Vec<u8>, u32), SiftError> {
    let rlen_u = rlen as usize;
    let mut raw = vec![0u8; rlen_u];
    let mut eb = SiftErrBuf::zeroed();
    crate::guard::host_try(|eb| {
        // SAFETY: guarded raw read.
        unsafe {
            sift_f2b_hook_chunk_raw_read(
                raw_obj,
                start,
                u64::from(rlen),
                raw.as_mut_ptr().cast(),
                eb,
            )
        }
    })?;
    let crc = crc32c(&raw);
    let mut work: Vec<u8> = Vec::new();
    let mut planes: Vec<u8> = Vec::new();
    let mut l1_delta = false;
    let mut transposed = false;
    let zsrc: &[u8] = if !spans.is_empty() {
        work.resize(rlen_u, 0);
        // SAFETY: `work`, `raw`, and `spans` have valid lengths.
        l1_delta = unsafe {
            sift_scope_l1_exact_delta(
                work.as_mut_ptr(),
                raw.as_ptr(),
                start,
                rlen,
                cold_end,
                spans.as_ptr(),
                spans.len() as u32,
                true,
            )
        };
        let src_for_planes: &[u8] = if l1_delta { &work } else { &raw };
        planes.resize(rlen_u, 0);
        // SAFETY: `planes`, `src_for_planes`, and `spans` have valid lengths.
        transposed = unsafe {
            sift_scope_chunk_planes(
                planes.as_mut_ptr(),
                src_for_planes.as_ptr(),
                start,
                rlen,
                spans.as_ptr(),
                spans.len() as u32,
                true,
            )
        };
        if transposed { &planes } else { src_for_planes }
    } else {
        &raw
    };
    // SAFETY: pure bound calculation.
    let cap = unsafe { sift_host_colz_bound(SIFT_CC_ALG_ZSTD, rlen_u) }.max(rlen_u);
    let mut packed = vec![0u8; cap];
    let eff_level = if transposed && start < cold_end {
        SIFT_SCOPE_PACK_LEVEL
    } else {
        level
    };
    let mut clen = 0usize;
    // SAFETY: `zsrc` and `packed` have exact sizes.
    let zst = unsafe {
        sift_host_zstd_compress(
            zsrc.as_ptr(),
            rlen_u,
            eff_level,
            packed.as_mut_ptr(),
            cap,
            &mut clen,
            &mut eb,
        )
    };
    let compressed = zst == SiftStatus::Ok && clen > 0 && clen < rlen_u;
    let take = if compressed { clen as u32 } else { rlen };
    let nsub = 1u32;
    let sub = CScopeSubChunk {
        off: (4 + size_of::<CScopeSubChunk>()) as u64,
        len: take
            | if compressed && transposed {
                SIFT_SCOPE_SUB_PLANES
            } else {
                0
            }
            | if compressed && l1_delta {
                SIFT_SCOPE_SUB_L1_DELTA
            } else {
                0
            },
        crc,
    };
    let mut out = Vec::with_capacity(4 + size_of::<CScopeSubChunk>() + take as usize);
    out.extend_from_slice(&nsub.to_le_bytes());
    // SAFETY: `CScopeSubChunk` is `#[repr(C)]` plain data.
    out.extend_from_slice(unsafe {
        slice::from_raw_parts((&raw const sub).cast::<u8>(), size_of::<CScopeSubChunk>())
    });
    if compressed {
        out.extend_from_slice(&packed[..take as usize]);
    } else {
        out.extend_from_slice(&raw);
    }
    Ok((out, crc))
}

pub(crate) fn estimate_packed(
    obj: *const CSiftScopeSection,
    start: u64,
    len: u64,
    cold_end: u64,
    spans: &[CScopePlaneSpan],
) -> Result<u64, SiftError> {
    let sample_len = len.min(SIFT_SCOPE_CHUNK_BYTES as u64) as u32;
    let samples = if sample_len == 0 {
        0
    } else {
        8u32.min((len / u64::from(sample_len)) as u32)
    };
    if samples == 0 {
        return Ok(0);
    }
    let mut bytes = 0u64;
    let denom = u64::from(samples.saturating_sub(1).max(1));
    for n in 0..samples {
        let off = start + (len - u64::from(sample_len)) * u64::from(n) / denom;
        let (blob, _) =
            pack_single_blob(obj, off, sample_len, cold_end, spans, SIFT_SCOPE_BULK_LEVEL)?;
        bytes += blob.len() as u64;
    }
    Ok(len * bytes / (u64::from(samples) * u64::from(sample_len)))
}

fn raw_range_crc(raw_obj: *const CSiftScopeSection, off: u64, len: u32) -> Result<u32, SiftError> {
    let mut full = vec![0u8; len as usize];
    let mut at = 0usize;
    while at < full.len() {
        let n = (full.len() - at).min(SIFT_SCOPE_CHUNK_BYTES);
        crate::guard::host_try(|eb| {
            // SAFETY: guarded raw read.
            unsafe {
                sift_f2b_hook_chunk_raw_read(
                    raw_obj,
                    off + at as u64,
                    n as u64,
                    full[at..].as_mut_ptr().cast(),
                    eb,
                )
            }
        })?;
        at += n;
    }
    Ok(crc32c(&full))
}

#[allow(clippy::too_many_arguments)]
fn put_planned_chunk(
    raw_obj: *const CSiftScopeSection,
    out: *mut c_void,
    p: &CScopeStreamChunkPlan,
    cold_end: u64,
    spans: &[CScopePlaneSpan],
    level: i32,
    is_hot: bool,
    old_ctree: *mut CScopeChunkReader,
    ch: &mut CScopeKeyRangeChunk,
    patches: &mut Vec<CScopeSubIndexPatch>,
) -> Result<(), SiftError> {
    let (mut cur_len, mut has_mark, mut hmr, mut rr) = (0u64, false, false, false);
    // SAFETY: reads `out` metadata.
    unsafe { sift_f2b_hook_write_meta(out, &mut cur_len, &mut has_mark, &mut hmr, &mut rr) };

    let copy_reused = |add_total: bool| -> Result<u64, SiftError> {
        let mut off = 0u64;
        super::call_eb(|eb| {
            // SAFETY: calls our own `sift_rs_f2b_copy_reused_chunk`.
            unsafe {
                sift_rs_f2b_copy_reused_chunk(
                    out,
                    old_ctree.cast(),
                    p.old_off,
                    p.old_len,
                    is_hot,
                    &mut off,
                    eb,
                )
            }
        })?;
        #[cfg(feature = "testing")]
        // SAFETY: single-threaded PG backend testing stat counters.
        unsafe {
            let st = super::chunk_tree_types::sift_f2_scope_chunk_stats.as_ptr();
            if add_total {
                (*st).last_total_chunks += 1;
            }
            (*st).last_reused_chunks += 1;
        }
        #[cfg(not(feature = "testing"))]
        let _ = add_total;
        Ok(off)
    };

    let (chunk_off, chunk_len, chunk_crc) = if p.borrowed {
        let off = copy_reused(true)?;
        (off, p.old_len, p.old_crc)
    } else if p.rlen == 0 {
        (cur_len, 0, 0)
    } else {
        #[cfg(feature = "testing")]
        // SAFETY: single-threaded PG backend testing stat counter.
        unsafe {
            (*super::chunk_tree_types::sift_f2_scope_chunk_stats.as_ptr()).last_total_chunks += 1;
        }
        let mut computed_crc: Option<u32> = None;
        if p.can_reuse && !old_ctree.is_null() && p.old_len > 0 {
            let c = raw_range_crc(raw_obj, p.off, p.rlen)?;
            computed_crc = Some(c);
            if p.old_crc == c {
                let off = copy_reused(false)?;
                if is_hot {
                    ch.hot_off = off;
                    ch.hot_len = p.old_len;
                    ch.hot_crc = c;
                } else {
                    ch.cold_off = off;
                    ch.cold_len = p.old_len;
                    ch.cold_crc = c;
                }
                return Ok(());
            }
        }
        #[cfg(feature = "testing")]
        // SAFETY: single-threaded PG backend testing stat counter.
        unsafe {
            (*super::chunk_tree_types::sift_f2_scope_chunk_stats.as_ptr())
                .scope_chunks_rewritten += 1;
        }
        if (p.rlen as usize) <= SIFT_SCOPE_CHUNK_BYTES {
            let (blob, bcrc) = pack_single_blob(raw_obj, p.off, p.rlen, cold_end, spans, level)?;
            let blen = blob.len() as u32;
            let off = if is_hot {
                write_chunk(out, &blob)?
            } else {
                crate::guard::host_try(|eb| {
                    // SAFETY: guarded write.
                    unsafe {
                        sift_f2b_hook_scope_write(out, blob.as_ptr().cast(), u64::from(blen), eb)
                    }
                })?;
                cur_len
            };
            if has_mark {
                crate::guard::host_try(|eb| {
                    // SAFETY: guarded mark callback.
                    unsafe {
                        sift_f2b_hook_write_mark(out, off, u64::from(blen), SEC_SCOPE_COW_CHUNK, eb)
                    }
                })?;
            }
            (off, blen, computed_crc.unwrap_or(bcrc))
        } else {
            let mut plen = 0u64;
            let mut pcrc = 0u32;
            let mut patch = CScopeSubIndexPatch::default();
            let crc_ptr = if computed_crc.is_some() {
                ptr::null_mut()
            } else {
                &raw mut pcrc
            };
            crate::guard::host_try(|eb| {
                // SAFETY: direct Rust call to `sift_rs_f2b_pack_subs_to`.
                unsafe {
                    super::pack_par::sift_rs_f2b_pack_subs_to(
                        raw_obj,
                        p.off,
                        u64::from(p.rlen),
                        spans.as_ptr(),
                        spans.len() as u32,
                        level,
                        out,
                        crc_ptr,
                        &mut patch,
                        &mut plen,
                        eb,
                    )
                }
            })?;
            if plen > u64::from(u32::MAX) {
                return Err(SiftError::Limit {
                    msg: "scope summary packed chunk exceeds 4 GiB limit".to_owned(),
                    detail: String::new(),
                    hint: "Use fewer keys per member or cluster the scope.".to_owned(),
                });
            }
            if has_mark && plen > 0 {
                crate::guard::host_try(|eb| {
                    // SAFETY: guarded mark callback.
                    unsafe { sift_f2b_hook_write_mark(out, cur_len, plen, SEC_SCOPE_COW_CHUNK, eb) }
                })?;
            }
            if !patch.index.is_null() {
                patches.push(patch);
            }
            (cur_len, plen as u32, computed_crc.unwrap_or(pcrc))
        }
    };
    if is_hot {
        ch.hot_off = chunk_off;
        ch.hot_len = chunk_len;
        ch.hot_crc = chunk_crc;
    } else {
        ch.cold_off = chunk_off;
        ch.cold_len = chunk_len;
        ch.cold_crc = chunk_crc;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn pack_stream_chunks(
    raw_obj: *const CSiftScopeSection,
    out: *mut c_void,
    segs: &[CScopeStreamSeg],
    hot_segs: &[CScopeStreamSeg],
    nchunks: u16,
    stream_end: u64,
    cold_end: u64,
    spans: &[CScopePlaneSpan],
    level: i32,
    is_hot: bool,
    old_ctree: *mut CScopeChunkReader,
    old_compact: bool,
    chunk_dirty: *const bool,
    chunks: &mut [CScopeKeyRangeChunk],
    patches: &mut Vec<CScopeSubIndexPatch>,
) -> Result<bool, SiftError> {
    let mut plan = vec![CScopeStreamChunkPlan::default(); usize::from(nchunks)];
    let mut selected = [false; SIFT_SCOPE_CTREE_MAX_CHUNKS];
    for s in segs {
        if s.reused != 0 {
            selected[usize::from(s.reused - 1)] = true;
        }
    }
    let (mut _ol, mut _hm, mut has_mark_reused, mut ref_reused) = (0u64, false, false, false);
    // SAFETY: reads `out` flags.
    unsafe {
        sift_f2b_hook_write_meta(
            out,
            &mut _ol,
            &mut _hm,
            &mut has_mark_reused,
            &mut ref_reused,
        )
    };
    let stable_cow = ref_reused || has_mark_reused;

    let mut old_stream_off = if is_hot && !old_ctree.is_null() {
        // SAFETY: `old_ctree` is valid.
        unsafe { (*old_ctree).cold_end }
    } else {
        0
    };
    let mut nsmall = 0u32;

    for c in 0..usize::from(nchunks) {
        let s_off = segs.get(c).map_or(stream_end, |s| s.off);
        let s_raw = segs.get(c).map_or(0, |s| s.len);
        let reused = segs.get(c).map_or(0, |s| s.reused);
        let prev = if reused > 0 {
            usize::from(reused - 1)
        } else {
            c
        };
        if s_raw > u64::from(u32::MAX) {
            return Err(SiftError::Limit {
                msg: if is_hot {
                    "scope summary hot chunk exceeds 4 GiB limit"
                } else {
                    "scope summary cold chunk exceeds 4 GiB limit"
                }
                .to_owned(),
                detail: String::new(),
                hint: "Use fewer keys per member or cluster the scope.".to_owned(),
            });
        }
        let mut source_off = old_stream_off;
        let mut was: Option<CScopeKeyRangeChunk> = None;
        let mut can_reuse = false;
        let mut old_has_cow = false;
        let mut old_cow_ptr = ptr::null();
        if !old_ctree.is_null() {
            // SAFETY: `old_ctree` is a valid `ScopeChunkReader`.
            let oct = unsafe { &*old_ctree };
            old_has_cow = !oct.cow.is_null();
            old_cow_ptr = oct.cow;
            let had = prev < usize::from(oct.hdr.nchunks) && (reused != 0 || !selected[prev]);
            if reused != 0 && prev < usize::from(oct.hdr.nchunks) {
                source_off = if is_hot {
                    // SAFETY: `oct.hot_start` has `oct.hdr.nchunks + 1` entries.
                    oct.cold_end + unsafe { *oct.hot_start.add(prev) }
                } else {
                    // SAFETY: `oct.cold_start` has `oct.hdr.nchunks + 1` entries.
                    unsafe { *oct.cold_start.add(prev) }
                };
            }
            let dirty_bit = had && !chunk_dirty.is_null() && {
                // SAFETY: `chunk_dirty` holds `oct.hdr.nchunks` booleans.
                unsafe { *chunk_dirty.add(prev) }
            };
            let dirty = dirty_bit
                && !stable_cow
                && (is_hot || !hot_segs.get(c).is_some_and(|hs| hs.has_keys));
            if had && !old_compact && !dirty {
                // SAFETY: `prev < oct.hdr.nchunks`.
                let w = unsafe { *oct.chunks.add(prev) };
                was = Some(w);
                let was_raw = if is_hot {
                    w.hot_raw_len
                } else {
                    w.cold_raw_len
                };
                let was_len = if is_hot { w.hot_len } else { w.cold_len };
                if was_raw == s_raw as u32 && was_len > 0 {
                    can_reuse = spans_match_relative(
                        source_off,
                        s_off,
                        s_raw as u32,
                        &oct.spans[..oct.nspans as usize],
                        spans,
                    );
                }
            }
            if c < usize::from(oct.hdr.nchunks) {
                // SAFETY: `c < oct.hdr.nchunks`.
                let oc = unsafe { *oct.chunks.add(c) };
                old_stream_off += u64::from(if is_hot {
                    oc.hot_raw_len
                } else {
                    oc.cold_raw_len
                });
            }
        }
        if is_hot {
            chunks[c].hot_raw_len = s_raw as u32;
        } else {
            chunks[c].cold_raw_len = s_raw as u32;
        }
        let old_off = was.map_or(0, |w| if is_hot { w.hot_off } else { w.cold_off });
        let old_len = was.map_or(0, |w| if is_hot { w.hot_len } else { w.cold_len });
        let old_crc = was.map_or(0, |w| if is_hot { w.hot_crc } else { w.cold_crc });
        let old_ref_ok = if ref_reused {
            (old_off & SIFT_SCOPE_EXTENT_BIT) != 0
        } else {
            has_mark_reused && old_has_cow && {
                // SAFETY: `old_cow_ptr` is non-null.
                unsafe {
                    sift_scope_cow_has_range(
                        old_cow_ptr,
                        old_off,
                        u64::from(old_len),
                        SEC_SCOPE_COW_CHUNK,
                    )
                }
            }
        };
        let mut borrowed = false;
        if can_reuse && stable_cow && old_ref_ok {
            if reused > 0 {
                borrowed = true;
            } else {
                let mut same = false;
                crate::guard::host_try(|eb| {
                    // SAFETY: guarded `sift_scpool_same_source`.
                    unsafe {
                        sift_f2b_hook_scpool_same_source(
                            raw_obj,
                            s_off,
                            s_raw,
                            old_ctree.cast(),
                            source_off,
                            &mut same,
                            eb,
                        )
                    }
                })?;
                borrowed = same;
            }
        }
        plan[c] = CScopeStreamChunkPlan {
            off: s_off,
            rlen: s_raw as u32,
            old_off,
            old_len,
            old_crc,
            can_reuse,
            borrowed,
            action: 0,
            job_idx: 0,
            crc: 0,
        };
        if !borrowed && s_raw > 0 && (s_raw as usize) <= SIFT_SCOPE_CHUNK_BYTES {
            nsmall += 1;
        }
    }

    if nsmall < 2 || !super::pack_par::sift_scope_pack_par_ready(nsmall) {
        for c in 0..usize::from(nchunks) {
            // SAFETY: checks `out->stop`.
            if unsafe { sift_f2b_hook_write_stopped(out) } {
                return Ok(false);
            }
            put_planned_chunk(
                raw_obj,
                out,
                &plan[c],
                cold_end,
                spans,
                level,
                is_hot,
                old_ctree,
                &mut chunks[c],
                patches,
            )?;
        }
        return Ok(true);
    }

    let mut c0 = 0usize;
    let nc = usize::from(nchunks);
    while c0 < nc {
        // SAFETY: checks `out->stop`.
        if unsafe { sift_f2b_hook_write_stopped(out) } {
            return Ok(false);
        }
        if (plan[c0].rlen as usize) > SIFT_SCOPE_CHUNK_BYTES {
            put_planned_chunk(
                raw_obj,
                out,
                &plan[c0],
                cold_end,
                spans,
                level,
                is_hot,
                old_ctree,
                &mut chunks[c0],
                patches,
            )?;
            c0 += 1;
            continue;
        }
        let mut c1 = c0;
        let mut run_small = 0u32;
        while c1 < nc && (plan[c1].rlen as usize) <= SIFT_SCOPE_CHUNK_BYTES {
            if plan[c1].rlen > 0 {
                run_small += 1;
            }
            c1 += 1;
        }
        if run_small < 2 {
            for c in c0..c1 {
                put_planned_chunk(
                    raw_obj,
                    out,
                    &plan[c],
                    cold_end,
                    spans,
                    level,
                    is_hot,
                    old_ctree,
                    &mut chunks[c],
                    patches,
                )?;
            }
        } else {
            crate::guard::host_try(|eb| {
                // SAFETY: direct Rust call to `sift_rs_f2b_pack_small_run`.
                unsafe {
                    super::pack_par_small::sift_rs_f2b_pack_small_run(
                        raw_obj,
                        out,
                        plan[c0..].as_mut_ptr(),
                        (c1 - c0) as u16,
                        cold_end,
                        spans.as_ptr(),
                        spans.len() as u32,
                        level,
                        is_hot,
                        old_ctree.cast(),
                        chunks[c0..].as_mut_ptr(),
                        eb,
                    )
                }
            })?;
        }
        c0 = c1;
    }
    Ok(true)
}

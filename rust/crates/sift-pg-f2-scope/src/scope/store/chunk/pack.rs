use crate::c::{sift_host_colz_bound, sift_host_zstd_compress};
use crate::scope::store::chunk::cow::sift_scope_cow_has_range;
use crate::scope::store::chunk::part_pack::{
    SiftScopeL1ExactDeltaArgs, sift_f2b_hook_write_mark, sift_scope_l1_exact_delta,
};
use crate::scope::store::chunk::part_plan::CScopeStreamSeg;
use crate::scope::store::chunk::planes_io::{
    sift_f2b_hook_write_meta, sift_rs_f2b_align_chunk_out, sift_rs_f2b_copy_reused_chunk,
};
use crate::scope::store::chunk::tree_types::{
    CScopeChunkReader, CScopeStreamChunkPlan, CScopeSubChunk, CScopeSubIndexPatch,
};
use crate::scope::store::impact_members::CScopeKeyRangeChunk;
use crate::scope::store::{
    CScopePlaneSpan, CSiftScopeSection, SEC_SCOPE_COW_CHUNK, SIFT_PAGE_PAYLOAD,
    SIFT_SCOPE_EXTENT_BIT, SIFT_SCOPE_SECTIONS_CAP,
};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::format::SIFT_CC_ALG_ZSTD;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::{
    SIFT_SCOPE_BULK_LEVEL, SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_COMPACT_BYTES,
    SIFT_SCOPE_CTREE_MAX_CHUNKS, SIFT_SCOPE_PACK_LEVEL, SIFT_SCOPE_SUB_L1_DELTA,
    SIFT_SCOPE_SUB_PLANES,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;
pub(crate) const SIFT_SCOPE_DERIVED_LEVEL: i32 = 9;
pub(crate) use crate::scope::store::pg_leaf::{
    sift_f2b_hook_write_at_or_si, sift_f2b_hook_write_stopped,
    sift_pg_opt_stats_set as sift_f2b_hook_opt_stats_set,
};
#[inline]
fn clip_span(s: CScopePlaneSpan, off: u64, len: u32) -> Option<(u32, u32)> {
    let (s_off, w) = (u64::from(s.off), u64::from(s.width));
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
pub unsafe fn sift_scope_chunk_planes(
    to: *mut u8,
    from: *const u8,
    off: u64,
    len: u32,
    spans_ptr: &[CScopePlaneSpan],
    nspans: u32,
    put: bool,
) -> bool {
    if to.is_null() || from.is_null() || spans_ptr.is_empty() || nspans == 0 {
        return false;
    }
    let (spans, to_s, from_s) = unsafe {
        (
            spans_ptr,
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
pub(crate) fn write_chunk(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    data: &[u8],
) -> Result<u64, SiftError> {
    unsafe { sift_rs_f2b_align_chunk_out(out, data.len() as u32) }?;
    unsafe { crate::scope::store::write_scope_data(out, data.as_ptr().cast(), data.len() as u64) }?;
    let mut cur_len = 0u64;
    let (mut hm, mut hmr, mut rr) = (false, false, false);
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
    let whole_len = crate::scope::store::pack_par::pack_subs_core(
        crate::scope::store::pack_par::PackSubsCoreArgs {
            raw_obj,
            start,
            raw_len: len,
            spans: spans.as_ptr(),
            nspans: spans.len() as u32,
            level: SIFT_SCOPE_PACK_LEVEL,
            vec_out: None,
            wr_out: ptr::null_mut(),
            raw_crc_out: ptr::null_mut(),
            patch: ptr::null_mut(),
        },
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
    unsafe {
        let rlen_u = rlen as usize;
        let mut raw = vec![0u8; rlen_u];
        let mut eb = SiftErrBuf::default();
        crate::scope::store::read_section_into(
            raw_obj,
            start,
            u64::from(rlen),
            raw.as_mut_ptr().cast(),
        )?;
        let crc = crc32c(&raw);
        let mut work: Vec<u8> = Vec::new();
        let mut planes: Vec<u8> = Vec::new();
        let mut l1_delta = false;
        let mut transposed = false;
        let zsrc: &[u8] = if !spans.is_empty() {
            work.resize(rlen_u, 0);
            l1_delta = sift_scope_l1_exact_delta(SiftScopeL1ExactDeltaArgs {
                to: work.as_mut_ptr(),
                from: raw.as_ptr(),
                off: start,
                len: rlen,
                cold_end,
                spans_ptr: &spans,
                nspans: spans.len() as u32,
                put: true,
            });
            let src_for_planes: &[u8] = if l1_delta { &work } else { &raw };
            planes.resize(rlen_u, 0);
            transposed = sift_scope_chunk_planes(
                planes.as_mut_ptr(),
                src_for_planes.as_ptr(),
                start,
                rlen,
                &spans,
                spans.len() as u32,
                true,
            );
            if transposed { &planes } else { src_for_planes }
        } else {
            &raw
        };
        let cap = sift_host_colz_bound(SIFT_CC_ALG_ZSTD, rlen_u).max(rlen_u);
        let mut packed = vec![0u8; cap];
        let eff_level = if transposed && start < cold_end {
            SIFT_SCOPE_PACK_LEVEL
        } else {
            level
        };
        let mut clen = 0usize;
        let zst = sift_host_zstd_compress(
            zsrc.as_ptr(),
            rlen_u,
            eff_level,
            packed.as_mut_ptr(),
            cap,
            &mut clen,
            &mut eb,
        );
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
        out.extend_from_slice(slice::from_raw_parts(
            (&raw const sub).cast::<u8>(),
            size_of::<CScopeSubChunk>(),
        ));
        if compressed {
            out.extend_from_slice(&packed[..take as usize]);
        } else {
            out.extend_from_slice(&raw);
        }
        Ok((out, crc))
    }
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
        unsafe {
            crate::scope::store::read_section_into(
                raw_obj,
                off + at as u64,
                n as u64,
                full[at..].as_mut_ptr().cast(),
            )
        }?;
        at += n;
    }
    Ok(crc32c(&full))
}
struct PutPlannedChunkArgs<'a0, 'a1, 'a2, 'a3> {
    raw_obj: *const CSiftScopeSection,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    p: &'a0 CScopeStreamChunkPlan,
    cold_end: u64,
    spans: &'a1 [CScopePlaneSpan],
    level: i32,
    is_hot: bool,
    old_ctree: *mut CScopeChunkReader,
    ch: &'a2 mut CScopeKeyRangeChunk,
    patches: &'a3 mut Vec<CScopeSubIndexPatch>,
}
fn put_planned_chunk(
    PutPlannedChunkArgs {
        raw_obj,
        out,
        p,
        cold_end,
        spans,
        level,
        is_hot,
        old_ctree,
        ch,
        patches,
    }: PutPlannedChunkArgs<'_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let (cur_len, has_mark, _, _) = crate::scope::store::scope_write_meta(out);
        let copy_reused = |add_total: bool| -> Result<u64, SiftError> {
            let mut off = 0u64;
            sift_rs_f2b_copy_reused_chunk(
                out,
                old_ctree.cast(),
                p.old_off,
                p.old_len,
                is_hot,
                &mut off,
            )?;
            #[cfg(feature = "testing")]
            {
                let st = crate::scope::store::chunk::tree_types::sift_f2_scope_chunk_stats.as_ptr();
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
            {
                (*crate::scope::store::chunk::tree_types::sift_f2_scope_chunk_stats.as_ptr())
                    .last_total_chunks += 1;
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
            {
                (*crate::scope::store::chunk::tree_types::sift_f2_scope_chunk_stats.as_ptr())
                    .scope_chunks_rewritten += 1;
            }
            if (p.rlen as usize) <= SIFT_SCOPE_CHUNK_BYTES {
                let (blob, bcrc) =
                    pack_single_blob(raw_obj, p.off, p.rlen, cold_end, spans, level)?;
                let blen = blob.len() as u32;
                let off = if is_hot {
                    write_chunk(out, &blob)?
                } else {
                    crate::scope::store::write_scope_data(
                        out,
                        blob.as_ptr().cast(),
                        u64::from(blen),
                    )?;
                    cur_len
                };
                if has_mark {
                    sift_f2b_hook_write_mark(out, off, u64::from(blen), SEC_SCOPE_COW_CHUNK)?;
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
                crate::scope::store::pack_par::sift_rs_f2b_pack_subs_to(
                    crate::scope::store::pack_par::SiftRsF2bPackSubsToArgs {
                        raw_obj,
                        start: p.off,
                        raw_len: u64::from(p.rlen),
                        spans: spans.as_ptr(),
                        nspans: spans.len() as u32,
                        level,
                        out,
                        raw_crc_out: crc_ptr,
                        patch: &mut patch,
                        plen_out: &mut plen,
                    },
                )?;
                if plen > u64::from(u32::MAX) {
                    return Err(SiftError::limit(
                        "scope summary packed chunk exceeds 4 GiB limit",
                        "Use fewer keys per member or cluster the scope.",
                    ));
                }
                if has_mark && plen > 0 {
                    sift_f2b_hook_write_mark(out, cur_len, plen, SEC_SCOPE_COW_CHUNK)?;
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
}
pub(crate) struct PackStreamChunksArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) raw_obj: *const CSiftScopeSection,
    pub(crate) out: *mut crate::cube::abi::SiftScopeWriteC,
    pub(crate) segs: &'a0 [CScopeStreamSeg],
    pub(crate) hot_segs: &'a1 [CScopeStreamSeg],
    pub(crate) nchunks: u16,
    pub(crate) stream_end: u64,
    pub(crate) cold_end: u64,
    pub(crate) spans: &'a2 [CScopePlaneSpan],
    pub(crate) level: i32,
    pub(crate) is_hot: bool,
    pub(crate) old_ctree: *mut CScopeChunkReader,
    pub(crate) old_compact: bool,
    pub(crate) chunk_dirty: *const bool,
    pub(crate) chunks: &'a3 mut [CScopeKeyRangeChunk],
    pub(crate) patches: &'a4 mut Vec<CScopeSubIndexPatch>,
}
pub(crate) fn pack_stream_chunks(
    PackStreamChunksArgs {
        raw_obj,
        out,
        segs,
        hot_segs,
        nchunks,
        stream_end,
        cold_end,
        spans,
        level,
        is_hot,
        old_ctree,
        old_compact,
        chunk_dirty,
        chunks,
        patches,
    }: PackStreamChunksArgs<'_, '_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut plan = vec![CScopeStreamChunkPlan::default(); usize::from(nchunks)];
        let mut selected = [false; SIFT_SCOPE_CTREE_MAX_CHUNKS];
        for s in segs {
            if s.reused != 0 {
                selected[usize::from(s.reused - 1)] = true;
            }
        }
        let (_, _, has_mark_reused, ref_reused) = crate::scope::store::scope_write_meta(out);
        let stable_cow = ref_reused || has_mark_reused;
        let mut old_stream_off = if is_hot && !old_ctree.is_null() {
            (*old_ctree).cold_end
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
                return Err(SiftError::limit(
                    if is_hot {
                        "scope summary hot chunk exceeds 4 GiB limit"
                    } else {
                        "scope summary cold chunk exceeds 4 GiB limit"
                    }
                    .to_owned(),
                    "Use fewer keys per member or cluster the scope.",
                ));
            }
            let mut source_off = old_stream_off;
            let mut was: Option<CScopeKeyRangeChunk> = None;
            let mut can_reuse = false;
            let mut old_has_cow = false;
            let mut old_cow_ptr = ptr::null();
            if !old_ctree.is_null() {
                let oct = &*old_ctree;
                old_has_cow = !oct.cow.is_null();
                old_cow_ptr = oct.cow;
                let had = prev < usize::from(oct.hdr.nchunks) && (reused != 0 || !selected[prev]);
                if reused != 0 && prev < usize::from(oct.hdr.nchunks) {
                    source_off = if is_hot {
                        oct.cold_end + *oct.hot_start.add(prev)
                    } else {
                        *oct.cold_start.add(prev)
                    };
                }
                let dirty_bit = had && !chunk_dirty.is_null() && { *chunk_dirty.add(prev) };
                let dirty = dirty_bit
                    && !stable_cow
                    && (is_hot || !hot_segs.get(c).is_some_and(|hs| hs.has_keys));
                if had && !old_compact && !dirty {
                    let w = *oct.chunks.add(prev);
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
                    let oc = *oct.chunks.add(c);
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
                    sift_scope_cow_has_range(
                        old_cow_ptr,
                        old_off,
                        u64::from(old_len),
                        SEC_SCOPE_COW_CHUNK,
                    )
                }
            };
            let mut borrowed = false;
            if can_reuse && stable_cow && old_ref_ok {
                if reused > 0 {
                    borrowed = true;
                } else {
                    let same = crate::cube::pool::sift_scpool_find_source(
                        raw_obj.cast(),
                        s_off,
                        s_raw,
                        old_ctree.cast(),
                    ) == Some(source_off);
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
        if nsmall < 2 || !crate::scope::store::pack_par::sift_scope_pack_par_ready(nsmall) {
            for c in 0..usize::from(nchunks) {
                if sift_f2b_hook_write_stopped(&*out) {
                    return Ok(false);
                }
                put_planned_chunk(PutPlannedChunkArgs {
                    raw_obj,
                    out,
                    p: &plan[c],
                    cold_end,
                    spans,
                    level,
                    is_hot,
                    old_ctree,
                    ch: &mut chunks[c],
                    patches,
                })?;
            }
            return Ok(true);
        }
        let mut c0 = 0usize;
        let nc = usize::from(nchunks);
        while c0 < nc {
            if sift_f2b_hook_write_stopped(&*out) {
                return Ok(false);
            }
            if (plan[c0].rlen as usize) > SIFT_SCOPE_CHUNK_BYTES {
                put_planned_chunk(PutPlannedChunkArgs {
                    raw_obj,
                    out,
                    p: &plan[c0],
                    cold_end,
                    spans,
                    level,
                    is_hot,
                    old_ctree,
                    ch: &mut chunks[c0],
                    patches,
                })?;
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
                    put_planned_chunk(PutPlannedChunkArgs {
                        raw_obj,
                        out,
                        p: &plan[c],
                        cold_end,
                        spans,
                        level,
                        is_hot,
                        old_ctree,
                        ch: &mut chunks[c],
                        patches,
                    })?;
                }
            } else {
                crate::scope::store::pack_par_small::sift_rs_f2b_pack_small_run(
                    crate::scope::store::pack_par_small::SiftRsF2bPackSmallRunArgs {
                        raw_obj,
                        out,
                        plan_ptr: plan[c0..].as_mut_ptr(),
                        nplan: (c1 - c0) as u16,
                        cold_end,
                        spans_ptr: spans.as_ptr(),
                        nspans: spans.len() as u32,
                        level,
                        is_hot,
                        old_ctree,
                        chunks_ptr: chunks[c0..].as_mut_ptr(),
                    },
                )?;
            }
            c0 = c1;
        }
        Ok(true)
    }
}

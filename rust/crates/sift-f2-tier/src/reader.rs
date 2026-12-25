//! Selective range-coalescing reader (`RemotePartReader`) for `.siftpart` v1
//! and Format 2.4 v2 objects (both inline and hierarchical `SF2I` B-trees),
//! with verify-before-publish cache staging and cache-slot generation tracking
//! matching `src/col/f2/tier/tier.c`.

use crate::cache::{FileCache, ReadStage, TierReadReq};
use crate::crypto::crc32c_extend;
use crate::obj::{
    ByteRange, ParsedV2IdxBlock, header_names_ref, parse_base_tail, parse_header,
    parse_v2_idx_block, parse_v2_root, range_within, ranges_cover,
};
use crate::store::{ObjectStore, RangeGet};
use crate::wire::{
    RemoteIdxEntry, RemotePartHeader, RemoteRange, SIFT_REMOTE_V2_ROOT_MAX,
    SIFT_TIER_MAX_RUN_BYTES, TierPartRef, key_ok,
};
use crate::{TierError, TierResult};

const LEAF_CACHE_SLOTS: usize = 4;

#[derive(Clone, Debug)]
struct LeafCacheEntry {
    blk_off: u64,
    ranges: Vec<RemoteRange>,
    used: u64,
}

/// Open remote `.siftpart` reader supporting v1 and v2 (inline + hierarchical
/// `SF2I` B-tree) with selective range coalescing and verify-before-publish.
#[derive(Clone, Debug)]
pub struct RemotePartReader {
    key: String,
    part_ref: TierPartRef,
    header: RemotePartHeader,
    image: Vec<u8>,
    ranges: Vec<RemoteRange>,
    verified_gen: Vec<u64>,
    index_levels: u16,
    root_entries: Vec<RemoteIdxEntry>,
    leaf_cache: Vec<LeafCacheEntry>,
    leaf_clock: u64,
}

impl RemotePartReader {
    /// Opens a remote `.siftpart` object (v2 uses a single bounded root GET).
    pub fn open(
        store: &dyn ObjectStore,
        cache: Option<&mut FileCache>,
        key: &str,
        part_ref: &TierPartRef,
    ) -> TierResult<Self> {
        if !key_ok(key) {
            return Err(TierError::arg(format!("{key} is not an object name")));
        }
        if part_ref.is_v2() {
            Self::open_v2(store, cache, key, part_ref)
        } else {
            Self::open_base(store, cache, key, part_ref)
        }
    }

    fn fetch_staged(
        store: &dyn ObjectStore,
        cache: Option<&mut FileCache>,
        key: &str,
        r: &TierPartRef,
        off: u64,
        len: u64,
        stage: &mut ReadStage,
    ) -> TierResult<Vec<u8>> {
        match cache {
            Some(c) => c.read_staged(store, key, r, off, len, stage),
            None => store.get_range(key, off, len),
        }
    }

    fn open_v2(
        store: &dyn ObjectStore,
        mut cache: Option<&mut FileCache>,
        key: &str,
        r: &TierPartRef,
    ) -> TierResult<Self> {
        let v2 = r
            .v2()
            .ok_or_else(|| TierError::mismatch("v2 ref missing root locator"))?;
        if v2.root_len == 0
            || v2.root_len > SIFT_REMOTE_V2_ROOT_MAX
            || v2.root_off.saturating_add(u64::from(v2.root_len)) != r.byte_len
        {
            return Err(TierError::mismatch(
                "the directory names a v2 object with an invalid metadata root",
            ));
        }
        let mut stage = ReadStage::new();
        let root_bytes = Self::fetch_staged(
            store,
            cache.as_deref_mut(),
            key,
            r,
            v2.root_off,
            u64::from(v2.root_len),
            &mut stage,
        )?;
        let parsed = match parse_v2_root(&root_bytes, r)
            .and_then(|p| header_names_ref(&p.header, r, key).map(|()| p))
        {
            Ok(p) => {
                if let Some(c) = cache {
                    c.stage_commit(r, &mut stage);
                }
                p
            }
            Err(err) => {
                if let Some(c) = cache {
                    c.stage_abort(r, &mut stage, v2.root_off, u64::from(v2.root_len));
                }
                return Err(err);
            }
        };
        let verified_gen = if parsed.root_meta.index_levels == 0 {
            vec![0u64; parsed.inline_ranges.len()]
        } else {
            Vec::new()
        };
        Ok(Self {
            key: key.to_owned(),
            part_ref: *r,
            header: parsed.header,
            image: parsed.image,
            ranges: parsed.inline_ranges,
            verified_gen,
            index_levels: parsed.root_meta.index_levels,
            root_entries: parsed.root_entries,
            leaf_cache: Vec::with_capacity(LEAF_CACHE_SLOTS),
            leaf_clock: 0,
        })
    }

    fn open_base(
        store: &dyn ObjectStore,
        mut cache: Option<&mut FileCache>,
        key: &str,
        r: &TierPartRef,
    ) -> TierResult<Self> {
        let prefix_len = RemotePartHeader::WIRE_SIZE as u64 + u64::from(r.header_len);
        if r.byte_len < prefix_len {
            return Err(TierError::mismatch(
                "the directory names an object shorter than its header and image",
            ));
        }
        let mut stage = ReadStage::new();
        let prefix = Self::fetch_staged(
            store,
            cache.as_deref_mut(),
            key,
            r,
            0,
            prefix_len,
            &mut stage,
        )?;
        let hdr = match parse_header(&prefix[..RemotePartHeader::WIRE_SIZE])
            .and_then(|h| header_names_ref(&h, r, key).map(|()| h))
            .and_then(|h| {
                let img = &prefix[RemotePartHeader::WIRE_SIZE..];
                if crc32c_extend(0, img) != h.image_crc32c {
                    Err(TierError::corrupt(format!(
                        "the header image of object {key} has the wrong checksum"
                    )))
                } else {
                    Ok(h)
                }
            }) {
            Ok(h) => {
                if let Some(c) = cache.as_deref_mut() {
                    c.stage_commit(r, &mut stage);
                }
                h
            }
            Err(err) => {
                if let Some(c) = cache {
                    c.stage_abort(r, &mut stage, 0, prefix_len);
                }
                return Err(err);
            }
        };
        let image = prefix[RemotePartHeader::WIRE_SIZE..].to_vec();

        let tail_len = hdr.total_len - hdr.footer_off;
        let tail = Self::fetch_staged(
            store,
            cache.as_deref_mut(),
            key,
            r,
            hdr.footer_off,
            tail_len,
            &mut stage,
        )?;
        let ranges = match parse_base_tail(&hdr, &tail) {
            Ok(rngs) => {
                if let Some(c) = cache {
                    c.stage_commit(r, &mut stage);
                }
                rngs
            }
            Err(err) => {
                if let Some(c) = cache {
                    c.stage_abort(r, &mut stage, hdr.footer_off, tail_len);
                }
                return Err(err);
            }
        };
        let verified_gen = vec![0u64; ranges.len()];
        Ok(Self {
            key: key.to_owned(),
            part_ref: *r,
            header: hdr,
            image,
            ranges,
            verified_gen,
            index_levels: 0,
            root_entries: Vec::new(),
            leaf_cache: Vec::new(),
            leaf_clock: 0,
        })
    }

    pub fn header(&self) -> &RemotePartHeader {
        &self.header
    }

    pub fn image(&self) -> &[u8] {
        &self.image
    }

    pub fn part_ref(&self) -> &TierPartRef {
        &self.part_ref
    }

    pub fn index_levels(&self) -> u16 {
        self.index_levels
    }

    #[inline]
    fn stream_base(&self) -> u64 {
        if self.part_ref.is_v2() {
            0
        } else {
            RemotePartHeader::WIRE_SIZE as u64 + u64::from(self.header.header_len)
        }
    }

    fn range_verified_resident(&self, cache: Option<&FileCache>, idx: usize) -> bool {
        let Some(c) = cache else {
            return false;
        };
        if idx >= self.verified_gen.len() || self.verified_gen[idx] == 0 {
            return false;
        }
        let g = &self.ranges[idx];
        let cur = c.slot_gen(&self.part_ref, self.stream_base() + g.off, u64::from(g.len));
        cur != 0 && cur == self.verified_gen[idx]
    }

    fn find_v2_leaf(
        &mut self,
        store: &dyn ObjectStore,
        mut cache: Option<&mut FileCache>,
        off: u64,
    ) -> TierResult<Vec<RemoteRange>> {
        let mut ents = self.root_entries.clone();
        for lvl in (1..=self.index_levels).rev() {
            let idx = ents.partition_point(|e| e.last_end <= off);
            if idx >= ents.len() || ents[idx].first_off > off {
                return Err(TierError::corrupt(format!(
                    "bytes at {off} of v2 object {} are in no index leaf",
                    self.key
                )));
            }
            let target = ents[idx];
            if lvl == 1
                && let Some(pos) = self
                    .leaf_cache
                    .iter()
                    .position(|c| c.blk_off == target.blk_off)
            {
                self.leaf_clock += 1;
                self.leaf_cache[pos].used = self.leaf_clock;
                return Ok(self.leaf_cache[pos].ranges.clone());
            }
            let mut stage = ReadStage::new();
            let buf = Self::fetch_staged(
                store,
                cache.as_deref_mut(),
                &self.key,
                &self.part_ref,
                target.blk_off,
                u64::from(target.blk_len),
                &mut stage,
            )?;
            let parsed = match parse_v2_idx_block(
                &buf,
                lvl - 1,
                target.blk_crc32c,
                self.header.stream_len,
            ) {
                Ok(p) => {
                    if let Some(c) = cache.as_deref_mut() {
                        c.stage_commit(&self.part_ref, &mut stage);
                    }
                    p
                }
                Err(err) => {
                    if let Some(c) = cache {
                        c.stage_abort(
                            &self.part_ref,
                            &mut stage,
                            target.blk_off,
                            u64::from(target.blk_len),
                        );
                    }
                    return Err(err);
                }
            };
            match parsed {
                ParsedV2IdxBlock::Leaf(ranges) => {
                    self.leaf_clock += 1;
                    let entry = LeafCacheEntry {
                        blk_off: target.blk_off,
                        ranges: ranges.clone(),
                        used: self.leaf_clock,
                    };
                    if self.leaf_cache.len() < LEAF_CACHE_SLOTS {
                        self.leaf_cache.push(entry);
                    } else if let Some((slot, _)) = self
                        .leaf_cache
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, e)| e.used)
                    {
                        self.leaf_cache[slot] = entry;
                    }
                    return Ok(ranges);
                }
                ParsedV2IdxBlock::Interior(next_ents) => {
                    ents = next_ents;
                }
            }
        }
        Err(TierError::corrupt("v2 index traversal failed"))
    }

    fn verify_run(
        &mut self,
        store: &dyn ObjectStore,
        mut cache: Option<&mut FileCache>,
        ranges: &[RemoteRange],
        first: usize,
        last: usize,
        track_gen: bool,
    ) -> TierResult<Vec<u8>> {
        let start = ranges[first].off;
        let bytes = ranges[last].end() - start;
        let obj_off = self.stream_base() + start;
        let mut stage = ReadStage::new();
        let whole = Self::fetch_staged(
            store,
            cache.as_deref_mut(),
            &self.key,
            &self.part_ref,
            obj_off,
            bytes,
            &mut stage,
        )?;
        for (idx, g) in ranges[first..=last].iter().enumerate() {
            let rel = (g.off - start) as usize;
            if crc32c_extend(0, &whole[rel..rel + g.len as usize]) != g.crc32c {
                if let Some(c) = cache {
                    c.stage_abort(&self.part_ref, &mut stage, obj_off, bytes);
                }
                return Err(TierError::corrupt(format!(
                    "range {} of object {} has the wrong checksum",
                    first + idx,
                    self.key
                )));
            }
        }
        if let Some(c) = cache {
            c.stage_commit(&self.part_ref, &mut stage);
            if track_gen {
                for (i, g) in ranges[first..=last].iter().enumerate() {
                    let gi = first + i;
                    if gi < self.verified_gen.len() {
                        self.verified_gen[gi] = c.slot_gen(
                            &self.part_ref,
                            self.stream_base() + g.off,
                            u64::from(g.len),
                        );
                    }
                }
            }
        }
        Ok(whole)
    }

    /// Reads `[off, off + len)` from the part stream, verifying every covering
    /// range's CRC32C (`sift_tier_remote_read`).
    pub fn read(
        &mut self,
        store: &dyn ObjectStore,
        mut cache: Option<&mut FileCache>,
        off: u64,
        len: u64,
    ) -> TierResult<Vec<u8>> {
        if !range_within(off, len, self.header.stream_len) {
            return Err(TierError::arg(format!(
                "the range [{off}, +{len}) is outside the stream of {} bytes",
                self.header.stream_len
            )));
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut dst = vec![0u8; len as usize];
        if self.index_levels > 0 {
            self.read_v2_hier(store, cache, off, len, &mut dst)?;
            return Ok(dst);
        }

        let (first, count) = ranges_cover(&self.ranges, off, len);
        let mut at = off;
        let end_req = off + len;
        let mut i = first;
        while i < first + count && at < end_req && self.ranges[i].off <= at {
            let mut last = i;
            let mut run_end = self.ranges[i].end();
            let verified = self.range_verified_resident(cache.as_deref(), i);
            while last + 1 < first + count
                && self.range_verified_resident(cache.as_deref(), last + 1) == verified
                && self.ranges[last + 1].off == run_end
                && run_end + u64::from(self.ranges[last + 1].len) - self.ranges[i].off
                    <= u64::from(SIFT_TIER_MAX_RUN_BYTES)
            {
                last += 1;
                run_end = self.ranges[last].end();
            }
            let to = end_req.min(run_end);
            let slice_out = &mut dst[(at - off) as usize..(to - off) as usize];
            if verified && let Some(c) = cache.as_deref_mut() {
                let mut stage = ReadStage::new();
                let obj_off = self.stream_base() + at;
                let got = c.read_staged(
                    store,
                    &self.key,
                    &self.part_ref,
                    obj_off,
                    to - at,
                    &mut stage,
                )?;
                if stage.had_miss {
                    c.stage_abort(&self.part_ref, &mut stage, obj_off, to - at);
                    for g in &mut self.verified_gen[i..=last] {
                        *g = 0;
                    }
                    let ranges_clone = self.ranges[i..=last].to_vec();
                    let start = ranges_clone[0].off;
                    let whole =
                        self.verify_run(store, Some(c), &ranges_clone, 0, last - i, false)?;
                    for k in i..=last {
                        let g = &self.ranges[k];
                        self.verified_gen[k] = c.slot_gen(
                            &self.part_ref,
                            self.stream_base() + g.off,
                            u64::from(g.len),
                        );
                    }
                    slice_out.copy_from_slice(&whole[(at - start) as usize..(to - start) as usize]);
                } else {
                    slice_out.copy_from_slice(&got);
                }
            } else {
                let run_ranges = self.ranges.clone();
                let start = run_ranges[i].off;
                let whole =
                    self.verify_run(store, cache.as_deref_mut(), &run_ranges, i, last, true)?;
                slice_out.copy_from_slice(&whole[(at - start) as usize..(to - start) as usize]);
            }
            at = to;
            i = last + 1;
        }
        if at < end_req {
            return Err(TierError::corrupt(format!(
                "bytes {at} to {end_req} of stream {} are in no range with a checksum",
                self.key
            )));
        }
        Ok(dst)
    }

    fn read_v2_hier(
        &mut self,
        store: &dyn ObjectStore,
        mut cache: Option<&mut FileCache>,
        off: u64,
        len: u64,
        dst: &mut [u8],
    ) -> TierResult<()> {
        let end_req = off + len;
        let mut at = off;
        while at < end_req {
            let leaf = self.find_v2_leaf(store, cache.as_deref_mut(), at)?;
            let (first, count) = ranges_cover(&leaf, at, end_req - at);
            if count == 0 || leaf[first].off > at {
                return Err(TierError::corrupt(format!(
                    "bytes {at} to {end_req} of stream {} are in no range with a checksum",
                    self.key
                )));
            }
            let mut i = first;
            while i < first + count && at < end_req && leaf[i].off <= at {
                let mut last = i;
                let mut run_end = leaf[i].end();
                while last + 1 < first + count
                    && leaf[last + 1].off == run_end
                    && run_end + u64::from(leaf[last + 1].len) - leaf[i].off
                        <= u64::from(SIFT_TIER_MAX_RUN_BYTES)
                {
                    last += 1;
                    run_end = leaf[last].end();
                }
                let to = end_req.min(run_end);
                let start = leaf[i].off;
                let whole = self.verify_run(store, cache.as_deref_mut(), &leaf, i, last, false)?;
                dst[(at - off) as usize..(to - off) as usize]
                    .copy_from_slice(&whole[(at - start) as usize..(to - start) as usize]);
                at = to;
                i = last + 1;
            }
        }
        Ok(())
    }

    /// Selective range-coalescing batch read across multiple requested stream
    /// ranges (`sift_tier_remote_read_ranges`), minimizing GET count while
    /// verifying every covering `RemoteRange` CRC32C.
    pub fn read_ranges(
        &mut self,
        store: &dyn ObjectStore,
        mut cache: Option<&mut FileCache>,
        reqs: &[ByteRange],
    ) -> TierResult<Vec<Vec<u8>>> {
        if reqs.is_empty() {
            return Ok(Vec::new());
        }
        if reqs.len() == 1 || self.index_levels > 0 {
            let mut out = Vec::with_capacity(reqs.len());
            for req in reqs {
                out.push(self.read(store, cache.as_deref_mut(), req.off, req.len)?);
            }
            return Ok(out);
        }

        let spans = self.coalesce_covering_spans(reqs)?;
        let mut results: Vec<Vec<u8>> = reqs.iter().map(|r| vec![0u8; r.len as usize]).collect();
        if spans.is_empty() {
            return Ok(results);
        }

        let base = self.stream_base();
        let mut stage = ReadStage::new();
        let span_bufs: Vec<Vec<u8>> = if let Some(c) = cache.as_deref_mut() {
            let read_reqs: Vec<TierReadReq> = spans
                .iter()
                .map(|&(f, l)| {
                    let off = self.ranges[f].off;
                    let len = self.ranges[l].end() - off;
                    TierReadReq {
                        off: base + off,
                        len,
                    }
                })
                .collect();
            c.read_batch_staged(store, &self.key, &self.part_ref, &read_reqs, &mut stage)?
        } else if spans.len() == 1 {
            let (f, l) = spans[0];
            let off = self.ranges[f].off;
            let len = self.ranges[l].end() - off;
            vec![store.get_range(&self.key, base + off, len)?]
        } else {
            let rgets: Vec<RangeGet<'_>> = spans
                .iter()
                .map(|&(f, l)| {
                    let off = self.ranges[f].off;
                    let len = self.ranges[l].end() - off;
                    RangeGet {
                        key: &self.key,
                        off: base + off,
                        len,
                    }
                })
                .collect();
            store.get_ranges(&rgets)?
        };

        for (&(first, last), buf) in spans.iter().zip(span_bufs.iter()) {
            let span_off = self.ranges[first].off;
            for j in first..=last {
                let g = &self.ranges[j];
                let rel = (g.off - span_off) as usize;
                if crc32c_extend(0, &buf[rel..rel + g.len as usize]) != g.crc32c {
                    if let Some(c) = cache {
                        c.stage_abort(&self.part_ref, &mut stage, 0, 0);
                        for &(sf, sl) in &spans {
                            let off = self.ranges[sf].off;
                            let len = self.ranges[sl].end() - off;
                            c.forget(&self.part_ref, base + off, len);
                        }
                    }
                    return Err(TierError::corrupt(format!(
                        "range {j} of object {} has the wrong checksum",
                        self.key
                    )));
                }
            }
        }

        if let Some(c) = cache {
            c.stage_commit(&self.part_ref, &mut stage);
            for &(first, last) in &spans {
                for j in first..=last {
                    let g = &self.ranges[j];
                    if j < self.verified_gen.len() {
                        self.verified_gen[j] =
                            c.slot_gen(&self.part_ref, base + g.off, u64::from(g.len));
                    }
                }
            }
        }

        for (&(first, last), buf) in spans.iter().zip(span_bufs.iter()) {
            let span_off = self.ranges[first].off;
            let span_end = self.ranges[last].end();
            for (ri, req) in reqs.iter().enumerate() {
                if req.len == 0 {
                    continue;
                }
                let a = span_off.max(req.off);
                let z = span_end.min(req.off + req.len);
                if a < z {
                    let dst_off = (a - req.off) as usize;
                    let src_off = (a - span_off) as usize;
                    let n = (z - a) as usize;
                    results[ri][dst_off..dst_off + n].copy_from_slice(&buf[src_off..src_off + n]);
                }
            }
        }
        Ok(results)
    }

    fn coalesce_covering_spans(&self, reqs: &[ByteRange]) -> TierResult<Vec<(usize, usize)>> {
        let mut covers: Vec<(usize, usize)> = Vec::new();
        for req in reqs {
            if req.len == 0 {
                continue;
            }
            if !range_within(req.off, req.len, self.header.stream_len) {
                return Err(TierError::arg(format!(
                    "a read is outside the stream of object {}",
                    self.key
                )));
            }
            let (first, nr) = ranges_cover(&self.ranges, req.off, req.len);
            let mut end = req.off;
            for r in &self.ranges[first..first + nr] {
                if r.off > end {
                    break;
                }
                end = r.end();
            }
            if end < req.off + req.len {
                return Err(TierError::corrupt(format!(
                    "a read of object {} has bytes without a checksum",
                    self.key
                )));
            }
            covers.push((first, first + nr - 1));
        }
        covers.sort_by_key(|&(first, _)| first);

        let mut spans: Vec<(usize, usize)> = Vec::new();
        let mut next_idx = 0usize;
        let mut span_bytes = 0u64;
        for (first, last) in covers {
            let start_j = next_idx.max(first);
            for j in start_j..=last {
                let g = &self.ranges[j];
                let can_join = spans.last().is_some_and(|&(_, prev_last)| {
                    prev_last + 1 == j
                        && self.ranges[prev_last].end() == g.off
                        && span_bytes + u64::from(g.len) <= u64::from(SIFT_TIER_MAX_RUN_BYTES)
                });
                if can_join {
                    if let Some(s) = spans.last_mut() {
                        s.1 = j;
                    }
                    span_bytes += u64::from(g.len);
                } else {
                    spans.push((j, j));
                    span_bytes = u64::from(g.len);
                }
                next_idx = j + 1;
            }
        }
        Ok(spans)
    }
}

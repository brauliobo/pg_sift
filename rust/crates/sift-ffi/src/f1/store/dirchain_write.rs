//! Live C-ABI cutover for the write/plan paths of `src/core/f1/dirchain/dirchain.c` (deleted),
//! backed by `sift-f1-store`.

use crate::f1::store::shims::{
    sift_f1c_err_no_free_below_try, sift_f1c_init_page_image, sift_f1c_set_page_used,
    sift_f1c_write_new_pages_try,
};
use crate::f1::store::store::rel_name;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use std::collections::HashMap;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::wire::SiftPageType;
use sift_host::SiftError;

use crate::f1::common::err_from_buf;
use crate::f1::common::limit_err;
use crate::f1::consts::SIFT_BLCKSZ;
use crate::f1::consts::SIFT_PAGE_DATA_OFFSET;
use crate::f1::store::dirchain::{leaf_cap, root_cap};
use crate::f1::store::freelist::{alloc_blocks_below_rs, alloc_blocks_rs, free_blocks_below_rs};
use crate::f1::store::types::CSiftChainRef;
use crate::f1::store::types::CSiftDirChain;
use crate::f1::store::types::CSiftDirInner;
use crate::f1::store::types::CSiftDirPart;
use crate::f1::store::types::CSiftExtent;
use crate::f1::store::types::CSiftSegEntry;
use crate::ffi_guard;
use sift_abi::format::SIFT_BOUND_BYTES;

use crate::f1::consts::MAX_GENERIC_XLOG_PAGES;
const BELOW_STRICT: i32 = 0;
const BELOW_DEFER: i32 = 2;

fn no_free_below_err(index: *mut c_void, below: u32) -> SiftError {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: raises exact ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE via SIFT_HOST_TRY so saved_err preserves SQLSTATE.
    let st = unsafe { sift_f1c_err_no_free_below_try(index, below, &mut eb) };
    err_from_buf(st, &eb)
}

#[derive(Copy, Clone)]
struct GenPos {
    generation: u64,
    pos: usize,
}

struct ChainOut {
    index: *mut c_void,
    metabuf: i32,
    version: u64,
    below: u32,
    fallback: bool,
    refs: Vec<CSiftChainRef>,
    pending_blks: [u32; MAX_GENERIC_XLOG_PAGES],
    pending_imgs: Box<[[u8; SIFT_BLCKSZ]; MAX_GENERIC_XLOG_PAGES]>,
    npending: usize,
}

impl ChainOut {
    fn new(index: *mut c_void, metabuf: i32, version: u64, below: u32) -> Self {
        Self {
            index,
            metabuf,
            version,
            below,
            fallback: false,
            refs: Vec::new(),
            pending_blks: [INVALID_BLOCK_NUMBER; MAX_GENERIC_XLOG_PAGES],
            pending_imgs: Box::new([[0u8; SIFT_BLCKSZ]; MAX_GENERIC_XLOG_PAGES]),
            npending: 0,
        }
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        if self.npending == 0 {
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: logs `npending` full page images into new buffers under SIFT_HOST_TRY.
        let st = unsafe {
            sift_f1c_write_new_pages_try(
                self.index,
                self.pending_blks.as_ptr(),
                self.pending_imgs.as_ptr().cast::<u8>(),
                self.npending as i32,
                &mut eb,
            )
        };
        self.npending = 0;
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    }

    fn alloc_page(&mut self, ptype: SiftPageType) -> Result<(u32, usize), SiftError> {
        if self.npending == MAX_GENERIC_XLOG_PAGES {
            self.flush()?;
        }
        let mut got = 0u32;
        let blk = if self.below != INVALID_BLOCK_NUMBER {
            let b = alloc_blocks_below_rs(self.index, self.metabuf, 1, 1, self.below, &mut got)?;
            if b == INVALID_BLOCK_NUMBER {
                if self.fallback {
                    alloc_blocks_rs(self.index, self.metabuf, 1, 1, &mut got)?
                } else {
                    return Err(no_free_below_err(self.index, self.below));
                }
            } else {
                b
            }
        } else {
            alloc_blocks_rs(self.index, self.metabuf, 1, 1, &mut got)?
        };
        let slot = self.npending;
        self.pending_blks[slot] = blk;
        // SAFETY: initializes PG page header and opaque special space.
        unsafe {
            sift_f1c_init_page_image(
                self.pending_imgs[slot].as_mut_ptr(),
                ptype as u16,
                self.version,
            )
        };
        self.npending += 1;
        Ok((blk, slot))
    }

    fn put_leaf(
        &mut self,
        segs: &[CSiftSegEntry],
        g: &[CSiftDirPart],
        a: usize,
        b: usize,
    ) -> Result<(), SiftError> {
        let (blk, slot) = self.alloc_page(SiftPageType::DirLeaf)?;
        let first = g[a].first;
        let leaf_n = g[b - 1].first + g[b - 1].n - first;
        let img = &mut self.pending_imgs[slot];
        img[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + 4]
            .copy_from_slice(&leaf_n.to_le_bytes());
        img[SIFT_PAGE_DATA_OFFSET + 4..SIFT_PAGE_DATA_OFFSET + 8]
            .copy_from_slice(&0u32.to_le_bytes());
        let dst_off = SIFT_PAGE_DATA_OFFSET + 8;
        let byte_len = (leaf_n as usize) * size_of::<CSiftSegEntry>();
        // SAFETY: copies `leaf_n` segment entries into page payload.
        unsafe {
            ptr::copy_nonoverlapping(
                segs.as_ptr().add(first as usize).cast::<u8>(),
                img.as_mut_ptr().add(dst_off),
                byte_len,
            );
            sift_f1c_set_page_used(img.as_mut_ptr(), 8 + byte_len as u32);
        }
        for item in &g[a..b] {
            self.refs.push(CSiftChainRef {
                blk,
                n: item.n as u16,
                at: (item.first - first) as u16,
                generation: self.version,
                lineage: item.lineage,
                lo: item.lo,
            });
        }
        Ok(())
    }

    fn put_leaves(
        &mut self,
        segs: &[CSiftSegEntry],
        g: &[CSiftDirPart],
        mut a: usize,
        b: usize,
    ) -> Result<(), SiftError> {
        let lcap = leaf_cap();
        while a < b {
            let mut e = a;
            let mut used = 0u32;
            while e < b && used + g[e].n <= lcap {
                used += g[e].n;
                e += 1;
            }
            self.put_leaf(segs, g, a, e)?;
            a = e;
        }
        Ok(())
    }

    fn put_refs(
        &mut self,
        refs: &[CSiftChainRef],
        from: usize,
        to: usize,
        level: u32,
    ) -> Result<u32, SiftError> {
        let (blk, slot) = self.alloc_page(SiftPageType::DirRoot)?;
        let nrefs = (to - from) as u32;
        let nsegs: u32 = refs[from..to].iter().map(|r| u32::from(r.n)).sum();
        let img = &mut self.pending_imgs[slot];
        img[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + 4].copy_from_slice(&nrefs.to_le_bytes());
        img[SIFT_PAGE_DATA_OFFSET + 4..SIFT_PAGE_DATA_OFFSET + 8]
            .copy_from_slice(&nsegs.to_le_bytes());
        img[SIFT_PAGE_DATA_OFFSET + 8..SIFT_PAGE_DATA_OFFSET + 12]
            .copy_from_slice(&level.to_le_bytes());
        img[SIFT_PAGE_DATA_OFFSET + 12..SIFT_PAGE_DATA_OFFSET + 16]
            .copy_from_slice(&0u32.to_le_bytes());
        let dst_off = SIFT_PAGE_DATA_OFFSET + 16;
        let byte_len = (nrefs as usize) * size_of::<CSiftChainRef>();
        // SAFETY: copies `nrefs` references into page payload.
        unsafe {
            ptr::copy_nonoverlapping(
                refs.as_ptr().add(from).cast::<u8>(),
                img.as_mut_ptr().add(dst_off),
                byte_len,
            );
            sift_f1c_set_page_used(img.as_mut_ptr(), 16 + byte_len as u32);
        }
        Ok(blk)
    }

    fn put_interiors(
        &mut self,
        inner: &mut Vec<CSiftChainRef>,
        from: usize,
        to: usize,
    ) -> Result<(), SiftError> {
        let n = to - from;
        let rcap = root_cap() as usize;
        let pages = n.div_ceil(rcap);
        for i in 0..pages {
            let lo = from + (n * i) / pages;
            let hi = from + (n * (i + 1)) / pages;
            let refs_copy: Vec<CSiftChainRef> = self.refs[lo..hi].to_vec();
            let blk = self.put_refs(&refs_copy, 0, refs_copy.len(), 1)?;
            let sum_n: u16 = refs_copy.iter().map(|r| r.n).sum();
            inner.push(CSiftChainRef {
                blk,
                n: sum_n,
                at: 0,
                generation: self.version,
                lineage: 0,
                lo: refs_copy[0].lo,
            });
        }
        Ok(())
    }
}

#[inline]
fn interiors_for(from: usize, to: usize) -> usize {
    (to - from).div_ceil(root_cap() as usize)
}

fn fresh_groups(g: &mut Vec<CSiftDirPart>, a: usize, b: usize) {
    let lcap = leaf_cap() as usize;
    let pieces = (b - a).div_ceil(lcap);
    for i in 0..pieces {
        let start = a + ((b - a) * i) / pieces;
        let end = a + ((b - a) * (i + 1)) / pieces;
        g.push(CSiftDirPart {
            lineage: 0,
            first: start as u32,
            n: (end - start) as u32,
            lo: [0u8; SIFT_BOUND_BYTES],
        });
    }
}

fn find_gen(by_gen: &[GenPos], generation: u64) -> Option<usize> {
    by_gen
        .binary_search_by_key(&generation, |gp| gp.generation)
        .ok()
        .map(|idx| by_gen[idx].pos)
}

fn dir_groups(
    old_leaves: &[CSiftChainRef],
    oldsegs: &[CSiftSegEntry],
    segs: &[CSiftSegEntry],
    by_gen: &[GenPos],
    head: usize,
    parts: &[CSiftDirPart],
) -> Vec<CSiftDirPart> {
    let lcap = leaf_cap() as usize;
    let mut g = Vec::with_capacity(head / lcap.max(1) + 2 * old_leaves.len() + parts.len() + 3);
    let mut pos = 0usize;
    let mut off = 0usize;
    for r in old_leaves {
        if r.lineage != 0 {
            break;
        }
        let rn = usize::from(r.n);
        if let Some(hit) = find_gen(by_gen, oldsegs[off].generation)
            && rn * 2 >= lcap
            && hit >= pos
            && hit + rn <= head
            && segs[hit..hit + rn] == oldsegs[off..off + rn]
        {
            fresh_groups(&mut g, pos, hit);
            g.push(CSiftDirPart {
                lineage: 0,
                first: hit as u32,
                n: rn as u32,
                lo: [0u8; SIFT_BOUND_BYTES],
            });
            pos = hit + rn;
        }
        off += rn;
    }
    fresh_groups(&mut g, pos, head);
    g.extend_from_slice(parts);
    g
}

fn group_of(
    g: &[CSiftDirPart],
    by_gen: &[GenPos],
    segs: &[CSiftSegEntry],
    oldsegs_slice: &[CSiftSegEntry],
    r: &CSiftChainRef,
) -> Option<usize> {
    let hit = find_gen(by_gen, oldsegs_slice[0].generation)?;
    let at = g.binary_search_by_key(&(hit as u32), |p| p.first).ok()?;
    let rn = usize::from(r.n);
    if g[at].n as usize != rn
        || g[at].lineage != r.lineage
        || g[at].lo != r.lo
        || segs[g[at].first as usize..g[at].first as usize + rn] != oldsegs_slice[..rn]
    {
        return None;
    }
    Some(at)
}

struct OldLeaf {
    ref0: usize,
    nref: usize,
    g0: isize,
    size: u32,
    keep: bool,
}

fn open_entries(g: &[CSiftDirPart], keep_ref: &[i32], mut at: isize, dir: isize) -> u32 {
    let mut n = 0u32;
    while at >= 0 && (at as usize) < g.len() && keep_ref[at as usize] < 0 {
        n += g[at as usize].n;
        at += dir;
    }
    n
}

fn plan_keep(
    old_leaves: &[CSiftChainRef],
    oldsegs: &[CSiftSegEntry],
    segs: &[CSiftSegEntry],
    by_gen: &[GenPos],
    g: &[CSiftDirPart],
    below: u32,
    keep_ref: &mut [i32],
) {
    let mut leaves: Vec<OldLeaf> = Vec::with_capacity(old_leaves.len());
    let mut off = 0usize;
    let mut k = 0usize;
    while k < old_leaves.len() {
        let ref0 = k;
        let blk0 = old_leaves[ref0].blk;
        let mut l = OldLeaf {
            ref0,
            nref: 0,
            g0: -1,
            size: 0,
            keep: !(below != INVALID_BLOCK_NUMBER && blk0 >= below),
        };
        while k < old_leaves.len() && old_leaves[k].blk == blk0 {
            let rn = usize::from(old_leaves[k].n);
            let at = if l.keep {
                group_of(g, by_gen, segs, &oldsegs[off..off + rn], &old_leaves[k])
                    .map_or(-1isize, |v| v as isize)
            } else {
                -1
            };
            l.keep = at >= 0 && (k == ref0 || at == l.g0 + (k - ref0) as isize);
            if k == ref0 {
                l.g0 = at;
            }
            l.size += u32::from(old_leaves[k].n);
            off += rn;
            k += 1;
        }
        l.nref = k - ref0;
        leaves.push(l);
    }
    for l in &leaves {
        if l.keep {
            for j in 0..l.nref {
                keep_ref[l.g0 as usize + j] = (l.ref0 + j) as i32;
            }
        }
    }
    let lcap = leaf_cap();
    let mut again = true;
    while again {
        again = false;
        for l in &mut leaves {
            if !l.keep {
                continue;
            }
            let left = open_entries(g, keep_ref, l.g0 - 1, -1);
            let right = open_entries(g, keep_ref, l.g0 + l.nref as isize, 1);
            let absorbed =
                (left > 0 && left + l.size <= lcap) || (right > 0 && right + l.size <= lcap);
            if (left == 0 && right == 0) || (l.size * 2 >= lcap && !absorbed) {
                continue;
            }
            for j in 0..l.nref {
                keep_ref[l.g0 as usize + j] = -1;
            }
            l.keep = false;
            again = true;
        }
    }
}

fn chain_pages_needed(
    old_leaves: &[CSiftChainRef],
    old_inner: &[CSiftDirInner],
    g: &[CSiftDirPart],
    keep_ref: &[i32],
    below: u32,
) -> u64 {
    let lcap = leaf_cap();
    let rcap = root_cap() as usize;
    let ng = g.len();
    let mut pages = 0u64;
    let mut i = 0usize;
    while i < ng {
        if keep_ref[i] >= 0 {
            i += 1;
            continue;
        }
        let mut used = 0u32;
        while i < ng && keep_ref[i] < 0 && used + g[i].n <= lcap {
            used += g[i].n;
            i += 1;
        }
        pages += 1;
    }
    if ng <= rcap {
        return pages + 1;
    }
    let mut leaf_to_g = vec![-1isize; old_leaves.len()];
    for (k, &kr) in keep_ref.iter().enumerate() {
        if kr >= 0 {
            leaf_to_g[kr as usize] = k as isize;
        }
    }
    let mut pos = 0usize;
    let mut npages = 0usize;
    let mut nkept = 0usize;
    for (j, oi) in old_inner.iter().enumerate() {
        let next_leaf0 = if j + 1 < old_inner.len() {
            old_inner[j + 1].leaf0
        } else {
            old_leaves.len() as u32
        };
        let m = (next_leaf0 - oi.leaf0) as usize;
        let found = leaf_to_g[oi.leaf0 as usize];
        let mut matched = m * 2 >= rcap
            && found >= pos as isize
            && (found as usize) + m <= ng
            && !(below != INVALID_BLOCK_NUMBER && oi.r.blk >= below);
        let mut t = 1usize;
        while matched && t < m {
            matched = keep_ref[found as usize + t] == (oi.leaf0 as usize + t) as i32;
            t += 1;
        }
        if !matched {
            continue;
        }
        npages += 1 + interiors_for(pos, found as usize);
        nkept += 1;
        pos = found as usize + m;
    }
    npages += interiors_for(pos, ng);
    if npages > rcap {
        nkept = 0;
        npages = interiors_for(0, ng);
    }
    pages + (npages - nkept) as u64 + 1
}

fn put_top(
    o: &mut ChainOut,
    n: usize,
    old_leaves: &[CSiftChainRef],
    old_inner: &[CSiftDirInner],
    rewrite_below: u32,
    kept_inner: &mut [bool],
) -> Result<u32, SiftError> {
    let rcap = root_cap() as usize;
    if o.refs.len() <= rcap {
        let refs_copy = o.refs.clone();
        return o.put_refs(&refs_copy, 0, refs_copy.len(), 1);
    }
    let mut places: HashMap<u64, usize> = HashMap::with_capacity(o.refs.len() * 2);
    for (i, r) in o.refs.iter().enumerate() {
        let key = (u64::from(r.blk) << 32) | u64::from(r.at);
        places.entry(key).or_insert(i);
    }
    let mut at = vec![-1isize; old_inner.len()];
    let mut pos = 0usize;
    let mut npages = 0usize;
    for (j, oi) in old_inner.iter().enumerate() {
        let next_leaf0 = if j + 1 < old_inner.len() {
            old_inner[j + 1].leaf0
        } else {
            old_leaves.len() as u32
        };
        let m = (next_leaf0 - oi.leaf0) as usize;
        let first_leaf = &old_leaves[oi.leaf0 as usize];
        let key = (u64::from(first_leaf.blk) << 32) | u64::from(first_leaf.at);
        let found = places.get(&key).copied().filter(|&p| p >= pos);
        if let Some(f) = found
            && m * 2 >= rcap
            && f + m <= o.refs.len()
            && !(rewrite_below != INVALID_BLOCK_NUMBER && oi.r.blk >= rewrite_below)
            && o.refs[f..f + m] == old_leaves[oi.leaf0 as usize..oi.leaf0 as usize + m]
        {
            npages += 1 + interiors_for(pos, f);
            at[j] = f as isize;
            pos = f + m;
        }
    }
    npages += interiors_for(pos, o.refs.len());
    if npages > rcap {
        at.fill(-1);
        npages = interiors_for(0, o.refs.len());
    }
    if npages > rcap {
        return Err(limit_err(
            format!(
                "sift index \"{}\" cannot hold {n} segments",
                rel_name(o.index)
            ),
            "",
            "Run sift.merge() on the index.",
        ));
    }
    let mut inner: Vec<CSiftChainRef> = Vec::with_capacity(npages);
    pos = 0;
    for (j, oi) in old_inner.iter().enumerate() {
        if at[j] >= 0 {
            let f = at[j] as usize;
            let next_leaf0 = if j + 1 < old_inner.len() {
                old_inner[j + 1].leaf0
            } else {
                old_leaves.len() as u32
            };
            let m = (next_leaf0 - oi.leaf0) as usize;
            o.put_interiors(&mut inner, pos, f)?;
            inner.push(oi.r);
            kept_inner[j] = true;
            pos = f + m;
        }
    }
    let nref = o.refs.len();
    o.put_interiors(&mut inner, pos, nref)?;
    o.put_refs(&inner, 0, inner.len(), 2)
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_dirchain_write`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_dirchain_write(
    index: *mut c_void,
    metabuf: i32,
    version: u64,
    old: *const CSiftDirChain,
    oldsegs: *const CSiftSegEntry,
    segs: *const CSiftSegEntry,
    n: i32,
    parts: *const CSiftDirPart,
    nparts: i32,
    below: u32,
    below_mode: i32,
    release: *mut CSiftExtent,
    nrelease: *mut i32,
    root_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `segs` holds `n as usize` readable elements when non-null.
        let seg_slice = unsafe { crate::guard::opt_slice(segs, n as usize) };
        // SAFETY: caller guarantees `parts` holds `nparts as usize` readable elements when non-null.
        let part_slice = unsafe { crate::guard::opt_slice(parts, nparts as usize) };
        let (old_ref, old_leaves, old_inner, old_blocks, old_segs) = if !old.is_null() {
            // SAFETY: `old` is a valid `CSiftDirChain`.
            let oc = unsafe { &*old };
            // SAFETY: caller guarantees `oc.leaf` holds `oc.nleaves as usize` readable elements when non-null.
            let ol = unsafe { crate::guard::opt_slice(oc.leaf, oc.nleaves as usize) };
            // SAFETY: caller guarantees `oc.inner` holds `oc.ninner as usize` readable elements when non-null.
            let oi = unsafe { crate::guard::opt_slice(oc.inner, oc.ninner as usize) };
            // SAFETY: caller guarantees `oc.blocks` holds `oc.nblocks as usize` readable elements when non-null.
            let ob = unsafe { crate::guard::opt_slice(oc.blocks, oc.nblocks as usize) };
            let total_old: usize = ol.iter().map(|r| usize::from(r.n)).sum();
            // SAFETY: caller guarantees `oldsegs` holds `total_old` readable elements when non-null.
            let os = unsafe { crate::guard::opt_slice(oldsegs, total_old) };
            (Some(oc), ol, oi, ob, os)
        } else {
            (None, &[][..], &[][..], &[][..], &[][..])
        };

        let mut by_gen: Vec<GenPos> = seg_slice
            .iter()
            .enumerate()
            .map(|(i, s)| GenPos {
                generation: s.generation,
                pos: i,
            })
            .collect();
        by_gen.sort_unstable_by_key(|gp| gp.generation);

        let head = if !part_slice.is_empty() {
            part_slice[0].first as usize
        } else {
            seg_slice.len()
        };
        let g = dir_groups(old_leaves, old_segs, seg_slice, &by_gen, head, part_slice);
        let mut keep_ref = vec![-1i32; g.len()];
        let mut rewrite_below = below;
        if old_ref.is_some() {
            plan_keep(
                old_leaves,
                old_segs,
                seg_slice,
                &by_gen,
                &g,
                rewrite_below,
                &mut keep_ref,
            );
        }

        let mut o = ChainOut::new(index, metabuf, version, below);
        if below != INVALID_BLOCK_NUMBER {
            let any_above = old_blocks.iter().any(|&b| b >= below);
            let need = chain_pages_needed(old_leaves, old_inner, &g, &keep_ref, rewrite_below);
            let have_below = free_blocks_below_rs(index, metabuf, below, need)?;
            if (below_mode == BELOW_DEFER && old_ref.is_some() && !any_above) || !have_below {
                if below_mode == BELOW_DEFER {
                    // SAFETY: `root_out` is writable.
                    unsafe { *root_out = INVALID_BLOCK_NUMBER };
                    return Ok(());
                }
                if below_mode == BELOW_STRICT {
                    return Err(no_free_below_err(index, below));
                }
                o.fallback = true;
                rewrite_below = INVALID_BLOCK_NUMBER;
                keep_ref.fill(-1);
                if old_ref.is_some() {
                    plan_keep(
                        old_leaves,
                        old_segs,
                        seg_slice,
                        &by_gen,
                        &g,
                        rewrite_below,
                        &mut keep_ref,
                    );
                }
            }
        }

        let mut kept = vec![false; old_leaves.len()];
        let mut kept_inner = vec![false; old_inner.len()];
        let mut i = 0usize;
        while i < g.len() {
            if keep_ref[i] >= 0 {
                let kr = keep_ref[i] as usize;
                o.refs.push(old_leaves[kr]);
                kept[kr] = true;
                i += 1;
                continue;
            }
            let mut j = i;
            while j < g.len() && keep_ref[j] < 0 {
                j += 1;
            }
            o.put_leaves(seg_slice, &g, i, j)?;
            i = j;
        }
        let rootblk = put_top(
            &mut o,
            seg_slice.len(),
            old_leaves,
            old_inner,
            rewrite_below,
            &mut kept_inner,
        )?;
        o.flush()?;

        if let Some(oc) = old_ref {
            // SAFETY: `release` and `nrelease` are valid writable outputs.
            unsafe {
                let push = |blk: u32| {
                    let idx = *nrelease as usize;
                    *release.add(idx) = CSiftExtent {
                        start: blk,
                        nblocks: 1,
                    };
                    *nrelease = (idx + 1) as i32;
                };
                push(oc.root);
                for (k, oi) in old_inner.iter().enumerate() {
                    if !kept_inner[k] {
                        push(oi.r.blk);
                    }
                }
                for (k, ol) in old_leaves.iter().enumerate() {
                    if !kept[k] && (k == 0 || ol.blk != old_leaves[k - 1].blk) {
                        push(ol.blk);
                    }
                }
            }
        }
        // SAFETY: `root_out` is writable.
        unsafe { *root_out = rootblk };
        Ok(())
    })
}

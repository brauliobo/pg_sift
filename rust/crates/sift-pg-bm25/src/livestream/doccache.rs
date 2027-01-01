use super::DOCSET_MAX_RESERVE;
use crate::host::{alloc_typed, pg_alloc_res, pg_pfree};
use crate::liveness::seg_live_rows_rs;
use crate::posting::PostingSlice;
use crate::seg_abi::OffsetMask;
use crate::seg_abi::{
    CDocMap, CSBDocSlots, CSiftDocChunk, CSiftSegment, SIFT_SB_PAGES, SIFT_SEG_DIRTY, dl_code_bits, dl_row_bytes,
    seg_note_stream_docs, sift_key_block,
};
use crate::segment::{indexed_rs, seg_corrupt_err, seg_docs_rs, sift_seg_release_sb};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::align::align8;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
#[derive(Debug)]
pub(crate) struct CSBDocs {
    generation: u64,
    collision: *mut CSBDocs,
    sb: u32,
    code: i32,
    dl: PostingSlice<u8>,
    dead: PostingSlice<u8>,
    slots: CSBDocSlots,
}
#[derive(Debug)]
pub(crate) struct DocSet {
    used: usize,
    budget: usize,
    entries: *mut HostMemCtx,
    shared: bool,
    share: *mut u8,
    buckets: *mut *mut CSBDocs,
    nbuckets: usize,
}
#[derive(Debug, Default)]
pub(crate) struct Spare(*mut CSBDocs);
impl Spare {
    pub(super) unsafe fn release(&mut self) {
        if !self.0.is_null() {
            unsafe { pg_pfree(core::mem::replace(&mut self.0, ptr::null_mut())) };
        }
    }
}
impl CSBDocSlots {
    fn offset(&self, page: usize) -> u32 {
        self.base[page / 64] + u32::from(self.start[page])
    }
}
fn sbdocs_layout(dm: &CDocMap, bits: usize, slots: &mut CSBDocSlots) -> u32 {
    let mut start = 0u32;
    let shift = bits.trailing_zeros();
    let ix = unsafe { &*dm.ix };
    for (p, slot) in slots.start.iter_mut().enumerate() {
        if p % 64 == 0 {
            slots.base[p / 64] = start;
        }
        *slot = (start - slots.base[p / 64]) as u16;
        if p < SIFT_SB_PAGES && !ix.rows[p].is_null() {
            start += ((dl_row_bytes(dm.dlcode, ix.rowlen[p] as usize) * 8) >> shift) as u32;
        }
    }
    start
}
unsafe fn sbdocs_mark_dead(
    seg: &mut CSiftSegment,
    dm: &CDocMap,
    sb: u32,
    slots: &CSBDocSlots,
    dead: &mut [u8],
) -> Result<bool, SiftError> {
    unsafe {
        let group = seg_live_rows_rs(seg, sb)?;
        let g_ref = group.as_ref();
        let mut row = g_ref.map_or(ptr::null(), |g| g.off);
        let gw = g_ref.map_or(0, |g| g.w as usize);
        let (ix, mut any) = (&*dm.ix, 0u64);
        for p in 0..SIFT_SB_PAGES {
            let present = opt_slice(dm.om.add(usize::from(ix.maskidx[p]) * SIFT_OFFMASK_WORDS), SIFT_OFFMASK_WORDS);
            let mut live = OffsetMask::default();
            if let Some(g) = g_ref
                && ((g.pages[p / 64] >> (p % 64)) & 1) != 0
            {
                sift_pg_base::guard::copy_opt(row, live.as_mut_ptr().cast(), gw);
                row = row.add(gw);
            }
            if ix.rows[p].is_null() {
                continue;
            }
            for (wd, (&pw, &lw)) in present.iter().zip(live.iter()).enumerate() {
                let m = pw & !lw;
                if m != 0 {
                    sift_bm25::segment::masks::insert_rows(dead, slots.offset(p) as usize + wd * 64, m);
                }
                any |= m;
            }
        }
        Ok(any != 0)
    }
}
impl DocSet {
    pub(crate) unsafe fn new(mcxt: &HostMemCtx, budget: usize, shared: bool) -> Result<Self, SiftError> {
        let n = (budget / size_of::<CSBDocs>()).clamp(1, 4096);
        let used = align8(n * size_of::<*mut CSBDocs>());
        let (share, buckets) = unsafe {
            if shared && budget <= DOCSET_MAX_RESERVE {
                let p = pg_alloc_res(Some(mcxt), budget.max(used), false, false)?.as_mut_ptr().cast::<u8>();
                sift_pg_base::zero::zero_slice(p, used);
                (p, p.cast())
            } else {
                (ptr::null_mut(), alloc_typed::<*mut CSBDocs>(Some(mcxt), n, true, false)?.as_mut_ptr().cast())
            }
        };
        Ok(Self { used, budget, shared, entries: mcxt.as_ptr(), share, buckets, nbuckets: n })
    }
    pub(crate) unsafe fn get<'a>(
        &'a mut self,
        spare: &'a mut Spare,
        seg: &mut CSiftSegment,
        sb: u32,
    ) -> Result<&'a CSBDocs, SiftError> {
        unsafe {
            let generation = seg.entry.seg_gen;
            let idx =
                ((u64::from(sb).wrapping_mul(0x9e37_79b1).wrapping_add(generation)) % self.nbuckets as u64) as usize;
            let bucket = &mut opt_slice_mut(self.buckets, self.nbuckets)[idx];
            let mut next = *bucket;
            while let Some(e) = next.as_ref() {
                if e.generation == generation && e.sb == sb {
                    return Ok(e);
                }
                next = e.collision;
            }
            if let Some(e) = spare.0.as_ref()
                && e.generation == generation
                && e.sb == sb
            {
                return Ok(e);
            }
            let mut ch = <CSiftDocChunk as FromZeros>::new_zeroed();
            if !seg_docs_rs(seg, sb, &mut ch)? {
                return Err(seg_corrupt_err(seg, c"A posting lies in a superblock without docs."));
            }
            seg_note_stream_docs(ch.ndocs);
            ch.dirty = (seg.entry.flags & SIFT_SEG_DIRTY) != 0;
            let dm = core::ptr::from_mut(indexed_rs(seg, &ch)?);
            let bits = dl_code_bits((*dm).dlcode);
            let mut slots = <CSBDocSlots as FromZeros>::new_zeroed();
            let total = sbdocs_layout(&*dm, bits, &mut slots);
            let dllen = ((total as usize) * bits) / 8;
            let deadlen = if ch.dirty { (total as usize).div_ceil(8) } else { 0 };
            let size = size_of::<CSBDocs>() + dllen + deadlen;
            let cache = self.used.saturating_add(align8(size)) <= self.budget;
            let raw: *mut CSBDocs = if cache && !self.share.is_null() {
                self.share.add(self.used).cast()
            } else {
                if !cache {
                    spare.release();
                }
                pg_alloc_res(self.entries.as_ref(), size, false, false)?.as_mut_ptr().cast()
            };
            let dl = raw.add(1).cast::<u8>();
            sift_pg_base::guard::copy_opt((*dm).row0, dl, dllen);
            let dead = dl.add(dllen);
            sift_pg_base::zero::zero_slice(dead, deadlen);
            let dead = opt_slice_mut(dead, deadlen);
            let dead = if ch.dirty && sbdocs_mark_dead(seg, &mut *dm, sb, &slots, dead)? {
                PostingSlice::bind(dead)
            } else {
                PostingSlice::default()
            };
            raw.write(CSBDocs {
                generation,
                collision: *bucket,
                sb,
                code: (*dm).dlcode,
                dl: PostingSlice::bind(opt_slice(dl, dllen)),
                dead,
                slots,
            });
            if cache {
                *bucket = raw;
                self.used += align8(size);
            } else {
                spare.0 = raw;
            }
            if self.shared {
                sift_seg_release_sb(seg);
            }
            Ok(&*raw)
        }
    }
}
impl CSBDocs {
    pub(crate) fn length(&self, seg: &CSiftSegment, key: u64, live_only: bool) -> Result<u16, SiftError> {
        let page = (sift_key_block(key) as usize) & (SIFT_SB_PAGES - 1);
        let start = self.slots.offset(page);
        let off = (key & 0xffff) as u32;
        if off != 0 && off <= self.slots.offset(page + 1) - start {
            let slot = (start + off - 1) as usize;
            let dl = sift_bm25::segment::packed_dl(&self.dl, slot, self.code);
            if dl != 0 {
                let dead = live_only && self.dead.bound() && self.dead[slot / 8] & (1 << (slot % 8)) != 0;
                return Ok(if dead { 0 } else { dl });
            }
        }
        Err(unsafe { seg_corrupt_err(seg, c"Posting is not a doc of the segment.") })
    }
}

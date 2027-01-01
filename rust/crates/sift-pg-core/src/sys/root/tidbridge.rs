use super::{HostArray, SIFT_OFFMASK_WORDS, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SB_SHIFT, host_alloc_in};
use crate::guard::{opt_slice, opt_slice_mut};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::hash::SIFT_FIB64;
pub(super) const NONE: u32 = u32::MAX;
pub const SIFT_TIDP_ARRAY_MAX: usize = 16;
pub const SIFT_TIDB_MAX_OFFSET: usize = SIFT_OFFMASK_WORDS * 64;
pub const SIFT_TBR_EXACT_QUALS: u32 = 1 << 0;
pub const SIFT_TBR_EXACT_VIS: u32 = 1 << 1;
pub const SIFT_TBR_HAS_LOSSY: u32 = 1 << 2;
pub const SIFT_TBR_HAS_SCORES: u32 = 1 << 3;
pub const SIFT_TBR_HAS_ROWLOC: u32 = 1 << 4;
pub const SIFT_TBR_HAS_HOT_CHAINS: u32 = 1 << 5;
pub use sift_pg_base::abi::engine::SIFT_TBR_COMPACT;
const PRODUCER_FLAGS: u32 = SIFT_TBR_EXACT_QUALS
    | SIFT_TBR_EXACT_VIS
    | SIFT_TBR_HAS_SCORES
    | SIFT_TBR_HAS_ROWLOC
    | SIFT_TBR_HAS_HOT_CHAINS
    | SIFT_TBR_COMPACT;
pub(super) const SIDE_FLAGS: u32 = SIFT_TBR_HAS_SCORES | SIFT_TBR_HAS_ROWLOC;
pub(super) const SIFT_TIDP_ARRAY: u8 = 0;
pub(super) const SIFT_TIDP_BITMAP: u8 = 1;
pub(super) const SIFT_TIDP_LOSSY: u8 = 2;
pub use sift_pg_base::abi::engine::{
    SiftTidBridge, SiftTidBridgeMap, SiftTidBridgePage, SiftTidBridgePending, SiftTidBridgeSB, SiftTidProbe,
    SiftTidRowLoc,
};
#[inline]
pub(super) fn page_of(blk: u32) -> usize {
    (blk as usize) & (SIFT_SB_PAGES - 1)
}
#[inline]
pub(super) fn page_bit(page: usize) -> u64 {
    1u64 << (page & 63)
}
#[inline]
pub(super) fn block_sb(blk: u32) -> u32 {
    blk >> SIFT_SB_SHIFT
}
#[inline]
pub(super) fn key_block(key: u64) -> u32 {
    (key >> 16) as u32
}
struct Slots<'a> {
    keys: &'a mut [u32],
    vals: &'a mut [u32],
    count: &'a mut u32,
}
impl<'a> Slots<'a> {
    /// Both arrays belong to this map and hold mask + 1 initialized slots.
    unsafe fn borrow(m: &'a mut SiftTidBridgeMap) -> Self {
        let len = if m.key.is_null() { 0 } else { m.mask as usize + 1 };
        unsafe { Self { keys: opt_slice_mut(m.key, len), vals: opt_slice_mut(m.val, len), count: &mut m.n } }
    }
    fn slot(&self, key: u32) -> usize {
        let mask = self.vals.len() - 1;
        let mut i = ((u64::from(key).wrapping_mul(SIFT_FIB64) >> 32) as usize) & mask;
        while self.vals[i] != NONE && self.keys[i] != key {
            i = (i + 1) & mask;
        }
        i
    }
    fn find(&self, key: u32) -> u32 {
        if self.vals.is_empty() { NONE } else { self.vals[self.slot(key)] }
    }
    fn insert(&mut self, key: u32, val: u32) {
        let i = self.slot(key);
        if self.vals[i] == NONE {
            *self.count += 1;
        }
        self.keys[i] = key;
        self.vals[i] = val;
    }
}
unsafe fn map_put(context: Option<&HostMemCtx>, m: &mut SiftTidBridgeMap, key: u32, val: u32) -> bool {
    unsafe {
        if m.key.is_null() || ((m.n as u64) + 1) * 2 > (m.mask as u64) + 1 {
            let old = *m;
            let slots: usize = if old.key.is_null() { 64 } else { 2 * ((old.mask as usize) + 1) };
            let bytes = slots * size_of::<u32>();
            let mcxt = context.map_or(ptr::null_mut(), |cx| ptr::from_ref(cx).cast_mut());
            let new_key = host_alloc_in(mcxt, bytes, align_of::<u32>(), true).cast::<u32>();
            let new_val = host_alloc_in(mcxt, bytes, align_of::<u32>(), false).cast::<u32>();
            if new_key.is_null() || new_val.is_null() {
                crate::guard::free_opt(new_key);
                crate::guard::free_opt(new_val);
                return false;
            }
            new_val.write_bytes(0xff, slots);
            m.key = new_key;
            m.val = new_val;
            m.mask = (slots - 1) as u32;
            m.n = 0;
            if !old.key.is_null() {
                let mut dst = Slots::borrow(m);
                let n = old.mask as usize + 1;
                for (&k, &v) in opt_slice(old.key, n).iter().zip(opt_slice(old.val, n)) {
                    if v != NONE {
                        dst.insert(k, v);
                    }
                }
                crate::guard::free_opt(old.key);
                crate::guard::free_opt(old.val);
            }
        }
        Slots::borrow(m).insert(key, val);
        true
    }
}
fn map_bytes(m: &SiftTidBridgeMap) -> usize {
    if m.key.is_null() { 0 } else { ((m.mask as usize) + 1) * 2 * size_of::<u32>() }
}
fn bridge_bytes(br: &SiftTidBridge) -> usize {
    let pblk_sz = if br.pblk.is_null() { 0 } else { size_of::<u32>() };
    (br.npages as usize) * (size_of::<SiftTidBridgePage>() + pblk_sz)
        + (br.array_len as usize) * size_of::<u16>()
        + (br.bm_len as usize) * size_of::<[u64; SIFT_OFFMASK_WORDS]>()
        + (br.npending as usize) * size_of::<SiftTidBridgePending>()
        + map_bytes(&br.page_map)
}
#[inline]
fn over_budget(br: &SiftTidBridge) -> bool {
    bridge_bytes(br) >= br.mem_budget
}
pub(super) fn clear_build(br: &mut SiftTidBridge) {
    br.hot_sb = NONE;
    br.hot_page = NONE;
    br.hot_blk = NONE;
    br.npending = 0;
}
pub(super) fn row_count(row: &[u64; SIFT_OFFMASK_WORDS]) -> u32 {
    row.iter().map(|&w| w.count_ones()).sum()
}
struct Pools<'a> {
    sbs: &'a mut [SiftTidBridgeSB],
    pages: &'a mut [SiftTidBridgePage],
    offsets: &'a mut [u16],
    masks: &'a mut [[u64; SIFT_OFFMASK_WORDS]],
}
#[derive(Debug)]
pub struct BridgeBuilder<'a> {
    br: &'a mut SiftTidBridge,
}
impl<'a> BridgeBuilder<'a> {
    /// # Safety
    /// The bridge owns its pools and maps in a live context for the full borrow.
    pub unsafe fn borrow(br: &'a mut SiftTidBridge) -> Self {
        Self { br }
    }
    fn pools(&mut self) -> Pools<'_> {
        let b = &mut self.br;
        unsafe {
            Pools {
                sbs: opt_slice_mut(b.sbs, b.nsbs as usize),
                pages: opt_slice_mut(b.pages, b.npages as usize),
                offsets: opt_slice_mut(b.array_pool, b.array_len as usize),
                masks: opt_slice_mut(b.bm_pool, b.bm_len as usize),
            }
        }
    }
    fn open_sb(&mut self, sb: u32) -> u32 {
        unsafe {
            let mut i = self.br.hot_sb;
            if i != NONE {
                if (*self.br.sbs.add(i as usize)).sb == sb {
                    return i;
                }
            }
            i = Slots::borrow(&mut self.br.sb_map).find(sb);
            if i == NONE {
                if !HostArray::borrow(self.br.mcxt, &mut self.br.sbs, self.br.nsbs as usize)
                    .reserve_one(&mut self.br.sb_cap)
                {
                    return NONE;
                }
                i = self.br.nsbs;
                if !map_put(self.br.mcxt.as_ref(), &mut self.br.sb_map, sb, i) {
                    return NONE;
                }
                self.br.nsbs += 1;
                *self.br.sbs.add(i as usize) = SiftTidBridgeSB {
                    sb,
                    first_page_idx: 0,
                    page_mask: [0; SIFT_PAGEMASK_WORDS],
                    lossy_mask: [0; SIFT_PAGEMASK_WORDS],
                    sb_blk_bloom: 0,
                    active_pages: 0,
                    pad: 0,
                };
            }
            self.br.hot_sb = i;
            i
        }
    }
    fn alloc_page_slot(&mut self, blk: u32) -> u32 {
        unsafe {
            let mut cap = self.br.page_cap;
            if !HostArray::borrow(self.br.mcxt, &mut self.br.pages, self.br.npages as usize).reserve_one(&mut cap) {
                return NONE;
            }
            if cap != self.br.page_cap || self.br.pblk.is_null() {
                if !HostArray::borrow(self.br.mcxt, &mut self.br.pblk, self.br.npages as usize).grow(cap as usize) {
                    return NONE;
                }
            }
            self.br.page_cap = cap;
            let i = self.br.npages;
            if !map_put(self.br.mcxt.as_ref(), &mut self.br.page_map, blk, i) {
                return NONE;
            }
            self.br.npages += 1;
            *self.br.pblk.add(i as usize) = blk;
            i
        }
    }
    fn new_page(&mut self, blk: u32) -> u32 {
        unsafe {
            if (self.br.array_len as usize) + SIFT_TIDP_ARRAY_MAX > (self.br.array_cap as usize) {
                let new_cap = (self.br.array_cap.saturating_mul(2)).max((SIFT_TIDP_ARRAY_MAX * 64) as u32);
                if !HostArray::borrow(self.br.mcxt, &mut self.br.array_pool, self.br.array_len as usize)
                    .grow(new_cap as usize)
                {
                    return NONE;
                }
                self.br.array_cap = new_cap;
            }
            let i = self.alloc_page_slot(blk);
            if i == NONE {
                return NONE;
            }
            *self.br.pages.add(i as usize) = SiftTidBridgePage {
                kind: SIFT_TIDP_ARRAY,
                n: 0,
                page_in_sb: page_of(blk) as u16,
                payload_off: self.br.array_len,
                side_off: 0,
            };
            self.br.array_pool.add(self.br.array_len as usize).write_bytes(0, SIFT_TIDP_ARRAY_MAX);
            self.br.array_len += SIFT_TIDP_ARRAY_MAX as u32;
            i
        }
    }
    fn new_bitmap(&mut self) -> u32 {
        unsafe {
            if !HostArray::borrow(self.br.mcxt, &mut self.br.bm_pool, self.br.bm_len as usize)
                .reserve_one(&mut self.br.bm_cap)
            {
                return NONE;
            }
            let idx = self.br.bm_len;
            self.br.bm_len += 1;
            *self.br.bm_pool.add(idx as usize) = [0; SIFT_OFFMASK_WORDS];
            idx
        }
    }
    fn new_bitmap_page(&mut self, blk: u32) -> u32 {
        unsafe {
            let bm = self.new_bitmap();
            if bm == NONE {
                return NONE;
            }
            let i = self.alloc_page_slot(blk);
            if i == NONE {
                self.br.bm_len -= 1;
                return NONE;
            }
            *self.br.pages.add(i as usize) = SiftTidBridgePage {
                kind: SIFT_TIDP_BITMAP,
                n: 0,
                page_in_sb: page_of(blk) as u16,
                payload_off: bm,
                side_off: 0,
            };
            i
        }
    }
    fn page_lossy(&mut self, sb_idx: u32, page: usize, rec: u32) {
        let pool = self.pools();
        let p = &mut pool.pages[rec as usize];
        let count =
            if p.kind == SIFT_TIDP_ARRAY { u32::from(p.n) } else { row_count(&pool.masks[p.payload_off as usize]) };
        p.kind = SIFT_TIDP_LOSSY;
        p.n = 0;
        pool.sbs[sb_idx as usize].lossy_mask[page / 64] |= page_bit(page);
        self.br.ntids -= u64::from(count);
        self.br.flags |= SIFT_TBR_HAS_LOSSY;
    }
    fn promote(&mut self, rec: u32) -> bool {
        let row = self.new_bitmap();
        if row == NONE {
            return false;
        }
        let pool = self.pools();
        let p = &mut pool.pages[rec as usize];
        let start = p.payload_off as usize;
        let bm = &mut pool.masks[row as usize];
        for &v in &pool.offsets[start..start + p.n as usize] {
            let off = v as usize - 1;
            bm[off / 64] |= 1u64 << (off & 63);
        }
        p.kind = SIFT_TIDP_BITMAP;
        p.n = 0;
        p.payload_off = row;
        true
    }
    fn page_add(&mut self, sb_idx: u32, page: usize, rec: u32, off: u16) {
        let pool = self.pools();
        let p = &mut pool.pages[rec as usize];
        if p.kind == SIFT_TIDP_ARRAY {
            let n = p.n as usize;
            let a = &mut pool.offsets[p.payload_off as usize..][..SIFT_TIDP_ARRAY_MAX];
            let i = a[..n].partition_point(|&v| v < off);
            if i < n && a[i] == off {
                return;
            }
            if n < SIFT_TIDP_ARRAY_MAX {
                a.copy_within(i..n, i + 1);
                a[i] = off;
                p.n += 1;
                self.br.ntids += 1;
                return;
            }
            if over_budget(self.br) {
                self.page_lossy(sb_idx, page, rec);
                return;
            }
            if !self.promote(rec) {
                return;
            }
        }
        let pool = self.pools();
        let bm_off = pool.pages[rec as usize].payload_off as usize;
        let idx = off as usize - 1;
        let word = &mut pool.masks[bm_off][idx / 64];
        let bit = 1u64 << (idx & 63);
        if *word & bit == 0 {
            *word |= bit;
            self.br.ntids += 1;
        }
    }
    fn lookup_or_init_sb(&mut self, blk: u32) -> Option<(u32, usize, u64, bool)> {
        let page = page_of(blk);
        let bit = page_bit(page);
        let rec = self.open_sb(block_sb(blk));
        if rec == NONE {
            return None;
        }
        let s = &self.pools().sbs[rec as usize];
        if s.lossy_mask[page / 64] & bit != 0 {
            return None;
        }
        let already = s.page_mask[page / 64] & bit != 0;
        if !already && over_budget(self.br) {
            let s = &mut self.pools().sbs[rec as usize];
            s.page_mask[page / 64] |= bit;
            s.lossy_mask[page / 64] |= bit;
            self.br.flags |= SIFT_TBR_HAS_LOSSY;
            return None;
        }
        Some((rec, page, bit, already))
    }
    fn find_page(&mut self, blk: u32) -> u32 {
        if self.br.hot_blk == blk {
            self.br.hot_page
        } else {
            unsafe { Slots::borrow(&mut self.br.page_map) }.find(blk)
        }
    }
    fn add_entry(&mut self, key: u64, has: u32, score: f32, loc: SiftTidRowLoc) {
        unsafe {
            let blk = key_block(key);
            let off = (key & 0xFFFF) as usize;
            if self.br.finalized || !(1..=SIFT_TIDB_MAX_OFFSET).contains(&off) || (has & !self.br.flags) != 0 {
                return;
            }
            let Some((sb_idx, page, bit, already)) = self.lookup_or_init_sb(blk) else {
                return;
            };
            let rec = if !already {
                let r = self.new_page(blk);
                if r == NONE {
                    return;
                }
                self.pools().sbs[sb_idx as usize].page_mask[page / 64] |= bit;
                r
            } else {
                self.find_page(blk)
            };
            if rec == NONE {
                return;
            }
            self.br.hot_blk = blk;
            self.br.hot_page = rec;
            self.page_add(sb_idx, page, rec, off as u16);
            if has == 0 || self.pools().pages[rec as usize].kind == SIFT_TIDP_LOSSY {
                return;
            }
            if over_budget(self.br) {
                self.page_lossy(sb_idx, page, rec);
                return;
            }
            if !HostArray::borrow(self.br.mcxt, &mut self.br.pending, self.br.npending as usize)
                .reserve_one(&mut self.br.pending_cap)
            {
                return;
            }
            let idx = self.br.npending as usize;
            *self.br.pending.add(idx) =
                SiftTidBridgePending { key, loc, score, seq: self.br.npending as u32, has, pad: 0 };
            self.br.npending += 1;
        }
    }
    pub fn add_page_mask(&mut self, blk: u32, mask: &[u64; SIFT_OFFMASK_WORDS]) {
        if self.br.finalized || self.br.flags & SIDE_FLAGS != 0 || mask.iter().all(|&v| v == 0) {
            return;
        }
        let Some((sb_idx, page, bit, already)) = self.lookup_or_init_sb(blk) else {
            return;
        };
        let rec = if already { self.find_page(blk) } else { self.new_bitmap_page(blk) };
        if rec == NONE {
            return;
        }
        if self.pools().pages[rec as usize].kind == SIFT_TIDP_ARRAY {
            if over_budget(self.br) {
                self.page_lossy(sb_idx, page, rec);
                return;
            }
            if !self.promote(rec) {
                return;
            }
        }
        let pool = self.pools();
        pool.sbs[sb_idx as usize].page_mask[page / 64] |= bit;
        let dst = &mut pool.masks[pool.pages[rec as usize].payload_off as usize];
        let mut added = 0;
        for (word, &bits) in dst.iter_mut().zip(mask) {
            added += (bits & !*word).count_ones();
            *word |= bits;
        }
        self.br.ntids += u64::from(added);
        self.br.hot_blk = blk;
        self.br.hot_page = rec;
    }
}
pub unsafe extern "C" fn sift_tidbridge_bytes(br: *const SiftTidBridge) -> usize {
    unsafe { br.as_ref() }.map_or(0, bridge_bytes)
}
pub unsafe extern "C" fn sift_tidbridge_create(
    mcxt: *mut HostMemCtx,
    mem_budget_bytes: usize,
    flags: u32,
) -> *mut SiftTidBridge {
    unsafe {
        let br_ptr = crate::sys::root::filter::host_alloc_typed::<SiftTidBridge>(mcxt, 1, true);
        if br_ptr.is_null() {
            return ptr::null_mut();
        }
        let br = &mut *br_ptr;
        br.mcxt = mcxt;
        br.flags = flags & PRODUCER_FLAGS;
        br.mem_budget = mem_budget_bytes;
        br.min_tid = u64::MAX;
        clear_build(br);
        br_ptr
    }
}
pub unsafe extern "C" fn sift_tidbridge_reset(br: *mut SiftTidBridge) {
    unsafe {
        let Some(br) = br.as_mut() else {
            return;
        };
        br.nsbs = 0;
        br.npages = 0;
        br.array_len = 0;
        br.bm_len = 0;
        br.ntids = 0;
        br.max_tid = 0;
        br.blk_bloom_union = 0;
        br.min_tid = u64::MAX;
        br.flags &= PRODUCER_FLAGS;
        br.finalized = false;
        crate::guard::free_opt(br.scores);
        crate::guard::free_opt(br.rowlocs);
        br.scores = ptr::null_mut();
        br.rowlocs = ptr::null_mut();
        for map in [&mut br.sb_map, &mut br.page_map] {
            Slots::borrow(map).vals.fill(NONE);
            map.n = 0;
        }
        clear_build(br);
    }
}
pub unsafe extern "C" fn sift_tidbridge_add_tid(br: *mut SiftTidBridge, key: u64) {
    if let Some(mut br) = unsafe { br.as_mut().map(|b| BridgeBuilder::borrow(b)) } {
        br.add_entry(key, 0, 0.0, SiftTidRowLoc::default());
    }
}
pub unsafe extern "C" fn sift_tidbridge_add_score(br: *mut SiftTidBridge, key: u64, score: f32) {
    unsafe {
        if let Some(mut br) = br.as_mut().map(|b| BridgeBuilder::borrow(b)) {
            br.add_entry(key, SIFT_TBR_HAS_SCORES, score, SiftTidRowLoc::default());
        }
    }
}
pub unsafe extern "C" fn sift_tidbridge_add_rowloc(br: *mut SiftTidBridge, key: u64, loc: SiftTidRowLoc) {
    if let Some(mut br) = unsafe { br.as_mut().map(|b| BridgeBuilder::borrow(b)) } {
        br.add_entry(key, SIFT_TBR_HAS_ROWLOC, 0.0, loc);
    }
}

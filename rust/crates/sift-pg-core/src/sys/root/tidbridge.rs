use super::{
    SIFT_OFFMASK_WORDS, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SB_SHIFT, host_alloc_in,
    host_free_ptr, host_grow_copy,
};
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
    SiftTidBridge, SiftTidBridgeMap, SiftTidBridgePage, SiftTidBridgePending, SiftTidBridgeSB,
    SiftTidProbe, SiftTidRowLoc,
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
#[inline]
fn map_slot(m: &SiftTidBridgeMap, key: u32) -> u32 {
    (((key as u64).wrapping_mul(SIFT_FIB64) >> 32) as u32) & m.mask
}
fn map_find(m: &SiftTidBridgeMap, key: u32) -> u32 {
    unsafe {
        if m.key.is_null() {
            return NONE;
        }
        let mut i = map_slot(m, key);
        loop {
            let v = *m.val.add(i as usize);
            if v == NONE {
                return NONE;
            }
            if *m.key.add(i as usize) == key {
                return v;
            }
            i = (i + 1) & m.mask;
        }
    }
}
fn map_insert(m: &mut SiftTidBridgeMap, key: u32, val: u32) {
    unsafe {
        let mut i = map_slot(m, key);
        while *m.val.add(i as usize) != NONE {
            i = (i + 1) & m.mask;
        }
        *m.key.add(i as usize) = key;
        *m.val.add(i as usize) = val;
        m.n += 1;
    }
}
unsafe fn map_put(mcxt: *mut HostMemCtx, m: &mut SiftTidBridgeMap, key: u32, val: u32) {
    unsafe {
        if m.key.is_null() || ((m.n as u64) + 1) * 2 > (m.mask as u64) + 1 {
            let old = *m;
            let slots: usize = if old.key.is_null() {
                64
            } else {
                2 * ((old.mask as usize) + 1)
            };
            let bytes = slots * size_of::<u32>();
            let new_key = host_alloc_in(mcxt, bytes, align_of::<u32>(), false).cast::<u32>();
            let new_val = host_alloc_in(mcxt, bytes, align_of::<u32>(), false).cast::<u32>();
            if new_key.is_null() || new_val.is_null() {
                return;
            }
            ptr::write_bytes(new_val, 0xff, slots);
            m.key = new_key;
            m.val = new_val;
            m.mask = (slots - 1) as u32;
            m.n = 0;
            if !old.key.is_null() {
                for i in 0..=((old.mask) as usize) {
                    let ov = *old.val.add(i);
                    if ov != NONE {
                        let ok = *old.key.add(i);
                        map_insert(m, ok, ov);
                    }
                }
                host_free_ptr(old.key.cast());
                host_free_ptr(old.val.cast());
            }
        }
        map_insert(m, key, val);
    }
}
fn map_clear(m: &mut SiftTidBridgeMap) {
    if !m.key.is_null() {
        let slots = (m.mask as usize) + 1;
        unsafe { ptr::write_bytes(m.val, 0xff, slots) };
    }
    m.n = 0;
}
pub(super) fn map_free(m: &mut SiftTidBridgeMap) {
    if !m.key.is_null() {
        unsafe {
            host_free_ptr(m.key.cast());
            host_free_ptr(m.val.cast());
        }
    }
    *m = SiftTidBridgeMap {
        key: ptr::null_mut(),
        val: ptr::null_mut(),
        mask: 0,
        n: 0,
    };
}
fn map_bytes(m: &SiftTidBridgeMap) -> usize {
    if m.key.is_null() {
        0
    } else {
        ((m.mask as usize) + 1) * 2 * size_of::<u32>()
    }
}
fn bridge_bytes(br: &SiftTidBridge) -> usize {
    let pblk_sz = if br.pblk.is_null() {
        0
    } else {
        size_of::<u32>()
    };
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
fn page_count(br: &SiftTidBridge, p: &SiftTidBridgePage) -> u32 {
    if p.kind == SIFT_TIDP_ARRAY {
        p.n as u32
    } else {
        row_count(unsafe { &*br.bm_pool.add(p.payload_off as usize) })
    }
}
unsafe fn ensure_bridge_cap<T>(
    mcxt: *mut HostMemCtx,
    ptr: &mut *mut T,
    len: u32,
    cap: &mut u32,
) -> bool {
    if len < *cap {
        return true;
    }
    let new_cap = cap.saturating_mul(2).max(64);
    if !unsafe { crate::sys::root::filter::grow_c_array(mcxt, ptr, len as usize, new_cap as usize) }
    {
        return false;
    }
    *cap = new_cap;
    true
}
unsafe fn open_sb(br: &mut SiftTidBridge, sb: u32) -> u32 {
    unsafe {
        let mut i = br.hot_sb;
        if i != NONE {
            if (*br.sbs.add(i as usize)).sb == sb {
                return i;
            }
        }
        i = map_find(&br.sb_map, sb);
        if i == NONE {
            if !ensure_bridge_cap(br.mcxt, &mut br.sbs, br.nsbs, &mut br.sb_cap) {
                return NONE;
            }
            i = br.nsbs;
            br.nsbs += 1;
            *br.sbs.add(i as usize) = SiftTidBridgeSB {
                sb,
                first_page_idx: 0,
                page_mask: [0; SIFT_PAGEMASK_WORDS],
                lossy_mask: [0; SIFT_PAGEMASK_WORDS],
                sb_blk_bloom: 0,
                active_pages: 0,
                pad: 0,
            };
            map_put(br.mcxt, &mut br.sb_map, sb, i);
        }
        br.hot_sb = i;
        i
    }
}
fn alloc_page_slot(br: &mut SiftTidBridge, blk: u32) -> u32 {
    unsafe {
        let grow = br.npages == br.page_cap;
        if !ensure_bridge_cap(br.mcxt, &mut br.pages, br.npages, &mut br.page_cap) {
            return NONE;
        }
        if grow || br.pblk.is_null() {
            if !crate::sys::root::filter::grow_c_array(
                br.mcxt,
                &mut br.pblk,
                br.npages as usize,
                br.page_cap as usize,
            ) {
                return NONE;
            }
        }
        let i = br.npages;
        br.npages += 1;
        *br.pblk.add(i as usize) = blk;
        map_put(br.mcxt, &mut br.page_map, blk, i);
        i
    }
}
fn new_page(br: &mut SiftTidBridge, blk: u32) -> u32 {
    unsafe {
        if (br.array_len as usize) + SIFT_TIDP_ARRAY_MAX > (br.array_cap as usize) {
            let new_cap = (br.array_cap.saturating_mul(2)).max((SIFT_TIDP_ARRAY_MAX * 64) as u32);
            if !crate::sys::root::filter::grow_c_array(
                br.mcxt,
                &mut br.array_pool,
                br.array_len as usize,
                new_cap as usize,
            ) {
                return NONE;
            }
            br.array_cap = new_cap;
        }
        let i = alloc_page_slot(br, blk);
        if i == NONE {
            return NONE;
        }
        *br.pages.add(i as usize) = SiftTidBridgePage {
            kind: SIFT_TIDP_ARRAY,
            n: 0,
            page_in_sb: page_of(blk) as u16,
            payload_off: br.array_len,
            side_off: 0,
        };
        br.array_len += SIFT_TIDP_ARRAY_MAX as u32;
        i
    }
}
fn new_bitmap(br: &mut SiftTidBridge) -> u32 {
    unsafe {
        if br.bm_len == br.bm_cap {
            let old_bytes = (br.bm_len as usize) * size_of::<[u64; SIFT_OFFMASK_WORDS]>();
            let new_cap = (br.bm_cap.saturating_mul(2)).max(64);
            let new_bytes = (new_cap as usize) * size_of::<[u64; SIFT_OFFMASK_WORDS]>();
            let grown = host_grow_copy(
                br.mcxt,
                br.bm_pool.cast(),
                old_bytes,
                new_bytes,
                align_of::<[u64; SIFT_OFFMASK_WORDS]>(),
            )
            .cast::<[u64; SIFT_OFFMASK_WORDS]>();
            if grown.is_null() {
                return NONE;
            }
            br.bm_pool = grown;
            br.bm_cap = new_cap;
        }
        let idx = br.bm_len;
        br.bm_len += 1;
        *br.bm_pool.add(idx as usize) = [0; SIFT_OFFMASK_WORDS];
        idx
    }
}
fn new_bitmap_page(br: &mut SiftTidBridge, blk: u32) -> u32 {
    unsafe {
        let i = alloc_page_slot(br, blk);
        if i == NONE {
            return NONE;
        }
        let bm = new_bitmap(br);
        *br.pages.add(i as usize) = SiftTidBridgePage {
            kind: SIFT_TIDP_BITMAP,
            n: 0,
            page_in_sb: page_of(blk) as u16,
            payload_off: bm,
            side_off: 0,
        };
        i
    }
}
fn page_lossy(br: &mut SiftTidBridge, sb_idx: u32, page: usize, rec: u32) {
    unsafe {
        let cnt = page_count(br, &*br.pages.add(rec as usize));
        br.ntids -= cnt as u64;
        let p = &mut *br.pages.add(rec as usize);
        p.kind = SIFT_TIDP_LOSSY;
        p.n = 0;
        (*br.sbs.add(sb_idx as usize)).lossy_mask[page / 64] |= page_bit(page);
        br.flags |= SIFT_TBR_HAS_LOSSY;
    }
}
fn promote(br: &mut SiftTidBridge, rec: u32) {
    unsafe {
        let row = new_bitmap(br);
        if row == NONE {
            return;
        }
        let p = &mut *br.pages.add(rec as usize);
        let a = br.array_pool.add(p.payload_off as usize);
        let bm = &mut *br.bm_pool.add(row as usize);
        for k in 0..(p.n as usize) {
            let off = (*a.add(k) as usize) - 1;
            bm[off / 64] |= 1u64 << (off & 63);
        }
        p.kind = SIFT_TIDP_BITMAP;
        p.n = 0;
        p.payload_off = row;
    }
}
fn page_add(br: &mut SiftTidBridge, sb_idx: u32, page: usize, rec: u32, off: u16) {
    unsafe {
        let kind = (*br.pages.add(rec as usize)).kind;
        if kind == SIFT_TIDP_ARRAY {
            let (n, payload_off) = {
                let p = &*br.pages.add(rec as usize);
                (p.n as usize, p.payload_off as usize)
            };
            let a = core::slice::from_raw_parts_mut(
                br.array_pool.add(payload_off),
                SIFT_TIDP_ARRAY_MAX,
            );
            let mut i = 0usize;
            while i < n && a[i] < off {
                i += 1;
            }
            if i < n && a[i] == off {
                return;
            }
            if n < SIFT_TIDP_ARRAY_MAX {
                a.copy_within(i..n, i + 1);
                a[i] = off;
                (*br.pages.add(rec as usize)).n = (n + 1) as u8;
                br.ntids += 1;
                return;
            }
            if over_budget(br) {
                page_lossy(br, sb_idx, page, rec);
                return;
            }
            promote(br, rec);
        }
        let bm_off = (*br.pages.add(rec as usize)).payload_off as usize;
        let bit_idx = (off as usize) - 1;
        let w = &mut (*br.bm_pool.add(bm_off))[bit_idx / 64];
        let bit = 1u64 << (bit_idx & 63);
        if (*w & bit) == 0 {
            br.ntids += 1;
            *w |= bit;
        }
    }
}
fn page_superblock(br: &mut SiftTidBridge, blk: u32, page: usize, bit: u64) -> Option<u32> {
    unsafe {
        let rec = open_sb(br, block_sb(blk));
        if rec == NONE {
            return None;
        }
        let s = &mut *br.sbs.add(rec as usize);
        if (s.lossy_mask[page / 64] & bit) != 0 {
            return None;
        }
        if (s.page_mask[page / 64] & bit) == 0 && over_budget(br) {
            s.page_mask[page / 64] |= bit;
            s.lossy_mask[page / 64] |= bit;
            br.flags |= SIFT_TBR_HAS_LOSSY;
            return None;
        }
        Some(rec)
    }
}
fn lookup_or_init_sb(br: &mut SiftTidBridge, blk: u32) -> Option<(u32, usize, u64, bool)> {
    let page = page_of(blk);
    let bit = page_bit(page);
    let sb_idx = page_superblock(br, blk, page, bit)?;
    let already = unsafe { ((*br.sbs.add(sb_idx as usize)).page_mask[page / 64] & bit) != 0 };
    Some((sb_idx, page, bit, already))
}
fn add_entry(br: &mut SiftTidBridge, key: u64, has: u32, score: f32, loc: SiftTidRowLoc) {
    unsafe {
        let blk = key_block(key);
        let off = (key & 0xFFFF) as usize;
        if br.finalized || !(1..=SIFT_TIDB_MAX_OFFSET).contains(&off) || (has & !br.flags) != 0 {
            return;
        }
        let Some((sb_idx, page, bit, already)) = lookup_or_init_sb(br, blk) else {
            return;
        };
        let rec = if !already {
            let r = new_page(br, blk);
            if r == NONE {
                return;
            }
            (*br.sbs.add(sb_idx as usize)).page_mask[page / 64] |= bit;
            r
        } else if br.hot_blk == blk {
            br.hot_page
        } else {
            map_find(&br.page_map, blk)
        };
        br.hot_blk = blk;
        br.hot_page = rec;
        page_add(br, sb_idx, page, rec, off as u16);
        if has == 0 || (*br.pages.add(rec as usize)).kind == SIFT_TIDP_LOSSY {
            return;
        }
        if over_budget(br) {
            page_lossy(br, sb_idx, page, rec);
            return;
        }
        if br.npending == br.pending_cap {
            let new_cap = (br.pending_cap.saturating_mul(2)).max(64);
            if !crate::sys::root::filter::grow_c_array(
                br.mcxt,
                &mut br.pending,
                br.npending as usize,
                new_cap as usize,
            ) {
                return;
            }
            br.pending_cap = new_cap;
        }
        let idx = br.npending as usize;
        *br.pending.add(idx) = SiftTidBridgePending {
            key,
            loc,
            score,
            seq: br.npending as u32,
            has,
            pad: 0,
        };
        br.npending += 1;
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tidbridge_bytes(br: *const SiftTidBridge) -> usize {
    unsafe { br.as_ref() }.map_or(0, bridge_bytes)
}
#[unsafe(no_mangle)]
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
#[unsafe(no_mangle)]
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
        host_free_ptr(br.scores.cast());
        host_free_ptr(br.rowlocs.cast());
        br.scores = ptr::null_mut();
        br.rowlocs = ptr::null_mut();
        map_clear(&mut br.sb_map);
        map_clear(&mut br.page_map);
        clear_build(br);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tidbridge_add_tid(br: *mut SiftTidBridge, key: u64) {
    if let Some(br) = unsafe { br.as_mut() } {
        add_entry(br, key, 0, 0.0, SiftTidRowLoc::default());
    }
}
pub unsafe fn sift_tidbridge_add_page_mask(br: *mut SiftTidBridge, blk: u32, offmask: *const u64) {
    unsafe {
        if br.is_null() || offmask.is_null() {
            return;
        }
        let br = &mut *br;
        let mask = &*(offmask.cast::<[u64; SIFT_OFFMASK_WORDS]>());
        let n = row_count(mask);
        if n == 0 || br.finalized || (br.flags & SIDE_FLAGS) != 0 {
            return;
        }
        let Some((sb_idx, page, bit, already)) = lookup_or_init_sb(br, blk) else {
            return;
        };
        let rec = if !already {
            let r = new_bitmap_page(br, blk);
            if r == NONE {
                return;
            }
            {
                let bm_off = (*br.pages.add(r as usize)).payload_off as usize;
                *br.bm_pool.add(bm_off) = *mask;
                (*br.sbs.add(sb_idx as usize)).page_mask[page / 64] |= bit;
            }
            br.ntids += n as u64;
            r
        } else {
            let r = if br.hot_blk == blk {
                br.hot_page
            } else {
                map_find(&br.page_map, blk)
            };
            if (*br.pages.add(r as usize)).kind == SIFT_TIDP_ARRAY {
                if over_budget(br) {
                    page_lossy(br, sb_idx, page, r);
                    return;
                }
                promote(br, r);
            }
            {
                let bm_off = (*br.pages.add(r as usize)).payload_off as usize;
                let dst = &mut *br.bm_pool.add(bm_off);
                for w in 0..SIFT_OFFMASK_WORDS {
                    let added = mask[w] & !dst[w];
                    dst[w] |= mask[w];
                    br.ntids += added.count_ones() as u64;
                }
            }
            r
        };
        br.hot_blk = blk;
        br.hot_page = rec;
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tidbridge_add_score(br: *mut SiftTidBridge, key: u64, score: f32) {
    unsafe {
        if let Some(br) = br.as_mut() {
            add_entry(
                br,
                key,
                SIFT_TBR_HAS_SCORES,
                score,
                SiftTidRowLoc::default(),
            );
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tidbridge_add_rowloc(
    br: *mut SiftTidBridge,
    key: u64,
    loc: SiftTidRowLoc,
) {
    if let Some(br) = unsafe { br.as_mut() } {
        add_entry(br, key, SIFT_TBR_HAS_ROWLOC, 0.0, loc);
    }
}

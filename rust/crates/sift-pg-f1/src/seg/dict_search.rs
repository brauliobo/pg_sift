use crate::core::ctest::{
    SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_ICONTAINS, SIFT_COL_CMP_LE,
    SIFT_COL_CMP_LT, SIFT_COL_CMP_PREFIX, SIFT_COL_CMP_SUFFIX,
};
use crate::host::{sift_cseg_bisect, sift_cseg_bisect_slots, sift_cseg_dict_heavy, sift_cseg_dict_spent};
use crate::seg::dict::{
    BISECT_MIN, cdict_hash_cb, cdict_hash_pos, cdict_hash_slots, dict_count_head, dict_count_nb, dict_perm_read,
    look_bytes,
};
use crate::seg::segment::Segment;
use crate::seg::vers_live::look_load_impl;
use crate::seg::{
    BISECT_NOSTR, BISECT_STR, BisectSlotC, DICT_BLOCK, DICT_PARSE_COST, DICT_READ_COST, DICT_ZSTD_COST, DictLookC,
    SiftCBisectC, SiftCBisectSlotsC, head_cached, seg_corrupt,
};
use crate::table::col::dict::SiftColValueC;
use crate::table::col::dict_order::sift_cstrs_contains;
use core::cell::Cell;
use core::cmp::Ordering;
use core::ffi::c_int;
pub(super) use sift_abi::col::DICT_PARSE_THRESHOLD;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes_seeded;
pub(super) const HASH_WINDOW: u32 = 32;
pub(super) const SIG_CHUNK: u32 = 64 * 1024;
pub(super) const COUNT_PACKED_MAX: usize = DICT_BLOCK * 32 / 8;
#[inline]
pub(super) fn colop_scans(op: c_int) -> bool {
    (op as u32) == SIFT_COL_CMP_CONTAINS || (op as u32) == SIFT_COL_CMP_ICONTAINS || (op as u32) == SIFT_COL_CMP_SUFFIX
}
#[inline]
pub(super) fn tsig_bit(tri: &[u8], lg: u32) -> u32 {
    let x = u32::from(tri[0]) | (u32::from(tri[1]) << 8) | (u32::from(tri[2]) << 16);
    x.wrapping_mul(0x9E37_79B1u32) >> (32 - lg)
}
pub(super) struct Bisection<'a, 's> {
    dict: &'a mut DictLookC<'s>,
    seg: Segment<'s>,
    slots: &'a [Cell<BisectSlotC>],
}
impl<'a, 's> Bisection<'a, 's> {
    pub(super) unsafe fn new(dict: &'a mut DictLookC<'s>) -> Self {
        // SAFETY: the lookup belongs to an open segment that pins both cache entries.
        unsafe {
            let seg = Segment::for_lookup(dict);
            if !dict.bc_tried {
                dict.bc_tried = true;
                if dict.n >= BISECT_MIN && head_cached() {
                    if dict.bc.is_none() {
                        dict.bc = sift_cseg_bisect(core::ptr::from_ref(seg.record()).cast_mut().cast(), dict.col)
                            .cast::<SiftCBisectC>()
                            .as_ref();
                    }
                    dict.slots =
                        sift_cseg_bisect_slots(core::ptr::from_ref(seg.record()).cast_mut().cast(), dict.col, dict.n)
                            .cast();
                }
            }
            let head = dict.slots.cast::<SiftCBisectSlotsC>();
            let slots = match head.as_ref() {
                Some(h) => opt_slice(head.add(1).cast(), h.mask as usize + 1),
                None => &[],
            };
            Self { seg, slots, dict }
        }
    }
    fn slot(&self, pos: u32) -> Option<&'a Cell<BisectSlotC>> {
        let mask = self.slots.len().checked_sub(1)?;
        Some(&self.slots[(pos.wrapping_mul(0x9E37_79B1) >> 8) as usize & mask])
    }
    fn read_perm(&self, pos: u32) -> Result<u32, SiftError> {
        if let Some(bc) = self.dict.bc {
            bc.spent.set(bc.spent.get() + DICT_READ_COST);
        }
        let mut code = [0u32; 1];
        dict_perm_read(self.seg, self.dict, pos, &mut code)?;
        let code = code[0];
        if code >= self.dict.n {
            return Err(seg_corrupt(format!(
                "The order of the dictionary of leaf {} names code {code} of {}.",
                self.dict.col, self.dict.n
            )));
        }
        Ok(code)
    }
    fn compare(&mut self, pos: u32, key: &[u8]) -> Result<Ordering, SiftError> {
        let cached = self.slot(pos).map(|slot| (slot, slot.get()));
        if let Some((slot, mut hit)) = cached.filter(|(_, s)| s.pos1 == pos + 1) {
            hit.hits = hit.hits.saturating_add(1);
            slot.set(hit);
            if hit.len != BISECT_NOSTR {
                return Ok(hit.str_buf[..usize::from(hit.len)].cmp(key));
            }
            return Ok(look_bytes(self.dict, hit.code)?.cmp(key));
        }
        let code = self.read_perm(pos)?;
        let bytes = look_bytes(self.dict, code)?;
        if let Some((slot, mut entry)) = cached {
            if entry.pos1 == 0 || entry.hits == 0 {
                entry.pos1 = pos + 1;
                entry.code = code;
                entry.hits = 0;
                entry.len = if bytes.len() <= BISECT_STR {
                    entry.str_buf[..bytes.len()].copy_from_slice(bytes);
                    bytes.len() as u16
                } else {
                    BISECT_NOSTR
                };
            } else {
                entry.hits -= 1;
            }
            slot.set(entry);
        }
        Ok(bytes.cmp(key))
    }
    fn bound(&mut self, key: &[u8], upper: bool) -> Result<u32, SiftError> {
        Ok(sift_host::sort::try_partition_point_usize(0, self.dict.n as usize, |mid| {
            let ord = self.compare(mid as u32, key)?;
            Ok(if upper { ord != Ordering::Greater } else { ord == Ordering::Less })
        })? as u32)
    }
    fn equal(&mut self, key: &[u8]) -> Result<(u32, u32), SiftError> {
        let from = self.bound(key, false)?;
        let found = from < self.dict.n && self.compare(from, key)? == Ordering::Equal;
        Ok((from, from + u32::from(found)))
    }
    pub(super) fn find(&mut self, key: &[u8]) -> Result<i64, SiftError> {
        let (pos, end) = self.equal(key)?;
        if pos == end {
            return Ok(-1);
        }
        match self.slot(pos).map(Cell::get).filter(|s| s.pos1 == pos + 1) {
            Some(s) => Ok(i64::from(s.code)),
            None => self.read_perm(pos).map(i64::from),
        }
    }
    pub(super) fn range(&mut self, op: c_int, key: &[u8]) -> Result<(u32, u32), SiftError> {
        let n = self.dict.n;
        match op as u32 {
            SIFT_COL_CMP_LT => Ok((0, self.bound(key, false)?)),
            SIFT_COL_CMP_LE => Ok((0, self.bound(key, true)?)),
            SIFT_COL_CMP_GT => Ok((self.bound(key, true)?, n)),
            SIFT_COL_CMP_GE => Ok((self.bound(key, false)?, n)),
            SIFT_COL_CMP_PREFIX => {
                if key.is_empty() {
                    return Ok((0, n));
                }
                let from = self.bound(key, false)?;
                let mut next = key.to_vec();
                while let Some(last) = next.last_mut() {
                    if *last < u8::MAX {
                        *last += 1;
                        let to = self.bound(&next, false)?;
                        return Ok((from, to));
                    }
                    next.pop();
                }
                Ok((from, n))
            }
            _ => Ok((0, n)),
        }
    }
}
pub(super) unsafe fn look_find_hash(lr: &mut DictLookC<'_>, needle: &[u8]) -> Result<i64, SiftError> {
    unsafe {
        let h = hash_bytes_seeded(needle, 0);
        let ns = cdict_hash_slots(lr.n);
        let cb = cdict_hash_cb(lr.n);
        let fp = (h as u32) & (u32::MAX >> cb);
        let mut i = cdict_hash_pos(h, ns);
        let mut win = [0u32; HASH_WINDOW as usize];
        let seg = Segment::for_lookup(lr);
        let mut probed = 0u32;
        loop {
            if probed >= ns {
                break;
            }
            let k = HASH_WINDOW.min(ns - i);
            seg.read(lr.hash_at + u64::from(i) * 4, &mut win[..k as usize])?;
            for &slot in win.iter().take(k as usize) {
                probed += 1;
                if slot == 0 {
                    return Ok(-1);
                }
                if (slot >> cb) != fp {
                    continue;
                }
                let code = (slot & (u32::MAX >> (32 - cb))) - 1;
                if code >= lr.n {
                    return Err(seg_corrupt(format!(
                        "The hash of the dictionary of leaf {} names code {code} of {}.",
                        lr.col, lr.n
                    )));
                }
                let loads = lr.loads;
                let matched = look_bytes(lr, code)? == needle;
                let cost = if lr.loads != loads { DICT_ZSTD_COST } else { DICT_READ_COST };
                sift_cseg_dict_spent(core::ptr::from_ref(seg.record()).cast_mut().cast(), lr.col, cost);
                if matched {
                    return Ok(i64::from(code));
                }
            }
            i = if i + k == ns { 0 } else { i + k };
        }
        Ok(-1)
    }
}
pub(super) unsafe fn look_contains(
    lr: &mut DictLookC<'_>,
    op: c_int,
    values: &[SiftColValueC],
    lut: &mut [u64],
) -> Result<(u32, u32), SiftError> {
    let first_value = &values[0];
    // SAFETY: the caller holds the lookup and all search values through this scan.
    let (seg, needle) =
        unsafe { (Segment::for_lookup(lr), opt_slice(first_value.as_str_ptr(), first_value.len as usize)) };
    let mut bits = Vec::new();
    let mut sig = Vec::new();
    let sigbytes = if lr.sig_at != 0 { (1usize << lr.sig_lg) / 8 } else { 0 };
    if sigbytes != 0 && op as u32 == SIFT_COL_CMP_CONTAINS {
        bits.extend(needle.windows(3).map(|tri| tsig_bit(tri, lr.sig_lg)));
    }
    let per = if bits.is_empty() { 0 } else { (SIG_CHUNK as usize / sigbytes).max(1) };
    sig.resize(per * sigbytes, 0u8);
    let nblks = lr.n.div_ceil(DICT_BLOCK as u32);
    let (mut count, mut passed) = (0u32, 0u32);
    let mut off = [0u32; DICT_BLOCK + 1];
    for (b, word) in lut[..nblks as usize].iter_mut().enumerate() {
        if per != 0 {
            let index = b % per;
            if index == 0 {
                let got = per.min(nblks as usize - b);
                seg.read(lr.sig_at + (b * sigbytes) as u64, &mut sig[..got * sigbytes])?;
            }
            let block = &sig[index * sigbytes..][..sigbytes];
            if bits.iter().any(|&bit| block[(bit >> 3) as usize] & (1 << (bit & 7)) == 0) {
                continue;
            }
        }
        passed += 1;
        let b = b as u32;
        if lr.blkno != b {
            look_load_impl(lr, b)?;
        }
        let cnt = (DICT_BLOCK as u32).min(lr.n - b * DICT_BLOCK as u32) as usize;
        let offsets = &lr.blkoff[..=cnt];
        if op as u32 == SIFT_COL_CMP_SUFFIX {
            *word = 0;
            for (i, pair) in offsets.windows(2).enumerate() {
                if lr.blkraw[usize::from(pair[0])..usize::from(pair[1])].ends_with(needle) {
                    *word |= 1u64 << i;
                }
            }
        } else {
            for (slot, &at) in off.iter_mut().zip(offsets) {
                *slot = u32::from(at);
            }
            // SAFETY: each decoded block fits one word and has cnt + 1 offsets.
            unsafe {
                sift_cstrs_contains(
                    word,
                    lr.blkraw.as_ptr().cast(),
                    off.as_ptr(),
                    cnt as u32,
                    op,
                    values.as_ptr(),
                    values.len() as c_int,
                )
            };
        }
        count += word.count_ones();
    }
    if lr.sig_at != 0 && passed * 2 > nblks {
        // SAFETY: the lookup pins its segment through this scan.
        unsafe {
            sift_cseg_dict_heavy(
                core::ptr::from_ref(seg.record()).cast_mut().cast(),
                lr.col,
                u64::from(lr.n) * DICT_PARSE_COST,
            )
        };
    }
    Ok((count, passed))
}
pub(super) fn count_block(
    seg: Segment<'_>,
    l: &DictLookC<'_>,
    b: u32,
    base_out: &mut u32,
    vals: &mut [u32; DICT_BLOCK],
) -> Result<(), SiftError> {
    let rec: [u32; 4] = seg.read_one(l.cum_at + u64::from(b) * 8)?;
    let cmin: u8 = seg.read_one(l.cum_at + 8 * u64::from(dict_count_nb(l.n) + 1) + u64::from(b))?;
    let bytes = rec[3].wrapping_sub(rec[1]);
    if rec[3] < rec[1] || !bytes.is_multiple_of(8) || (bytes as usize) > COUNT_PACKED_MAX || rec[2] < rec[0] {
        return Err(seg_corrupt(format!(
            "The row counts of the dictionary of leaf {} are malformed at block {b}.",
            l.col
        )));
    }
    let mut buf = [0u8; COUNT_PACKED_MAX + 8];
    if bytes > 0 {
        seg.read(l.cum_at + dict_count_head(l.n) + u64::from(rec[1]), &mut buf[..bytes as usize])?;
    }
    *base_out = rec[0];
    vals.fill(u32::from(cmin));
    let w = bytes / 8;
    if w > 0 {
        let mask = ((1u64 << w) - 1) as u32;
        for (i, slot) in vals.iter_mut().enumerate() {
            let bit = (i as u32) * w;
            let byte = (bit / 8) as usize;
            let x = u64::from_ne_bytes([
                buf[byte],
                buf[byte + 1],
                buf[byte + 2],
                buf[byte + 3],
                buf[byte + 4],
                buf[byte + 5],
                buf[byte + 6],
                buf[byte + 7],
            ]);
            *slot += ((x >> (bit % 8)) as u32) & mask;
        }
    }
    Ok(())
}
pub(super) fn look_cum(seg: Segment<'_>, l: &DictLookC<'_>, pos: u32) -> Result<u32, SiftError> {
    let b = pos / (DICT_BLOCK as u32);
    if pos.is_multiple_of(DICT_BLOCK as u32) {
        return seg.read_one(l.cum_at + u64::from(b) * 8);
    }
    let mut base = 0u32;
    let mut vals = [0u32; DICT_BLOCK];
    count_block(seg, l, b, &mut base, &mut vals)?;
    for &v in vals.iter().take((pos % (DICT_BLOCK as u32)) as usize) {
        base += v;
    }
    Ok(base)
}
pub(super) unsafe fn dict_places(l: &mut DictLookC<'_>, op: c_int, c: &SiftColValueC) -> Result<(u32, u32), SiftError> {
    // SAFETY: the caller holds the search key and the segment for the duration of the lookup.
    let (mut search, key) = unsafe { (Bisection::new(l), opt_slice(c.as_str_ptr(), c.len as usize)) };
    if op as u32 == SIFT_COL_CMP_EQ { search.equal(key) } else { search.range(op, key) }
}

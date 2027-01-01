use super::{MAX_ALLOC_SIZE, SIFT_ENT_ROUTE_MAGIC, SIFT_ENT_ROUTE_VER, host_palloc, host_pfree};
use crate::cube::abi::Section;
use crate::cube::abi::SiftPairBlockV2C;

use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
const SIFT_ROUTE_KEY_MASK_CACHE_MAX: u64 = 16 * 1024 * 1024;
use crate::cube::wire::{WireCursor, wire_unzig};
use crate::f2::consts::{
    SIFT_ENT_ROUTE_EXACT, SIFT_ENT_ROUTE_FENCE, SIFT_ENT_ROUTE_MULT, SIFT_ENT_ROUTE_MULTI, SIFT_PCK2_BLK_HAS_MULT,
    SIFT_PCK2_BLK_SINGLETON,
};
use crate::f2::scope::common::SIFT_ENT_ROUTE_HAS_PARTS;
pub use sift_f2_scope_store::store_route_members_wire_types::CSiftPairCkptV2Hdr;
use sift_pg_f2_storage::host::SectionBytes;
#[derive(Debug, Default)]
pub struct CheckpointCursor<'a> {
    s: Section<'a>,
    h: CSiftPairCkptV2Hdr,
    valid: bool,
    bidx: u64,
    blk: SiftPairBlockV2C,
    has_next_first: bool,
    next_first: i64,
    block: Option<SectionBytes<'a>>,
    pos: usize,
    cur_bad: bool,
    mem_idx: u16,
    cur_mem: i64,
    cur_nd: u64,
    peek_valid: bool,
    have_last: bool,
    last_mem: i64,
    last_pos: usize,
    last_nd: u64,
    have_prev_query: bool,
    prev_query_mem: i64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeMultiKeyList {
    pub keys: *mut i64,
    pub offs: *mut u32,
    pub cnts: *mut u32,
    pub nmulti: u32,
    pub nkeys: u32,
    pub cap_keys: u32,
    pub pad: u32,
}
use super::dj_rt::sift_f2b_hook_pck2_read_hdr;
use crate::cube::abi::SiftScopeReadMaskC;
use crate::cube::mask::sift_rs_f2a_scope_rmask_members;
use crate::host::maxalign64 as mroute_pad8;
use crate::pg::check_interrupts;
fn decode_keys(cur: &mut WireCursor<'_>, nd: u64, has_mult: bool, keys: &mut [i64]) -> u32 {
    let (mut total, mut k) = (0u64, 0i64);
    for j in 0..nd {
        if cur.bad {
            break;
        }
        let v = cur.get_var();
        k = if j == 0 { wire_unzig(v) } else { k.wrapping_add(v as i64) };
        let mult = if has_mult { cur.get_var().wrapping_add(1) } else { 1 };
        let next = total.saturating_add(mult);
        if total < keys.len() as u64 {
            let end = next.min(keys.len() as u64) as usize;
            keys[total as usize..end].fill(k);
        }
        total = next;
    }
    total.min(u32::MAX as u64) as u32
}
fn pck2_reset_block(c: &mut CheckpointCursor<'_>) {
    c.pos = 0;
    c.cur_bad = false;
    c.mem_idx = 0;
    c.cur_mem = c.blk.first_member;
    c.cur_nd = 0;
    c.peek_valid = false;
    c.have_last = false;
    c.have_prev_query = false;
}
fn pck2_load_block(c: &mut CheckpointCursor<'_>, bidx: u64) -> Result<(), SiftError> {
    let nread = if bidx + 1 < c.h.nblocks { 2 } else { 1 };
    let mut pair = [SiftPairBlockV2C::default(); 2];
    c.s.read_slice(c.h.blocks_off + bidx * size_of::<SiftPairBlockV2C>() as u64, &mut pair[..nread])?;
    c.blk = pair[0];
    c.has_next_first = nread == 2;
    c.next_first = if nread == 2 { pair[1].first_member } else { 0 };
    c.bidx = bidx;
    c.block = Some(c.s.view(c.h.data_off + c.blk.data_off, u64::from(c.blk.data_len))?);
    pck2_reset_block(c);
    Ok(())
}
fn pck2_bsearch(c: &CheckpointCursor<'_>, lo: u64, hi: u64, member: i64) -> Result<u64, SiftError> {
    sift_host::sort::try_partition_point_u64(lo, hi, |mid| {
        let b: SiftPairBlockV2C = c.s.read_nth(c.h.blocks_off, mid)?;
        Ok(b.first_member <= member)
    })
}
impl<'a> CheckpointCursor<'a> {
    pub fn lookup(&mut self, member: i64, keys: &mut [i64]) -> Result<u32, SiftError> {
        if !self.valid {
            return Ok(0);
        }
        if self.have_last && self.last_mem == member {
            let bytes = self.block.as_deref().unwrap_or_default();
            return Ok(decode_keys(
                &mut WireCursor::new(&bytes[self.last_pos..]),
                self.last_nd,
                self.blk.flags & SIFT_PCK2_BLK_HAS_MULT != 0,
                keys,
            ));
        }
        if self.bidx == u64::MAX || member < self.blk.first_member {
            let hi = if self.bidx == u64::MAX { self.h.nblocks } else { self.bidx };
            let lo = pck2_bsearch(self, 0, hi, member)?;
            if lo == 0 {
                return Ok(0);
            }
            pck2_load_block(self, lo - 1)?;
        } else if self.has_next_first && member >= self.next_first {
            pck2_load_block(self, self.bidx + 1)?;
            if self.has_next_first && member >= self.next_first {
                let lo = pck2_bsearch(self, self.bidx + 2, self.h.nblocks, member)?;
                pck2_load_block(self, lo - 1)?;
            }
        } else if self.peek_valid && member < self.cur_mem {
            if self.have_prev_query && member >= self.prev_query_mem {
                self.prev_query_mem = member;
                return Ok(0);
            }
            pck2_reset_block(self);
        } else if !self.peek_valid && self.mem_idx > 0 && member <= self.cur_mem {
            pck2_reset_block(self);
        }
        let singleton = (self.blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
        let has_mult = (self.blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
        let bytes = self.block.as_deref().unwrap_or_default();
        let mut cur = WireCursor::new(&bytes[self.pos..]);
        cur.bad = self.cur_bad;
        let (mut mem_idx, mut cur_mem, mut cur_nd, mut peek_valid) =
            (self.mem_idx, self.cur_mem, self.cur_nd, self.peek_valid);
        let mut found_total = 0;
        for _ in mem_idx..self.blk.nmembers {
            if cur.bad {
                break;
            }
            if !peek_valid {
                if mem_idx > 0 {
                    cur_mem = cur_mem.wrapping_add(cur.get_var() as i64);
                }
                cur_nd = if singleton { 1 } else { cur.get_var() };
                peek_valid = true;
            }
            if cur.bad || cur_mem >= member {
                break;
            }
            cur.skip_vars(if has_mult { cur_nd.saturating_mul(2) } else { cur_nd });
            mem_idx += 1;
            peek_valid = false;
        }
        if peek_valid && !cur.bad && cur_mem == member {
            self.have_last = true;
            self.last_mem = member;
            self.last_pos = bytes.len() - cur.avail();
            self.last_nd = cur_nd;
            found_total = decode_keys(&mut cur, cur_nd, has_mult, keys);
            mem_idx += 1;
            peek_valid = false;
        }
        self.mem_idx = mem_idx;
        self.cur_mem = cur_mem;
        self.cur_nd = cur_nd;
        self.peek_valid = peek_valid;
        self.have_prev_query = true;
        self.prev_query_mem = member;
        self.pos = bytes.len() - cur.avail();
        self.cur_bad = cur.bad;
        Ok(found_total)
    }
    pub(super) fn keys<'b>(&mut self, member: i64, buf: &'b mut Vec<i64>) -> Result<&'b [i64], SiftError> {
        let count = self.lookup(member, buf)? as usize;
        if count > buf.len() {
            buf.resize(count, 0);
            self.lookup(member, buf)?;
        }
        Ok(&buf[..count])
    }

    pub fn open(s: Section<'a>) -> Result<Self, SiftError> {
        let mut cur = Self { s, bidx: u64::MAX, ..Self::default() };
        if !s.is_empty() {
            let mut ok = false;
            unsafe {
                sift_f2b_hook_pck2_read_hdr(s, &mut cur.h, &mut ok)?;
            }
            cur.valid = ok && cur.h.nblocks > 0;
        }
        Ok(cur)
    }
}
pub(super) fn copy_slice_to_pg<T: Copy>(src: &[T], min_elems: usize) -> Result<*mut T, SiftError> {
    let n = src.len().max(min_elems);
    let dst = host_palloc(n * size_of::<T>(), false)?.cast::<T>();
    unsafe { sift_pg_base::guard::write_slice(dst, src.as_ref()) };
    Ok(dst)
}
pub(super) struct RoutedMembers {
    pub keys: *mut i64,
    pub nkeys: u32,
    pub keyless: *mut i64,
    pub nkeyless: u32,
    pub multi: CSiftScopeMultiKeyList,
}
pub(super) fn finish_route_members_keys(
    keys: &mut Vec<i64>,
    keyless: &[i64],
    offs: &[u32],
    cnts: &[u32],
    multi_keys: &[i64],
) -> Result<RoutedMembers, SiftError> {
    keys.sort_unstable();
    keys.dedup();
    Ok(RoutedMembers {
        keys: copy_slice_to_pg(keys, 1)?,
        nkeys: keys.len() as u32,
        keyless: copy_slice_to_pg(keyless, 1)?,
        nkeyless: keyless.len() as u32,
        multi: if offs.is_empty() {
            sift_pg_base::zero::FromZeros::new_zeroed()
        } else {
            CSiftScopeMultiKeyList {
                offs: copy_slice_to_pg(offs, 1)?,
                cnts: copy_slice_to_pg(cnts, 1)?,
                keys: copy_slice_to_pg(multi_keys, 1)?,
                nmulti: offs.len() as u32,
                nkeys: multi_keys.len() as u32,
                cap_keys: multi_keys.len() as u32,
                pad: 0,
            }
        },
    })
}
pub(super) fn route_members_keys(
    m: &crate::cube::abi::SiftScopeMetaC,
    members: &[i64],
) -> Result<RoutedMembers, SiftError> {
    let (s_ptr, pck2_ptr) = (m.member_keys.get(), m.pair_ckpt_v2.get());
    if members.is_empty() {
        return finish_route_members_keys(&mut Vec::new(), members, &[], &[], &[]);
    }
    let use_pck2 = !pck2_ptr.is_empty();
    let mut pcur = CheckpointCursor::open(pck2_ptr)?;
    let mut keys_vec: Vec<i64> = Vec::with_capacity(members.len().max(16));
    let mut keyless_vec: Vec<i64> = Vec::new();
    let mut multi_offs: Vec<u32> = Vec::new();
    let mut multi_cnts: Vec<u32> = Vec::new();
    let mut multi_keys: Vec<i64> = Vec::new();
    let mut tmp: Vec<i64> = Vec::with_capacity(16);
    let mut all_keyless = false;
    let (mut keys_off, mut fences_off, mut ids_off, mut refs_off, mut over_off) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut h_nentities, mut h_nhome, mut h_nfences, mut h_noverflow) = (0u32, 0u32, 0u32, 0u32);
    if !use_pck2 {
        let slen = s_ptr.len();
        if slen < 32 {
            all_keyless = true;
        } else {
            let mut hb = [0u8; 32];
            s_ptr.read_into(0, &mut hb)?;
            let magic = u32::from_le_bytes([hb[0], hb[1], hb[2], hb[3]]);
            let ver = u16::from_le_bytes([hb[4], hb[5]]);
            let flags = u16::from_le_bytes([hb[6], hb[7]]);
            h_nentities = u32::from_le_bytes([hb[8], hb[9], hb[10], hb[11]]);
            h_noverflow = u32::from_le_bytes([hb[12], hb[13], hb[14], hb[15]]);
            h_nhome = u32::from_le_bytes([hb[16], hb[17], hb[18], hb[19]]);
            h_nfences = u32::from_le_bytes([hb[20], hb[21], hb[22], hb[23]]);
            let base_len = 32
                + 8 * u64::from(h_nhome)
                + 8 * u64::from(h_nfences)
                + 8 * u64::from(h_nentities)
                + mroute_pad8(4 * u64::from(h_nentities))
                + mroute_pad8(4 * u64::from(h_noverflow));
            let allowed = SIFT_ENT_ROUTE_HAS_PARTS | SIFT_ENT_ROUTE_MULT | SIFT_ENT_ROUTE_EXACT;
            let expected_fences = u64::from(h_nentities).div_ceil(u64::from(SIFT_ENT_ROUTE_FENCE));
            let len_ok = if (flags & SIFT_ENT_ROUTE_HAS_PARTS) != 0 { base_len + 16 <= slen } else { base_len == slen };
            if magic != SIFT_ENT_ROUTE_MAGIC
                || ver != SIFT_ENT_ROUTE_VER
                || (flags & !allowed) != 0
                || h_nentities == 0
                || u64::from(h_nfences) != expected_fences
                || !len_ok
            {
                all_keyless = true;
            } else {
                keys_off = 32;
                fences_off = keys_off + 8 * u64::from(h_nhome);
                ids_off = fences_off + 8 * u64::from(h_nfences);
                refs_off = ids_off + 8 * u64::from(h_nentities);
                over_off = refs_off + mroute_pad8(4 * u64::from(h_nentities));
            }
        }
    }
    let mut cur_f = 0u32;
    let mut blk_f = u32::MAX;
    let mut blk_cnt = 0usize;
    let mut blk_ids = [0i64; SIFT_ENT_ROUTE_FENCE as usize];
    if !all_keyless {
        for &mem in members {
            check_interrupts()?;
            tmp.clear();
            if use_pck2 {
                tmp.resize(16, 0);
                let count = pcur.keys(mem, &mut tmp)?.len();
                if count == 0 {
                    keyless_vec.push(mem);
                    continue;
                }
                tmp.truncate(count);
            } else {
                let lo = sift_host::sort::try_partition_point_usize(cur_f as usize, h_nfences as usize, |mid| {
                    Ok(s_ptr.read::<i64>(fences_off + (mid as u64) * 8)? <= mem)
                })? as u32;
                if lo == 0 {
                    keyless_vec.push(mem);
                    continue;
                }
                let f = lo - 1;
                cur_f = f;
                if f != blk_f {
                    blk_cnt = SIFT_ENT_ROUTE_FENCE.min(h_nentities - f * SIFT_ENT_ROUTE_FENCE) as usize;
                    let mut raw_ids = vec![0u8; blk_cnt * 8];
                    s_ptr.read_into(ids_off + u64::from(f) * u64::from(SIFT_ENT_ROUTE_FENCE) * 8, &mut raw_ids)?;
                    for idx in 0..blk_cnt {
                        let s = &raw_ids[idx * 8..(idx + 1) * 8];
                        blk_ids[idx] = i64::from_le_bytes(s.try_into().unwrap_or([0; 8]));
                    }
                    blk_f = f;
                }
                let Ok(b_lo) = blk_ids[..blk_cnt].binary_search(&mem) else {
                    keyless_vec.push(mem);
                    continue;
                };
                let at = f * SIFT_ENT_ROUTE_FENCE + (b_lo as u32);
                let r = s_ptr.read::<u32>(refs_off + u64::from(at) * 4)?;
                let (cnt, off) = if (r & SIFT_ENT_ROUTE_MULTI) != 0 {
                    let o = r & !SIFT_ENT_ROUTE_MULTI;
                    if o >= h_noverflow {
                        all_keyless = true;
                        break;
                    }
                    let c = s_ptr.read::<u32>(over_off + u64::from(o) * 4)?;
                    if c == 0 || c > h_noverflow - (o + 1) {
                        all_keyless = true;
                        break;
                    }
                    (c, o + 1)
                } else {
                    if r >= h_nhome {
                        all_keyless = true;
                        break;
                    }
                    (1u32, 0u32)
                };
                for q in 0..cnt {
                    let k = if (r & SIFT_ENT_ROUTE_MULTI) != 0 {
                        let kval = s_ptr.read::<u32>(over_off + u64::from(off + q) * 4)?;
                        if kval >= h_nhome {
                            all_keyless = true;
                            break;
                        }
                        kval
                    } else {
                        r
                    };
                    tmp.push(s_ptr.read::<i64>(keys_off + u64::from(k) * 8)?);
                }
                if all_keyless {
                    break;
                }
            }
            tmp.sort_unstable();
            tmp.dedup();
            if tmp.len() == 1 {
                keys_vec.push(tmp[0]);
            } else if !tmp.is_empty() {
                multi_offs.push(multi_keys.len() as u32);
                multi_cnts.push(tmp.len() as u32);
                multi_keys.extend_from_slice(&tmp);
            }
        }
    }
    drop(pcur);
    if all_keyless {
        return finish_route_members_keys(&mut Vec::new(), members, &[], &[], &[]);
    }
    finish_route_members_keys(&mut keys_vec, &keyless_vec, &multi_offs, &multi_cnts, &multi_keys)
}
unsafe fn fetch_rmask_one(m: &crate::cube::abi::SiftScopeMetaC, key: i64) -> Result<SiftScopeReadMaskC, SiftError> {
    let mut mask = SiftScopeReadMaskC::default();
    unsafe {
        sift_rs_f2a_scope_rmask_members(m, &key, 1, ptr::null(), 0, ptr::null(), &mut mask)?;
    }
    Ok(mask)
}
pub(crate) unsafe fn sift_rs_f2b_member_mask_multi(
    m: &crate::cube::abi::SiftScopeMetaC,
    keys: &[i64],
    multi: &CSiftScopeMultiKeyList,
    mask: &mut SiftScopeReadMaskC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let words = usize::try_from(u64::from(mask.n).div_ceil(64)).unwrap_or(0);
        if multi.nmulti == 0 || words == 0 {
            return Ok(());
        }
        let (offs, cnts, mkeys) = (
            sift_pg_base::guard::opt_slice(multi.offs, multi.nmulti as usize),
            sift_pg_base::guard::opt_slice(multi.cnts, multi.nmulti as usize),
            sift_pg_base::guard::opt_slice(multi.keys, multi.nkeys as usize),
        );
        let want = sift_pg_base::guard::opt_slice_mut(mask.want, words);
        let mut uncov: Vec<usize> = Vec::with_capacity(multi.nmulti as usize);
        let mut ukeys: Vec<i64> = Vec::new();
        for j in 0..(multi.nmulti as usize) {
            let mk = &mkeys[offs[j] as usize..(offs[j] + cnts[j]) as usize];
            if mk.iter().any(|k| keys.binary_search(k).is_ok()) {
                continue;
            }
            uncov.push(j);
            ukeys.extend_from_slice(mk);
        }
        if uncov.is_empty() {
            return Ok(());
        }
        ukeys.sort_unstable();
        ukeys.dedup();
        let slab_words = (ukeys.len() as u64).saturating_mul(words as u64);
        if slab_words > (MAX_ALLOC_SIZE / size_of::<u64>()) as u64
            || slab_words.saturating_mul(8) > SIFT_ROUTE_KEY_MASK_CACHE_MAX
        {
            for &j in &uncov {
                check_interrupts()?;
                let mk = &mkeys[offs[j] as usize..(offs[j] + cnts[j]) as usize];
                let tmp = fetch_rmask_one(m, mk[0])?;
                let tmp_w = sift_pg_base::guard::opt_slice_mut(tmp.want, words);
                for &k in &mk[1..] {
                    let km = match fetch_rmask_one(m, k) {
                        Ok(km) => km,
                        Err(e) => {
                            host_pfree(tmp.want);
                            return Err(e);
                        }
                    };
                    let km_w = sift_pg_base::guard::opt_slice(km.want, words);
                    for w in 0..words {
                        tmp_w[w] &= km_w[w];
                    }
                    host_pfree(km.want);
                }
                for w in 0..words {
                    want[w] |= tmp_w[w];
                }
                host_pfree(tmp.want);
            }
            mask.kept = want.iter().map(|w| u64::from(w.count_ones())).sum();
            return Ok(());
        }
        let mut kmasks = vec![0u64; slab_words as usize];
        for (u, &uk) in ukeys.iter().enumerate() {
            check_interrupts()?;
            let km = fetch_rmask_one(m, uk)?;
            let km_w = sift_pg_base::guard::opt_slice(km.want, words);
            kmasks[u * words..(u + 1) * words].copy_from_slice(km_w);
            host_pfree(km.want);
        }
        let mut inter = vec![0u64; words];
        for &j in &uncov {
            let mk = &mkeys[offs[j] as usize..(offs[j] + cnts[j]) as usize];
            let u0 = ukeys.binary_search(&mk[0]).unwrap_or(0);
            inter.copy_from_slice(&kmasks[u0 * words..(u0 + 1) * words]);
            for &k in &mk[1..] {
                let uq = ukeys.binary_search(&k).unwrap_or(0);
                let src = &kmasks[uq * words..(uq + 1) * words];
                for w in 0..words {
                    inter[w] &= src[w];
                }
            }
            for w in 0..words {
                want[w] |= inter[w];
            }
        }
        mask.kept = want.iter().map(|w| u64::from(w.count_ones())).sum();
        Ok(())
    }
}

sift_pg_base::from_zeros!(CSiftScopeMultiKeyList);

use super::super::dj_rt::sift_f2b_hook_pck2_read_hdr;
use super::super::pg_leaf::sift_f2b_hook_bytes_view;
use super::super::route_members::{
    CSiftPairBlockV2, CSiftPairCkptV2Hdr, CSiftScopeMultiKeyList, copy_slice_to_pg,
    finish_route_members_keys, wire_get_var, wire_skip_var,
};
use super::super::{CSiftScopeSection, MAX_ALLOC_SIZE, host_pfree, read_section_into};
use crate::f2::consts::{SIFT_PCK2_BLK_HAS_MULT, SIFT_PCK2_BLK_SINGLETON};
use crate::f2::cube::wire::wire_unzig;
use crate::pg::check_interrupts;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;

const PCK2_DECODED_CACHE_MAX: usize = 16 * 1024 * 1024;
const PCK2_DIR_CACHE_MAX: u64 = 16 * 1024 * 1024;

struct DecodedPck2Block {
    members: Box<[i64]>,
    keys: Box<[i64]>,
    offs: Box<[u32]>,
}

impl DecodedPck2Block {
    #[inline]
    fn keys_at(&self, idx: usize) -> &[i64] {
        if self.offs.is_empty() {
            &self.keys[idx..idx + 1]
        } else {
            let s = self.offs[idx] as usize;
            let e = self.offs[idx + 1] as usize;
            &self.keys[s..e]
        }
    }

    #[inline]
    fn byte_size(&self) -> usize {
        self.members.len() * size_of::<i64>()
            + self.keys.len() * size_of::<i64>()
            + self.offs.len() * size_of::<u32>()
    }

    fn find_member(&self, member: i64, hint_idx: &mut usize) -> Option<usize> {
        let ms = &self.members;
        let len = ms.len();
        if len == 0 {
            return None;
        }
        let h = *hint_idx;
        if h < len {
            let cur = ms[h];
            if cur == member {
                return Some(h);
            }
            if cur < member {
                let next = h + 1;
                if next < len {
                    let nv = ms[next];
                    if nv == member {
                        *hint_idx = next;
                        return Some(next);
                    }
                    if nv > member {
                        return None;
                    }
                    return match ms[next + 1..].binary_search(&member) {
                        Ok(off) => {
                            let pos = next + 1 + off;
                            *hint_idx = pos;
                            Some(pos)
                        }
                        Err(off) => {
                            *hint_idx = next + 1 + off;
                            None
                        }
                    };
                }
                return None;
            }
            return match ms[..h].binary_search(&member) {
                Ok(pos) => {
                    *hint_idx = pos;
                    Some(pos)
                }
                Err(pos) => {
                    *hint_idx = pos;
                    None
                }
            };
        }
        match ms.binary_search(&member) {
            Ok(pos) => {
                *hint_idx = pos;
                Some(pos)
            }
            Err(pos) => {
                *hint_idx = pos;
                None
            }
        }
    }
}

fn decode_pck2_block(
    s: *const CSiftScopeSection,
    hdr: &CSiftPairCkptV2Hdr,
    blk: &CSiftPairBlockV2,
) -> Result<DecodedPck2Block, SiftError> {
    unsafe {
        let mut owned = ptr::null_mut();
        let view = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
            crate::status_of(
                eb,
                sift_f2b_hook_bytes_view(
                    &*s,
                    hdr.data_off + blk.data_off,
                    u64::from(blk.data_len),
                    &mut owned,
                    output,
                ),
            )
        })?;
        let n = usize::from(blk.nmembers);
        let singleton = (blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
        let has_mult = (blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
        let mut cur_p = view;
        let cur_end = view.add(blk.data_len as usize);
        let mut cur_bad = false;
        let mut cur_mem = blk.first_member;
        let out = if singleton && !has_mult {
            let mut members = Vec::with_capacity(n);
            let mut keys = Vec::with_capacity(n);
            for i in 0..n {
                if i != 0 {
                    let (np, delta, nb) = wire_get_var(cur_p, cur_end);
                    cur_p = np;
                    cur_bad |= nb;
                    cur_mem = cur_mem.wrapping_add(delta as i64);
                }
                let (np, v, nb) = wire_get_var(cur_p, cur_end);
                cur_p = np;
                cur_bad |= nb;
                if cur_bad {
                    break;
                }
                members.push(cur_mem);
                keys.push(wire_unzig(v));
            }
            DecodedPck2Block {
                members: members.into_boxed_slice(),
                keys: keys.into_boxed_slice(),
                offs: Box::new([]),
            }
        } else {
            let mut members = Vec::with_capacity(n);
            let mut offs = Vec::with_capacity(n + 1);
            let mut keys = Vec::with_capacity(n * 2);
            for i in 0..n {
                if i != 0 {
                    let (np, delta, nb) = wire_get_var(cur_p, cur_end);
                    cur_p = np;
                    cur_bad |= nb;
                    cur_mem = (cur_mem as u64).wrapping_add(delta) as i64;
                }
                let nd = if singleton {
                    1u64
                } else {
                    let (np, v, nb) = wire_get_var(cur_p, cur_end);
                    cur_p = np;
                    cur_bad |= nb;
                    v
                };
                if cur_bad {
                    break;
                }
                let start = keys.len();
                offs.push(start as u32);
                let mut k = 0i64;
                let mut prev_k = 0i64;
                let mut unsorted = false;
                for j in 0..nd {
                    let (np, v, nb) = wire_get_var(cur_p, cur_end);
                    cur_p = np;
                    cur_bad |= nb;
                    if cur_bad {
                        break;
                    }
                    k = if j == 0 {
                        wire_unzig(v)
                    } else {
                        (k as u64).wrapping_add(v) as i64
                    };
                    if has_mult {
                        let (mp, mb) = wire_skip_var(cur_p, cur_end);
                        cur_p = mp;
                        cur_bad |= mb;
                        if cur_bad {
                            break;
                        }
                    }
                    if j == 0 || k != prev_k {
                        if j > 0 && k < prev_k {
                            unsorted = true;
                        }
                        keys.push(k);
                        prev_k = k;
                    }
                }
                if cur_bad {
                    offs.pop();
                    keys.truncate(start);
                    break;
                }
                if unsorted {
                    keys[start..].sort_unstable();
                    let mut w = start;
                    for r in start..keys.len() {
                        if w == start || keys[r] != keys[w - 1] {
                            keys[w] = keys[r];
                            w += 1;
                        }
                    }
                    keys.truncate(w);
                }
                members.push(cur_mem);
            }
            offs.push(keys.len() as u32);
            DecodedPck2Block {
                members: members.into_boxed_slice(),
                keys: keys.into_boxed_slice(),
                offs: offs.into_boxed_slice(),
            }
        };
        if !owned.is_null() {
            host_pfree(owned);
        }
        Ok(out)
    }
}

pub(super) struct Pck2Cache {
    valid: bool,
    hdr: CSiftPairCkptV2Hdr,
    first_members: Box<[i64]>,
    blocks: Box<[CSiftPairBlockV2]>,
    decoded: Box<[Option<DecodedPck2Block>]>,
    decoded_bytes: usize,
}

impl Pck2Cache {
    pub(super) unsafe fn open(s: *const CSiftScopeSection) -> Result<Option<Self>, SiftError> {
        unsafe {
            if s.is_null() || (*s).len == 0 {
                return Ok(None);
            }
            let mut hdr = CSiftPairCkptV2Hdr::default();
            let ok = sift_pg_base::guard::host_out(false, |output, eb| {
                crate::status_of(eb, sift_f2b_hook_pck2_read_hdr(s, &mut hdr, output))
            })?;
            if !ok || hdr.nblocks == 0 {
                return Ok(Some(Self {
                    valid: false,
                    hdr,
                    first_members: Box::new([]),
                    blocks: Box::new([]),
                    decoded: Box::new([]),
                    decoded_bytes: 0,
                }));
            }
            let dir_bytes = hdr
                .nblocks
                .saturating_mul(size_of::<CSiftPairBlockV2>() as u64);
            if dir_bytes > (MAX_ALLOC_SIZE as u64).min(PCK2_DIR_CACHE_MAX) {
                return Ok(None);
            }
            let nblocks = hdr.nblocks as usize;
            let mut blocks = vec![CSiftPairBlockV2::default(); nblocks];
            read_section_into(s, hdr.blocks_off, dir_bytes, blocks.as_mut_ptr().cast())?;
            let first_members: Box<[i64]> = blocks.iter().map(|b| b.first_member).collect();
            let mut decoded = Vec::with_capacity(nblocks);
            decoded.resize_with(nblocks, || None);
            Ok(Some(Self {
                valid: true,
                hdr,
                first_members,
                blocks: blocks.into_boxed_slice(),
                decoded: decoded.into_boxed_slice(),
                decoded_bytes: 0,
            }))
        }
    }

    fn locate_block(
        &self,
        member: i64,
        hint_bidx: &mut usize,
        hint_idx: &mut usize,
    ) -> Option<usize> {
        let nb = self.first_members.len();
        if nb == 0 {
            return None;
        }
        let h = *hint_bidx;
        if h < nb && member >= self.first_members[h] {
            if h + 1 == nb || member < self.first_members[h + 1] {
                return Some(h);
            }
            let next = h + 1;
            if next + 1 == nb || member < self.first_members[next + 1] {
                *hint_bidx = next;
                *hint_idx = 0;
                return Some(next);
            }
            let off = self.first_members[next + 1..].partition_point(|&fm| fm <= member);
            let bidx = next + off;
            *hint_bidx = bidx;
            *hint_idx = 0;
            return Some(bidx);
        }
        let pos = self.first_members.partition_point(|&fm| fm <= member);
        if pos == 0 {
            return None;
        }
        let bidx = pos - 1;
        *hint_bidx = bidx;
        *hint_idx = 0;
        Some(bidx)
    }

    fn with_member_keys<R>(
        &mut self,
        s: *const CSiftScopeSection,
        member: i64,
        hint_bidx: &mut usize,
        hint_idx: &mut usize,
        f: impl FnOnce(&[i64]) -> R,
    ) -> Result<Option<R>, SiftError> {
        if !self.valid {
            return Ok(None);
        }
        let Some(bidx) = self.locate_block(member, hint_bidx, hint_idx) else {
            return Ok(None);
        };
        if let Some(ref blk) = self.decoded[bidx] {
            return Ok(blk
                .find_member(member, hint_idx)
                .map(|idx| f(blk.keys_at(idx))));
        }
        let blk = decode_pck2_block(s, &self.hdr, &self.blocks[bidx])?;
        let res = blk
            .find_member(member, hint_idx)
            .map(|idx| f(blk.keys_at(idx)));
        let bsize = blk.byte_size();
        if self.decoded_bytes.saturating_add(bsize) <= PCK2_DECODED_CACHE_MAX {
            self.decoded_bytes += bsize;
            self.decoded[bidx] = Some(blk);
        }
        Ok(res)
    }

    pub(super) fn probe_members_clean(
        &mut self,
        s: *const CSiftScopeSection,
        keys: &[i64],
        members: &[i64],
        keep: &mut [bool],
    ) -> Result<(), SiftError> {
        if !self.valid || keys.is_empty() {
            keep.fill(false);
            return Ok(());
        }
        let mut bidx = usize::MAX;
        let mut idx = 0usize;
        if keys.len() == 1 {
            let k0 = keys[0];
            for (i, &mem) in members.iter().enumerate() {
                if (i & 1023) == 0 {
                    check_interrupts()?;
                }
                let hit = self
                    .with_member_keys(s, mem, &mut bidx, &mut idx, |mk| {
                        if mk.len() == 1 {
                            mk[0] == k0
                        } else {
                            mk.binary_search(&k0).is_ok()
                        }
                    })?
                    .unwrap_or(false);
                keep[i] = hit;
            }
            return Ok(());
        }
        let mut skeys = keys.to_vec();
        skeys.sort_unstable();
        skeys.dedup();
        for (i, &mem) in members.iter().enumerate() {
            if (i & 1023) == 0 {
                check_interrupts()?;
            }
            let hit = self
                .with_member_keys(s, mem, &mut bidx, &mut idx, |mk| {
                    mk.iter().any(|k| skeys.binary_search(k).is_ok())
                })?
                .unwrap_or(false);
            keep[i] = hit;
        }
        Ok(())
    }

    pub(super) unsafe fn route_members_keys(
        &mut self,
        s: *const CSiftScopeSection,
        members: &[i64],
        keys_out: &mut *mut i64,
        nkeys_out: &mut u32,
        multi_out: *mut CSiftScopeMultiKeyList,
        keyless_out: &mut *mut i64,
        nkeyless_out: &mut u32,
    ) -> Result<(), SiftError> {
        unsafe {
            ptr::write_bytes(multi_out, 0, 1);
            if members.is_empty() {
                let (kbuf, klbuf) = (
                    copy_slice_to_pg::<i64>(&[], 16)?,
                    copy_slice_to_pg::<i64>(&[], 1)?,
                );
                (*keys_out, *keyless_out, *nkeys_out, *nkeyless_out) = (kbuf, klbuf, 0, 0);
                return Ok(());
            }
            if !self.valid {
                let (kbuf, klbuf) = (
                    copy_slice_to_pg::<i64>(&[], 16)?,
                    copy_slice_to_pg(members, 1)?,
                );
                (*keys_out, *nkeys_out, *keyless_out, *nkeyless_out) =
                    (kbuf, 0, klbuf, members.len() as u32);
                return Ok(());
            }
            let mut keys_vec: Vec<i64> = Vec::with_capacity(members.len().max(16));
            let mut keyless_vec: Vec<i64> = Vec::new();
            let mut multi_offs: Vec<u32> = Vec::new();
            let mut multi_cnts: Vec<u32> = Vec::new();
            let mut multi_keys: Vec<i64> = Vec::new();
            let mut bidx = usize::MAX;
            let mut idx = 0usize;
            for (i, &mem) in members.iter().enumerate() {
                if (i & 1023) == 0 {
                    check_interrupts()?;
                }
                let found = self.with_member_keys(s, mem, &mut bidx, &mut idx, |mk| {
                    if mk.len() == 1 {
                        keys_vec.push(mk[0]);
                        true
                    } else if !mk.is_empty() {
                        multi_offs.push(multi_keys.len() as u32);
                        multi_cnts.push(mk.len() as u32);
                        multi_keys.extend_from_slice(mk);
                        true
                    } else {
                        false
                    }
                })?;
                if !found.unwrap_or(false) {
                    keyless_vec.push(mem);
                }
            }
            finish_route_members_keys(
                &mut keys_vec,
                &keyless_vec,
                &multi_offs,
                &multi_cnts,
                &multi_keys,
                keys_out,
                nkeys_out,
                multi_out,
                keyless_out,
                nkeyless_out,
            )
        }
    }
}

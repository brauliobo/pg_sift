use super::iter::{PairIter, RouteIterState, pck2_iter_open};
use super::*;
use crate::cube::abi::Section;
impl RouteIterState<'_> {
    pub(super) fn next(&mut self) -> Result<Option<SiftPairRunC>, SiftError> {
        sift_f2a_phase_visit_pck2(12);
        while self.pos >= self.end {
            if self.m_idx >= self.v.h.nentities {
                return Ok(None);
            }
            let idx = u64::from(self.m_idx);
            self.cur_mem = self.v.s.read(self.v.ids + idx * 8)?;
            let r: u32 = self.v.s.read(self.v.refs + idx * 4)?;
            let (mut count, mut first) = (1u32, self.v.refs / 4 + idx);
            if (r & SIFT_ENT_ROUTE_MULTI) != 0 {
                let off = u64::from(r & !SIFT_ENT_ROUTE_MULTI);
                count = self.v.s.read(self.v.over + off * 4)?;
                first = self.v.over / 4 + off + 1;
            }
            self.pos = first;
            self.end = first + u64::from(count);
            self.m_idx += 1;
        }
        let read_key_at = |pos: u64| -> Result<i64, SiftError> {
            let ord: u32 = self.v.s.read(pos * 4)?;
            self.v.s.read(self.v.keys + u64::from(ord) * 8)
        };
        let p0 = self.pos;
        self.pos += 1;
        let k = read_key_at(p0)?;
        let mut mult = 1u64;
        while self.pos < self.end {
            let next_k = read_key_at(self.pos)?;
            if next_k != k {
                break;
            }
            self.pos += 1;
            mult += 1;
        }
        Ok(Some(SiftPairRunC { member: self.cur_mem, key: k, mult }))
    }
}
pub(crate) fn ent_route_iter_open<'a>(s: Section<'a>) -> Result<Option<PairIter<'a>>, SiftError> {
    sift_f2a_phase_visit_pck2(13);
    let mut v = SiftRouteViewC::default();
    if !unsafe { ent_route_view_open_inner(s, &mut v)? } {
        return Ok(None);
    }
    Ok(Some(PairIter::Route(RouteIterState { v, m_idx: 0, cur_mem: 0, pos: 0, end: 0 })))
}
pub(crate) fn scope_member_iter_open<'a>(m: &'a SiftScopeMetaC) -> Result<Option<PairIter<'a>>, SiftError> {
    if m.pair_ckpt_v2.len() > 0 {
        return pck2_iter_open(m.pair_ckpt_v2.get(), None);
    }
    if m.member_keys.len() > 0 {
        return ent_route_iter_open(m.member_keys.get());
    }
    Ok(None)
}
pub(crate) fn pair_iter_diff(
    mut old_it: Option<&mut PairIter<'_>>,
    mut new_it: Option<&mut PairIter<'_>>,
    on_change: &mut dyn FnMut(i64) -> Result<(), SiftError>,
) -> Result<(u64, u64), SiftError> {
    sift_f2a_phase_visit_pck2(14);
    let mut a = match old_it.as_deref_mut() {
        Some(it) => it.next()?,
        None => None,
    };
    let mut b = match new_it.as_deref_mut() {
        Some(it) => it.next()?,
        None => None,
    };
    let (mut op, mut np) = (0u64, 0u64);
    loop {
        match (a, b) {
            (None, None) => break,
            (Some(ra), None) => {
                op += ra.mult;
                on_change(ra.member)?;
                a = old_it.as_deref_mut().map(PairIter::next).transpose()?.flatten();
            }
            (None, Some(rb)) => {
                np += rb.mult;
                on_change(rb.member)?;
                b = new_it.as_deref_mut().map(PairIter::next).transpose()?.flatten();
            }
            (Some(ra), Some(rb)) => match ra.member.cmp(&rb.member).then_with(|| ra.key.cmp(&rb.key)) {
                core::cmp::Ordering::Less => {
                    op += ra.mult;
                    on_change(ra.member)?;
                    a = old_it.as_deref_mut().map(PairIter::next).transpose()?.flatten();
                }
                core::cmp::Ordering::Greater => {
                    np += rb.mult;
                    on_change(rb.member)?;
                    b = new_it.as_deref_mut().map(PairIter::next).transpose()?.flatten();
                }
                core::cmp::Ordering::Equal => {
                    op += ra.mult;
                    np += rb.mult;
                    if ra.mult != rb.mult {
                        on_change(ra.member)?;
                    }
                    a = old_it.as_deref_mut().map(PairIter::next).transpose()?.flatten();
                    b = new_it.as_deref_mut().map(PairIter::next).transpose()?.flatten();
                }
            },
        }
    }
    Ok((op, np))
}
/* ---- Lazy 1-block-cached SiftScopePairMap view over PairCheckpointV2 ---- */
pub(crate) struct Pck2ProbeState<'a> {
    owner: *mut sift_abi::handles::SiftRsOwned,
    mcxt: *mut HostMemCtx,
    s: Section<'a>,
    h: SiftPairCkptV2HdrC,
    keys: Vec<i64>,
    blk_mem_base: Vec<u32>,
    cached_blk: u64,
    cached_nmem: u16,
    cached_mem: [i64; SIFT_PAIR_CKPT_V2_BLOCK as usize],
    cached_off: [u32; (SIFT_PAIR_CKPT_V2_BLOCK as usize) + 1],
    cached_ords: Vec<u32>,
    raw_buf: Vec<u8>,
}
impl<'a> Pck2ProbeState<'a> {
    unsafe fn load_block(&mut self, blk_idx: u64) -> Result<(), sift_host::SiftError> {
        unsafe {
            if self.cached_blk == blk_idx {
                return Ok(());
            }
            sift_f2a_phase_visit_pck2(5);
            let mut blk = SiftPairBlockV2C::default();
            pck2_read_block(self.s, &self.h, blk_idx, &mut blk)?;
            let dlen = blk.data_len as usize;
            self.raw_buf.resize(dlen, 0);
            if dlen > 0 {
                self.s.read_slice(self.h.data_off + blk.data_off, &mut self.raw_buf[..dlen])?;
            }
            sift_f2a_phase_visit_pck2(15);
            let mut cur = WireCursor::new(&self.raw_buf[..dlen]);
            let mut cur_mem = blk.first_member;
            let singleton = (blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
            let has_mult = (blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
            self.cached_nmem = blk.nmembers;
            self.cached_off[0] = 0;
            self.cached_ords.clear();
            let max_ords = (PG_MAX_ALLOC_SIZE / size_of::<u32>()) as u64;
            for i in 0..(blk.nmembers as usize) {
                if cur.bad {
                    break;
                }
                if i > 0 {
                    cur_mem = (cur_mem as u64).wrapping_add(cur.get_var()) as i64;
                }
                self.cached_mem[i] = cur_mem;
                let nd = if singleton { 1 } else { cur.get_var() };
                let mut k = 0i64;
                for j in 0..nd {
                    if cur.bad {
                        break;
                    }
                    let mult = pck2_decode_key_mult(&mut cur, j, has_mult, &mut k);
                    let Ok(ord) = self.keys.binary_search(&k) else {
                        return Err(crate::err_of(
                            SiftStatus::ErrInvariant,
                            "pair checkpoint v2: key not in dictionary",
                        ));
                    };
                    if mult > max_ords.saturating_sub(self.cached_ords.len() as u64) {
                        return Err(crate::err_of_hint(
                            SiftStatus::ErrLimit,
                            "too many pair checkpoint ordinals",
                            "Reduce the number of pairs per member.",
                        ));
                    }
                    for _ in 0..mult {
                        self.cached_ords.push(ord as u32);
                    }
                }
                self.cached_off[i + 1] = self.cached_ords.len() as u32;
            }
            if cur.bad || !cur.is_empty() {
                return Err(crate::err_of(SiftStatus::ErrInvariant, "invalid pair checkpoint block"));
            }
            let _ = self.mcxt;
            self.cached_blk = blk_idx;
            Ok(())
        }
    }
}
pub(crate) unsafe fn sift_rs_f2a_pck2_probe_lower_bound(
    arg: *mut Pck2ProbeState<'_>,
    member: i64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let p = {
            sift_f2a_phase_visit_pck2(16);
            *out = 0;
            &mut *arg
        };
        let Some(bidx) = pck2_find_block_opt(p.s, &p.h, member)? else {
            return Ok(());
        };
        p.load_block(bidx)?;
        let mlo = p.cached_mem[..p.cached_nmem as usize].partition_point(|&m| m < member);
        *out = p.blk_mem_base[bidx as usize] + (mlo as u32);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_pck2_probe_member_at(
    arg: *mut Pck2ProbeState<'_>,
    pos: u32,
    out: *mut SiftScopeMemberSpanC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let p = {
            sift_f2a_phase_visit_pck2(17);
            &mut *arg
        };
        let lo = p.blk_mem_base[1..=p.h.nblocks as usize].partition_point(|&v| v <= pos);
        let bidx = lo as u64;
        p.load_block(bidx)?;
        let local = (pos - p.blk_mem_base[lo]) as usize;
        *out = SiftScopeMemberSpanC {
            id: p.cached_mem[local],
            first: (bidx << 32) | u64::from(p.cached_off[local]),
            end: (bidx << 32) | u64::from(p.cached_off[local + 1]),
        };
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_pck2_probe_ordinal_at(
    arg: *mut Pck2ProbeState<'_>,
    pos: u64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let p = {
            sift_f2a_phase_visit_pck2(18);
            &mut *arg
        };
        let bidx = pos >> 32;
        let off = (pos as u32) as usize;
        p.load_block(bidx)?;
        *out = p.cached_ords[off];
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_pck2_probe_key_at(arg: *mut Pck2ProbeState<'_>, pos: u32) -> i64 {
    let p = unsafe {
        sift_f2a_phase_visit_pck2(19);
        &*arg
    };
    p.keys[pos as usize]
}
pub(crate) unsafe fn sift_rs_f2a_pck2_probe_close(arg: *mut Pck2ProbeState<'_>) {
    unsafe {
        sift_f2a_phase_visit_pck2(20);
        if !arg.is_null() && !(&*arg).owner.is_null() {
            sift_pg_base::pg::externs::sift_rs_owned_drop((&*arg).owner);
        }
    }
}
pub unsafe fn sift_rs_f2a_pck2_pairmap(
    s: Section<'_>,
    out: *mut *mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(h) = pck2_begin_open(s, 21, out)? else {
            return Ok(());
        };
        let mut blk_mem_base = Vec::with_capacity((h.nblocks as usize) + 1);
        let mut mem_base = 0u32;
        for i in 0..h.nblocks {
            let mut blk = SiftPairBlockV2C::default();
            pck2_read_block(s, &h, i, &mut blk)?;
            blk_mem_base.push(mem_base);
            mem_base += u32::from(blk.nmembers);
        }
        blk_mem_base.push(mem_base);
        let mut it = pck2_iter_open(s, None)?;
        let mut seen: HashSet<i64> = HashSet::with_capacity(64);
        let (mut nsingle, mut has_multi, mut first_multi) = (0u32, false, 0i64);
        let (mut has_cur, mut cur_mem, mut cur_cnt) = (false, 0i64, 0u64);
        if let Some(it) = it.as_mut() {
            while let Some(run) = it.next()? {
                seen.insert(run.key);
                if has_cur && run.member != cur_mem {
                    if cur_cnt == 1 {
                        nsingle += 1;
                    } else if !has_multi {
                        has_multi = true;
                        first_multi = cur_mem;
                    }
                    cur_cnt = 0;
                }
                has_cur = true;
                cur_mem = run.member;
                cur_cnt += run.mult;
            }
        }
        if has_cur {
            if cur_cnt == 1 {
                nsingle += 1;
            } else if !has_multi {
                has_multi = true;
                first_multi = cur_mem;
            }
        }
        drop(it);
        let mut keys: Vec<i64> = seen.into_iter().collect();
        keys.sort_unstable();
        let nk = keys.len() as u32;
        let mcxt = sift_host_current_mcxt();
        let state = Pck2ProbeState {
            owner: ptr::null_mut(),
            mcxt,
            s,
            h,
            keys,
            blk_mem_base,
            cached_blk: u64::MAX,
            cached_nmem: 0,
            cached_mem: [0; SIFT_PAIR_CKPT_V2_BLOCK as usize],
            cached_off: [0; (SIFT_PAIR_CKPT_V2_BLOCK as usize) + 1],
            cached_ords: Vec::new(),
            raw_buf: Vec::new(),
        };
        let (raw, owner) = sift_pg_base::pg::mcxt::pg_own_box(mcxt, state)?;
        (&mut *raw).owner = owner;
        let res = sift_f2a_pck2_init_probe(
            raw.cast(),
            h.nmembers as u32,
            nk,
            h.npairs,
            nsingle,
            (h.flags & SIFT_PCK2_MULT) != 0,
            has_multi,
            first_multi,
            out,
        );
        if res.is_err() {
            sift_pg_base::pg::externs::sift_rs_owned_drop(owner);
        }
        let _ = palloc;
        res
    }
}

use super::*;
use crate::cube::abi::Section;
pub unsafe fn sift_rs_f2a_pck2_lookup(
    s: Section<'_>,
    member: i64,
    keys: *mut i64,
    max: u32,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_pck2(4);
        *n_out = 0;
        let (mut h, mut hok) = (SiftPairCkptV2HdrC::default(), false);
        let st = sift_rs_f2a_pck2_read_hdr(s, &mut h, &mut hok);
        if !st.is_ok() || !hok || h.nblocks == 0 {
            return st;
        }
        let (mut bidx, mut blk, mut found) = (0u64, SiftPairBlockV2C::default(), false);
        let st = sift_rs_f2a_pck2_find_block(s, &h, member, &mut bidx, &mut blk, &mut found);
        if !st.is_ok() || !found {
            return st;
        }
        let raw = s.view(h.data_off + blk.data_off, u64::from(blk.data_len))?;
        let mut cur = WireCursor::new(&raw[..blk.data_len as usize]);
        let mut cur_mem = blk.first_member;
        let singleton = (blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
        let has_mult = (blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
        for i in 0..blk.nmembers {
            if cur.bad {
                break;
            }
            if i > 0 {
                cur_mem = (cur_mem as u64).wrapping_add(cur.get_var()) as i64;
            }
            let nd = if singleton { 1 } else { cur.get_var() };
            if cur_mem == member {
                let (mut total, mut k) = (0u64, 0i64);
                for j in 0..nd {
                    if cur.bad {
                        break;
                    }
                    k = if j == 0 { wire_unzig(cur.get_var()) } else { (k as u64).wrapping_add(cur.get_var()) as i64 };
                    let mult = if has_mult { cur.get_var() + 1 } else { 1 };
                    for _ in 0..mult {
                        if total < u64::from(max) {
                            keys.add(total as usize).write(k);
                        }
                        total += 1;
                    }
                }
                drop(raw);
                *n_out = total.min(u64::from(u32::MAX)) as u32;
                return Ok(());
            }
            if cur_mem > member {
                break;
            }
            for _ in 0..nd {
                if cur.bad {
                    break;
                }
                let _ = cur.get_var();
                if has_mult {
                    let _ = cur.get_var();
                }
            }
        }
        drop(raw);
        Ok(())
    }
}
/* ---- Streaming Iterators (Pck2Iter, SpmIter, RouteIter) ---- */
pub(crate) enum PairIter<'a> {
    Pck2(Pck2IterState<'a>),
    Spm(SpmIterState<'a>),
    Route(RouteIterState<'a>),
}
impl Drop for PairIter<'_> {
    fn drop(&mut self) {
        let phase = match self {
            Self::Pck2(_) => 7,
            Self::Spm(_) | Self::Route(_) => 10,
        };
        sift_f2a_phase_visit_pck2(phase);
    }
}
impl PairIter<'_> {
    pub(crate) fn next(&mut self) -> Result<Option<SiftPairRunC>, SiftError> {
        match self {
            Self::Pck2(it) => it.next(),
            Self::Spm(it) => it.next(),
            Self::Route(it) => it.next(),
        }
    }
}
pub(crate) struct Pck2IterState<'a> {
    s: Section<'a>,
    h: SiftPairCkptV2HdrC,
    blk_idx: u64,
    blk: SiftPairBlockV2C,
    buf: Vec<u8>,
    cur_off: usize,
    cur_bad: bool,
    mem_idx: u16,
    cur_mem: i64,
    keys_rem: u64,
    key_idx: u64,
    prev_key: i64,
}
impl<'a> Pck2IterState<'a> {
    fn fetch_block(&mut self, idx: u64) -> Result<(), SiftError> {
        sift_f2a_phase_visit_pck2(5);
        unsafe { pck2_read_block(self.s, &self.h, idx, &mut self.blk)? };
        let dlen = self.blk.data_len as usize;
        self.buf.resize(dlen, 0);
        if dlen > 0 {
            self.s.read_slice(self.h.data_off + self.blk.data_off, &mut self.buf[..dlen])?;
        }
        self.cur_off = 0;
        self.cur_bad = false;
        Ok(())
    }
    fn next(&mut self) -> Result<Option<SiftPairRunC>, SiftError> {
        sift_f2a_phase_visit_pck2(6);
        loop {
            if self.keys_rem > 0 {
                let mut c = WireCursor::new(&self.buf[self.cur_off..]);
                c.bad = self.cur_bad;
                let k = if self.key_idx == 0 {
                    wire_unzig(c.get_var())
                } else {
                    (self.prev_key as u64).wrapping_add(c.get_var()) as i64
                };
                let mult = if (self.blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0 { c.get_var() + 1 } else { 1 };
                self.cur_off = self.buf.len() - c.avail();
                self.cur_bad = c.bad;
                if self.cur_bad {
                    return Ok(None);
                }
                self.prev_key = k;
                self.key_idx += 1;
                self.keys_rem -= 1;
                return Ok(Some(SiftPairRunC { member: self.cur_mem, key: k, mult }));
            }
            if self.mem_idx >= self.blk.nmembers {
                if self.blk_idx >= self.h.nblocks {
                    return Ok(None);
                }
                let bidx = self.blk_idx;
                self.blk_idx += 1;
                self.fetch_block(bidx)?;
                self.mem_idx = 0;
                self.cur_mem = self.blk.first_member;
                self.keys_rem = 0;
                self.key_idx = 0;
            }
            let mut c = WireCursor::new(&self.buf[self.cur_off..]);
            c.bad = self.cur_bad;
            if self.mem_idx > 0 {
                self.cur_mem = (self.cur_mem as u64).wrapping_add(c.get_var()) as i64;
            }
            self.keys_rem = if (self.blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0 { 1 } else { c.get_var() };
            self.cur_off = self.buf.len() - c.avail();
            self.cur_bad = c.bad;
            self.key_idx = 0;
            self.mem_idx += 1;
            if self.cur_bad {
                return Ok(None);
            }
        }
    }
}
pub(crate) fn pck2_iter_open<'a>(s: Section<'a>, start_member: Option<i64>) -> Result<Option<PairIter<'a>>, SiftError> {
    sift_f2a_phase_visit_pck2(8);
    let Some(h) = (unsafe { pck2_read_hdr_opt(s)? }) else {
        return Ok(None);
    };
    let mut st = Pck2IterState {
        s,
        h,
        blk_idx: 0,
        blk: SiftPairBlockV2C::default(),
        buf: Vec::new(),
        cur_off: 0,
        cur_bad: false,
        mem_idx: 0,
        cur_mem: 0,
        keys_rem: 0,
        key_idx: 0,
        prev_key: 0,
    };
    if let Some(start_member) = start_member
        && st.h.nblocks > 0
    {
        let (mut bidx, mut found) = (0u64, false);
        unsafe { sift_rs_f2a_pck2_find_block(s, &st.h, start_member, &mut bidx, ptr::null_mut(), &mut found)? };
        if found {
            st.blk_idx = bidx + 1;
            st.fetch_block(bidx)?;
            st.cur_mem = st.blk.first_member;
            let singleton = (st.blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
            let has_mult = (st.blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
            let mut c = WireCursor::new(&st.buf[st.cur_off..]);
            c.bad = st.cur_bad;
            while st.mem_idx < st.blk.nmembers && !c.bad {
                if st.mem_idx > 0 {
                    st.cur_mem = (st.cur_mem as u64).wrapping_add(c.get_var()) as i64;
                }
                let nd = if singleton { 1 } else { c.get_var() };
                st.mem_idx += 1;
                if st.cur_mem >= start_member {
                    st.keys_rem = nd;
                    break;
                }
                for _ in 0..nd {
                    if c.bad {
                        break;
                    }
                    let _ = c.get_var();
                    if has_mult {
                        let _ = c.get_var();
                    }
                }
            }
            st.cur_off = st.buf.len() - c.avail();
            st.cur_bad = c.bad;
        }
    }
    Ok(Some(PairIter::Pck2(st)))
}
pub(crate) struct SpmIterState<'a> {
    pm: &'a SiftScopePairMapC,
    m_idx: u32,
    span: SiftScopeMemberSpanC,
    pos: u64,
}
impl SpmIterState<'_> {
    fn next(&mut self) -> Result<Option<SiftPairRunC>, SiftError> {
        sift_f2a_phase_visit_pck2(9);
        unsafe {
            while self.pos >= self.span.end {
                if self.m_idx >= self.pm.nmembers {
                    return Ok(None);
                }
                let idx = self.m_idx;
                self.m_idx += 1;
                spm_member_at_res(self.pm, idx, &mut self.span)?;
                self.pos = self.span.first;
            }
            let p0 = self.pos;
            self.pos += 1;
            let mut ord0 = 0u32;
            spm_ordinal_at_res(self.pm, p0, &mut ord0)?;
            let mut k = 0i64;
            spm_key_of_res(self.pm, ord0, &mut k)?;
            let mut mult = 1u64;
            while self.pos < self.span.end {
                let mut ord = 0u32;
                spm_ordinal_at_res(self.pm, self.pos, &mut ord)?;
                let mut nk = 0i64;
                spm_key_of_res(self.pm, ord, &mut nk)?;
                if nk != k {
                    break;
                }
                self.pos += 1;
                mult += 1;
            }
            Ok(Some(SiftPairRunC { member: self.span.id, key: k, mult }))
        }
    }
}
pub(crate) unsafe fn spm_iter_open<'a>(
    pm: &'a SiftScopePairMapC,
    start_member: Option<i64>,
) -> Result<PairIter<'a>, SiftError> {
    sift_f2a_phase_visit_pck2(11);
    let m_idx = match start_member {
        None => 0,
        Some(start) => {
            let mut lb = 0u32;
            unsafe { spm_member_lower_bound_res(pm, start, &mut lb)? };
            lb
        }
    };
    Ok(PairIter::Spm(SpmIterState { pm, m_idx, span: SiftScopeMemberSpanC::default(), pos: 0 }))
}
pub(crate) struct RouteIterState<'a> {
    pub(super) v: SiftRouteViewC<'a>,
    pub(super) m_idx: u32,
    pub(super) cur_mem: i64,
    pub(super) pos: u64,
    pub(super) end: u64,
}

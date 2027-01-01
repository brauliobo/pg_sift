use super::*;
use crate::amscan::{GORD_TREE_MIN, key_to_tid_d};
use crate::table::col::gorder::meta::sift_cgord_str_order;
use core::cmp::Ordering as Order;
/// The order of two strings of the merged keys under their collation.
pub(super) fn str_order(a: &[u8], b: &[u8], collid: u32) -> Order {
    // SAFETY: both slices are live for the call.
    let c =
        unsafe { sift_cgord_str_order(a.as_ptr().cast(), a.len() as u32, b.as_ptr().cast(), b.len() as u32, collid) };
    c.cmp(&0)
}
fn order(h: &MergeHead, a: &Cur, b: &Cur, text: bool) -> Order {
    let directed = |o: Order| if h.desc { o.reverse() } else { o };
    let keys = || {
        if text && a.cls == 1 { str_order(a.text(), b.text(), h.collid) } else { a.k.cmp(&b.k) }
    };
    a.cls.cmp(&b.cls).then_with(|| directed(keys())).then_with(|| a.tid.cmp(&b.tid))
}
impl OrdMerge<'_> {
    fn before(&self, a: usize, b: usize) -> bool {
        let (a, b) = (&self.cur[a], &self.cur[b]);
        a.have && (!b.have || order(&self.h, a, b, self.h.collid != 0).is_lt())
    }
    /// Plays the matches of leaf `j` up to the root.
    fn replay(&mut self, j: usize) {
        let mut winner = j;
        let mut node = (self.ncur + j) / 2;
        while node >= 1 {
            let loser = self.tree[node] as usize;
            if self.before(loser, winner) {
                self.tree[node] = winner as c_int;
                winner = loser;
            }
            node /= 2;
        }
        self.tree[0] = winner as c_int;
    }
    /// Builds the tournament of the cursors: `tree[0]` the winner and `tree[1..]` the loser of each match.
    fn tournament(&mut self) -> Result<(), SiftError> {
        let k = self.ncur;
        if self.tree.is_empty() {
            self.tree = self.cxt.alloc_zeroed_slice(k.max(1))?;
        }
        let mut win = vec![0usize; (2 * k).max(2)];
        for j in 0..k {
            win[k + j] = j;
        }
        for i in (1..k).rev() {
            let (a, b) = (win[2 * i], win[2 * i + 1]);
            let a_wins = self.before(a, b);
            win[i] = if a_wins { a } else { b };
            self.tree[i] = if a_wins { b } else { a } as c_int;
        }
        self.tree[0] = if k > 1 { win[1] as c_int } else { 0 };
        Ok(())
    }
    fn entry(&self, at: usize) -> OrdEntry {
        let c = &self.cur[at];
        OrdEntry { key: c.k, isnull: c.cls != 1, tid: key_to_tid_d(c.tid), src: c.src }
    }
    fn given(&self, at: usize) -> Given {
        let c = &self.cur[at];
        Given { cls: c.cls, key: c.k, tid: c.tid }
    }
    fn next_by_tree(&mut self) -> Result<Option<OrdEntry>, SiftError> {
        if !self.started {
            self.prev = None;
            self.start()?;
            self.tournament()?;
            self.started = true;
        }
        while self.ncur > 0 {
            let best = self.tree[0] as usize;
            let c = &self.cur[best];
            if !c.have {
                break;
            }
            let (entry, given) = (self.entry(best), self.given(best));
            let text = self.h.collid != 0 && c.cls == 1;
            let dup = self.last.is_some_and(|l| {
                l.cls == given.cls
                    && l.tid == given.tid
                    && if text { self.last_text() == c.text() } else { l.key == c.k }
            });
            self.repeat |= dup;
            self.prev = Some(best);
            if !dup {
                self.last = Some(given);
                if text {
                    let s = self.cur[best].text();
                    self.last_str[..s.len()].copy_from_slice(s);
                    self.last_len = s.len() as u32;
                }
            }
            self.advance(best)?;
            self.replay(best);
            if !dup {
                return Ok(Some(entry));
            }
        }
        Ok(None)
    }
    /// The cursor with the first entry, when any has one.
    fn pick(&mut self) -> Option<usize> {
        let (h, cur) = (&self.h, &self.cur[..self.ncur]);
        let cmp = |a: usize, b: usize| order(h, &cur[a], &cur[b], false);
        if cur.len() == 2 {
            let best = if !cur[1].have || (cur[0].have && cmp(0, 1).is_lt()) { 0 } else { 1 };
            return cur[best].have.then_some(best);
        }
        let mut best = self.prev;
        if best.is_none_or(|b| !cur[b].have || self.runner.is_some_and(|r| cmp(b, r).is_ge())) {
            best = None;
            let mut runner = None;
            for i in (0..cur.len()).filter(|&i| cur[i].have) {
                if best.is_none_or(|b| cmp(i, b).is_lt()) {
                    runner = best;
                    best = Some(i);
                } else if runner.is_none_or(|r| cmp(i, r).is_lt()) {
                    runner = Some(i);
                }
            }
            self.runner = runner;
        }
        best
    }
    pub(crate) fn next(&mut self) -> Result<Option<OrdEntry>, SiftError> {
        self.repeat = false;
        if self.h.collid != 0
            || (self.ncur > GORD_TREE_MIN as usize
                && self.in_arr.is_empty()
                && !self.ends
                && !self.gm
                && !self.h.short_)
        {
            return self.next_by_tree();
        }
        if !self.started {
            self.start()?;
            self.started = true;
            self.prev = None;
        }
        if self.ncur == 1 {
            while !self.h.short_ && !self.cur[0].have && self.in_advance()? {}
            if self.h.short_ || !self.cur[0].have {
                return Ok(None);
            }
            let entry = self.entry(0);
            self.prev = Some(0);
            self.advance(0)?;
            return Ok(Some(entry));
        }
        loop {
            let best = loop {
                if self.h.short_ {
                    return Ok(None);
                }
                if let Some(at) = self.pick() {
                    break at;
                }
                if !self.in_advance()? {
                    return Ok(None);
                }
            };
            let (entry, given) = (self.entry(best), self.given(best));
            let dup = self.prev != Some(best) && self.last == Some(given);
            self.repeat |= dup;
            self.prev = Some(best);
            if !dup {
                self.last = Some(given);
            }
            self.advance(best)?;
            if !dup {
                return Ok(Some(entry));
            }
        }
    }
}

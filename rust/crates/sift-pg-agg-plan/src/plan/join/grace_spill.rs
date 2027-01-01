use crate::c::sift_host_free;
use crate::plan::bridge::shells::{gj_bits_get as sift_agg2_gj_bits_get, gj_bits_open as sift_agg2_gj_bits_open};
use crate::plan::join::grace::{
    CSiftGraceStats, CSiftJoinPair, GJ_ACT_EMIT, GJ_ACT_NONE, GJ_NO_PART, GjCursor, GjFrame, GjRow, GjStep, GjTab,
    GraceJoin, GraceJoinHandle, SGJ_INNER, SGJ_RIGHT, SGJ_SEMI, SIFT_GJOIN_MAX_LEVEL, alloc_huge_checked,
    check_interrupt, gj_hash, gj_preserves_build, gj_preserves_probe, gj_tab_bytes,
};
use crate::plan::spill::host::{next_pow2_u64, spill_part_of};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_exec::spill::set::SpillPartitions;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
impl GraceJoin {
    pub fn evict(&mut self) -> Result<(), SiftError> {
        unsafe {
            let mut old = core::mem::take(&mut self.tab);
            if !old.head.is_null() {
                sift_host_free(old.head);
                old.head = ptr::null_mut();
                old.hcap = 0;
            }
            let nparts = if let Some(bset) = &self.bset {
                self.resident = GJ_NO_PART;
                bset.nparts()
            } else {
                let exp = if self.expect != 0 { self.expect } else { gj_tab_bytes(&old) * 2 };
                let nparts = self.nparts_for(exp);
                match SpillPartitions::new(nparts) {
                    Ok(bset) => self.bset = Some(bset),
                    Err(e) => {
                        self.tab = old;
                        return Err(e);
                    }
                }
                self.resident = 0;
                self.st.partitions = nparts;
                nparts
            };
            let mut keep = self.resident;
            self.st.max_level = self.st.max_level.max(1);
            self.tab.init(self.budget);
            let res: Result<(), SiftError> = (|| {
                if keep != GJ_NO_PART {
                    let mut kept = 0u32;
                    let mut kept_bytes = 0u64;
                    for r in opt_slice(old.rows, old.nrows.max(0) as usize) {
                        if spill_part_of(r.hash, nparts) == keep {
                            kept += 1;
                            kept_bytes += (size_of::<GjRow>() as u64) + 4 + u64::from(r.klen) + u64::from(r.plen);
                        }
                    }
                    if kept == 0 || kept == old.nrows || kept_bytes > self.budget / 2 {
                        self.resident = GJ_NO_PART;
                        keep = GJ_NO_PART;
                    } else {
                        self.tab.rcap = kept.max(64);
                        let rbytes = (self.tab.rcap as usize) * size_of::<GjRow>();
                        self.tab.rows = alloc_huge_checked(PgRef::from_raw(self.cx), rbytes, false)?.as_ptr().cast();
                        let hcap = next_pow2_u64(u64::from(self.tab.rcap)) as u32;
                        self.tab.rehash(PgRef::from_raw(self.cx), hcap)?;
                    }
                }
                for i in 0..old.nrows {
                    if (i & 1023) == 0 {
                        check_interrupt()?;
                    }
                    let r = crate::guard::opt_slice(old.rows, old.nrows as usize)[i as usize];
                    let part = spill_part_of(r.hash, nparts);
                    let key = opt_slice(r.data, r.klen as usize);
                    let pay = opt_slice(r.data.add(r.klen as usize), r.plen as usize);
                    if part == keep {
                        self.tab.insert(PgRef::from_raw(self.cx), r.hash, key, pay)?;
                    } else if let Some(bset) = &mut self.bset {
                        Self::put_rec(&mut self.rec, bset, part, r.hash, key, pay)?;
                    }
                }
                Ok(())
            })();
            old.free_all();
            res?;
            self.note_peak();
            Ok(())
        }
    }
}
impl GjCursor {
    pub unsafe fn start(
        &mut self,
        jtype: u32,
        tab: Option<&GjTab>,
        hash: u64,
        key: &[u8],
        probe: &[u8],
        bits: crate::pg::NodeOpt<'_>,
        ord: u64,
    ) -> Result<(), SiftError> {
        let mut next = 0;
        if let Some(table) = tab.filter(|t| t.hcap != 0) {
            let skip = jtype == SGJ_SEMI && bits.is_some() && unsafe { sift_agg2_gj_bits_get(bits, ord) }?;
            if !skip {
                let buckets = unsafe { crate::guard::opt_slice(table.head, table.hcap as usize) };
                next = buckets[((hash as u32) & (table.hcap - 1)) as usize];
            }
        }
        *self = Self {
            rows: tab.map_or(ptr::null_mut(), |t| t.rows),
            key: key.as_ptr(),
            klen: key.len() as u32,
            hash,
            next,
            unmatched: bits.is_none() && gj_preserves_probe(jtype),
            bits: bits.as_ptr(),
            ord,
            pair: CSiftJoinPair { probe: probe.as_ptr(), plen: probe.len() as u32, build: ptr::null(), blen: 0 },
            ..Self::default()
        };
        Ok(())
    }
}
impl GraceJoin {
    fn est_bytes(s: &SpillPartitions, part: u32) -> u64 {
        let n = s.records(part);
        s.bytes(part) + n * (size_of::<GjRow>() as u64) + next_pow2_u64(n.max(64)) * 4
    }
    fn pop_frame(&mut self) {
        if let Some(mut f) = self.frames.pop() {
            unsafe { f.free_part() };
        }
    }
    fn unmatched_build(t: &GjTab, bord: &mut u32, pair_out: &mut CSiftJoinPair) -> bool {
        unsafe {
            while *bord < t.nrows {
                let r = &crate::guard::opt_slice(t.rows, t.nrows as usize)[*bord as usize];
                *bord += 1;
                if r.matched == 0 {
                    *pair_out =
                        CSiftJoinPair { probe: ptr::null(), plen: 0, build: r.data.add(r.klen as usize), blen: r.plen };
                    return true;
                }
            }
            false
        }
    }
    fn resplit_stream(
        src: &mut SpillPartitions,
        part: u32,
        dst: &mut SpillPartitions,
        level: u32,
    ) -> Result<(), SiftError> {
        src.read(part)?;
        while let Some((_, record)) = src.next()? {
            let hash = gj_hash(level, Self::split_rec(record)?.0);
            dst.put(spill_part_of(hash, dst.nparts()), hash, record)?;
        }
        src.drop_part(part);
        Ok(())
    }
    fn resplit_top(&mut self) -> Result<(), SiftError> {
        let budgeted = self.frames.last().map(|f| self.nparts_for(Self::est_bytes(&f.bset, f.part)));
        let (Some(nsub), Some(f)) = (budgeted, self.frames.last_mut()) else { return Ok(()) };
        let level = f.level + 1;
        let (mut bsub, mut psub) = (SpillPartitions::new(nsub)?, SpillPartitions::new(nsub)?);
        self.st.max_level = self.st.max_level.max(level + 1);
        Self::resplit_stream(&mut f.bset, f.part, &mut bsub, level)?;
        Self::resplit_stream(&mut f.pset, f.part, &mut psub, level)?;
        self.st.spilled_bytes += bsub.total_bytes() + psub.total_bytes();
        self.frames.push(GjFrame::new(level, bsub, psub));
        Ok(())
    }
    fn load_top(&mut self) -> Result<(), SiftError> {
        unsafe {
            let f_idx = self.frames.len() - 1;
            let f = &mut self.frames[f_idx];
            let n = f.bset.records(f.part) as u32;
            f.t.init(self.budget);
            let rcap = n.max(1);
            f.t.rows = alloc_huge_checked(PgRef::from_raw(self.cx), (rcap as usize) * size_of::<GjRow>(), false)?
                .as_ptr()
                .cast();
            f.t.rcap = rcap;
            let hcap = next_pow2_u64(u64::from(n.max(64))) as u32;
            f.t.rehash(PgRef::from_raw(self.cx), hcap)?;
            f.bset.read(f.part)?;
            while let Some((hash, key, pay)) = Self::next_rec(&mut f.bset)? {
                f.t.insert(PgRef::from_raw(self.cx), hash, key, pay)?;
            }
            f.bset.drop_part(f.part);
            self.st.peak_bytes = self.st.peak_bytes.max(gj_tab_bytes(&f.t));
            f.pset.read(f.part)?;
            f.step = GjStep::Probe;
            Ok(())
        }
    }
    fn chunk_begin_top(&mut self) -> Result<(), SiftError> {
        let f_idx = self.frames.len() - 1;
        let f = &mut self.frames[f_idx];
        f.bset.read(f.part)?;
        f.beof = false;
        f.bits = if self.jtype == SGJ_INNER || self.jtype == SGJ_RIGHT {
            ptr::null_mut()
        } else {
            unsafe {
                sift_agg2_gj_bits_open(<sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(
                    self.cx.cast(),
                ))
            }?
            .as_opaque()
            .cast()
        };
        f.step = GjStep::ChunkLoad;
        Ok(())
    }
    fn chunk_load_top(&mut self) -> Result<(), SiftError> {
        let budget = self.budget;
        let cx = self.cx;
        let f_idx = self.frames.len() - 1;
        let f = &mut self.frames[f_idx];
        f.t.init(budget);
        loop {
            let Some((hash, key, pay)) = Self::next_rec(&mut f.bset)? else {
                f.beof = true;
                break;
            };
            if f.t.nrows > 0 && gj_tab_bytes(&f.t) + f.t.row_cost(key.len() as u32, pay.len() as u32) > budget {
                f.bset.unread();
                break;
            }
            unsafe { f.t.insert(PgRef::from_raw(cx), hash, key, pay) }?;
        }
        self.st.chunk_passes += 1;
        f.pset.read(f.part)?;
        f.ord = 0;
        f.step = GjStep::ChunkProbe;
        Ok(())
    }
    fn chunk_probed_top(&mut self) -> Result<(), SiftError> {
        unsafe {
            let jtype = self.jtype;
            let f_idx = self.frames.len() - 1;
            let f = &mut self.frames[f_idx];
            self.st.peak_bytes = self.st.peak_bytes.max(gj_tab_bytes(&f.t));
            f.t.free_all();
            if !f.beof {
                f.step = GjStep::ChunkLoad;
            } else if gj_preserves_probe(jtype) {
                f.pset.read(f.part)?;
                f.ord = 0;
                f.step = GjStep::Tail;
            } else {
                f.part_done();
            }
            Ok(())
        }
    }
    fn enter_part_top(&mut self, part: u32) -> Result<(), SiftError> {
        let f_idx = self.frames.len() - 1;
        let f = &mut self.frames[f_idx];
        f.part = part;
        if f.pset.records(part) == 0 {
            if gj_preserves_build(self.jtype) && f.bset.records(part) > 0 {
                f.bset.read(part)?;
                f.step = GjStep::BuildOnly;
            } else {
                f.bset.drop_part(part);
            }
            return Ok(());
        }
        if Self::est_bytes(&f.bset, part) <= self.budget {
            self.load_top()
        } else if f.level < SIFT_GJOIN_MAX_LEVEL {
            self.resplit_top()
        } else {
            self.chunk_begin_top()
        }
    }
    unsafe fn start_spilled_frames(&mut self) {
        unsafe { self.tab.free_all() };
        if let (Some(bset), Some(pset)) = (self.bset.take(), self.pset.take()) {
            self.st.spilled_bytes = bset.total_bytes() + pset.total_bytes();
            self.frames.push(GjFrame::new(0, bset, pset));
        }
    }
}
pub fn sift_rs_gjoin_next_step(handle: &mut GraceJoinHandle, pair_out: &mut CSiftJoinPair) -> Result<c_int, SiftError> {
    unsafe {
        let j = handle.inner.as_mut();
        if !j.probing {
            return Err(SiftError::invariant("hash join: finished before the build side was done"));
        }
        if !j.joining {
            j.joining = true;
            j.res_bord = 0;
            j.res_tail_done = !gj_preserves_build(j.jtype) || j.tab.nrows == 0;
            if j.res_tail_done {
                j.start_spilled_frames();
            }
        }
        if !j.res_tail_done {
            if GraceJoin::unmatched_build(&j.tab, &mut j.res_bord, pair_out) {
                return Ok(GJ_ACT_EMIT);
            }
            j.res_tail_done = true;
            j.start_spilled_frames();
        }
        while !j.frames.is_empty() {
            let act = j.probe_step(pair_out)?;
            if act != GJ_ACT_NONE {
                return Ok(act);
            }
            check_interrupt()?;
            let f_idx = j.frames.len() - 1;
            let step = j.frames[f_idx].step;
            match step {
                GjStep::Parts => {
                    if j.frames[f_idx].next_part < j.frames[f_idx].bset.nparts() {
                        let p = j.frames[f_idx].next_part;
                        j.frames[f_idx].next_part += 1;
                        j.enter_part_top(p)?;
                    } else {
                        j.pop_frame();
                    }
                }
                GjStep::Probe | GjStep::ChunkProbe => {
                    let is_chunk = matches!(j.frames[f_idx].step, GjStep::ChunkProbe);
                    let frame = &mut j.frames[f_idx];
                    if let Some((hash, key, pay)) = GraceJoin::next_rec(&mut frame.pset)? {
                        let ord = frame.ord;
                        let bits = if is_chunk {
                            frame.ord += 1;
                            PgRef::from_raw(frame.bits)
                        } else {
                            None
                        };
                        j.cursor.start(j.jtype, Some(&frame.t), hash, key, pay, bits, ord)?;
                    } else if gj_preserves_build(j.jtype) {
                        j.frames[f_idx].bord = 0;
                        j.frames[f_idx].step = if is_chunk { GjStep::ChunkBuildTail } else { GjStep::BuildTail };
                    } else if is_chunk {
                        j.chunk_probed_top()?;
                    } else {
                        j.frames[f_idx].part_done();
                    }
                }
                GjStep::BuildTail => {
                    let f = &mut j.frames[f_idx];
                    if GraceJoin::unmatched_build(&f.t, &mut f.bord, pair_out) {
                        return Ok(GJ_ACT_EMIT);
                    }
                    f.part_done();
                }
                GjStep::BuildOnly => {
                    if let Some((_, _, pay)) = GraceJoin::next_rec(&mut j.frames[f_idx].bset)? {
                        return Ok(emit_build_only(pair_out, pay));
                    }
                    j.frames[f_idx].part_done();
                }
                GjStep::ChunkLoad => j.chunk_load_top()?,
                GjStep::ChunkBuildTail => {
                    let f = &mut j.frames[f_idx];
                    if GraceJoin::unmatched_build(&f.t, &mut f.bord, pair_out) {
                        return Ok(GJ_ACT_EMIT);
                    }
                    j.chunk_probed_top()?;
                }
                GjStep::Tail => {
                    let frame = &mut j.frames[f_idx];
                    if let Some((_, _, pay)) = GraceJoin::next_rec(&mut frame.pset)? {
                        let ord = frame.ord;
                        frame.ord += 1;
                        if !sift_agg2_gj_bits_get(PgRef::from_raw(frame.bits), ord)? {
                            j.cursor.start(j.jtype, None, 0, &[], pay, None, 0)?;
                        }
                    } else {
                        j.frames[f_idx].part_done();
                    }
                }
            }
        }
        if let Some(nulls) = &mut j.null_bset {
            if !j.null_tail_started {
                nulls.read(0)?;
                j.null_tail_started = true;
            }
            if let Some((_, _, pay)) = GraceJoin::next_rec(nulls)? {
                return Ok(emit_build_only(pair_out, pay));
            }
            j.null_bset = None;
        }
        Ok(GJ_ACT_NONE)
    }
}
pub fn sift_rs_gjoin_probe_confirm(
    handle: &mut GraceJoinHandle,
    matched: bool,
    pair_out: &mut CSiftJoinPair,
) -> Result<c_int, SiftError> {
    unsafe {
        let j = handle.inner.as_mut();
        let (r_ptr, cand) = (j.cursor.pending_row, j.cursor.pending_cand);
        j.cursor.pending_row = ptr::null_mut();
        if matched && !r_ptr.is_null() {
            return j.record_match(&mut *r_ptr, cand, pair_out);
        }
        Ok(GJ_ACT_NONE)
    }
}
#[inline]
fn emit_build_only(pair_out: &mut CSiftJoinPair, pay: &[u8]) -> c_int {
    *pair_out = CSiftJoinPair { probe: ptr::null(), plen: 0, build: pay.as_ptr(), blen: pay.len() as u32 };
    GJ_ACT_EMIT
}
pub fn sift_rs_gjoin_probe_step(
    handle: &mut GraceJoinHandle,
    pair_out: &mut CSiftJoinPair,
) -> Result<c_int, SiftError> {
    unsafe { (*handle.inner).probe_step(pair_out) }
}
pub fn sift_rs_gjoin_stats(handle: &GraceJoinHandle) -> &CSiftGraceStats {
    &handle.inner.st
}

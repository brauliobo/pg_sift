//! Live Rust engine for `src/agg/expr/pg.h` (part 2: spilled partitions, recursive
//! resplitting, chunked nested-loop passes, and `sift_rs_gjoin_next_step`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_free;
use crate::hooks::sift_host_alloc_huge;

use crate::plan::bridge::shells::{
    gj_bits_get as sift_agg2_gj_bits_get, gj_bits_open as sift_agg2_gj_bits_open,
    spill_create as sift_agg2_spill_create, spill_drop as sift_agg2_spill_drop,
    spill_free as sift_agg2_spill_free, spill_rewind as sift_agg2_spill_rewind,
};
use crate::plan::join::grace::{
    CSiftGraceStats, CSiftJoinPair, GJ_ACT_EMIT, GJ_ACT_ERR, GJ_ACT_NONE, GJ_NO_PART, GjCursor,
    GjFrame, GjRow, GjScan, GjStep, GjTab, GraceJoin, GraceJoinHandle, SGJ_INNER, SGJ_RIGHT,
    SGJ_SEMI, SIFT_GJOIN_MAX_LEVEL, check_interrupt, gj_hash, gj_preserves_build,
    gj_preserves_probe, gj_tab_bytes,
};
use crate::plan::spill::host::{
    next_pow2_u64, set_err, sift_spill_nparts_of, sift_spill_part_bytes, sift_spill_part_records,
    sift_spill_total_bytes, spill_part_of,
};

impl GraceJoin {
    pub unsafe fn evict(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let mut old = core::mem::take(&mut self.tab);
            if !old.head.is_null() {
                sift_host_free(old.head);
                old.head = ptr::null_mut();
                old.hcap = 0;
            }
            if self.bset.is_null() {
                let exp = if self.expect != 0 {
                    self.expect
                } else {
                    gj_tab_bytes(&old) * 2
                };
                let nparts = self.nparts_for(exp);
                let st = sift_agg2_spill_create(self.cx, nparts, &mut self.bset, err);
                if st != SiftStatus::Ok {
                    self.tab = old;
                    return st;
                }
                self.resident = 0;
                self.st.partitions = nparts;
            } else {
                self.resident = GJ_NO_PART;
            }
            let mut keep = self.resident;
            let nparts = sift_spill_nparts_of(self.bset);
            self.st.max_level = self.st.max_level.max(1);
            self.tab.init(self.budget);

            if keep != GJ_NO_PART {
                let mut kept = 0u32;
                let mut kept_bytes = 0u64;
                for r in sift_pg_base::guard::opt_slice(old.rows, old.nrows.max(0) as usize) {
                    if spill_part_of(r.hash, nparts) == keep {
                        kept += 1;
                        kept_bytes +=
                            (size_of::<GjRow>() as u64) + 4 + u64::from(r.klen) + u64::from(r.plen);
                    }
                }
                if kept == 0 || kept == old.nrows || kept_bytes > self.budget / 2 {
                    self.resident = GJ_NO_PART;
                    keep = GJ_NO_PART;
                } else {
                    self.tab.rcap = kept.max(64);
                    let rbytes = (self.tab.rcap as usize) * size_of::<GjRow>();
                    self.tab.rows = sift_host_alloc_huge(self.cx, rbytes, 8, false, err).cast();
                    if self.tab.rows.is_null() {
                        old.free_all();
                        return SiftStatus::ErrOom;
                    }
                    let hcap = next_pow2_u64(u64::from(self.tab.rcap)) as u32;
                    let st = self.tab.rehash(self.cx, hcap, err);
                    if st != SiftStatus::Ok {
                        old.free_all();
                        return st;
                    }
                }
            }

            for i in 0..old.nrows {
                if (i & 1023) == 0 {
                    let st = check_interrupt(err);
                    if st != SiftStatus::Ok {
                        old.free_all();
                        return st;
                    }
                }
                let r = *old.rows.add(i as usize);
                let part = spill_part_of(r.hash, nparts);
                let pay = r.data.add(r.klen as usize);
                let st = if part == keep {
                    self.tab
                        .insert(self.cx, r.hash, r.data, r.klen, pay, r.plen, err)
                } else {
                    self.put_rec(self.bset, part, r.hash, r.data, r.klen, pay, r.plen, err)
                };
                if st != SiftStatus::Ok {
                    old.free_all();
                    return st;
                }
            }
            old.free_all();
            self.note_peak();
            SiftStatus::Ok
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub unsafe fn cursor_start(
        &mut self,
        tab: *mut GjTab,
        hash: u64,
        key: *const u8,
        klen: u32,
        probe: *const u8,
        plen: u32,
        bits: *mut c_void,
        ord: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let mut next = 0u32;
            if !tab.is_null() {
                let hcap = (*tab).hcap;
                if hcap != 0 {
                    let mut skip_semi = false;
                    if self.jtype == SGJ_SEMI && !bits.is_null() {
                        crate::try_status!(sift_agg2_gj_bits_get(bits, ord, &mut skip_semi, err));
                    }
                    if !skip_semi {
                        next = *(*tab).head.add(((hash as u32) & (hcap - 1)) as usize);
                    }
                }
            }
            self.cursor = GjCursor {
                tab,
                key,
                klen,
                hash,
                next,
                unmatched: bits.is_null() && gj_preserves_probe(self.jtype),
                bits,
                ord,
                pair: CSiftJoinPair {
                    probe,
                    plen,
                    build: ptr::null(),
                    blen: 0,
                },
                pending_row: ptr::null_mut(),
                pending_cand: CSiftJoinPair::default(),
            };
            SiftStatus::Ok
        }
    }

    unsafe fn est_bytes(s: *const c_void, part: u32) -> u64 {
        // SAFETY: pure getters on `SiftSpillSet`.
        let n = unsafe { sift_spill_part_records(s, part) };
        // SAFETY: pure getter.
        let b = unsafe { sift_spill_part_bytes(s, part) };
        b + n * (size_of::<GjRow>() as u64) + next_pow2_u64(n.max(64)) * 4
    }

    fn push_frame(&mut self, level: u32, bset: *mut c_void, pset: *mut c_void) {
        // SAFETY: `bset` is valid.
        let nparts = unsafe { sift_spill_nparts_of(bset) };
        self.frames.push(GjFrame {
            level,
            bset,
            pset,
            nparts,
            step: GjStep::Parts,
            ..GjFrame::default()
        });
    }

    unsafe fn pop_frame(&mut self) {
        if let Some(mut f) = self.frames.pop() {
            // SAFETY: frees partition buffers and spill sets.
            unsafe {
                f.free_part();
                sift_agg2_spill_free(f.bset);
                sift_agg2_spill_free(f.pset);
            }
            if f.level == 0 {
                self.bset = ptr::null_mut();
                self.pset = ptr::null_mut();
            }
        }
    }

    unsafe fn unmatched_build(t: &GjTab, bord: &mut u32, pair_out: *mut CSiftJoinPair) -> bool {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            while *bord < t.nrows {
                let r = &*t.rows.add(*bord as usize);
                *bord += 1;
                if r.matched == 0 {
                    *pair_out = CSiftJoinPair {
                        probe: ptr::null(),
                        plen: 0,
                        build: r.data.add(r.klen as usize),
                        blen: r.plen,
                    };

                    return true;
                }
            }
            false
        }
    }

    unsafe fn resplit_stream(
        &mut self,
        src: *mut c_void,
        part: u32,
        dst: *mut c_void,
        nsub: u32,
        next_level: u32,
        sc: &mut GjScan,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            crate::try_status!(sift_agg2_spill_rewind(src, part, err));
            loop {
                match Self::next_rec(src, part, sc, err) {
                    Ok(Some((_, h, key, pay))) => {
                        let nh = gj_hash(next_level, key, h.klen);
                        crate::try_status!(self.put_rec(
                            dst,
                            spill_part_of(nh, nsub),
                            nh,
                            key,
                            h.klen,
                            pay,
                            h.plen,
                            err,
                        ));
                    }
                    Ok(None) => break,
                    Err(st) => return st,
                }
            }

            sc.free();
            sift_agg2_spill_drop(src, part);

            SiftStatus::Ok
        }
    }

    unsafe fn resplit_top(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let Some(f_idx) = self.frames.len().checked_sub(1) else {
                return SiftStatus::Ok;
            };
            let (level, bset, pset, part) = {
                let f = &self.frames[f_idx];
                (f.level, f.bset, f.pset, f.part)
            };
            let nsub = self.nparts_for(Self::est_bytes(bset, part));
            let mut bsub = ptr::null_mut();
            let mut psub = ptr::null_mut();
            crate::try_status!(sift_agg2_spill_create(self.cx, nsub, &mut bsub, err));
            let st = sift_agg2_spill_create(self.cx, nsub, &mut psub, err);
            if st != SiftStatus::Ok {
                sift_agg2_spill_free(bsub);
                return st;
            }
            self.st.max_level = self.st.max_level.max(level + 2);
            let mut bsc = core::mem::take(&mut self.frames[f_idx].bsc);
            let st = self.resplit_stream(bset, part, bsub, nsub, level + 1, &mut bsc, err);
            if st != SiftStatus::Ok {
                bsc.free();
                sift_agg2_spill_free(bsub);
                sift_agg2_spill_free(psub);

                return st;
            }
            let mut psc = core::mem::take(&mut self.frames[f_idx].psc);
            let st = self.resplit_stream(pset, part, psub, nsub, level + 1, &mut psc, err);
            if st != SiftStatus::Ok {
                psc.free();
                sift_agg2_spill_free(bsub);
                sift_agg2_spill_free(psub);

                return st;
            }
            self.st.spilled_bytes += sift_spill_total_bytes(bsub) + sift_spill_total_bytes(psub);
            self.push_frame(level + 1, bsub, psub);
            SiftStatus::Ok
        }
    }

    unsafe fn load_top(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let f_idx = self.frames.len() - 1;
            let (bset, pset, part) = (
                self.frames[f_idx].bset,
                self.frames[f_idx].pset,
                self.frames[f_idx].part,
            );
            let n = sift_spill_part_records(bset, part) as u32;
            let f = &mut self.frames[f_idx];
            f.t.init(self.budget);
            let rcap = n.max(1);
            f.t.rows =
                sift_host_alloc_huge(self.cx, (rcap as usize) * size_of::<GjRow>(), 8, false, err)
                    .cast();
            if f.t.rows.is_null() {
                return SiftStatus::ErrOom;
            }
            f.t.rcap = rcap;
            let hcap = next_pow2_u64(u64::from(n.max(64))) as u32;
            crate::try_status!(f.t.rehash(self.cx, hcap, err));
            crate::try_status!(sift_agg2_spill_rewind(bset, part, err));
            loop {
                match Self::next_rec(bset, part, &mut f.bsc, err) {
                    Ok(Some((hash, h, key, pay))) => {
                        crate::try_status!(
                            f.t.insert(self.cx, hash, key, h.klen, pay, h.plen, err)
                        );
                    }
                    Ok(None) => break,
                    Err(st) => return st,
                }
            }
            sift_agg2_spill_drop(bset, part);
            self.st.peak_bytes = self.st.peak_bytes.max(gj_tab_bytes(&f.t));
            crate::try_status!(sift_agg2_spill_rewind(pset, part, err));
            f.step = GjStep::Probe;
            SiftStatus::Ok
        }
    }

    unsafe fn chunk_begin_top(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        let f_idx = self.frames.len() - 1;
        let f = &mut self.frames[f_idx];
        // SAFETY: rewinds build partition.
        crate::try_status!(unsafe { sift_agg2_spill_rewind(f.bset, f.part, err) });
        f.pending = false;
        f.beof = false;
        if self.jtype == SGJ_INNER || self.jtype == SGJ_RIGHT {
            f.bits = ptr::null_mut();
        } else {
            // SAFETY: PG_TRY-wrapped bitset open.
            crate::try_status!(unsafe { sift_agg2_gj_bits_open(self.cx, &mut f.bits, err) });
        }
        f.step = GjStep::ChunkLoad;
        SiftStatus::Ok
    }

    unsafe fn chunk_load_top(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        let budget = self.budget;
        let cx = self.cx;
        let f_idx = self.frames.len() - 1;
        let f = &mut self.frames[f_idx];
        f.t.init(budget);
        loop {
            if !f.pending {
                // SAFETY: reads next build record.
                match unsafe { Self::next_rec(f.bset, f.part, &mut f.bsc, err) } {
                    Ok(Some((hash, h, key, pay))) => {
                        f.bhash = hash;
                        f.bh = h;
                        f.bkey = key;
                        f.bpay = pay;
                        f.pending = true;
                    }
                    Ok(None) => {
                        f.beof = true;
                        break;
                    }
                    Err(st) => return st,
                }
            }
            if f.t.nrows > 0 && gj_tab_bytes(&f.t) + f.t.row_cost(f.bh.klen, f.bh.plen) > budget {
                break;
            }
            // SAFETY: inserts pending build record into chunk table.
            crate::try_status!(unsafe {
                f.t.insert(cx, f.bhash, f.bkey, f.bh.klen, f.bpay, f.bh.plen, err)
            });
            f.pending = false;
        }
        self.st.chunk_passes += 1;
        // SAFETY: rewinds probe partition.
        crate::try_status!(unsafe { sift_agg2_spill_rewind(f.pset, f.part, err) });
        f.ord = 0;
        f.step = GjStep::ChunkProbe;
        SiftStatus::Ok
    }

    unsafe fn chunk_probed_top(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let jtype = self.jtype;
            let f_idx = self.frames.len() - 1;
            let f = &mut self.frames[f_idx];
            self.st.peak_bytes = self.st.peak_bytes.max(gj_tab_bytes(&f.t));
            f.t.free_all();
            if !f.beof || f.pending {
                f.step = GjStep::ChunkLoad;
            } else if gj_preserves_probe(jtype) {
                crate::try_status!(sift_agg2_spill_rewind(f.pset, f.part, err));
                f.ord = 0;
                f.step = GjStep::Tail;
            } else {
                f.part_done();
            }
            SiftStatus::Ok
        }
    }

    unsafe fn enter_part_top(&mut self, part: u32, err: *mut SiftErrBuf) -> SiftStatus {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let f_idx = self.frames.len() - 1;
            self.frames[f_idx].part = part;
            let (bset, pset, level) = (
                self.frames[f_idx].bset,
                self.frames[f_idx].pset,
                self.frames[f_idx].level,
            );
            let prec = sift_spill_part_records(pset, part);
            if prec == 0 {
                let brec = sift_spill_part_records(bset, part);
                if gj_preserves_build(self.jtype) && brec > 0 {
                    crate::try_status!(sift_agg2_spill_rewind(bset, part, err));
                    self.frames[f_idx].step = GjStep::BuildOnly;
                } else {
                    sift_agg2_spill_drop(bset, part);
                }
                return SiftStatus::Ok;
            }
            if Self::est_bytes(bset, part) <= self.budget {
                self.load_top(err)
            } else if level < SIFT_GJOIN_MAX_LEVEL {
                self.resplit_top(err)
            } else {
                self.chunk_begin_top(err)
            }
        }
    }

    unsafe fn start_spilled_frames(&mut self) {
        // SAFETY: frees resident table.
        unsafe { self.tab.free_all() };
        if !self.bset.is_null() {
            // SAFETY: pure spill getters.
            self.st.spilled_bytes =
                unsafe { sift_spill_total_bytes(self.bset) + sift_spill_total_bytes(self.pset) };
            self.push_frame(0, self.bset, self.pset);
        }
    }
}

/// Advances the spilled-partition / unmatched-build join state machine one step.
///
/// # Safety
/// `h`, `pair_out`, and `err` must be valid.
pub unsafe fn sift_rs_gjoin_next_step(
    h: *mut GraceJoinHandle,
    pair_out: *mut CSiftJoinPair,
    err: *mut SiftErrBuf,
) -> c_int {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let j = &mut *(*h).inner;
        if !j.probing {
            set_err(
                err,
                SiftStatus::ErrInvariant,
                "hash join: finished before the build side was done",
            );
            return GJ_ACT_ERR;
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
                return GJ_ACT_EMIT;
            }
            j.res_tail_done = true;
            j.start_spilled_frames();
        }

        while !j.frames.is_empty() {
            let act = j.probe_step(pair_out, err);
            if act != GJ_ACT_NONE {
                return act;
            }
            if check_interrupt(err) != SiftStatus::Ok {
                return GJ_ACT_ERR;
            }
            let f_idx = j.frames.len() - 1;
            let step = j.frames[f_idx].step;
            match step {
                GjStep::Parts => {
                    if j.frames[f_idx].next_part < j.frames[f_idx].nparts {
                        let p = j.frames[f_idx].next_part;
                        j.frames[f_idx].next_part += 1;
                        if j.enter_part_top(p, err) != SiftStatus::Ok {
                            return GJ_ACT_ERR;
                        }
                    } else {
                        j.pop_frame();
                    }
                }
                GjStep::Probe | GjStep::ChunkProbe => {
                    let is_chunk = matches!(j.frames[f_idx].step, GjStep::ChunkProbe);
                    let rec = if is_chunk {
                        next_frame_probe(&mut j.frames[f_idx], err)
                    } else {
                        let (pset, part) = (j.frames[f_idx].pset, j.frames[f_idx].part);
                        GraceJoin::next_rec(pset, part, &mut j.frames[f_idx].psc, err)
                            .map(|opt| opt.map(|(h, hdr, k, p)| (h, hdr, k, p, ptr::null_mut(), 0)))
                    };
                    match rec {
                        Ok(Some((hash, hdr, key, pay, bits, ord))) => {
                            let tab_ptr = ptr::addr_of_mut!(j.frames[f_idx].t);
                            if j.cursor_start(
                                tab_ptr, hash, key, hdr.klen, pay, hdr.plen, bits, ord, err,
                            ) != SiftStatus::Ok
                            {
                                return GJ_ACT_ERR;
                            }
                        }
                        Ok(None) => {
                            if gj_preserves_build(j.jtype) {
                                j.frames[f_idx].bord = 0;
                                j.frames[f_idx].step = if is_chunk {
                                    GjStep::ChunkBuildTail
                                } else {
                                    GjStep::BuildTail
                                };
                            } else if is_chunk {
                                if j.chunk_probed_top(err) != SiftStatus::Ok {
                                    return GJ_ACT_ERR;
                                }
                            } else {
                                j.frames[f_idx].part_done();
                            }
                        }
                        Err(_) => return GJ_ACT_ERR,
                    }
                }
                GjStep::BuildTail => {
                    let f = &mut j.frames[f_idx];
                    if GraceJoin::unmatched_build(&f.t, &mut f.bord, pair_out) {
                        return GJ_ACT_EMIT;
                    }
                    f.part_done();
                }
                GjStep::BuildOnly => {
                    let (bset, part) = (j.frames[f_idx].bset, j.frames[f_idx].part);
                    match GraceJoin::next_rec(bset, part, &mut j.frames[f_idx].bsc, err) {
                        Ok(Some((_, hdr, _, pay))) => {
                            return emit_build_only(&mut *(pair_out), pay, hdr.plen);
                        }
                        Ok(None) => {
                            j.frames[f_idx].part_done();
                        }
                        Err(_) => return GJ_ACT_ERR,
                    }
                }
                GjStep::ChunkLoad => {
                    if j.chunk_load_top(err) != SiftStatus::Ok {
                        return GJ_ACT_ERR;
                    }
                }
                GjStep::ChunkBuildTail => {
                    let f = &mut j.frames[f_idx];
                    if GraceJoin::unmatched_build(&f.t, &mut f.bord, pair_out) {
                        return GJ_ACT_EMIT;
                    }
                    if j.chunk_probed_top(err) != SiftStatus::Ok {
                        return GJ_ACT_ERR;
                    }
                }
                GjStep::Tail => match next_frame_probe(&mut j.frames[f_idx], err) {
                    Ok(Some((_, hdr, _, pay, bits, ord))) => {
                        let mut was_matched = false;
                        if sift_agg2_gj_bits_get(bits, ord, &mut was_matched, err) != SiftStatus::Ok
                        {
                            return GJ_ACT_ERR;
                        }
                        if !was_matched {
                            if j.cursor_start(
                                ptr::null_mut(),
                                0,
                                ptr::null(),
                                0,
                                pay,
                                hdr.plen,
                                ptr::null_mut(),
                                0,
                                err,
                            ) != SiftStatus::Ok
                            {
                                return GJ_ACT_ERR;
                            }
                        }
                    }
                    Ok(None) => {
                        j.frames[f_idx].part_done();
                    }
                    Err(_) => return GJ_ACT_ERR,
                },
            }
        }

        if !j.null_bset.is_null() {
            if !j.null_tail_started {
                if sift_agg2_spill_rewind(j.null_bset, 0, err) != SiftStatus::Ok {
                    return GJ_ACT_ERR;
                }
                j.null_tail_started = true;
            }
            match GraceJoin::next_rec(j.null_bset, 0, &mut j.null_sc, err) {
                Ok(Some((_, hdr, _, pay))) => {
                    return emit_build_only(&mut *(pair_out), pay, hdr.plen);
                }
                Ok(None) => {
                    j.null_sc.free();
                    sift_agg2_spill_free(j.null_bset);

                    j.null_bset = ptr::null_mut();
                }
                Err(_) => return GJ_ACT_ERR,
            }
        }

        GJ_ACT_NONE
    }
}

/// Steps current probe cursor (`GJ_ACT_*`).
///
/// # Safety
/// `h`, `pair_out`, and `err` must be valid.
pub unsafe fn sift_rs_gjoin_probe_step(
    h: *mut GraceJoinHandle,
    pair_out: *mut CSiftJoinPair,
    err: *mut SiftErrBuf,
) -> c_int {
    // SAFETY: `h` is valid.
    let j = unsafe { &mut *(*h).inner };
    // SAFETY: advances cursor.
    unsafe { j.probe_step(pair_out, err) }
}

/// Delivers C `match_fn` verdict for the last `GJ_ACT_EVAL_MATCH` candidate.
///
/// # Safety
/// `h`, `pair_out`, and `err` must be valid.
pub unsafe fn sift_rs_gjoin_probe_confirm(
    h: *mut GraceJoinHandle,
    matched: bool,
    pair_out: *mut CSiftJoinPair,
    err: *mut SiftErrBuf,
) -> c_int {
    // SAFETY: `h` is valid.
    let j = unsafe { &mut *(*h).inner };
    let r_ptr = j.cursor.pending_row;
    let cand = j.cursor.pending_cand;
    j.cursor.pending_row = ptr::null_mut();
    if matched && !r_ptr.is_null() {
        // SAFETY: `r_ptr` is the candidate row returned by `probe_step`.
        return unsafe { j.record_match(r_ptr, cand, pair_out, err) };
    }
    GJ_ACT_NONE
}

/// Returns pointer to `CSiftGraceStats` inside `h`.
///
/// # Safety
/// `h` must be valid.
pub unsafe fn sift_rs_gjoin_stats(h: *const GraceJoinHandle) -> *const CSiftGraceStats {
    // SAFETY: `h` is valid.
    unsafe { ptr::addr_of!((*h).inner.st) }
}

#[inline]
fn emit_build_only(pair_out: &mut CSiftJoinPair, pay: *const u8, blen: u32) -> c_int {
    // SAFETY: `pair_out` is writable.
    {
        *pair_out = CSiftJoinPair {
            probe: ptr::null(),
            plen: 0,
            build: pay,
            blen,
        };
    }
    GJ_ACT_EMIT
}

#[allow(clippy::type_complexity)]
unsafe fn next_frame_probe(
    frame: &mut GjFrame,
    err: *mut SiftErrBuf,
) -> Result<
    Option<(
        u64,
        crate::plan::join::grace::GjRecHdr,
        *const u8,
        *const u8,
        *mut c_void,
        u64,
    )>,
    SiftStatus,
> {
    let (pset, part, bits, ord) = (frame.pset, frame.part, frame.bits, frame.ord);
    // SAFETY: reads next probe row from `pset`.
    match unsafe { GraceJoin::next_rec(pset, part, &mut frame.psc, err) }? {
        Some((hash, hdr, key, pay)) => {
            frame.ord += 1;
            Ok(Some((hash, hdr, key, pay, bits, ord)))
        }
        None => Ok(None),
    }
}

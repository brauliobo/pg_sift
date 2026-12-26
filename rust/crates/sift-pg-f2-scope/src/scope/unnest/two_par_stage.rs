//! Staging, worker dispatch, and slot retirement for `StreamParState` (`two_stream_par.c`).

use core::ffi::c_void;
use core::{ptr, slice};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::scope::common::check_interrupts;
use crate::f2::scope::unnest::two_outer::STREAM_MAX_AGGS;
use crate::f2::scope::unnest::two_par_fold::{
    ContKind, SIFT_VEC_WORDS, STREAM_PAR_OVERFLOW, SlotState, StreamParState, fold_batch,
    r3_pg_two_outer_word, r3_pg_two_par_call_serial, r3_pg_two_par_emit_result,
    r3_pg_two_par_pool_start, r3_pg_two_par_vec_width, vec_valid_at,
};
use crate::shared::CSiftVec;

pub(crate) unsafe extern "C" fn stream_stop_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to live `StreamParState`.
    let p = unsafe { &*arg.cast::<StreamParState>() };
    {
        let mut q = p.queue_mu.lock().unwrap_or_else(|e| e.into_inner());
        q.stopped = true;
        p.work_cv.notify_all();
        p.ready_cv.notify_all();
    }
    let _c = p.cont_mu.lock().unwrap_or_else(|e| e.into_inner());
    p.cont_cv.notify_all();
}

pub(crate) unsafe extern "C" fn stream_work_cb(worker: i32, arg: *mut c_void) {
    // SAFETY: `arg` points to live `StreamParState`.
    let p = unsafe { &*arg.cast::<StreamParState>() };
    let mut q = p.queue_mu.lock().unwrap_or_else(|e| e.into_inner());
    while !q.stopped {
        if let Some(slot_idx) = q.q.pop_front() {
            q.slot_states[slot_idx] = SlotState::Running;
            let b_ptr = (&raw const *p.pool[slot_idx]).cast_mut();
            drop(q);
            // SAFETY: `slot_idx` is exclusively owned by this worker while `SlotState::Running`.
            let b = unsafe { &mut *b_ptr };
            fold_batch(p, b, worker as usize);
            b.helped = worker > 0;
            q = p.queue_mu.lock().unwrap_or_else(|e| e.into_inner());
            q.slot_states[slot_idx] = SlotState::Done;
            p.ready_cv.notify_one();
        } else {
            q = p.work_cv.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl StreamParState {
    fn emit_batch(&mut self, slot_idx: usize, err: *mut SiftErrBuf) -> SiftStatus {
        let b = &self.pool[slot_idx];
        if b.cont_kind == ContKind::First || b.cont_kind == ContKind::Mid {
            return SiftStatus::Ok;
        }
        if b.cont_kind == ContKind::Last {
            if !b.outer.is_null() {
                let mut ok = false;
                // SAFETY: emits outer partial batch on leader under `SIFT_HOST_TRY`.
                crate::try_status!(unsafe {
                    crate::f2::scope::unnest::two_outer::sift_rs_two_stream_outer_emit(
                        &mut self.outer_scratch,
                        self.fold,
                        b.outer,
                        self.codes,
                        &mut ok,
                        err,
                    )
                });
                if ok {
                    return SiftStatus::Ok;
                }
            }
            for r in &b.cont_result {
                // SAFETY: invokes `emit_words` under `SIFT_HOST_TRY`.
                crate::try_status!(unsafe {
                    r3_pg_two_par_emit_result(
                        self.emit_cb,
                        self.emit_words_cb,
                        self.arg,
                        self.info.naggs,
                        self.info.averages,
                        true,
                        i32::from(r.arm),
                        0,
                        ptr::null(),
                        r.key.as_ptr(),
                        r.key_valid,
                        r.agg.as_ptr(),
                        r.agg_valid,
                        err,
                    )
                });
            }
            return SiftStatus::Ok;
        }

        let mut outer_emitted = false;
        if !b.outer.is_null() {
            // SAFETY: emits outer batch on leader under `SIFT_HOST_TRY`.
            crate::try_status!(unsafe {
                crate::f2::scope::unnest::two_outer::sift_rs_two_stream_outer_emit(
                    &mut self.outer_scratch,
                    self.fold,
                    b.outer,
                    self.codes,
                    &mut outer_emitted,
                    err,
                )
            });
        }
        if !outer_emitted || b.has_overflow {
            let narms = self.info.narms as usize;
            for f in 0..usize::from(b.nfacts) {
                if b.nresult[f] == STREAM_PAR_OVERFLOW {
                    // SAFETY: falls back to serial fold on leader under `SIFT_HOST_TRY`.
                    crate::try_status!(unsafe {
                        r3_pg_two_par_call_serial(
                            self.serial_cb,
                            self.finish_fact_cb,
                            self.arg,
                            b.nraw,
                            b.rows.as_ptr(),
                            b.fact[f],
                            b.fact[f + 1],
                            b.keys.as_ptr(),
                            b.args.as_ptr(),
                            b.keep.as_ptr().cast::<u64>(),
                            true,
                            self.rejected_ptr,
                            err,
                        )
                    });
                    // SAFETY: `self.rejected_ptr` is valid.
                    if unsafe { *self.rejected_ptr } {
                        return SiftStatus::Ok;
                    }
                } else if !outer_emitted {
                    let base = usize::from(b.fact[f]) * narms;
                    for i in 0..(b.nresult[f] as usize) {
                        let r = &b.result[base + i];
                        // SAFETY: invokes `emit` under `SIFT_HOST_TRY`.
                        crate::try_status!(unsafe {
                            r3_pg_two_par_emit_result(
                                self.emit_cb,
                                self.emit_words_cb,
                                self.arg,
                                self.info.naggs,
                                self.info.averages,
                                false,
                                i32::from(r.arm),
                                r.row,
                                b.keys.as_ptr(),
                                ptr::null(),
                                r.key_valid,
                                r.agg.as_ptr(),
                                r.agg_valid,
                                err,
                            )
                        });
                    }
                }
            }
        }
        SiftStatus::Ok
    }

    fn retire_slot(&mut self, slot_idx: usize, err: *mut SiftErrBuf) -> SiftStatus {
        if let Err(st) = check_interrupts(err) {
            return st;
        }
        let b_rej = self.pool[slot_idx].rejected;
        let b_helped = self.pool[slot_idx].helped;
        let mut st = SiftStatus::Ok;
        if b_rej {
            // SAFETY: `self.rejected_ptr` is writable.
            unsafe {
                *self.rejected_ptr = true;
            }
        } else {
            // SAFETY: `self.rejected_ptr` is readable for the lifetime of the stream.
            let rejected = unsafe { *self.rejected_ptr };
            if !rejected {
                self.batches += u64::from(b_helped);
                st = self.emit_batch(slot_idx, err);
            }
        }
        let mut q = self.queue_mu.lock().unwrap_or_else(|e| e.into_inner());
        q.slot_states[slot_idx] = SlotState::Free;
        q.inflight -= 1;
        st
    }

    pub(crate) fn retire_ready(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        loop {
            let done_idx = {
                let mut q = self.queue_mu.lock().unwrap_or_else(|e| e.into_inner());
                let found = q.slot_states.iter().position(|&s| s == SlotState::Done);
                if let Some(i) = found {
                    q.slot_states[i] = SlotState::Running;
                }
                found
            };
            let Some(idx) = done_idx else {
                return SiftStatus::Ok;
            };
            crate::try_status!(self.retire_slot(idx, err));
        }
    }

    pub(crate) fn reclaim(&mut self, keep: usize, err: *mut SiftErrBuf) -> SiftStatus {
        loop {
            if let Err(st) = check_interrupts(err) {
                return st;
            }
            let done_idx = {
                let mut q = self.queue_mu.lock().unwrap_or_else(|e| e.into_inner());
                if q.inflight <= keep {
                    return SiftStatus::Ok;
                }
                loop {
                    if let Some(i) = q.slot_states.iter().position(|&s| s == SlotState::Done) {
                        q.slot_states[i] = SlotState::Running;
                        break i;
                    }
                    if let Some(work_idx) = q.q.pop_front() {
                        q.slot_states[work_idx] = SlotState::Running;
                        let b_ptr = (&raw const *self.pool[work_idx]).cast_mut();
                        drop(q);
                        // SAFETY: leader exclusively owns `work_idx` while `Running`.
                        let b = unsafe { &mut *b_ptr };
                        fold_batch(self, b, 0);
                        b.helped = false;
                        q = self.queue_mu.lock().unwrap_or_else(|e| e.into_inner());
                        q.slot_states[work_idx] = SlotState::Done;
                        self.ready_cv.notify_one();
                    } else {
                        q = self.ready_cv.wait(q).unwrap_or_else(|e| e.into_inner());
                    }
                }
            };
            crate::try_status!(self.retire_slot(done_idx, err));
        }
    }

    fn acquire_next_slot(
        &mut self,
        exclude: usize,
        err: *mut SiftErrBuf,
    ) -> Result<Option<usize>, SiftStatus> {
        let st = self.retire_ready(err);
        if st != SiftStatus::Ok {
            return Err(st);
        }
        // SAFETY: `self.rejected_ptr` is valid.
        if unsafe { *self.rejected_ptr } {
            return Ok(None);
        }
        let inflight = self
            .queue_mu
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .inflight;
        if inflight >= self.nslots {
            let st = self.reclaim(self.nslots - 1, err);
            if st != SiftStatus::Ok {
                return Err(st);
            }
        }
        // SAFETY: `self.rejected_ptr` is valid.
        if unsafe { *self.rejected_ptr } {
            return Ok(None);
        }
        let q = self.queue_mu.lock().unwrap_or_else(|e| e.into_inner());
        for (i, &s) in q.slot_states.iter().enumerate() {
            if i != exclude && s == SlotState::Free {
                return Ok(Some(i));
            }
        }
        Ok(None)
    }

    fn enqueue_batch(
        &mut self,
        slot_idx: usize,
        next_idx: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        {
            let b = &mut self.pool[slot_idx];
            b.rejected = false;
            b.has_overflow = false;
            b.helped = false;
        }
        self.stage_idx = next_idx;
        if !self.started {
            let self_ptr = (&raw mut *self).cast::<c_void>();
            // SAFETY: starts backend thread pool under `SIFT_HOST_TRY`.
            crate::try_status!(unsafe {
                r3_pg_two_par_pool_start(
                    self.threads as i32,
                    stream_work_cb,
                    stream_stop_cb,
                    self_ptr,
                    err,
                )
            });
            self.started = true;
        }
        {
            let mut q = self.queue_mu.lock().unwrap_or_else(|e| e.into_inner());
            q.slot_states[slot_idx] = SlotState::Queued;
            q.q.push_back(slot_idx);
            q.inflight += 1;
            self.work_cv.notify_one();
        }
        self.retire_ready(err)
    }

    fn copy_stage_tail(&mut self, src_idx: usize, tail_start: u16, dst_idx: usize) {
        let nkeys = self.info.nkeys as usize;
        let naggs = self.info.naggs as usize;
        let n = self.pool[src_idx].nrows - tail_start;
        self.pool[dst_idx].reset_stage(nkeys, naggs);
        if n == 0 {
            return;
        }
        let last_id = self.pool[src_idx].last_id;
        let last_valid = self.pool[src_idx].last_valid;
        let n_u = usize::from(n);
        let ts = usize::from(tail_start);
        // Copy via raw pointers to distinct `Box<ParBatch>` entries (`src_idx != dst_idx`).
        let src_ptr = (&raw const *self.pool[src_idx]);
        let dst_ptr = (&raw mut *self.pool[dst_idx]);
        // SAFETY: `src_idx != dst_idx`, so `src` and `dst` are disjoint heap allocations.
        let (src, dst) = unsafe { (&*src_ptr, &mut *dst_ptr) };
        dst.fact[0] = 0;
        dst.nfacts = 1;
        dst.nrows = n;
        dst.nraw = n;
        dst.last_id = last_id;
        dst.last_valid = last_valid;
        for i in 0..n_u {
            dst.rows[i] = i as u16;
        }
        for k in 0..nkeys {
            let typid = if ((self.coded >> k) & 1) != 0 {
                20
            } else {
                self.info.key_typid[k]
            };
            for i in 0..n_u {
                let sr = src.rows[ts + i];
                if vec_valid_at(&src.keyvec[k], sr) {
                    // SAFETY: `src.keyvec[k]` is valid for `sr`.
                    dst.key_data[k][i] = unsafe { r3_pg_two_outer_word(&src.keyvec[k], typid, sr) };
                    dst.key_valid[k][i >> 6] |= 1u64 << (i & 63);
                }
            }
            dst.keyvec[k].len = n;
        }
        for j in 0..naggs {
            if !src.args[j].is_null() {
                dst.args[j] = ptr::addr_of_mut!(dst.argvec[j]);
                for i in 0..n_u {
                    let sr = src.rows[ts + i];
                    if vec_valid_at(&src.argvec[j], sr) {
                        if ((self.info.averages >> j) & 1) != 0 {
                            dst.arg_data[j][i] = src.arg_data[j][usize::from(sr)];
                        }
                        dst.arg_valid[j][i >> 6] |= 1u64 << (i & 63);
                    }
                }
                dst.argvec[j].len = n;
            }
            for i in 0..n_u {
                let sr = usize::from(src.rows[ts + i]);
                if (src.keep[j][sr >> 6] >> (sr & 63)) & 1 != 0 {
                    dst.keep[j][i >> 6] |= 1u64 << (i & 63);
                }
            }
        }
    }

    pub(crate) fn publish_stage(&mut self, keep_tail: bool, err: *mut SiftErrBuf) -> SiftStatus {
        let cur = self.stage_idx;
        let ncomplete = if keep_tail {
            self.pool[cur].nfacts - 1
        } else {
            self.pool[cur].nfacts
        };
        let tail_start = if keep_tail {
            self.pool[cur].fact[usize::from(ncomplete)]
        } else {
            self.pool[cur].nrows
        };
        if ncomplete == 0 || tail_start == 0 {
            return SiftStatus::Ok;
        }
        let next = match self.acquire_next_slot(cur, err) {
            Ok(Some(idx)) => idx,
            Ok(None) => return SiftStatus::Ok,
            Err(st) => return st,
        };
        self.copy_stage_tail(cur, tail_start, next);
        {
            let b = &mut self.pool[cur];
            b.nfacts = ncomplete;
            b.nrows = tail_start;
            b.fact[usize::from(ncomplete)] = tail_start;
            if !b.bulk_loaded {
                b.nraw = tail_start;
                for k in 0..(self.info.nkeys as usize) {
                    b.keyvec[k].len = tail_start;
                }
                for j in 0..(self.info.naggs as usize) {
                    if !b.args[j].is_null() {
                        b.argvec[j].len = tail_start;
                    }
                }
            }
        }
        self.enqueue_batch(cur, next, err)
    }

    pub(crate) fn publish_cont_stage(
        &mut self,
        kind: ContKind,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        let cur = self.stage_idx;
        let next = match self.acquire_next_slot(cur, err) {
            Ok(Some(idx)) => idx,
            Ok(None) => return SiftStatus::Ok,
            Err(st) => return st,
        };
        let nkeys = self.info.nkeys as usize;
        let naggs = self.info.naggs as usize;
        self.pool[next].reset_stage(nkeys, naggs);
        let seq = self.next_cont_seq;
        self.next_cont_seq += 1;
        {
            let b = &mut self.pool[cur];
            b.cont_kind = kind;
            b.cont_seq = seq;
            b.nfacts = 1;
            b.fact[0] = 0;
            b.fact[1] = b.nrows;
        }
        self.enqueue_batch(cur, next, err)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn bulk_load_stage(
        &mut self,
        nraw: u16,
        keys: *const *mut CSiftVec,
        args: *const *mut CSiftVec,
        in_keep: &[[u64; SIFT_VEC_WORDS]; STREAM_MAX_AGGS],
        rows: &[u16],
        fstart: &[u16],
        fid: &[i64],
        fvalid: &[bool],
        f0: usize,
        nf: usize,
    ) {
        let r0 = usize::from(fstart[f0]);
        let cnt = usize::from(fstart[nf]) - r0;
        let vwords = usize::from(nraw).div_ceil(64);
        let b = &mut self.pool[self.stage_idx];
        b.nrows = cnt as u16;
        b.nraw = nraw;
        b.nfacts = (nf - f0) as u16;
        b.bulk_loaded = true;
        b.cont_kind = ContKind::None;
        b.last_id = fid[nf - 1];
        b.last_valid = fvalid[nf - 1];
        b.rows[..cnt].copy_from_slice(&rows[r0..r0 + cnt]);
        for (dst, &src_start) in b.fact.iter_mut().zip(fstart[f0..=nf].iter()) {
            *dst = src_start - (r0 as u16);
        }
        for k in 0..(self.info.nkeys as usize) {
            // SAFETY: `keys[k]` is valid.
            let kv = unsafe { &**keys.add(k) };
            // SAFETY: pure gather width lookup.
            let w = unsafe { r3_pg_two_par_vec_width(kv.r#type) };
            b.keyvec[k].r#type = kv.r#type;
            b.keyvec[k].all_valid = kv.all_valid;
            b.keyvec[k].len = nraw;
            // SAFETY: `b.key_data[k]` holds `SIFT_VEC_LEN * 8` bytes >= `nraw * w`.
            unsafe {
                ptr::copy_nonoverlapping(
                    kv.data.cast::<u8>(),
                    b.key_data[k].as_mut_ptr().cast::<u8>(),
                    usize::from(nraw) * w,
                );
            }
            if !kv.all_valid && !kv.valid.is_null() {
                // SAFETY: `kv.valid` holds `vwords` words.
                let vsrc = unsafe { slice::from_raw_parts(kv.valid, vwords) };
                b.key_valid[k][..vwords].copy_from_slice(vsrc);
            }
        }
        for (j, keep_in) in in_keep.iter().enumerate().take(self.info.naggs as usize) {
            // SAFETY: `args[j]` is null or valid `CSiftVec *`.
            let ap = unsafe { *args.add(j) };
            if !ap.is_null() {
                // SAFETY: `ap` is non-null and valid.
                let av = unsafe { &*ap };
                b.args[j] = ptr::addr_of_mut!(b.argvec[j]);
                b.argvec[j].all_valid = av.all_valid;
                b.argvec[j].len = nraw;
                if ((self.info.averages >> j) & 1) != 0 {
                    // SAFETY: `av.data` holds `nraw` `f64`s.
                    let dsrc =
                        unsafe { slice::from_raw_parts(av.data.cast::<f64>(), usize::from(nraw)) };
                    b.arg_data[j][..usize::from(nraw)].copy_from_slice(dsrc);
                }
                if !av.all_valid && !av.valid.is_null() {
                    // SAFETY: `av.valid` holds `vwords` words.
                    let vsrc = unsafe { slice::from_raw_parts(av.valid, vwords) };
                    b.arg_valid[j][..vwords].copy_from_slice(vsrc);
                }
            } else {
                b.args[j] = ptr::null_mut();
            }
            b.keep[j][..vwords].copy_from_slice(&keep_in[..vwords]);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn append_run(
        &mut self,
        rows: &[u16],
        r0: usize,
        r1: usize,
        keys: *const *mut CSiftVec,
        args: *const *mut CSiftVec,
        in_keep: &[[u64; SIFT_VEC_WORDS]; STREAM_MAX_AGGS],
        fid: i64,
        fvalid: bool,
        new_fact: bool,
    ) {
        let b = &mut self.pool[self.stage_idx];
        let base = usize::from(b.nrows);
        let cnt = r1 - r0;
        if new_fact {
            let nf = usize::from(b.nfacts);
            b.fact[nf] = base as u16;
            b.nfacts += 1;
        }
        for i in 0..cnt {
            b.rows[base + i] = (base + i) as u16;
        }
        for k in 0..(self.info.nkeys as usize) {
            let typid = if ((self.coded >> k) & 1) != 0 {
                20
            } else {
                self.info.key_typid[k]
            };
            // SAFETY: `keys[k]` is valid.
            let kv = unsafe { &**keys.add(k) };
            for i in 0..cnt {
                let sr = rows[r0 + i];
                let dr = base + i;
                if vec_valid_at(kv, sr) {
                    // SAFETY: `kv` is valid at `sr`.
                    b.key_data[k][dr] = unsafe { r3_pg_two_outer_word(kv, typid, sr) };
                    b.key_valid[k][dr >> 6] |= 1u64 << (dr & 63);
                }
            }
            b.keyvec[k].len = (base + cnt) as u16;
        }
        for (j, keep_in) in in_keep.iter().enumerate().take(self.info.naggs as usize) {
            // SAFETY: `args[j]` is null or valid.
            let ap = unsafe { *args.add(j) };
            if !ap.is_null() {
                // SAFETY: `ap` is non-null.
                let av = unsafe { &*ap };
                b.args[j] = ptr::addr_of_mut!(b.argvec[j]);
                for i in 0..cnt {
                    let sr = rows[r0 + i];
                    let dr = base + i;
                    if vec_valid_at(av, sr) {
                        if ((self.info.averages >> j) & 1) != 0 {
                            // SAFETY: `av.data` holds `f64`s.
                            b.arg_data[j][dr] =
                                unsafe { *av.data.cast::<f64>().add(usize::from(sr)) };
                        }
                        b.arg_valid[j][dr >> 6] |= 1u64 << (dr & 63);
                    }
                }
                b.argvec[j].len = (base + cnt) as u16;
            }
            for i in 0..cnt {
                let sr = usize::from(rows[r0 + i]);
                let dr = base + i;
                if (keep_in[sr >> 6] >> (sr & 63)) & 1 != 0 {
                    b.keep[j][dr >> 6] |= 1u64 << (dr & 63);
                }
            }
        }
        b.nrows = (base + cnt) as u16;
        b.nraw = (base + cnt) as u16;
        b.last_id = fid;
        b.last_valid = fvalid;
    }
}

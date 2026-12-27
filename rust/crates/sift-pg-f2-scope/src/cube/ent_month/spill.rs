use super::run_writer::EmRunWriter;
use super::*;

pub(crate) unsafe fn sort_slots_by_key(a: &mut SiftEntityMonthAccC) {
    let n = a.n as usize;
    if n <= 1 {
        return;
    }
    let ssz = a.slot_size;
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_unstable_by(|&ia, &ib| {
        // SAFETY: `ia, ib < n`.
        let (ka, kb) = unsafe {
            (
                &(*a.slots.add(ia * ssz).cast::<EmSlotHdrC>()).k,
                &(*a.slots.add(ib * ssz).cast::<EmSlotHdrC>()).k,
            )
        };
        em_key_cmp(ka, kb)
    });
    // SAFETY: reorders `n` slots of size `ssz` in place.
    unsafe {
        crate::f2::cube::permute_fixed_records(a.slots.cast::<u8>(), n, ssz, &order);
    }
}

unsafe fn em_fill_slots(
    a: &mut SiftEntityMonthAccC,
    w: &mut EmRunWriter,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    a.last_valid = false;
    // SAFETY: sorts slots by key.
    unsafe { sort_slots_by_key(a) };
    let mut leaf = [MaybeUninit::<SiftScopeLeafAggC>::zeroed(); SIFT_SCOPE_MEAS_CAP as usize];
    for i in 0..a.n {
        if (i & (EM_CHECK_STRIDE as u32 - 1)) == 0 {
            // SAFETY: checks interrupts.
            crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        }
        // SAFETY: `i < a.n`.
        let slot = unsafe { em_slot_at(a, i) };
        let mut cube = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        // SAFETY: views slot as cube.
        crate::try_status!(unsafe {
            em_slot_to_cube(
                a,
                slot,
                cube.as_mut_ptr(),
                leaf.as_mut_ptr().cast::<SiftScopeLeafAggC>(),
                err,
            )
        });
        let mut dm = MaybeUninit::<SiftEmDayMasksC>::zeroed();
        // SAFETY: builds day masks from slot.
        let (key, dm_ref) = unsafe {
            let hdr = &*slot.cast::<EmSlotHdrC>();
            sift_em_dm_from_slot(
                hdr,
                em_slot_dmasks(a, slot),
                u32::from(a.shape.nmeas),
                dm.as_mut_ptr(),
            );
            (hdr.k, dm.assume_init_ref())
        };
        // SAFETY: writes record to run writer.
        crate::try_status!(unsafe { w.put(&key, cube.assume_init_ref(), dm_ref, err) });
    }
    SiftStatus::Ok
}

struct EmCursor {
    acc: *mut SiftEntityMonthAccC,
    run_f: *mut *mut c_void,
    mem_pos: u32,
    rem: u64,
    k: EmKeyC,
    cube: MaybeUninit<SiftScopeCubeAccC>,
    dm: SiftEmDayMasksC,
    leaf: *mut SiftScopeLeafAggC,
    in_f: EmFrameInC,
    valid: bool,
}

impl EmCursor {
    fn new(acc: *mut SiftEntityMonthAccC) -> Self {
        Self {
            acc,
            run_f: ptr::null_mut(),
            mem_pos: 0,
            rem: 0,
            k: EmKeyC::default(),
            cube: MaybeUninit::zeroed(),
            dm: SiftEmDayMasksC {
                valid: false,
                day_mask: 0,
                skip_mask: Default::default(),
                meas_day_mask: [0; SIFT_SCOPE_MEAS_CAP as usize],
            },
            leaf: ptr::null_mut(),
            in_f: EmFrameInC {
                buf: ptr::null_mut(),
                pos: 0,
                len: 0,
                cap: 0,
            },
            valid: false,
        }
    }

    unsafe fn close_run(&mut self) {
        if !self.run_f.is_null() {
            // SAFETY: closes run file slot.
            unsafe { sift_f2a_buffile_close_slot(self.run_f) };
        }
        if !self.in_f.buf.is_null() {
            // SAFETY: frees frame buffer.
            unsafe { pfree(self.in_f.buf.cast::<c_void>()) };
            self.in_f = EmFrameInC {
                buf: ptr::null_mut(),
                pos: 0,
                len: 0,
                cap: 0,
            };
        }
    }

    unsafe fn next(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        if self.valid && !self.run_f.is_null() {
            // SAFETY: frees previously decoded cube.
            unsafe { sift_scube_free(self.cube.as_mut_ptr()) };
        }
        self.valid = false;
        if self.rem == 0 {
            // SAFETY: closes exhausted run.
            unsafe { self.close_run() };
            return SiftStatus::Ok;
        }
        self.rem -= 1;
        if self.run_f.is_null() {
            // SAFETY: reads next in-memory slot.
            let ar = unsafe { &mut *self.acc };
            let idx = self.mem_pos;
            self.mem_pos += 1;
            // SAFETY: `idx < ar.n`.
            let slot = unsafe { em_slot_at(ar, idx) };
            // SAFETY: copies key from slot header.
            self.k = unsafe { (*slot.cast::<EmSlotHdrC>()).k };
            // SAFETY: views slot as cube.
            crate::try_status!(unsafe {
                em_slot_to_cube(ar, slot, self.cube.as_mut_ptr(), self.leaf, err)
            });
            // SAFETY: copies day masks from slot.
            unsafe {
                sift_em_dm_from_slot(
                    slot.cast::<EmSlotHdrC>(),
                    em_slot_dmasks(ar, slot),
                    u32::from(ar.shape.nmeas),
                    &mut self.dm,
                );
            }
            self.valid = true;
            return SiftStatus::Ok;
        }
        if self.in_f.pos >= self.in_f.len {
            // SAFETY: reads next frame from run file.
            crate::try_status!(unsafe {
                sift_rs_f2a_em_frame_next((*self.run_f).cast(), &mut self.in_f, err)
            });
        }
        let mut c = WireCurC::from_raw(
            self.in_f.buf.wrapping_add(self.in_f.pos as usize),
            (self.in_f.len - self.in_f.pos) as usize,
        );
        let delta = c.get_var();
        self.k.entity_id = (self.k.entity_id as u64).wrapping_add(delta) as i64;
        self.k.month_id = wire_unzig(c.get_var()) as i32;
        let meta = c.get_var();
        self.k.is_excl = (meta & 1) as u8;
        self.k.part_id = if (meta & 2) != 0 { c.get_var() } else { 0 };
        let dmlen = if (meta & 4) != 0 {
            c.get_var() as u16
        } else {
            0
        };
        let dm_wide = (meta & 8) != 0;
        if c.bad {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "entity_month: truncated spill record",
            );
        }
        self.in_f.pos = ((c.p as usize) - (self.in_f.buf as usize)) as u32;
        let clen = (meta >> 4) as u32;
        if !self.acc.is_null() {
            // SAFETY: `self.acc` is valid.
            if unsafe { (*self.acc).drop_part_id } {
                self.k.part_id = 0;
            }
        }
        if u64::from(self.in_f.pos) + u64::from(clen) + u64::from(dmlen) > u64::from(self.in_f.len)
        {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "entity_month: truncated spill cube",
            );
        }
        let mut ok = false;
        // SAFETY: decodes cube from frame buffer.
        crate::try_status!(unsafe {
            sift_rs_f2a_scube_read_bytes(
                self.in_f.buf.add(self.in_f.pos as usize),
                clen,
                self.cube.as_mut_ptr(),
                true,
                true,
                &mut ok,
                err,
            )
        });
        if !ok {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "entity_month: damaged spill cube",
            );
        }
        self.in_f.pos += clen;
        if dmlen > 0 {
            // SAFETY: decodes day mask from frame buffer.
            let dok = unsafe {
                sift_em_dm_decode(
                    self.in_f.buf.add(self.in_f.pos as usize),
                    u32::from(dmlen),
                    dm_wide,
                    &mut self.dm,
                )
            };
            if !dok {
                // SAFETY: frees decoded cube before returning error.
                unsafe { sift_scube_free(self.cube.as_mut_ptr()) };
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "entity_month: damaged spill day mask",
                );
            }
            self.in_f.pos += u32::from(dmlen);
        } else {
            self.dm = SiftEmDayMasksC {
                valid: false,
                day_mask: 0,
                skip_mask: Default::default(),
                meas_day_mask: [0; SIFT_SCOPE_MEAS_CAP as usize],
            };
        }
        self.valid = true;
        if self.rem == 0 {
            // SAFETY: closes exhausted run.
            unsafe { self.close_run() };
        }
        SiftStatus::Ok
    }
}

fn em_heap_push(heap: &mut Vec<usize>, val: usize, cur: &[EmCursor]) {
    let mut i = heap.len();
    heap.push(val);
    while i > 0 {
        let p = (i - 1) / 2;
        if em_key_cmp(&cur[heap[i]].k, &cur[heap[p]].k) == Ordering::Less {
            heap.swap(i, p);
            i = p;
        } else {
            break;
        }
    }
}

fn em_heap_sift_down(heap: &mut [usize], mut i: usize, cur: &[EmCursor]) {
    let n = heap.len();
    loop {
        let l = 2 * i + 1;
        if l >= n {
            break;
        }
        let r = l + 1;
        let mut best = l;
        if r < n && em_key_cmp(&cur[heap[r]].k, &cur[heap[l]].k) == Ordering::Less {
            best = r;
        }
        if em_key_cmp(&cur[heap[best]].k, &cur[heap[i]].k) == Ordering::Less {
            heap.swap(i, best);
            i = best;
        } else {
            break;
        }
    }
}

pub(super) enum EmSink<'a> {
    Run(&'a mut EmRunWriter),
    Finish(&'a mut EmOutC, u32, *mut u32),
}

pub(super) unsafe fn em_merge(
    a: *mut SiftEntityMonthAccC,
    first: u32,
    sink: &mut EmSink<'_>,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    let nruns = (ar.nruns - first) as usize;
    let has_mem = ar.n > 0;
    let nc = nruns + usize::from(has_mem);
    let mut cur: Vec<EmCursor> = (0..nc).map(|_| EmCursor::new(a)).collect();
    let mut heap: Vec<usize> = Vec::with_capacity(nc);
    let mut mem_leaf = [MaybeUninit::<SiftScopeLeafAggC>::zeroed(); SIFT_SCOPE_MEAS_CAP as usize];

    if has_mem {
        ar.last_valid = false;
        // SAFETY: sorts in-memory slots by key.
        unsafe { sort_slots_by_key(ar) };
    }

    let mut status = SiftStatus::Ok;
    for r in 0..nruns {
        let run = &mut ar.runs[(first as usize) + r];
        // SAFETY: rewinds run file to 0.
        status = unsafe { sift_host_buffile_seek(run.f.cast::<HostBufFile>(), 0, 0, 0, err) };
        if !status.is_ok() {
            status = set_err(err, SiftStatus::ErrInvariant, "entity_month: rewind failed");
            break;
        }
        cur[r].run_f = &mut run.f;
        cur[r].rem = run.n;
        // SAFETY: primes cursor `r`.
        status = unsafe { cur[r].next(err) };
        if !status.is_ok() {
            break;
        }
        if cur[r].valid {
            em_heap_push(&mut heap, r, &cur);
        }
    }
    if status.is_ok() && has_mem {
        let mr = nruns;
        cur[mr].rem = u64::from(ar.n);
        cur[mr].leaf = if ar.shape.nmeas > 0 {
            mem_leaf.as_mut_ptr().cast::<SiftScopeLeafAggC>()
        } else {
            ptr::null_mut()
        };
        // SAFETY: primes memory cursor.
        status = unsafe { cur[mr].next(err) };
        if status.is_ok() && cur[mr].valid {
            em_heap_push(&mut heap, mr, &cur);
        }
    }

    let mut nout = 0u32;
    let mut ok = true;
    while status.is_ok() && ok && !heap.is_empty() {
        let best = cur[heap[0]].k;
        nout = nout.wrapping_add(1);
        if (nout & (EM_CHECK_STRIDE as u32 - 1)) == 0 {
            // SAFETY: checks interrupts.
            status = unsafe { sift_host_check_interrupts(err) };
            if !status.is_ok() {
                break;
            }
        }
        let mut acc = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        // SAFETY: initializes accumulator cube.
        status = unsafe { scube_init_inner(acc.as_mut_ptr(), ar.shape, err) };
        if !status.is_ok() {
            break;
        }
        let mut dm_acc = SiftEmDayMasksC {
            valid: true,
            day_mask: 0,
            skip_mask: Default::default(),
            meas_day_mask: [0; SIFT_SCOPE_MEAS_CAP as usize],
        };
        while !heap.is_empty() && em_key_cmp(&cur[heap[0]].k, &best) == Ordering::Equal {
            let r = heap[0];
            // SAFETY: merges cursor cube and day masks.
            status = unsafe {
                sift_rs_f2a_scube_merge(acc.as_mut_ptr(), cur[r].cube.as_ptr(), ptr::null(), err)
            };
            if !status.is_ok() {
                break;
            }
            // SAFETY: merges day masks.
            unsafe { sift_em_dm_merge(&mut dm_acc, &cur[r].dm) };
            // SAFETY: advances cursor `r`.
            status = unsafe { cur[r].next(err) };
            if !status.is_ok() {
                break;
            }
            if cur[r].valid {
                em_heap_sift_down(&mut heap, 0, &cur);
            } else {
                let last = heap.pop().unwrap_or(0);
                if !heap.is_empty() {
                    heap[0] = last;
                    em_heap_sift_down(&mut heap, 0, &cur);
                }
            }
        }
        if status.is_ok() {
            match sink {
                EmSink::Run(w) => {
                    // SAFETY: writes merged cube to run writer.
                    status = unsafe { w.put(&best, acc.assume_init_ref(), &dm_acc, err) };
                }
                EmSink::Finish(eo, max_entries, abort_flag) => {
                    if eo.n >= *max_entries {
                        if !abort_flag.is_null() {
                            // SAFETY: signals abort to sibling workers.
                            unsafe {
                                (*(*abort_flag).cast::<AtomicU32>()).store(1, AtomicOrd::Relaxed)
                            };
                        }
                        ok = false;
                    } else {
                        // SAFETY: emits merged cube to output section.
                        status = unsafe {
                            sift_rs_f2a_em_out_emit_cube(*eo, &best, acc.as_ptr(), &dm_acc, err)
                        };
                    }
                }
            }
        }
        // SAFETY: frees temporary accumulator cube.
        unsafe { sift_scube_free(acc.as_mut_ptr()) };
    }

    for c in &mut cur {
        if c.valid && !c.run_f.is_null() {
            // SAFETY: frees remaining decoded cube.
            unsafe { sift_scube_free(c.cube.as_mut_ptr()) };
        }
        // SAFETY: closes run file and frees frame buffer.
        unsafe { c.close_run() };
    }
    *ok_out = ok;
    status
}

pub(super) unsafe fn em_write_run(
    a: *mut SiftEntityMonthAccC,
    first: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    // SAFETY: creates run writer.
    let mut w = match unsafe { EmRunWriter::begin(ar.frame_blk, err) } {
        Ok(w) => w,
        Err(st) => return st,
    };
    let status = if first == ar.nruns {
        // SAFETY: fills run directly from sorted slots.
        unsafe { em_fill_slots(ar, &mut w, err) }
    } else {
        // SAFETY: checks failpoint gate.
        let st = unsafe { sift_f2a_em_gate(err) };
        if st.is_ok() {
            let mut ok = true;
            // SAFETY: merges runs `[first..nruns)` + slots into `w`.
            unsafe { em_merge(a, first, &mut EmSink::Run(&mut w), &mut ok, err) }
        } else {
            st
        }
    };
    let status = if status.is_ok() {
        // SAFETY: flushes final frame.
        unsafe { sift_rs_f2a_em_flush_frame(w.run.f.cast(), &mut w.fbuf, err) }
    } else {
        status
    };
    if !status.is_ok() {
        // SAFETY: unwind-closes temp file and frees scratch buffers on error.
        unsafe {
            sift_f2a_buffile_close_unwind_slot(&mut w.run.f);
            w.cleanup_buffers();
        }
        return status;
    }
    // SAFETY: optional SIFT_TESTING debug1 log.
    unsafe { sift_f2a_em_spill_debug_log(w.run.f, w.run.n) };
    if (first as usize) >= EM_MAX_RUNS {
        // SAFETY: closes file on impossible invariant violation.
        unsafe {
            sift_f2a_buffile_close_slot(&mut w.run.f);
            w.cleanup_buffers();
        }
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "entity_month: run table full",
        );
    }
    ar.runs[first as usize] = w.run;
    ar.nruns = first + 1;
    w.run.f = ptr::null_mut();
    // SAFETY: frees scratch buffers.
    unsafe { w.cleanup_buffers() };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_spill`.
///
/// # Safety
/// `a` must be valid.
pub unsafe fn sift_rs_f2a_em_spill(
    a: *mut SiftEntityMonthAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows `a`.
    let ar = unsafe {
        sift_f2a_phase_visit_em(1);
        &mut *a
    };
    if ar.n == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: merges HLL into shared HLL if present.
    unsafe { em_hll_union(ar) };
    // SAFETY: reads `temp_file_limit`.
    let tfl = unsafe { sift_f2a_temp_file_limit() };
    let mut aborted = false;
    // SAFETY: checks abort flag and interrupts.
    crate::try_status!(unsafe { sift_rs_f2a_em_aborted(a, &mut aborted, err) });
    // SAFETY: checks part-local sparsity.
    let sparse_hit =
        tfl == 0 || aborted || em_too_sparse(ar) || unsafe { sift_em_part_local_sparse(a) };
    if sparse_hit {
        let mut collapsed = false;
        if tfl != 0 && !aborted {
            // SAFETY: tries collapsing partitions before dropping.
            crate::try_status!(unsafe { sift_rs_f2a_em_collapse_parts(a, &mut collapsed, err) });
        }
        if collapsed {
            if em_mem_used(ar) <= ar.budget {
                return SiftStatus::Ok;
            }
        } else {
            // SAFETY: drops sparse accumulator.
            unsafe { sift_em_drop(a) };
            return SiftStatus::Ok;
        }
    }

    // SAFETY: switches into `ar.mcxt`.
    let old = unsafe { sift_f2a_mcxt_switch(ar.mcxt) };
    ar.spills += 1;
    let mut count = ar.spills;
    let fan = u64::from(ar.fan_in);
    let first = if (count % fan) == 0 {
        ar.nruns - (ar.fan_in - 1)
    } else {
        ar.nruns
    };
    // SAFETY: writes run from slots (or compacts lowest tier).
    let mut status = unsafe { em_write_run(a, first, err) };
    if status.is_ok() {
        // SAFETY: clears slot dims and resets slot count.
        unsafe { em_release_dims(ar, false) };
        ar.n = 0;
        ar.last_valid = false;
        while (count % (fan * fan)) == 0 {
            // SAFETY: compacts higher tier.
            status = unsafe { em_write_run(a, ar.nruns - ar.fan_in, err) };
            if !status.is_ok() {
                break;
            }
            count /= fan;
        }
        if status.is_ok() && !ar.ht.is_null() {
            // SAFETY: clears hash table.
            unsafe { ptr::write_bytes(ar.ht, 0, ar.ht_cap as usize) };
        }
    }
    // SAFETY: restores memory context.
    unsafe { sift_f2a_mcxt_switch(old) };
    status
}

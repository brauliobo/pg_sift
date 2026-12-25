use super::*;

/// FFI entrypoint for `sift_em_merge_slot`.
///
/// # Safety
/// `a`, `dst_slot`, and `src_slot` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_merge_slot(
    a: *mut SiftEntityMonthAccC,
    dst_slot: *mut c_char,
    src_slot: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    let mut cube = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut leaf = [MaybeUninit::<SiftScopeLeafAggC>::zeroed(); SIFT_SCOPE_MEAS_CAP as usize];
    // SAFETY: views `src_slot` as a cube.
    crate::try_status!(unsafe {
        em_slot_to_cube(
            ar,
            src_slot,
            cube.as_mut_ptr(),
            leaf.as_mut_ptr().cast::<SiftScopeLeafAggC>(),
            err,
        )
    });
    // SAFETY: `cube` was initialized.
    crate::try_status!(unsafe {
        em_slot_add_cube(
            ar,
            dst_slot,
            cube.assume_init_ref(),
            ptr::null(),
            false,
            err,
        )
    });
    // SAFETY: merges slot day masks and releases `src_slot` dims.
    unsafe {
        sift_em_dm_merge_slot(
            dst_slot.cast::<EmSlotHdrC>(),
            em_slot_dmasks(ar, dst_slot),
            src_slot.cast::<EmSlotHdrC>(),
            em_slot_dmasks(ar, src_slot),
            u32::from(ar.shape.nmeas),
        );
        if !ar.slot_dims.is_null() {
            let ds = em_slot_dims(ar, slot_dim_slot(&*src_slot.cast::<EmSlotHdrC>()));
            for i in 0..(ar.ndim_all as usize) {
                sift_sdim_release(ds.add(i));
            }
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_rehash`.
///
/// # Safety
/// `a` must be valid; `cap` must be a power of 2.
pub unsafe extern "C" fn sift_rs_f2a_em_rehash(
    a: *mut SiftEntityMonthAccC,
    cap: u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    let sz = (cap as usize) * size_of::<u32>();
    // SAFETY: frees old hash table and allocates new zeroed table in `ar.mcxt`.
    unsafe {
        pfree(ar.ht.cast::<c_void>());
        ar.ht_cap = cap;
        let old = sift_f2a_mcxt_switch(ar.mcxt);
        ar.ht = if sz > PG_MAX_ALLOC_SIZE {
            palloc_huge(sz, true).cast::<u32>()
        } else {
            palloc_in(ar.mcxt, sz, true).cast::<u32>()
        };
        sift_f2a_mcxt_switch(old);
        let mask = cap - 1;
        for i in 0..ar.n {
            let h = &*em_slot_at(ar, i).cast::<EmSlotHdrC>();
            let mut at = em_hash(&h.k) & mask;
            while *ar.ht.add(at as usize) != 0 {
                at = (at + 1) & mask;
            }
            *ar.ht.add(at as usize) = i + 1;
        }
    }
    SiftStatus::Ok
}

fn em_shape(s: SiftScopeShapeC) -> SiftScopeShapeC {
    SiftScopeShapeC {
        nmeas: s.nmeas,
        ndims: s.ndims,
        nrollups: s.nrollups,
        ndsets: 0,
        minmax: s.minmax,
        dim_bins: s.dim_bins && mm_any(s.bin_meas) && (s.ndims > 0 || s.nrollups > 0),
        float_meas: s.float_meas,
        bin_meas: s.bin_meas,
        rollup: s.rollup,
    }
}

/// FFI entrypoint for `sift_em_begin`.
///
/// # Safety
/// `mcxt` and `out` must be valid; `bin_cut` may be null.
pub unsafe extern "C" fn sift_rs_f2a_em_begin(
    mcxt: *mut HostMemCtx,
    shape: SiftScopeShapeC,
    bin_cut: *const [f64; 2],
    budget: usize,
    nrows: u64,
    out: *mut *mut SiftEntityMonthAccC,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates zeroed `SiftEntityMonthAccC` in `mcxt`.
    let a_ptr = unsafe { palloc_in(mcxt, size_of::<SiftEntityMonthAccC>(), true) }
        .cast::<SiftEntityMonthAccC>();
    // SAFETY: `a_ptr` is freshly allocated.
    let a = unsafe { &mut *a_ptr };
    a.mcxt = mcxt;
    a.shape = em_shape(shape);
    a.ndim_all = u32::from(a.shape.ndims) + u32::from(a.shape.nrollups);
    a.has_cut = !bin_cut.is_null();
    if !a.has_cut {
        a.shape.dim_bins = false;
    } else {
        // SAFETY: `bin_cut` spans `SIFT_SCOPE_MEAS_CAP` pairs of `f64`.
        unsafe {
            ptr::copy_nonoverlapping(
                bin_cut,
                a.bin_cut.as_mut_ptr(),
                SIFT_SCOPE_MEAS_CAP as usize,
            );
        }
    }
    a.max_entries = if nrows == 0 {
        u32::MAX
    } else {
        (nrows / SIFT_ENT_MONTH_MIN_ROWS).min(u64::from(u32::MAX)) as u32
    };
    for m in 0..SIFT_SCOPE_MEAS_CAP {
        let mi = m as usize;
        if m < u32::from(a.shape.nmeas) && mm_test(a.shape.bin_meas, m) {
            a.bin_slot[mi] = a.nbins as i8;
            a.nbins += 1;
        } else {
            a.bin_slot[mi] = -1;
        }
    }
    let dm_n = (usize::from(a.shape.nmeas) + 1) & !1usize;
    a.slot_size = size_of::<EmSlotHdrC>()
        + usize::from(a.shape.nmeas) * size_of::<EmLeafC>()
        + dm_n * size_of::<u32>()
        + usize::from(a.nbins) * 5 * size_of::<u64>();
    // SAFETY: computes configured budget floor via `sift_limit_or`.
    let cfg_b = unsafe { sift_f2a_em_budget_limit(budget) };
    a.budget = cfg_b.max(256 * size_of::<u32>() + em_slot_width(a));
    a.fan_in = (a.budget / (2 * BLCKSZ)).clamp(16, EM_FAN_IN) as u32;
    a.frame_blk = (a.budget / (2 * (a.fan_in as usize))).clamp(BLCKSZ, EM_FRAME_BLK) as u32;
    let mut np = EM_PARTS_MAX as u32;
    while np >= 2 && (np as usize) * EM_PART_MEM * 4 > a.budget {
        np /= 2;
    }
    // SAFETY: reads `temp_file_limit`.
    let tfl = unsafe { sift_f2a_temp_file_limit() };
    a.nparts = if tfl != 0 && np >= 2 { np } else { 0 };
    a.part_bits = a.nparts.max(1).next_power_of_two().trailing_zeros();
    // SAFETY: `out` is valid.
    unsafe { *out = a_ptr };
    SiftStatus::Ok
}

/// C-ABI export for `sift_em_share`.
///
/// # Safety
/// `a` must be valid.
pub unsafe extern "C" fn sift_em_share(a: *mut SiftEntityMonthAccC, flag: *mut u32, hll: *mut u8) {
    // SAFETY: `a` is valid.
    unsafe {
        (*a).abort_flag = flag;
        (*a).shared_hll = hll;
    }
}

/// C-ABI export for `sift_em_set_shard`.
///
/// # Safety
/// `a` may be null or valid.
pub unsafe extern "C" fn sift_em_set_shard(
    a: *mut SiftEntityMonthAccC,
    shard_id: u32,
    shard_n: u32,
) {
    if !a.is_null() {
        // SAFETY: `a` is non-null.
        unsafe {
            (*a).shard_id = shard_id;
            (*a).shard_n = shard_n;
        }
    }
}

/// C-ABI export for `sift_em_set_part`.
///
/// # Safety
/// `a` may be null or valid.
pub unsafe extern "C" fn sift_em_set_part(a: *mut SiftEntityMonthAccC, part_id: u64) {
    if a.is_null() {
        return;
    }
    // SAFETY: `a` is non-null.
    let ar = unsafe { &mut *a };
    if !ar.drop_part_id && ar.cur_part_id != part_id {
        ar.cur_part_id = part_id;
        if part_id != 0 {
            ar.nparts_seen += 1;
        }
    }
}

pub(super) unsafe fn em_close_runs(a: &mut SiftEntityMonthAccC, unwind: bool) {
    for r in 0..(a.nruns as usize) {
        if unwind {
            // SAFETY: unwind-closes run file.
            unsafe { sift_f2a_buffile_close_unwind_slot(&mut a.runs[r].f) };
        } else {
            // SAFETY: closes run file.
            unsafe { sift_f2a_buffile_close_slot(&mut a.runs[r].f) };
        }
    }
    a.nruns = 0;
    a.spills = 0;
}

unsafe fn em_drop_impl(a: *mut SiftEntityMonthAccC, unwind: bool) {
    if a.is_null() {
        return;
    }
    // SAFETY: `a` is non-null.
    let ar = unsafe { &mut *a };
    if ar.sparse {
        return;
    }
    // SAFETY: releases dims, runs, partitions, slots, hash table.
    unsafe {
        em_release_dims(ar, true);
        ar.n = 0;
        ar.last_valid = false;
        em_close_runs(ar, unwind);
        sift_f2a_em_close_parts_mode(a, unwind);
        if !ar.slots.is_null() {
            pfree(ar.slots.cast::<c_void>());
            ar.slots = ptr::null_mut();
            ar.cap = 0;
        }
        if !ar.ht.is_null() {
            pfree(ar.ht.cast::<c_void>());
            ar.ht = ptr::null_mut();
            ar.ht_cap = 0;
        }
        ar.sparse = true;
        if !ar.abort_flag.is_null() {
            (*ar.abort_flag.cast::<AtomicU32>()).store(1, AtomicOrd::Relaxed);
        }
        sift_f2a_em_test_note_sparse_drop();
    }
}

/// C-ABI export for `sift_em_drop`.
///
/// # Safety
/// `a` may be null or valid.
pub unsafe extern "C" fn sift_em_drop(a: *mut SiftEntityMonthAccC) {
    // SAFETY: drops accumulator normally.
    unsafe { em_drop_impl(a, false) };
}

/// C-ABI export for `sift_em_drop_unwind`.
///
/// # Safety
/// `a` may be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_em_drop_unwind(a: *mut SiftEntityMonthAccC) {
    // SAFETY: drops accumulator on unwind.
    unsafe { em_drop_impl(a, true) };
}

#[inline]
fn em_spill_codec() -> u8 {
    // SAFETY: pure availability check.
    if unsafe { sift_host_colz_available(SIFT_CC_ALG_ZSTD) } {
        SIFT_CC_ALG_ZSTD
    } else {
        SIFT_CC_ALG_LZ4
    }
}

/// FFI entrypoint for `sift_em_flush_frame`.
///
/// # Safety
/// `f` and `fbuf` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_flush_frame(
    f: *mut c_void,
    fbuf: *mut StringInfoDataC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `fbuf` is valid.
    let fb = unsafe { &mut *fbuf };
    if fb.len == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: checks interrupts.
    crate::try_status!(unsafe { sift_host_check_interrupts(err) });
    let raw_len = fb.len as usize;
    let mut fh = EmFrameHdr {
        raw_len: raw_len as u32,
        comp_len: 0,
    };
    let codec = em_spill_codec();
    let mut packed = Vec::new();
    let mut body: *const u8 = fb.data.cast::<u8>();
    let mut wlen = raw_len;
    // SAFETY: checks codec availability.
    if unsafe { sift_host_colz_available(codec) } {
        // SAFETY: queries compression bound.
        let cap = unsafe { sift_host_colz_bound(codec, raw_len) };
        packed.resize(cap, 0);
        let mut clen = 0usize;
        crate::try_status!(if codec == SIFT_CC_ALG_ZSTD {
            // SAFETY: compresses with ZSTD level 5.
            unsafe {
                sift_host_zstd_compress(
                    fb.data.cast::<u8>(),
                    raw_len,
                    5,
                    packed.as_mut_ptr(),
                    cap,
                    &mut clen,
                    err,
                )
            }
        } else {
            // SAFETY: compresses with LZ4.
            unsafe {
                sift_host_lz4_compress(
                    fb.data.cast::<u8>(),
                    raw_len,
                    packed.as_mut_ptr(),
                    cap,
                    &mut clen,
                    err,
                )
            }
        });
        if clen > 0 && clen < raw_len {
            fh.comp_len = clen as u32;
            body = packed.as_ptr();
            wlen = clen;
        }
    }
    // SAFETY: writes frame header and payload.
    crate::try_status!(unsafe {
        sift_host_buffile_write(
            f.cast::<HostBufFile>(),
            ptr::from_ref(&fh).cast::<u8>(),
            size_of::<EmFrameHdr>(),
            err,
        )
    });
    // SAFETY: writes frame payload.
    crate::try_status!(unsafe {
        sift_host_buffile_write(f.cast::<HostBufFile>(), body, wlen, err)
    });
    fb.len = 0;
    fb.cursor = 0;
    if !fb.data.is_null() {
        // SAFETY: resets NUL terminator.
        unsafe { *fb.data = 0 };
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_frame_next`.
///
/// # Safety
/// `f` and `in_f` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_frame_next(
    f: *mut c_void,
    in_f: *mut EmFrameInC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks interrupts.
    crate::try_status!(unsafe { sift_host_check_interrupts(err) });
    let mut fh = EmFrameHdr::default();
    // SAFETY: reads frame header.
    crate::try_status!(unsafe {
        sift_host_buffile_read_exact(
            f.cast::<HostBufFile>(),
            ptr::from_mut(&mut fh).cast::<u8>(),
            size_of::<EmFrameHdr>(),
            err,
        )
    });
    // SAFETY: `in_f` is valid.
    let inf = unsafe { &mut *in_f };
    if fh.raw_len > inf.cap {
        inf.cap = fh.raw_len;
        // SAFETY: grows frame buffer.
        inf.buf = unsafe { repalloc_or_alloc(inf.buf.cast::<c_void>(), inf.cap as usize) }
            .cast::<c_char>();
    }
    if fh.comp_len > 0 {
        let mut packed = vec![0u8; fh.comp_len as usize];
        // SAFETY: reads compressed payload.
        crate::try_status!(unsafe {
            sift_host_buffile_read_exact(
                f.cast::<HostBufFile>(),
                packed.as_mut_ptr(),
                fh.comp_len as usize,
                err,
            )
        });
        let codec = em_spill_codec();
        crate::try_status!(if codec == SIFT_CC_ALG_ZSTD {
            // SAFETY: decompresses ZSTD frame.
            unsafe {
                sift_host_zstd_decompress(
                    packed.as_ptr(),
                    fh.comp_len as usize,
                    inf.buf.cast::<u8>(),
                    fh.raw_len as usize,
                    err,
                )
            }
        } else {
            // SAFETY: decompresses LZ4 frame.
            unsafe {
                sift_host_lz4_decompress(
                    packed.as_ptr(),
                    fh.comp_len as usize,
                    inf.buf.cast::<u8>(),
                    fh.raw_len as usize,
                    err,
                )
            }
        } => set_err(
                err,
                SiftStatus::ErrInvariant,
                "entity_month: damaged compressed spill frame",
            ));
    } else {
        // SAFETY: reads uncompressed payload.
        crate::try_status!(unsafe {
            sift_host_buffile_read_exact(
                f.cast::<HostBufFile>(),
                inf.buf.cast::<u8>(),
                fh.raw_len as usize,
                err,
            )
        });
    }
    inf.pos = 0;
    inf.len = fh.raw_len;
    SiftStatus::Ok
}

pub(super) struct EmRunWriter {
    pub(super) run: EmSpillRunC,
    pub(super) prev: u64,
    pub(super) cb: StringInfoDataC,
    pub(super) fbuf: StringInfoDataC,
    pub(super) frame_blk: u32,
}

impl EmRunWriter {
    pub(super) unsafe fn begin(frame_blk: u32, err: *mut SiftErrBuf) -> Result<Self, SiftStatus> {
        let mut f: *mut HostBufFile = ptr::null_mut();
        // SAFETY: creates temp BufFile.
        let st = unsafe { sift_host_buffile_create_temp(false, &mut f, err) };
        if !st.is_ok() {
            return Err(st);
        }
        // SAFETY: allocates StringInfo buffers.
        let cb_d = unsafe { palloc(1024, false) }.cast::<c_char>();
        // SAFETY: allocates frame buffer.
        let fb_d = unsafe { palloc(1024, false) }.cast::<c_char>();
        if !cb_d.is_null() {
            // SAFETY: NUL-terminates `cb_d`.
            unsafe { *cb_d = 0 };
        }
        if !fb_d.is_null() {
            // SAFETY: NUL-terminates `fb_d`.
            unsafe { *fb_d = 0 };
        }
        Ok(Self {
            run: EmSpillRunC {
                f: f.cast::<c_void>(),
                n: 0,
            },
            prev: 0,
            cb: StringInfoDataC {
                data: cb_d,
                len: 0,
                maxlen: 1024,
                cursor: 0,
            },
            fbuf: StringInfoDataC {
                data: fb_d,
                len: 0,
                maxlen: 1024,
                cursor: 0,
            },
            frame_blk,
        })
    }

    pub(super) unsafe fn put(
        &mut self,
        k: &EmKeyC,
        cube: &SiftScopeCubeAccC,
        dm: *const SiftEmDayMasksC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        self.cb.len = 0;
        self.cb.cursor = 0;
        if !self.cb.data.is_null() {
            // SAFETY: resets NUL terminator.
            unsafe { *self.cb.data = 0 };
        }
        // SAFETY: encodes cube into `self.cb`.
        crate::try_status!(unsafe {
            sift_rs_f2a_scube_write(ptr::from_mut(&mut self.cb).cast::<c_void>(), cube, err)
        });
        let clen = self.cb.len as u32;
        let mut dm_tag = 0u8;
        if !dm.is_null() {
            // SAFETY: encodes day masks into `self.cb`.
            crate::try_status!(unsafe {
                sift_rs_f2a_em_dm_encode(
                    dm,
                    u32::from(cube.shape.nmeas),
                    ptr::from_mut(&mut self.cb).cast::<c_void>(),
                    &mut dm_tag,
                    err,
                )
            });
        }
        let dm_bytes = ((self.cb.len as u32) - clen) as u16;
        let rec_len = 24u32 + (self.cb.len as u32);
        if self.fbuf.len > 0 && (self.fbuf.len as u32) + rec_len > self.frame_blk {
            // SAFETY: flushes full frame.
            crate::try_status!(unsafe {
                sift_rs_f2a_em_flush_frame(self.run.f, &mut self.fbuf, err)
            });
        }
        let mut hdr = Vec::with_capacity(40);
        put_var(&mut hdr, (k.entity_id as u64).wrapping_sub(self.prev));
        put_var(&mut hdr, wire_zig(i64::from(k.month_id)));
        let dm_wide = dm_tag == SIFT_EM_DM_WIDE_LEN;
        let meta = (u64::from(clen) << 4)
            | if dm_wide { 8 } else { 0 }
            | if dm_bytes != 0 { 4 } else { 0 }
            | if k.part_id != 0 { 2 } else { 0 }
            | u64::from(k.is_excl & 1);
        put_var(&mut hdr, meta);
        if k.part_id != 0 {
            put_var(&mut hdr, k.part_id);
        }
        if dm_bytes != 0 {
            put_var(&mut hdr, u64::from(dm_bytes));
        }
        self.prev = k.entity_id as u64;
        // SAFETY: appends record header and cube bytes to `self.fbuf`.
        crate::try_status!(unsafe {
            si_append(ptr::from_mut(&mut self.fbuf).cast::<c_void>(), &hdr, err)
        });
        // SAFETY: `self.cb.data` spans `self.cb.len` bytes.
        let body =
            unsafe { core::slice::from_raw_parts(self.cb.data.cast::<u8>(), self.cb.len as usize) };
        // SAFETY: appends serialized cube + day masks.
        let st = unsafe { si_append(ptr::from_mut(&mut self.fbuf).cast::<c_void>(), body, err) };
        if st.is_ok() {
            self.run.n += 1;
        }
        st
    }

    pub(super) unsafe fn cleanup_buffers(&mut self) {
        // SAFETY: frees temporary buffers.
        unsafe {
            pfree(self.fbuf.data.cast::<c_void>());
            pfree(self.cb.data.cast::<c_void>());
        }
        self.fbuf.data = ptr::null_mut();
        self.cb.data = ptr::null_mut();
    }
}

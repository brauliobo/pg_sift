//! Split submodule of `l0_ffi::slab`.

use super::*;

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_slab_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_read(
    p_0: *mut c_void,
    p_1: u64,
    p_2: u32,
    p_3: *mut c_void,
    p_4: *const c_void,
    p_5: *mut c_void,
    p_6: *mut *mut u32,
    p_7: *mut c_int,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, false, |out, eb| {
            sift_r3_l0_slab_read_full(
                p_0,
                p_1,
                p_2,
                p_3,
                p_4,
                p_5,
                0,
                core::ptr::null(),
                p_6,
                p_7,
                out,
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_slab_read_cols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_read_cols(
    p_0: *mut c_void,
    p_1: u64,
    p_2: u32,
    p_3: *mut c_void,
    p_4: *const c_void,
    p_5: *mut c_void,
    p_6: *const bool,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, false, |out, eb| {
            sift_r3_l0_slab_read_full(
                p_0,
                p_1,
                p_2,
                p_3,
                p_4,
                p_5,
                0,
                p_6,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                out,
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_slab_read_tid`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_read_tid(
    p_0: *mut c_void,
    p_1: u64,
    p_2: u32,
    p_3: *mut c_void,
    p_4: *const c_void,
    p_5: *mut c_void,
    p_6: u64,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, false, |out, eb| {
            sift_r3_l0_slab_read_full(
                p_0,
                p_1,
                p_2,
                p_3,
                p_4,
                p_5,
                p_6,
                core::ptr::null(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                out,
                eb,
            )
        })
    }
}

pub unsafe extern "C" fn sift_r3_l0_slab_read_full(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    rb: *mut c_void,
    spec: *const c_void,
    snap: *mut c_void,
    tid: u64,
    want_cols: *const bool,
    pages: *mut *mut u32,
    npages: *mut c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let first = BufGuard::read_share(rel, head)?;
        // SAFETY: `first.page_ptr()` is a valid pinned 8 KiB page.
        let is_dir = unsafe { sift_l0_page_is_dir(first.page_ptr()) };
        let href = sift_f2_l0::l0_wire::slab_page_is_href(first.page());

        if href {
            drop(first);
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: delegates heap-ref slab read to Rust `sift_r3_l0_href_read`.
            let st = unsafe {
                sift_r3_l0_href_read(
                    rel, part_id, head, rb, snap, want_cols, pages, npages, &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        } else if is_dir {
            drop(first);
            // SAFETY: `rb` is a valid `CRowBuf`.
            let start_n = unsafe { (*rb.cast::<CRowBuf>()).n };
            let mut d = DirDecodeCtx {
                rel,
                rb: rb.cast::<CRowBuf>(),
                spec,
                want: want_cols,
                tid,
                start_n,
                pages: Vec::new(),
                collect_pages: !pages.is_null(),
                err: None,
            };
            let mut hbuf = [0u64; 80];
            // SAFETY: initializes `SiftHrefIo` buffer.
            unsafe { sift_r3_l0h_href_io_init(hbuf.as_mut_ptr().cast(), rel, part_id as u32) };
            // SAFETY: `SiftHrefIo.io` sits at offset 552.
            let io_ptr = unsafe { hbuf.as_ptr().cast::<u8>().add(552).cast::<CL0PageIO>() };
            let v = CL0ScanVisitor {
                batch: Some(dd_batch_cb),
                refs: None,
                dels: None,
                page: Some(dd_page_cb),
                after_page: None,
                slab: None,
                stop: Some(dd_stop_cb),
                ctx: (&raw mut d).cast(),
            };
            l0_scan_impl(io_ptr, head, &v, true)?;
            if let Some(e) = d.err {
                return Err(e);
            }
            if !pages.is_null() {
                let pbuf = scope_alloc(d.pages.len().max(1) * 4, false)?.cast::<u32>();
                // SAFETY: copies collected block numbers into `scope_alloc` buffer.
                unsafe {
                    opt_slice_mut(pbuf, d.pages.len()).copy_from_slice(&d.pages);
                    *pages = pbuf;
                }
            }
            // SAFETY: `npages` is null-checked before writing.
            unsafe { write_opt(npages, d.pages.len() as c_int) };
        } else {
            // SAFETY: `rb` is a valid `CRowBuf`.
            let start_n = unsafe { (*rb.cast::<CRowBuf>()).n };
            let mut page_vec = Vec::new();
            walk_slab_chain_checked(rel, part_id as u32, head, first, |blk, bg| {
                let info = inspect_slab_page(bg.page(), blk, part_id as u32, true)?;
                let found =
                    visit_page_batches(rel, blk, bg, info.used, info.hdr.nbatches, |bptr| {
                        crate::guard::host_try(|eb| {
                            // SAFETY: decodes batch via Rust `sift_rs_l0_decode_batch_cols`.
                            unsafe {
                                sift_rs_l0_decode_batch_cols(
                                    rel, rb, spec, bptr, tid, want_cols, eb,
                                )
                            }
                        })?;
                        // SAFETY: checks `rb.n > start_n`.
                        Ok(tid != 0 && unsafe { (*rb.cast::<CRowBuf>()).n } > start_n)
                    })?;
                page_vec.push(blk);
                Ok(if found {
                    INVALID_BLOCK_NUMBER
                } else {
                    info.hdr.link_blk
                })
            })?;
            if !pages.is_null() {
                let pbuf = scope_alloc(page_vec.len().max(1) * 4, false)?.cast::<u32>();
                // SAFETY: copies collected block numbers into `scope_alloc` buffer.
                unsafe {
                    opt_slice_mut(pbuf, page_vec.len()).copy_from_slice(&page_vec);
                    *pages = pbuf;
                }
            }
            // SAFETY: `npages` is null-checked before writing.
            unsafe { write_opt(npages, page_vec.len() as c_int) };
        }
        // SAFETY: `out` is null-checked before writing.
        unsafe { write_opt(out, href) };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_slab_write_part`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_write_part(
    p_0: *mut c_void,
    p_1: u64,
    p_2: *const c_void,
    p_3: *mut c_void,
    p_4: *mut CPartDesc,
    p_5: *const CPartAdmission,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, false, |out, eb| {
            sift_r3_l0_slab_write_part(p_0, p_1, p_2, p_3, p_4, p_5, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_l0_slab_write_part(
    rel: *mut c_void,
    part_id: u64,
    spec: *const c_void,
    rb_ptr: *mut c_void,
    d: *mut CPartDesc,
    admission: *const CPartAdmission,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `rb_ptr` is a valid `CRowBuf`.
        let rb = unsafe { &*rb_ptr.cast::<CRowBuf>() };
        let tier = if rb.n >= SIFT_L0_TO_L1_DIRECT_ROWS {
            SIFT_TIER_WARM_L1
        } else {
            SIFT_TIER_HOT_L0
        };
        let mut ok = true;
        let mut eb = SiftErrBuf::zeroed();
        if rb.n == 0 {
            // SAFETY: `d` is writable.
            unsafe { (*d).header_blk = INVALID_BLOCK_NUMBER };
            if !admission.is_null() {
                let mut acc = false;
                // SAFETY: calls Rust `sift_r3_part_admission_accept`.
                let st = unsafe {
                    sift_r3_part_admission_accept(rel, admission.cast(), 0, &mut acc, &mut eb)
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                if !acc {
                    ok = false;
                }
            }
        } else {
            // SAFETY: `spec` is `SiftPartSpec`, first `c_int` field is `ncols`.
            let ncols = unsafe { *spec.cast::<c_int>() }.max(1) as usize;
            let cols = scope_alloc(
                ncols * core::mem::size_of::<crate::f2d_storage_ffi::abi::CColIn>(),
                false,
            )?;
            let res: Result<(), SiftError> = (|| {
                // SAFETY: sorts, clusters, builds `SiftRows`, writes part via Rust `rowbuf_ffi` + `granule_part_ffi`.
                let _ = unsafe { sift_rowbuf_sort(rb_ptr.cast(), spec.cast()) };
                let mut moved = false;
                // SAFETY: calls Rust `sift_r3_rowbuf_cluster_ex`.
                let st2 = unsafe {
                    sift_r3_rowbuf_cluster_ex(
                        rb_ptr.cast(),
                        spec.cast(),
                        tier,
                        ptr::null_mut(),
                        ptr::null(),
                        true,
                        ptr::null_mut(),
                        &mut moved,
                        &mut eb,
                    )
                };
                if st2 != SiftStatus::Ok {
                    return Err(err_from_buf(st2, &eb));
                }
                // SAFETY: builds `CRows` view via Rust `sift_rowbuf_rows`.
                let mut rows = unsafe { sift_rowbuf_rows(rb_ptr.cast(), cols.cast(), spec.cast()) };
                rows.admission = admission.cast();
                let pgen = if admission.is_null() {
                    let mut g = 0u64;
                    // SAFETY: allocates 1 part generation under `SIFT_HOST_TRY`.
                    let stg = unsafe { sift_r3_pf_manifest_new_gen_try(rel, &mut g, &mut eb) };
                    if stg != SiftStatus::Ok {
                        return Err(err_from_buf(stg, &eb));
                    }
                    g
                } else {
                    0
                };
                let level = if tier == SIFT_TIER_WARM_L1 {
                    1u16
                } else {
                    0u16
                };
                // SAFETY: writes part via Rust `sift_r3_part_write_rows`.
                let st4 = unsafe {
                    sift_r3_part_write_rows(
                        rel,
                        part_id as u32,
                        pgen,
                        level,
                        tier,
                        (&raw const rows).cast(),
                        ptr::null_mut(),
                        d,
                        &mut eb,
                    )
                };
                if st4 != SiftStatus::Ok {
                    return Err(err_from_buf(st4, &eb));
                }
                // SAFETY: reads `d.header_blk`.
                if unsafe { (*d).header_blk } == INVALID_BLOCK_NUMBER {
                    ok = false;
                } else if tier == SIFT_TIER_WARM_L1 {
                    // SAFETY: notes direct L1 stat event.
                    unsafe { sift_r3_l0c_note_direct_l1() };
                }
                Ok(())
            })();
            // SAFETY: frees `cols` allocated by `scope_alloc`.
            unsafe { scope_free(cols) };
            res?;
        }
        if ok && rb.dropped_refs {
            // SAFETY: emits standby snapshot conflict record under `SIFT_HOST_TRY`.
            let st = unsafe { sift_r3_l0c_slab_dropped_refs_conflict_try(rel, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        // SAFETY: `out` is null-checked before writing.
        unsafe { write_opt(out, ok) };
        Ok(())
    })
}

struct EncodedBatchesGuard {
    sbufs: *mut c_void,
    recs: *mut *const c_char,
    lens: *mut u32,
    nrecs: c_int,
}

impl Drop for EncodedBatchesGuard {
    fn drop(&mut self) {
        if !self.sbufs.is_null() {
            // SAFETY: frees encoded `StringInfo` array allocated by `sift_r3_l0c_encode_batches_try`.
            unsafe { sift_r3_l0c_free_batches(self.sbufs, self.nrecs) };
        }
        // SAFETY: frees auxiliary pointer/len arrays.
        unsafe {
            scope_free(self.recs.cast());
            scope_free(self.lens.cast());
        }
    }
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_l0_slab_append`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_append(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    rows: *const c_void,
    spec: *const c_void,
    bounds: *const CL0Bounds,
    committed: *mut bool,
) -> c_int {
    let mut c = if !committed.is_null() {
        unsafe { *committed }
    } else {
        false
    };
    let c_ptr = if !committed.is_null() {
        &mut c as *mut bool
    } else {
        ptr::null_mut()
    };
    let res = unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, 0, |out, eb| {
            let st = sift_r3_l0_slab_append(
                rel, part_id, key_lo, key_hi, rows, spec, bounds, c_ptr, out, eb,
            );
            if !committed.is_null() {
                *committed = c;
            }
            st
        })
    };
    res
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_l0_slab_append(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    rows: *const c_void,
    spec: *const c_void,
    bounds: *const CL0Bounds,
    committed: *mut bool,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut recs: *mut *const c_char = ptr::null_mut();
        let mut lens: *mut u32 = ptr::null_mut();
        let mut sbufs: *mut c_void = ptr::null_mut();
        let mut nrecs: c_int = 0;
        let mut ok = false;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: encodes batches into PG `StringInfo` array under `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_r3_l0c_encode_batches_try(
                rows, &mut recs, &mut lens, &mut sbufs, &mut nrecs, &mut ok, &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let _guard = EncodedBatchesGuard {
            sbufs,
            recs,
            lens,
            nrecs,
        };
        let mut res = SIFT_L0_NO_ROOM;
        if ok {
            // SAFETY: `lens` holds `nrecs` encoded batch lengths.
            let len_slice = unsafe { crate::guard::opt_slice(lens, nrecs.max(0) as usize) };
            let too_big = len_slice.iter().any(|&l| (l as usize) > SIFT_L0_SLAB_ROOM);
            if !too_big {
                let hot_ok = nrecs == 1 && (len_slice[0] as usize) <= SIFT_L0_GC_MAX_BYTES;
                let mut entry_buf = [0u64; 32];
                let mut tv_buf = [0u64; 40];
                let mut chain = SlabChainInfo {
                    tail: INVALID_BLOCK_NUMBER,
                    pages: 0,
                    rows: 0,
                    sealed: false,
                    reverse: true,
                    live: false,
                };
                let mut ready = false;
                while !ready {
                    // SAFETY: checks PG query cancel/interrupts.
                    let st_i = unsafe { sift_host_check_interrupts(&mut eb) };
                    if st_i != SiftStatus::Ok {
                        return Err(err_from_buf(st_i, &eb));
                    }
                    let hot = if hot_ok {
                        let mut applied = 0u32;
                        let mut h = SIFT_L0_NOT_HOT;
                        // SAFETY: `recs` holds 1 valid `SiftL0BatchHeader *`.
                        let st_h = unsafe {
                            sift_r3_l0_hot_batches(
                                rel,
                                part_id,
                                key_lo,
                                key_hi,
                                recs.cast(),
                                1,
                                bounds,
                                &mut applied,
                                committed,
                                &mut h,
                                &mut eb,
                            )
                        };
                        if st_h != SiftStatus::Ok {
                            return Err(err_from_buf(st_h, &eb));
                        }
                        h
                    } else {
                        SIFT_L0_NOT_HOT
                    };
                    if let Some(mapped) = hot_result_to_append(hot) {
                        res = mapped;
                        ready = true;
                        break;
                    }
                    let mut busy = false;
                    // SAFETY: checks lock contention via Rust `sift_r3_l0_lock_busy`.
                    let st_b = unsafe { sift_r3_l0_lock_busy(rel, part_id, &mut busy, &mut eb) };
                    if st_b != SiftStatus::Ok {
                        return Err(err_from_buf(st_b, &eb));
                    }
                    let mut locked = false;
                    // SAFETY: acquires partition range lock via Rust `sift_r3_l0_lock_range`.
                    let st_l = unsafe {
                        sift_r3_l0_lock_range(
                            rel,
                            part_id,
                            key_lo,
                            key_hi,
                            entry_buf.as_mut_ptr().cast(),
                            &mut locked,
                            &mut eb,
                        )
                    };
                    if st_l != SiftStatus::Ok {
                        return Err(err_from_buf(st_l, &eb));
                    }
                    if !locked {
                        res = SIFT_L0_MOVED;
                        ready = true;
                        break;
                    }
                    if hot_ok {
                        let mut rt: c_int = 0;
                        // SAFETY: settles hot route under partition lock.
                        let st_s = unsafe {
                            sift_r3_l0_settle(
                                rel,
                                part_id,
                                key_lo,
                                entry_buf.as_ptr().cast(),
                                false,
                                busy,
                                &mut rt,
                                &mut eb,
                            )
                        };
                        if st_s != SiftStatus::Ok {
                            // SAFETY: releases partition lock before returning error.
                            unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
                            return Err(err_from_buf(st_s, &eb));
                        }
                        if rt == SIFT_L0_HOT {
                            // SAFETY: releases partition lock before retrying hot path.
                            unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
                            continue;
                        }
                        if rt == SIFT_L0_REFUSED {
                            // SAFETY: releases partition lock on refusal.
                            unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
                            res = SIFT_L0_NO_ROOM;
                            ready = true;
                            break;
                        }
                    }
                    let mut l0_head = INVALID_BLOCK_NUMBER;
                    let mut tail_bounds = CL0Bounds::default();
                    // SAFETY: reads partition tail under partition lock.
                    let st_t = unsafe {
                        sift_r3_l0_part_tail_read_try(
                            rel,
                            entry_buf.as_ptr().cast(),
                            &mut l0_head,
                            &mut tail_bounds,
                            tv_buf.as_mut_ptr().cast(),
                            &mut eb,
                        )
                    };
                    if st_t != SiftStatus::Ok {
                        // SAFETY: releases partition lock before returning error.
                        unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
                        return Err(err_from_buf(st_t, &eb));
                    }
                    if l0_head != INVALID_BLOCK_NUMBER {
                        let mut is_dir = false;
                        // SAFETY: checks if head is a shard directory.
                        let st_d = unsafe {
                            sift_r3_l0_slab_is_dir(rel, part_id, l0_head, &mut is_dir, &mut eb)
                        };
                        if st_d != SiftStatus::Ok {
                            // SAFETY: releases partition lock before returning error.
                            unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
                            return Err(err_from_buf(st_d, &eb));
                        }
                        if is_dir {
                            // SAFETY: releases partition lock when directory exists.
                            unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
                            res = SIFT_L0_NO_ROOM;
                            ready = true;
                            break;
                        }
                    }
                    let c = match chain_to_append_impl(rel, part_id, l0_head) {
                        Ok(c) => c,
                        Err(e) => {
                            // SAFETY: releases partition lock on error.
                            unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
                            return Err(e);
                        }
                    };
                    let (mut mp, mut fr) = (0u32, 0u32);
                    // SAFETY: computes effective slab limits.
                    unsafe { sift_l0_slab_eff_limits(&mut mp, &mut fr) };
                    if !c.live && slab_chain_has_room(c.sealed, c.pages, nrecs, mp) {
                        chain = c;
                        break;
                    }
                    // SAFETY: releases partition lock before flushing full chain.
                    unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
                    if l0_head == INVALID_BLOCK_NUMBER {
                        res = SIFT_L0_NO_ROOM;
                        ready = true;
                        break;
                    }
                    let mut flushed = false;
                    // SAFETY: flushes full slab chain via Rust `sift_r3_l0_slab_flush_at`.
                    let st_f = unsafe {
                        sift_r3_l0_slab_flush_at(
                            rel,
                            part_id,
                            key_lo,
                            spec,
                            l0_head,
                            &mut flushed,
                            &mut eb,
                        )
                    };
                    if st_f != SiftStatus::Ok {
                        return Err(err_from_buf(st_f, &eb));
                    }
                }
                if !ready {
                    let first = chain.tail == INVALID_BLOCK_NUMBER;
                    // SAFETY: writes batches + commits tail under partition lock and `SIFT_HOST_TRY`.
                    let st_w = unsafe {
                        sift_r3_l0c_slab_commit_batches_try(
                            rel,
                            part_id,
                            key_lo,
                            entry_buf.as_ptr().cast(),
                            tv_buf.as_mut_ptr().cast(),
                            recs,
                            lens,
                            nrecs,
                            bounds,
                            &mut chain.tail,
                            &mut chain.pages,
                            &mut chain.rows,
                            &mut chain.sealed,
                            chain.reverse,
                            committed,
                            &mut eb,
                        )
                    };
                    // SAFETY: releases partition lock unconditionally after commit/error.
                    unsafe { sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE) };
                    if st_w != SiftStatus::Ok {
                        return Err(err_from_buf(st_w, &eb));
                    }
                    // SAFETY: queries `l0_slab_flush_rows` limit.
                    let lim = unsafe {
                        sift_host_limit_get(
                            c"l0_slab_flush_rows".as_ptr(),
                            i64::from(WIRE_FLUSH_ROWS),
                        )
                    } as u32;
                    let wd = slab_watchdog_due(chain.rows, chain.pages, chain.sealed, lim);
                    if first || wd {
                        // SAFETY: requests async flush via Rust `sift_r3_l0_slab_request_flush_ex`.
                        let st_r = unsafe {
                            sift_r3_l0_slab_request_flush_ex(rel, part_id, key_lo, wd, &mut eb)
                        };
                        if st_r != SiftStatus::Ok {
                            return Err(err_from_buf(st_r, &eb));
                        }
                    }
                    res = SIFT_L0_APPENDED;
                }
            }
        }
        // SAFETY: `out` is null-checked before writing.
        unsafe { write_opt(out, res) };
        Ok(())
    })
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_l0_slab_append_deleting`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_append_deleting(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    rows: *const c_void,
    bounds: *const CL0Bounds,
    dels: *const c_void,
    ndel: c_int,
    committed: *mut bool,
) -> c_int {
    let mut c = if !committed.is_null() {
        unsafe { *committed }
    } else {
        false
    };
    let c_ptr = if !committed.is_null() {
        &mut c as *mut bool
    } else {
        ptr::null_mut()
    };
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, 0, |out, eb| {
            let st = sift_r3_l0_slab_append_deleting(
                rel, part_id, key_lo, key_hi, rows, bounds, dels, ndel, c_ptr, out, eb,
            );
            if !committed.is_null() {
                *committed = c;
            }
            st
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_l0_slab_append_deleting(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    rows: *const c_void,
    bounds: *const CL0Bounds,
    dels: *const c_void,
    ndel: c_int,
    committed: *mut bool,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_l0c_slab_append_del_try(
                    rel, part_id, key_lo, key_hi, rows, bounds, dels, ndel, committed, out, eb,
                )
            }
        })
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_l0_slab_publish(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    spec: *const c_void,
    rb: *mut c_void,
    pages: *const u32,
    npages: c_int,
    started: *const u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_l0c_slab_publish_try(
                    rel, part_id, key_lo, spec, rb, pages, npages, started, out, eb,
                )
            }
        })
    })
}

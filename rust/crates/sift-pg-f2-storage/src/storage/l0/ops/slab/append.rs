//! Split submodule of `l0_ffi::slab`.

use super::*;
use sift_pg_base::host_result;

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_slab_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_read(
    p_0: *mut sift_abi::HostRel,
    p_1: u64,
    p_2: u32,
    p_3: *mut sift_abi::HostRowBuf,
    p_4: *const sift_pg_base::abi::CSiftPartSpec,
    p_5: *mut sift_abi::HostSnap,
    p_6: *mut *mut u32,
    p_7: *mut c_int,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, false, |out, eb| {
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
    p_0: *mut sift_abi::HostRel,
    p_1: u64,
    p_2: u32,
    p_3: *mut sift_abi::HostRowBuf,
    p_4: *const sift_pg_base::abi::CSiftPartSpec,
    p_5: *mut sift_abi::HostSnap,
    p_6: *const bool,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, false, |out, eb| {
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

pub unsafe extern "C" fn sift_r3_l0_slab_read_full(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    head: u32,
    rb: *mut sift_abi::HostRowBuf,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    snap: *mut sift_abi::HostSnap,
    tid: u64,
    want_cols: *const bool,
    pages: *mut *mut u32,
    npages: *mut c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let first = BufGuard::read_share(rel, head)?;
            let is_dir = sift_l0_page_is_dir(first.page_ptr());
            let href = sift_f2_l0::l0_wire::slab_page_is_href(first.page());

            if href {
                drop(first);

                sift_r3_l0_href_read(
                    rel,
                    part_id,
                    head,
                    rb.cast(),
                    snap,
                    want_cols,
                    pages,
                    npages,
                )?;
            } else if is_dir {
                drop(first);
                let start_n = (*rb.cast::<CRowBuf>()).n;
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
                sift_r3_l0h_href_io_init(hbuf.as_mut_ptr().cast(), rel, part_id as u32);
                let io_ptr = hbuf.as_ptr().byte_add(552).cast::<CL0PageIO>();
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

                    opt_slice_mut(pbuf, d.pages.len()).copy_from_slice(&d.pages);
                    *pages = pbuf;
                }
                write_opt(npages, d.pages.len() as c_int);
            } else {
                let start_n = (*rb.cast::<CRowBuf>()).n;
                let mut page_vec = Vec::new();
                walk_slab_chain_checked(rel, part_id as u32, head, first, |blk, bg| {
                    let info = inspect_slab_page(bg.page(), blk, part_id as u32, true)?;
                    let found =
                        visit_page_batches(rel, blk, bg, info.used, info.hdr.nbatches, |bptr| {
                            sift_rs_l0_decode_batch_cols(
                                rel,
                                rb.cast(),
                                spec,
                                bptr,
                                tid,
                                want_cols,
                            )?;
                            Ok(tid != 0 && (*rb.cast::<CRowBuf>()).n > start_n)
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

                    opt_slice_mut(pbuf, page_vec.len()).copy_from_slice(&page_vec);
                    *pages = pbuf;
                }
                write_opt(npages, page_vec.len() as c_int);
            }
            write_opt(out, href);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

pub unsafe fn sift_r3_l0_slab_write_part(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    rb_ptr: *mut c_void,
    d: *mut CPartDesc,
    admission: *const CPartAdmission,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let rb = &*rb_ptr.cast::<CRowBuf>();
        let tier = if rb.n >= SIFT_L0_TO_L1_DIRECT_ROWS {
            SIFT_TIER_WARM_L1
        } else {
            SIFT_TIER_HOT_L0
        };
        let mut ok = true;
        let mut eb = SiftErrBuf::zeroed();
        if rb.n == 0 {
            (*d).header_blk = INVALID_BLOCK_NUMBER;
            if !admission.is_null() {
                let mut acc = false;
                sift_r3_part_admission_accept(rel, admission, 0, &mut acc)?;
                if !acc {
                    ok = false;
                }
            }
        } else {
            let ncols = (*spec.cast::<c_int>()).max(1) as usize;
            let cols = scope_alloc(
                ncols * core::mem::size_of::<crate::f2::storage::abi::base::CColIn>(),
                false,
            )?;
            let res: Result<(), SiftError> = (|| {
                let _ = sift_rowbuf_sort(rb_ptr.cast(), spec.cast());
                let mut moved = false;

                sift_r3_rowbuf_cluster_ex(
                    rb_ptr.cast(),
                    spec.cast(),
                    tier,
                    ptr::null_mut(),
                    ptr::null(),
                    true,
                    ptr::null_mut(),
                    &mut moved,
                )?;
                let mut rows = sift_rowbuf_rows(rb_ptr.cast(), cols.cast(), spec.cast());
                rows.admission = admission.cast();
                let pgen = if admission.is_null() {
                    let mut g = 0u64;
                    let stg = sift_r3_pf_manifest_new_gen_try(rel, &mut g, &mut eb);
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

                sift_r3_part_write_rows(
                    rel,
                    part_id as u32,
                    pgen,
                    level,
                    tier,
                    (&raw const rows).cast(),
                    ptr::null_mut(),
                    d,
                )?;
                if (*d).header_blk == INVALID_BLOCK_NUMBER {
                    ok = false;
                } else if tier == SIFT_TIER_WARM_L1 {
                    sift_r3_l0c_note_direct_l1();
                }
                Ok(())
            })();
            scope_free(cols);
            res?;
        }
        if ok && rb.dropped_refs {
            let st = sift_r3_l0c_slab_dropped_refs_conflict_try(rel, &mut eb);
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        write_opt(out, ok);
        Ok(())
    }
}

struct EncodedBatchesGuard {
    sbufs: *mut c_void,
    recs: *mut *const c_char,
    lens: *mut u32,
    nrecs: c_int,
}

impl Drop for EncodedBatchesGuard {
    fn drop(&mut self) {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
        unsafe {
            if !self.sbufs.is_null() {
                sift_r3_l0c_free_batches(self.sbufs, self.nrecs);
            }

            scope_free(self.recs);
            scope_free(self.lens);
        }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0_slab_append(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    rows: *const sift_abi::HostRowBuf,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    bounds: &CL0Bounds,
    committed: &mut bool,
    out: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut recs: *mut *const c_char = ptr::null_mut();
        let mut lens = ptr::null_mut();
        let mut sbufs = ptr::null_mut();
        let mut nrecs: c_int = 0;
        let mut ok = false;
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_r3_l0c_encode_batches_try(
            rows.cast(),
            &mut recs,
            &mut lens,
            &mut sbufs,
            &mut nrecs,
            &mut ok,
            &mut eb,
        );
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
            let len_slice = crate::guard::opt_slice(lens, nrecs.max(0) as usize);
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
                    let st_i = sift_host_check_interrupts(&mut eb);
                    if st_i != SiftStatus::Ok {
                        return Err(err_from_buf(st_i, &eb));
                    }
                    let hot = if hot_ok {
                        let mut applied = 0u32;
                        let mut h = SIFT_L0_NOT_HOT;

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
                        )?;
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
                    sift_r3_l0_lock_busy(rel, part_id, &mut busy)?;
                    let mut locked = false;

                    sift_r3_l0_lock_range(
                        rel,
                        part_id,
                        key_lo,
                        key_hi,
                        entry_buf.as_mut_ptr().cast(),
                        &mut locked,
                    )?;
                    if !locked {
                        res = SIFT_L0_MOVED;
                        ready = true;
                        break;
                    }
                    if hot_ok {
                        let mut rt: c_int = 0;
                        let st_s = sift_r3_l0_settle(
                            rel,
                            part_id,
                            key_lo,
                            entry_buf.as_ptr().cast(),
                            false,
                            busy,
                            &mut rt,
                            &mut eb,
                        );
                        if st_s != SiftStatus::Ok {
                            sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE);
                            return Err(err_from_buf(st_s, &eb));
                        }
                        if rt == SIFT_L0_HOT {
                            sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE);
                            continue;
                        }
                        if rt == SIFT_L0_REFUSED {
                            sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE);
                            res = SIFT_L0_NO_ROOM;
                            ready = true;
                            break;
                        }
                    }
                    let mut l0_head = INVALID_BLOCK_NUMBER;
                    let mut tail_bounds = CL0Bounds::default();
                    let st_t = sift_r3_l0_part_tail_read_try(
                        rel,
                        entry_buf.as_ptr().cast(),
                        &mut l0_head,
                        &mut tail_bounds,
                        tv_buf.as_mut_ptr().cast(),
                        &mut eb,
                    );
                    if st_t != SiftStatus::Ok {
                        sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE);
                        return Err(err_from_buf(st_t, &eb));
                    }
                    if l0_head != INVALID_BLOCK_NUMBER {
                        let mut is_dir = false;
                        let st_d = crate::guard::run_ffi(&mut eb, || {
                            sift_r3_l0_slab_is_dir(rel, part_id, l0_head, &mut is_dir)
                        });
                        if st_d != SiftStatus::Ok {
                            sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE);
                            return Err(err_from_buf(st_d, &eb));
                        }
                        if is_dir {
                            sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE);
                            res = SIFT_L0_NO_ROOM;
                            ready = true;
                            break;
                        }
                    }
                    let c = match chain_to_append_impl(rel, part_id, l0_head) {
                        Ok(c) => c,
                        Err(e) => {
                            sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE);
                            return Err(e);
                        }
                    };
                    let (mut mp, mut fr) = (0u32, 0u32);
                    sift_l0_slab_eff_limits(&mut mp, &mut fr);
                    if !c.live && slab_chain_has_room(c.sealed, c.pages, nrecs, mp) {
                        chain = c;
                        break;
                    }
                    sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE);
                    if l0_head == INVALID_BLOCK_NUMBER {
                        res = SIFT_L0_NO_ROOM;
                        ready = true;
                        break;
                    }
                    let mut flushed = false;

                    sift_r3_l0_slab_flush_at(rel, part_id, key_lo, spec, l0_head, &mut flushed)?;
                }
                if !ready {
                    let first = chain.tail == INVALID_BLOCK_NUMBER;
                    let st_w = sift_r3_l0c_slab_commit_batches_try(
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
                    );
                    sift_r3_l0_part_lock_release(rel, part_id, PART_LOCK_CHANGE);
                    if st_w != SiftStatus::Ok {
                        return Err(err_from_buf(st_w, &eb));
                    }
                    let lim = sift_host_limit_get(
                        c"l0_slab_flush_rows".as_ptr(),
                        i64::from(WIRE_FLUSH_ROWS),
                    ) as u32;
                    let wd = slab_watchdog_due(chain.rows, chain.pages, chain.sealed, lim);
                    if first || wd {
                        sift_r3_l0_slab_request_flush_ex(rel, part_id, key_lo, wd)?;
                    }
                    res = SIFT_L0_APPENDED;
                }
            }
        }
        write_opt(out, res);
        Ok(())
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0_slab_append_deleting(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    rows: *const sift_abi::HostRowBuf,
    bounds: *const CL0Bounds,
    dels: *const c_void,
    ndel: c_int,
    committed: &mut bool,
    out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_r3_l0c_slab_append_del_try(
            rel,
            part_id,
            key_lo,
            key_hi,
            rows.cast(),
            bounds,
            dels,
            ndel,
            committed,
            out,
        )
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0_slab_publish(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    rb: *mut c_void,
    pages: *const u32,
    npages: c_int,
    started: *const u64,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        host_result!(sift_r3_l0c_slab_publish_try(
            rel, part_id, key_lo, spec, rb, pages, npages, started, out
        ))
    }
}

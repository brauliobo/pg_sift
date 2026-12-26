//! Split submodule of `format_exports`.

use super::*;

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_in_memory(
    rel: *mut c_void,
    pin_ptr: *const CPartIn,
    d_out: *mut CPartDesc,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pin = unsafe { &*pin_ptr };
        let nsec = pin.nsections as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut secs: Vec<CSecInput> = (0..nsec).map(|i| unsafe { *pin.sections.add(i) }).collect();
        secs.sort_by_key(|s| s.tag);
        let mut dir = vec![CSecDirEntry::default(); nsec];
        let fixed = core::mem::size_of::<CPartHeaderData>() as u32
            + (nsec as u32) * core::mem::size_of::<CSecDirEntry>() as u32;
        let mut inline_bytes = 0u32;
        for i in 0..nsec {
            if secs[i].fill.is_some() || (i > 0 && secs[i].tag == secs[i - 1].tag) {
                return Err(invalid_err(
                    "sift: a part in memory takes its sections as they are, once each",
                ));
            }
            secs[i].inline_in_header = true;
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_part_secdir_init(&mut dir[i], &secs[i]) };
            dir[i].off = (fixed + inline_bytes) as u64;
            inline_bytes += maxalign_u64(secs[i].len) as u32;
        }
        let hdr_ver = part_write_version_impl(rel, pin.fmt21_flags)?;
        let total = (fixed + inline_bytes) as usize;
        let image = scope_alloc(total.max(1), true)?.cast::<c_char>();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let h = unsafe { &mut *image.cast::<CPartHeaderData>() };
        init_part_hdr(
            h,
            pin,
            hdr_ver,
            nsec as c_int,
            0,
            0,
            0,
            INVALID_BLOCK_NUMBER,
            inline_bytes,
            true,
        );
        if inline_bytes == 0 {
            h.inline_meta_off = 0;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            if nsec > 0 {
                ptr::copy_nonoverlapping(
                    dir.as_ptr().cast::<u8>(),
                    image.add(h.secdir_off as usize).cast::<u8>(),
                    nsec * core::mem::size_of::<CSecDirEntry>(),
                );
            }
            for i in 0..nsec {
                if secs[i].len > 0 {
                    ptr::copy_nonoverlapping(
                        secs[i].data.cast::<u8>(),
                        image.add(dir[i].off as usize).cast::<u8>(),
                        secs[i].len as usize,
                    );
                }
            }
            *d_out = sift_part_build_desc(
                pin,
                INVALID_BLOCK_NUMBER,
                total as u64,
                hdr_ver,
                pin.fmt21_flags,
                ptr::null(),
                ptr::null(),
                0,
                false,
            );
            *out = parse_part_impl(
                rel,
                image,
                total as u32,
                INVALID_BLOCK_NUMBER,
                pin.part_gen,
                pin.part_id,
                false,
            )?;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_part_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_open(
    p_0: *mut c_void,
    p_1: u32,
    p_2: u64,
    p_3: u32,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_r3_part_open(p_0, p_1, p_2, p_3, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_part_open(
    rel: *mut c_void,
    header_blk: u32,
    part_gen: u64,
    _part_id: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = open_at_impl(rel, header_blk, part_gen, -1)? };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_open_desc(
    rel: *mut c_void,
    d: *const CPartDesc,
    _part_id: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pgen = unsafe { *pd_part_gen_mut(d.cast_mut()) };
        if (pd_ext_flags(d) & SIFT_PART_EXT_REMOTE) != 0 {
            let mut img = ptr::null_mut();
            let mut len = 0u32;
            let mut remote = ptr::null_mut();
            let mut rpid = 0u32;
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_pf_tier_host_open_try(
                    rel,
                    d,
                    &mut img,
                    &mut len,
                    &mut remote,
                    &mut rpid,
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            let p = parse_part_impl(rel, img, len, INVALID_BLOCK_NUMBER, pgen, rpid, true)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *part_remote_mut(p) = remote;
                *out = p;
            }
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let hblk = unsafe { *pd_header_blk_mut(d.cast_mut()) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let flags = unsafe { *pd_flags_mut(d.cast_mut()) } as u32;
        let hint = if (flags & SIFT_PART_FLAG_PACKED_SLOT) != 0 {
            ((flags >> SIFT_PART_PACK_SLOT_SHIFT) & 0xF) as c_int
        } else {
            -1
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = open_at_impl(rel, hblk, pgen, hint)? };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_move_tail_guarded(
    rel: *mut c_void,
    part: *const c_void,
    cut: u32,
    to: *const CExtent,
    nto: c_int,
    guard: *mut c_void,
    out: *mut CPartMove,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let n = part_total_extents(part) as c_int;
        let nextlist = part_nextlist_pages(part);
        let ext = scope_alloc(
            ((2 * n + nto + 1) as usize) * core::mem::size_of::<CExtent>(),
            false,
        )?
        .cast::<CExtent>();
        let freed = scope_alloc(
            ((n + nextlist + 2) as usize) * core::mem::size_of::<CExtent>(),
            false,
        )?
        .cast::<CExtent>();
        let mut nfreed: c_int = 0;
        let mut next: c_int = 0;

        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let holdoff = unsafe { sift_r3_pf_holdoff_count() };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let cx = unsafe { sift_r3_mcxt_current() };
        let mut eb = SiftErrBuf::zeroed();
        let mut bw = ptr::null_mut();
        let mut run = ptr::null_mut();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_pf_bulk_open_try(rel, to, nto, false, false, &mut bw, &mut run, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }

        let copy_res = (|| -> Result<(), SiftError> {
            let mut at: c_int = 0;
            let mut used = 0u32;
            let pexts = part_extents(part);
            let pgen = part_part_gen(part);
            let pid = part_part_id(part);
            for i in 0..n as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let e = unsafe { *pexts.add(i) };
                let end = (e.start as u64) + (e.nblocks as u64);
                let moved_from = e.start.max(cut);
                if e.start < cut {
                    add_piece(
                        ext,
                        &mut next,
                        e.start,
                        (end.min(cut as u64) - e.start as u64) as u32,
                    );
                }
                if end <= cut as u64 {
                    continue;
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *freed.add(nfreed as usize) = CExtent {
                        start: moved_from,
                        nblocks: (end - moved_from as u64) as u32,
                    };
                }
                nfreed += 1;
                let mut from = moved_from;
                while (from as u64) < end {
                    if at >= nto {
                        return Err(corrupt_err(format!(
                            "index \"{}\": the blocks reserved for the move of part {pgen} hold fewer pages than the stream has above block {cut}",
                            relname_str(rel)
                        )));
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let t = unsafe { *to.add(at as usize) };
                    let take = (end - from as u64).min((t.nblocks - used) as u64) as u32;
                    for b in 0..take {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let rc = unsafe {
                            sift_r3_pf_copy_stream_page_try(
                                rel,
                                bw,
                                pgen,
                                pid,
                                from + b,
                                t.start + used + b,
                                &mut eb,
                            )
                        };
                        if rc != SiftStatus::Ok {
                            return Err(err_from_buf(rc, &eb));
                        }
                    }
                    add_piece(ext, &mut next, t.start + used, take);
                    from += take;
                    used += take;
                    if used == t.nblocks {
                        at += 1;
                        used = 0;
                    }
                }
            }
            if at != nto {
                return Err(corrupt_err(format!(
                    "index \"{}\": the blocks reserved for the move of part {} hold more pages than the stream has above block {cut}",
                    relname_str(rel),
                    part_part_gen(part)
                )));
            }
            // SAFETY: finishes bulk writer and triggers point hook when buffered.
            unsafe {
                crate::f2::storage::part::base::format::bulk_finish_with_point(
                    bw,
                    run,
                    c"sift-part-move-buffered",
                )?;
            }
            Ok(())
        })();
        if let Err(e) = copy_res {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_mcxt_switch(cx);
                sift_r3_pf_bulk_abort(bw, run, holdoff);
                scope_free(ext.cast());
            }
            return Err(e);
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { crate::c_host::sift_host_free(bw) };

        // Write moved header page.
        let mut page_img = [0u64; BLCKSZ / 8];
        let page = page_img.as_mut_ptr().cast::<c_char>();
        let rc =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_pf_blk_copy_try(rel, part_header_blk(part), page, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let pdata = unsafe { sift_r3_pf_page_data(page) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let h = unsafe { &mut *pdata.cast::<CPartHeaderData>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sdir = unsafe { pdata.add(h.secdir_off as usize).cast::<CSecDirEntry>() };
        let fixed = h.extents_off;
        let old_meta = h.inline_meta_off;
        let ninline = (((SIFT_PAGE_PAYLOAD as u32) - fixed - h.inline_meta_len)
            / core::mem::size_of::<CExtent>() as u32)
            .min(next as u32);
        let meta = if h.inline_meta_len > 0 {
            fixed + ninline * core::mem::size_of::<CExtent>() as u32
        } else {
            0
        };
        if h.inline_meta_len > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy(
                    pdata.add(old_meta as usize),
                    pdata.add(meta as usize),
                    h.inline_meta_len as usize,
                );
                for i in 0..h.nsec as usize {
                    let s = &mut *sdir.add(i);
                    if (s.flags & SIFT_SEC_FLAG_INLINE) != 0 {
                        s.off = s.off - old_meta as u64 + meta as u64;
                    }
                }
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(
                ext.cast::<u8>(),
                pdata.add(fixed as usize).cast::<u8>(),
                (ninline as usize) * core::mem::size_of::<CExtent>(),
            );
        }
        let mut extlist = INVALID_BLOCK_NUMBER;
        if (ninline as c_int) < next {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_pf_extlist_write_try(
                    rel,
                    h.part_gen,
                    h.part_id,
                    ext.add(ninline as usize),
                    next - ninline as c_int,
                    guard,
                    &mut extlist,
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        h.total_extents = next as u32;
        h.ninline_extents = ninline;
        h.extlist_blk = extlist;
        h.inline_meta_off = meta;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_pf_page_set_used(
                page,
                fixed + ninline * core::mem::size_of::<CExtent>() as u32 + h.inline_meta_len,
            );
            sift_r3_pf_page_seal(page);
        }
        let mut hdr_blk = INVALID_BLOCK_NUMBER;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_pf_fsm_alloc_meta_try(rel, guard, &mut hdr_blk, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_pf_write_moved_hdr_page_try(rel, hdr_blk, page, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }

        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *freed.add(nfreed as usize) = CExtent {
                start: part_header_blk(part),
                nblocks: 1,
            };
            nfreed += 1;
            let ep = part_extlist_pages(part);
            for i in 0..nextlist as usize {
                *freed.add(nfreed as usize) = CExtent {
                    start: *ep.add(i),
                    nblocks: 1,
                };
                nfreed += 1;
            }
        }
        let mut mv = CPartMove {
            header_blk: hdr_blk,
            freed,
            nfreed,
            ..CPartMove::default()
        };
        if guard.is_null() {
            let mut list_pages = ptr::null_mut();
            let mut nlist: c_int = 0;
            if extlist != INVALID_BLOCK_NUMBER {
                let mut dummy = ptr::null_mut();
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_pf_extlist_read_try(
                        rel,
                        extlist,
                        part_part_gen(part),
                        part_part_id(part),
                        next - ninline as c_int,
                        &mut list_pages,
                        &mut nlist,
                        &mut dummy,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { scope_free(dummy.cast()) };
            }
            let made = scope_alloc(
                ((1 + nlist + nto) as usize) * core::mem::size_of::<CExtent>(),
                false,
            )?
            .cast::<CExtent>();
            let mut nnew: c_int = 0;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *made.add(nnew as usize) = CExtent {
                    start: hdr_blk,
                    nblocks: 1,
                };
                nnew += 1;
                for i in 0..nlist as usize {
                    *made.add(nnew as usize) = CExtent {
                        start: *list_pages.add(i),
                        nblocks: 1,
                    };
                    nnew += 1;
                }
                for i in 0..nto as usize {
                    *made.add(nnew as usize) = *to.add(i);
                    nnew += 1;
                }
            }
            mv.made = made;
            mv.nmade = nnew;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            scope_free(ext.cast());
            *out = mv;
        }
        Ok(())
    })
}

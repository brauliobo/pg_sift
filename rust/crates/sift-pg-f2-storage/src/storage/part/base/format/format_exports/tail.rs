use super::*;
pub unsafe fn sift_r3_part_in_memory(
    rel: *mut sift_abi::HostRel,
    pin: &CPartIn,
    d_out: *mut CPartDesc,
    out: *mut *mut sift_pg_col::host::types::CSiftPart,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nsec = pin.nsections as usize;
        let mut secs: Vec<CSecInput> = (0..nsec).map(|i| *pin.sections.add(i)).collect();
        sift_host::sort::sort_by_key(&mut secs[..], |s| s.tag);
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
            sift_part_secdir_init(&mut dir[i], &secs[i]);
            dir[i].off = (fixed + inline_bytes) as u64;
            inline_bytes += maxalign_u64(secs[i].len) as u32;
        }
        let hdr_ver = part_write_version_impl(rel, pin.fmt21_flags)?;
        let total = (fixed + inline_bytes) as usize;
        let image = scope_alloc(total.max(1), true)?.cast::<c_char>();
        let h = &mut *image.cast::<CPartHeaderData>();
        init_part_hdr(crate::storage::part::base::format::InitPartHdrArgs {
            h,
            pin,
            version: hdr_ver,
            nsec: nsec as i32,
            stream_bytes: 0,
            ninline: 0,
            total_extents: 0,
            extlist: INVALID_BLOCK_NUMBER,
            inline_bytes,
            inline_stream: true,
        });
        if inline_bytes == 0 {
            h.inline_meta_off = 0;
        }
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
        *d_out = sift_part_build_desc(SiftPartBuildDescArgs {
            pin,
            header_blk: INVALID_BLOCK_NUMBER,
            nbytes: total as u64,
            hdr_version: hdr_ver,
            fmt21_flags: pin.fmt21_flags,
            tid_bounds: ptr::null(),
            exc_data: ptr::null(),
            exc_len: 0,
            has_exc: false,
        });
        *out = parse_part_impl(
            rel,
            image,
            total as u32,
            INVALID_BLOCK_NUMBER,
            pin.part_gen,
            pin.part_id,
            false,
        )?;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_part_open(
    p_0: *mut sift_abi::HostRel,
    p_1: u32,
    p_2: u64,
    p_3: u32,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_r3_part_open(p_0, p_1, p_2, p_3, out, eb)
        })
    }
}
pub unsafe fn sift_r3_part_open(
    rel: *mut sift_abi::HostRel,
    header_blk: u32,
    part_gen: u64,
    _part_id: u32,
    out: *mut *mut sift_pg_col::host::types::CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            *out = open_at_impl(rel, header_blk, part_gen, -1)?;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_r3_part_open_desc(
    rel: *mut sift_abi::HostRel,
    d: *const CPartDesc,
    _part_id: u32,
    out: *mut *mut sift_pg_col::host::types::CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let pgen = *pd_part_gen_mut(d.cast_mut());
            if (pd_ext_flags(d) & SIFT_PART_EXT_REMOTE) != 0 {
                let (mut img, mut len, mut remote) = (ptr::null_mut(), 0u32, ptr::null_mut());
                let mut rpid = 0u32;
                let mut eb = SiftErrBuf::default();
                let rc = sift_r3_pf_tier_host_open_try(
                    rel,
                    d,
                    &mut img,
                    &mut len,
                    &mut remote,
                    &mut rpid,
                    &mut eb,
                );
                sift_pg_base::pg::error::check_status(rc, &eb)?;
                let p = parse_part_impl(rel, img, len, INVALID_BLOCK_NUMBER, pgen, rpid, true)?;
                *part_remote_mut(p) = remote;
                *out = p;
                return Ok(());
            }
            let hblk = *pd_header_blk_mut(d.cast_mut());
            let flags = (*pd_flags_mut(d.cast_mut())) as u32;
            let hint = if (flags & SIFT_PART_FLAG_PACKED_SLOT) != 0 {
                ((flags >> SIFT_PART_PACK_SLOT_SHIFT) & 0xF) as i32
            } else {
                -1
            };
            *out = open_at_impl(rel, hblk, pgen, hint)?;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_r3_part_move_tail_guarded(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    cut: u32,
    to: *const CExtent,
    nto: c_int,
    guard: *mut sift_abi::HostBuildGuard,
    out: *mut CPartMove,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = part_total_extents(part) as i32;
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
        let holdoff = sift_r3_pf_holdoff_count();
        let cx = sift_r3_mcxt_current();
        let mut eb = SiftErrBuf::default();
        let mut bw = ptr::null_mut();
        let mut run = ptr::null_mut();
        let rc = sift_r3_pf_bulk_open_try(SiftR3PfBulkOpenTryArgs {
            rel,
            ext: to,
            next: nto,
            pre_ext: false,
            bulk_tail: false,
            bw_out: &mut bw,
            run_out: &mut run,
            err: &mut eb,
        });
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        let copy_res = (|| -> Result<(), SiftError> {
            let mut at: c_int = 0;
            let mut used = 0u32;
            let pexts = part_extents(part);
            let pgen = part_part_gen(part);
            let pid = part_part_id(part);
            for &e in sift_pg_base::guard::opt_slice(pexts, n as usize) {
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
                *freed.add(nfreed as usize) = CExtent {
                    start: moved_from,
                    nblocks: (end - moved_from as u64) as u32,
                };
                nfreed += 1;
                let mut from = moved_from;
                while (from as u64) < end {
                    if at >= nto {
                        return Err(corrupt_err(format!(
                            "index \"{}\": the blocks reserved for the move of part {pgen} hold fewer pages than the stream has above block {cut}",
                            relname_str(rel)
                        )));
                    }
                    let t = *to.add(at as usize);
                    let take = (end - from as u64).min((t.nblocks - used) as u64) as u32;
                    for b in 0..take {
                        let rc = sift_r3_pf_copy_stream_page_try(
                            rel,
                            bw,
                            pgen,
                            pid,
                            from + b,
                            t.start + used + b,
                            &mut eb,
                        );
                        sift_pg_base::pg::error::check_status(rc, &eb)?;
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
            crate::f2::storage::part::base::format::bulk_finish_with_point(
                bw,
                run,
                c"sift-part-move-buffered",
            )?;
            Ok(())
        })();
        if let Err(e) = copy_res {
            sift_r3_mcxt_switch(cx);
            sift_r3_pf_bulk_abort(bw, run, holdoff);
            scope_free(ext);
            return Err(e);
        }
        crate::c::sift_host_free(bw);
        let mut page_img = [0u64; BLCKSZ / 8];
        let page = page_img.as_mut_ptr().cast::<c_char>();
        let rc = sift_r3_pf_blk_copy_try(rel, part_header_blk(part), page, &mut eb);
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        let pdata = sift_r3_pf_page_data(page);
        let h = &mut *pdata.cast::<CPartHeaderData>();
        let sdir = pdata.add(h.secdir_off as usize).cast::<CSecDirEntry>();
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
        ptr::copy_nonoverlapping(
            ext.cast::<u8>(),
            pdata.add(fixed as usize).cast::<u8>(),
            (ninline as usize) * core::mem::size_of::<CExtent>(),
        );
        let mut extlist = INVALID_BLOCK_NUMBER;
        if (ninline as i32) < next {
            let rc = sift_r3_pf_extlist_write_try(SiftR3PfExtlistWriteTryArgs {
                rel,
                part_gen: h.part_gen,
                part_id: h.part_id,
                ext: ext.add(ninline as usize),
                n: next - ninline as i32,
                guard,
                out: &mut extlist,
                err: &mut eb,
            });
            sift_pg_base::pg::error::check_status(rc, &eb)?;
        }
        h.total_extents = next as u32;
        h.ninline_extents = ninline;
        h.extlist_blk = extlist;
        h.inline_meta_off = meta;
        sift_r3_pf_page_set_used(
            page,
            fixed + ninline * core::mem::size_of::<CExtent>() as u32 + h.inline_meta_len,
        );
        sift_r3_pf_page_seal(page);
        let mut hdr_blk = INVALID_BLOCK_NUMBER;
        let rc = sift_r3_pf_fsm_alloc_meta_try(rel, guard, &mut hdr_blk, &mut eb);
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        let rc = sift_r3_pf_write_moved_hdr_page_try(rel, hdr_blk, page, &mut eb);
        sift_pg_base::pg::error::check_status(rc, &eb)?;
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
                let rc = sift_r3_pf_extlist_read_try(SiftR3PfExtlistReadTryArgs {
                    rel,
                    blk: extlist,
                    part_gen: part_part_gen(part),
                    part_id: part_part_id(part),
                    n: next - ninline as i32,
                    pages_out: &mut list_pages,
                    npages_out: &mut nlist,
                    out: &mut dummy,
                    err: &mut eb,
                });
                sift_pg_base::pg::error::check_status(rc, &eb)?;
                scope_free(dummy);
            }
            let made = scope_alloc(
                ((1 + nlist + nto) as usize) * core::mem::size_of::<CExtent>(),
                false,
            )?
            .cast::<CExtent>();
            let mut nnew: c_int = 0;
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
            mv.made = made;
            mv.nmade = nnew;
        }
        scope_free(ext);
        *out = mv;
        Ok(())
    }
}

//! Split submodule of `wide_write`.

use super::*;

#[allow(clippy::too_many_arguments)]
pub(crate) fn wide_write_impl(
    rel: *mut c_void,
    pin: &mut CPartIn,
    secs: *mut CSecInput,
    dir: *mut CSecDirEntry,
    nsec: &mut c_int,
    inline_bytes: &mut u32,
    stream_bytes: u64,
    chunk: u64,
    ext_out: &mut *mut CExtent,
    next_out: &mut c_int,
    taken_out: &mut c_int,
    extlist_out: &mut u32,
    ninline_out: &mut u32,
    meta_out: &mut CWideMeta,
) -> Result<bool, SiftError> {
    let (_, gdir_sec) = find_sec_in(secs, *nsec, SEC_GRANULE_DIR)
        .ok_or_else(|| corrupt_err("Wide write: missing SEC_GRANULE_DIR"))?;
    let (gran_idx, gran_sec) = find_sec_in(secs, *nsec, SEC_GRANULES)
        .ok_or_else(|| corrupt_err("Wide write: missing SEC_GRANULES"))?;
    let gdir = gdir_sec.data.cast::<CGranuleDesc>();
    let nstreams = pin.ncols as u32 + 1;
    let ng = pin.ngranules;
    // SAFETY: reads `SIFT_BUDGET_MAINT_MEM` (= 2) budget slice via `sift_host_mem_budget_bytes`.
    let budget = unsafe { crate::c_host::sift_host_mem_budget_bytes(2, 1, 8) };
    let mut spool = WideSpool {
        file: ptr::null_mut(),
        mem: Vec::new(),
        mem_limit: SIFT_WIDE_MEM_SPOOL_BYTES.min(budget),
    };
    let mut eb = SiftErrBuf::zeroed();
    if stream_bytes > SIFT_WIDE_MEM_SPOOL_BYTES as u64
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        && unsafe { sift_r3_pf_temp_file_limit() } != 0
    {
        // SAFETY: `sift_host_buffile_create_temp` runs under `SIFT_HOST_TRY`.
        let rc = unsafe {
            crate::c_host::sift_host_buffile_create_temp(
                false,
                (&raw mut spool.file).cast(),
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let comp_cap = ((SIFT_WIDE_BLOCK_SIZE as usize) + 1024).max(unsafe {
        crate::c_host::sift_host_colz_bound(SIFT_CC_ALG_LZ4, SIFT_WIDE_BLOCK_SIZE as usize)
    });
    let mut comp_buf = vec![0u8; comp_cap];
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let holdoff = unsafe { sift_r3_pf_holdoff_count() };
    let mut bw: *mut c_void = ptr::null_mut();
    let mut run: *mut c_void = ptr::null_mut();

    let res = (|| -> Result<bool, SiftError> {
        let mut hdr_w = WideStreamWriter::new(SIFT_WIDE_STREAM_HDR);
        let mut col_w: Vec<WideStreamWriter> = (0..nstreams).map(WideStreamWriter::new).collect();
        let mut nongran: Vec<CWideNonGranSeg> = Vec::new();
        let mut gidx: Vec<CWideGranIdx> = Vec::with_capacity(ng as usize);
        let mut chunks: Vec<CWideChunkLoc> = Vec::new();
        let mut marks: Vec<CWideAdaptiveMark> = Vec::new();

        // Pass 1a: stream non-granule sections into hdr_w
        let mut fbuf: Vec<u8> = Vec::new();
        for i in 0..(*nsec as usize) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let s = unsafe { *secs.add(i) };
            if s.inline_in_header || i == gran_idx || s.len == 0 {
                continue;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let d = unsafe { &mut *dir.add(i) };
            nongran.push(CWideNonGranSeg {
                virt_off: d.off,
                len: s.len,
                hdr_raw_off: hdr_w.raw_bytes,
            });
            if let Some(fill) = s.fill {
                if fbuf.is_empty() {
                    fbuf.resize(SIFT_WIDE_BLOCK_SIZE as usize, 0);
                }
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let mut scrc = unsafe { sift_r3_pf_crc_init() };
                let mut off = 0u64;
                while off < s.len {
                    let take = (s.len - off).min(SIFT_WIDE_BLOCK_SIZE as u64) as usize;
                    crate::guard::host_try(|eb| {
                        // SAFETY: fills `take` bytes into `fbuf`.
                        unsafe {
                            sift_r3_pf_call_fill_try(
                                fill,
                                s.fill_arg,
                                off,
                                take as u64,
                                fbuf.as_mut_ptr().cast(),
                                eb,
                            )
                        }
                    })?;
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    scrc = unsafe { sift_r3_pf_crc_comp(scrc, fbuf.as_ptr().cast(), take) };
                    hdr_w.append(&mut spool, &mut comp_buf, &fbuf[..take], false)?;
                    off += take as u64;
                }
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let fin = unsafe { sift_r3_pf_crc_fin(scrc) };
                d.crc32c = if (s.flags & SIFT_SEC_FLAG_NO_CRC) != 0 {
                    0
                } else {
                    fin
                };
            } else {
                let bytes =
                    // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
                    unsafe { core::slice::from_raw_parts(s.data.cast::<u8>(), s.len as usize) };
                hdr_w.append(&mut spool, &mut comp_buf, bytes, false)?;
            }
        }
        nongran.sort_by_key(|x| x.virt_off);

        // Pass 1b: stream granules into hdr_w + per-column streams
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let mut gran_crc = unsafe { sift_r3_pf_crc_init() };
        let mut gbuf: Vec<u8> = Vec::new();
        let mut cum_bytes = 0u64;
        let mut mark_bytes = 0u64;
        let mut row_cursor = 0u64;
        let mut mark_first_g = 0u32;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let gran_sec_off = unsafe { (*dir.add(gran_idx)).off };

        for g in 0..ng {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_host_check_interrupts(&mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let gd = unsafe { gdir.add(g as usize) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let doff = unsafe { *gd.cast::<u64>() };
            let dlen = gd_data_len(gd);
            let rec: &[u8] = if let Some(fill) = gran_sec.fill {
                if gbuf.len() < dlen as usize {
                    gbuf.resize(dlen as usize, 0);
                }
                crate::guard::host_try(|eb| {
                    // SAFETY: fills granule bytes into `gbuf`.
                    unsafe {
                        sift_r3_pf_call_fill_try(
                            fill,
                            gran_sec.fill_arg,
                            doff,
                            dlen as u64,
                            gbuf.as_mut_ptr().cast(),
                            eb,
                        )
                    }
                })?;
                if (gran_sec.flags & SIFT_SEC_FLAG_NO_CRC) == 0 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    gran_crc = unsafe {
                        sift_r3_pf_crc_comp(gran_crc, gbuf.as_ptr().cast(), dlen as usize)
                    };
                }
                &gbuf[..dlen as usize]
            } else {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    core::slice::from_raw_parts(
                        gran_sec.data.cast::<u8>().add(doff as usize),
                        dlen as usize,
                    )
                }
            };
            let nchunks = u16::from_ne_bytes([rec[6], rec[7]]) as u32;
            let hdr_len = 16 + nchunks * 16;
            if hdr_len > dlen || nchunks > nstreams {
                return Err(corrupt_err(format!(
                    "Wide write: granule {g} header invalid ({hdr_len} > {dlen})."
                )));
            }
            let g_chunk_base = chunks.len() as u32;
            gidx.push(CWideGranIdx {
                virt_off: gran_sec_off + doff,
                hdr_raw_off: hdr_w.raw_bytes,
                data_len: dlen,
                hdr_len,
                chunk_base: g_chunk_base,
                nchunks_stored: 0,
            });
            hdr_w.append(&mut spool, &mut comp_buf, &rec[..hdr_len as usize], false)?;
            let mut g_stored = 0u32;
            for c in 0..nchunks {
                let cr = 16 + (c as usize) * 16;
                let coff = u32::from_ne_bytes([rec[cr], rec[cr + 1], rec[cr + 2], rec[cr + 3]]);
                let clen = u32::from_ne_bytes([rec[cr + 4], rec[cr + 5], rec[cr + 6], rec[cr + 7]]);
                let cflags = u16::from_ne_bytes([rec[cr + 10], rec[cr + 11]]);
                if clen == 0 {
                    continue;
                }
                if (coff as u64) + (clen as u64) > dlen as u64 {
                    return Err(corrupt_err(format!(
                        "Wide write: granule {g} chunk {c} out of bounds."
                    )));
                }
                chunks.push(CWideChunkLoc {
                    virt_off: coff,
                    len: clen,
                    raw_off: col_w[c as usize].raw_bytes,
                    stream_id: c as u16,
                    pad: 0,
                    pad2: 0,
                });
                col_w[c as usize].append(
                    &mut spool,
                    &mut comp_buf,
                    &rec[coff as usize..(coff + clen) as usize],
                    (cflags & SIFT_CHUNK_COMPRESSED) != 0,
                )?;
                g_stored += 1;
            }
            chunks[g_chunk_base as usize..(g_chunk_base + g_stored) as usize]
                .sort_by_key(|x| x.virt_off);
            gidx[g as usize].nchunks_stored = g_stored;
            cum_bytes += dlen as u64;
            mark_bytes += dlen as u64;
            if mark_bytes >= SIFT_WIDE_DEFAULT_GRANULE_BYTES as u64 || g + 1 == ng {
                marks.push(CWideAdaptiveMark {
                    row_start: row_cursor,
                    cum_bytes,
                    first_granule: mark_first_g,
                    ngranules: (g - mark_first_g) + 1,
                });
                mark_first_g = g + 1;
                mark_bytes = 0;
            }
            row_cursor += gd_nrows(gd) as u64;
        }
        if gran_sec.fill.is_some() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let fin = unsafe { sift_r3_pf_crc_fin(gran_crc) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                (*dir.add(gran_idx)).crc32c = if (gran_sec.flags & SIFT_SEC_FLAG_NO_CRC) != 0 {
                    0
                } else {
                    fin
                };
            }
        }
        drop(gbuf);

        // Finalize stream headers & compute exact contiguous physical layout
        let mut shdrs = vec![CWideStreamHdr::default(); nstreams as usize + 1];
        let mut slocs = vec![CWideStreamLoc::default(); nstreams as usize + 1];
        let mut phys_cursor = 0u64;
        let (hlen, hh) = hdr_w.finalize(&mut spool, &mut comp_buf)?;
        shdrs[0] = hh;
        slocs[0] = CWideStreamLoc {
            phys_off: phys_cursor,
            phys_len: hlen,
        };
        phys_cursor += hlen;
        for c in 0..nstreams as usize {
            let (clen, ch) = col_w[c].finalize(&mut spool, &mut comp_buf)?;
            shdrs[c + 1] = ch;
            slocs[c + 1] = CWideStreamLoc {
                phys_off: phys_cursor,
                phys_len: clen,
            };
            phys_cursor += clen;
        }
        let idx_phys_off = phys_cursor;
        let idx_phys_len = core::mem::size_of::<CWideIdxHdr>() as u64
            + (slocs.len() as u64) * core::mem::size_of::<CWideStreamLoc>() as u64
            + (nongran.len() as u64) * core::mem::size_of::<CWideNonGranSeg>() as u64
            + (gidx.len() as u64) * core::mem::size_of::<CWideGranIdx>() as u64
            + (chunks.len() as u64) * core::mem::size_of::<CWideChunkLoc>() as u64
            + (marks.len() as u64) * core::mem::size_of::<CWideAdaptiveMark>() as u64;
        let phys_bytes = idx_phys_off + idx_phys_len;

        let mut ih = CWideIdxHdr {
            magic: SIFT_WIDE_IDX_MAGIC,
            version: SIFT_WIDE_FORMAT_VER,
            pad: 0,
            ngranules: ng,
            nstreams,
            n_nongran: nongran.len() as u32,
            n_chunks: chunks.len() as u32,
            n_marks: marks.len() as u32,
            crc32c: 0,
        };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let mut icrc = unsafe { sift_r3_pf_crc_init() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        icrc = unsafe {
            sift_r3_pf_crc_comp(
                icrc,
                (&raw const ih).cast(),
                core::mem::size_of::<CWideIdxHdr>(),
            )
        };
        fn crc_slice<T>(mut crc: u32, items: &[T]) -> u32 {
            if !items.is_empty() {
                // SAFETY: `items` is contiguous POD data.
                crc = unsafe {
                    sift_r3_pf_crc_comp(crc, items.as_ptr().cast(), core::mem::size_of_val(items))
                };
            }
            crc
        }
        icrc = crc_slice(icrc, &slocs);
        icrc = crc_slice(icrc, &nongran);
        icrc = crc_slice(icrc, &gidx);
        icrc = crc_slice(icrc, &chunks);
        icrc = crc_slice(icrc, &marks);
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        ih.crc32c = unsafe { sift_r3_pf_crc_fin(icrc) };

        *meta_out = CWideMeta {
            magic: SIFT_WIDE_META_MAGIC,
            version: SIFT_WIDE_FORMAT_VER,
            flags: 0,
            nstreams,
            ngranules: ng,
            block_size: SIFT_WIDE_BLOCK_SIZE,
            granule_bytes_target: SIFT_WIDE_DEFAULT_GRANULE_BYTES,
            n_adaptive_marks: marks.len() as u32,
            crc32c: 0,
            idx_phys_off,
            idx_phys_len,
            phys_bytes,
            granules_sec_off: gran_sec_off,
            granules_sec_len: gran_sec.len,
            stream_bytes,
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        meta_out.crc32c = unsafe {
            sift_r3_part_crc32c(
                (meta_out as *const CWideMeta).cast(),
                core::mem::size_of::<CWideMeta>(),
            )
        };

        insert_wide_sec(secs, dir, nsec, inline_bytes, meta_out);
        let fixed = core::mem::size_of::<CPartHeaderData>() as u32
            + (*nsec as u32) * core::mem::size_of::<CSecDirEntry>() as u32;
        let npages = payload_pages(phys_bytes);
        let mut ninline = (SIFT_PAGE_PAYLOAD as u32 - fixed - *inline_bytes)
            / core::mem::size_of::<CExtent>() as u32;
        if pin.inline_extent_cap >= 0 {
            ninline = ninline.min(pin.inline_extent_cap as u32);
        }
        let admitted = part_admit_impl(rel, pin, npages, ninline)?;
        if !admitted {
            return Ok(false);
        }
        *ext_out = scope_alloc(
            ((npages as usize) + 1) * core::mem::size_of::<CExtent>(),
            false,
        )?
        .cast();
        *next_out = 0;
        let mut pre_extended = false;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_pf_part_alloc_try(
                rel,
                pin.bulk_tail,
                npages,
                chunk,
                *ext_out,
                next_out,
                taken_out,
                &mut pre_extended,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        ninline = ninline.min(*next_out as u32);
        *ninline_out = ninline;
        if (ninline as c_int) < *next_out {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_pf_extlist_write_try(
                    rel,
                    pin.part_gen,
                    pin.part_id,
                    (*ext_out).add(ninline as usize),
                    *next_out - ninline as c_int,
                    ptr::null_mut(),
                    extlist_out,
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_pf_bulk_open_try(
                rel,
                *ext_out,
                *next_out,
                pre_extended,
                pin.bulk_tail,
                &mut bw,
                &mut run,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }

        let mut wpe = WidePageEmitter {
            part_gen: pin.part_gen,
            part_id: pin.part_id,
            ext: *ext_out,
            next: *next_out,
            ext_i: 0,
            blk_i: 0,
            bw,
            run,
            buf: [0u8; SIFT_PAGE_PAYLOAD],
            used: 0,
        };
        wpe.emit_stream(&spool, &hdr_w, &shdrs[0], &mut comp_buf)?;
        for c in 0..nstreams as usize {
            wpe.emit_stream(&spool, &col_w[c], &shdrs[c + 1], &mut comp_buf)?;
        }
        fn write_pod_slice<T>(wpe: &mut WidePageEmitter, items: &[T]) -> Result<(), SiftError> {
            if !items.is_empty() {
                // SAFETY: `items` is contiguous POD data.
                let b = unsafe {
                    core::slice::from_raw_parts(
                        items.as_ptr().cast(),
                        core::mem::size_of_val(items),
                    )
                };
                wpe.write(b)?;
            }
            Ok(())
        }
        write_pod_slice(&mut wpe, core::slice::from_ref(&ih))?;
        write_pod_slice(&mut wpe, &slocs)?;
        write_pod_slice(&mut wpe, &nongran)?;
        write_pod_slice(&mut wpe, &gidx)?;
        write_pod_slice(&mut wpe, &chunks)?;
        write_pod_slice(&mut wpe, &marks)?;
        wpe.flush_page()?;
        // SAFETY: finishes bulk writer and triggers point hook when buffered.
        unsafe {
            crate::r3_f2_gp_ffi::f2_part_ffi::format::bulk_finish_with_point(
                bw,
                run,
                c"sift-part-wide-buffered",
            )?;
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { crate::c_host::sift_host_free(bw) };
        bw = ptr::null_mut();
        run = ptr::null_mut();
        Ok(true)
    })();

    if let Err(e) = res {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            if !bw.is_null() {
                sift_r3_pf_bulk_abort(bw, run, holdoff);
            }
            crate::r3_f2_gp_ffi::build_ffi::stage_abi::sift_r3_st_buffile_close_slot(
                &mut spool.file,
                true,
            );
        }
        return Err(e);
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe {
        crate::r3_f2_gp_ffi::build_ffi::stage_abi::sift_r3_st_buffile_close_slot(
            &mut spool.file,
            false,
        );
    };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let _ = unsafe { sift_r3_mcxt_current() };
    res
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_wide_write(
    rel: *mut c_void,
    pin: *mut CPartIn,
    secs: *mut CSecInput,
    dir: *mut CSecDirEntry,
    nsec: *mut c_int,
    inline_bytes: *mut u32,
    stream_bytes: u64,
    chunk: u64,
    ext_out: *mut *mut CExtent,
    next_out: *mut c_int,
    taken_out: *mut c_int,
    extlist_out: *mut u32,
    ninline_out: *mut u32,
    meta_out: *mut CWideMeta,
    admitted_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let ok = wide_write_impl(
            rel,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *pin },
            secs,
            dir,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *nsec },
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *inline_bytes },
            stream_bytes,
            chunk,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *ext_out },
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *next_out },
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *taken_out },
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *extlist_out },
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *ninline_out },
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *meta_out },
        )?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *admitted_out = ok };
        Ok(())
    })
}

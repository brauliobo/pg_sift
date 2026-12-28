use sift_pg_base::zero::FromZeros;
pub mod tail;
pub use self::tail::{
    sift_part_open, sift_r3_part_in_memory, sift_r3_part_move_tail_guarded, sift_r3_part_open,
    sift_r3_part_open_desc,
};
use super::*;
use sift_pg_base::pg::frame::pg_result_out;
pub unsafe fn sift_part_inline_sections(
    secs: *mut CSecInput,
    nsec: c_int,
    extent_reserve_bytes: u64,
) {
    unsafe {
        let mut room = (SIFT_PAGE_PAYLOAD as u64)
            - core::mem::size_of::<CPartHeaderData>() as u64
            - (nsec as u64) * core::mem::size_of::<CSecDirEntry>() as u64
            - extent_reserve_bytes;
        let mut cand: Vec<usize> = Vec::with_capacity(nsec.max(0) as usize);
        for (i, s) in (sift_pg_base::guard::opt_slice(secs, nsec as usize))
            .iter()
            .enumerate()
        {
            if s.inline_in_header {
                room -= room.min(maxalign_u64(s.len));
            } else if s.fill.is_none() && section_inlinable(s.tag) {
                cand.push(i);
            }
        }
        sift_host::sort::sort_by_key(&mut cand[..], |&i| (*secs.add(i)).len);
        for i in cand {
            let s = &mut *secs.add(i);
            let need = maxalign_u64(s.len);
            if need > room {
                break;
            }
            room -= need;
            s.inline_in_header = true;
        }
    }
}
pub unsafe fn sift_part_secdir_init(d: &mut CSecDirEntry, s: &CSecInput) {
    unsafe {
        d.tag = s.tag;
        d.flags = s.flags
            | if s.inline_in_header {
                SIFT_SEC_FLAG_INLINE
            } else {
                0
            };
        d.len = s.len;
        d.crc32c = if (s.flags & SIFT_SEC_FLAG_NO_CRC) != 0 || s.fill.is_some() {
            0
        } else {
            sift_r3_part_crc32c(s.data, s.len as usize)
        };
    }
}
#[derive(Debug)]
pub struct SiftPartBuildDescArgs {
    pub pin: *const CPartIn,
    pub header_blk: u32,
    pub nbytes: u64,
    pub hdr_version: u16,
    pub fmt21_flags: u32,
    pub tid_bounds: *const u64,
    pub exc_data: *const c_void,
    pub exc_len: u64,
    pub has_exc: bool,
}
pub unsafe fn sift_part_build_desc(
    SiftPartBuildDescArgs {
        pin,
        header_blk,
        nbytes,
        hdr_version,
        fmt21_flags,
        tid_bounds,
        mut exc_data,
        mut exc_len,
        mut has_exc,
    }: SiftPartBuildDescArgs,
) -> CPartDesc {
    unsafe {
        let r = &*pin;
        let mut d: CPartDesc = FromZeros::new_zeroed();
        *pd_part_gen_mut(&mut d) = r.part_gen;
        *pd_level_mut(&mut d) = r.level as u8;
        *pd_flags_mut(&mut d) = r.flags as u16;
        *pd_header_blk_mut(&mut d) = header_blk;
        *pd_dv_blk_mut(&mut d) = INVALID_BLOCK_NUMBER;
        *pd_col_delta_blk_mut(&mut d) = INVALID_BLOCK_NUMBER;
        if !tid_bounds.is_null() {
            *pd_tid_min_mut(&mut d) = *tid_bounds;
            *pd_tid_max_mut(&mut d) = *tid_bounds.add(1);
        } else {
            tid_envelope(r, &mut d);
        }
        *pd_min_xid_mut(&mut d) = r.min_xid;
        *pd_max_xid_mut(&mut d) = r.max_xid;
        *pd_dv_max_xid_mut(&mut d) = 0;
        *pd_nrows_mut(&mut d) = r.nrows;
        *pd_ngranules_mut(&mut d) = r.ngranules;
        *pd_nbytes_mut(&mut d) = nbytes;
        *pd_section_flags_mut(&mut d) = SIFT_PART_DESC_KNOWN_SECTIONS
            | sift_f2_l0::l0_wire::part_desc_f21_flags(hdr_version, fmt21_flags);
        for s in sift_pg_base::guard::opt_slice(r.sections, r.nsections as usize) {
            if s.tag == SEC_VARIANT_EXC && !has_exc {
                exc_data = s.data.cast();
                exc_len = s.len;
                has_exc = true;
            } else if s.tag == SEC_AGG_TOTALS {
                *pd_section_flags_mut(&mut d) |= SIFT_PART_DESC_AGG_TOTALS;
            } else if s.tag == SEC_UNIQUE_FILTER {
                *pd_section_flags_mut(&mut d) |= SIFT_PART_DESC_UNIQUE_FILTER;
            }
        }
        sift_r3_pf_desc_set_exact_mask(&mut d, exc_data, exc_len, has_exc);
        d
    }
}
#[derive(Debug)]
pub struct SiftR3PartWriteHeaderPageArgs<'a0> {
    pub rel: *mut sift_abi::HostRel,
    pub hdr_blk: u32,
    pub hdr_ver: u16,
    pub pin: &'a0 CPartIn,
    pub secs: *const CSecInput,
    pub dir: *mut CSecDirEntry,
    pub nsec: c_int,
    pub stream_bytes: u64,
    pub ext: *const CExtent,
    pub ninline: u32,
    pub total_extents: u32,
    pub extlist: u32,
    pub inline_bytes: u32,
    pub inline_stream: bool,
}
pub fn sift_r3_part_write_header_page(
    SiftR3PartWriteHeaderPageArgs {
        rel,
        hdr_blk,
        hdr_ver,
        pin,
        secs,
        dir,
        nsec,
        stream_bytes,
        ext,
        ninline,
        total_extents,
        extlist,
        inline_bytes,
        inline_stream,
    }: SiftR3PartWriteHeaderPageArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    part_write_header_page_impl(PartWriteHeaderPageImplArgs {
        rel,
        hdr_blk,
        hdr_ver,
        pin,
        secs,
        dir,
        nsec,
        stream_bytes,
        ext,
        ninline,
        total_extents,
        extlist,
        inline_bytes,
        inline_stream,
    })
}
pub fn sift_r3_part_write_version(
    rel: *mut sift_abi::HostRel,
    fmt21_flags: u32,
    out: &mut u16,
) -> Result<(), sift_host::SiftError> {
    *out = part_write_version_impl(rel, fmt21_flags)?;
    Ok(())
}
pub unsafe fn sift_part_write_cost(p_0: *mut sift_abi::HostRel, p_1: u64, p_2: u32) -> u64 {
    unsafe { pg_result_out(p_0, 0, |out| sift_r3_part_write_cost(p_0, p_1, p_2, out)) }
}
pub unsafe fn sift_r3_part_write_cost(
    rel: *mut sift_abi::HostRel,
    pages: u64,
    ninline: u32,
    out: *mut u64,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    let rc = unsafe { sift_r3_pf_part_write_cost_try(rel, pages, ninline, out, &mut eb) };
    sift_pg_base::pg::error::check_status(rc, &eb)?;
    Ok(())
}
pub unsafe fn sift_r3_part_admission_accept(
    rel: *mut sift_abi::HostRel,
    adm: *const CPartAdmission,
    bytes: u64,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut eb = SiftErrBuf::default();
    let rc = unsafe { sift_r3_pf_admission_accept_try(rel, adm, bytes, out, &mut eb) };
    sift_pg_base::pg::error::check_status(rc, &eb)?;
    Ok(())
}
pub unsafe fn sift_r3_part_write(
    rel: *mut sift_abi::HostRel,
    input: *const CPartIn,
    out: *mut CPartDesc,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut pin = *input;
        let mut nsec = pin.nsections;
        let cap = (nsec.max(1) as usize) + 3;
        let mut secs = vec![CSecInput::default(); cap];
        let mut dir = vec![CSecDirEntry::default(); cap];
        if nsec > 0 {
            ptr::copy_nonoverlapping(pin.sections, secs.as_mut_ptr(), nsec as usize);
        }
        let mut fmt21_flags = pin.fmt21_flags;
        let hdr_ver = part_write_version_impl(rel, fmt21_flags)?;
        if dyn_part_build_sec_impl(rel, &pin, secs.as_mut_ptr(), &mut nsec, hdr_ver)? {
            fmt21_flags |= SIFT_PART_F21_DYN_JSONB;
        }
        let mut eb = SiftErrBuf::default();
        if !fits_header_page(&secs[..nsec as usize]) {
            let rc =
                sift_r3_pf_preagg_cell_counts_try(hdr_ver, secs.as_mut_ptr(), &mut nsec, &mut eb);
            sift_pg_base::pg::error::check_status(rc, &eb)?;
        }
        let mut req_compat = 0u64;
        let mut compressed = ptr::null_mut();
        let rc = sift_r3_pf_prepare_sections_try(
            secs.as_mut_ptr(),
            nsec,
            hdr_ver,
            &mut fmt21_flags,
            &mut req_compat,
            &mut compressed,
            &mut eb,
        );
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        let inline_stream = fits_header_page(&secs[..nsec as usize]);
        if !inline_stream {
            let resv = extent_reserve(&secs[..nsec as usize]);
            sift_part_inline_sections(secs.as_mut_ptr(), nsec, resv);
        }
        let mut stream_bytes = 0u64;
        let mut inline_bytes = 0u32;
        for i in 0..nsec as usize {
            secs[i].inline_in_header |= inline_stream;
            sift_part_secdir_init(&mut dir[i], &secs[i]);
            if secs[i].inline_in_header {
                dir[i].off = inline_bytes as u64;
                inline_bytes += maxalign_u64(secs[i].len) as u32;
            } else {
                stream_bytes = maxalign_u64(stream_bytes);
                dir[i].off = stream_bytes;
                stream_bytes += secs[i].len;
            }
        }
        let mut fixed = core::mem::size_of::<CPartHeaderData>() as u32
            + (nsec as u32) * core::mem::size_of::<CSecDirEntry>() as u32;
        if (fixed + inline_bytes) as u64 > (SIFT_PAGE_PAYLOAD as u64) {
            if !compressed.is_null() {
                sift_r3_rb_ctx_delete(compressed);
            }
            return Err(limit_err(
                format!(
                    "sift: the inline sections and the section table of a part take {} bytes, a header page holds {}",
                    fixed + inline_bytes,
                    SIFT_PAGE_PAYLOAD
                ),
                "Write the larger sections as data extents, not inline.",
            ));
        }
        let mut wide_mode = false;
        let mut npages = 0u64;
        let mut ninline = 0u32;
        let mut admitted = true;
        let mut ext: *mut CExtent = ptr::null_mut();
        let mut next: c_int = 0;
        let mut taken: c_int = 0;
        let mut pre_extended = false;
        let mut extlist = INVALID_BLOCK_NUMBER;
        let mut hdr_blk = INVALID_BLOCK_NUMBER;
        let mut wmeta = CWideMeta::default();
        let chunk = if pin.max_extent_blocks > 0 {
            pin.max_extent_blocks as u64
        } else {
            SIFT_FSM_MAX_EXTENT
        };
        if sift_wide_should_write(
            rel.cast(),
            &pin,
            secs.as_ptr(),
            nsec,
            hdr_ver,
            inline_stream,
            stream_bytes,
        ) && (fixed as u64
            + core::mem::size_of::<CSecDirEntry>() as u64
            + inline_bytes as u64
            + maxalign_u64(core::mem::size_of::<CWideMeta>() as u64))
            <= (SIFT_PAGE_PAYLOAD as u64)
        {
            wide_mode = true;
            fmt21_flags |= SIFT_PART_F21_WIDE;
        } else {
            npages = payload_pages(stream_bytes);
            let max_inl = (((SIFT_PAGE_PAYLOAD as u64) - (fixed + inline_bytes) as u64)
                / core::mem::size_of::<CExtent>() as u64) as u32;
            ninline = max_inl.min(if pin.inline_extent_cap >= 0 {
                pin.inline_extent_cap as u32
            } else {
                u32::MAX
            });
            admitted = part_admit_impl(rel, &mut pin, npages, ninline)?;
            if !admitted {
                if !compressed.is_null() {
                    sift_r3_rb_ctx_delete(compressed);
                }
                let mut d: CPartDesc = FromZeros::new_zeroed();
                {
                    *pd_header_blk_mut(&mut d) = INVALID_BLOCK_NUMBER;
                    *out = d
                };
                return Ok(());
            }
            ext = scope_alloc(
                ((npages as usize) + 1) * core::mem::size_of::<CExtent>(),
                false,
            )?
            .cast();
        }
        let cx = sift_r3_mcxt_current();
        let write_res = (|| -> Result<(), SiftError> {
            if wide_mode {
                admitted = wide_write_impl(WideWriteImplArgs {
                    rel,
                    pin: &mut pin,
                    secs: secs.as_mut_ptr(),
                    dir: dir.as_mut_ptr(),
                    nsec: &mut nsec,
                    inline_bytes: &mut inline_bytes,
                    stream_bytes,
                    chunk,
                    ext_out: &mut ext,
                    next_out: &mut next,
                    taken_out: &mut taken,
                    extlist_out: &mut extlist,
                    ninline_out: &mut ninline,
                    meta_out: &mut wmeta,
                })?;
                fixed = core::mem::size_of::<CPartHeaderData>() as u32
                    + (nsec as u32) * core::mem::size_of::<CSecDirEntry>() as u32;
                if admitted {
                    let rc =
                        sift_r3_pf_fsm_alloc_meta_try(rel, ptr::null_mut(), &mut hdr_blk, &mut eb);
                    sift_pg_base::pg::error::check_status(rc, &eb)?;
                }
            } else {
                let rc = sift_r3_pf_part_alloc_try(SiftR3PfPartAllocTryArgs {
                    rel,
                    bulk_tail: pin.bulk_tail,
                    npages,
                    chunk,
                    ext,
                    next_out: &mut next,
                    taken_out: &mut taken,
                    pre_ext_out: &mut pre_extended,
                    err: &mut eb,
                });
                sift_pg_base::pg::error::check_status(rc, &eb)?;
                ninline = ninline.min(next as u32);
                if (ninline as i32) < next {
                    let rc = sift_r3_pf_extlist_write_try(SiftR3PfExtlistWriteTryArgs {
                        rel,
                        part_gen: pin.part_gen,
                        part_id: pin.part_id,
                        ext: ext.add(ninline as usize),
                        n: next - ninline as i32,
                        guard: ptr::null_mut(),
                        out: &mut extlist,
                        err: &mut eb,
                    });
                    sift_pg_base::pg::error::check_status(rc, &eb)?;
                }
                let rc = sift_r3_pf_fsm_alloc_meta_try(rel, ptr::null_mut(), &mut hdr_blk, &mut eb);
                sift_pg_base::pg::error::check_status(rc, &eb)?;
                if npages > 0 {
                    write_stream_impl(crate::storage::part::base::format::WriteStreamImplArgs {
                        rel,
                        pin: &pin,
                        secs: &secs[..nsec as usize],
                        dir: &mut dir[..nsec as usize],
                        stream_bytes,
                        ext,
                        next,
                        pre_extended,
                    })?;
                }
            }
            if admitted {
                let mut actual = pin;
                actual.fmt21_flags = fmt21_flags;
                part_write_header_page_impl(PartWriteHeaderPageImplArgs {
                    rel,
                    hdr_blk,
                    hdr_ver,
                    pin: &actual,
                    secs: secs.as_ptr(),
                    dir: dir.as_mut_ptr(),
                    nsec,
                    stream_bytes,
                    ext,
                    ninline,
                    total_extents: next as u32,
                    extlist,
                    inline_bytes,
                    inline_stream,
                })?;
            }
            Ok(())
        })();
        if let Err(e) = write_res {
            sift_r3_mcxt_switch(cx);
            let rel_ext = if !ext.is_null() {
                ext.add(taken as usize)
            } else {
                ptr::null()
            };
            sift_r3_pf_abandon_quiet(SiftR3PfAbandonQuietArgs {
                rel,
                part_gen: pin.part_gen,
                part_id: pin.part_id,
                ext: rel_ext,
                n: next - taken,
                extlist,
                nlisted: next - ninline as i32,
                hdr_blk,
                note_orphans: taken > 0,
            });
            return Err(e);
        }
        if !compressed.is_null() {
            sift_r3_rb_ctx_delete(compressed);
        }
        if !admitted {
            let mut d: CPartDesc = FromZeros::new_zeroed();
            {
                *pd_header_blk_mut(&mut d) = INVALID_BLOCK_NUMBER;
                *out = d
            };
            return Ok(());
        }
        sift_r3_pf_publish_caps_try(rel, hdr_ver, fmt21_flags, req_compat)?;
        let nbytes = if inline_stream {
            (fixed + inline_bytes) as u64
        } else {
            stream_bytes + inline_bytes as u64
        };
        let result = sift_part_build_desc(SiftPartBuildDescArgs {
            pin: &pin,
            header_blk: hdr_blk,
            nbytes,
            hdr_version: hdr_ver,
            fmt21_flags,
            tid_bounds: ptr::null(),
            exc_data: ptr::null(),
            exc_len: 0,
            has_exc: false,
        });
        if !pin.write_out.is_null() {
            let listed = (next as u32 - ninline) as u64;
            *pin.write_out.cast::<CPartWriteOut>() = CPartWriteOut {
                total_extents: next as u32,
                extlist_pages: listed.div_ceil(SIFT_EXTLIST_CAP as u64) as u32,
                data_pages: if wide_mode {
                    payload_pages(wmeta.phys_bytes)
                } else {
                    npages
                },
            };
        }
        *out = result;
        Ok(())
    }
}

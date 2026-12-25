//! C-ABI exports for `format.rs`.

pub(crate) mod tail;
pub use self::tail::{
    sift_part_open, sift_r3_part_in_memory, sift_r3_part_move_tail_guarded, sift_r3_part_open,
    sift_r3_part_open_desc,
};

use super::*;

// ---- Direct non-throwing C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_inline_sections(
    secs: *mut CSecInput,
    nsec: c_int,
    extent_reserve_bytes: u64,
) {
    let mut room = (SIFT_PAGE_PAYLOAD as u64)
        - core::mem::size_of::<CPartHeaderData>() as u64
        - (nsec as u64) * core::mem::size_of::<CSecDirEntry>() as u64
        - extent_reserve_bytes;
    let mut cand: Vec<usize> = Vec::with_capacity(nsec.max(0) as usize);
    for i in 0..nsec as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { &*secs.add(i) };
        if s.inline_in_header {
            room -= room.min(maxalign_u64(s.len));
        } else if s.fill.is_none() && section_inlinable(s.tag) {
            cand.push(i);
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    cand.sort_by_key(|&i| unsafe { (*secs.add(i)).len });
    for i in cand {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { &mut *secs.add(i) };
        let need = maxalign_u64(s.len);
        if need > room {
            break;
        }
        room -= need;
        s.inline_in_header = true;
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_secdir_init(dir: *mut CSecDirEntry, sec: *const CSecInput) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let d = unsafe { &mut *dir };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let s = unsafe { &*sec };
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
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_part_crc32c(s.data, s.len as usize) }
    };
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_build_desc(
    pin: *const CPartIn,
    header_blk: u32,
    nbytes: u64,
    hdr_version: u16,
    fmt21_flags: u32,
    tid_bounds: *const u64,
    mut exc_data: *const c_void,
    mut exc_len: u64,
    mut has_exc: bool,
) -> CPartDesc {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let r = unsafe { &*pin };
    // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
    let mut d: CPartDesc = unsafe { core::mem::zeroed() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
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
        *pd_section_flags_mut(&mut d) =
            SIFT_PART_DESC_KNOWN_SECTIONS | sift_r3_pf_desc_f21_flags(hdr_version, fmt21_flags);
        for i in 0..r.nsections as usize {
            let s = &*r.sections.add(i);
            if s.tag == SEC_VARIANT_EXC && !has_exc {
                exc_data = s.data;
                exc_len = s.len;
                has_exc = true;
            } else if s.tag == SEC_AGG_TOTALS {
                *pd_section_flags_mut(&mut d) |= SIFT_PART_DESC_AGG_TOTALS;
            } else if s.tag == SEC_UNIQUE_FILTER {
                *pd_section_flags_mut(&mut d) |= SIFT_PART_DESC_UNIQUE_FILTER;
            }
        }
        sift_r3_pf_desc_set_exact_mask(&mut d, exc_data, exc_len, has_exc);
    }
    d
}

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_part_write_header_page(
    rel: *mut c_void,
    hdr_blk: u32,
    hdr_ver: u16,
    pin: *const CPartIn,
    secs: *const CSecInput,
    dir: *mut CSecDirEntry,
    nsec: c_int,
    stream_bytes: u64,
    ext: *const CExtent,
    ninline: u32,
    total_extents: u32,
    extlist: u32,
    inline_bytes: u32,
    inline_stream: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        part_write_header_page_impl(
            rel,
            hdr_blk,
            hdr_ver,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*pin },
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
        )
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_part_write_version`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_write_version(p_0: *mut c_void, p_1: u32) -> u16 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_r3_part_write_version(p_0, p_1, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_part_write_version(
    rel: *mut c_void,
    fmt21_flags: u32,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = part_write_version_impl(rel, fmt21_flags)? };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_part_write_cost`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_write_cost(p_0: *mut c_void, p_1: u64, p_2: u32) -> u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_r3_part_write_cost(p_0, p_1, p_2, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_part_write_cost(
    rel: *mut c_void,
    pages: u64,
    ninline: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_pf_part_write_cost_try(rel, pages, ninline, out, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_admission_accept(
    rel: *mut c_void,
    adm: *const CPartAdmission,
    bytes: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_pf_admission_accept_try(rel, adm, bytes, out, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_admit(
    rel: *mut c_void,
    pin: *mut CPartIn,
    pages: u64,
    ninline: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = part_admit_impl(rel, &mut *pin, pages, ninline)? };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_alloc(
    rel: *mut c_void,
    pin: *const CPartIn,
    npages: u64,
    chunk: u64,
    ext: *mut CExtent,
    next_out: *mut c_int,
    taken_out: *mut c_int,
    pre_ext_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_pf_part_alloc_try(
                rel,
                (*pin).bulk_tail,
                npages,
                chunk,
                ext,
                next_out,
                taken_out,
                pre_ext_out,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_write(
    rel: *mut c_void,
    input: *const CPartIn,
    out: *mut CPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut pin = unsafe { *input };
        let mut nsec = pin.nsections;
        let cap = (nsec.max(1) as usize) + 3;
        let mut secs = vec![CSecInput::default(); cap];
        let mut dir = vec![CSecDirEntry::default(); cap];
        if nsec > 0 {
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(pin.sections, secs.as_mut_ptr(), nsec as usize) };
        }
        let mut fmt21_flags = pin.fmt21_flags;
        let hdr_ver = part_write_version_impl(rel, fmt21_flags)?;
        if dyn_part_build_sec_impl(rel, &pin, secs.as_mut_ptr(), &mut nsec, hdr_ver)? {
            fmt21_flags |= SIFT_PART_F21_DYN_JSONB;
        }
        let mut eb = SiftErrBuf::zeroed();
        if !fits_header_page(&secs[..nsec as usize]) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_pf_preagg_cell_counts_try(hdr_ver, secs.as_mut_ptr(), &mut nsec, &mut eb)
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        let mut req_compat = 0u64;
        let mut compressed = ptr::null_mut();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_pf_prepare_sections_try(
                secs.as_mut_ptr(),
                nsec,
                hdr_ver,
                &mut fmt21_flags,
                &mut req_compat,
                &mut compressed,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }

        let inline_stream = fits_header_page(&secs[..nsec as usize]);
        if !inline_stream {
            let resv = extent_reserve(&secs[..nsec as usize]);
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_part_inline_sections(secs.as_mut_ptr(), nsec, resv) };
        }
        let mut stream_bytes = 0u64;
        let mut inline_bytes = 0u32;
        for i in 0..nsec as usize {
            secs[i].inline_in_header |= inline_stream;
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_part_secdir_init(&mut dir[i], &secs[i]) };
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
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_rb_ctx_delete(compressed) };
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

        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe {
            sift_wide_should_write(
                rel,
                &pin,
                secs.as_ptr(),
                nsec,
                hdr_ver,
                inline_stream,
                stream_bytes,
            )
        } && (fixed as u64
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
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_rb_ctx_delete(compressed) };
                }
                // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
                let mut d: CPartDesc = unsafe { core::mem::zeroed() };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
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

        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let cx = unsafe { sift_r3_mcxt_current() };
        let write_res = (|| -> Result<(), SiftError> {
            if wide_mode {
                admitted = wide_write_impl(
                    rel,
                    &mut pin,
                    secs.as_mut_ptr(),
                    dir.as_mut_ptr(),
                    &mut nsec,
                    &mut inline_bytes,
                    stream_bytes,
                    chunk,
                    &mut ext,
                    &mut next,
                    &mut taken,
                    &mut extlist,
                    &mut ninline,
                    &mut wmeta,
                )?;
                fixed = core::mem::size_of::<CPartHeaderData>() as u32
                    + (nsec as u32) * core::mem::size_of::<CSecDirEntry>() as u32;
                if admitted {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let rc = unsafe {
                        sift_r3_pf_fsm_alloc_meta_try(rel, ptr::null_mut(), &mut hdr_blk, &mut eb)
                    };
                    if rc != SiftStatus::Ok {
                        return Err(err_from_buf(rc, &eb));
                    }
                }
            } else {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_pf_part_alloc_try(
                        rel,
                        pin.bulk_tail,
                        npages,
                        chunk,
                        ext,
                        &mut next,
                        &mut taken,
                        &mut pre_extended,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                ninline = ninline.min(next as u32);
                if (ninline as c_int) < next {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let rc = unsafe {
                        sift_r3_pf_extlist_write_try(
                            rel,
                            pin.part_gen,
                            pin.part_id,
                            ext.add(ninline as usize),
                            next - ninline as c_int,
                            ptr::null_mut(),
                            &mut extlist,
                            &mut eb,
                        )
                    };
                    if rc != SiftStatus::Ok {
                        return Err(err_from_buf(rc, &eb));
                    }
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_pf_fsm_alloc_meta_try(rel, ptr::null_mut(), &mut hdr_blk, &mut eb)
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                if npages > 0 {
                    write_stream_impl(
                        rel,
                        &pin,
                        &secs[..nsec as usize],
                        &mut dir[..nsec as usize],
                        stream_bytes,
                        ext,
                        next,
                        pre_extended,
                    )?;
                }
            }
            if admitted {
                let mut actual = pin;
                actual.fmt21_flags = fmt21_flags;
                part_write_header_page_impl(
                    rel,
                    hdr_blk,
                    hdr_ver,
                    &actual,
                    secs.as_ptr(),
                    dir.as_mut_ptr(),
                    nsec,
                    stream_bytes,
                    ext,
                    ninline,
                    next as u32,
                    extlist,
                    inline_bytes,
                    inline_stream,
                )?;
            }
            Ok(())
        })();
        if let Err(e) = write_res {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_mcxt_switch(cx);
                let rel_ext = if !ext.is_null() {
                    ext.add(taken as usize)
                } else {
                    ptr::null()
                };
                sift_r3_pf_abandon_quiet(
                    rel,
                    pin.part_gen,
                    pin.part_id,
                    rel_ext,
                    next - taken,
                    extlist,
                    next - ninline as c_int,
                    hdr_blk,
                    taken > 0,
                );
            }
            return Err(e);
        }
        if !compressed.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_rb_ctx_delete(compressed) };
        }
        if !admitted {
            // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
            let mut d: CPartDesc = unsafe { core::mem::zeroed() };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *pd_header_blk_mut(&mut d) = INVALID_BLOCK_NUMBER;
                *out = d
            };
            return Ok(());
        }
        let rc =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_pf_publish_caps_try(rel, hdr_ver, fmt21_flags, req_compat, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }

        let nbytes = if inline_stream {
            (fixed + inline_bytes) as u64
        } else {
            stream_bytes + inline_bytes as u64
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let result = unsafe {
            sift_part_build_desc(
                &pin,
                hdr_blk,
                nbytes,
                hdr_ver,
                fmt21_flags,
                ptr::null(),
                ptr::null(),
                0,
                false,
            )
        };
        if !pin.write_out.is_null() {
            let listed = (next as u32 - ninline) as u64;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *pin.write_out.cast::<CPartWriteOut>() = CPartWriteOut {
                    total_extents: next as u32,
                    extlist_pages: listed.div_ceil(SIFT_EXTLIST_CAP) as u32,
                    data_pages: if wide_mode {
                        payload_pages(wmeta.phys_bytes)
                    } else {
                        npages
                    },
                };
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = result };
        Ok(())
    })
}

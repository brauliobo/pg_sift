use super::*;

unsafe fn read_sec_hdr<T: Default>(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sr: &CSecDirEntry,
    require_payload: bool,
    kind_name: &str,
) -> Result<T, sift_host::SiftError> {
    let sz = core::mem::size_of::<T>();
    let too_short = if require_payload {
        (sr.len as usize) <= sz
    } else {
        (sr.len as usize) < sz
    };
    if too_short {
        return Err(corrupt_err(format!(
            "Section 0x{:04x} has a truncated {kind_name} header.",
            sr.tag
        )));
    }
    let mut hdr = T::default();
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    unsafe { read_sec_raw(rel, part, sr, 0, sz as u64, (&raw mut hdr).cast::<u8>())? };
    Ok(hdr)
}

unsafe fn read_validated_blocked_hdr(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sr: &CSecDirEntry,
) -> Result<SiftSecBlockHdr, sift_host::SiftError> {
    // SAFETY: reads blocked section header bytes from section offset 0.
    let hdr: SiftSecBlockHdr = unsafe { read_sec_hdr(rel, part, sr, false, "blocked")? };
    validate_blocked_hdr(sr, &hdr)?;
    Ok(hdr)
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_blocked_dir_open`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_part_blocked_dir_open(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
    cx: *mut HostMemCtx,
    out_dir: *mut *mut CSecBlockDir,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sr = &*sec;
        let hdr_sz = core::mem::size_of::<SiftSecBlockHdr>();
        let hdr = read_validated_blocked_hdr(rel, part, sr)?;
        let descs_bytes = (hdr.nblocks as usize) * core::mem::size_of::<SiftSecBlockDesc>();
        let dir_bytes = (hdr_sz + descs_bytes) as u64;
        let mem = pg_alloc(cx, core::mem::size_of::<CSecBlockDir>() + descs_bytes, true);
        if mem.is_null() {
            return Err(oom_err());
        }
        let dir = mem.cast::<CSecBlockDir>();
        let descs = dir.add(1).cast::<SiftSecBlockDesc>();

        (*dir).cx = cx;
        (*dir).hdr = hdr;
        (*dir).descs = descs;
        (*dir).cached_blk = [u32::MAX; SIFT_SEC_BLK_CACHE_SLOTS];
        read_sec_raw(
            rel,
            part,
            sr,
            hdr_sz as u64,
            descs_bytes as u64,
            descs.cast::<u8>(),
        )?;

        let mut hdr_check = hdr;
        hdr_check.dir_crc32c = 0;
        let mut hdr_bytes = [0u8; 32];

        ptr::copy_nonoverlapping(
            (&raw const hdr_check).cast::<u8>(),
            hdr_bytes.as_mut_ptr(),
            32,
        );
        let mut h = Crc32cHasher::new();
        h.update(&hdr_bytes);
        h.update(slice::from_raw_parts(descs.cast::<u8>(), descs_bytes));
        if h.finalize() != hdr.dir_crc32c {
            return Err(corrupt_err(format!(
                "Section 0x{:04x} blocked directory checksum mismatch.",
                sr.tag
            )));
        }
        let dslice = slice::from_raw_parts(descs, hdr.nblocks as usize);
        for (b, bd) in dslice.iter().enumerate() {
            let bu = b as u32;
            let expect_raw = if bu + 1 < hdr.nblocks {
                hdr.block_size
            } else {
                (hdr.raw_len - u64::from(bu) * u64::from(hdr.block_size)) as u32
            };
            let alg_ok = matches!(
                bd.alg as u8,
                SIFT_CC_ALG_NONE | SIFT_CC_ALG_LZ4 | SIFT_CC_ALG_ZSTD
            );
            let len_ok = if bd.alg == u16::from(SIFT_CC_ALG_NONE) {
                bd.comp_len == bd.raw_len
            } else {
                bd.comp_len != 0
            };
            if bd.flags != 0
                || bd.raw_len != expect_raw
                || !alg_ok
                || !len_ok
                || bd.off < dir_bytes
                || !range_within(bd.off, u64::from(bd.comp_len), sr.len)
            {
                return Err(corrupt_err(format!(
                    "Section 0x{:04x} block {bu} descriptor is invalid.",
                    sr.tag
                )));
            }
        }
        STAT_DIR_OPENS.fetch_add(1, Ordering::Relaxed);
        *out_dir = dir;
        Ok(())
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_blocked_read_slice`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_part_blocked_read_slice(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
    dir: *mut CSecBlockDir,
    mut off: u64,
    mut len: u64,
    dst: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (sr, dr) = (&*sec, &mut *dir);
        if !range_within(off, len, dr.hdr.raw_len) {
            return Err(corrupt_err(format!(
                "A read of {len} bytes at {off} is past the {} bytes of section 0x{:04x}.",
                dr.hdr.raw_len, sr.tag
            )));
        }
        let blk_sz = u64::from(dr.hdr.block_size);
        let mut out = dst.cast::<u8>();
        while len > 0 {
            let blk = (off / blk_sz) as u32;
            let in_blk = (off % blk_sz) as u32;
            let blk_raw = (*dr.descs.add(blk as usize)).raw_len;
            let take = len.min(u64::from(blk_raw - in_blk)) as usize;
            let data = cache_get(rel, part, sr, dr, blk)?;

            ptr::copy_nonoverlapping(data.add(in_blk as usize), out, take);
            out = out.add(take);

            off += take as u64;
            len -= take as u64;
        }
        Ok(())
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_blocked_decompress_all`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_part_blocked_decompress_all(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
    dir: *mut CSecBlockDir,
    cx: *mut HostMemCtx,
    len_out: *mut u64,
    out_ptr: *mut *mut c_char,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (sr, dr) = (&*sec, &*dir);
        let blk_sz = u64::from(dr.hdr.block_size);
        let data = pg_alloc(cx, dr.hdr.raw_len as usize, false);
        if data.is_null() {
            return Err(oom_err());
        }
        for b in 0..dr.hdr.nblocks {
            check_interrupts()?;
            let at = data.add((u64::from(b) * blk_sz) as usize);
            let raw_len = (*dr.descs.add(b as usize)).raw_len as usize;
            if let Some(slot) = cache_find(dr, b) {
                ptr::copy_nonoverlapping(dr.cached_data[slot], at, raw_len);
                STAT_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            } else {
                decode_one_block(rel, part, sr, dr, b, at)?;
            }
        }

        *len_out = dr.hdr.raw_len;
        *out_ptr = data.cast::<c_char>();

        Ok(())
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_check_blocked_section`.
pub unsafe fn sift_rs_part_check_blocked_section(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sr = &*sec;
        if (sr.flags & SIFT_SEC_FLAG_NO_CRC) == 0 {
            let mut h = Crc32cHasher::new();
            let mut buf = vec![0u8; SIFT_SEC_BLOCK_SIZE as usize];
            let mut off = 0u64;
            while off < sr.len {
                let n = u64::from(SIFT_SEC_BLOCK_SIZE).min(sr.len - off);
                check_interrupts()?;
                read_sec_raw(rel, part, sr, off, n, buf.as_mut_ptr())?;
                h.update(&buf[..n as usize]);
                off += n;
            }
            if h.finalize() != sr.crc32c {
                return Err(corrupt_err(format!(
                    "Section 0x{:04x} of the part does not match its checksum.",
                    sr.tag
                )));
            }
        }
        let mut dir = ptr::null_mut();
        sift_rs_part_blocked_dir_open(rel, part, sec, ptr::null_mut(), &mut dir)?;
        let dr = &*dir;
        let mut scratch = vec![0u8; dr.hdr.block_size as usize];
        let res = (|| -> Result<(), sift_host::SiftError> {
            for b in 0..dr.hdr.nblocks {
                check_interrupts()?;
                decode_one_block(rel, part, sr, dr, b, scratch.as_mut_ptr())?;
            }
            Ok(())
        })();
        pg_free(dir.cast::<c_void>());
        res
    }
}

/// # Safety
/// Caller upholds the pointer contract of `sift_part_decoded_size`.
pub unsafe fn sift_rs_part_decoded_size(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
    len_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sr = &*sec;
        if (sr.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
            let bhdr = read_validated_blocked_hdr(rel, part, sr)?;
            *len_out = bhdr.raw_len;
            return Ok(());
        }
        if (sr.flags & SIFT_SEC_FLAG_COMPRESSED) == 0 {
            *len_out = sr.len;
            return Ok(());
        }
        let chdr: SiftSecCompression = read_sec_hdr(rel, part, sr, true, "compression")?;
        check_comp_hdr(sr, &chdr)?;
        *len_out = chdr.raw_len;
        Ok(())
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_decompress_section`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_part_decompress_section(
    sec: *const CSecDirEntry,
    stored: *const c_char,
    cx: *mut HostMemCtx,
    len_out: *mut u64,
    out_ptr: *mut *mut c_char,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sr = &*sec;
        let ch_sz = core::mem::size_of::<SiftSecCompression>();
        let hdr = ptr::read_unaligned(stored.cast::<SiftSecCompression>());
        check_comp_hdr(sr, &hdr)?;
        let data = pg_alloc(cx, hdr.raw_len as usize, false);
        if data.is_null() {
            return Err(oom_err());
        }
        if !sift_f2d_colz_decompress(
            c_int::from(hdr.alg),
            stored.cast::<u8>().add(ch_sz),
            (sr.len as usize) - ch_sz,
            data,
            hdr.raw_len as usize,
        ) {
            return Err(corrupt_err(format!(
                "Section 0x{:04x} could not be decompressed.",
                sr.tag
            )));
        }

        *len_out = hdr.raw_len;
        *out_ptr = data.cast::<c_char>();

        Ok(())
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_decompress_prefix`.
pub unsafe fn sift_rs_part_decompress_prefix(
    sec: *const CSecDirEntry,
    stored: *const c_char,
    dst: *mut c_void,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sr = &*sec;
        let ch_sz = core::mem::size_of::<SiftSecCompression>();
        let hdr = ptr::read_unaligned(stored.cast::<SiftSecCompression>());
        check_comp_hdr(sr, &hdr)?;
        if len > hdr.raw_len
            || !sift_f2d_colz_decompress_prefix(
                c_int::from(hdr.alg),
                stored.cast::<u8>().add(ch_sz),
                (sr.len as usize) - ch_sz,
                dst.cast::<u8>(),
                len as usize,
            )
        {
            return Err(corrupt_err(format!(
                "Section 0x{:04x} could not be decompressed.",
                sr.tag
            )));
        }
        Ok(())
    }
}

/// # Safety
/// Caller upholds the pointer contract of `sift_part_prepare_sections`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_part_prepare_sections(
    secs: *mut CCrcSecInput,
    nsec: c_int,
    hdr_ver: u16,
    fmt21_flags: *mut u32,
    req_compat_out: *mut u64,
    cx_out: *mut *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = if nsec <= 0 || secs.is_null() {
            &mut []
        } else {
            slice::from_raw_parts_mut(secs, nsec as usize)
        };
        for sec in s.iter_mut() {
            if hdr_ver < SIFT_PARTHDR_VERSION_2_1 && sec.tag == SEC_GRANULE_SOURCE_GENS {
                sec.tag = SEC_COMPACT_SOURCE_GENS;
            }
        }
        s.sort_by_key(|x| x.tag);
        let mut req_compat = 0u64;
        for i in 0..s.len() {
            if i > 0 && s[i].tag == s[i - 1].tag {
                return Err(invalid_err(format!(
                    "sift: section 0x{:04x} given twice",
                    s[i].tag
                )));
            }
            #[cfg(not(feature = "testing"))]
            if !section_known(s[i].tag) {
                return Err(invalid_err(format!(
                    "sift: unknown section tag 0x{:04x}",
                    s[i].tag
                )));
            }
            #[cfg(feature = "testing")]
            let _ = section_known(s[i].tag);
            if !section_flags_allowed(s[i].tag, s[i].flags) {
                return Err(invalid_err(format!(
                    "sift: section 0x{:04x} has invalid flags 0x{:x}",
                    s[i].tag, s[i].flags
                )));
            }
            match s[i].tag {
                SEC_GRANULE_SOURCE_GENS => req_compat |= SIFT_F21_GRANULE_SOURCES,
                SEC_PREAGG | SEC_PREAGG_ROLLUP | SEC_DERIVED_LIST => {
                    req_compat |= preagg_section_compat(&s[i]);
                }
                SEC_MERGEABLE_STATS => req_compat |= SIFT_F24_MERGEABLE_STATS,
                SEC_PREAGG_CELL_COUNTS => req_compat |= SIFT_F24_PREAGG_CELL_COUNTS,
                _ => {}
            }
        }
        let mut compressed: *mut HostMemCtx = ptr::null_mut();
        if hdr_ver >= SIFT_PARTHDR_VERSION_2_1 {
            let allow_blocked = hdr_ver >= SIFT_PARTHDR_VERSION_2_3;
            let allow_f24 = hdr_ver >= SIFT_PARTHDR_VERSION_2_4
                && sift_f2d_format_version() >= c_int::from(SIFT_F2_FMT_2_4);
            compressed = compress_sections_impl(s, allow_blocked, allow_f24)?;
            for sec in s.iter() {
                if (sec.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
                    *fmt21_flags |= SIFT_PART_F21_SEC_COMP;
                }
                if (sec.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
                    *fmt21_flags |= SIFT_PART_F24_BLOCKED_SEC;
                }
            }
        }
        sift_pg_base::guard::write_opt(req_compat_out, req_compat);
        *cx_out = compressed;
        Ok(())
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_publish_caps`.
pub unsafe fn sift_rs_part_publish_caps(
    rel: *mut sift_abi::HostRel,
    hdr_ver: u16,
    fmt21_flags: u32,
    req_compat: u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut add_bits = req_compat;
        if (fmt21_flags & SIFT_PART_F21_WIDE) != 0 {
            add_bits |= SIFT_F21_WIDE_PARTS;
        }
        if (fmt21_flags & SIFT_PART_F21_DYN_JSONB) != 0 {
            add_bits |= SIFT_F21_DYN_JSONB;
        }
        if (fmt21_flags & SIFT_PART_F21_COPART_HYBRID) != 0 {
            add_bits |= SIFT_F21_COPART_HYBRID;
        }
        if (fmt21_flags & SIFT_PART_F21_SEC_COMP) != 0 {
            add_bits |= SIFT_F21_SEC_COMP;
        }
        if (fmt21_flags & SIFT_PART_F24_BLOCKED_SEC) != 0 {
            add_bits |= SIFT_F24_BLOCKED_SECTIONS;
        }
        if (fmt21_flags & SIFT_PART_F24_COMPACT_VERS) != 0 {
            add_bits |= SIFT_F24_COMPACT_VERS;
        }
        if rel.is_null() || add_bits == 0 || sift_f2d_rel_nblocks(rel) == 0 {
            return Ok(());
        }
        let mut is_f2 = false;
        let mut fmt_minor = 0u16;
        let mut compat_flags = 0u64;
        let f25_allowed = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_f2d_meta_read_f2(
                rel,
                &mut is_f2,
                &mut fmt_minor,
                &mut compat_flags,
                output,
                eb,
            )
        })?;
        if !is_f2 {
            return Ok(());
        }
        let target_minor = if (req_compat & SIFT_F25_PAG2_SEEK) != 0
            && f25_allowed
            && fmt_minor >= SIFT_F2_FMT_2_4
        {
            SIFT_F2_FMT_2_5
        } else if (fmt21_flags & SIFT_PART_F24_COMPACT_VERS) != 0
            || (req_compat
                & (SIFT_F24_MERGEABLE_STATS | SIFT_F24_PREAGG_CELL_COUNTS | SIFT_F25_PAG2_SEEK))
                != 0
        {
            SIFT_F2_FMT_2_4
        } else if (fmt21_flags & SIFT_PART_F24_BLOCKED_SEC) != 0 {
            SIFT_F2_FMT_2_3
        } else if hdr_ver >= SIFT_PARTHDR_VERSION_2_1
            && (add_bits & !(SIFT_F24_PAG2_COMPACT | SIFT_F24_SOA_PAG2)) != 0
        {
            SIFT_F2_FMT_2_1
        } else {
            SIFT_F2_FMT_2_0
        };
        if (compat_flags & add_bits) != add_bits
            || (target_minor >= SIFT_F2_FMT_2_5 && fmt_minor < target_minor)
        {
            let mut ueb = SiftErrBuf::zeroed();
            let ust = sift_f2d_meta_upgrade_minor_try(rel, target_minor, add_bits, &mut ueb);
            if ust != SiftStatus::Ok {
                return Err(err_from_buf(ust, &ueb));
            }
        }
        Ok(())
    }
}

use super::*;
use crate::f2::storage::part::base::read::alloc_bytes;
use sift_f2_part::sec_comp::SfbsBlockKey;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;

/// The first `N` stored bytes of the section, for the header named `kind_name`.
fn read_hdr<const N: usize>(rel: &HostRel, sec: PartSection<'_>, kind_name: &str) -> Result<[u8; N], SiftError> {
    if sec.entry().len < N as u64 {
        return Err(corrupt_err(format!("Section 0x{:04x} has a truncated {kind_name} header.", sec.entry().tag)));
    }
    let mut hdr = [0u8; N];
    sec.read_stored(rel, 0, &mut hdr)?;
    Ok(hdr)
}
fn read_blocked_hdr(rel: &HostRel, sec: PartSection<'_>) -> Result<SiftSecBlockHdr, SiftError> {
    let hdr = SiftSecBlockHdr::decode(&read_hdr::<{ SiftSecBlockHdr::WIRE_SIZE }>(rel, sec, "blocked")?)?;
    validate_blocked_hdr(sec.entry(), &hdr)?;
    Ok(hdr)
}
/// Reads and checks the block directory of `sec` into one allocation in `cx`.
pub(crate) fn blocked_dir_open(
    rel: &HostRel,
    sec: PartSection<'_>,
    cx: &HostMemCtx,
) -> Result<*const CSecBlockDir, SiftError> {
    let sr = sec.entry();
    let hdr_sz = size_of::<SiftSecBlockHdr>();
    let hdr = read_blocked_hdr(rel, sec)?;
    let descs_bytes = (hdr.nblocks as usize) * size_of::<SiftSecBlockDesc>();
    // SAFETY: the allocation holds the directory and `nblocks` descriptors behind it, and nothing else names it yet.
    let (dir, descs) = unsafe {
        let mem = pg_alloc(Some(cx), size_of::<CSecBlockDir>() + descs_bytes, true);
        if mem.is_null() {
            return Err(oom_err());
        }
        let dir = mem.cast::<CSecBlockDir>();
        (dir, sift_pg_base::guard::opt_slice_mut(dir.add(1).cast::<u8>(), descs_bytes))
    };
    sec.read_stored(rel, hdr_sz as u64, descs)?;
    let mut hdr_bytes = [0u8; SiftSecBlockHdr::WIRE_SIZE];
    SiftSecBlockHdr { dir_crc32c: 0, ..hdr }.encode(&mut hdr_bytes)?;
    let mut h = Crc32cHasher::new();
    h.update(&hdr_bytes);
    h.update(descs);
    if h.finalize() != hdr.dir_crc32c {
        return Err(corrupt_err(format!("Section 0x{:04x} blocked directory checksum mismatch.", sr.tag)));
    }
    let opened = CSecBlockDir {
        cx: cx.as_ptr(),
        hdr,
        descs: NonNull::new(descs.as_mut_ptr().cast()).unwrap_or(NonNull::dangling()),
        cache: core::array::from_fn(|_| CachedBlock {
            blk: Cell::new(u32::MAX),
            age: Cell::new(0),
            data: Cell::new(None),
        }),
        cache_tick: Cell::new(0),
    };
    let dir_bytes = (hdr_sz + descs_bytes) as u64;
    for (b, bd) in opened.descs().iter().enumerate() {
        let bu = b as u32;
        let expect_raw = if bu + 1 < hdr.nblocks {
            hdr.block_size
        } else {
            (hdr.raw_len - u64::from(bu) * u64::from(hdr.block_size)) as u32
        };
        let alg_ok = matches!(bd.alg as u8, SIFT_CC_ALG_NONE | SIFT_CC_ALG_LZ4 | SIFT_CC_ALG_ZSTD);
        let len_ok = if bd.alg == u16::from(SIFT_CC_ALG_NONE) { bd.comp_len == bd.raw_len } else { bd.comp_len != 0 };
        if bd.flags != 0
            || bd.raw_len != expect_raw
            || !alg_ok
            || !len_ok
            || bd.off < dir_bytes
            || !range_within(bd.off, u64::from(bd.comp_len), sr.len)
        {
            return Err(corrupt_err(format!("Section 0x{:04x} block {bu} descriptor is invalid.", sr.tag)));
        }
    }
    STAT_DIR_OPENS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: `dir` is the start of the allocation above.
    unsafe { dir.write(opened) };
    Ok(dir)
}
fn block_key(rel: &HostRel, sec: PartSection<'_>, dir: &CSecBlockDir, budget: usize) -> Option<SfbsBlockKey> {
    if budget >= dir.hdr.block_size as usize { blk_cache::key_prefix(rel, sec) } else { None }
}
pub(crate) fn blocked_read_slice(
    rel: &HostRel,
    sec: PartSection<'_>,
    dir: &CSecBlockDir,
    mut off: u64,
    mut dst: &mut [u8],
) -> Result<(), SiftError> {
    check_sec_bounds(sec.entry().tag, off, dst.len() as u64, dir.hdr.raw_len)?;
    let budget = blk_cache::current_budget();
    let mut cache_key = block_key(rel, sec, dir, budget);
    let blk_sz = u64::from(dir.hdr.block_size);
    while !dst.is_empty() {
        let blk = (off / blk_sz) as u32;
        let in_blk = (off % blk_sz) as usize;
        let blk_raw = dir.descs()[blk as usize].raw_len as usize;
        let take = dst.len().min(blk_raw - in_blk);
        let (out, rest) = core::mem::take(&mut dst).split_at_mut(take);
        let from = in_blk..in_blk + take;
        if dir.with_cached(blk, |raw| out.copy_from_slice(&raw[from.clone()])).is_some() {
        } else if let Some(ref mut key) = cache_key {
            key.blk_idx = blk;
            if blk_cache::get_slice(key, in_blk, out, budget) {
                STAT_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            } else {
                let mut raw: Box<[u8]> = vec![0u8; blk_raw].into_boxed_slice();
                decode_one_block(rel, sec, dir, blk, &mut raw)?;
                out.copy_from_slice(&raw[from]);
                blk_cache::insert_block(rel, *key, raw, budget);
            }
        } else {
            with_decoded_block(rel, sec, dir, blk, |raw| out.copy_from_slice(&raw[from]))?;
        }
        dst = rest;
        off += take as u64;
    }
    Ok(())
}

#[inline]
pub(crate) fn check_sec_bounds(tag: u16, off: u64, len: u64, limit: u64) -> Result<(), SiftError> {
    if range_within(off, len, limit) {
        Ok(())
    } else {
        Err(corrupt_err(format!("A read of {len} bytes at {off} is past the {limit} bytes of section 0x{tag:04x}.")))
    }
}

fn slice_of(tag: u16, bytes: &[u8], off: u64, len: u64) -> Result<&[u8], SiftError> {
    check_sec_bounds(tag, off, len, bytes.len() as u64)?;
    Ok(&bytes[off as usize..(off + len) as usize])
}

/// Zero-copy fast path for reading a contiguous slice `[off, off + len)` from a
/// part section when it is already in memory (decoded section, inline section,
/// or a single 64 KiB `SFBS` block). Returns `Ok(None)` if the slice spans
/// multiple blocks, is uncompressed on disk, or the blocked directory is not
/// yet opened.
pub(crate) fn try_with_part_sec_slice<T>(
    rel: &HostRel,
    part: PartViewRef<'_>,
    sec_tag: u16,
    off: u64,
    len: u64,
    f: impl FnOnce(&[u8]) -> Result<T, SiftError>,
) -> Result<Option<T>, SiftError> {
    let Some(sec) = part.section(sec_tag).filter(|_| len > 0) else { return Ok(None) };
    let (sr, len_u) = (sec.entry(), len as usize);
    if let Some(bytes) = sec.kept() {
        return f(slice_of(sr.tag, bytes, off, len)?).map(Some);
    }
    if (sr.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
        let Some(dir) = sec.open_blocked_dir() else { return Ok(None) };
        check_sec_bounds(sr.tag, off, len, dir.hdr.raw_len)?;
        let blk_sz = u64::from(dir.hdr.block_size);
        let blk = (off / blk_sz) as u32;
        let in_blk = (off % blk_sz) as usize;
        let blk_raw = dir.descs()[blk as usize].raw_len as usize;
        if in_blk.saturating_add(len_u) > blk_raw {
            return Ok(None);
        }
        let from = in_blk..in_blk + len_u;
        let budget = blk_cache::current_budget();
        if dir.cached(blk).is_none()
            && let Some(mut key) = block_key(rel, sec, dir, budget)
        {
            key.blk_idx = blk;
            let decode = |dst: &mut [u8]| decode_one_block(rel, sec, dir, blk, dst);
            let found = blk_cache::with_cached_block(rel, key, blk_raw, budget, decode, |raw| f(&raw[from]))?;
            if matches!(found, Some((_, true))) {
                STAT_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            }
            return Ok(found.map(|(out, _)| out));
        }
        return with_decoded_block(rel, sec, dir, blk, |raw| f(&raw[from]))?.map(Some);
    }
    if (sr.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
        let Some(key) = blk_cache::key_prefix(rel, sec) else { return Ok(None) };
        let decode = |dst: &mut Vec<u8>| decode_small_compressed_section(rel, sec, dst);
        return blk_cache::with_cached_section(rel, key, blk_cache::current_budget(), decode, |raw| {
            f(slice_of(sr.tag, raw, off, len)?)
        });
    }
    sec.inline_stored()?.map(|raw| f(slice_of(sr.tag, raw, off, len)?)).transpose()
}
/// All bytes of a blocked section, decoded into `cx`.
pub(crate) fn blocked_decompress_all(
    rel: &HostRel,
    sec: PartSection<'_>,
    dir: &CSecBlockDir,
    cx: &HostMemCtx,
) -> Result<*mut [u8], SiftError> {
    let data = alloc_bytes(Some(cx), dir.hdr.raw_len as usize)?;
    let budget = blk_cache::current_budget();
    let mut cache_key = block_key(rel, sec, dir, budget);
    // SAFETY: the memory was just allocated and nothing else names it.
    let blocks = unsafe { &mut *data }.chunks_mut(dir.hdr.block_size as usize);
    for (blk, at) in (0..dir.hdr.nblocks).zip(blocks) {
        check_interrupts()?;
        if dir.with_cached(blk, |raw| at.copy_from_slice(raw)).is_some() {
            continue;
        }
        if let Some(ref mut key) = cache_key {
            key.blk_idx = blk;
            if blk_cache::get_slice(key, 0, at, budget) {
                STAT_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        }
        decode_one_block(rel, sec, dir, blk, at)?;
    }
    Ok(data)
}
/// Reads every byte of a blocked section and compares all of its checksums.
pub(crate) fn check_blocked_section(rel: &HostRel, sec: PartSection<'_>) -> Result<(), SiftError> {
    let sr = sec.entry();
    if (sr.flags & SIFT_SEC_FLAG_NO_CRC) == 0 {
        let mut h = Crc32cHasher::new();
        let mut buf = vec![0u8; SIFT_SEC_BLOCK_SIZE as usize];
        for off in (0..sr.len).step_by(SIFT_SEC_BLOCK_SIZE as usize) {
            let n = u64::from(SIFT_SEC_BLOCK_SIZE).min(sr.len - off) as usize;
            check_interrupts()?;
            sec.read_stored(rel, off, &mut buf[..n])?;
            h.update(&buf[..n]);
        }
        if h.finalize() != sr.crc32c {
            return Err(corrupt_err(format!("Section 0x{:04x} of the part does not match its checksum.", sr.tag)));
        }
    }
    let dir = blocked_dir_open(rel, sec, sec.part().context())?;
    // SAFETY: the directory was just made for this check alone.
    let opened = unsafe { &*dir };
    let mut scratch = vec![0u8; opened.hdr.block_size as usize];
    let checked = opened.descs().iter().enumerate().try_for_each(|(blk, bd)| {
        check_interrupts()?;
        decode_one_block(rel, sec, opened, blk as u32, &mut scratch[..bd.raw_len as usize])
    });
    // SAFETY: nothing uses the directory after the check.
    unsafe { pg_free(dir.cast_mut()) };
    checked
}
/// The length of a section after decompression, read from its header alone.
pub fn section_decoded_size(rel: &HostRel, sec: PartSection<'_>) -> Result<u64, SiftError> {
    let sr = sec.entry();
    if (sr.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
        return Ok(read_blocked_hdr(rel, sec)?.raw_len);
    }
    if (sr.flags & SIFT_SEC_FLAG_COMPRESSED) == 0 {
        return Ok(sr.len);
    }
    let chdr = SiftSecCompression::decode(&read_hdr::<COMP_HDR_SIZE>(rel, sec, "compression")?)?;
    check_comp_hdr(sr, &chdr)?;
    Ok(chdr.raw_len)
}
/// The decoded bytes of a compressed section, in `cx`.
pub(crate) fn decompress_section(sr: &CSecDirEntry, stored: &[u8], cx: &HostMemCtx) -> Result<*mut [u8], SiftError> {
    let hdr = SiftSecCompression::decode(stored)?;
    check_comp_hdr(sr, &hdr)?;
    let data = alloc_bytes(Some(cx), hdr.raw_len as usize)?;
    // SAFETY: the memory was just allocated and nothing else names it.
    decompress(sr.tag, u16::from(hdr.alg), &stored[COMP_HDR_SIZE..], unsafe { &mut *data })?;
    Ok(data)
}
/// Decodes the first `dst.len()` bytes of a compressed section.
pub(crate) fn decompress_prefix(sr: &CSecDirEntry, stored: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
    let hdr = SiftSecCompression::decode(stored)?;
    check_comp_hdr(sr, &hdr)?;
    let comp = &stored[COMP_HDR_SIZE..];
    // SAFETY: both slices are borrowed for the call.
    let decoded = dst.len() as u64 <= hdr.raw_len
        && unsafe {
            crate::host::sift_colz_decompress_prefix(
                c_int::from(hdr.alg),
                comp.as_ptr().cast(),
                comp.len(),
                dst.as_mut_ptr().cast(),
                dst.len(),
            )
        };
    if !decoded {
        return Err(corrupt_err(format!("Section 0x{:04x} could not be decompressed.", sr.tag)));
    }
    Ok(())
}
pub fn sift_rs_part_prepare_sections(
    secs: &mut [CCrcSecInput],
    _nsec: c_int,
    hdr_ver: u16,
    fmt21_flags: &mut u32,
    req_compat_out: &mut u64,
    cx_out: &mut *mut HostMemCtx,
) -> Result<(), SiftError> {
    let s = secs;
    for sec in s.iter_mut() {
        if hdr_ver < SIFT_PARTHDR_VERSION_2_1 && sec.tag == SEC_GRANULE_SOURCE_GENS {
            sec.tag = SEC_COMPACT_SOURCE_GENS;
        }
    }
    sift_host::sort::sort_by_key(&mut s[..], |x| x.tag);
    let mut req_compat = 0u64;
    for i in 0..s.len() {
        if i > 0 && s[i].tag == s[i - 1].tag {
            return Err(invalid_err(format!("sift: section 0x{:04x} given twice", s[i].tag)));
        }
        #[cfg(not(feature = "testing"))]
        if !section_known(s[i].tag) {
            return Err(invalid_err(format!("sift: unknown section tag 0x{:04x}", s[i].tag)));
        }
        #[cfg(feature = "testing")]
        let _ = section_known(s[i].tag);
        if !section_flags_allowed(s[i].tag, s[i].flags) {
            return Err(invalid_err(format!("sift: section 0x{:04x} has invalid flags 0x{:x}", s[i].tag, s[i].flags)));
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
        let allow_f24 =
            hdr_ver >= SIFT_PARTHDR_VERSION_2_4 && sift_f2d_format_version() >= c_int::from(SIFT_F2_FMT_2_4);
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
    *req_compat_out = req_compat;
    *cx_out = compressed;
    Ok(())
}
pub unsafe fn sift_rs_part_publish_caps(
    rel: Option<&sift_abi::HostRel>,
    hdr_ver: u16,
    fmt21_flags: u32,
    req_compat: u64,
) -> Result<(), SiftError> {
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
        let Some(rel) = rel else { return Ok(()) };
        if add_bits == 0 || rel.blocks()? == 0 {
            return Ok(());
        }
        let Some((fmt_minor, compat_flags, f25_allowed)) = sift_f2d_meta_read_f2(Some(rel))? else {
            return Ok(());
        };
        let target_minor = if (req_compat & SIFT_F25_PAG2_SEEK) != 0 && f25_allowed && fmt_minor >= SIFT_F2_FMT_2_4 {
            SIFT_F2_FMT_2_5
        } else if (fmt21_flags & SIFT_PART_F24_COMPACT_VERS) != 0
            || (req_compat & (SIFT_F24_MERGEABLE_STATS | SIFT_F24_PREAGG_CELL_COUNTS | SIFT_F25_PAG2_SEEK)) != 0
        {
            SIFT_F2_FMT_2_4
        } else if (fmt21_flags & SIFT_PART_F24_BLOCKED_SEC) != 0 {
            SIFT_F2_FMT_2_3
        } else if hdr_ver >= SIFT_PARTHDR_VERSION_2_1 && (add_bits & !(SIFT_F24_PAG2_COMPACT | SIFT_F24_SOA_PAG2)) != 0
        {
            SIFT_F2_FMT_2_1
        } else {
            SIFT_F2_FMT_2_0
        };
        if (compat_flags & add_bits) != add_bits || (target_minor >= SIFT_F2_FMT_2_5 && fmt_minor < target_minor) {
            sift_f2d_meta_upgrade_minor_try(rel, target_minor, add_bits)?;
        }
        Ok(())
    }
}

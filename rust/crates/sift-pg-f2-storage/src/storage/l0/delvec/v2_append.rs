use crate::f2::storage::abi::base::sift_f2d_alloc_huge;
use crate::f2::storage::abi::base::{CExtent, CPartDesc};
use crate::f2::storage::abi::granule::sift_f2d_gran_part_desc_crc;
use crate::f2::storage::common::{corrupt_err, scope_alloc};
use crate::f2::storage::l0::delvec::{
    CDvAppend, CDvCoverage, CDvDeltaChunkHdr, CDvDeltaChunkHdr32, CDvHeaderData, CDvImage, CDvMark,
    INVALID_BLOCK_NUMBER, MAX_GENERIC_XLOG_PAGES, SIFT_DV_BITMAP_BYTES, SIFT_DV_DELTA_MAGIC, SIFT_DV_DELTA_MAGIC32,
    SIFT_DV_DELTA_MAX_MARKS, SIFT_DV_DELTA_SETTLED, SIFT_DV_FLAG_ALL_SETTLED, SIFT_DV_FLAG_DELTA_TAIL,
    SIFT_DV_FLAG_HAS_XMAX, SIFT_DV_MAGIC, SIFT_FSM_MAX_EXTENT, SIFT_PAGE_PAYLOAD, dv_hdr_is_v2, dv_hdr_ver_ok,
    payload_bytes, payload_page, read_dv_page, sift_r3_dv_phase_visit, sift_r3_dv_stream_untailed_try,
    sift_r3_dv_write_delta_try, sift_r3_dv_xid_fxid_at,
};
use crate::f2::storage::l0::delvec_wire::sift_dvd_base_crc;
use crate::f2::storage::l0::ops::pg::calls::next_fxid;
use core::ffi::c_char;
use core::ptr;
use sift_abi::xid::fxid_older;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
fn read_cov_pages(rel: &HostRel, first_blk: u32, dv_gen: u64, dst: &mut [u8]) -> Result<(), SiftError> {
    unsafe {
        sift_r3_dv_phase_visit(0);
        let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
        for (page_no, chunk) in dst.chunks_mut(SIFT_PAGE_PAYLOAD).enumerate() {
            let blk = (first_blk as u64 + page_no as u64) as u32;
            let used = read_dv_page(rel, blk, dv_gen, &mut page_buf)?.0;
            let take = chunk.len();
            if (used as usize) < take {
                return Err(corrupt_err(format!("Block {blk}: truncated v2 deletion vector coverage page.")));
            }
            chunk.copy_from_slice(&page_buf[..take]);
        }
        Ok(())
    }
}
fn dv_read_coverage_impl<T>(
    rel: &HostRel,
    d: &CSiftPartDesc,
    read: impl FnOnce(&[u8], u32) -> Result<T, SiftError>,
) -> Result<Option<T>, SiftError> {
    unsafe {
        sift_r3_dv_phase_visit(1);
        let (dv_blk, dv_gen) = (d.dv_blk, d.dv_gen);
        if dv_blk == INVALID_BLOCK_NUMBER {
            return Ok(None);
        }
        let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
        let mut used = read_dv_page(rel, dv_blk, dv_gen, &mut page_buf)?.0;
        let hsz = core::mem::size_of::<CDvHeaderData>();
        let csz = core::mem::size_of::<CDvCoverage>();
        let hcopy = ptr::read_unaligned(page_buf.as_ptr().cast::<CDvHeaderData>());
        if hcopy.magic != SIFT_DV_MAGIC || !dv_hdr_ver_ok(&hcopy) {
            return Err(corrupt_err(format!("Block {dv_blk}: deletion vector has invalid magic or version.")));
        }
        if !dv_hdr_is_v2(&hcopy) {
            return Ok(None);
        }
        let mut data_blk = dv_blk;
        if hcopy.nextents > 1 {
            let esz = core::mem::size_of::<CExtent>();
            if (used as usize) < hsz + esz {
                return Err(corrupt_err(format!(
                    "Block {dv_blk}: multi-extent v2 deletion vector directory is truncated."
                )));
            }
            let first_ext = ptr::read_unaligned(page_buf.as_ptr().add(hsz).cast::<CExtent>());
            data_blk = first_ext.start;
            used = read_dv_page(rel, data_blk, dv_gen, &mut page_buf)?.0;
        }
        let expect_nwords = (hcopy.ngranules as u64).div_ceil(64);
        let need_bytes = (hsz as u64) + (csz as u64) + expect_nwords * 8;
        let mut raw;
        let data = if need_bytes <= SIFT_PAGE_PAYLOAD as u64 {
            if (used as u64) < need_bytes {
                return Err(corrupt_err(format!(
                    "Block {data_blk}: v2 deletion vector coverage exceeds page used bytes."
                )));
            }
            &page_buf[..need_bytes as usize]
        } else {
            raw = vec![0u8; need_bytes as usize];
            read_cov_pages(rel, data_blk, dv_gen, &mut raw)?;
            &raw[..]
        };
        let cov = sift_f2_l0::delvec::DvCoverage::decode(&data[hsz..])?;
        if cov.coverage_flags != 0 || cov.nwords as u64 != expect_nwords || cov.entries_off as u64 != need_bytes {
            return Err(corrupt_err(format!("Block {data_blk}: v2 deletion vector coverage header mismatch.")));
        }
        let bits = &data[hsz + csz..];
        let crc = if bits.is_empty() { 0 } else { sift_f2_wire::page::crc32c(bits) };
        if crc != cov.bitmap_crc {
            return Err(corrupt_err(format!(
                "Block {data_blk}: v2 deletion vector coverage bitmap checksum mismatch."
            )));
        }
        read(bits, hcopy.stream_len).map(Some)
    }
}
pub(super) fn dv_v2_dirty_granules_impl(
    rel: &HostRel,
    d: &CSiftPartDesc,
    nwords: usize,
    dirty_bits: Option<&mut [u64]>,
) -> Result<Option<u32>, SiftError> {
    unsafe { sift_r3_dv_phase_visit(2) };
    dv_read_coverage_impl(rel, d, |bits, _| {
        let words = bits.as_chunks::<8>().0.iter().copied().map(u64::from_ne_bytes).take(nwords);
        if let Some(dirty) = dirty_bits.filter(|_| !bits.is_empty()) {
            for (dst, word) in dirty.iter_mut().zip(words) {
                *dst |= word;
            }
            Ok(dirty.iter().map(|word| word.count_ones()).sum())
        } else {
            Ok(words.map(u64::count_ones).sum())
        }
    })
}
fn note_xid(h: &mut CDvHeaderData, xid: u32, next: u64) {
    if xid != 0 {
        let f = sift_r3_dv_xid_fxid_at(next, xid);
        h.xid_min = fxid_older(h.xid_min, f);
        if f > h.xid_max {
            h.xid_max = f;
        }
        h.flags = (h.flags | SIFT_DV_FLAG_HAS_XMAX) & !SIFT_DV_FLAG_ALL_SETTLED;
    }
}
fn encode_chunks(out: &mut Vec<u8>, h: &mut CDvHeaderData, marks: &mut [CDvMark], room: usize) -> bool {
    let next = next_fxid();
    sift_host::sort::sort_by(&mut marks[..], &mut |a, b| {
        a.granule
            .cmp(&b.granule)
            .then_with(|| a.xmax.cmp(&b.xmax))
            .then_with(|| a.cmax.cmp(&b.cmax))
            .then_with(|| a.row.cmp(&b.row))
    });
    let mut seen = [0u8; SIFT_DV_BITMAP_BYTES];
    let mut rows = [0u16; SIFT_DV_DELTA_MAX_MARKS];
    let mut granule = u32::MAX;
    let mut from = 0usize;
    while from != marks.len() {
        let m = marks[from];
        if m.granule != granule {
            granule = m.granule;
            seen.fill(0);
        }
        let mut count = 0usize;
        for mk in marks[from..]
            .iter()
            .take(SIFT_DV_DELTA_MAX_MARKS)
            .take_while(|mk| mk.granule == m.granule && mk.xmax == m.xmax && mk.cmax == m.cmax)
        {
            let row = mk.row as usize;
            from += 1;
            let bit = 1u8 << (row & 7);
            if (seen[row >> 3] & bit) != 0 {
                return false;
            }
            seen[row >> 3] |= bit;
            rows[count] = row as u16;
            count += 1;
        }
        let row_bytes = (count * 2 + 3) & !3;
        let bytes = if m.granule > u16::MAX as u32 {
            core::mem::size_of::<CDvDeltaChunkHdr32>() + row_bytes
        } else {
            core::mem::size_of::<CDvDeltaChunkHdr>() + row_bytes
        };
        if out.len() + bytes > room {
            return false;
        }
        let cmax = if m.xmax != 0 { m.cmax } else { 0 };
        let cflags = if m.xmax != 0 { 0 } else { SIFT_DV_DELTA_SETTLED };
        fn push_pod<T>(out: &mut Vec<u8>, v: &T) {
            let sl = unsafe {
                sift_pg_base::guard::opt_slice(core::ptr::from_ref(v).cast::<u8>(), core::mem::size_of::<T>())
            };
            out.extend_from_slice(sl);
        }
        if m.granule <= u16::MAX as u32 {
            let c = CDvDeltaChunkHdr {
                magic: SIFT_DV_DELTA_MAGIC,
                granule_id: m.granule as u16,
                nmarks: count as u16,
                chunk_flags: cflags,
                xmax: m.xmax,
                cmax,
            };
            push_pod(out, &c);
        } else {
            let c = CDvDeltaChunkHdr32 {
                magic: SIFT_DV_DELTA_MAGIC32,
                nmarks: count as u16,
                granule_id: m.granule,
                chunk_flags: cflags,
                pad: 0,
                xmax: m.xmax,
                cmax,
            };
            push_pod(out, &c);
        }
        for &r in &rows[..count] {
            out.extend_from_slice(&r.to_ne_bytes());
        }
        if (count & 1) != 0 {
            out.extend_from_slice(&[0u8, 0u8]);
        }
        note_xid(h, m.xmax, next);
    }
    true
}
#[cfg(feature = "testing")]
pub fn test_baseline_tail(base: &[u8]) -> Result<Vec<u8>, SiftError> {
    use super::SIFT_DV_ARRAY16;
    use crate::storage::l0::ops::pg::calls::top_xid;
    use sift_f2_l0::delvec_codec::dv_base_crc;
    fn chunk<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N], SiftError> {
        bytes
            .get(at..at + N)
            .ok_or_else(|| SiftError::invariant("short test baseline"))?
            .try_into()
            .map_err(|_| SiftError::invariant("short test baseline"))
    }
    fn put(bytes: &mut [u8], at: usize, raw: &[u8]) -> Result<(), SiftError> {
        bytes
            .get_mut(at..at + raw.len())
            .ok_or_else(|| SiftError::invariant("short test baseline"))?
            .copy_from_slice(raw);
        Ok(())
    }
    let mut h = CDvHeaderData {
        version: u16::from_ne_bytes(chunk(base, core::mem::offset_of!(CDvHeaderData, version))?),
        flags: u16::from_ne_bytes(chunk(base, core::mem::offset_of!(CDvHeaderData, flags))?),
        ngranules: u32::from_ne_bytes(chunk(base, core::mem::offset_of!(CDvHeaderData, ngranules))?),
        xid_min: u64::from_ne_bytes(chunk(base, core::mem::offset_of!(CDvHeaderData, xid_min))?),
        xid_max: u64::from_ne_bytes(chunk(base, core::mem::offset_of!(CDvHeaderData, xid_max))?),
        ndirty_granules: u32::from_ne_bytes(chunk(base, core::mem::offset_of!(CDvHeaderData, ndirty_granules))?),
        stream_len: u32::from_ne_bytes(chunk(base, core::mem::offset_of!(CDvHeaderData, stream_len))?),
        pad: u32::from_ne_bytes(chunk(base, core::mem::offset_of!(CDvHeaderData, pad))?),
        ..Default::default()
    };
    let at = super::dv_entries_off(&h, base)?;
    let granule = u32::from_ne_bytes(chunk(base, at + core::mem::offset_of!(super::CDvGranuleEntry, granule_id))?);
    let kind = u16::from_ne_bytes(chunk(base, at + core::mem::offset_of!(super::CDvGranuleEntry, kind))?);
    let ndead = u16::from_ne_bytes(chunk(base, at + core::mem::offset_of!(super::CDvGranuleEntry, ndead))?);
    let payload_off = u32::from_ne_bytes(chunk(base, at + core::mem::offset_of!(super::CDvGranuleEntry, payload_off))?);
    if h.ndirty_granules != 1 || kind != SIFT_DV_ARRAY16 || ndead != 2 {
        return Err(SiftError::invariant("expected two settled test deletes in one granule"));
    }
    let row = u16::from_ne_bytes(chunk(base, payload_off as usize + 2)?);
    let mark = CDvMark { granule, row, xmax: top_xid()?, ..Default::default() };
    let mut bytes = base.to_vec();
    h.pad = h.stream_len;
    h.flags |= SIFT_DV_FLAG_DELTA_TAIL;
    if !encode_chunks(&mut bytes, &mut h, &mut [mark], usize::MAX) {
        return Err(SiftError::invariant("cannot encode test delete"));
    }
    h.stream_len = bytes.len() as u32;
    put(&mut bytes, at + core::mem::offset_of!(super::CDvGranuleEntry, ndead), &1u16.to_ne_bytes())?;
    h.crc32c = dv_base_crc(&bytes, base.len())?;
    put(&mut bytes, core::mem::offset_of!(CDvHeaderData, flags), &h.flags.to_ne_bytes())?;
    put(&mut bytes, core::mem::offset_of!(CDvHeaderData, crc32c), &h.crc32c.to_ne_bytes())?;
    put(&mut bytes, core::mem::offset_of!(CDvHeaderData, xid_min), &h.xid_min.to_ne_bytes())?;
    put(&mut bytes, core::mem::offset_of!(CDvHeaderData, xid_max), &h.xid_max.to_ne_bytes())?;
    put(&mut bytes, core::mem::offset_of!(CDvHeaderData, stream_len), &h.stream_len.to_ne_bytes())?;
    put(&mut bytes, core::mem::offset_of!(CDvHeaderData, pad), &h.pad.to_ne_bytes())?;
    Ok(bytes)
}
pub unsafe fn sift_r3_dv_prepare_delta(
    d: &CSiftPartDesc,
    img: &CDvImage,
    marks: &[CDvMark],
    cx: *mut HostMemCtx,
) -> Result<*mut CDvAppend, SiftError> {
    unsafe {
        sift_r3_dv_phase_visit(3);
        let (dv_blk, dv_nblocks) = (d.dv_blk, d.dv_nblocks);
        if dv_nblocks > SIFT_FSM_MAX_EXTENT as u32 {
            return Ok(ptr::null_mut());
        }
        let base = img.bytes();
        let mut h = *img.header();
        let oldlen = h.stream_len;
        let first = 1u64.max(payload_page(oldlen as u64));
        let limit =
            (u32::MAX as u64).min(payload_bytes((dv_nblocks as u64).min(first + (MAX_GENERIC_XLOG_PAGES as u64) - 1)));
        let pad = (((oldlen as u64 + 3) & !3) - oldlen as u64) as usize;
        let is_v2 = dv_hdr_is_v2(&h);
        let hsz = core::mem::size_of::<CDvHeaderData>();
        let csz = core::mem::size_of::<CDvCoverage>();
        let (mut cov, mut cov_bytes) = (CDvCoverage::default(), 0usize);
        if is_v2 {
            sift_pg_base::guard::copy_opt(base[hsz..hsz + csz].as_ptr(), (&raw mut cov).cast::<u8>(), csz);
            cov_bytes = (cov.nwords as usize) * 8;
            if (hsz + csz + cov_bytes) as u64 > (SIFT_PAGE_PAYLOAD as u64) {
                return Ok(ptr::null_mut());
            }
        }
        if (dv_blk as u64) + (dv_nblocks as u64) > INVALID_BLOCK_NUMBER as u64 {
            return Err(corrupt_err(format!("The deletion vector extent at block {dv_blk} is outside the relation.")));
        }
        if (oldlen as u64) + (pad as u64) + (marks.len() as u64) * 2 > limit {
            return Ok(ptr::null_mut());
        }
        let mut tail = vec![0u8; pad];
        let mut sorted = marks.to_vec();
        if !encode_chunks(&mut tail, &mut h, &mut sorted, (limit - oldlen as u64) as usize) {
            return Ok(ptr::null_mut());
        }
        let mut dirty_words = vec![0u64; cov_bytes.div_ceil(8)];
        let dirty_ptr = dirty_words.as_mut_ptr().cast::<u8>();
        if is_v2 && cov_bytes > 0 {
            sift_pg_base::guard::copy_opt(base[hsz + csz..hsz + csz + cov_bytes].as_ptr(), dirty_ptr, cov_bytes);
            for m in &sorted {
                if m.granule < h.ngranules {
                    let wi = (m.granule >> 6) as usize;
                    if wi < dirty_words.len() {
                        dirty_words[wi] |= 1u64 << (m.granule & 63);
                    }
                }
            }
            cov.bitmap_crc = sift_f2d_gran_part_desc_crc(dirty_ptr, cov_bytes);
        }
        h.ndead_total += marks.len() as u64;
        h.stream_len += tail.len() as u32;
        if (h.flags & SIFT_DV_FLAG_DELTA_TAIL) == 0 {
            let base_pad = oldlen as usize + pad;
            let mut bytes = vec![0u8; base_pad];
            h.flags |= SIFT_DV_FLAG_DELTA_TAIL;
            h.pad = base_pad as u32;
            bytes[..oldlen as usize].copy_from_slice(&base[..oldlen as usize]);
            h.crc32c = sift_dvd_base_crc(bytes.as_ptr().cast::<c_char>(), h.pad);
        }
        let hdr_off = 100usize; // offsetof(SiftDvAppend, data) == 100
        let app = sift_f2d_alloc_huge(cx.as_ref(), hdr_off + cov_bytes + tail.len(), false)?.cast::<CDvAppend>();
        let app_hdr = CDvAppend { header: h, cov, oldlen, has_cov: is_v2, _pad: [0; 3], cov_bytes: cov_bytes as u32 };
        {
            sift_pg_base::guard::copy_opt((&raw const app_hdr).cast::<u8>(), app.cast::<u8>(), hdr_off);
            let data = app.cast::<u8>().add(hdr_off);
            if cov_bytes > 0 {
                sift_pg_base::guard::copy_opt(dirty_ptr, data, cov_bytes);
            }
            if !tail.is_empty() {
                sift_pg_base::guard::write_slice(data.add(cov_bytes), tail.as_ref());
            }
        }
        Ok(app)
    }
}
pub unsafe fn sift_r3_dv_read_coverage(
    rel: &HostRel,
    d: &CSiftPartDesc,
    bits_out: &mut *mut u64,
    nwords_out: &mut u32,
    stream_len_out: &mut u32,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *bits_out = ptr::null_mut();
            *nwords_out = 0;
            *stream_len_out = 0;
            *ok_out = dv_read_coverage_impl(rel, d, |bits, len| {
                if !bits.is_empty() {
                    let dst = scope_alloc(bits.len(), false)?.cast::<u8>();
                    sift_pg_base::guard::write_slice(dst, bits);
                    *bits_out = dst.cast();
                }
                *nwords_out = (bits.len() / 8) as u32;
                *stream_len_out = len;
                Ok(())
            })?
            .is_some();
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_dv_write_delta(
    rel: *mut HostRel,
    d: *const CPartDesc,
    append: *const CDvAppend,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || sift_r3_dv_write_delta_try(&*rel, d, append)) }
}
pub unsafe fn sift_dv_stream_untailed(p_0: *mut HostRel, p_1: u32, p_2: *mut u32) -> bool {
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, false, |out, eb| {
            crate::guard::run_ffi(eb, || {
                (*p_2, *out) = sift_r3_dv_stream_untailed_try(&*p_0, p_1)?;
                Ok(())
            })
        })
    }
}

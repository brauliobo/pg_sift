use super::dv_delta::*;
use super::*;
use crate::f2::storage::abi::base::{CGranuleDesc, CPartDesc, sift_f2d_alloc_huge};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::common::{corrupt_err, raw_slice, scope_alloc, scope_free};
use crate::f2::storage::l0::delvec::dv::dv_read_stream_impl;
use crate::f2::storage::l0::delvec::v2_append::dv_v2_dirty_granules_impl;
use crate::f2::storage::l0::delvec_wire::sift_dvd_check_stream;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
#[derive(Debug)]
pub struct SiftR3DvdDeserializeArgs {
    pub bytes: *const c_char,
    pub len: u32,
    pub part_gen: u64,
    pub dv_gen: u64,
    pub granule_rows: *const u16,
    pub ops: *const CDvOps,
    pub why: *mut *const c_char,
    pub out: *mut *mut CDv,
}
pub unsafe fn sift_r3_dvd_deserialize(
    SiftR3DvdDeserializeArgs { bytes, len, part_gen, dv_gen, granule_rows, ops, why, out }: SiftR3DvdDeserializeArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut base_len = 0u32;
        let mut error = sift_dvd_check_stream(bytes, len, part_gen, dv_gen, &mut base_len);
        if !error.is_null() {
            *why = error;
            *out = ptr::null_mut();
            return Ok(());
        }
        let h = &*bytes.cast::<CDvHeaderData>();
        let stream = raw_slice(bytes.cast::<u8>(), len as usize);
        let (base, tail) = stream.split_at(base_len as usize);
        let entries =
            raw_slice(bytes.add(dv_entries_off(h, base)?).cast::<CDvGranuleEntry>(), h.ndirty_granules as usize);
        let granule_rows = raw_slice(granule_rows, h.ngranules as usize);
        let dv = scope_alloc(core::mem::size_of::<CDv>(), true)?.cast::<CDv>();
        let gcap = h.ndirty_granules.max(1) as usize;
        let cx = sift_r3_mcxt_current();
        let gran = match sift_f2d_alloc_huge(cx, gcap * core::mem::size_of::<CDvGran>(), true) {
            Ok(p) => p,
            Err(e) => {
                scope_free(dv);
                return Err(e);
            }
        };
        (*dv).part_gen = part_gen;
        (*dv).dv_gen = dv_gen;
        (*dv).ngranules = h.ngranules;
        (*dv).stream_flags = h.flags;
        (*dv).stream_xid_max = h.xid_max;
        (*dv).gran = gran.cast();
        for (i, entry) in entries.iter().enumerate() {
            if !error.is_null() {
                break;
            }
            let prev = entries[..i].last();
            let dst = &mut *(*dv).gran.add((*dv).ndirty as usize);
            error = dvd_read_granule_impl(dst, entry, prev, h, base, granule_rows)?;
            if error.is_null() {
                (*dv).ndirty += 1;
            }
        }
        if error.is_null() && base_len < len {
            error = dvd_read_tail_impl(&mut *dv, tail, granule_rows, &*ops)?;
        }
        if !error.is_null() {
            for i in 0..(*dv).ndirty as usize {
                let g = &*(*dv).gran.add(i);
                scope_free(g.rows);
                scope_free(g.xmax);
            }
            scope_free((*dv).gran);
            scope_free(dv);
            *why = error;
            *out = ptr::null_mut();
            return Ok(());
        }
        *why = error;
        *out = dv;
        Ok(())
    }
}

pub unsafe fn sift_r3_dvd_deserialize_packed(
    bytes: *const c_char,
    len: u64,
    nrows: u64,
    grow: u32,
    dir: *const CGranuleDesc,
    ops: *const CDvOps,
    why: *mut *const c_char,
    out: *mut *mut CDv,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *why = ERR_PACKED_ROWS.as_ptr();
        *out = ptr::null_mut();
        let hsz = core::mem::size_of::<CDvHeaderData>() as u64;
        if len < hsz {
            return Ok(());
        }
        let h = &*bytes.cast::<CDvHeaderData>();
        let head = (h.stream_len as u64) >= hsz && (h.flags & SIFT_DV_FLAG_DELTA_TAIL) == 0;
        let tail = if head { (h.ngranules as u64) * 2 } else { 0 };
        let packed = head && len == (h.stream_len as u64) + tail;
        let bare = head && !packed && dir.is_null() && len == h.stream_len as u64;
        if !packed && !bare && !(head && !dir.is_null() && len == h.stream_len as u64) {
            return Ok(());
        }
        let ng = h.ngranules as usize;
        let mut grows = vec![0u16; ng.max(1)];
        if packed {
            if tail > 0 {
                sift_pg_base::guard::copy_opt(
                    bytes.add(h.stream_len as usize).cast::<u8>(),
                    grows.as_mut_ptr().cast::<u8>(),
                    tail as usize,
                );
            }
        } else if bare
            && !bare_rows(
                h,
                sift_pg_base::guard::opt_slice(bytes.cast(), h.stream_len as usize),
                grow,
                nrows,
                &mut grows[..ng],
            )
        {
            return Ok(());
        }
        let mut rows = 0u64;
        for (g, grow_slot) in grows.iter_mut().enumerate().take(ng) {
            if !packed && !bare {
                *grow_slot = dir.byte_add(g * 64 + 12).cast::<u16>().read_unaligned();
            }
            let dir_nr =
                if !dir.is_null() { dir.byte_add(g * 64 + 12).cast::<u16>().read_unaligned() } else { *grow_slot };
            if *grow_slot == 0 || (*grow_slot as u32) > (SIFT_GRANULE_ROWS as u32) || *grow_slot != dir_nr {
                return Ok(());
            }
            rows += *grow_slot as u64;
        }
        if rows == nrows {
            sift_r3_dvd_deserialize(SiftR3DvdDeserializeArgs {
                bytes,
                len: h.stream_len,
                part_gen: h.part_gen,
                dv_gen: h.dv_gen,
                granule_rows: grows.as_ptr(),
                ops,
                why,
                out,
            })?;
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_dv_stamp(rel: &HostRel, dv_blk: u32, out: *mut CChainStamp) -> Result<(), sift_host::SiftError> {
    let st = dv_stamp_impl(rel, dv_blk)?;
    unsafe { *out = st };
    Ok(())
}
pub unsafe fn sift_r3_dv_part_ndead(
    rel: &HostRel,
    d: *const CPartDesc,
    out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let d = &*d.cast::<CSiftPartDesc>();
        let dv_blk = d.dv_blk;
        let res = if dv_blk != INVALID_BLOCK_NUMBER { dv_stamp_impl(rel, dv_blk)?.count } else { d.ndead };
        *out = res;
        Ok(())
    }
}
pub unsafe fn sift_r3_dv_refresh_desc(
    rel: *mut HostRel,
    d: *mut CPartDesc,
    out_len: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let d = &mut *d.cast::<CSiftPartDesc>();
        let dv_blk = d.dv_blk;
        if dv_blk == INVALID_BLOCK_NUMBER {
            *out_len = 0;
            return Ok(());
        }
        let dv_gen = d.dv_gen;
        let mut page = [0u8; SIFT_PAGE_PAYLOAD];
        let mut lsn = 0u64;
        let h = dv_head_page(&*rel, dv_blk, dv_gen, &mut page, &mut lsn)?;
        d.ndead = h.ndead_total;
        d.dv_max_xid = h.xid_max;
        let fl = d.flags;
        d.flags = (fl & !(SIFT_PART_FLAG_DV_SETTLED as u16))
            | if (h.flags & SIFT_DV_FLAG_ALL_SETTLED) != 0 { SIFT_PART_FLAG_DV_SETTLED as u16 } else { 0 };
        *out_len = h.stream_len;
        Ok(())
    }
}
pub unsafe fn sift_r3_dv_dirty_granules(
    rel: &HostRel,
    d: *const CPartDesc,
    granule_rows: *const u16,
    ngranules: u32,
    dirty_bits: *mut u64,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let d = &*d.cast::<CSiftPartDesc>();
        let dv_blk = d.dv_blk;
        if dv_blk == INVALID_BLOCK_NUMBER {
            *out = 0;
            return Ok(());
        }
        let words = ngranules.div_ceil(64) as usize;
        let dirty = (!dirty_bits.is_null()).then(|| sift_pg_base::guard::opt_slice_mut(dirty_bits, words));
        if let Some(cov_ndirty) = dv_v2_dirty_granules_impl(rel, d, words, dirty)? {
            *out = cov_ndirty;
            return Ok(());
        }
        let (dv_gen, dv_nblocks, part_gen) = (d.dv_gen, d.dv_nblocks, d.part_gen);
        let mut page = [0u8; SIFT_PAGE_PAYLOAD];
        let mut lsn = 0u64;
        let h = dv_head_page(rel, dv_blk, dv_gen, &mut page, &mut lsn)?;
        if dirty_bits.is_null() && (h.flags & SIFT_DV_FLAG_DELTA_TAIL) == 0 {
            *out = h.ndirty_granules;
            return Ok(());
        }
        if dv_nblocks > 1 {
            if granule_rows.is_null() {
                *out = h.ndirty_granules;
                return Ok(());
            }
            let mut slen = 0u32;
            let dv = dv_read_stream_impl(rel, d, granule_rows, &mut slen)?;
            if dv.is_null() {
                *out = 0;
                return Ok(());
            }
            let nd = (*dv).ndirty;
            for i in 0..nd as usize {
                let g = &mut *(*dv).gran.add(i);
                if !dirty_bits.is_null() && g.granule_id < ngranules {
                    *dirty_bits.add((g.granule_id >> 6) as usize) |= 1u64 << (g.granule_id & 63);
                }
                scope_free(g.rows);
                scope_free(g.xmax);
            }
            scope_free((*dv).gran);
            scope_free(dv);
            *out = nd as u32;
            return Ok(());
        }
        let nwords = (ngranules as usize).div_ceil(64);
        let mut owned = Vec::new();
        let bits = if dirty_bits.is_null() {
            owned.resize(nwords.max(1), 0u64);
            owned.as_mut_ptr()
        } else {
            dirty_bits
        };
        let hsz = core::mem::size_of::<CDvHeaderData>() as u64;
        let esz = core::mem::size_of::<CDvGranuleEntry>() as u64;
        let end = h.stream_len;
        let base_end = if (h.flags & SIFT_DV_FLAG_DELTA_TAIL) != 0 { h.pad } else { end };
        if (end as u64) > (SIFT_PAGE_PAYLOAD as u64) || hsz + (h.ndirty_granules as u64) * esz > base_end as u64 {
            return Err(corrupt_err(format!(
                "Block {dv_blk}: the deletion vector of part {part_gen} lists more granules than it holds."
            )));
        }
        let ent = page.as_ptr().add(hsz as usize).cast::<CDvGranuleEntry>();
        for i in 0..h.ndirty_granules as usize {
            let gid = ent.add(i).read_unaligned().granule_id;
            if gid < ngranules {
                *bits.add((gid >> 6) as usize) |= 1u64 << (gid & 63);
            }
        }
        if (h.flags & SIFT_DV_FLAG_DELTA_TAIL) != 0 {
            let mut pos = h.pad;
            while end > pos {
                let chunk = &page[pos as usize..end as usize];
                let c = sift_f2_l0::delvec_algo::dv_decode_delta_chunk_hdr(chunk)
                    .ok()
                    .filter(|c| c.total_bytes <= end - pos)
                    .ok_or_else(|| {
                        corrupt_err(format!(
                            "Block {dv_blk}: a chunk of the delta tail of part {part_gen} is cut off or has no magic."
                        ))
                    })?;
                if c.granule_id < ngranules {
                    *bits.add((c.granule_id >> 6) as usize) |= 1u64 << (c.granule_id & 63);
                }
                pos += c.total_bytes;
            }
        }
        let mut total = 0u32;
        for w in 0..nwords {
            total += (*bits.add(w)).count_ones();
        }
        *out = total;
        Ok(())
    }
}
pub unsafe fn sift_r3_dv_consolidate(
    rel: &HostRel,
    part_id: u64,
    key_lo: *const u8,
    out_total: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut total = 0;
        sift_r3_dv_consolidate_try(rel, part_id, key_lo, &mut total)?;
        *out_total = total;
        Ok(())
    }
}

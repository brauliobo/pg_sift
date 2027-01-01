use super::dv_delta::*;
use super::*;
use crate::f2::storage::abi::base::{CGranuleDesc, CPartDesc, sift_f2d_alloc_huge};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::common::{corrupt_err, raw_slice, scope_alloc, scope_free};
use crate::f2::storage::l0::delvec::dv::dv_read_stream_impl;
use crate::f2::storage::l0::delvec::v2_append::dv_v2_dirty_granules_impl;
use crate::f2::storage::l0::delvec_wire::sift_dvd_check_stream;
use core::ffi::c_char;
use core::ptr;
use sift_abi::HostRel;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
pub type DecodedDv = Result<core::ptr::NonNull<CDv>, &'static core::ffi::CStr>;
pub unsafe fn sift_r3_dvd_deserialize(
    stream: &[u8],
    part_gen: u64,
    dv_gen: u64,
    granule_rows: &[u16],
    ops: &CDvOps,
) -> Result<DecodedDv, sift_host::SiftError> {
    unsafe {
        let bytes = stream.as_ptr();
        let (base_len, entries_off) = match sift_dvd_check_stream(stream, part_gen, dv_gen) {
            Ok(checked) => checked,
            Err(reason) => return Ok(Err(reason)),
        };
        let mut error = ptr::null::<c_char>();
        let h = &*bytes.cast::<CDvHeaderData>();
        let (base, tail) = stream.split_at(base_len);
        let entries = raw_slice(bytes.add(entries_off).cast::<CDvGranuleEntry>(), h.ndirty_granules as usize);
        if granule_rows.len() < h.ngranules as usize {
            return Ok(Err(ERR_PACKED_ROWS));
        }
        let dv = scope_alloc(core::mem::size_of::<CDv>(), true)?.cast::<CDv>();
        let gcap = h.ndirty_granules.max(1) as usize;
        let cx = sift_r3_mcxt_current();
        let gran = match sift_f2d_alloc_huge(cx.as_ref(), gcap * core::mem::size_of::<CDvGran>(), true) {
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
        if error.is_null() && !tail.is_empty() {
            error = dvd_read_tail_impl(&mut *dv, tail, granule_rows, ops)?;
        }
        if !error.is_null() {
            for i in 0..(*dv).ndirty as usize {
                let g = &*(*dv).gran.add(i);
                scope_free(g.rows);
                scope_free(g.xmax);
            }
            scope_free((*dv).gran);
            scope_free(dv);
            return Ok(Err(core::ffi::CStr::from_ptr(error)));
        }
        Ok(Ok(core::ptr::NonNull::from(&mut *dv)))
    }
}
pub unsafe fn sift_r3_dvd_deserialize_packed(
    bytes: &[u8],
    nrows: u64,
    grow: u32,
    dir: Option<&[CGranuleDesc]>,
    ops: &CDvOps,
) -> Result<DecodedDv, sift_host::SiftError> {
    unsafe {
        let len = bytes.len() as u64;
        let hsz = core::mem::size_of::<CDvHeaderData>() as u64;
        if len < hsz {
            return Ok(Err(ERR_PACKED_ROWS));
        }
        let h = &*bytes.as_ptr().cast::<CDvHeaderData>();
        let head = (h.stream_len as u64) >= hsz && (h.flags & SIFT_DV_FLAG_DELTA_TAIL) == 0;
        let tail = if head { (h.ngranules as u64) * 2 } else { 0 };
        let packed = head && len == (h.stream_len as u64) + tail;
        let bare = head && !packed && dir.is_none() && len == h.stream_len as u64;
        if !packed && !bare && !(head && dir.is_some() && len == h.stream_len as u64) {
            return Ok(Err(ERR_PACKED_ROWS));
        }
        let ng = h.ngranules as usize;
        let mut grows = vec![0u16; ng.max(1)];
        if packed {
            if tail > 0 {
                sift_pg_base::guard::copy_opt(
                    bytes.as_ptr().add(h.stream_len as usize),
                    grows.as_mut_ptr().cast::<u8>(),
                    tail as usize,
                );
            }
        } else if bare && !bare_rows(h, &bytes[..h.stream_len as usize], grow, nrows, &mut grows[..ng]) {
            return Ok(Err(ERR_PACKED_ROWS));
        }
        let mut rows = 0u64;
        for (g, grow_slot) in grows.iter_mut().enumerate().take(ng) {
            let dir_nr = dir.map_or(*grow_slot, |dir| dir[g].nrows);
            if !packed && !bare {
                *grow_slot = dir_nr;
            }
            if *grow_slot == 0 || (*grow_slot as u32) > (SIFT_GRANULE_ROWS as u32) || *grow_slot != dir_nr {
                return Ok(Err(ERR_PACKED_ROWS));
            }
            rows += *grow_slot as u64;
        }
        if rows != nrows {
            return Ok(Err(ERR_PACKED_ROWS));
        }
        sift_r3_dvd_deserialize(&bytes[..h.stream_len as usize], h.part_gen, h.dv_gen, &grows, ops)
    }
}
pub(super) fn stream_granules(bytes: &[u8]) -> usize {
    if bytes.len() < core::mem::size_of::<CDvHeaderData>() {
        return 0;
    }
    sift_abi::bytes::u32_at(bytes, core::mem::offset_of!(CDvHeaderData, ngranules)) as usize
}
pub fn sift_r3_dv_stamp(rel: &HostRel, dv_blk: u32, out: &mut CChainStamp) -> Result<(), sift_host::SiftError> {
    *out = dv_stamp_impl(rel, dv_blk)?;
    Ok(())
}
pub fn sift_r3_dv_part_ndead(rel: &HostRel, d: &CSiftPartDesc, out: &mut u64) -> Result<(), sift_host::SiftError> {
    *out = if d.dv_blk != INVALID_BLOCK_NUMBER { dv_stamp_impl(rel, d.dv_blk)?.count } else { d.ndead };
    Ok(())
}
pub unsafe fn sift_r3_dv_refresh_desc(rel: &HostRel, d: &mut CPartDesc) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let d = &mut *ptr::from_mut(d).cast::<CSiftPartDesc>();
        let dv_blk = d.dv_blk;
        if dv_blk == INVALID_BLOCK_NUMBER {
            return Ok(0);
        }
        let dv_gen = d.dv_gen;
        let mut page = [0u8; SIFT_PAGE_PAYLOAD];
        let mut lsn = 0u64;
        let h = dv_head_page(rel, dv_blk, dv_gen, &mut page, &mut lsn)?;
        d.ndead = h.ndead_total;
        d.dv_max_xid = h.xid_max;
        let fl = d.flags;
        d.flags = (fl & !(SIFT_PART_FLAG_DV_SETTLED as u16))
            | if (h.flags & SIFT_DV_FLAG_ALL_SETTLED) != 0 { SIFT_PART_FLAG_DV_SETTLED as u16 } else { 0 };
        Ok(h.stream_len)
    }
}
pub unsafe fn sift_r3_dv_dirty_granules(
    rel: &HostRel,
    d: &CPartDesc,
    granule_rows: &[u16],
    ngranules: u32,
    mut dirty_bits: Option<&mut [u64]>,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let d = &*ptr::from_ref(d).cast::<CSiftPartDesc>();
        let dv_blk = d.dv_blk;
        if dv_blk == INVALID_BLOCK_NUMBER {
            *out = 0;
            return Ok(());
        }
        let words = ngranules.div_ceil(64) as usize;
        let dirty = dirty_bits.as_deref_mut();
        if let Some(cov_ndirty) = dv_v2_dirty_granules_impl(rel, d, words, dirty)? {
            *out = cov_ndirty;
            return Ok(());
        }
        let (dv_gen, dv_nblocks, part_gen) = (d.dv_gen, d.dv_nblocks, d.part_gen);
        let mut page = [0u8; SIFT_PAGE_PAYLOAD];
        let mut lsn = 0u64;
        let h = dv_head_page(rel, dv_blk, dv_gen, &mut page, &mut lsn)?;
        if dirty_bits.is_none() && (h.flags & SIFT_DV_FLAG_DELTA_TAIL) == 0 {
            *out = h.ndirty_granules;
            return Ok(());
        }
        if dv_nblocks > 1 {
            if granule_rows.is_empty() {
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
                if let Some(bits) = dirty_bits.as_deref_mut()
                    && g.granule_id < ngranules
                {
                    bits[(g.granule_id >> 6) as usize] |= 1u64 << (g.granule_id & 63);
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
        let bits = dirty_bits.unwrap_or_else(|| {
            owned.resize(nwords, 0u64);
            &mut owned
        });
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
                bits[(gid >> 6) as usize] |= 1u64 << (gid & 63);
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
                    bits[(c.granule_id >> 6) as usize] |= 1u64 << (c.granule_id & 63);
                }
                pos += c.total_bytes;
            }
        }
        *out = bits[..nwords].iter().map(|b| b.count_ones()).sum();
        Ok(())
    }
}

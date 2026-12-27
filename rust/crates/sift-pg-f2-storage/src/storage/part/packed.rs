//! Live C-ABI cutover for `src/col/f2/part/packed.c`, backed by
//! `sift_f2_part::packed`.

use core::ffi::{c_char, c_int};
use core::{ptr, slice};

use sift_abi::HostRel;
use sift_f2_wire::tags::{SIFT_PARTHDR_MAGIC, SIFT_PARTHDR_VERSION_2_3};

use crate::f2::storage::abi::base::{
    CPackItem, CPackedSlot, CPartDesc, CPartHeaderData, SIFT_PART_FLAG_INLINE_STREAM, pg_alloc,
    sift_f2d_page_init_packed, sift_f2d_page_seal_used, sift_f2d_part_open_desc_try,
    sift_f2d_pglz_compress, sift_f2d_pglz_decompress, sift_f2d_xlog_write_packed_try,
};
use crate::f2::storage::common::{corrupt_err, oom_err};
use crate::f2::storage::part::sec_comp::sift_rs_part_publish_caps;

const PACKED_PGLZ: u32 = 0x5047_5A33;
use crate::f2::storage::abi::consts::{SIFT_PACKED_MAGIC, SIFT_PACKED_VERSION};

use crate::f2::consts::SIFT_PACKED_SLOT_MAX_BYTES;

const SIFT_PACKED_PAGE_HDR_SIZE: u32 = 272;
use crate::f2::storage::abi::consts::PAGE_DATA_OFF;

#[inline]
const fn maxalign(n: u32) -> u32 {
    (n + 7) & !7
}

#[inline]
const fn pglz_max_output(dlen: u32) -> usize {
    (dlen as usize) + 4
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_pack_item`.
pub unsafe fn sift_rs_pack_item(
    rel: *mut HostRel,
    d: *const CPartDesc,
    part_id: u32,
    out_item: &mut CPackItem,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let part_ptr = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_f2d_part_open_desc_try(rel, d, part_id, output, eb)
        })?;
        let (part_gen, part) = ((*d).part_gen, &*part_ptr);
        let hdr = part.hdr;
        let inline_payload = part.inline_payload.cast_const();
        let inline_len = part.inline_len;
        let mut item = CPackItem {
            part_gen,
            part_id: hdr.part_id,
            _pad0: 0,
            image: ptr::null(),
            len: 0,
            _pad1: [0; 6],
        };
        if (hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0
            && (inline_len as usize) <= SIFT_PACKED_SLOT_MAX_BYTES as usize
        {
            item.image = inline_payload;
            item.len = inline_len as u16;
            if hdr.version >= SIFT_PARTHDR_VERSION_2_3 && hdr.inline_meta_len > 0 {
                let off = hdr.inline_meta_off;
                let img = pg_alloc(ptr::null_mut(), pglz_max_output(u32::from(item.len)), false);
                if !img.is_null() {
                    let n = sift_f2d_pglz_compress(
                        item.image.add(off as usize),
                        (u32::from(item.len) - off) as i32,
                        img.add(off as usize).cast::<c_char>(),
                    );
                    if n > 0 && off + (n as u32) < u32::from(item.len) {
                        ptr::copy_nonoverlapping(item.image.cast::<u8>(), img, off as usize);
                        ptr::write_unaligned(img.cast::<u32>(), PACKED_PGLZ);

                        item.image = img.cast::<c_char>();
                        item.len = (off + (n as u32)) as u16;
                    }
                }
            }
        }
        *out_item = item;
        Ok(())
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_pack_read`.
pub unsafe fn sift_rs_pack_read(
    slot: *const CPackedSlot,
    bytes: *const c_char,
    len_out: *mut u32,
    out_ptr: *mut *mut c_char,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sl = &*slot;
        let hdr_sz = core::mem::size_of::<CPartHeaderData>();
        let is_compressed = (sl.len as usize) >= hdr_sz
            && ptr::read_unaligned(bytes.cast::<CPartHeaderData>()).magic == PACKED_PGLZ;
        if !is_compressed {
            let raw = pg_alloc(ptr::null_mut(), usize::from(sl.len), false);
            if raw.is_null() {
                return Err(oom_err());
            }

            ptr::copy_nonoverlapping(bytes.cast::<u8>(), raw, usize::from(sl.len));
            *len_out = u32::from(sl.len);
            *out_ptr = raw.cast::<c_char>();

            return Ok(());
        }
        let h = ptr::read_unaligned(bytes.cast::<CPartHeaderData>());
        if (h.inline_meta_off as usize) < hdr_sz
            || h.inline_meta_off >= u32::from(sl.len)
            || u64::from(h.inline_meta_off) + u64::from(h.inline_meta_len)
                > SIFT_PACKED_SLOT_MAX_BYTES
        {
            return Err(corrupt_err("Invalid compressed slot bounds."));
        }
        let raw_len = h.inline_meta_off + h.inline_meta_len;
        let raw = pg_alloc(ptr::null_mut(), raw_len as usize, false);
        if raw.is_null() {
            return Err(oom_err());
        }

        ptr::copy_nonoverlapping(bytes.cast::<u8>(), raw, h.inline_meta_off as usize);
        ptr::write_unaligned(raw.cast::<u32>(), SIFT_PARTHDR_MAGIC);

        let dec = sift_f2d_pglz_decompress(
            bytes.add(h.inline_meta_off as usize),
            (u32::from(sl.len) - h.inline_meta_off) as i32,
            raw.add(h.inline_meta_off as usize).cast::<c_char>(),
            h.inline_meta_len as i32,
        );
        if dec != h.inline_meta_len as i32 {
            return Err(corrupt_err("Invalid compressed packed image."));
        }

        *len_out = raw_len;
        *out_ptr = raw.cast::<c_char>();

        Ok(())
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_pack_write`.
pub unsafe fn sift_rs_pack_write(
    rel: *mut HostRel,
    items: *const CPackItem,
    n: c_int,
    blk_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut page = [0u8; 8192];
        sift_f2d_page_init_packed(page.as_mut_ptr());
        let count = n.max(0) as usize;
        let islice = slice::from_raw_parts(items, count);
        let data = &mut page[PAGE_DATA_OFF..];
        data[0..4].copy_from_slice(&SIFT_PACKED_MAGIC.to_le_bytes());
        data[4..6].copy_from_slice(&SIFT_PACKED_VERSION.to_le_bytes());
        data[6..8].copy_from_slice(&(count as u16).to_le_bytes());

        let hdr_sz = core::mem::size_of::<CPartHeaderData>();
        let mut end = SIFT_PACKED_PAGE_HDR_SIZE;
        for (i, item) in islice.iter().enumerate() {
            if (item.len as usize) >= hdr_sz && !item.image.is_null() {
                let h = ptr::read_unaligned(item.image.cast::<CPartHeaderData>());
                sift_rs_part_publish_caps(rel, h.version, h.fmt21_flags, 0)?;
            }
            end = maxalign(end);
            let slot = CPackedSlot {
                part_gen: item.part_gen,
                part_id: item.part_id,
                off: end as u16,
                len: item.len,
            };
            let slot_off = 16 + i * core::mem::size_of::<CPackedSlot>();

            ptr::write_unaligned(data.as_mut_ptr().add(slot_off).cast::<CPackedSlot>(), slot);
            if item.len > 0 && !item.image.is_null() {
                ptr::copy_nonoverlapping(
                    item.image.cast::<u8>(),
                    data.as_mut_ptr().add(end as usize),
                    usize::from(item.len),
                );
            }

            end += u32::from(item.len);
        }
        data[12..14].copy_from_slice(&(end as u16).to_le_bytes());
        sift_f2d_page_seal_used(page.as_mut_ptr(), end);
        let mut blk = 0u32;
        sift_f2d_xlog_write_packed_try(rel, page.as_ptr(), &mut blk)?;
        *blk_out = blk;
        Ok(())
    }
}

//! Live C-ABI cutover for `src/col/f2/part/packed.c`, backed by
//! `sift_f2_part::packed`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::tags::{SIFT_PARTHDR_MAGIC, SIFT_PARTHDR_VERSION_2_3};

use crate::f2d_storage_ffi::abi::{
    CPackItem, CPackedSlot, CPartDesc, CPartHeaderData, SIFT_PART_FLAG_INLINE_STREAM, pg_alloc,
    sift_f2d_page_init_packed, sift_f2d_page_seal_used, sift_f2d_part_open_desc_try,
    sift_f2d_pglz_compress, sift_f2d_pglz_decompress, sift_f2d_xlog_write_packed_try,
};
use crate::f2d_storage_ffi::abi_structs::CSiftPart;
use crate::f2d_storage_ffi::part_sec_comp_ffi::sift_rs_part_publish_caps;
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf, oom_err};
use crate::ffi_guard;

const PACKED_PGLZ: u32 = 0x5047_5A33;
use crate::f2::storage::abi::consts::SIFT_PACKED_MAGIC;
use crate::f2::storage::abi::consts::SIFT_PACKED_VERSION;
const SIFT_PACKED_SLOT_MAX_BYTES: usize = 2000;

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
pub unsafe extern "C" fn sift_rs_pack_item(
    rel: *mut c_void,
    d: *const CPartDesc,
    part_id: u32,
    out_item: *mut CPackItem,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut part_ptr: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: SIFT_HOST_TRY-guarded part open.
            unsafe { sift_f2d_part_open_desc_try(rel, d, part_id, &mut part_ptr, eb) }
        })?;
        // SAFETY: `d` and `part_ptr` are valid.
        let part_gen = unsafe { (*d).part_gen };
        // SAFETY: `part_ptr` points to a valid `SiftPart`.
        let part = unsafe { &*part_ptr.cast::<CSiftPart>() };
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
            && (inline_len as usize) <= SIFT_PACKED_SLOT_MAX_BYTES
        {
            item.image = inline_payload;
            item.len = inline_len as u16;
            if hdr.version >= SIFT_PARTHDR_VERSION_2_3 && hdr.inline_meta_len > 0 {
                let off = hdr.inline_meta_off;
                // SAFETY: allocates compression output in CurrentMemoryContext.
                let img = unsafe {
                    pg_alloc(ptr::null_mut(), pglz_max_output(u32::from(item.len)), false)
                };
                if !img.is_null() {
                    // SAFETY: compresses trailing metadata `[off..item.len)`.
                    let n = unsafe {
                        sift_f2d_pglz_compress(
                            item.image.add(off as usize),
                            (u32::from(item.len) - off) as i32,
                            img.add(off as usize).cast::<c_char>(),
                        )
                    };
                    if n > 0 && off + (n as u32) < u32::from(item.len) {
                        // SAFETY: copies header prefix and sets PACKED_PGLZ magic.
                        unsafe {
                            ptr::copy_nonoverlapping(item.image.cast::<u8>(), img, off as usize);
                            ptr::write_unaligned(img.cast::<u32>(), PACKED_PGLZ);
                        }
                        item.image = img.cast::<c_char>();
                        item.len = (off + (n as u32)) as u16;
                    }
                }
            }
        }
        // SAFETY: `out_item` is writable.
        unsafe { *out_item = item };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_pack_read`.
pub unsafe extern "C" fn sift_rs_pack_read(
    slot: *const CPackedSlot,
    bytes: *const c_char,
    len_out: *mut u32,
    out_ptr: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `slot` and `bytes` are valid.
        let sl = unsafe { &*slot };
        let hdr_sz = core::mem::size_of::<CPartHeaderData>();
        let is_compressed = (sl.len as usize) >= hdr_sz
            // SAFETY: `sl.len >= hdr_sz`, so `bytes` holds a `CPartHeaderData`.
            && unsafe { ptr::read_unaligned(bytes.cast::<CPartHeaderData>()) }.magic == PACKED_PGLZ;
        if !is_compressed {
            // SAFETY: copies raw/uncompressed slot payload.
            let raw = unsafe { pg_alloc(ptr::null_mut(), usize::from(sl.len), false) };
            if raw.is_null() {
                return Err(oom_err());
            }
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe {
                ptr::copy_nonoverlapping(bytes.cast::<u8>(), raw, usize::from(sl.len));
                *len_out = u32::from(sl.len);
                *out_ptr = raw.cast::<c_char>();
            }
            return Ok(());
        }
        // SAFETY: `sl.len >= hdr_sz` verified above.
        let h = unsafe { ptr::read_unaligned(bytes.cast::<CPartHeaderData>()) };
        if (h.inline_meta_off as usize) < hdr_sz
            || h.inline_meta_off >= u32::from(sl.len)
            || u64::from(h.inline_meta_off) + u64::from(h.inline_meta_len)
                > (SIFT_PACKED_SLOT_MAX_BYTES as u64)
        {
            return Err(corrupt_err("Invalid compressed slot bounds."));
        }
        let raw_len = h.inline_meta_off + h.inline_meta_len;
        // SAFETY: allocates decompressed image in CurrentMemoryContext.
        let raw = unsafe { pg_alloc(ptr::null_mut(), raw_len as usize, false) };
        if raw.is_null() {
            return Err(oom_err());
        }
        // SAFETY: copies header prefix and restores `SIFT_PARTHDR_MAGIC`.
        unsafe {
            ptr::copy_nonoverlapping(bytes.cast::<u8>(), raw, h.inline_meta_off as usize);
            ptr::write_unaligned(raw.cast::<u32>(), SIFT_PARTHDR_MAGIC);
        }
        // SAFETY: decompresses PGLZ metadata tail.
        let dec = unsafe {
            sift_f2d_pglz_decompress(
                bytes.add(h.inline_meta_off as usize),
                (u32::from(sl.len) - h.inline_meta_off) as i32,
                raw.add(h.inline_meta_off as usize).cast::<c_char>(),
                h.inline_meta_len as i32,
            )
        };
        if dec != h.inline_meta_len as i32 {
            return Err(corrupt_err("Invalid compressed packed image."));
        }
        // SAFETY: outputs are writable.
        unsafe {
            *len_out = raw_len;
            *out_ptr = raw.cast::<c_char>();
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_pack_write`.
pub unsafe extern "C" fn sift_rs_pack_write(
    rel: *mut c_void,
    items: *const CPackItem,
    n: c_int,
    blk_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut page = [0u8; 8192];
        // SAFETY: initializes Sift page header before writing packed page payload.
        unsafe { sift_f2d_page_init_packed(page.as_mut_ptr()) };
        let count = n.max(0) as usize;
        // SAFETY: `items` holds `count` entries.
        let islice = unsafe { slice::from_raw_parts(items, count) };
        let data = &mut page[PAGE_DATA_OFF..];
        data[0..4].copy_from_slice(&SIFT_PACKED_MAGIC.to_le_bytes());
        data[4..6].copy_from_slice(&SIFT_PACKED_VERSION.to_le_bytes());
        data[6..8].copy_from_slice(&(count as u16).to_le_bytes());

        let hdr_sz = core::mem::size_of::<CPartHeaderData>();
        let mut end = SIFT_PACKED_PAGE_HDR_SIZE;
        for (i, item) in islice.iter().enumerate() {
            if (item.len as usize) >= hdr_sz && !item.image.is_null() {
                // SAFETY: `item.image` has at least `hdr_sz` readable bytes.
                let h = unsafe { ptr::read_unaligned(item.image.cast::<CPartHeaderData>()) };
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: publishes required part caps.
                let st =
                    unsafe { sift_rs_part_publish_caps(rel, h.version, h.fmt21_flags, 0, &mut eb) };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            }
            end = maxalign(end);
            let slot = CPackedSlot {
                part_gen: item.part_gen,
                part_id: item.part_id,
                off: end as u16,
                len: item.len,
            };
            let slot_off = 16 + i * core::mem::size_of::<CPackedSlot>();
            // SAFETY: writes 16-byte slot descriptor inside `SiftPackedPageData.slots[i]`.
            unsafe {
                ptr::write_unaligned(data.as_mut_ptr().add(slot_off).cast::<CPackedSlot>(), slot);
                if item.len > 0 && !item.image.is_null() {
                    ptr::copy_nonoverlapping(
                        item.image.cast::<u8>(),
                        data.as_mut_ptr().add(end as usize),
                        usize::from(item.len),
                    );
                }
            }
            end += u32::from(item.len);
        }
        data[12..14].copy_from_slice(&(end as u16).to_le_bytes());
        // SAFETY: sets pd_lower and seals page CRC32C.
        unsafe { sift_f2d_page_seal_used(page.as_mut_ptr(), end) };
        let mut blk = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: allocates meta page and writes via GenericXLog under SIFT_HOST_TRY.
            unsafe { sift_f2d_xlog_write_packed_try(rel, page.as_ptr(), &mut blk, eb) }
        })?;
        // SAFETY: `blk_out` is writable.
        unsafe { *blk_out = blk };
        Ok(())
    })
}

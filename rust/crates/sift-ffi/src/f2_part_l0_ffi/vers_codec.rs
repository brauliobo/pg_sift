//! C-ABI FFI exports for Format 2.4 compact palette + bit-packed `SEC_VERS` codec
//! (`src/col/granule/part/vers_codec.h`), replacing `src/col/granule/part/vers_codec.c`.

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;
use std::collections::HashMap;

use crate::c_host::sift_host_free;
use crate::f2_part_l0_ffi::host_alloc_raw;

pub const SIFT_VERS_V2_MAGIC: u32 = 0x4356_5232; // "CVR2"
pub const SIFT_VERS_V2_VERSION: u16 = 1;
pub const SIFT_VERS_V2_PALETTE_MAX: u32 = 65_536;
pub const SIFT_PART_F24_COMPACT_VERS: u32 = 1u32 << 5;

/// C-ABI mirror of `SiftRowVer` in `src/col/granule/granule.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftRowVer {
    pub xmin: u32,
    pub cmin: u32,
}

/// C-ABI mirror of `SiftVersV2Hdr` in `src/col/granule/part/vers_codec.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftVersV2Hdr {
    pub magic: u32,
    pub version: u16,
    pub bit_width: u8,
    pub flags: u8,
    pub palette_n: u32,
    pub total_rows: u32,
}

/// C-ABI mirror of `SiftPartBuf` in `src/col/f2/part/format.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartBuf {
    pub data: *mut c_char,
    pub len: u64,
    pub cap: u64,
}

#[inline]
const fn vers_key(rv: SiftRowVer) -> u64 {
    ((rv.xmin as u64) << 32) | (rv.cmin as u64)
}

#[inline]
const fn vers_bit_width(palette_n: u32) -> u8 {
    if palette_n <= 1 {
        0
    } else if palette_n <= 2 {
        1
    } else if palette_n <= 4 {
        2
    } else if palette_n <= 16 {
        4
    } else if palette_n <= 256 {
        8
    } else {
        16
    }
}

#[inline]
const fn vers_v2_idx_bytes(nrows: u64, bit_width: u8) -> u64 {
    if bit_width == 0 {
        0
    } else {
        (nrows * (bit_width as u64)).div_ceil(8)
    }
}

#[inline]
const fn vers_v2_indices_off(palette_n: u32) -> u64 {
    (core::mem::size_of::<SiftVersV2Hdr>() as u64)
        + (palette_n as u64) * (core::mem::size_of::<SiftRowVer>() as u64)
}

/// # Safety
/// `rows` holds `nrows` readable `SiftRowVer`s when non-null; `out_buf` and `out_len` are valid writable outputs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vers_v2_encode(
    rows: *const SiftRowVer,
    nrows: u64,
    out_buf: *mut *mut c_char,
    out_len: *mut u64,
) -> bool {
    if !out_buf.is_null() {
        // SAFETY: caller guarantees `out_buf` is writable.
        unsafe { *out_buf = ptr::null_mut() };
    }
    if !out_len.is_null() {
        // SAFETY: caller guarantees `out_len` is writable.
        unsafe { *out_len = 0 };
    }
    if rows.is_null()
        || nrows == 0
        || nrows > u64::from(u32::MAX)
        || out_buf.is_null()
        || out_len.is_null()
    {
        return false;
    }
    let raw_len = nrows * (core::mem::size_of::<SiftRowVer>() as u64);
    // SAFETY: caller guarantees `rows` holds `nrows` readable `SiftRowVer`s.
    let row_slice = unsafe { slice::from_raw_parts(rows, nrows as usize) };

    let mut palette: Vec<SiftRowVer> = Vec::with_capacity(64);
    let mut map: HashMap<u64, u16> = HashMap::with_capacity(128);
    let mut idxs: Vec<u16> = Vec::with_capacity(nrows as usize);

    for &rv in row_slice {
        let key = vers_key(rv);
        if let Some(&idx) = map.get(&key) {
            idxs.push(idx);
        } else {
            if palette.len() >= SIFT_VERS_V2_PALETTE_MAX as usize {
                return false;
            }
            let idx = palette.len() as u16;
            palette.push(rv);
            map.insert(key, idx);
            idxs.push(idx);
        }
    }

    let palette_n = palette.len() as u32;
    let bw = vers_bit_width(palette_n);
    let idx_bytes = vers_v2_idx_bytes(nrows, bw);
    let indices_off = vers_v2_indices_off(palette_n);
    let total_len = indices_off + idx_bytes;
    if total_len >= raw_len {
        return false;
    }

    // SAFETY: allocates `total_len` zeroed bytes in host `CurrentMemoryContext` without longjmp.
    let raw_ptr = unsafe { host_alloc_raw(ptr::null_mut(), total_len as usize, 8, true) };
    if raw_ptr.is_null() {
        return false;
    }
    // SAFETY: `raw_ptr` points to `total_len` writable bytes.
    let buf = unsafe { slice::from_raw_parts_mut(raw_ptr.cast::<u8>(), total_len as usize) };
    let hdr = SiftVersV2Hdr {
        magic: SIFT_VERS_V2_MAGIC,
        version: SIFT_VERS_V2_VERSION,
        bit_width: bw,
        flags: 0,
        palette_n,
        total_rows: nrows as u32,
    };
    // SAFETY: `buf` is at least 16 bytes; writes unaligned `SiftVersV2Hdr`.
    unsafe { ptr::write_unaligned(buf.as_mut_ptr().cast::<SiftVersV2Hdr>(), hdr) };
    let pal_bytes = (palette_n as usize) * core::mem::size_of::<SiftRowVer>();
    // SAFETY: `palette` and `buf[16..16+pal_bytes]` are non-overlapping.
    unsafe {
        ptr::copy_nonoverlapping(
            palette.as_ptr().cast::<u8>(),
            buf.as_mut_ptr().add(core::mem::size_of::<SiftVersV2Hdr>()),
            pal_bytes,
        );
    }
    let packed = &mut buf[indices_off as usize..];
    match bw {
        1 | 2 | 4 => {
            for (r, &idx) in idxs.iter().enumerate() {
                let bit = (r as u64) * u64::from(bw);
                packed[(bit >> 3) as usize] |= (idx as u8) << (bit & 7);
            }
        }
        8 => {
            for (r, &idx) in idxs.iter().enumerate() {
                packed[r] = idx as u8;
            }
        }
        16 => {
            for (r, &idx) in idxs.iter().enumerate() {
                let le = idx.to_le_bytes();
                packed[r * 2] = le[0];
                packed[r * 2 + 1] = le[1];
            }
        }
        _ => {}
    }

    // SAFETY: caller guarantees `out_buf` and `out_len` are writable.
    unsafe {
        *out_buf = raw_ptr.cast::<c_char>();
        *out_len = total_len;
    }
    true
}

/// # Safety
/// `hdr_bytes` holds at least `min(sec_len, 16)` readable bytes; `out_hdr` is null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vers_v2_validate_hdr(
    hdr_bytes: *const c_void,
    sec_len: u64,
    expect_rows: u64,
    out_hdr: *mut SiftVersV2Hdr,
) -> *const c_char {
    if hdr_bytes.is_null() || sec_len < core::mem::size_of::<SiftVersV2Hdr>() as u64 {
        return c"the compact row versions header is truncated".as_ptr();
    }
    // SAFETY: `sec_len >= 16` and `hdr_bytes` is non-null.
    let h = unsafe { ptr::read_unaligned(hdr_bytes.cast::<SiftVersV2Hdr>()) };
    if h.magic != SIFT_VERS_V2_MAGIC || h.version != SIFT_VERS_V2_VERSION || h.flags != 0 {
        return c"the compact row versions header has invalid magic, version, or flags".as_ptr();
    }
    if !matches!(h.bit_width, 0 | 1 | 2 | 4 | 8 | 16) {
        return c"the compact row versions header has an invalid bit width".as_ptr();
    }
    if h.palette_n == 0 || h.palette_n > SIFT_VERS_V2_PALETTE_MAX {
        return c"the compact row versions palette size is out of range".as_ptr();
    }
    if (h.bit_width == 0 && h.palette_n != 1)
        || (h.bit_width > 0 && h.bit_width < 16 && h.palette_n > (1u32 << h.bit_width))
    {
        return c"the compact row versions palette size exceeds its bit width".as_ptr();
    }
    if u64::from(h.total_rows) != expect_rows {
        return c"the compact row versions row count does not match the granule directory".as_ptr();
    }
    let expect_len =
        vers_v2_indices_off(h.palette_n) + vers_v2_idx_bytes(u64::from(h.total_rows), h.bit_width);
    if sec_len != expect_len {
        return c"the compact row versions section length does not match its header".as_ptr();
    }
    if !out_hdr.is_null() {
        // SAFETY: caller guarantees `out_hdr` is valid writable.
        unsafe { *out_hdr = h };
    }
    ptr::null()
}

/// # Safety
/// `sec` holds `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vers_v2_validate(
    sec: *const c_void,
    len: u64,
    expect_rows: u64,
) -> *const c_char {
    let mut h = SiftVersV2Hdr::default();
    // SAFETY: forwarding `sec` and `len` to `sift_vers_v2_validate_hdr`.
    let err = unsafe { sift_vers_v2_validate_hdr(sec, len, expect_rows, &mut h) };
    if !err.is_null() {
        return err;
    }
    if h.bit_width == 0 {
        return ptr::null();
    }
    let idx_off = vers_v2_indices_off(h.palette_n) as usize;
    let idx_len = vers_v2_idx_bytes(u64::from(h.total_rows), h.bit_width) as usize;
    // SAFETY: `sift_vers_v2_validate_hdr` verified `len == idx_off + idx_len`.
    let packed = unsafe { slice::from_raw_parts(sec.cast::<u8>().add(idx_off), idx_len) };
    match h.bit_width {
        1 | 2 | 4 => {
            let mask = (1u32 << h.bit_width) - 1;
            for r in 0..u64::from(h.total_rows) {
                let bit = r * u64::from(h.bit_width);
                let idx = (u32::from(packed[(bit >> 3) as usize]) >> (bit & 7)) & mask;
                if idx >= h.palette_n {
                    return c"a compact row version index is past the palette".as_ptr();
                }
            }
        }
        8 => {
            for &b in packed.iter().take(h.total_rows as usize) {
                if u32::from(b) >= h.palette_n {
                    return c"a compact row version index is past the palette".as_ptr();
                }
            }
        }
        16 => {
            for r in 0..h.total_rows as usize {
                let idx = u16::from_le_bytes([packed[r * 2], packed[r * 2 + 1]]);
                if u32::from(idx) >= h.palette_n {
                    return c"a compact row version index is past the palette".as_ptr();
                }
            }
        }
        _ => {}
    }
    ptr::null()
}

/// # Safety
/// `palette` holds `palette_n` entries; `packed_bytes` holds `ceil((bit_off + nrows * bit_width) / 8)` bytes;
/// `out` holds `nrows` writable `SiftRowVer`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vers_v2_decode_slice(
    palette: *const SiftRowVer,
    palette_n: u32,
    bit_width: u8,
    packed_bytes: *const u8,
    bit_off: u32,
    nrows: u32,
    out: *mut SiftRowVer,
) -> bool {
    if nrows == 0 {
        return true;
    }
    if palette.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `palette` and `out`.
    let pal = unsafe { slice::from_raw_parts(palette, palette_n as usize) };
    // SAFETY: caller guarantees `out` holds `nrows` writable entries.
    let dst = unsafe { slice::from_raw_parts_mut(out, nrows as usize) };
    if bit_width == 0 {
        if palette_n < 1 {
            return false;
        }
        dst.fill(pal[0]);
        return true;
    }
    if packed_bytes.is_null() {
        return false;
    }
    let total_bytes =
        (u64::from(bit_off) + u64::from(nrows) * u64::from(bit_width)).div_ceil(8) as usize;
    // SAFETY: caller guarantees `packed_bytes` holds `total_bytes` readable bytes.
    let packed = unsafe { slice::from_raw_parts(packed_bytes, total_bytes) };
    match bit_width {
        1 | 2 | 4 => {
            let mask = (1u32 << bit_width) - 1;
            for (r, slot) in dst.iter_mut().enumerate() {
                let bit = u64::from(bit_off) + (r as u64) * u64::from(bit_width);
                let idx = (u32::from(packed[(bit >> 3) as usize]) >> (bit & 7)) & mask;
                if idx >= palette_n {
                    return false;
                }
                *slot = pal[idx as usize];
            }
            true
        }
        8 => {
            for (r, slot) in dst.iter_mut().enumerate() {
                let idx = u32::from(packed[r]);
                if idx >= palette_n {
                    return false;
                }
                *slot = pal[idx as usize];
            }
            true
        }
        16 => {
            for (r, slot) in dst.iter_mut().enumerate() {
                let idx = u32::from(u16::from_le_bytes([packed[r * 2], packed[r * 2 + 1]]));
                if idx >= palette_n {
                    return false;
                }
                *slot = pal[idx as usize];
            }
            true
        }
        _ => false,
    }
}

/// # Safety
/// `vers` must be null or point to a valid `SiftPartBuf`; `fmt21_flags` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vers_v2_maybe_compact(
    allow_compact: bool,
    vers: *mut SiftPartBuf,
    fmt21_flags: *mut u32,
) -> bool {
    if !allow_compact || vers.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `vers`.
    let vb = unsafe { &mut *vers };
    let rv_sz = core::mem::size_of::<SiftRowVer>() as u64;
    if vb.len == 0 || !vb.len.is_multiple_of(rv_sz) || vb.data.is_null() {
        return false;
    }
    let mut enc: *mut c_char = ptr::null_mut();
    let mut enc_len = 0u64;
    // SAFETY: `vb.data` holds `vb.len / 8` `SiftRowVer` entries.
    if !unsafe {
        sift_vers_v2_encode(
            vb.data.cast::<SiftRowVer>(),
            vb.len / rv_sz,
            &mut enc,
            &mut enc_len,
        )
    } {
        return false;
    }
    // SAFETY: `vb.data` was allocated by the host allocator (`palloc`).
    unsafe { sift_host_free(vb.data.cast()) };
    vb.data = enc;
    vb.len = enc_len;
    vb.cap = enc_len;
    if !fmt21_flags.is_null() {
        // SAFETY: caller guarantees `fmt21_flags` is writable.
        unsafe { *fmt21_flags |= SIFT_PART_F24_COMPACT_VERS };
    }
    true
}

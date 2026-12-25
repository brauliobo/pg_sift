//! C-ABI FFI exports for `SEC_SCOPE_MAP_MEAS`, `SEC_SCOPE_BASE_BINS`, and
//! `SEC_SCOPE_LIST_MEAS` (`src/col/f2/cube/{map_meas.c,list_meas.c}`), backed
//! by `sift_f2_cube::map_meas`.

use core::ffi::c_char;
use core::ptr;
use core::slice;

use sift_f2_cube::map_meas::{
    SiftScopeBaseBins, SiftScopeMapMeasure, SiftScopeMapMeasures, base_bins_of, decode_base_bins,
    decode_map_meas, encode_base_bins, encode_map_meas,
};
use sift_f2_cube::{SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_MEAS_WORDS, SiftMeasMask};

use crate::flip3_f2_storage::codec_ffi::export_vec_buf;

const MEAS_CAP: usize = SIFT_SCOPE_MEAS_CAP as usize;
const MAP_KEY_BYTES: usize = 64;
const LIST_MAX: usize = 4;
const LIST_ENUM_MAX: usize = 12;
const LIST_VAL_BYTES: usize = 64;
const LIST_MEAS_BINS: u8 = 1;

/// C-ABI mirror of `SiftMeasMask` (`uint64 w[2]`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMeasMask {
    pub w: [u64; SIFT_SCOPE_MEAS_WORDS],
}

impl From<CMeasMask> for SiftMeasMask {
    fn from(m: CMeasMask) -> Self {
        Self::new(m.w[0], m.w[1])
    }
}

impl From<SiftMeasMask> for CMeasMask {
    fn from(m: SiftMeasMask) -> Self {
        Self { w: m.w }
    }
}

/// C-ABI mirror of `SiftScopeMapMeasure` in `src/col/f2/cube/map_meas.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapMeasure {
    pub slot: u16,
    pub val_leaf: u16,
    pub key_leaf: u16,
    pub key: [c_char; MAP_KEY_BYTES],
    pub has_bins: u8,
    pub complete: u8,
    pub bin_cut: [f64; 2],
}

/// C-ABI mirror of `SiftScopeMapMeasures` in `src/col/f2/cube/map_meas.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapMeasures {
    pub n: u16,
    pub built_n: u16,
    pub entry: [CMapMeasure; MEAS_CAP],
    pub slot_cut: [[f64; 2]; MEAS_CAP],
}

/// C-ABI mirror of `SiftScopeBaseBins` in `src/col/f2/cube/map_meas.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CBaseBins {
    pub bin_meas: CMeasMask,
    pub bin_cut: [[f64; 2]; MEAS_CAP],
}

/// C-ABI mirror of `SiftScopeListEnum` in `src/col/f2/cube/list_meas.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CListEnum {
    pub leaf: u16,
    pub slot: u16,
    pub val: [c_char; LIST_VAL_BYTES],
}

/// C-ABI mirror of `SiftScopeListMeasure` in `src/col/f2/cube/list_meas.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CListMeasure {
    pub parent_leaf: u16,
    pub val_leaf: u16,
    pub avg_slot: u16,
    pub cnt_slot: u16,
    pub has_bins: u8,
    pub nenums: u8,
    pub pad: [u8; 2],
    pub enum_complete_mask: u32,
    pub bin_cut: [f64; 2],
    pub enums: [CListEnum; LIST_ENUM_MAX],
}

/// C-ABI mirror of `SiftScopeListMeasures` in `src/col/f2/cube/list_meas.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CListMeasures {
    pub n: u16,
    pub entry: [CListMeasure; LIST_MAX],
}

fn c_str_bytes(arr: &[c_char]) -> &[u8] {
    let raw: &[u8] =
        // SAFETY: `c_char` and `u8` have identical size and alignment.
        unsafe { slice::from_raw_parts(arr.as_ptr().cast::<u8>(), arr.len()) };
    let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    &raw[..len]
}

fn maps_from_c(c: &CMapMeasures) -> SiftScopeMapMeasures {
    let n = usize::from(c.n).min(MEAS_CAP);
    let mut out = SiftScopeMapMeasures {
        built_n: c.built_n,
        entries: Vec::with_capacity(n),
        slot_cut: c.slot_cut,
    };
    for e in &c.entry[..n] {
        let key = String::from_utf8_lossy(c_str_bytes(&e.key)).into_owned();
        out.entries.push(SiftScopeMapMeasure {
            slot: e.slot,
            val_leaf: e.val_leaf,
            key_leaf: e.key_leaf,
            key,
            has_bins: e.has_bins != 0,
            complete: e.complete != 0,
            bin_cut: e.bin_cut,
        });
    }
    out
}

/// Encodes `SiftScopeMapMeasures` into wire bytes (`sift_scope_map_meas_write`).
///
/// # Safety
/// `maps` is valid; `out_*` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_map_meas_write(
    maps: *const CMapMeasures,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) {
    if maps.is_null() {
        // SAFETY: caller guarantees `out_*` are writable.
        unsafe { export_vec_buf(Vec::new(), out_ptr, out_len, out_cap) };
        return;
    }
    // SAFETY: caller guarantees `maps` is valid.
    let rust_maps = maps_from_c(unsafe { &*maps });
    let wire = encode_map_meas(&rust_maps).unwrap_or_default();
    // SAFETY: caller guarantees `out_*` are writable.
    unsafe { export_vec_buf(wire, out_ptr, out_len, out_cap) };
}

/// Decodes `SEC_SCOPE_MAP_MEAS` bytes into `CMapMeasures` (`sift_scope_map_meas_read`).
///
/// # Safety
/// `maps` is writable; `bytes` holds `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_map_meas_read(
    maps: *mut CMapMeasures,
    bytes: *const u8,
    len: u64,
) -> bool {
    if maps.is_null() || bytes.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `bytes` holds `len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(bytes, len as usize) };
    let Ok(decoded) = decode_map_meas(raw) else {
        return false;
    };
    // SAFETY: caller guarantees `maps` is writable.
    let dst = unsafe { &mut *maps };
    dst.n = decoded.entries.len() as u16;
    dst.built_n = decoded.built_n;
    for (i, e) in decoded.entries.iter().enumerate() {
        let mut key: [c_char; MAP_KEY_BYTES] = [0; MAP_KEY_BYTES];
        let kb = e.key.as_bytes();
        let copy_len = kb.len().min(MAP_KEY_BYTES - 1);
        for (dst_c, &b) in key[..copy_len].iter_mut().zip(&kb[..copy_len]) {
            *dst_c = b as c_char;
        }
        dst.entry[i] = CMapMeasure {
            slot: e.slot,
            val_leaf: e.val_leaf,
            key_leaf: e.key_leaf,
            key,
            has_bins: u8::from(e.has_bins),
            complete: u8::from(e.complete),
            bin_cut: e.bin_cut,
        };
        dst.slot_cut[usize::from(e.slot)] = e.bin_cut;
    }
    true
}

/// Computes `SiftScopeBaseBins` excluding map-measure slots (`sift_scope_base_bins_of`).
///
/// # Safety
/// `bin_cut` is null or holds 128 `[f64; 2]` pairs; `maps` is null or valid; `out` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_base_bins_of(
    bin_meas: CMeasMask,
    bin_cut: *const [f64; 2],
    maps: *const CMapMeasures,
    out: *mut CBaseBins,
) {
    if out.is_null() {
        return;
    }
    let rust_maps = if maps.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `maps` is valid.
        Some(maps_from_c(unsafe { &*maps }))
    };
    let cuts_opt: Option<&[[f64; 2]]> = if bin_cut.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `bin_cut` holds `MEAS_CAP` pairs.
        Some(unsafe { slice::from_raw_parts(bin_cut, MEAS_CAP) })
    };
    let res = base_bins_of(SiftMeasMask::from(bin_meas), cuts_opt, rust_maps.as_ref());
    // SAFETY: `out` checked non-null.
    unsafe {
        ptr::write(
            out,
            CBaseBins {
                bin_meas: CMeasMask::from(res.bin_meas),
                bin_cut: res.bin_cut,
            },
        );
    }
}

/// Encodes `SiftScopeBaseBins` (`sift_scope_base_bins_write`).
///
/// # Safety
/// `bins` is valid; `out_*` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_base_bins_write(
    bins: *const CBaseBins,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) {
    if bins.is_null() {
        // SAFETY: caller guarantees `out_*` are writable.
        unsafe { export_vec_buf(Vec::new(), out_ptr, out_len, out_cap) };
        return;
    }
    // SAFETY: caller guarantees `bins` is valid.
    let b = unsafe { &*bins };
    let rust_bins = SiftScopeBaseBins {
        bin_meas: SiftMeasMask::from(b.bin_meas),
        bin_cut: b.bin_cut,
    };
    let wire = encode_base_bins(&rust_bins);
    // SAFETY: caller guarantees `out_*` are writable.
    unsafe { export_vec_buf(wire, out_ptr, out_len, out_cap) };
}

/// Decodes `SEC_SCOPE_BASE_BINS` (`sift_scope_base_bins_read`).
///
/// # Safety
/// `bins` and `maps` are writable; `bytes` holds `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_base_bins_read(
    bins: *mut CBaseBins,
    maps: *mut CMapMeasures,
    bytes: *const u8,
    len: u64,
) -> bool {
    if bins.is_null() || maps.is_null() || bytes.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `bins`, `maps`, and `bytes` are valid.
    let dst_bins = unsafe { &mut *bins };
    // SAFETY: caller guarantees `maps` is valid.
    let dst_maps = unsafe { &mut *maps };
    // SAFETY: caller guarantees `bytes` holds `len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(bytes, len as usize) };
    let mut rust_maps = maps_from_c(dst_maps);
    let Ok(decoded) = decode_base_bins(raw, Some(&mut rust_maps)) else {
        dst_bins.bin_meas = CMeasMask::default();
        return false;
    };
    dst_bins.bin_meas = CMeasMask::from(decoded.bin_meas);
    dst_bins.bin_cut = decoded.bin_cut;
    dst_maps.slot_cut = rust_maps.slot_cut;
    true
}

/// Encodes `SiftScopeListMeasures` (`sift_scope_list_meas_write`).
///
/// # Safety
/// `lists` is valid; `out_*` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_list_meas_write(
    lists: *const CListMeasures,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) {
    if lists.is_null() {
        // SAFETY: caller guarantees `out_*` are writable.
        unsafe { export_vec_buf(Vec::new(), out_ptr, out_len, out_cap) };
        return;
    }
    // SAFETY: caller guarantees `lists` is valid.
    let l = unsafe { &*lists };
    let n = usize::from(l.n).min(LIST_MAX);
    let mut out = Vec::new();
    out.extend_from_slice(&(n as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    for m in &l.entry[..n] {
        out.extend_from_slice(&m.parent_leaf.to_le_bytes());
        out.extend_from_slice(&m.val_leaf.to_le_bytes());
        out.extend_from_slice(&m.avg_slot.to_le_bytes());
        out.extend_from_slice(&m.cnt_slot.to_le_bytes());
        out.push(if m.has_bins != 0 { LIST_MEAS_BINS } else { 0 });
        out.push(m.nenums);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&m.enum_complete_mask.to_le_bytes());
        out.extend_from_slice(&m.bin_cut[0].to_le_bytes());
        out.extend_from_slice(&m.bin_cut[1].to_le_bytes());
        let ne = usize::from(m.nenums).min(LIST_ENUM_MAX);
        for en in &m.enums[..ne] {
            let vlen = c_str_bytes(&en.val).len() as u16;
            out.extend_from_slice(&en.leaf.to_le_bytes());
            out.extend_from_slice(&en.slot.to_le_bytes());
            out.extend_from_slice(&vlen.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
        }
    }
    for m in &l.entry[..n] {
        let ne = usize::from(m.nenums).min(LIST_ENUM_MAX);
        for en in &m.enums[..ne] {
            out.extend_from_slice(c_str_bytes(&en.val));
        }
    }
    // SAFETY: caller guarantees `out_*` are writable.
    unsafe { export_vec_buf(out, out_ptr, out_len, out_cap) };
}

/// Decodes `SEC_SCOPE_LIST_MEAS` (`sift_scope_list_meas_read`).
///
/// # Safety
/// `lists`, `maps`, `base_bins` are valid; `bytes` holds `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_list_meas_read(
    lists: *mut CListMeasures,
    maps: *mut CMapMeasures,
    base_bins: *const CBaseBins,
    bytes: *const u8,
    len: u64,
) -> bool {
    if lists.is_null() || maps.is_null() || base_bins.is_null() || bytes.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `lists` is writable.
    let dst_lists = unsafe { &mut *lists };
    // SAFETY: caller guarantees `maps` is writable.
    let dst_maps = unsafe { &mut *maps };
    // SAFETY: caller guarantees `base_bins` is readable.
    let bb = unsafe { &*base_bins };
    // SAFETY: caller guarantees `bytes` holds `len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(bytes, len as usize) };

    dst_lists.n = 0;
    if raw.len() < 4 {
        return false;
    }
    let n = u16::from_le_bytes([raw[0], raw[1]]) as usize;
    let hdr_pad = u16::from_le_bytes([raw[2], raw[3]]);
    if n == 0 || n > LIST_MAX || hdr_pad != 0 {
        return false;
    }
    let mut off = 4usize;
    let mut expect_slot = 0u16;
    let mut val_lens = [[0u16; LIST_ENUM_MAX]; LIST_MAX];

    for (i, vl_row) in val_lens.iter_mut().enumerate().take(n) {
        if off + 32 > raw.len() {
            return false;
        }
        let parent_leaf = u16::from_le_bytes([raw[off], raw[off + 1]]);
        let val_leaf = u16::from_le_bytes([raw[off + 2], raw[off + 3]]);
        let avg_slot = u16::from_le_bytes([raw[off + 4], raw[off + 5]]);
        let cnt_slot = u16::from_le_bytes([raw[off + 6], raw[off + 7]]);
        let flags = raw[off + 8];
        let nenums = raw[off + 9];
        let wpad = u16::from_le_bytes([raw[off + 10], raw[off + 11]]);
        let enum_complete_mask =
            u32::from_le_bytes([raw[off + 12], raw[off + 13], raw[off + 14], raw[off + 15]]);
        let cut0 = f64::from_bits(crate::guard::read_le_u64(raw, off + 16));
        let cut1 = f64::from_bits(crate::guard::read_le_u64(raw, off + 24));
        off += 32;
        let cap = SIFT_SCOPE_MEAS_CAP as u16;
        if val_leaf == parent_leaf
            || avg_slot >= cap
            || cnt_slot != avg_slot + 1
            || cnt_slot >= cap
            || usize::from(nenums) > LIST_ENUM_MAX
            || cnt_slot + u16::from(nenums) >= cap
            || (i > 0 && avg_slot != expect_slot)
            || wpad != 0
            || (flags & !LIST_MEAS_BINS) != 0
            || ((flags & LIST_MEAS_BINS) != 0
                && (!cut0.is_finite() || !cut1.is_finite() || cut0 >= cut1))
        {
            return false;
        }
        let ne = usize::from(nenums);
        if off + ne * 8 > raw.len() {
            return false;
        }
        let m = &mut dst_lists.entry[i];
        m.parent_leaf = parent_leaf;
        m.val_leaf = val_leaf;
        m.avg_slot = avg_slot;
        m.cnt_slot = cnt_slot;
        m.has_bins = u8::from((flags & LIST_MEAS_BINS) != 0);
        m.nenums = nenums;
        m.pad = [0; 2];
        m.enum_complete_mask = enum_complete_mask;
        m.bin_cut = [cut0, cut1];
        for (e, vl_slot) in vl_row.iter_mut().enumerate().take(ne) {
            let leaf = u16::from_le_bytes([raw[off], raw[off + 1]]);
            let slot = u16::from_le_bytes([raw[off + 2], raw[off + 3]]);
            let vlen = u16::from_le_bytes([raw[off + 4], raw[off + 5]]);
            let epad = u16::from_le_bytes([raw[off + 6], raw[off + 7]]);
            off += 8;
            if epad != 0
                || leaf == parent_leaf
                || leaf == val_leaf
                || slot != cnt_slot + 1 + (e as u16)
                || slot >= cap
                || usize::from(vlen) >= LIST_VAL_BYTES
            {
                return false;
            }
            m.enums[e].leaf = leaf;
            m.enums[e].slot = slot;
            m.enums[e].val = [0; LIST_VAL_BYTES];
            *vl_slot = vlen;
        }
        expect_slot = cnt_slot + 1 + u16::from(nenums);
    }

    for (m, vl_row) in dst_lists.entry.iter_mut().zip(val_lens.iter()).take(n) {
        let ne = usize::from(m.nenums);
        for (en, &vlen_u16) in m.enums.iter_mut().zip(vl_row.iter()).take(ne) {
            let vl = usize::from(vlen_u16);
            if vl > raw.len() - off {
                return false;
            }
            if vl > 0 {
                let s = &raw[off..off + vl];
                if s.contains(&0) || core::str::from_utf8(s).is_err() {
                    return false;
                }
                for (dst_c, &b) in en.val[..vl].iter_mut().zip(s) {
                    *dst_c = b as c_char;
                }
                off += vl;
            }
        }
    }
    if off != raw.len() {
        return false;
    }
    let first_avg = dst_lists.entry[0].avg_slot;
    let bb_mask = SiftMeasMask::from(bb.bin_meas);
    let low_mask = SiftMeasMask::low_bits(u32::from(first_avg));
    if bb_mask.andnot(low_mask).any() {
        return false;
    }
    if dst_maps.n > 0 && first_avg < dst_maps.entry[0].slot + dst_maps.n {
        return false;
    }
    dst_lists.n = n as u16;
    for i in 0..n {
        let m = &dst_lists.entry[i];
        if m.has_bins != 0 {
            dst_maps.slot_cut[usize::from(m.avg_slot)] = m.bin_cut;
        }
    }
    true
}

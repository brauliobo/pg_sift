//! C-ABI FFI exports for Format 1 unit record parsing & row directory access
//! (`src/col/f1/enc/enc.h`), replacing `src/col/f1/unit.c`.

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLS_VAR;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColDef;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::ffi_guard;
use crate::flip2_f1::{
    COLK_MAGIC, COLK_TABFIRST, COLU_MAGIC, MAX_BLOCK_NUMBER, MAX_HEAP_TUPLES_PER_PAGE,
    SIFT_COL_UNIT_MAX_ROWS, SIFT_COLENC_ISTR, SIFT_COLENC_STRS, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES,
    SiftCChunkC, SiftCKeyedWalkC, SiftCUnitViewC,
};

const UNIT_HEAD: usize = 16 + SIFT_PAGEMASK_WORDS * 8;
const SIFT_CKEYED_BATCH: u32 = 64;

#[inline]
pub(crate) fn keyed_corrupt_err() -> SiftError {
    SiftError::CorruptData {
        msg: "invalid column unit: the TID directory of a key-cut unit does not decode".to_owned(),
        detail: String::new(),
    }
}

#[inline]
pub(crate) fn page_sparse_len_inner(v: &SiftCUnitViewC, p: u32) -> u32 {
    if v.keyed {
        return 0;
    }
    // SAFETY: `v.maxoff` has `v.npages` entries; `v.rowstart` has `v.npages + 1`.
    let mo = unsafe { *v.maxoff.add(p as usize) };
    // SAFETY: `v.rowstart` has `v.npages + 1` entries.
    let r0 = unsafe { *v.rowstart.add(p as usize) };
    // SAFETY: `v.rowstart` has `v.npages + 1` entries.
    let r1 = unsafe { *v.rowstart.add(p as usize + 1) };
    if u32::from(mo) == r1 - r0 {
        0
    } else {
        u32::from(mo).div_ceil(8)
    }
}

pub(crate) fn page_sparse_off(v: &SiftCUnitViewC, p: u32) -> u32 {
    let mut off = 0u32;
    for q in 0..p {
        off += page_sparse_len_inner(v, q);
    }
    off
}

pub(crate) fn page_offsets_plain(
    v: &SiftCUnitViewC,
    p: u32,
    bitmap: Option<&[u8]>,
    offs: &mut [u16],
) {
    // SAFETY: `v.maxoff` has `v.npages` entries.
    let mo = unsafe { *v.maxoff.add(p as usize) };
    let mut n = 0usize;
    for o in 1..=u32::from(mo) {
        let keep = match bitmap {
            None => true,
            Some(bm) => ((bm[((o - 1) / 8) as usize] >> ((o - 1) % 8)) & 1) != 0,
        };
        if keep {
            offs[n] = o as u16;
            n += 1;
        }
    }
}

#[inline]
unsafe fn alloc_typed<T>(n: usize, zero: bool) -> *mut T {
    // SAFETY: allocates `n` elements of `T` in `CurrentMemoryContext`.
    unsafe {
        host_alloc(
            ptr::null_mut(),
            n * size_of::<T>(),
            core::mem::align_of::<T>(),
            zero,
        )
    }
    .cast::<T>()
}

pub(crate) fn sparse_valid(bm: &[u8], mo: u32, cnt: u32) -> bool {
    let nb = mo.div_ceil(8) as usize;
    if bm.len() < nb {
        return false;
    }
    let pop: u32 = bm[..nb].iter().map(|b| b.count_ones()).sum();
    let last_byte = bm[((mo - 1) / 8) as usize];
    let last_bit = (last_byte >> ((mo - 1) % 8)) & 1;
    let tail_zero = mo.is_multiple_of(8) || (last_byte >> (mo % 8)) == 0;
    pop == cnt && last_bit != 0 && tail_zero
}

#[inline]
pub(crate) fn chunk_fits_leaf(def: &SiftColDef, c: &SiftCChunkC) -> bool {
    let is_str = def.store == SIFT_COLS_STR && def.kind == SIFT_COLK_SCALAR;
    (c.enc == SIFT_COLENC_STRS) == (def.store == SIFT_COLS_VAR)
        && (c.enc != SIFT_COLENC_ISTR || is_str)
}

pub(crate) fn get_packed(p: &[u8], n: u32, bits: u32, out: &mut [u32]) -> bool {
    let need = ((u64::from(n) * u64::from(bits)).div_ceil(8)) as usize;
    if need > p.len() || out.len() < (n as usize) {
        return false;
    }
    if bits == 0 {
        out[..n as usize].fill(0);
        return true;
    }
    let mask = if bits == 32 {
        u64::from(u32::MAX)
    } else {
        (1u64 << bits) - 1
    };
    let mut bitpos = 0u64;
    for slot in &mut out[..n as usize] {
        let at = (bitpos >> 3) as usize;
        let shift = (bitpos & 7) as u32;
        let w = if at + 8 <= p.len() {
            let b = &p[at..at + 8];
            u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
        } else {
            let mut acc = 0u64;
            for (k, &byte) in p[at..].iter().enumerate() {
                acc |= u64::from(byte) << (8 * k);
            }
            acc
        };
        *slot = ((w >> shift) & mask) as u32;
        bitpos += u64::from(bits);
    }
    true
}

#[inline]
pub(crate) fn keyed_dir_bytes(nrows: u32, np: u32, bw: [u32; 3]) -> u64 {
    24 + (u64::from(np.saturating_sub(1)) * u64::from(bw[0])).div_ceil(8)
        + (u64::from(np) * u64::from(bw[1])).div_ceil(8)
        + (u64::from(nrows) * u64::from(bw[2])).div_ceil(8)
}

fn plain_dir_end(rec: &[u8], np: u32, ncols: i32) -> u64 {
    let mut pos = (UNIT_HEAD as u64) + u64::from(np + 1) * 4 + u64::from(np) * 2;
    if pos > (rec.len() as u64) {
        return pos;
    }
    let rs_base = UNIT_HEAD;
    let mo_base = UNIT_HEAD + ((np + 1) as usize) * 4;
    for p in 0..(np as usize) {
        let r0 = u32::from_le_bytes([
            rec[rs_base + 4 * p],
            rec[rs_base + 4 * p + 1],
            rec[rs_base + 4 * p + 2],
            rec[rs_base + 4 * p + 3],
        ]);
        let r1 = u32::from_le_bytes([
            rec[rs_base + 4 * (p + 1)],
            rec[rs_base + 4 * (p + 1) + 1],
            rec[rs_base + 4 * (p + 1) + 2],
            rec[rs_base + 4 * (p + 1) + 3],
        ]);
        let mo = u32::from(u16::from_le_bytes([
            rec[mo_base + 2 * p],
            rec[mo_base + 2 * p + 1],
        ]));
        if r1 <= r0 || mo < (r1 - r0) || mo > MAX_HEAP_TUPLES_PER_PAGE {
            return 0;
        }
        let cnt = r1 - r0;
        pos += if mo == cnt { 0 } else { u64::from(mo + 7) / 8 };
    }
    ((pos + 3) & !3u64) + 8 * (ncols.max(0) as u64)
}

/// Computes how many leading bytes are needed to parse a unit's header + chunk table.
///
/// # Safety
/// `rec` must be readable for `avail` bytes when `avail > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cunit_head_need(
    rec: *const u8,
    avail: u32,
    len: u32,
    ncols: c_int,
) -> u32 {
    if rec.is_null() || avail < 24 || ((rec as usize) & 7) != 0 {
        return 0;
    }
    // SAFETY: caller guarantees `rec` holds `avail` readable bytes.
    let raw = unsafe { slice::from_raw_parts(rec, avail as usize) };
    let mut head = [0u32; 6];
    for (i, h) in head.iter_mut().enumerate() {
        *h = u32::from_le_bytes([raw[4 * i], raw[4 * i + 1], raw[4 * i + 2], raw[4 * i + 3]]);
    }
    if head[0] == COLU_MAGIC {
        if (avail as usize) < UNIT_HEAD || (head[2] as usize) > SIFT_SB_PAGES {
            return 0;
        }
        let need = plain_dir_end(raw, head[2], ncols);
        return if need > u64::from(avail) && need <= u64::from(len) {
            need as u32
        } else {
            0
        };
    }
    if head[0] != COLK_MAGIC {
        return 0;
    }
    let bw = [
        head[3] & 0xFF,
        (head[3] >> 8) & 0xFF,
        (head[3] >> 16) & 0xFF,
    ];
    if head[1] > SIFT_COL_UNIT_MAX_ROWS
        || head[2] > head[1]
        || bw[0] > 32
        || bw[1] > 32
        || bw[2] > 16
    {
        return 0;
    }
    let need = if (head[3] & COLK_TABFIRST) != 0 {
        24 + 8 * (ncols.max(0) as u64)
    } else {
        ((keyed_dir_bytes(head[1], head[2], bw) + 3) & !3u64) + 8 * (ncols.max(0) as u64)
    };
    if need > u64::from(avail) && need <= u64::from(len) {
        need as u32
    } else {
        0
    }
}

pub(crate) fn keyed_decode(v: &mut SiftCUnitViewC, avail: u32) -> bool {
    let nrows = v.nrows;
    let np = v.npages;
    let bw = [
        v.kwidths & 0xFF,
        (v.kwidths >> 8) & 0xFF,
        (v.kwidths >> 16) & 0xFF,
    ];
    let at0 = if v.kbody_at != 0 {
        v.kbody_at as usize
    } else {
        24
    };
    if at0 > (avail as usize) || v.rec.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `v.rec` has `avail` readable bytes.
    let mut p = unsafe { slice::from_raw_parts(v.rec.add(at0), (avail as usize) - at0) };
    let mut delta = vec![0u32; (np as usize).max(1)];
    let mut cnt = vec![0u32; (np as usize).max(1)];

    let ndelta = np.saturating_sub(1);
    if !get_packed(p, ndelta, bw[0], &mut delta) {
        return false;
    }
    if np > 0 {
        delta[(np - 1) as usize] = 0;
    }
    let dbytes = ((u64::from(ndelta) * u64::from(bw[0])).div_ceil(8)) as usize;
    p = &p[dbytes..];
    if !get_packed(p, np, bw[1], &mut cnt) {
        return false;
    }
    let cbytes = ((u64::from(np) * u64::from(bw[1])).div_ceil(8)) as usize;
    let obytes = ((u64::from(nrows) * u64::from(bw[2])).div_ceil(8)) as usize;
    if obytes > p.len() - cbytes {
        return false;
    }
    p = &p[cbytes..];
    v.koff_bits = p.as_ptr();
    v.koff_left = p.len() as u64;

    // SAFETY: allocates `blocks`, `rowstart`, `koff`, `kdone` in `CurrentMemoryContext`.
    let blocks_ptr = unsafe { alloc_typed::<u32>((np as usize).max(1), false) };
    // SAFETY: allocates `rowstart[np + 1]` in `CurrentMemoryContext`.
    let rowstart_ptr = unsafe { alloc_typed::<u32>((np as usize) + 1, false) };
    if blocks_ptr.is_null() || rowstart_ptr.is_null() {
        return false;
    }
    // SAFETY: allocated above with matching sizes.
    let blocks = unsafe { slice::from_raw_parts_mut(blocks_ptr, (np as usize).max(1)) };
    // SAFETY: allocated above with `np + 1` elements.
    let rowstart = unsafe { slice::from_raw_parts_mut(rowstart_ptr, (np as usize) + 1) };

    let mut blk = u64::from(v.kblk0);
    let mut rows = 0u64;
    rowstart[0] = 0;
    for q in 0..(np as usize) {
        blocks[q] = blk as u32;
        rows += u64::from(cnt[q]) + 1;
        rowstart[q + 1] = rows as u32;
        blk += u64::from(delta[q]) + 1;
    }
    if rows != u64::from(nrows) || (np > 0 && blk > u64::from(MAX_BLOCK_NUMBER)) {
        return false;
    }
    if np > 0 && blocks[(np - 1) as usize] != v.kblk1 {
        return false;
    }
    // SAFETY: allocates `koff` and zeroed `kdone` in `CurrentMemoryContext`.
    let koff_ptr = unsafe { alloc_typed::<u16>((nrows as usize).max(1), false) };
    // SAFETY: allocates zeroed `kdone` in `CurrentMemoryContext`.
    let kdone_ptr = unsafe { alloc_typed::<bool>((np as usize).max(1), true) };
    if koff_ptr.is_null() || kdone_ptr.is_null() {
        return false;
    }
    v.rowstart = rowstart_ptr;
    v.blocks = blocks_ptr;
    v.koff = koff_ptr;
    v.kdone = kdone_ptr;
    true
}

pub(crate) unsafe fn keyed_load_inner(v: *mut SiftCUnitViewC) -> Result<(), SiftError> {
    // SAFETY: caller guarantees valid `v`.
    let vr = unsafe { &mut *v };
    if !vr.keyed || !vr.blocks.is_null() {
        return Ok(());
    }
    if !keyed_decode(vr, vr.len) {
        return Err(keyed_corrupt_err());
    }
    Ok(())
}

pub(crate) unsafe fn keyed_page_offsets_inner<'a>(
    v: *mut SiftCUnitViewC,
    p: u32,
) -> Result<&'a [u16], SiftError> {
    // SAFETY: caller guarantees valid `v`.
    unsafe { keyed_load_inner(v)? };
    // SAFETY: `v` is valid and `rowstart`, `kdone`, `koff` are populated.
    let vr = unsafe { &mut *v };
    // SAFETY: `p < vr.npages`, so `p` and `p + 1` are valid indices into `rowstart`.
    let r0 = unsafe { *vr.rowstart.add(p as usize) };
    // SAFETY: `p + 1 <= vr.npages`.
    let r1 = unsafe { *vr.rowstart.add(p as usize + 1) };
    let cnt = (r1 - r0) as usize;
    // SAFETY: `vr.kdone` has `vr.npages` entries.
    if unsafe { *vr.kdone.add(p as usize) } {
        // SAFETY: `vr.koff` has `vr.nrows` entries and `r0 + cnt <= vr.nrows`.
        return Ok(unsafe { slice::from_raw_parts(vr.koff.add(r0 as usize), cnt) });
    }
    let first = r0 & !7u32;
    let bits = (vr.kwidths >> 16) & 0xFF;
    let byte_off = ((u64::from(first) * u64::from(bits)) / 8) as usize;
    if r1 - r0 > MAX_HEAP_TUPLES_PER_PAGE || (byte_off as u64) > vr.koff_left {
        return Err(keyed_corrupt_err());
    }
    // SAFETY: `vr.koff_bits` has `vr.koff_left` readable bytes.
    let slice_bits = unsafe {
        slice::from_raw_parts(
            vr.koff_bits.add(byte_off),
            (vr.koff_left as usize) - byte_off,
        )
    };
    let mut off = [0u32; (MAX_HEAP_TUPLES_PER_PAGE as usize) + 8];
    if !get_packed(slice_bits, r1 - first, bits, &mut off) {
        return Err(keyed_corrupt_err());
    }
    for r in r0..r1 {
        let o = off[(r - first) as usize];
        if o >= MAX_HEAP_TUPLES_PER_PAGE || (r > r0 && o <= off[(r - first - 1) as usize]) {
            return Err(keyed_corrupt_err());
        }
        // SAFETY: `r < vr.nrows`, within `vr.koff`.
        unsafe { *vr.koff.add(r as usize) = (o + 1) as u16 };
    }
    // SAFETY: `p < vr.npages`.
    unsafe { *vr.kdone.add(p as usize) = true };
    // SAFETY: `vr.koff[r0..r1]` was just initialized.
    Ok(unsafe { slice::from_raw_parts(vr.koff.add(r0 as usize), cnt) })
}

pub(crate) unsafe fn page_offsets_all_inner(v: *mut SiftCUnitViewC) -> Result<(), SiftError> {
    // SAFETY: caller guarantees valid `v`.
    let vr = unsafe { &mut *v };
    if !vr.keyed {
        return Ok(());
    }
    // SAFETY: `v` is valid.
    unsafe { keyed_load_inner(v)? };
    let nrows = vr.nrows as usize;
    let npages = vr.npages as usize;
    let bits = (vr.kwidths >> 16) & 0xFF;
    let mut off = vec![0u32; nrows.max(1)];
    // SAFETY: `vr.koff_bits` has `vr.koff_left` readable bytes.
    let kbits = unsafe { slice::from_raw_parts(vr.koff_bits, vr.koff_left as usize) };
    if !get_packed(kbits, vr.nrows, bits, &mut off) {
        return Err(keyed_corrupt_err());
    }
    for p in 0..npages {
        // SAFETY: `p < npages`.
        if unsafe { *vr.kdone.add(p) } {
            continue;
        }
        // SAFETY: `p + 1 <= npages`.
        let r0 = unsafe { *vr.rowstart.add(p) } as usize;
        // SAFETY: `p + 1 <= npages`.
        let r1 = unsafe { *vr.rowstart.add(p + 1) } as usize;
        for r in r0..r1 {
            if off[r] >= MAX_HEAP_TUPLES_PER_PAGE || (r > r0 && off[r] <= off[r - 1]) {
                return Err(keyed_corrupt_err());
            }
            // SAFETY: `r < nrows`.
            unsafe { *vr.koff.add(r) = (off[r] + 1) as u16 };
        }
        // SAFETY: `p < npages`.
        unsafe { *vr.kdone.add(p) = true };
    }
    Ok(())
}

/// Rust backend for `sift_cunit_keyed_load` (caller loads `kbody` before calling).
///
/// # Safety
/// `v` must be valid with `kbody` present; `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cunit_keyed_load(
    v: *const SiftCUnitViewC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if v.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `v`.
        unsafe { keyed_load_inner(v.cast_mut()) }
    })
}

/// Rust backend for `sift_cunit_page_offsets_all`.
///
/// # Safety
/// `v` must be valid with `kbody` present; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cunit_page_offsets_all(
    v: *const SiftCUnitViewC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if v.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `v`.
        unsafe { page_offsets_all_inner(v.cast_mut()) }
    })
}

/// Rust backend for `sift_cunit_page_offsets`.
///
/// # Safety
/// `v` must be valid with `kbody` present; `offs` must hold `MaxHeapTuplesPerPage` `u16`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cunit_page_offsets(
    v: *const SiftCUnitViewC,
    p: u32,
    offs: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if v.is_null() || offs.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `v`.
        let vr = unsafe { &*v };
        if vr.keyed {
            // SAFETY: caller guarantees `kbody` is present.
            let ko = unsafe { keyed_page_offsets_inner(v.cast_mut(), p)? };
            // SAFETY: `offs` has room for `ko.len()` entries.
            unsafe { ptr::copy_nonoverlapping(ko.as_ptr(), offs, ko.len()) };
        } else {
            let sl = page_sparse_len_inner(vr, p);
            let bm = if sl > 0 {
                let soff = page_sparse_off(vr, p) as usize;
                // SAFETY: `vr.sparse` covers all sparse bitmaps in the unit.
                Some(unsafe { slice::from_raw_parts(vr.sparse.add(soff), sl as usize) })
            } else {
                None
            };
            // SAFETY: `offs` has room for `MaxHeapTuplesPerPage` entries.
            let dst = unsafe { slice::from_raw_parts_mut(offs, MAX_HEAP_TUPLES_PER_PAGE as usize) };
            page_offsets_plain(vr, p, bm, dst);
        }
        Ok(())
    })
}

/// Rust backend for `sift_cunit_keyed_walk_begin` (caller loads `kbody` before calling).
///
/// # Safety
/// `v` and `w` must be valid; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cunit_keyed_walk_begin(
    v: *const SiftCUnitViewC,
    w: *mut SiftCKeyedWalkC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if v.is_null() || w.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `v`.
        let vr = unsafe { &*v };
        let np = vr.npages;
        let bw = [
            vr.kwidths & 0xFF,
            (vr.kwidths >> 8) & 0xFF,
            (vr.kwidths >> 16) & 0xFF,
        ];
        let at = if vr.kbody_at != 0 {
            u64::from(vr.kbody_at)
        } else {
            24
        };
        let dbytes = (u64::from(np.saturating_sub(1)) * u64::from(bw[0])).div_ceil(8);
        let cbytes = (u64::from(np) * u64::from(bw[1])).div_ceil(8);
        let obytes = (u64::from(vr.nrows) * u64::from(bw[2])).div_ceil(8);
        if at + dbytes + cbytes + obytes > u64::from(vr.len) {
            return Err(keyed_corrupt_err());
        }
        // SAFETY: bounds checked above against `vr.len`.
        let dp = unsafe { vr.rec.add(at as usize) };
        // SAFETY: bounds checked above.
        let cp = unsafe { dp.add(dbytes as usize) };
        // SAFETY: bounds checked above.
        let op = unsafe { cp.add(cbytes as usize) };
        let dleft = u64::from(vr.len) - at;
        let cleft = dleft - dbytes;
        let oleft = cleft - cbytes;
        // SAFETY: caller guarantees `w` is writable.
        unsafe {
            *w = SiftCKeyedWalkC {
                dp,
                cp,
                op,
                dleft,
                cleft,
                oleft,
                bwd: bw[0],
                bwc: bw[1],
                bwo: bw[2],
                dbit: 0,
                cbit: 0,
                q: 0,
                np,
                nrows: vr.nrows,
                row: 0,
                blk: vr.kblk0,
                last: vr.kblk1,
            };
        }
        Ok(())
    })
}

#[inline]
pub(crate) unsafe fn keyed_get(p: *const u8, avail: u64, bitpos: u64, bits: u32) -> u32 {
    if bits == 0 {
        return 0;
    }
    let at = bitpos >> 3;
    let w = if at + 8 <= avail {
        // SAFETY: `at + 8 <= avail` within caller's buffer.
        let b = unsafe { slice::from_raw_parts(p.add(at as usize), 8) };
        u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
    } else {
        let mut acc = 0u64;
        for k in 0..(avail - at) {
            // SAFETY: `at + k < avail`.
            acc |= u64::from(unsafe { *p.add((at + k) as usize) }) << (8 * k);
        }
        acc
    };
    let mask = if bits == 32 {
        u64::from(u32::MAX)
    } else {
        (1u64 << bits) - 1
    };
    ((w >> (bitpos & 7)) & mask) as u32
}

/// Rust backend for `sift_cunit_keyed_walk_batch`.
///
/// # Safety
/// `w` must be valid; `blk`, `row`, `cnt` must hold `SIFT_CKEYED_BATCH` writable `u32`s; `n_out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cunit_keyed_walk_batch(
    w: *mut SiftCKeyedWalkC,
    blk_out: *mut u32,
    row_out: *mut u32,
    cnt_out: *mut u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if w.is_null()
            || blk_out.is_null()
            || row_out.is_null()
            || cnt_out.is_null()
            || n_out.is_null()
        {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `w`.
        let wr = unsafe { &mut *w };
        let n = SIFT_CKEYED_BATCH.min(wr.np - wr.q);
        let mut dbit = wr.dbit;
        let mut cbit = wr.cbit;
        let mut b = u64::from(wr.blk);
        let mut r = u64::from(wr.row);
        for i in 0..n {
            if wr.q + i > 0 {
                // SAFETY: `wr.dp` covers `wr.dleft` bytes.
                let x = unsafe { keyed_get(wr.dp, wr.dleft, dbit, wr.bwd) };
                dbit += u64::from(wr.bwd);
                b += u64::from(x) + 1;
            }
            // SAFETY: `wr.cp` covers `wr.cleft` bytes.
            let c = u64::from(unsafe { keyed_get(wr.cp, wr.cleft, cbit, wr.bwc) }) + 1;
            cbit += u64::from(wr.bwc);
            if c > u64::from(MAX_HEAP_TUPLES_PER_PAGE) {
                return Err(keyed_corrupt_err());
            }
            // SAFETY: `i < n <= SIFT_CKEYED_BATCH`.
            unsafe {
                *blk_out.add(i as usize) = b as u32;
                *row_out.add(i as usize) = r as u32;
                *cnt_out.add(i as usize) = c as u32;
            }
            r += c;
        }
        if b >= u64::from(MAX_BLOCK_NUMBER) || r > u64::from(wr.nrows) {
            return Err(keyed_corrupt_err());
        }
        wr.dbit = dbit;
        wr.cbit = cbit;
        wr.blk = b as u32;
        wr.row = r as u32;
        wr.q += n;
        // SAFETY: `n_out` is writable.
        unsafe { *n_out = n };
        Ok(())
    })
}

/// Rust backend for `sift_cunit_keyed_walk_end`.
///
/// # Safety
/// `w` must be valid; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cunit_keyed_walk_end(
    w: *const SiftCKeyedWalkC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if w.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `w`.
        let wr = unsafe { &*w };
        if wr.q != wr.np || wr.row != wr.nrows || (wr.np > 0 && wr.blk != wr.last) {
            return Err(keyed_corrupt_err());
        }
        Ok(())
    })
}

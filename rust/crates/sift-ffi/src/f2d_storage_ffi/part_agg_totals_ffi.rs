//! Live C-ABI cutover for `src/col/f2/part/agg_totals.c`, backed by
//! `sift_f2_part::agg_totals`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::agg_totals::{
    AggTotalsCol, AggTotalsHdr, GranSum, SIFT_AGG_TOTALS_MAGIC, SIFT_AGG_TOTALS_VERSION,
    SIFT_AGGTOT_F_HAS_EXC, SIFT_AGGTOT_F_HAS_MINMAX, SIFT_AGGTOT_F_OVERFLOW, i128_add_checked,
};
use sift_f2_wire::page::crc32c;

use crate::f2d_storage_ffi::abi::{
    CColIn, SEC_AGG_TOTALS, SIFT_CELL_INT, SIFT_CHINT_AUTO, SIFT_CHINT_NUM64, pg_alloc,
    sift_f2d_alloc_huge, sift_f2d_part_read_sec_try, sift_f2d_repalloc_huge,
};
use crate::f2d_storage_ffi::abi_structs::CSiftPart;
use crate::f2d_storage_ffi::err_from_buf;
use crate::ffi_guard;

#[cfg(feature = "testing")]
use crate::f2d_storage_ffi::stor_pg::sift_f2d_phase_visit;

#[cfg(feature = "testing")]
#[inline]
fn f2d_phase_visit(which: c_int) {
    // SAFETY: pure counter increment under `SIFT_TESTING`, never throws.
    unsafe { sift_f2d_phase_visit(which) };
}

#[cfg(not(feature = "testing"))]
#[inline]
fn f2d_phase_visit(_which: c_int) {}

#[repr(C)]
struct TotalsBuildCol {
    leaf: u16,
    kind: u8,
    flags: u8,
    scale: i32,
    nn: u64,
    sum_lo: u64,
    sum_hi: i64,
    min: i64,
    max: i64,
    sums: *mut GranSum,
}

#[repr(C)]
#[derive(Debug)]
pub struct CAggTotalsBuilder {
    ncols: c_int,
    gcap: u32,
    cols: *mut TotalsBuildCol,
}

const ERR_HDR: &[u8] = b"SEC_AGG_TOTALS header or column directory is invalid\0";
const ERR_LEAF: &[u8] = b"SEC_AGG_TOTALS column leaf out of range\0";
const ERR_CRC: &[u8] = b"SEC_AGG_TOTALS column sums CRC mismatch\0";
const ERR_SUM: &[u8] = b"SEC_AGG_TOTALS part sum does not match granule sums\0";

#[inline]
fn col_eligible(c: &CColIn) -> bool {
    c.kind == (SIFT_CELL_INT as i32)
        && c.group1 == 0
        && !c.astext
        && (c.hint == SIFT_CHINT_AUTO || c.hint == SIFT_CHINT_NUM64)
}

unsafe fn builder_grow(b: *mut CAggTotalsBuilder, need: u32) {
    f2d_phase_visit(1);
    // SAFETY: `b` is a valid builder pointer.
    let br = unsafe { &mut *b };
    if need <= br.gcap {
        return;
    }
    let new_cap = if br.gcap == 0 {
        need.max(16)
    } else {
        (u64::from(need).max(u64::from(br.gcap) * 2)).min(u64::from(u32::MAX)) as u32
    };
    let old_sz = (br.gcap as usize) * core::mem::size_of::<GranSum>();
    let new_sz = (new_cap as usize) * core::mem::size_of::<GranSum>();
    let mut eb = SiftErrBuf::zeroed();
    for k in 0..(br.ncols as usize) {
        // SAFETY: `k < br.ncols`.
        let tc = unsafe { &mut *br.cols.add(k) };
        let p = if tc.sums.is_null() {
            // SAFETY: allocates in CurrentMemoryContext via SIFT_HOST_TRY.
            unsafe { sift_f2d_alloc_huge(ptr::null_mut(), new_sz, false, &mut eb) }
        } else {
            // SAFETY: reallocates `tc.sums` via SIFT_HOST_TRY.
            unsafe { sift_f2d_repalloc_huge(tc.sums.cast::<c_void>(), new_sz, &mut eb) }
        };
        if p.is_null() {
            return;
        }
        // SAFETY: newly grown tail `[old_sz..new_sz)` is writable.
        unsafe { ptr::write_bytes(p.cast::<u8>().add(old_sz), 0, new_sz - old_sz) };
        tc.sums = p.cast::<GranSum>();
    }
    br.gcap = new_cap;
}

/// # Safety
/// `cols` holds `nc` readable `CColIn` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_agg_totals_begin(
    nc: c_int,
    cols: *const CColIn,
    ng_hint: u32,
) -> *mut CAggTotalsBuilder {
    f2d_phase_visit(2);
    if nc <= 0 || cols.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `cols` has `nc` entries.
    let cslice = unsafe { slice::from_raw_parts(cols, nc as usize) };
    let n = cslice.iter().filter(|c| col_eligible(c)).count();
    if n == 0 {
        return ptr::null_mut();
    }
    // SAFETY: allocates builder in CurrentMemoryContext.
    let b = unsafe {
        pg_alloc(
            ptr::null_mut(),
            core::mem::size_of::<CAggTotalsBuilder>(),
            true,
        )
    }
    .cast::<CAggTotalsBuilder>();
    // SAFETY: allocates per-column state in CurrentMemoryContext.
    let arr = unsafe {
        pg_alloc(
            ptr::null_mut(),
            n * core::mem::size_of::<TotalsBuildCol>(),
            true,
        )
    }
    .cast::<TotalsBuildCol>();
    if b.is_null() || arr.is_null() {
        return ptr::null_mut();
    }
    let mut idx = 0usize;
    for (c, col) in cslice.iter().enumerate() {
        if !col_eligible(col) {
            continue;
        }
        let is_num64 = col.hint == SIFT_CHINT_NUM64;
        // SAFETY: `idx < n`.
        unsafe {
            *arr.add(idx) = TotalsBuildCol {
                leaf: c as u16,
                kind: if is_num64 { 2 } else { 1 },
                flags: 0,
                scale: if is_num64 { i32::from(col.scale) } else { 0 },
                nn: 0,
                sum_lo: 0,
                sum_hi: 0,
                min: i64::MAX,
                max: i64::MIN,
                sums: ptr::null_mut(),
            };
        }
        idx += 1;
    }
    // SAFETY: `b` is writable.
    unsafe {
        (*b).ncols = n as c_int;
        (*b).gcap = 0;
        (*b).cols = arr;
    }
    if ng_hint > 0 {
        // SAFETY: `b` is initialized.
        unsafe { builder_grow(b, ng_hint) };
    }
    b
}

/// # Safety
/// `b` is null or a valid builder; `gcols` holds `nc` readable `CColIn` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_agg_totals_add_granule(
    b: *mut CAggTotalsBuilder,
    g: u32,
    cnt: c_int,
    nc: c_int,
    gcols: *const CColIn,
) {
    f2d_phase_visit(5);
    if b.is_null() || gcols.is_null() || nc <= 0 || cnt < 0 {
        return;
    }
    // SAFETY: grows `b` to accommodate granule `g`.
    unsafe { builder_grow(b, g + 1) };
    // SAFETY: `b` and `gcols` are valid.
    let br = unsafe { &mut *b };
    // SAFETY: caller guarantees `gcols` has `nc` entries.
    let cslice = unsafe { slice::from_raw_parts(gcols, nc as usize) };
    let nrows = cnt as usize;
    for k in 0..(br.ncols as usize) {
        // SAFETY: `k < br.ncols`.
        let tc = unsafe { &mut *br.cols.add(k) };
        if usize::from(tc.leaf) >= cslice.len() {
            continue;
        }
        let col = &cslice[usize::from(tc.leaf)];
        f2d_phase_visit(3);
        let has_exc = if col.tag.is_null() {
            false
        } else {
            // SAFETY: `col.tag` holds `nrows` bytes.
            unsafe { slice::from_raw_parts(col.tag, nrows) }
                .iter()
                .any(|&t| t != 0)
        };
        if has_exc {
            tc.flags |= SIFT_AGGTOT_F_HAS_EXC;
            // SAFETY: `g < br.gcap`.
            unsafe { *tc.sums.add(g as usize) = GranSum { lo: 0, hi: 0 } };
            continue;
        }
        f2d_phase_visit(4);
        // SAFETY: `col.i` holds `nrows` i64s when `nrows > 0`.
        let vals = if nrows == 0 {
            &[]
        } else {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { slice::from_raw_parts(col.i, nrows) }
        };
        // SAFETY: `col.isnull` is null or holds `nrows` bools.
        let nulls = if col.isnull.is_null() || nrows == 0 {
            None
        } else {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            Some(unsafe { slice::from_raw_parts(col.isnull, nrows) })
        };
        let mut total: i128 = 0;
        let mut gnn: u64 = 0;
        let mut gmin = i64::MAX;
        let mut gmax = i64::MIN;
        for (r, &v) in vals.iter().enumerate() {
            if nulls.is_some_and(|ns| ns[r]) {
                continue;
            }
            total += i128::from(v);
            gnn += 1;
            if v < gmin {
                gmin = v;
            }
            if v > gmax {
                gmax = v;
            }
        }
        let gs = GranSum {
            lo: total as u64,
            hi: (total >> 64) as i64,
        };
        // SAFETY: `g < br.gcap`.
        unsafe { *tc.sums.add(g as usize) = gs };
        tc.nn += gnn;
        if !i128_add_checked(&mut tc.sum_lo, &mut tc.sum_hi, gs.lo, gs.hi) {
            tc.flags |= SIFT_AGGTOT_F_OVERFLOW;
        }
        if gnn > 0 {
            if (tc.flags & SIFT_AGGTOT_F_HAS_MINMAX) == 0 {
                tc.min = gmin;
                tc.max = gmax;
                tc.flags |= SIFT_AGGTOT_F_HAS_MINMAX;
            } else {
                if gmin < tc.min {
                    tc.min = gmin;
                }
                if gmax > tc.max {
                    tc.max = gmax;
                }
            }
        }
    }
}

/// # Safety
/// `b` is null or a valid builder; `len_out` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_agg_totals_finish(
    b: *mut CAggTotalsBuilder,
    ngranules: u32,
    len_out: *mut u64,
) -> *mut c_void {
    f2d_phase_visit(6);
    if !len_out.is_null() {
        // SAFETY: `len_out` is writable.
        unsafe { *len_out = 0 };
    }
    if b.is_null() || ngranules == 0 {
        return ptr::null_mut();
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &*b };
    if br.ncols <= 0 {
        return ptr::null_mut();
    }
    let nc = br.ncols as u64;
    let col_bytes = u64::from(ngranules) * (core::mem::size_of::<GranSum>() as u64);
    let hdr_bytes = (core::mem::size_of::<AggTotalsHdr>() as u64)
        + nc * (core::mem::size_of::<AggTotalsCol>() as u64);
    let total_bytes = hdr_bytes + nc * col_bytes;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates output section in CurrentMemoryContext.
    let buf = unsafe { sift_f2d_alloc_huge(ptr::null_mut(), total_bytes as usize, false, &mut eb) }
        .cast::<u8>();
    if buf.is_null() {
        return ptr::null_mut();
    }
    let hdr = AggTotalsHdr {
        magic: SIFT_AGG_TOTALS_MAGIC,
        version: SIFT_AGG_TOTALS_VERSION,
        ncols: br.ncols as u16,
        ngranules,
        flags: 0,
    };
    // SAFETY: `buf` has at least `hdr_bytes` bytes.
    unsafe { ptr::write(buf.cast::<AggTotalsHdr>(), hdr) };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let cols_ptr = unsafe {
        buf.add(core::mem::size_of::<AggTotalsHdr>())
            .cast::<AggTotalsCol>()
    };
    for k in 0..(br.ncols as usize) {
        // SAFETY: `k < br.ncols`.
        let tc = unsafe { &*br.cols.add(k) };
        let off = hdr_bytes + (k as u64) * col_bytes;
        // SAFETY: `tc.sums` holds `ngranules` `GranSum`s and `buf + off` is writable.
        unsafe {
            ptr::copy_nonoverlapping(
                tc.sums.cast::<u8>(),
                buf.add(off as usize),
                col_bytes as usize,
            );
        }
        // SAFETY: `buf + off` holds `col_bytes` initialized bytes.
        let crc =
            crc32c(unsafe { slice::from_raw_parts(buf.add(off as usize), col_bytes as usize) });
        let has_mm = (tc.flags & SIFT_AGGTOT_F_HAS_MINMAX) != 0;
        let col = AggTotalsCol {
            leaf: tc.leaf,
            kind: tc.kind,
            flags: tc.flags,
            scale: tc.scale,
            sums_off: off,
            nn: tc.nn,
            sum_lo: tc.sum_lo,
            sum_hi: tc.sum_hi,
            min: if has_mm { tc.min } else { 0 },
            max: if has_mm { tc.max } else { 0 },
            sums_crc: crc,
            reserved: 0,
        };
        // SAFETY: `k < br.ncols`.
        unsafe { ptr::write(cols_ptr.add(k), col) };
    }
    if !len_out.is_null() {
        // SAFETY: `len_out` is writable.
        unsafe { *len_out = total_bytes };
    }
    buf.cast::<c_void>()
}

/// # Safety
/// `sec` holds `len` readable bytes when non-null; `hdr_out` and `cols_out` are nullable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_totals_validate(
    sec: *const c_void,
    len: u64,
    ngranules: u32,
    hdr_out: *mut *const AggTotalsHdr,
    cols_out: *mut *const AggTotalsCol,
) -> bool {
    f2d_phase_visit(7);
    let hdr_sz = core::mem::size_of::<AggTotalsHdr>() as u64;
    if sec.is_null() || len < hdr_sz {
        return false;
    }
    // SAFETY: `sec` has at least `hdr_sz` readable bytes.
    let hdr = unsafe { &*sec.cast::<AggTotalsHdr>() };
    if hdr.magic != SIFT_AGG_TOTALS_MAGIC
        || hdr.version != SIFT_AGG_TOTALS_VERSION
        || hdr.ngranules != ngranules
        || hdr.flags != 0
    {
        return false;
    }
    let hdr_bytes = hdr_sz + u64::from(hdr.ncols) * (core::mem::size_of::<AggTotalsCol>() as u64);
    if hdr_bytes > len {
        return false;
    }
    let col_bytes = u64::from(ngranules) * (core::mem::size_of::<GranSum>() as u64);
    // SAFETY: `hdr_bytes <= len`, so `hdr.ncols` entries are in bounds.
    let cols_ptr = unsafe { sec.cast::<u8>().add(hdr_sz as usize).cast::<AggTotalsCol>() };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let cols = unsafe { slice::from_raw_parts(cols_ptr, usize::from(hdr.ncols)) };
    for (k, c) in cols.iter().enumerate() {
        if k > 0 && c.leaf <= cols[k - 1].leaf {
            return false;
        }
        if c.kind != 1 && c.kind != 2 {
            return false;
        }
        if c.sums_off < hdr_bytes
            || c.sums_off > len
            || len - c.sums_off < col_bytes
            || (c.sums_off & 7) != 0
        {
            return false;
        }
    }
    if !hdr_out.is_null() {
        // SAFETY: caller guarantees `hdr_out` is writable.
        unsafe { *hdr_out = hdr };
    }
    if !cols_out.is_null() {
        // SAFETY: caller guarantees `cols_out` is writable.
        unsafe { *cols_out = cols_ptr };
    }
    true
}

/// # Safety
/// `sec`, `hdr`, and `col` are valid pointers into a validated `SEC_AGG_TOTALS` section.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_totals_col_sums(
    sec: *const c_void,
    len: u64,
    hdr: *const AggTotalsHdr,
    col: *const AggTotalsCol,
) -> *const GranSum {
    if sec.is_null() || hdr.is_null() || col.is_null() {
        return ptr::null();
    }
    // SAFETY: pointers are valid.
    let (h, c) = unsafe { (&*hdr, &*col) };
    let col_bytes = u64::from(h.ngranules) * (core::mem::size_of::<GranSum>() as u64);
    if c.sums_off > len || len - c.sums_off < col_bytes {
        return ptr::null();
    }
    // SAFETY: `[sums_off..sums_off + col_bytes)` is in bounds of `sec`.
    let p = unsafe { sec.cast::<u8>().add(c.sums_off as usize) };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let bytes = unsafe { slice::from_raw_parts(p, col_bytes as usize) };
    if crc32c(bytes) != c.sums_crc {
        return ptr::null();
    }
    p.cast::<GranSum>()
}

/// # Safety
/// `sec` holds `len` readable bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_totals_check(
    sec: *const c_void,
    len: u64,
    ngranules: u32,
    part_ncols: u16,
) -> *const c_char {
    f2d_phase_visit(8);
    let mut hdr: *const AggTotalsHdr = ptr::null();
    let mut cols: *const AggTotalsCol = ptr::null();
    // SAFETY: validates `sec` and populates `hdr` and `cols`.
    if !unsafe { sift_agg_totals_validate(sec, len, ngranules, &mut hdr, &mut cols) } {
        return ERR_HDR.as_ptr().cast::<c_char>();
    }
    // SAFETY: validated above.
    let h = unsafe { &*hdr };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let cslice = unsafe { slice::from_raw_parts(cols, usize::from(h.ncols)) };
    for c in cslice {
        if c.leaf >= part_ncols {
            return ERR_LEAF.as_ptr().cast::<c_char>();
        }
        // SAFETY: `c` is a validated descriptor inside `sec`.
        let sums_ptr = unsafe { sift_agg_totals_col_sums(sec, len, hdr, c) };
        if sums_ptr.is_null() {
            return ERR_CRC.as_ptr().cast::<c_char>();
        }
        if (c.flags & (SIFT_AGGTOT_F_HAS_EXC | SIFT_AGGTOT_F_OVERFLOW)) != 0 {
            continue;
        }
        // SAFETY: `sums_ptr` holds `ngranules` `GranSum` entries.
        let sums = unsafe { slice::from_raw_parts(sums_ptr, ngranules as usize) };
        let mut lo = 0u64;
        let mut hi = 0i64;
        let mut over = false;
        for s in sums {
            if !i128_add_checked(&mut lo, &mut hi, s.lo, s.hi) {
                over = true;
            }
        }
        if over || lo != c.sum_lo || hi != c.sum_hi {
            return ERR_SUM.as_ptr().cast::<c_char>();
        }
    }
    ptr::null()
}

/// # Safety
/// `hdr` is valid and `cols` holds `hdr.ncols` entries sorted by `leaf`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_totals_find(
    hdr: *const AggTotalsHdr,
    cols: *const AggTotalsCol,
    leaf: u16,
) -> *const AggTotalsCol {
    f2d_phase_visit(9);
    if hdr.is_null() || cols.is_null() {
        return ptr::null();
    }
    // SAFETY: `cols` holds `hdr.ncols` sorted entries.
    let n = usize::from(unsafe { (*hdr).ncols });
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let slice = unsafe { slice::from_raw_parts(cols, n) };
    match slice.binary_search_by_key(&leaf, |c| c.leaf) {
        // SAFETY: `idx < n`.
        Ok(idx) => unsafe { cols.add(idx) },
        Err(_) => ptr::null(),
    }
}

/// Joins `SEC_AGG_TOTALS` across `n` parts (called via `SIFT_RS_CALL` trampoline).
///
/// # Safety
/// `src` holds `n` valid `SiftPart*` pointers; `len_out`, `out_ptr`, `err` are writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_part_agg_totals_join(
    rel: *mut c_void,
    src: *const *mut c_void,
    n: c_int,
    total_ng: u32,
    len_out: *mut u64,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        f2d_phase_visit(10);
        // SAFETY: output pointers are writable.
        unsafe {
            *len_out = 0;
            *out_ptr = ptr::null_mut();
        }
        if n <= 0 || total_ng == 0 || src.is_null() {
            return Ok(());
        }
        let np = n as usize;
        // SAFETY: caller guarantees `src` holds `np` part pointers.
        let parts = unsafe { slice::from_raw_parts(src, np) };
        let mut secs: Vec<*const c_void> = Vec::with_capacity(np);
        let mut lens: Vec<u64> = Vec::with_capacity(np);
        let mut hdrs: Vec<*const AggTotalsHdr> = Vec::with_capacity(np);
        let mut cols_arr: Vec<*const AggTotalsCol> = Vec::with_capacity(np);

        for (i, &p) in parts.iter().enumerate() {
            let mut sec_ptr: *mut c_void = ptr::null_mut();
            let mut sec_len = 0u64;
            crate::guard::host_try(|eb| {
                // SAFETY: SIFT_HOST_TRY-guarded section read.
                unsafe {
                    sift_f2d_part_read_sec_try(
                        rel,
                        p,
                        SEC_AGG_TOTALS,
                        &mut sec_len,
                        &mut sec_ptr,
                        eb,
                    )
                }
            })?;
            // SAFETY: `p` points to a valid `SiftPart`.
            let ng = unsafe { (*p.cast::<CSiftPart>()).hdr.ngranules };
            let mut h: *const AggTotalsHdr = ptr::null();
            let mut c: *const AggTotalsCol = ptr::null();
            if sec_ptr.is_null()
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                || !unsafe { sift_agg_totals_validate(sec_ptr, sec_len, ng, &mut h, &mut c) }
            {
                return Ok(());
            }
            if i > 0 {
                // SAFETY: validated above.
                let (h0, hi) = unsafe { (&*hdrs[0], &*h) };
                if hi.ncols != h0.ncols {
                    return Ok(());
                }
                let nc = usize::from(h0.ncols);
                // SAFETY: validated above.
                let (c0, ci) = unsafe {
                    (
                        slice::from_raw_parts(cols_arr[0], nc),
                        slice::from_raw_parts(c, nc),
                    )
                };
                for k in 0..nc {
                    if ci[k].leaf != c0[k].leaf
                        || ci[k].kind != c0[k].kind
                        || ci[k].scale != c0[k].scale
                    {
                        return Ok(());
                    }
                }
            }
            secs.push(sec_ptr);
            lens.push(sec_len);
            hdrs.push(h);
            cols_arr.push(c);
        }

        // SAFETY: `np > 0` and `hdrs[0]` is validated.
        let ncols = unsafe { (*hdrs[0]).ncols };
        if ncols == 0 {
            return Ok(());
        }
        let hdr_bytes = (core::mem::size_of::<AggTotalsHdr>() as u64)
            + u64::from(ncols) * (core::mem::size_of::<AggTotalsCol>() as u64);
        let col_bytes = u64::from(total_ng) * (core::mem::size_of::<GranSum>() as u64);
        let total_bytes = hdr_bytes + u64::from(ncols) * col_bytes;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: allocates output section in CurrentMemoryContext.
        let out =
            unsafe { sift_f2d_alloc_huge(ptr::null_mut(), total_bytes as usize, false, &mut eb) }
                .cast::<u8>();
        if out.is_null() {
            return Err(err_from_buf(SiftStatus::ErrOom, &eb));
        }
        let ohdr = AggTotalsHdr {
            magic: SIFT_AGG_TOTALS_MAGIC,
            version: SIFT_AGG_TOTALS_VERSION,
            ncols,
            ngranules: total_ng,
            flags: 0,
        };
        // SAFETY: `out` has `total_bytes` writable bytes.
        unsafe { ptr::write(out.cast::<AggTotalsHdr>(), ohdr) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let ocols = unsafe {
            out.add(core::mem::size_of::<AggTotalsHdr>())
                .cast::<AggTotalsCol>()
        };
        for k in 0..usize::from(ncols) {
            // SAFETY: `k < ncols`.
            let c0k = unsafe { &*cols_arr[0].add(k) };
            let off = hdr_bytes + (k as u64) * col_bytes;
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let dst = unsafe { out.add(off as usize).cast::<GranSum>() };
            let mut acc = AggTotalsCol {
                leaf: c0k.leaf,
                kind: c0k.kind,
                flags: 0,
                scale: c0k.scale,
                sums_off: off,
                nn: 0,
                sum_lo: 0,
                sum_hi: 0,
                min: i64::MAX,
                max: i64::MIN,
                sums_crc: 0,
                reserved: 0,
            };
            let mut goff = 0usize;
            for i in 0..np {
                // SAFETY: validated above.
                let sc = unsafe { &*cols_arr[i].add(k) };
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let ss = unsafe { sift_agg_totals_col_sums(secs[i], lens[i], hdrs[i], sc) };
                if ss.is_null() {
                    return Ok(());
                }
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                let png = unsafe { (*hdrs[i]).ngranules } as usize;
                // SAFETY: `goff + png <= total_ng`.
                unsafe { ptr::copy_nonoverlapping(ss, dst.add(goff), png) };
                goff += png;
                acc.flags |= sc.flags & (SIFT_AGGTOT_F_HAS_EXC | SIFT_AGGTOT_F_OVERFLOW);
                acc.nn += sc.nn;
                if !i128_add_checked(&mut acc.sum_lo, &mut acc.sum_hi, sc.sum_lo, sc.sum_hi) {
                    acc.flags |= SIFT_AGGTOT_F_OVERFLOW;
                }
                if (sc.flags & SIFT_AGGTOT_F_HAS_MINMAX) != 0 {
                    if (acc.flags & SIFT_AGGTOT_F_HAS_MINMAX) == 0 {
                        acc.min = sc.min;
                        acc.max = sc.max;
                        acc.flags |= SIFT_AGGTOT_F_HAS_MINMAX;
                    } else {
                        if sc.min < acc.min {
                            acc.min = sc.min;
                        }
                        if sc.max > acc.max {
                            acc.max = sc.max;
                        }
                    }
                }
            }
            if (acc.flags & SIFT_AGGTOT_F_HAS_MINMAX) == 0 {
                acc.min = 0;
                acc.max = 0;
            }
            // SAFETY: `dst` holds `col_bytes` initialized bytes.
            acc.sums_crc =
                crc32c(unsafe { slice::from_raw_parts(dst.cast::<u8>(), col_bytes as usize) });
            // SAFETY: `k < ncols`.
            unsafe { ptr::write(ocols.add(k), acc) };
        }
        // SAFETY: output pointers are writable.
        unsafe {
            *len_out = total_bytes;
            *out_ptr = out.cast::<c_void>();
        }
        Ok(())
    })
}

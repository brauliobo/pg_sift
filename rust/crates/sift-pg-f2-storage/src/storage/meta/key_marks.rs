//! C-ABI FFI exports for `SEC_KEY_MARKS` ver 1/2 (`src/col/f2/key/marks.h`),
//! backed by `sift_f2_wire::key_marks` and replacing `src/col/f2/key/marks.c`.

use core::ffi::{c_char, c_void};
use core::{ptr, slice};

#[cfg(feature = "host-pg")]
use sift_f2_wire::key_marks::builder::concat_key_marks;
use sift_f2_wire::key_marks::builder::{
    SiftKeyMarksHdr, SiftKeySubMarksHdr, key_marks_aux_bytes, key_marks_base_size,
    key_marks_sub_off_bytes, key_marks_sub_stride,
};
#[cfg(feature = "host-pg")]
use sift_f2_wire::key_marks::enc::{SIFT_KEY_COLS_MAX, SiftKeyCol, SiftKeyKind};
use sift_f2_wire::key_marks::enc::{
    SIFT_KEY_MARKS_EXACT, SIFT_KEY_MARKS_HAS_HI, SIFT_KEY_MARKS_MAGIC, SIFT_KEY_MARKS_SUBGRAN,
    SIFT_KEY_MARKS_VERSION, SIFT_KEY_MARKS_VERSION_V2, SIFT_KEY_SUBGRAN_ROWS, SiftKeySpec,
};
use sift_f2_wire::key_marks::reader::KeyMarks;

use crate::f2::storage::abi::PG_MAX_ALLOC_SIZE;
#[cfg(feature = "host-pg")]
use crate::f2::storage::common::{collect_c_blobs, host_palloc_copy};
use crate::f2::storage::common::{host_palloc, host_pfree, host_repalloc};
use crate::f2::storage::meta::key_enc::{SiftKeyValC, sift_key_enc_tuple};

/// C-ABI mirror of `SiftKeyMarks` in `src/col/f2/key/marks.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyMarksC {
    pub base: *const u8,
    pub ngranules: u32,
    pub nkey: u8,
    pub key_bytes: u8,
    pub has_hi: bool,
    pub exact: bool,
    pub has_sub: bool,
    pub sub_frame_rows: u16,
    pub sub_time_col: u16,
    pub total_sub: u32,
    pub sub_stride: u32,
    pub sub_off: *const u32,
    pub sub_base: *const u8,
}

/// Host-context-allocated builder backing opaque `SiftKeyMarksBuilder`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftKeyMarksBuilder {
    spec: SiftKeySpec,
    has_hi: bool,
    exact: bool,
    n: u32,
    cap: u32,
    bytes: *mut u8,
    has_sub: bool,
    sub_time_col: u16,
    sub_stride: u32,
    nsub: u32,
    sub_cap: u32,
    sub_off: *mut u32,
    sub_bytes: *mut u8,
}

fn key_marks_err_cstr(msg: &str) -> *const c_char {
    match msg {
        "the key marks are shorter than their header" => {
            c"the key marks are shorter than their header".as_ptr()
        }
        "the key marks have another magic or version" => {
            c"the key marks have another magic or version".as_ptr()
        }
        "the key marks have flags this build does not know" => {
            c"the key marks have flags this build does not know".as_ptr()
        }
        "the key marks are of another key than the index's" => {
            c"the key marks are of another key than the index's".as_ptr()
        }
        "the key marks are for another number of granules than the part has" => {
            c"the key marks are for another number of granules than the part has".as_ptr()
        }
        "the key marks are not the size their header says" => {
            c"the key marks are not the size their header says".as_ptr()
        }
        "sub-granule key marks require high bounds" => {
            c"sub-granule key marks require high bounds".as_ptr()
        }
        "the sub-granule key marks are shorter than their header" => {
            c"the sub-granule key marks are shorter than their header".as_ptr()
        }
        "the sub-granule key marks have an unsupported frame size" => {
            c"the sub-granule key marks have an unsupported frame size".as_ptr()
        }
        "the sub-granule key marks are not the size their header says" => {
            c"the sub-granule key marks are not the size their header says".as_ptr()
        }
        "the sub-granule mark offsets do not ascend from 0 to total" => {
            c"the sub-granule mark offsets do not ascend from 0 to total".as_ptr()
        }
        "a granule's first key is above its last" => {
            c"a granule's first key is above its last".as_ptr()
        }
        "a granule's last key is above the next one's first" => {
            c"a granule's last key is above the next one's first".as_ptr()
        }
        "a sub-granule's first key is above its last" => {
            c"a sub-granule's first key is above its last".as_ptr()
        }
        "a granule's first sub-granule key does not match its first key" => {
            c"a granule's first sub-granule key does not match its first key".as_ptr()
        }
        "a granule's last sub-granule key does not match its last key" => {
            c"a granule's last sub-granule key does not match its last key".as_ptr()
        }
        "a sub-granule's last key is above the next sub-granule's first" => {
            c"a sub-granule's last key is above the next sub-granule's first".as_ptr()
        }
        _ => c"the key marks are invalid".as_ptr(),
    }
}

/// # Safety
/// `spec` must point to a valid `SiftKeySpec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_marks_begin(
    spec: *const SiftKeySpec,
    has_hi: bool,
) -> *mut SiftKeyMarksBuilder {
    if spec.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees valid `spec`.
    let sp = unsafe { *spec };
    // SAFETY: allocates zeroed builder in `CurrentMemoryContext`.
    let b = unsafe { host_palloc(core::mem::size_of::<SiftKeyMarksBuilder>(), true) }
        .cast::<SiftKeyMarksBuilder>();
    if b.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `b` is valid writable storage.
    unsafe {
        (*b).spec = sp;
        (*b).has_hi = has_hi;
        (*b).exact = true;
    }
    b
}

/// # Safety
/// `b` must be null or a valid `SiftKeyMarksBuilder`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_marks_enable_subgran(b: *mut SiftKeyMarksBuilder, time_col: u16) {
    if b.is_null() {
        return;
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &mut *b };
    if !br.has_hi {
        return;
    }
    br.has_sub = true;
    br.sub_time_col = time_col;
    br.sub_stride = key_marks_sub_stride(br.spec.key_bytes, time_col);
}

/// # Safety
/// `b` must be null or a valid `SiftKeyMarksBuilder`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_marks_cap_subgran(
    b: *mut SiftKeyMarksBuilder,
    max_sub_bytes: u64,
) {
    if b.is_null() {
        return;
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &mut *b };
    if !br.has_sub {
        return;
    }
    let sub_bytes = (SiftKeySubMarksHdr::WIRE_SIZE as u64)
        + key_marks_sub_off_bytes(br.n)
        + u64::from(br.nsub) * u64::from(br.sub_stride);
    if sub_bytes > max_sub_bytes {
        br.has_sub = false;
    }
}

/// # Safety
/// `b`, `first`, and `last` must be valid when `b` is non-null and subgran is enabled.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_marks_add_sub(
    b: *mut SiftKeyMarksBuilder,
    first: *const SiftKeyValC,
    last: *const SiftKeyValC,
    time_min: i64,
    time_max: i64,
) {
    if b.is_null() {
        return;
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &mut *b };
    if !br.has_sub {
        return;
    }
    let kb = usize::from(br.spec.key_bytes);
    if br.nsub == br.sub_cap {
        let ncap = if br.sub_cap != 0 { br.sub_cap * 2 } else { 256 };
        let bytes = (ncap as usize) * (br.sub_stride as usize);
        // SAFETY: allocates or grows `br.sub_bytes` in `CurrentMemoryContext`.
        let next = unsafe {
            if br.sub_bytes.is_null() {
                host_palloc(bytes, false)
            } else {
                host_repalloc(br.sub_bytes.cast(), bytes)
            }
        };
        if next.is_null() {
            return;
        }
        br.sub_bytes = next;
        br.sub_cap = ncap;
    }
    let mut cut = false;
    // SAFETY: `br.nsub < br.sub_cap` after growth above.
    unsafe {
        let dst = br
            .sub_bytes
            .add((br.nsub as usize) * (br.sub_stride as usize));
        sift_key_enc_tuple(&br.spec, first, i32::from(br.spec.ncols), dst, &mut cut);
        sift_key_enc_tuple(
            &br.spec,
            last,
            i32::from(br.spec.ncols),
            dst.add(kb),
            &mut cut,
        );
        if br.sub_time_col > 0 {
            ptr::copy_nonoverlapping(time_min.to_le_bytes().as_ptr(), dst.add(kb * 2), 8);
            ptr::copy_nonoverlapping(time_max.to_le_bytes().as_ptr(), dst.add(kb * 2 + 8), 8);
        }
    }
    br.exact &= !cut;
    br.nsub += 1;
}

/// # Safety
/// `b` and `first` must be valid; `last` must be valid when `b.has_hi` is true.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_marks_add(
    b: *mut SiftKeyMarksBuilder,
    first: *const SiftKeyValC,
    last: *const SiftKeyValC,
) {
    if b.is_null() {
        return;
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &mut *b };
    let kb = usize::from(br.spec.key_bytes);
    let stride = kb * if br.has_hi { 2 } else { 1 };
    if br.n == br.cap {
        let mut ncap = if br.cap != 0 { br.cap * 2 } else { 64 };
        if (ncap as u64) * (stride as u64) > PG_MAX_ALLOC_SIZE as u64 {
            ncap = (PG_MAX_ALLOC_SIZE / stride) as u32;
        }
        let bytes = (ncap as usize) * stride;
        // SAFETY: allocates or grows `br.bytes` in `CurrentMemoryContext`.
        let next = unsafe {
            if br.bytes.is_null() {
                host_palloc(bytes, false)
            } else {
                host_repalloc(br.bytes.cast(), bytes)
            }
        };
        if next.is_null() {
            return;
        }
        br.bytes = next;
        if br.has_sub {
            let off_bytes = ((ncap as usize) + 1) * 4;
            // SAFETY: allocates or grows `br.sub_off` in `CurrentMemoryContext`.
            let next_off = unsafe {
                if br.sub_off.is_null() {
                    host_palloc(off_bytes, true)
                } else {
                    host_repalloc(br.sub_off.cast(), off_bytes)
                }
            }
            .cast::<u32>();
            if next_off.is_null() {
                return;
            }
            br.sub_off = next_off;
        }
        br.cap = ncap;
    }
    let mut cut = false;
    // SAFETY: `br.n < br.cap` after growth above.
    unsafe {
        let dst = br.bytes.add((br.n as usize) * stride);
        sift_key_enc_tuple(&br.spec, first, i32::from(br.spec.ncols), dst, &mut cut);
        if br.has_hi {
            sift_key_enc_tuple(
                &br.spec,
                last,
                i32::from(br.spec.ncols),
                dst.add(kb),
                &mut cut,
            );
        }
    }
    br.exact &= !cut;
    br.n += 1;
    if br.has_sub && !br.sub_off.is_null() {
        // SAFETY: `br.sub_off` has `br.cap + 1 >= br.n + 1` entries.
        unsafe {
            *br.sub_off.add(br.n as usize) = br.nsub;
        }
    }
}

/// # Safety
/// `buf` must be null or readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_marks_aux_bytes(buf: *const c_void, len: u64) -> u64 {
    if buf.is_null() || (len as usize) < SiftKeyMarksHdr::WIRE_SIZE {
        return len;
    }
    // SAFETY: caller guarantees `buf` is readable for `len` bytes.
    let bytes = unsafe { slice::from_raw_parts(buf.cast::<u8>(), len as usize) };
    key_marks_aux_bytes(bytes)
}

/// # Safety
/// `b` must be a valid `SiftKeyMarksBuilder`; `len` must be valid writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_marks_finish(
    b: *mut SiftKeyMarksBuilder,
    len: *mut u64,
) -> *mut c_void {
    if b.is_null() {
        if !len.is_null() {
            // SAFETY: `len` is valid writable u64.
            unsafe { *len = 0 };
        }
        return ptr::null_mut();
    }
    // SAFETY: `b` is valid and owned by this call (freed before return).
    let out = unsafe {
        let br = &*b;
        let body = key_marks_base_size(br.n, br.spec.key_bytes, br.has_hi)
            - (SiftKeyMarksHdr::WIRE_SIZE as u64);
        let emit_sub = br.has_sub && br.has_hi && br.nsub > 0 && !br.sub_off.is_null();
        let sub_off_len = if emit_sub {
            key_marks_sub_off_bytes(br.n)
        } else {
            0
        };
        let sub_body_len = if emit_sub {
            u64::from(br.nsub) * u64::from(br.sub_stride)
        } else {
            0
        };
        let total = (SiftKeyMarksHdr::WIRE_SIZE as u64)
            + body
            + if emit_sub {
                (SiftKeySubMarksHdr::WIRE_SIZE as u64) + sub_off_len + sub_body_len
            } else {
                0
            };

        let mut flags = 0u32;
        if br.has_hi {
            flags |= SIFT_KEY_MARKS_HAS_HI;
        }
        if br.exact {
            flags |= SIFT_KEY_MARKS_EXACT;
        }
        if emit_sub {
            flags |= SIFT_KEY_MARKS_SUBGRAN;
        }
        let hdr = SiftKeyMarksHdr {
            magic: SIFT_KEY_MARKS_MAGIC,
            version: if emit_sub {
                SIFT_KEY_MARKS_VERSION_V2
            } else {
                SIFT_KEY_MARKS_VERSION
            },
            nkey_cols: br.spec.ncols,
            key_bytes: br.spec.key_bytes,
            ngranules: br.n,
            flags,
        };
        let dst = host_palloc(total as usize, true);
        if !dst.is_null() {
            let mut hbuf = [0u8; SiftKeyMarksHdr::WIRE_SIZE];
            let _ = hdr.encode(&mut hbuf);
            ptr::copy_nonoverlapping(hbuf.as_ptr(), dst, SiftKeyMarksHdr::WIRE_SIZE);
            if body > 0 && !br.bytes.is_null() {
                ptr::copy_nonoverlapping(
                    br.bytes,
                    dst.add(SiftKeyMarksHdr::WIRE_SIZE),
                    body as usize,
                );
            }
            if emit_sub {
                let sh = SiftKeySubMarksHdr {
                    total_sub: br.nsub,
                    frame_rows: SIFT_KEY_SUBGRAN_ROWS,
                    time_col: br.sub_time_col,
                };
                let mut shbuf = [0u8; SiftKeySubMarksHdr::WIRE_SIZE];
                let _ = sh.encode(&mut shbuf);
                let mut at = SiftKeyMarksHdr::WIRE_SIZE + body as usize;
                ptr::copy_nonoverlapping(
                    shbuf.as_ptr(),
                    dst.add(at),
                    SiftKeySubMarksHdr::WIRE_SIZE,
                );
                at += SiftKeySubMarksHdr::WIRE_SIZE;
                ptr::copy_nonoverlapping(
                    br.sub_off.cast::<u8>(),
                    dst.add(at),
                    ((br.n as usize) + 1) * 4,
                );
                at += sub_off_len as usize;
                if sub_body_len > 0 && !br.sub_bytes.is_null() {
                    ptr::copy_nonoverlapping(br.sub_bytes, dst.add(at), sub_body_len as usize);
                }
            }
            if !len.is_null() {
                *len = total;
            }
        }
        host_pfree(br.bytes.cast());
        host_pfree(br.sub_off.cast());
        host_pfree(br.sub_bytes.cast());
        host_pfree(b.cast());
        dst
    };
    out.cast()
}

/// # Safety
/// `blob` must be readable for `len` bytes; `spec` and `km` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_marks_open(
    blob: *const c_void,
    len: u64,
    spec: *const SiftKeySpec,
    ngranules: u32,
    km: *mut SiftKeyMarksC,
) -> *const c_char {
    if blob.is_null() || (len as usize) < SiftKeyMarksHdr::WIRE_SIZE {
        return c"the key marks are shorter than their header".as_ptr();
    }
    if spec.is_null() {
        return c"the key marks are of another key than the index's".as_ptr();
    }
    // SAFETY: `blob` is readable for `len` bytes and `spec` is valid.
    let (bytes, sp) = unsafe {
        (
            slice::from_raw_parts(blob.cast::<u8>(), len as usize),
            &*spec,
        )
    };
    match KeyMarks::open(bytes, sp, ngranules) {
        Ok(parsed) => {
            if !km.is_null() {
                let base_ptr = blob.cast::<u8>();
                let base_len =
                    key_marks_base_size(parsed.ngranules(), parsed.key_bytes(), parsed.has_hi())
                        as usize;
                let off_bytes = key_marks_sub_off_bytes(parsed.ngranules()) as usize;
                let (sub_off, sub_base, sub_stride) = if parsed.has_sub() {
                    // SAFETY: validated by `KeyMarks::open`.
                    let off_ptr = unsafe {
                        base_ptr
                            .add(base_len + SiftKeySubMarksHdr::WIRE_SIZE)
                            .cast::<u32>()
                    };
                    // SAFETY: validated by `KeyMarks::open`.
                    let sub_ptr = unsafe {
                        base_ptr.add(base_len + SiftKeySubMarksHdr::WIRE_SIZE + off_bytes)
                    };
                    (
                        off_ptr,
                        sub_ptr,
                        key_marks_sub_stride(parsed.key_bytes(), parsed.sub_time_col()),
                    )
                } else {
                    (ptr::null(), ptr::null(), 0)
                };
                // SAFETY: `km` is valid writable storage.
                unsafe {
                    ptr::write(
                        km,
                        SiftKeyMarksC {
                            base: base_ptr.add(SiftKeyMarksHdr::WIRE_SIZE),
                            ngranules: parsed.ngranules(),
                            nkey: parsed.nkey(),
                            key_bytes: parsed.key_bytes(),
                            has_hi: parsed.has_hi(),
                            exact: parsed.is_exact(),
                            has_sub: parsed.has_sub(),
                            sub_frame_rows: parsed.sub_frame_rows(),
                            sub_time_col: parsed.sub_time_col(),
                            total_sub: parsed.total_sub(),
                            sub_stride,
                            sub_off,
                            sub_base,
                        },
                    );
                }
            }
            ptr::null()
        }
        Err(e) => {
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            e.write_to_buf(&mut eb);
            key_marks_err_cstr(eb.msg_str())
        }
    }
}

/// # Safety
/// `km` must point to a valid `SiftKeyMarksC` initialized by `sift_key_marks_open`.
pub(crate) unsafe fn sift_key_marks_check(km: *const SiftKeyMarksC) -> *const c_char {
    if km.is_null() {
        return ptr::null();
    }
    // SAFETY: caller guarantees valid `km`.
    let k = unsafe { &*km };
    let kb = usize::from(k.key_bytes);
    let stride = kb * if k.has_hi { 2 } else { 1 };
    for g in 0..k.ngranules {
        // SAFETY: `k.base` holds `k.ngranules * stride` readable bytes.
        let lo = unsafe { slice::from_raw_parts(k.base.add((g as usize) * stride), kb) };
        let hi = if k.has_hi {
            // SAFETY: `hi` follows `lo` within the same granule stride.
            Some(unsafe { slice::from_raw_parts(k.base.add((g as usize) * stride + kb), kb) })
        } else {
            None
        };
        if let Some(hi_b) = hi
            && lo > hi_b
        {
            return c"a granule's first key is above its last".as_ptr();
        }
        if g + 1 < k.ngranules {
            // SAFETY: `g + 1 < k.ngranules`.
            let next_lo =
                unsafe { slice::from_raw_parts(k.base.add(((g + 1) as usize) * stride), kb) };
            let top = hi.unwrap_or(lo);
            if top > next_lo {
                return c"a granule's last key is above the next one's first".as_ptr();
            }
        }
        if k.has_sub {
            // SAFETY: `k.sub_off` holds `k.ngranules + 1` entries.
            let (s0, s1) =
                unsafe { (*k.sub_off.add(g as usize), *k.sub_off.add((g + 1) as usize)) };
            let nf = s1.saturating_sub(s0);
            for f in 0..nf {
                let off = ((s0 + f) as usize) * (k.sub_stride as usize);
                // SAFETY: `k.sub_base` holds `k.total_sub * k.sub_stride` bytes.
                let slo = unsafe { slice::from_raw_parts(k.sub_base.add(off), kb) };
                // SAFETY: `shi` follows `slo`.
                let shi = unsafe { slice::from_raw_parts(k.sub_base.add(off + kb), kb) };
                if slo > shi {
                    return c"a sub-granule's first key is above its last".as_ptr();
                }
                if f == 0 && slo != lo {
                    return c"a granule's first sub-granule key does not match its first key"
                        .as_ptr();
                }
                if f + 1 == nf
                    && let Some(hi_b) = hi
                    && shi != hi_b
                {
                    return c"a granule's last sub-granule key does not match its last key"
                        .as_ptr();
                }
                if f + 1 < nf {
                    let next_off = ((s0 + f + 1) as usize) * (k.sub_stride as usize);
                    // SAFETY: `f + 1 < nf`.
                    let next_slo = unsafe { slice::from_raw_parts(k.sub_base.add(next_off), kb) };
                    if shi > next_slo {
                        return c"a sub-granule's last key is above the next sub-granule's first"
                            .as_ptr();
                    }
                }
            }
        }
    }
    ptr::null()
}

/// # Safety
/// `blob` must be readable for `len` bytes; `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_marks_verify(
    blob: *const c_void,
    len: u64,
    spec: *const SiftKeySpec,
    ngranules: u32,
) -> *const c_char {
    let mut km = core::mem::MaybeUninit::<SiftKeyMarksC>::uninit();
    // SAFETY: forwards caller preconditions to `sift_key_marks_open` and `sift_key_marks_check`.
    unsafe {
        let err = sift_key_marks_open(blob, len, spec, ngranules, km.as_mut_ptr());
        if !err.is_null() {
            return err;
        }
        sift_key_marks_check(km.as_ptr())
    }
}

/// # Safety
/// `blob` must be a `palloc`'d buffer of `len` bytes; `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_marks_sound(
    blob: *mut c_void,
    len: u64,
    spec: *const SiftKeySpec,
    ngranules: u32,
) -> *mut c_void {
    // SAFETY: verifies `blob` before either returning it or freeing it.
    unsafe {
        if sift_key_marks_verify(blob, len, spec, ngranules).is_null() {
            return blob;
        }
        host_pfree(blob);
    }
    ptr::null_mut()
}

/// # Safety
/// `blobs` and `lens` must hold `n` valid entries when `n > 0`; `len` must be valid writable storage.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_key_marks_concat(
    blobs: *const *const c_void,
    lens: *const u64,
    n: i32,
    len: *mut u64,
) -> *mut c_void {
    // SAFETY: `blobs` and `lens` hold `n` valid entries when `n > 0`.
    let Some(slices) = (unsafe { collect_c_blobs(blobs, lens, n, SiftKeyMarksHdr::WIRE_SIZE) })
    else {
        return ptr::null_mut();
    };
    let Ok(out_vec) = concat_key_marks(&slices) else {
        return ptr::null_mut();
    };
    // Double-check spec validity if header had invalid ncols/key_bytes.
    let Ok(hdr) = SiftKeyMarksHdr::decode(&out_vec) else {
        return ptr::null_mut();
    };
    let mut dummy = SiftKeySpec {
        ncols: hdr.nkey_cols,
        key_bytes: hdr.key_bytes,
        cols: [SiftKeyCol::default(); SIFT_KEY_COLS_MAX],
    };
    for i in 0..usize::from(hdr.nkey_cols).min(SIFT_KEY_COLS_MAX) {
        dummy.cols[i].kind = SiftKeyKind::Int8 as u8;
    }
    if KeyMarks::verify(&out_vec, &dummy, hdr.ngranules).is_err() {
        return ptr::null_mut();
    }
    // SAFETY: allocates output buffer in `CurrentMemoryContext` and copies bytes.
    let out = unsafe { host_palloc_copy(&out_vec) };
    if out.is_null() {
        return ptr::null_mut();
    }
    if !len.is_null() {
        // SAFETY: `len` is valid writable u64.
        unsafe { *len = out_vec.len() as u64 };
    }
    out.cast()
}

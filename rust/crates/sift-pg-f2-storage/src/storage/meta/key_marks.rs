use crate::f2::storage::abi::PG_MAX_ALLOC_SIZE;
#[cfg(feature = "host-pg")]
use crate::f2::storage::common::{collect_c_blobs, host_palloc_copy};
use crate::f2::storage::common::{host_palloc, host_pfree, host_repalloc};
use crate::f2::storage::meta::key_enc::{SiftKeyValC, sift_key_enc_tuple};
use core::ffi::{c_char, c_void};
use core::ptr;
#[cfg(feature = "host-pg")]
use sift_f2_wire::key_marks::builder::concat_key_marks;
use sift_f2_wire::key_marks::builder::{
    SiftKeyMarksHdr, SiftKeySubMarksHdr, key_marks_aux_bytes, key_marks_base_size, key_marks_sub_off_bytes,
    key_marks_sub_stride,
};
#[cfg(feature = "host-pg")]
use sift_f2_wire::key_marks::enc::{SIFT_KEY_COLS_MAX, SiftKeyCol, SiftKeyKind};
use sift_f2_wire::key_marks::enc::{
    SIFT_KEY_MARKS_EXACT, SIFT_KEY_MARKS_HAS_HI, SIFT_KEY_MARKS_MAGIC, SIFT_KEY_MARKS_SUBGRAN, SIFT_KEY_MARKS_VERSION,
    SIFT_KEY_MARKS_VERSION_V2, SIFT_KEY_SUBGRAN_ROWS, SiftKeySpec,
};
pub use sift_f2_wire::key_marks::reader::KeyMarks;
use sift_f2_wire::key_marks::reader::KeyMarksShape;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
/// The key marks that something keeps beside the memory they are in. Zeros are none.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct HeldKeyMarks {
    blob: *const u8,
    len: usize,
    shape: KeyMarksShape,
}
// SAFETY: the shape has only integers and bools, and a null `blob` is a value.
unsafe impl sift_pg_base::zero::FromZeros for HeldKeyMarks {}
impl HeldKeyMarks {
    /// # Safety
    /// `blob` has `len` bytes that stay as they are while this value or a copy of it is used.
    pub unsafe fn open(blob: *const u8, len: u64, spec: &SiftKeySpec, ngranules: u32) -> Result<Self, SiftError> {
        // SAFETY: the caller says so.
        let shape = KeyMarksShape::of(unsafe { opt_slice(blob, len as usize) }, spec, ngranules)?;
        Ok(Self { blob, len: len as usize, shape })
    }
    pub fn get(&self) -> Option<KeyMarks<'_>> {
        // SAFETY: `open` made this value, or it is all zeros.
        (!self.blob.is_null()).then(|| self.shape.over(unsafe { opt_slice(self.blob, self.len) }))
    }
}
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
        "the key marks are shorter than their header" => c"the key marks are shorter than their header".as_ptr(),
        "the key marks have another magic or version" => c"the key marks have another magic or version".as_ptr(),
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
        "sub-granule key marks require high bounds" => c"sub-granule key marks require high bounds".as_ptr(),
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
        "a granule's first key is above its last" => c"a granule's first key is above its last".as_ptr(),
        "a granule's last key is above the next one's first" => {
            c"a granule's last key is above the next one's first".as_ptr()
        }
        "a sub-granule's first key is above its last" => c"a sub-granule's first key is above its last".as_ptr(),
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
pub unsafe fn sift_key_marks_begin(spec: *const SiftKeySpec, has_hi: bool) -> *mut SiftKeyMarksBuilder {
    unsafe {
        if spec.is_null() {
            return ptr::null_mut();
        }
        let sp = *spec;
        let b = host_palloc(core::mem::size_of::<SiftKeyMarksBuilder>(), true).cast::<SiftKeyMarksBuilder>();
        if b.is_null() {
            return ptr::null_mut();
        }
        (*b).spec = sp;
        (*b).has_hi = has_hi;
        (*b).exact = true;
        b
    }
}
pub unsafe fn sift_key_marks_enable_subgran(b: *mut SiftKeyMarksBuilder, time_col: u16) {
    if b.is_null() {
        return;
    }
    let br = unsafe { &mut *b };
    if !br.has_hi {
        return;
    }
    br.has_sub = true;
    br.sub_time_col = time_col;
    br.sub_stride = key_marks_sub_stride(br.spec.key_bytes, time_col);
}
pub unsafe fn sift_key_marks_cap_subgran(b: *mut SiftKeyMarksBuilder, max_sub_bytes: u64) {
    if b.is_null() {
        return;
    }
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
pub unsafe fn sift_key_marks_add_sub(
    b: *mut SiftKeyMarksBuilder,
    first: *const SiftKeyValC,
    last: *const SiftKeyValC,
    time_min: i64,
    time_max: i64,
) {
    unsafe {
        if b.is_null() {
            return;
        }
        let br = &mut *b;
        if !br.has_sub {
            return;
        }
        let kb = usize::from(br.spec.key_bytes);
        if br.nsub == br.sub_cap {
            let ncap = if br.sub_cap != 0 { br.sub_cap * 2 } else { 256 };
            let bytes = (ncap as usize) * (br.sub_stride as usize);
            let next = if br.sub_bytes.is_null() {
                host_palloc(bytes, false)
            } else {
                host_repalloc(br.sub_bytes.cast(), bytes)
            };
            if next.is_null() {
                return;
            }
            br.sub_bytes = next;
            br.sub_cap = ncap;
        }
        let mut cut = false;
        let dst = br.sub_bytes.add((br.nsub as usize) * (br.sub_stride as usize));
        sift_key_enc_tuple(&br.spec, first, i32::from(br.spec.ncols), dst, &mut cut);
        sift_key_enc_tuple(&br.spec, last, i32::from(br.spec.ncols), dst.add(kb), &mut cut);
        if br.sub_time_col > 0 {
            sift_pg_base::guard::copy_opt(time_min.to_le_bytes().as_ptr(), dst.add(kb * 2), 8);
            sift_pg_base::guard::copy_opt(time_max.to_le_bytes().as_ptr(), dst.add(kb * 2 + 8), 8);
        }
        br.exact &= !cut;
        br.nsub += 1;
    }
}
pub unsafe fn sift_key_marks_add(b: *mut SiftKeyMarksBuilder, first: *const SiftKeyValC, last: *const SiftKeyValC) {
    unsafe {
        if b.is_null() {
            return;
        }
        let br = &mut *b;
        let kb = usize::from(br.spec.key_bytes);
        let stride = kb * if br.has_hi { 2 } else { 1 };
        if br.n == br.cap {
            let mut ncap = if br.cap != 0 { br.cap * 2 } else { 64 };
            if (ncap as u64) * (stride as u64) > PG_MAX_ALLOC_SIZE as u64 {
                ncap = (PG_MAX_ALLOC_SIZE / stride) as u32;
            }
            let bytes = (ncap as usize) * stride;
            let next =
                if br.bytes.is_null() { host_palloc(bytes, false) } else { host_repalloc(br.bytes.cast(), bytes) };
            if next.is_null() {
                return;
            }
            br.bytes = next;
            if br.has_sub {
                let off_bytes = ((ncap as usize) + 1) * 4;
                let next_off = (if br.sub_off.is_null() {
                    host_palloc(off_bytes, true)
                } else {
                    host_repalloc(br.sub_off.cast(), off_bytes)
                })
                .cast::<u32>();
                if next_off.is_null() {
                    return;
                }
                br.sub_off = next_off;
            }
            br.cap = ncap;
        }
        let mut cut = false;
        let dst = br.bytes.add((br.n as usize) * stride);
        sift_key_enc_tuple(&br.spec, first, i32::from(br.spec.ncols), dst, &mut cut);
        if br.has_hi {
            sift_key_enc_tuple(&br.spec, last, i32::from(br.spec.ncols), dst.add(kb), &mut cut);
        }
        br.exact &= !cut;
        br.n += 1;
        if br.has_sub && !br.sub_off.is_null() {
            *br.sub_off.add(br.n as usize) = br.nsub;
        }
    }
}
pub unsafe fn sift_key_marks_aux_bytes(buf: *const u8, len: u64) -> u64 {
    if buf.is_null() || (len as usize) < SiftKeyMarksHdr::WIRE_SIZE {
        return len;
    }
    let bytes = unsafe { sift_pg_base::guard::opt_slice(buf.cast::<u8>(), len as usize) };
    key_marks_aux_bytes(bytes)
}
pub unsafe fn sift_key_marks_finish(b: *mut SiftKeyMarksBuilder, len: *mut u64) -> *mut c_void {
    unsafe {
        if b.is_null() {
            sift_pg_base::guard::write_opt(len, 0);
            return ptr::null_mut();
        }
        let out = {
            let br = &*b;
            let body = key_marks_base_size(br.n, br.spec.key_bytes, br.has_hi) - (SiftKeyMarksHdr::WIRE_SIZE as u64);
            let emit_sub = br.has_sub && br.has_hi && br.nsub > 0 && !br.sub_off.is_null();
            let sub_off_len = if emit_sub { key_marks_sub_off_bytes(br.n) } else { 0 };
            let sub_body_len = if emit_sub { u64::from(br.nsub) * u64::from(br.sub_stride) } else { 0 };
            let total = (SiftKeyMarksHdr::WIRE_SIZE as u64)
                + body
                + if emit_sub { (SiftKeySubMarksHdr::WIRE_SIZE as u64) + sub_off_len + sub_body_len } else { 0 };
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
                version: if emit_sub { SIFT_KEY_MARKS_VERSION_V2 } else { SIFT_KEY_MARKS_VERSION },
                nkey_cols: br.spec.ncols,
                key_bytes: br.spec.key_bytes,
                ngranules: br.n,
                flags,
            };
            let dst = host_palloc(total as usize, true);
            if !dst.is_null() {
                let mut hbuf = [0u8; SiftKeyMarksHdr::WIRE_SIZE];
                let _ = hdr.encode(&mut hbuf);
                sift_pg_base::guard::copy_opt(hbuf.as_ptr(), dst, SiftKeyMarksHdr::WIRE_SIZE);
                if body > 0 && !br.bytes.is_null() {
                    sift_pg_base::guard::copy_opt(br.bytes, dst.add(SiftKeyMarksHdr::WIRE_SIZE), body as usize);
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
                    sift_pg_base::guard::copy_opt(shbuf.as_ptr(), dst.add(at), SiftKeySubMarksHdr::WIRE_SIZE);
                    at += SiftKeySubMarksHdr::WIRE_SIZE;
                    sift_pg_base::guard::copy_opt(br.sub_off.cast::<u8>(), dst.add(at), ((br.n as usize) + 1) * 4);
                    at += sub_off_len as usize;
                    if sub_body_len > 0 && !br.sub_bytes.is_null() {
                        sift_pg_base::guard::copy_opt(br.sub_bytes, dst.add(at), sub_body_len as usize);
                    }
                }
                sift_pg_base::guard::write_opt(len, total);
            }
            host_pfree(br.bytes);
            host_pfree(br.sub_off);
            host_pfree(br.sub_bytes);
            host_pfree(b);
            dst
        };
        out.cast()
    }
}
pub unsafe fn sift_key_marks_verify(
    blob: *const c_void,
    len: u64,
    spec: *const SiftKeySpec,
    ngranules: u32,
) -> *const c_char {
    // SAFETY: the caller passes a section of this length and the key of its index.
    let verified = unsafe { KeyMarks::verify(opt_slice(blob.cast(), len as usize), &*spec, ngranules) };
    verified.map_or_else(|error| key_marks_err_cstr(&error.damage_text()), |_| ptr::null())
}
pub unsafe fn sift_key_marks_sound(
    blob: *mut c_void,
    len: u64,
    spec: *const SiftKeySpec,
    ngranules: u32,
) -> *mut c_void {
    unsafe {
        if sift_key_marks_verify(blob, len, spec, ngranules).is_null() {
            return blob;
        }
        host_pfree(blob);
    }
    ptr::null_mut()
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_key_marks_concat(
    blobs: *const *const c_void,
    lens: *const u64,
    n: i32,
    len: &mut u64,
) -> *mut c_void {
    unsafe {
        let Some(slices) = collect_c_blobs(blobs, lens, n, SiftKeyMarksHdr::WIRE_SIZE) else {
            return ptr::null_mut();
        };
        let Ok(out_vec) = concat_key_marks(&slices) else {
            return ptr::null_mut();
        };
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
        let out = host_palloc_copy(&out_vec);
        if out.is_null() {
            return ptr::null_mut();
        }

        *len = out_vec.len() as u64;

        out.cast()
    }
}

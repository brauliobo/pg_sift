use crate::f2::storage::abi::PG_MAX_ALLOC_SIZE;
use crate::f2::storage::meta::key_enc::{SiftKeyValC, sift_key_enc_tuple};
use crate::host::HostBytes;
use crate::storage::common::host_pfree;
use core::ffi::CStr;
#[cfg(feature = "host-pg")]
use sift_f2_wire::key_marks::builder::concat_key_marks;
use sift_f2_wire::key_marks::builder::{
    SiftKeyMarksHdr, SiftKeySubMarksHdr, key_marks_base_size, key_marks_sub_off_bytes, key_marks_sub_stride,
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
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgBox;
use sift_pg_base::pg::mem::{alloc_typed, grow_typed};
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
    /// The bytes must stay unchanged while this value or a copy is used.
    pub unsafe fn open(bytes: &[u8], spec: &SiftKeySpec, ngranules: u32) -> Result<Self, SiftError> {
        let shape = KeyMarksShape::of(bytes, spec, ngranules)?;
        Ok(Self { blob: bytes.as_ptr(), len: bytes.len(), shape })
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
fn key_marks_err_cstr(msg: &str) -> &'static core::ffi::CStr {
    match msg {
        "the key marks are shorter than their header" => c"the key marks are shorter than their header",
        "the key marks have another magic or version" => c"the key marks have another magic or version",
        "the key marks have flags this build does not know" => c"the key marks have flags this build does not know",
        "the key marks are of another key than the index's" => c"the key marks are of another key than the index's",
        "the key marks are for another number of granules than the part has" => {
            c"the key marks are for another number of granules than the part has"
        }
        "the key marks are not the size their header says" => c"the key marks are not the size their header says",
        "sub-granule key marks require high bounds" => c"sub-granule key marks require high bounds",
        "the sub-granule key marks are shorter than their header" => {
            c"the sub-granule key marks are shorter than their header"
        }
        "the sub-granule key marks have an unsupported frame size" => {
            c"the sub-granule key marks have an unsupported frame size"
        }
        "the sub-granule key marks are not the size their header says" => {
            c"the sub-granule key marks are not the size their header says"
        }
        "the sub-granule mark offsets do not ascend from 0 to total" => {
            c"the sub-granule mark offsets do not ascend from 0 to total"
        }
        "a granule's first key is above its last" => c"a granule's first key is above its last",
        "a granule's last key is above the next one's first" => c"a granule's last key is above the next one's first",
        "a sub-granule's first key is above its last" => c"a sub-granule's first key is above its last",
        "a granule's first sub-granule key does not match its first key" => {
            c"a granule's first sub-granule key does not match its first key"
        }
        "a granule's last sub-granule key does not match its last key" => {
            c"a granule's last sub-granule key does not match its last key"
        }
        "a sub-granule's last key is above the next sub-granule's first" => {
            c"a sub-granule's last key is above the next sub-granule's first"
        }
        _ => c"the key marks are invalid",
    }
}
pub fn sift_key_marks_begin(spec: &SiftKeySpec, has_hi: bool) -> Option<PgBox<'_, SiftKeyMarksBuilder>> {
    let mut b = unsafe { PgBox::from_raw(alloc_typed::<SiftKeyMarksBuilder>(1, true).ok()?)? };
    b.spec = *spec;
    b.has_hi = has_hi;
    b.exact = true;
    Some(b)
}
pub fn sift_key_marks_enable_subgran(b: Option<&mut SiftKeyMarksBuilder>, time_col: u16) {
    let Some(br) = b else { return };
    if !br.has_hi {
        return;
    }
    br.has_sub = true;
    br.sub_time_col = time_col;
    br.sub_stride = key_marks_sub_stride(br.spec.key_bytes, time_col);
}
pub fn sift_key_marks_cap_subgran(b: Option<&mut SiftKeyMarksBuilder>, max_sub_bytes: u64) {
    let Some(br) = b else { return };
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
pub fn sift_key_marks_add_sub(
    b: Option<&mut SiftKeyMarksBuilder>,
    first: &[SiftKeyValC],
    last: &[SiftKeyValC],
    time_min: i64,
    time_max: i64,
) {
    unsafe {
        let Some(br) = b else { return };
        if !br.has_sub {
            return;
        }
        let kb = usize::from(br.spec.key_bytes);
        if br.nsub == br.sub_cap {
            let ncap = if br.sub_cap != 0 { br.sub_cap * 2 } else { 256 };
            let bytes = (ncap as usize) * (br.sub_stride as usize);
            br.sub_bytes =
                grow_typed(br.sub_bytes, bytes).unwrap_or_else(|e| crate::storage::common::raise_sift_err(e));
            br.sub_cap = ncap;
        }
        let mut cut = false;
        let stride = br.sub_stride as usize;
        let dst = opt_slice_mut(br.sub_bytes.add(br.nsub as usize * stride).cast(), stride);
        let (low, rest) = dst.split_at_mut(kb);
        let (high, times) = rest.split_at_mut(kb);
        sift_key_enc_tuple(&br.spec, first, low, &mut cut);
        sift_key_enc_tuple(&br.spec, last, high, &mut cut);
        if br.sub_time_col > 0 {
            times[..8].write_copy_of_slice(&time_min.to_le_bytes());
            times[8..].write_copy_of_slice(&time_max.to_le_bytes());
        }
        br.exact &= !cut;
        br.nsub += 1;
    }
}
pub fn sift_key_marks_add(b: Option<&mut SiftKeyMarksBuilder>, first: &[SiftKeyValC], last: &[SiftKeyValC]) {
    unsafe {
        let Some(br) = b else { return };
        let kb = usize::from(br.spec.key_bytes);
        let stride = kb * if br.has_hi { 2 } else { 1 };
        if br.n == br.cap {
            let mut ncap = if br.cap != 0 { br.cap * 2 } else { 64 };
            if (ncap as u64) * (stride as u64) > PG_MAX_ALLOC_SIZE as u64 {
                ncap = (PG_MAX_ALLOC_SIZE / stride) as u32;
            }
            let bytes = (ncap as usize) * stride;
            br.bytes = grow_typed(br.bytes, bytes).unwrap_or_else(|e| crate::storage::common::raise_sift_err(e));
            if br.has_sub {
                let count = ncap as usize + 1;
                let offsets =
                    if br.sub_off.is_null() { alloc_typed(count, true) } else { grow_typed(br.sub_off, count) };
                br.sub_off = offsets.unwrap_or_else(|e| crate::storage::common::raise_sift_err(e));
            }
            br.cap = ncap;
        }
        let mut cut = false;
        let dst = opt_slice_mut(br.bytes.add(br.n as usize * stride).cast(), stride);
        let (low, high) = dst.split_at_mut(kb);
        sift_key_enc_tuple(&br.spec, first, low, &mut cut);
        if br.has_hi {
            sift_key_enc_tuple(&br.spec, last, high, &mut cut);
        }
        br.exact &= !cut;
        br.n += 1;
        if br.has_sub && !br.sub_off.is_null() {
            *br.sub_off.add(br.n as usize) = br.nsub;
        }
    }
}
pub use sift_f2_wire::key_marks::builder::key_marks_aux_bytes as sift_key_marks_aux_bytes;
pub fn sift_key_marks_finish(br: PgBox<'_, SiftKeyMarksBuilder>) -> Option<HostBytes> {
    unsafe {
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
        let mut out = HostBytes::zeroed(total as usize).ok();
        if let Some(bytes) = out.as_mut() {
            let _ = hdr.encode(&mut bytes[..SiftKeyMarksHdr::WIRE_SIZE]);
            let dst = bytes.as_mut_ptr();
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
        }
        host_pfree(br.bytes);
        host_pfree(br.sub_off);
        host_pfree(br.sub_bytes);
        out
    }
}
pub fn sift_key_marks_verify(bytes: &[u8], spec: &SiftKeySpec, ngranules: u32) -> Result<(), &'static CStr> {
    KeyMarks::verify(bytes, spec, ngranules).map(|_| ()).map_err(|error| key_marks_err_cstr(&error.damage_text()))
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_key_marks_concat(blobs: &[&[u8]]) -> Option<HostBytes> {
    let out_vec = concat_key_marks(blobs).ok()?;
    let hdr = SiftKeyMarksHdr::decode(&out_vec).ok()?;
    let mut dummy = SiftKeySpec {
        ncols: hdr.nkey_cols,
        key_bytes: hdr.key_bytes,
        cols: [SiftKeyCol::default(); SIFT_KEY_COLS_MAX],
    };
    for i in 0..usize::from(hdr.nkey_cols).min(SIFT_KEY_COLS_MAX) {
        dummy.cols[i].kind = SiftKeyKind::Int8 as u8;
    }
    KeyMarks::verify(&out_vec, &dummy, hdr.ngranules).ok()?;
    HostBytes::copy(&out_vec).ok()
}

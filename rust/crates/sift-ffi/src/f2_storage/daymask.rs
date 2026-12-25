//! C-ABI FFI exports for `SEC_TIME_DAYMASK` (`src/col/f2/daymask.h`),
//! backed by `sift_f2_wire::daymask` and replacing `src/col/f2/daymask.c`.

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use sift_f2_wire::daymask::{
    Daymask, DaymaskBuilder, SIFT_DAYMASK_FLAG_USEC, SiftDaymaskGran, SiftDaymaskHdr,
    concat_daymasks,
};
use sift_f2_wire::tags::SiftSectionTag;

use crate::f2_storage::{
    PG_MAX_ALLOC_SIZE, collect_c_blobs, host_palloc, host_palloc_copy, host_pfree, host_repalloc,
};

/// C-ABI mirror of `SiftColIn` in `src/col/granule/granule.h` (prefix fields
/// needed for daymask extraction).
#[repr(C)]
#[derive(Debug)]
pub struct SiftColIn {
    pub kind: i32,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
}

/// C-ABI mirror of `SiftDaymask` in `src/col/f2/daymask.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDaymaskC {
    pub grans: *const SiftDaymaskGran,
    pub payload: *const u8,
    pub ngranules: u32,
    pub payload_len: u32,
    pub col: u16,
    pub is_usec: bool,
}

/// C-ABI mirror of `SiftSecInput` in `src/col/f2/part/format.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSecInputC {
    pub tag: u16,
    pub flags: u16,
    pub data: *const c_void,
    pub len: u64,
    pub inline_in_header: bool,
    pub fill: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char)>,
    pub fill_arg: *mut c_void,
}

/// Host-context-allocated builder backing opaque `SiftDaymaskBuilder`.
/// All internal buffers live in `CurrentMemoryContext` so a PostgreSQL
/// `MemoryContextReset` cleans them up without leaking.
#[repr(C)]
#[derive(Debug)]
pub struct SiftDaymaskBuilder {
    col: u16,
    is_usec: bool,
    ng: u32,
    gcap: u32,
    grans: *mut SiftDaymaskGran,
    payload: *mut u8,
    plen: u64,
    pcap: u64,
}

fn daymask_err_cstr(msg: &str) -> *const c_char {
    match msg {
        "the time daymask section is shorter than its header" => {
            c"the time daymask section is shorter than its header".as_ptr()
        }
        "the time daymask section has an unknown magic, version, or flags" => {
            c"the time daymask section has an unknown magic, version, or flags".as_ptr()
        }
        "the time daymask section header does not match its length or granules" => {
            c"the time daymask section header does not match its length or granules".as_ptr()
        }
        "an inline time daymask granule has span >= 64" => {
            c"an inline time daymask granule has span >= 64".as_ptr()
        }
        "a sparse time daymask granule has invalid count or span" => {
            c"a sparse time daymask granule has invalid count or span".as_ptr()
        }
        "a sparse time daymask granule extends past payload" => {
            c"a sparse time daymask granule extends past payload".as_ptr()
        }
        "a sparse time daymask granule offsets are out of order" => {
            c"a sparse time daymask granule offsets are out of order".as_ptr()
        }
        "a bitset time daymask granule has invalid word count" => {
            c"a bitset time daymask granule has invalid word count".as_ptr()
        }
        "a bitset time daymask granule extends past payload" => {
            c"a bitset time daymask granule extends past payload".as_ptr()
        }
        "a time daymask granule has an unknown mode" => {
            c"a time daymask granule has an unknown mode".as_ptr()
        }
        _ => c"the time daymask section is invalid".as_ptr(),
    }
}

unsafe fn reserve_payload(b: &mut SiftDaymaskBuilder, extra: u64) -> bool {
    let need = b.plen.saturating_add(extra);
    if need > PG_MAX_ALLOC_SIZE as u64 {
        return false;
    }
    if need <= b.pcap {
        return true;
    }
    let mut ncap = if b.pcap != 0 { b.pcap * 2 } else { 256 };
    while ncap < need {
        ncap = ncap.saturating_mul(2);
    }
    ncap = ncap.min(PG_MAX_ALLOC_SIZE as u64);
    // SAFETY: allocates or grows `b.payload` in `CurrentMemoryContext`.
    let next = unsafe {
        if b.payload.is_null() {
            host_palloc(ncap as usize, false)
        } else {
            host_repalloc(b.payload.cast(), ncap as usize)
        }
    };
    if next.is_null() {
        return false;
    }
    b.payload = next;
    b.pcap = ncap;
    true
}

/// # Safety
/// Allocates a `SiftDaymaskBuilder` in `CurrentMemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_daymask_begin(col: u16, is_usec: bool) -> *mut SiftDaymaskBuilder {
    // SAFETY: allocates zero-initialized `SiftDaymaskBuilder` in `CurrentMemoryContext`.
    let b = unsafe { host_palloc(core::mem::size_of::<SiftDaymaskBuilder>(), true) }
        .cast::<SiftDaymaskBuilder>();
    if b.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `b` is valid writable storage for `SiftDaymaskBuilder`.
    unsafe {
        (*b).col = col;
        (*b).is_usec = is_usec;
    }
    b
}

/// # Safety
/// `b` must be null or a pointer returned by `sift_daymask_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_daymask_free(b: *mut SiftDaymaskBuilder) {
    if b.is_null() {
        return;
    }
    // SAFETY: `b` and its arrays were allocated in `CurrentMemoryContext`.
    unsafe {
        let br = &mut *b;
        host_pfree(br.grans.cast());
        host_pfree(br.payload.cast());
        host_pfree(b.cast());
    }
}

/// # Safety
/// `b` must be null or a valid `SiftDaymaskBuilder`; `col` must be null or a valid
/// `SiftColIn` whose non-null arrays hold at least `nrows` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_daymask_add_granule(
    b: *mut SiftDaymaskBuilder,
    col: *const SiftColIn,
    nrows: i32,
) {
    if b.is_null() {
        return;
    }
    // SAFETY: `b` is non-null and valid.
    let br = unsafe { &mut *b };
    if br.ng == br.gcap {
        let ncap = if br.gcap != 0 { br.gcap * 2 } else { 64 };
        let bytes = (ncap as usize) * core::mem::size_of::<SiftDaymaskGran>();
        // SAFETY: allocates or grows `br.grans` in `CurrentMemoryContext`.
        let next = unsafe {
            if br.grans.is_null() {
                host_palloc(bytes, false)
            } else {
                host_repalloc(br.grans.cast(), bytes)
            }
        }
        .cast::<SiftDaymaskGran>();
        if next.is_null() {
            return;
        }
        br.grans = next;
        br.gcap = ncap;
    }

    let mut single = DaymaskBuilder::new(br.col, br.is_usec);
    if col.is_null() || nrows <= 0 {
        single.add_granule_slices(&[], None, None);
    } else {
        // SAFETY: `col` is non-null and valid for `nrows` elements when its pointers are non-null.
        let c = unsafe { &*col };
        if c.i.is_null() {
            single.add_granule_slices(&[], None, None);
        } else {
            let n = nrows as usize;
            // SAFETY: `c.i` holds at least `n` readable i64 values.
            let vals = unsafe { slice::from_raw_parts(c.i, n) };
            let isnull = if c.isnull.is_null() {
                None
            } else {
                // SAFETY: `c.isnull` holds at least `n` readable bools.
                Some(unsafe { slice::from_raw_parts(c.isnull, n) })
            };
            let tags = if c.tag.is_null() {
                None
            } else {
                // SAFETY: `c.tag` holds at least `n` readable bytes.
                Some(unsafe { slice::from_raw_parts(c.tag, n) })
            };
            single.add_granule_slices(vals, isnull, tags);
        }
    }

    let Ok(blob) = single.finish() else {
        return;
    };
    let Ok(mut entry) = SiftDaymaskGran::decode(&blob[SiftDaymaskHdr::WIRE_SIZE..]) else {
        return;
    };
    let payload_slice = &blob[SiftDaymaskHdr::WIRE_SIZE + SiftDaymaskGran::WIRE_SIZE..];
    if !payload_slice.is_empty() {
        // SAFETY: appends `payload_slice` into `br.payload` in `CurrentMemoryContext`.
        if unsafe { reserve_payload(br, payload_slice.len() as u64) } {
            let off = br.plen;
            // SAFETY: `br.payload` has room for `off + payload_slice.len()` bytes.
            unsafe {
                ptr::copy_nonoverlapping(
                    payload_slice.as_ptr(),
                    br.payload.add(off as usize),
                    payload_slice.len(),
                );
            }
            br.plen += payload_slice.len() as u64;
            entry.data = off;
        } else {
            entry.mode = sift_f2_wire::daymask::SiftDaymaskMode::Full as u8;
            entry.span = 0;
            entry.count = 0;
            entry.data = 0;
        }
    }
    // SAFETY: `br.ng < br.gcap` after growth above.
    unsafe {
        ptr::write(br.grans.add(br.ng as usize), entry);
    }
    br.ng += 1;
}

/// # Safety
/// `b` must be null or a pointer returned by `sift_daymask_begin`; `len` must be valid writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_daymask_finish(
    b: *mut SiftDaymaskBuilder,
    len: *mut u64,
) -> *mut c_void {
    if b.is_null() {
        if !len.is_null() {
            // SAFETY: `len` is valid writable u64.
            unsafe { *len = 0 };
        }
        return ptr::null_mut();
    }
    // SAFETY: `b` is valid and owned by this call (consumed and freed below).
    let (hdr, gbytes, plen, grans_ptr, payload_ptr) = unsafe {
        let br = &*b;
        let gbytes = u64::from(br.ng) * (SiftDaymaskGran::WIRE_SIZE as u64);
        let hdr = SiftDaymaskHdr {
            magic: sift_f2_wire::daymask::SIFT_DAYMASK_MAGIC,
            version: sift_f2_wire::daymask::SIFT_DAYMASK_VERSION,
            col: br.col,
            ngranules: br.ng,
            flags: if br.is_usec {
                SIFT_DAYMASK_FLAG_USEC
            } else {
                0
            },
            payload_len: br.plen as u32,
            pad: 0,
        };
        (hdr, gbytes, br.plen, br.grans, br.payload)
    };
    let total = (SiftDaymaskHdr::WIRE_SIZE as u64) + gbytes + plen;
    // SAFETY: allocates output section buffer in `CurrentMemoryContext`.
    let out = unsafe { host_palloc(total as usize, false) };
    if out.is_null() {
        // SAFETY: frees builder before returning null on OOM.
        unsafe { sift_daymask_free(b) };
        if !len.is_null() {
            // SAFETY: `len` is valid writable u64.
            unsafe { *len = 0 };
        }
        return ptr::null_mut();
    }
    let mut hdr_bytes = [0u8; SiftDaymaskHdr::WIRE_SIZE];
    let _ = hdr.encode(&mut hdr_bytes);
    // SAFETY: `out` holds `total` writable bytes; `grans_ptr` holds `gbytes`; `payload_ptr` holds `plen`.
    unsafe {
        ptr::copy_nonoverlapping(hdr_bytes.as_ptr(), out, SiftDaymaskHdr::WIRE_SIZE);
        if gbytes > 0 && !grans_ptr.is_null() {
            ptr::copy_nonoverlapping(
                grans_ptr.cast::<u8>(),
                out.add(SiftDaymaskHdr::WIRE_SIZE),
                gbytes as usize,
            );
        }
        if plen > 0 && !payload_ptr.is_null() {
            ptr::copy_nonoverlapping(
                payload_ptr,
                out.add(SiftDaymaskHdr::WIRE_SIZE + gbytes as usize),
                plen as usize,
            );
        }
        if !len.is_null() {
            *len = total;
        }
        sift_daymask_free(b);
    }
    out.cast()
}

/// # Safety
/// `bp`, `secs`, and `nsec` must be valid pointers; `secs` must have capacity for `*nsec + 1`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_daymask_add_section(
    bp: *mut *mut SiftDaymaskBuilder,
    secs: *mut SiftSecInputC,
    nsec: *mut i32,
) {
    if bp.is_null() || secs.is_null() || nsec.is_null() {
        return;
    }
    // SAFETY: `bp` is valid.
    let b = unsafe { *bp };
    if b.is_null() {
        return;
    }
    let mut dm_len = 0u64;
    // SAFETY: `b` is a valid builder and `bp` is writable.
    let dm_sec = unsafe {
        *bp = ptr::null_mut();
        sift_daymask_finish(b, &mut dm_len)
    };
    if !dm_sec.is_null() && dm_len > 0 {
        // SAFETY: `secs` has room for `*nsec + 1` entries.
        unsafe {
            let idx = *nsec;
            *nsec = idx + 1;
            ptr::write(
                secs.add(idx as usize),
                SiftSecInputC {
                    tag: SiftSectionTag::SecTimeDaymask as u16,
                    flags: 0,
                    data: dm_sec,
                    len: dm_len,
                    inline_in_header: false,
                    fill: None,
                    fill_arg: ptr::null_mut(),
                },
            );
        }
    }
}

/// # Safety
/// `blob` must be valid for `len` bytes when non-null; `dm` must point to writable `SiftDaymaskC`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_daymask_open(
    blob: *const c_void,
    len: u64,
    ngranules: u32,
    dm: *mut SiftDaymaskC,
) -> *const c_char {
    if blob.is_null() || (len as usize) < SiftDaymaskHdr::WIRE_SIZE {
        return c"the time daymask section is shorter than its header".as_ptr();
    }
    // SAFETY: caller guarantees `blob` is readable for `len` bytes.
    let bytes = unsafe { slice::from_raw_parts(blob.cast::<u8>(), len as usize) };
    match Daymask::open(bytes, ngranules) {
        Ok(parsed) => {
            let base = blob.cast::<u8>();
            let gbytes = (parsed.ngranules() as usize) * SiftDaymaskGran::WIRE_SIZE;
            if !dm.is_null() {
                // SAFETY: `dm` is valid writable storage; pointers borrow from `blob`.
                unsafe {
                    ptr::write(
                        dm,
                        SiftDaymaskC {
                            grans: base
                                .add(SiftDaymaskHdr::WIRE_SIZE)
                                .cast::<SiftDaymaskGran>(),
                            payload: base.add(SiftDaymaskHdr::WIRE_SIZE + gbytes),
                            ngranules: parsed.ngranules(),
                            payload_len: (bytes.len() - SiftDaymaskHdr::WIRE_SIZE - gbytes) as u32,
                            col: parsed.col(),
                            is_usec: parsed.is_usec(),
                        },
                    );
                }
            }
            ptr::null()
        }
        Err(e) => {
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            e.write_to_buf(&mut eb);
            daymask_err_cstr(eb.msg_str())
        }
    }
}

/// # Safety
/// `blob` must be valid for `len` readable bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_daymask_verify(
    blob: *const c_void,
    len: u64,
    ngranules: u32,
) -> *const c_char {
    if blob.is_null() || (len as usize) < SiftDaymaskHdr::WIRE_SIZE {
        return c"the time daymask section is shorter than its header".as_ptr();
    }
    // SAFETY: caller guarantees `blob` is readable for `len` bytes.
    let bytes = unsafe { slice::from_raw_parts(blob.cast::<u8>(), len as usize) };
    match Daymask::verify(bytes, ngranules) {
        Ok(_) => ptr::null(),
        Err(e) => {
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            e.write_to_buf(&mut eb);
            daymask_err_cstr(eb.msg_str())
        }
    }
}

/// # Safety
/// `blobs` and `lens` must hold `n` valid entries when `n > 0`; `len` must be valid writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_daymask_concat(
    blobs: *const *const c_void,
    lens: *const u64,
    n: i32,
    len: *mut u64,
) -> *mut c_void {
    // SAFETY: `blobs` and `lens` hold `n` valid entries when `n > 0`.
    let Some(slices) = (unsafe { collect_c_blobs(blobs, lens, n, SiftDaymaskHdr::WIRE_SIZE) })
    else {
        return ptr::null_mut();
    };
    let Ok(out_vec) = concat_daymasks(&slices) else {
        return ptr::null_mut();
    };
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

/// # Safety
/// `dm` must be null or point to a `SiftDaymaskC` initialized by `sift_daymask_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_daymask_overlaps(
    dm: *const SiftDaymaskC,
    g: u32,
    lo_val: i64,
    hi_val: i64,
) -> bool {
    if dm.is_null() {
        return true;
    }
    // SAFETY: caller guarantees `dm` is valid.
    let d = unsafe { &*dm };
    if g >= d.ngranules || d.grans.is_null() {
        return true;
    }
    // Reconstruct the contiguous section view starting at `grans - WIRE_SIZE` when
    // `payload == grans + ngranules`, or directly check via `SiftDaymaskGran` + `payload`.
    let gbytes = (d.ngranules as usize) * SiftDaymaskGran::WIRE_SIZE;
    let grans_base = d.grans.cast::<u8>();
    // SAFETY: `d` was opened from a contiguous `SEC_TIME_DAYMASK` blob where
    // `grans = blob + 24` and `payload = blob + 24 + gbytes`.
    let expected_payload = unsafe { grans_base.add(gbytes) };
    if d.payload == expected_payload {
        let total = SiftDaymaskHdr::WIRE_SIZE + gbytes + (d.payload_len as usize);
        // SAFETY: `grans_base - 24` is the start of the valid `total`-byte section blob.
        let blob =
            unsafe { slice::from_raw_parts(grans_base.sub(SiftDaymaskHdr::WIRE_SIZE), total) };
        if let Ok(parsed) = Daymask::open(blob, d.ngranules) {
            return parsed.overlaps(g, lo_val, hi_val);
        }
    }
    // Fallback if caller constructed a synthetic `SiftDaymask` with separate `grans`/`payload`.
    if lo_val > hi_val {
        return false;
    }
    // SAFETY: `g < d.ngranules` and `d.grans` holds `d.ngranules` entries.
    let e = unsafe { ptr::read_unaligned(d.grans.add(g as usize)) };
    let mut synthetic = Vec::with_capacity(
        SiftDaymaskHdr::WIRE_SIZE + SiftDaymaskGran::WIRE_SIZE + (d.payload_len as usize),
    );
    let hdr = SiftDaymaskHdr {
        magic: sift_f2_wire::daymask::SIFT_DAYMASK_MAGIC,
        version: sift_f2_wire::daymask::SIFT_DAYMASK_VERSION,
        col: d.col,
        ngranules: 1,
        flags: if d.is_usec { SIFT_DAYMASK_FLAG_USEC } else { 0 },
        payload_len: d.payload_len,
        pad: 0,
    };
    synthetic.resize(SiftDaymaskHdr::WIRE_SIZE + SiftDaymaskGran::WIRE_SIZE, 0);
    let _ = hdr.encode(&mut synthetic[..SiftDaymaskHdr::WIRE_SIZE]);
    let _ = e.encode(&mut synthetic[SiftDaymaskHdr::WIRE_SIZE..]);
    if d.payload_len > 0 && !d.payload.is_null() {
        // SAFETY: `d.payload` is valid for `d.payload_len` bytes.
        let p = unsafe { slice::from_raw_parts(d.payload, d.payload_len as usize) };
        synthetic.extend_from_slice(p);
    }
    Daymask::open(&synthetic, 1).map_or(true, |parsed| parsed.overlaps(0, lo_val, hi_val))
}

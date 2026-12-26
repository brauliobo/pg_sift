//! Live C-ABI cutover for `src/col/f2/defaults.c` (`SEC_SCHEMA_DEFAULTS`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::SiftErrBuf;
use sift_f2_wire::page::crc32c;

use crate::c_host::sift_host_realloc;
use crate::f2d_storage_ffi::abi::{PG_MAX_ALLOC_SIZE, pg_alloc, pg_free};

const SIFT_DEFAULTS_MAGIC: u32 = 1_279_673_427;
const SIFT_DEFAULTS_VERSION: u16 = 1;
const SIFT_DEFAULT_FLAG_NULL: u8 = 1;
const SIFT_DEFAULTS_MAX_ATTNUM: u32 = 1664;
const SIFT_DEFAULTS_MAX_VALUE: u32 = 16_777_216;
const SIFT_DEFAULTS_MAX_BYTES: u64 = 67_108_864;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_DEFAULT_F8;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_DEFAULT_INT;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_DEFAULT_STR;

use crate::f2::storage::abi::consts::SIFT_DEFAULTS_OK;
const SIFT_DEFAULTS_SHORT: c_int = 1;
const SIFT_DEFAULTS_TRAILING: c_int = 2;
const SIFT_DEFAULTS_MAGIC_BAD: c_int = 3;
const SIFT_DEFAULTS_VERSION_BAD: c_int = 4;
const SIFT_DEFAULTS_FLAGS_BAD: c_int = 5;
const SIFT_DEFAULTS_COUNT_BAD: c_int = 6;
const SIFT_DEFAULTS_CRC_BAD: c_int = 7;
const SIFT_DEFAULTS_ATTNUM_BAD: c_int = 8;
const SIFT_DEFAULTS_ORDER_BAD: c_int = 9;
const SIFT_DEFAULTS_KIND_BAD: c_int = 10;
const SIFT_DEFAULTS_VALUE_BAD: c_int = 11;
const SIFT_DEFAULTS_OVERLAP: c_int = 12;
const SIFT_DEFAULTS_PADDING_BAD: c_int = 13;
const SIFT_DEFAULTS_TOO_BIG: c_int = 14;
const SIFT_DEFAULTS_MISMATCH: c_int = 15;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDefaultVal {
    pub attnum: i16,
    pub kind: u8,
    pub isnull: bool,
    pub _pad0: u32,
    pub i: i64,
    pub f: f64,
    pub s: *const u8,
    pub slen: u32,
    pub _pad1: u32,
}

#[repr(C)]
#[derive(Debug)]
pub struct CSchemaDefaults {
    pub n: c_int,
    pub cap: c_int,
    pub e: *mut CDefaultVal,
    pub ndropped: c_int,
    pub dropcap: c_int,
    pub dropped: *mut i16,
    pub values_bytes: u64,
    pub stamp: u32,
    pub _pad: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct CDefaultsHdr {
    magic: u32,
    version: u16,
    flags: u16,
    stamp: u32,
    nentries: u32,
    ndropped: u32,
    values_len: u32,
    reserved: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct CDefaultsEnt {
    attnum: i16,
    kind: u8,
    flags: u8,
    off: u32,
    len: u32,
    reserved: u32,
}

const _: () = assert!(core::mem::size_of::<CDefaultVal>() == 40);
const _: () = assert!(core::mem::size_of::<CSchemaDefaults>() == 48);
const _: () = assert!(core::mem::size_of::<CDefaultsHdr>() == 32);
const _: () = assert!(core::mem::size_of::<CDefaultsEnt>() == 16);

const STATUS_TEXT: [&[u8]; 16] = [
    b"ok\0",
    b"the section is shorter than its header says\0",
    b"the section is longer than its header says\0",
    b"the section has a wrong magic number\0",
    b"the section is of a version this build does not know\0",
    b"the section sets a flag or a reserved field that is not defined\0",
    b"the section counts more entries or bytes than a table can have\0",
    b"the section does not match its stamp\0",
    b"the section names an attribute number that no table has\0",
    b"the section lists attributes out of order\0",
    b"the section has a value of a kind that is not defined\0",
    b"the section has a value whose length its kind rules out\0",
    b"the section gives a default to a dropped attribute\0",
    b"the section has padding that is not zero\0",
    b"a default value is larger than a part keeps\0",
    b"the defaults of the part and of the catalog differ\0",
];

use crate::r3_f2_gp_ffi::f2d_rust_hooks_b::{
    sift_f2d_limit_defaults_attnum, sift_f2d_limit_defaults_bytes,
    sift_f2d_limit_defaults_total_bytes,
};

#[inline]
const fn align8(n: u64) -> u64 {
    (n + 7) & !7
}

#[inline]
fn value_len(v: &CDefaultVal) -> u32 {
    if v.isnull {
        0
    } else if v.kind == SIFT_DEFAULT_STR {
        v.slen
    } else {
        8
    }
}

#[inline]
fn attnum_ok(a: i64) -> bool {
    // SAFETY: reads test-overridable limit.
    let lim = unsafe { sift_f2d_limit_defaults_attnum() };
    a >= 1 && a <= lim
}

fn value_ok(v: &CDefaultVal) -> bool {
    if v.isnull {
        return v.kind >= SIFT_DEFAULT_INT && v.kind <= SIFT_DEFAULT_STR && v.slen == 0;
    }
    if v.kind == SIFT_DEFAULT_STR {
        // SAFETY: reads test-overridable limit.
        let lim = unsafe { sift_f2d_limit_defaults_bytes() };
        u64::from(v.slen) <= lim && (!v.s.is_null() || v.slen == 0)
    } else {
        v.kind == SIFT_DEFAULT_INT || v.kind == SIFT_DEFAULT_F8
    }
}

unsafe fn find_default(d: &CSchemaDefaults, attnum: i16) -> Option<&CDefaultVal> {
    if d.n <= 0 || d.e.is_null() {
        return None;
    }
    // SAFETY: `d.e` holds `d.n` entries sorted by `attnum`.
    let arr = unsafe { slice::from_raw_parts(d.e, d.n as usize) };
    arr.binary_search_by_key(&attnum, |e| e.attnum)
        .ok()
        .map(|i| &arr[i])
}

unsafe fn is_dropped(d: &CSchemaDefaults, attnum: i16) -> bool {
    if d.ndropped <= 0 || d.dropped.is_null() {
        return false;
    }
    // SAFETY: `d.dropped` holds `d.ndropped` sorted `i16`s.
    let arr = unsafe { slice::from_raw_parts(d.dropped, d.ndropped as usize) };
    arr.binary_search(&attnum).is_ok()
}

/// Allocates an empty `SiftSchemaDefaults`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_defaults_new() -> *mut CSchemaDefaults {
    // SAFETY: allocates zeroed struct in CurrentMemoryContext.
    unsafe {
        pg_alloc(
            ptr::null_mut(),
            core::mem::size_of::<CSchemaDefaults>(),
            true,
        )
    }
    .cast::<CSchemaDefaults>()
}

/// # Safety
/// `d` is null or allocated by `sift_defaults_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_defaults_free(d: *mut CSchemaDefaults) {
    if d.is_null() {
        return;
    }
    // SAFETY: `d` is valid.
    let dr = unsafe { &*d };
    for i in 0..(dr.n as usize) {
        // SAFETY: `i < dr.n`.
        let sp = unsafe { (*dr.e.add(i)).s };
        if !sp.is_null() {
            // SAFETY: string payload was palloc'd.
            unsafe { pg_free(sp.cast_mut().cast::<c_void>()) };
        }
    }
    // SAFETY: frees owned arrays and struct.
    unsafe {
        pg_free(dr.e.cast::<c_void>());
        pg_free(dr.dropped.cast::<c_void>());
        pg_free(d.cast::<c_void>());
    }
}

/// # Safety
/// `d` and `v` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_defaults_add(
    d: *mut CSchemaDefaults,
    v: *const CDefaultVal,
) -> c_int {
    // SAFETY: pointers are valid.
    let (dr, vr) = unsafe { (&mut *d, &*v) };
    // SAFETY: reads test-overridable limits.
    let max_bytes = unsafe { sift_f2d_limit_defaults_total_bytes() };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let max_val = unsafe { sift_f2d_limit_defaults_bytes() };
    if !attnum_ok(i64::from(vr.attnum)) {
        return SIFT_DEFAULTS_ATTNUM_BAD;
    }
    if dr.n > 0 {
        // SAFETY: `dr.n - 1 < dr.n`.
        let prev = unsafe { (*dr.e.add((dr.n - 1) as usize)).attnum };
        if vr.attnum <= prev {
            return SIFT_DEFAULTS_ORDER_BAD;
        }
    }
    // SAFETY: checks sorted dropped list.
    if unsafe { is_dropped(dr, vr.attnum) } {
        return SIFT_DEFAULTS_OVERLAP;
    }
    if vr.kind == SIFT_DEFAULT_STR && !vr.isnull && u64::from(vr.slen) > max_val {
        return SIFT_DEFAULTS_TOO_BIG;
    }
    if !value_ok(vr) {
        return if vr.kind < SIFT_DEFAULT_INT || vr.kind > SIFT_DEFAULT_STR {
            SIFT_DEFAULTS_KIND_BAD
        } else {
            SIFT_DEFAULTS_VALUE_BAD
        };
    }
    let add_bytes = align8(u64::from(value_len(vr)));
    if add_bytes > max_bytes || dr.values_bytes > max_bytes - add_bytes {
        return SIFT_DEFAULTS_TOO_BIG;
    }
    if dr.n == dr.cap {
        // SAFETY: grows `dr.e` array in current PG memory context.
        unsafe { grow_pg_array(&mut dr.e, &mut dr.cap) };
    }
    let mut entry = *vr;
    entry.s = ptr::null();
    if vr.kind == SIFT_DEFAULT_STR && !vr.isnull {
        // SAFETY: copies default value string bytes.
        let copy = unsafe { pg_alloc(ptr::null_mut(), (vr.slen as usize).max(1), false) };
        if vr.slen > 0 && !vr.s.is_null() {
            // SAFETY: `vr.s` holds `vr.slen` readable bytes.
            unsafe { ptr::copy_nonoverlapping(vr.s, copy, vr.slen as usize) };
        }
        entry.s = copy.cast_const();
    }
    // SAFETY: `dr.n < dr.cap`.
    unsafe { ptr::write(dr.e.add(dr.n as usize), entry) };
    dr.n += 1;
    dr.values_bytes += add_bytes;
    SIFT_DEFAULTS_OK
}

unsafe fn grow_pg_array<T>(arr: &mut *mut T, cap: &mut c_int) {
    *cap = if *cap == 0 { 8 } else { *cap * 2 };
    let bytes = (*cap as usize) * core::mem::size_of::<T>();
    *arr = if arr.is_null() {
        // SAFETY: allocates array in `CurrentMemoryContext`.
        unsafe { pg_alloc(ptr::null_mut(), bytes, false) }.cast::<T>()
    } else {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: reallocates array in `CurrentMemoryContext`.
        unsafe { sift_host_realloc(arr.cast::<c_void>(), ptr::null_mut(), bytes, &mut eb) }
            .cast::<T>()
    };
}

/// # Safety
/// `d` is a valid `SiftSchemaDefaults*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_defaults_add_dropped(d: *mut CSchemaDefaults, attnum: i16) -> c_int {
    // SAFETY: `d` is valid.
    let dr = unsafe { &mut *d };
    if !attnum_ok(i64::from(attnum)) {
        return SIFT_DEFAULTS_ATTNUM_BAD;
    }
    if dr.ndropped > 0 {
        // SAFETY: `dr.ndropped - 1 < dr.ndropped`.
        let prev = unsafe { *dr.dropped.add((dr.ndropped - 1) as usize) };
        if attnum <= prev {
            return SIFT_DEFAULTS_ORDER_BAD;
        }
    }
    // SAFETY: checks sorted defaults list.
    if unsafe { find_default(dr, attnum) }.is_some() {
        return SIFT_DEFAULTS_OVERLAP;
    }
    if dr.ndropped == dr.dropcap {
        // SAFETY: grows `dr.dropped` array in current PG memory context.
        unsafe { grow_pg_array(&mut dr.dropped, &mut dr.dropcap) };
    }
    // SAFETY: `dr.ndropped < dr.dropcap`.
    unsafe { *dr.dropped.add(dr.ndropped as usize) = attnum };
    dr.ndropped += 1;
    SIFT_DEFAULTS_OK
}

/// # Safety
/// `d`, `out`, and `len` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_defaults_encode(
    d: *mut CSchemaDefaults,
    out: *mut *mut u8,
    len: *mut u64,
) -> c_int {
    // SAFETY: `d` is valid.
    let dr = unsafe { &mut *d };
    // SAFETY: reads limit.
    let max_bytes = unsafe { sift_f2d_limit_defaults_total_bytes() };
    let n = dr.n as usize;
    let nd = dr.ndropped as usize;
    let mut values = 0u64;
    for i in 0..n {
        // SAFETY: `i < n`.
        values += align8(u64::from(value_len(unsafe { &*dr.e.add(i) })));
    }
    if values > u64::from(u32::MAX) || values > max_bytes {
        return SIFT_DEFAULTS_TOO_BIG;
    }
    let hdr_sz = core::mem::size_of::<CDefaultsHdr>() as u64;
    let ent_sz = core::mem::size_of::<CDefaultsEnt>() as u64;
    let at = hdr_sz + (n as u64) * ent_sz + align8((nd as u64) * 2);
    if at + values > PG_MAX_ALLOC_SIZE as u64 {
        return SIFT_DEFAULTS_TOO_BIG;
    }
    let total = at + values;
    // SAFETY: allocates zeroed output section.
    let buf = unsafe { pg_alloc(ptr::null_mut(), total as usize, true) };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let ent_ptr = unsafe { buf.add(hdr_sz as usize).cast::<CDefaultsEnt>() };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let vals_ptr = unsafe { buf.add(at as usize) };
    let mut off = 0u64;
    for i in 0..n {
        // SAFETY: `i < n`.
        let v = unsafe { &*dr.e.add(i) };
        let vlen = value_len(v);
        let ent = CDefaultsEnt {
            attnum: v.attnum,
            kind: v.kind,
            flags: if v.isnull { SIFT_DEFAULT_FLAG_NULL } else { 0 },
            off: off as u32,
            len: vlen,
            reserved: 0,
        };
        // SAFETY: writes entry descriptor and value payload.
        unsafe {
            ptr::write(ent_ptr.add(i), ent);
            if !v.isnull {
                if v.kind == SIFT_DEFAULT_INT {
                    ptr::copy_nonoverlapping(
                        (&raw const v.i).cast::<u8>(),
                        vals_ptr.add(off as usize),
                        8,
                    );
                } else if v.kind == SIFT_DEFAULT_F8 {
                    ptr::copy_nonoverlapping(
                        (&raw const v.f).cast::<u8>(),
                        vals_ptr.add(off as usize),
                        8,
                    );
                } else if v.slen > 0 && !v.s.is_null() {
                    ptr::copy_nonoverlapping(v.s, vals_ptr.add(off as usize), v.slen as usize);
                }
            }
        }
        off += align8(u64::from(vlen));
    }
    if nd > 0 {
        let drop_off = (hdr_sz + (n as u64) * ent_sz) as usize;
        // SAFETY: copies `nd` dropped attnums.
        unsafe { ptr::copy_nonoverlapping(dr.dropped.cast::<u8>(), buf.add(drop_off), nd * 2) };
    }
    // SAFETY: computes CRC32C over bytes after 32-byte header.
    let stamp = crc32c(unsafe {
        slice::from_raw_parts(buf.add(hdr_sz as usize), (total - hdr_sz) as usize)
    });
    let hdr = CDefaultsHdr {
        magic: SIFT_DEFAULTS_MAGIC,
        version: SIFT_DEFAULTS_VERSION,
        flags: 0,
        stamp,
        nentries: n as u32,
        ndropped: nd as u32,
        values_len: values as u32,
        reserved: 0,
    };
    // SAFETY: writes header and outputs.
    unsafe {
        ptr::write(buf.cast::<CDefaultsHdr>(), hdr);
        dr.stamp = stamp;
        *len = total;
        *out = buf;
    }
    SIFT_DEFAULTS_OK
}

/// # Safety
/// `buf` holds `len` readable bytes; `out` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_defaults_decode(
    buf: *const u8,
    len: u64,
    out: *mut *mut CSchemaDefaults,
) -> c_int {
    // SAFETY: `out` is writable.
    unsafe { *out = ptr::null_mut() };
    let hdr_sz = core::mem::size_of::<CDefaultsHdr>() as u64;
    let ent_sz = core::mem::size_of::<CDefaultsEnt>() as u64;
    if buf.is_null() || len < hdr_sz {
        return SIFT_DEFAULTS_SHORT;
    }
    // SAFETY: `len >= hdr_sz`.
    let bytes = unsafe { slice::from_raw_parts(buf, len as usize) };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let h = unsafe { ptr::read_unaligned(buf.cast::<CDefaultsHdr>()) };
    if h.magic != SIFT_DEFAULTS_MAGIC {
        return SIFT_DEFAULTS_MAGIC_BAD;
    }
    if h.version != SIFT_DEFAULTS_VERSION {
        return SIFT_DEFAULTS_VERSION_BAD;
    }
    if h.flags != 0 || h.reserved != 0 {
        return SIFT_DEFAULTS_FLAGS_BAD;
    }
    if h.nentries > SIFT_DEFAULTS_MAX_ATTNUM
        || h.ndropped > SIFT_DEFAULTS_MAX_ATTNUM
        || (h.values_len & 7) != 0
    {
        return SIFT_DEFAULTS_COUNT_BAD;
    }
    // SAFETY: reads total bytes limit.
    let max_bytes = unsafe { sift_f2d_limit_defaults_total_bytes() };
    if u64::from(h.values_len) > max_bytes {
        return SIFT_DEFAULTS_TOO_BIG;
    }
    let dropped_at = hdr_sz + u64::from(h.nentries) * ent_sz;
    let values_at = dropped_at + align8(u64::from(h.ndropped) * 2);
    let need = values_at + u64::from(h.values_len);
    if len < need {
        return SIFT_DEFAULTS_SHORT;
    }
    if len > need {
        return SIFT_DEFAULTS_TRAILING;
    }
    if crc32c(&bytes[hdr_sz as usize..]) != h.stamp {
        return SIFT_DEFAULTS_CRC_BAD;
    }

    let d = sift_defaults_new();
    let vals = &bytes[values_at as usize..];
    let mut off = 0u64;
    let mut prev: i32 = 0;
    let mut st = SIFT_DEFAULTS_OK;
    for i in 0..h.nentries {
        if st != SIFT_DEFAULTS_OK {
            break;
        }
        let eoff = (hdr_sz + u64::from(i) * ent_sz) as usize;
        // SAFETY: `eoff + 16 <= len`.
        let en = unsafe { ptr::read_unaligned(buf.add(eoff).cast::<CDefaultsEnt>()) };
        let isnull =
            (en.flags & !SIFT_DEFAULT_FLAG_NULL) == 0 && (en.flags & SIFT_DEFAULT_FLAG_NULL) != 0;
        if en.reserved != 0 || (en.flags & !SIFT_DEFAULT_FLAG_NULL) != 0 {
            st = SIFT_DEFAULTS_FLAGS_BAD;
        } else if !attnum_ok(i64::from(en.attnum)) {
            st = SIFT_DEFAULTS_ATTNUM_BAD;
        } else if i32::from(en.attnum) <= prev || u64::from(en.off) != off {
            st = SIFT_DEFAULTS_ORDER_BAD;
        } else if en.kind < SIFT_DEFAULT_INT || en.kind > SIFT_DEFAULT_STR {
            st = SIFT_DEFAULTS_KIND_BAD;
        } else if if isnull {
            en.len != 0
        } else if en.kind == SIFT_DEFAULT_STR {
            en.len > SIFT_DEFAULTS_MAX_VALUE
        } else {
            en.len != 8
        } {
            st = SIFT_DEFAULTS_VALUE_BAD;
        } else if u64::from(en.off) + align8(u64::from(en.len)) > u64::from(h.values_len) {
            st = SIFT_DEFAULTS_COUNT_BAD;
        } else {
            let p0 = (en.off as usize) + (en.len as usize);
            let p1 = (en.off as usize) + (align8(u64::from(en.len)) as usize);
            if vals[p0..p1].iter().any(|&b| b != 0) {
                st = SIFT_DEFAULTS_PADDING_BAD;
            } else {
                let mut v = CDefaultVal {
                    attnum: en.attnum,
                    kind: en.kind,
                    isnull,
                    _pad0: 0,
                    i: 0,
                    f: 0.0,
                    s: ptr::null(),
                    slen: if isnull || en.kind != SIFT_DEFAULT_STR {
                        0
                    } else {
                        en.len
                    },
                    _pad1: 0,
                };
                if !isnull {
                    let vo = en.off as usize;
                    if en.kind == SIFT_DEFAULT_INT {
                        v.i = i64::from_ne_bytes([
                            vals[vo],
                            vals[vo + 1],
                            vals[vo + 2],
                            vals[vo + 3],
                            vals[vo + 4],
                            vals[vo + 5],
                            vals[vo + 6],
                            vals[vo + 7],
                        ]);
                    } else if en.kind == SIFT_DEFAULT_F8 {
                        v.f = f64::from_ne_bytes([
                            vals[vo],
                            vals[vo + 1],
                            vals[vo + 2],
                            vals[vo + 3],
                            vals[vo + 4],
                            vals[vo + 5],
                            vals[vo + 6],
                            vals[vo + 7],
                        ]);
                    } else {
                        // SAFETY: `values_at + en.off <= len`.
                        v.s = unsafe { buf.add((values_at as usize) + vo) };
                    }
                }
                // SAFETY: adds decoded entry to `d`.
                st = unsafe { sift_defaults_add(d, &v) };
                off += align8(u64::from(en.len));
                prev = i32::from(en.attnum);
            }
        }
    }
    if st == SIFT_DEFAULTS_OK && off != u64::from(h.values_len) {
        st = SIFT_DEFAULTS_COUNT_BAD;
    }
    for i in 0..h.ndropped {
        if st != SIFT_DEFAULTS_OK {
            break;
        }
        let ao = (dropped_at + u64::from(i) * 2) as usize;
        let a = i16::from_ne_bytes([bytes[ao], bytes[ao + 1]]);
        // SAFETY: adds dropped attnum to `d`.
        st = unsafe { sift_defaults_add_dropped(d, a) };
    }
    if st == SIFT_DEFAULTS_OK {
        let dp0 = (dropped_at + u64::from(h.ndropped) * 2) as usize;
        let dp1 = (dropped_at + align8(u64::from(h.ndropped) * 2)) as usize;
        if bytes[dp0..dp1].iter().any(|&b| b != 0) {
            st = SIFT_DEFAULTS_PADDING_BAD;
        }
    }
    if st != SIFT_DEFAULTS_OK {
        // SAFETY: frees partial `d` on error.
        unsafe { sift_defaults_free(d) };
        return st;
    }
    // SAFETY: records stamp and writes `*out`.
    unsafe {
        (*d).stamp = h.stamp;
        *out = d;
    }
    let _ = SIFT_DEFAULTS_MAX_BYTES;
    SIFT_DEFAULTS_OK
}

unsafe fn val_equal(a: &CDefaultVal, b: &CDefaultVal) -> bool {
    if a.attnum != b.attnum || a.kind != b.kind || a.isnull != b.isnull {
        return false;
    }
    if a.isnull {
        return true;
    }
    if a.kind == SIFT_DEFAULT_INT {
        return a.i == b.i;
    }
    if a.kind == SIFT_DEFAULT_F8 {
        return a.f.to_bits() == b.f.to_bits();
    }
    if a.slen != b.slen {
        return false;
    }
    if a.slen == 0 {
        return true;
    }
    // SAFETY: `a.s` and `b.s` each hold `a.slen` readable bytes.
    let sa = unsafe { slice::from_raw_parts(a.s, a.slen as usize) };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let sb = unsafe { slice::from_raw_parts(b.s, b.slen as usize) };
    sa == sb
}

/// # Safety
/// `part`, `catalog`, and `bad_attnum` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_defaults_check(
    part: *const CSchemaDefaults,
    catalog: *const CSchemaDefaults,
    bad_attnum: *mut i16,
) -> c_int {
    // SAFETY: pointers are valid.
    let (pr, cr) = unsafe { (&*part, &*catalog) };
    for i in 0..(pr.n as usize) {
        // SAFETY: `i < pr.n`.
        let pe = unsafe { &*pr.e.add(i) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        if let Some(ce) = unsafe { find_default(cr, pe.attnum) }
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            && !unsafe { val_equal(ce, pe) }
        {
            // SAFETY: `bad_attnum` is writable.
            unsafe { *bad_attnum = pe.attnum };
            return SIFT_DEFAULTS_MISMATCH;
        }
    }
    for i in 0..(pr.ndropped as usize) {
        // SAFETY: `i < pr.ndropped`.
        let att = unsafe { *pr.dropped.add(i) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        if !unsafe { is_dropped(cr, att) } {
            // SAFETY: `bad_attnum` is writable.
            unsafe { *bad_attnum = att };
            return SIFT_DEFAULTS_MISMATCH;
        }
    }
    SIFT_DEFAULTS_OK
}

/// Returns human-readable message for a `SiftDefaultsStatus`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_defaults_status_text(st: c_int) -> *const c_char {
    let idx = (st as usize).min(STATUS_TEXT.len() - 1);
    STATUS_TEXT[idx].as_ptr().cast::<c_char>()
}

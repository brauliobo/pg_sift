use crate::abi::consts::{SIFT_DEFAULT_F8, SIFT_DEFAULT_INT, SIFT_DEFAULT_STR};
use crate::f2::storage::abi::base::{PG_MAX_ALLOC_SIZE, pg_free};
use crate::f2::storage::abi::consts::SIFT_DEFAULTS_OK;
use crate::storage::common::raise_sift_err;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_base::pg::{PgBox, PgSlice};

use sift_f2_part::meta_defaults_records::{
    CDefaultsEnt, CDefaultsHdr, SIFT_DEFAULT_FLAG_NULL, SIFT_DEFAULTS_ATTNUM_BAD, SIFT_DEFAULTS_COUNT_BAD,
    SIFT_DEFAULTS_CRC_BAD, SIFT_DEFAULTS_FLAGS_BAD, SIFT_DEFAULTS_KIND_BAD, SIFT_DEFAULTS_MAGIC,
    SIFT_DEFAULTS_MAGIC_BAD, SIFT_DEFAULTS_MAX_ATTNUM, SIFT_DEFAULTS_MAX_BYTES, SIFT_DEFAULTS_MAX_VALUE,
    SIFT_DEFAULTS_MISMATCH, SIFT_DEFAULTS_ORDER_BAD, SIFT_DEFAULTS_OVERLAP, SIFT_DEFAULTS_PADDING_BAD,
    SIFT_DEFAULTS_SHORT, SIFT_DEFAULTS_TOO_BIG, SIFT_DEFAULTS_TRAILING, SIFT_DEFAULTS_VALUE_BAD, SIFT_DEFAULTS_VERSION,
    SIFT_DEFAULTS_VERSION_BAD,
};
use sift_f2_wire::page::crc32c;
pub use sift_pg_table::types::{CDefaultVal, CSchemaDefaults};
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
use crate::f2::storage::abi::granule::maxalign64 as align8;
use crate::f2::storage::build::pruning_hooks::{
    sift_f2d_limit_defaults_attnum, sift_f2d_limit_defaults_bytes, sift_f2d_limit_defaults_total_bytes,
};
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
    let lim = sift_f2d_limit_defaults_attnum();
    a >= 1 && a <= lim
}
fn value_ok(v: &CDefaultVal) -> bool {
    if v.isnull {
        return v.kind >= SIFT_DEFAULT_INT && v.kind <= SIFT_DEFAULT_STR && v.slen == 0;
    }
    if v.kind == SIFT_DEFAULT_STR {
        let lim = sift_f2d_limit_defaults_bytes();
        u64::from(v.slen) <= lim && (!v.s.is_null() || v.slen == 0)
    } else {
        v.kind == SIFT_DEFAULT_INT || v.kind == SIFT_DEFAULT_F8
    }
}
fn default_str_bytes(v: &CDefaultVal) -> &[u8] {
    // SAFETY: string defaults hold `slen` readable bytes at `s`.
    unsafe { sift_pg_base::guard::opt_slice(v.s, v.slen as usize) }
}
fn default_entries(d: &CSchemaDefaults) -> &[CDefaultVal] {
    // SAFETY: `e` holds `n` initialized default entries owned by `d`.
    unsafe { sift_pg_base::guard::opt_slice(d.e, d.n.max(0) as usize) }
}
fn dropped_attnums(d: &CSchemaDefaults) -> &[i16] {
    // SAFETY: `dropped` holds `ndropped` initialized attnums owned by `d`.
    unsafe { sift_pg_base::guard::opt_slice(d.dropped, d.ndropped.max(0) as usize) }
}
fn find_default(d: &CSchemaDefaults, attnum: i16) -> Option<&CDefaultVal> {
    let arr = default_entries(d);
    arr.binary_search_by_key(&attnum, |e| e.attnum).ok().map(|i| &arr[i])
}
fn is_dropped(d: &CSchemaDefaults, attnum: i16) -> bool {
    dropped_attnums(d).binary_search(&attnum).is_ok()
}
pub fn sift_defaults_new() -> Option<PgBox<'static, CSchemaDefaults>> {
    unsafe { PgBox::from_raw(alloc_typed::<CSchemaDefaults>(1, true).unwrap_or_else(|e| raise_sift_err(e))) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_defaults_free(d: *mut CSchemaDefaults) {
    unsafe {
        if d.is_null() {
            return;
        }
        let dr = &*d;
        for i in 0..(dr.n as usize) {
            let sp = (*dr.e.add(i)).s;
            if !sp.is_null() {
                pg_free(sp.cast_mut().cast::<u8>());
            }
        }
        pg_free(dr.e.cast::<u8>());
        pg_free(dr.dropped.cast::<u8>());
        pg_free(d.cast::<u8>());
    }
}
pub fn sift_defaults_add(dr: &mut CSchemaDefaults, vr: &CDefaultVal) -> c_int {
    unsafe {
        let max_bytes = sift_f2d_limit_defaults_total_bytes();
        let max_val = sift_f2d_limit_defaults_bytes();
        if !attnum_ok(i64::from(vr.attnum)) {
            return SIFT_DEFAULTS_ATTNUM_BAD;
        }
        if dr.n > 0 {
            let prev = (*dr.e.add((dr.n - 1) as usize)).attnum;
            if vr.attnum <= prev {
                return SIFT_DEFAULTS_ORDER_BAD;
            }
        }
        if is_dropped(dr, vr.attnum) {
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
            let cap = (dr.cap * 2).max(8);
            dr.e = sift_pg_base::pg::mem::grow_typed(dr.e, cap as usize).unwrap_or_else(|e| raise_sift_err(e));
            dr.cap = cap;
        }
        let mut entry = *vr;
        entry.s = ptr::null();
        if vr.kind == SIFT_DEFAULT_STR && !vr.isnull {
            let copy = callback_result(alloc_typed::<u8>((vr.slen as usize).max(1), false));
            if vr.slen > 0 && !vr.s.is_null() {
                sift_pg_base::guard::copy_opt(vr.s, copy, vr.slen as usize);
            }
            entry.s = copy.cast_const();
        }
        ptr::write(dr.e.add(dr.n as usize), entry);
        dr.n += 1;
        dr.values_bytes += add_bytes;
        SIFT_DEFAULTS_OK
    }
}
pub fn sift_defaults_add_dropped(dr: &mut CSchemaDefaults, attnum: i16) -> c_int {
    unsafe {
        if !attnum_ok(i64::from(attnum)) {
            return SIFT_DEFAULTS_ATTNUM_BAD;
        }
        if dr.ndropped > 0 {
            let prev = *dr.dropped.add((dr.ndropped - 1) as usize);
            if attnum <= prev {
                return SIFT_DEFAULTS_ORDER_BAD;
            }
        }
        if find_default(dr, attnum).is_some() {
            return SIFT_DEFAULTS_OVERLAP;
        }
        if dr.ndropped == dr.dropcap {
            let cap = (dr.dropcap * 2).max(8);
            dr.dropped =
                sift_pg_base::pg::mem::grow_typed(dr.dropped, cap as usize).unwrap_or_else(|e| raise_sift_err(e));
            dr.dropcap = cap;
        }
        *dr.dropped.add(dr.ndropped as usize) = attnum;
        dr.ndropped += 1;
        SIFT_DEFAULTS_OK
    }
}
pub fn sift_defaults_encode(dr: &mut CSchemaDefaults) -> Result<PgSlice<'static, u8>, c_int> {
    unsafe {
        let max_bytes = sift_f2d_limit_defaults_total_bytes();
        let n = dr.n as usize;
        let nd = dr.ndropped as usize;
        let mut values = 0u64;
        for i in 0..n {
            values += align8(u64::from(value_len(&*dr.e.add(i))));
        }
        if values > u64::from(u32::MAX) || values > max_bytes {
            return Err(SIFT_DEFAULTS_TOO_BIG);
        }
        let hdr_sz = core::mem::size_of::<CDefaultsHdr>() as u64;
        let ent_sz = core::mem::size_of::<CDefaultsEnt>() as u64;
        let at = hdr_sz + (n as u64) * ent_sz + align8((nd as u64) * 2);
        if at + values > PG_MAX_ALLOC_SIZE as u64 {
            return Err(SIFT_DEFAULTS_TOO_BIG);
        }
        let total = at + values;
        let mut bytes = crate::host::HostBytes::zeroed(total as usize).unwrap_or_else(|e| raise_sift_err(e));
        let buf = bytes.as_mut_ptr();
        let (ent_ptr, vals_ptr) = (buf.add(hdr_sz as usize).cast::<CDefaultsEnt>(), buf.add(at as usize));
        let mut off = 0u64;
        for (i, v) in sift_pg_base::guard::opt_slice(dr.e, n).iter().enumerate() {
            let vlen = value_len(v);
            let ent = CDefaultsEnt {
                attnum: v.attnum,
                kind: v.kind,
                flags: if v.isnull { SIFT_DEFAULT_FLAG_NULL } else { 0 },
                off: off as u32,
                len: vlen,
                reserved: 0,
            };
            ptr::write(ent_ptr.add(i), ent);
            if !v.isnull {
                if v.kind == SIFT_DEFAULT_INT {
                    sift_pg_base::guard::copy_opt((&raw const v.i).cast::<u8>(), vals_ptr.add(off as usize), 8);
                } else if v.kind == SIFT_DEFAULT_F8 {
                    sift_pg_base::guard::copy_opt((&raw const v.f).cast::<u8>(), vals_ptr.add(off as usize), 8);
                } else if v.slen > 0 && !v.s.is_null() {
                    sift_pg_base::guard::copy_opt(v.s, vals_ptr.add(off as usize), v.slen as usize);
                }
            }
            off += align8(u64::from(vlen));
        }
        if nd > 0 {
            let drop_off = (hdr_sz + (n as u64) * ent_sz) as usize;
            sift_pg_base::guard::copy_opt(dr.dropped.cast::<u8>(), buf.add(drop_off), nd * 2);
        }
        let stamp = crc32c(sift_pg_base::guard::opt_slice(buf.add(hdr_sz as usize), (total - hdr_sz) as usize));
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
        ptr::write_unaligned(buf.cast::<CDefaultsHdr>(), hdr);
        dr.stamp = stamp;
        Ok(bytes.into_slice())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_defaults_decode(buf: *const u8, len: u64, out: *mut *mut CSchemaDefaults) -> c_int {
    unsafe {
        *out = ptr::null_mut();
        let hdr_sz = core::mem::size_of::<CDefaultsHdr>() as u64;
        let ent_sz = core::mem::size_of::<CDefaultsEnt>() as u64;
        if buf.is_null() || len < hdr_sz {
            return SIFT_DEFAULTS_SHORT;
        }
        let (bytes, h) =
            (sift_pg_base::guard::opt_slice(buf, len as usize), ptr::read_unaligned(buf.cast::<CDefaultsHdr>()));
        if h.magic != SIFT_DEFAULTS_MAGIC {
            return SIFT_DEFAULTS_MAGIC_BAD;
        }
        if h.version != SIFT_DEFAULTS_VERSION {
            return SIFT_DEFAULTS_VERSION_BAD;
        }
        if h.flags != 0 || h.reserved != 0 {
            return SIFT_DEFAULTS_FLAGS_BAD;
        }
        if h.nentries > SIFT_DEFAULTS_MAX_ATTNUM || h.ndropped > SIFT_DEFAULTS_MAX_ATTNUM || (h.values_len & 7) != 0 {
            return SIFT_DEFAULTS_COUNT_BAD;
        }
        let max_bytes = sift_f2d_limit_defaults_total_bytes();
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
        let Some(crc_slice) = bytes.get(hdr_sz as usize..) else {
            return SIFT_DEFAULTS_SHORT;
        };
        if crc32c(crc_slice) != h.stamp {
            return SIFT_DEFAULTS_CRC_BAD;
        }
        let mut d = sift_defaults_new().unwrap_or_else(|| raise_sift_err(crate::storage::common::oom_err()));
        let Some(vals) = bytes.get(values_at as usize..) else {
            sift_defaults_free(d.into_raw());
            return SIFT_DEFAULTS_SHORT;
        };
        let mut off = 0u64;
        let mut prev: i32 = 0;
        let mut st = SIFT_DEFAULTS_OK;
        for i in 0..h.nentries {
            if st != SIFT_DEFAULTS_OK {
                break;
            }
            let eoff = (hdr_sz + u64::from(i) * ent_sz) as usize;
            let en = ptr::read_unaligned(buf.add(eoff).cast::<CDefaultsEnt>());
            let isnull = (en.flags & !SIFT_DEFAULT_FLAG_NULL) == 0 && (en.flags & SIFT_DEFAULT_FLAG_NULL) != 0;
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
                let Some(pad_slice) = vals.get(p0..p1) else {
                    st = SIFT_DEFAULTS_SHORT;
                    break;
                };
                if pad_slice.iter().any(|&b| b != 0) {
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
                        slen: if isnull || en.kind != SIFT_DEFAULT_STR { 0 } else { en.len },
                        _pad1: 0,
                    };
                    if !isnull {
                        let vo = en.off as usize;
                        if en.kind == SIFT_DEFAULT_INT {
                            let Some(b8) = vals.get(vo..vo + 8) else {
                                st = SIFT_DEFAULTS_SHORT;
                                break;
                            };
                            let mut arr = [0u8; 8];
                            arr.copy_from_slice(b8);
                            v.i = i64::from_ne_bytes(arr);
                        } else if en.kind == SIFT_DEFAULT_F8 {
                            let Some(b8) = vals.get(vo..vo + 8) else {
                                st = SIFT_DEFAULTS_SHORT;
                                break;
                            };
                            let mut arr = [0u8; 8];
                            arr.copy_from_slice(b8);
                            v.f = f64::from_ne_bytes(arr);
                        } else {
                            v.s = buf.add((values_at as usize) + vo);
                        }
                    }
                    st = sift_defaults_add(&mut d, &v);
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
            let Some(b2) = bytes.get(ao..ao + 2) else {
                st = SIFT_DEFAULTS_SHORT;
                break;
            };
            let mut arr = [0u8; 2];
            arr.copy_from_slice(b2);
            let a = i16::from_ne_bytes(arr);
            st = sift_defaults_add_dropped(&mut d, a);
        }
        if st == SIFT_DEFAULTS_OK {
            let dp0 = (dropped_at + u64::from(h.ndropped) * 2) as usize;
            let dp1 = (dropped_at + align8(u64::from(h.ndropped) * 2)) as usize;
            if bytes.get(dp0..dp1).is_some_and(|s| s.iter().any(|&b| b != 0)) {
                st = SIFT_DEFAULTS_PADDING_BAD;
            }
        }
        if st != SIFT_DEFAULTS_OK {
            sift_defaults_free(d.into_raw());
            return st;
        }
        d.stamp = h.stamp;
        *out = d.into_raw();
        let _ = SIFT_DEFAULTS_MAX_BYTES;
        SIFT_DEFAULTS_OK
    }
}
fn val_equal(a: &CDefaultVal, b: &CDefaultVal) -> bool {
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
    default_str_bytes(a) == default_str_bytes(b)
}
pub fn sift_defaults_check(pr: &CSchemaDefaults, cr: &CSchemaDefaults, bad_attnum: &mut i16) -> c_int {
    for pe in default_entries(pr) {
        if let Some(ce) = find_default(cr, pe.attnum)
            && !val_equal(ce, pe)
        {
            *bad_attnum = pe.attnum;
            return SIFT_DEFAULTS_MISMATCH;
        }
    }
    for &att in dropped_attnums(pr) {
        if !is_dropped(cr, att) {
            *bad_attnum = att;
            return SIFT_DEFAULTS_MISMATCH;
        }
    }
    SIFT_DEFAULTS_OK
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_defaults_status_text(st: c_int) -> *const c_char {
    let idx = (st as usize).min(STATUS_TEXT.len() - 1);
    STATUS_TEXT[idx].as_ptr().cast::<c_char>()
}

use crate::abi::vec::{
    CSiftBytes, CSiftGranuleDict, CSiftUuid16, PG_MAX_ALLOC_SIZE, allocate, resize,
};
use crate::abi::vec::{
    CSiftI128, CSiftStrView, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64,
    SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW, SVEC_UUID,
};
use crate::c::sift_host_free;
use crate::shared::exec_abi_vec::CSiftVec;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::pg::{
    BOOLOID, BPCHAROID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID,
    NUMERICOID, OIDOID, TEXTOID, TIMEOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID,
};
use sift_host::SiftError;
use sift_ht::hash::canon_f64_bits;
pub fn sift_distinct_type_ok(typid: u32) -> bool {
    matches!(
        typid,
        BOOLOID
            | INT2OID
            | INT4OID
            | INT8OID
            | OIDOID
            | DATEOID
            | TIMEOID
            | TIMESTAMPOID
            | TIMESTAMPTZOID
            | FLOAT4OID
            | FLOAT8OID
            | TEXTOID
            | VARCHAROID
            | BPCHAROID
            | BYTEAOID
            | UUIDOID
            | NUMERICOID
    )
}
pub fn sift_dkey_datum_type(typid: u32) -> bool {
    matches!(typid, NUMERICOID | UUIDOID | BYTEAOID)
}
pub fn sift_distinct_f64_bits(v: f64) -> u64 {
    canon_f64_bits(v)
}
pub unsafe fn sift_dkey_init(k: *mut CSiftBytes, cx: *mut sift_abi::HostMemCtx) {
    unsafe {
        *k = CSiftBytes {
            cx,
            buf: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
    }
}
pub fn sift_dkey_reset(k: &mut CSiftBytes) {
    k.len = 0;
}
pub unsafe fn sift_dkey_free(k: *mut CSiftBytes) {
    unsafe {
        let kb = &mut *k;
        if !kb.buf.is_null() {
            sift_host_free(kb.buf);
        }
        *kb = CSiftBytes {
            cx: ptr::null_mut(),
            buf: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
    }
}
pub(crate) unsafe fn append(k: &mut CSiftBytes, data: &[u8]) -> Result<(), SiftError> {
    unsafe {
        let need = u64::from(k.len) + (data.len() as u64);
        if need > u64::from(k.cap) {
            if need > PG_MAX_ALLOC_SIZE as u64 {
                return Err(SiftError::limit(
                    "a key of over 1 GB exceeds PostgreSQL allocation limit",
                    "Group by or count a shorter value.",
                ));
            }
            let ncap = (u64::from(k.cap) * 2)
                .max(need)
                .max(64)
                .min(PG_MAX_ALLOC_SIZE as u64) as usize;
            let new_buf = if k.buf.is_null() {
                allocate(k.cx, ncap, 8, false)?
            } else {
                resize(k.buf.cast(), ncap)?
            }
            .cast::<u8>();
            k.buf = new_buf;
            k.cap = ncap as u32;
        }
        if !data.is_empty() {
            sift_pg_base::guard::write_slice(k.buf.add(k.len as usize), data.as_ref());
            k.len += data.len() as u32;
        }
        Ok(())
    }
}
pub(crate) fn integer(k: &mut CSiftBytes, v: i64) -> Result<(), SiftError> {
    let mut tmp = [0u8; 9];
    tmp[0] = 1;
    tmp[1..].copy_from_slice(&v.to_ne_bytes());
    unsafe { append(k, &tmp) }
}
pub(crate) unsafe fn bytes(
    k: &mut CSiftBytes,
    p: *const c_void,
    len: u32,
) -> Result<(), SiftError> {
    let mut hdr = [0u8; 5];
    hdr[0] = 2;
    hdr[1..].copy_from_slice(&len.to_ne_bytes());
    unsafe {
        append(k, &hdr)?;
        if len > 0 && !p.is_null() {
            append(k, crate::guard::opt_slice(p.cast(), len as usize))?;
        }
    }
    Ok(())
}
pub(crate) fn fixed16(k: &mut CSiftBytes, bytes: &[u8; 16]) -> Result<(), SiftError> {
    let mut tmp = [0u8; 17];
    tmp[0] = 1;
    tmp[1..].copy_from_slice(bytes);
    unsafe { append(k, &tmp) }
}
pub(crate) unsafe fn vector(
    k: &mut CSiftBytes,
    v: &CSiftVec,
    row: u32,
    slab: *const c_char,
) -> Result<bool, SiftError> {
    let r = row as usize;
    unsafe {
        if !v.nan.is_null() && (*v.nan.add(r >> 6) >> (r & 63)) & 1 != 0 {
            append(k, &[3])?;
        } else if !v.valid_at(r) {
            append(k, &[0])?;
        } else {
            match v.r#type {
                SVEC_I32 => integer(
                    k,
                    i64::from(ptr::read_unaligned(v.data.cast::<i32>().add(r))),
                )?,
                SVEC_BOOL => integer(k, i64::from(*v.data.cast::<u8>().add(r)))?,
                SVEC_I64 | SVEC_NUM64 => {
                    integer(k, ptr::read_unaligned(v.data.cast::<i64>().add(r)))?
                }
                SVEC_F64 => integer(
                    k,
                    canon_f64_bits(ptr::read_unaligned(v.data.cast::<f64>().add(r))) as i64,
                )?,
                SVEC_NUM128 => {
                    let val = *v.data.cast::<CSiftI128>().add(r);
                    let mut tmp = [0; 16];
                    tmp[..8].copy_from_slice(&val.lo.to_ne_bytes());
                    tmp[8..].copy_from_slice(&val.hi.to_ne_bytes());
                    fixed16(k, &tmp)?;
                }
                SVEC_UUID => {
                    let val = *v.data.cast::<CSiftUuid16>().add(r);
                    let mut tmp = [0; 16];
                    tmp[..8].copy_from_slice(&val.hi.to_be_bytes());
                    tmp[8..].copy_from_slice(&val.lo.to_be_bytes());
                    fixed16(k, &tmp)?;
                }
                SVEC_DICT32 => {
                    let dict = &*v.dict.cast::<CSiftGranuleDict>();
                    let code = ptr::read_unaligned(v.data.cast::<u32>().add(r)) as usize;
                    let off = *dict.off.add(code);
                    bytes(
                        k,
                        dict.bytes.add(off as usize).cast(),
                        *dict.off.add(code + 1) - off,
                    )?;
                }
                SVEC_STRVIEW => {
                    let sv = &*v.data.cast::<CSiftStrView>().add(r);
                    let p = if sv.len <= 12 {
                        ptr::addr_of!(sv.prefix).cast()
                    } else if !slab.is_null() {
                        slab.add(sv.u.offset as usize).cast()
                    } else {
                        sv.u.ptr.cast()
                    };
                    bytes(k, p, sv.len)?;
                }
                SVEC_DATUM => return Ok(true),
                _ => {
                    return Err(SiftError::invariant(
                        "count distinct: unsupported vector type in sift_dkey_vec",
                    ));
                }
            }
        }
    }
    Ok(false)
}

use crate::abi::consts::UUID_LEN;
use crate::core::batch::SiftColRowC;
use crate::dml::leaf::CSiftTblLayout;
use crate::host::{sift_col_leaf_store, sift_col_numeric_scale};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use crate::table::common::pg_alloc_in;
use crate::table::f2::leaf_fast::TupleAttr;
use crate::table::f2::pg::base_type;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{
    SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_NUMERIC,
    SIFT_COLTAG_UNKNOWN,
};
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::{BPCHAROID, NUMERICOID, UUIDOID};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::float4::{narrow, wide};
use sift_pg_col::host::types::SiftColVecC;
use sift_pg_col::types::sift_flip7_types_key_numeric;
#[inline]
fn f8_key_rs(f: f64) -> i64 {
    let b = if f.is_nan() {
        0x7FF8_0000_0000_0000u64
    } else {
        f.to_bits()
    };
    (b ^ (((b as i64) >> 63) as u64 >> 1)) as i64
}
#[inline]
fn f8_from_key_rs(k: i64) -> f64 {
    let u = k as u64;
    f64::from_bits(u ^ (((u as i64) >> 63) as u64 >> 1))
}
#[inline]
/// Whether the attribute holds a uuid or a domain over it; only a type of its length needs the catalog.
fn is_uuid(att: &TupleAttr) -> Result<bool, SiftError> {
    Ok(att.length == UUID_LEN as u64 && base_type(att.typid as u32)? == UUIDOID)
}
pub(crate) fn att_store_rs(
    att_ptr: *const c_void,
    base_typid: u32,
    attbyval: bool,
    attlen: i16,
) -> (u8, u8) {
    let mut scale = 0u8;
    if base_typid == NUMERICOID {
        let ok = unsafe { sift_col_numeric_scale(att_ptr.cast(), &mut scale) };
        return (if ok { SIFT_COLS_INT } else { SIFT_COLS_VAR }, scale);
    }
    if base_typid == BPCHAROID || base_typid == UUIDOID {
        return (SIFT_COLS_STR, 0);
    }
    let mut store: c_int = 0;
    if unsafe { sift_col_leaf_store(base_typid, &mut store) } {
        return (store as u8, 0);
    }
    let st = if attbyval && matches!(attlen, 1 | 2 | 4 | 8) {
        SIFT_COLS_INT
    } else {
        SIFT_COLS_VAR
    };
    (st, 0)
}
#[inline]
pub(crate) fn image_datum_rs(
    attbyval: bool,
    attlen: i16,
    p: *const u8,
    len: u32,
) -> Result<u64, SiftError> {
    unsafe {
        if !attbyval {
            let sz = (len as usize).max(size_of::<usize>());
            let c = pg_alloc_in(ptr::null_mut(), sz, false)?.cast::<u8>();
            if len > 0 {
                sift_pg_base::guard::copy_opt(p, c, len as usize);
            }
            return Ok(c as usize as u64);
        }
        let mut buf = [0u8; 8];
        let n = (len as usize).min(8);
        if n > 0 {
            sift_pg_base::guard::copy_opt(p, buf.as_mut_ptr(), n);
        }
        Ok(match attlen {
            1 => u64::from(buf[0]),
            2 => u64::from(u16::from_ne_bytes([buf[0], buf[1]])),
            4 => u64::from(u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]])),
            _ => u64::from_ne_bytes(buf),
        })
    }
}
fn image_of_rs(attbyval: bool, attlen: i16, d: u64) -> Result<(*const u8, u32), SiftError> {
    if attbyval {
        let b = pg_alloc_in(ptr::null_mut(), size_of::<usize>(), false)?.cast::<u8>();
        let bytes = d.to_ne_bytes();
        let n = (attlen.max(0) as usize).min(8);
        unsafe { sift_pg_base::guard::copy_opt(bytes.as_ptr(), b, n) };
        return Ok((b.cast_const(), attlen as u32));
    }
    if attlen > 0 {
        return Ok((
            core::ptr::with_exposed_provenance::<u8>(d as usize),
            attlen as u32,
        ));
    }
    let det = crate::table::f2::pg::packed_value(d as usize)?;
    Ok((det.data as *const u8, (det.length as u32)))
}
pub(crate) fn value_out_rs(
    desc: *mut sift_abi::PgTupleDesc,
    attno: c_int,
    def: *const c_void,
    vec: *const c_void,
    idx: u32,
) -> Result<u64, SiftError> {
    unsafe {
        let ai = crate::table::f2::leaf_fast::tuple_attr(i64::from(attno), desc)?;
        let attlen = ai.length as i16;
        let attbyval = ai.byval != 0;
        let def = &*def.cast::<SiftColDef>();
        let vec = &*vec.cast::<SiftColVecC>();
        let i = idx as usize;
        match def.store {
            SIFT_COLS_INT => {
                let iv = opt_slice(vec.i, i + 1)[i];
                if def.col_type == SIFT_COLT_NUMERIC {
                    return Ok(sift_flip7_types_key_numeric(c_int::from(def.scale), iv) as u64);
                }
                Ok(match attlen {
                    1 => (iv as i8 as u8) as u64,
                    2 => (iv as i16 as u16) as u64,
                    4 => (iv as i32 as u32) as u64,
                    _ => iv as u64,
                })
            }
            SIFT_COLS_F4 => Ok(u64::from(narrow(opt_slice(vec.f, i + 1)[i]).to_bits())),
            SIFT_COLS_F8 => Ok(opt_slice(vec.f, i + 1)[i].to_bits()),
            SIFT_COLS_STR => {
                let code = opt_slice(vec.codes, i + 1)[i] as usize;
                let dict = &*vec.dict;
                let offs = opt_slice(dict.off, code + 2);
                let (o0, o1) = (offs[code] as usize, offs[code + 1] as usize);
                let sp = dict.bytes.cast::<u8>().add(o0);
                if is_uuid(&ai)? {
                    return image_datum_rs(attbyval, attlen, sp, UUID_LEN as u32);
                }
                let len = o1 - o0;
                let total = 4 + len;
                let t = pg_alloc_in(ptr::null_mut(), total, false)?.cast::<u8>();
                ptr::write_unaligned(t.cast::<u32>(), (total as u32) << 2);
                if len > 0 {
                    sift_pg_base::guard::copy_opt(sp, t.add(4), len);
                }
                Ok(t as usize as u64)
            }
            _ => {
                let voff = opt_slice(vec.voff, i + 2);
                let (o0, o1) = (voff[i] as usize, voff[i + 1] as usize);
                image_datum_rs(
                    attbyval,
                    attlen,
                    vec.vbytes.cast::<u8>().add(o0),
                    (o1 - o0) as u32,
                )
            }
        }
    }
}
pub(crate) fn row_in_rs(
    l: *const CSiftTblLayout,
    desc: *mut sift_abi::PgTupleDesc,
    tid: CItemPointerData,
    values: *const usize,
    isnull: *const bool,
    row: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let lr = &*l;
        let schema = &*lr.schema.cast::<SiftColSchema>();
        let nc = schema.ncols.max(0) as usize;
        let val_arr = pg_alloc_in(
            ptr::null_mut(),
            nc.max(1) * size_of::<SiftColValueC>(),
            true,
        )?
        .cast::<SiftColValueC>();
        let elem_arr = pg_alloc_in(
            ptr::null_mut(),
            nc.max(1) * size_of::<*mut SiftColValueC>(),
            true,
        )?
        .cast::<*mut SiftColValueC>();
        *row.cast::<SiftColRowC>() = SiftColRowC {
            tid,
            ncols: schema.ncols,
            val: val_arr,
            elem: elem_arr,
        };
        let sv = crate::abi::F1SchemaView::from_ref(schema);
        let val_sl = opt_slice_mut(val_arr, nc);
        let na = lr.natts.max(0) as usize;
        let leaf_sl = opt_slice(lr.leaf, na + 1);
        let isnull_sl = opt_slice(isnull, na);
        let values_sl = opt_slice(values, na);
        let mut exc: Vec<u8> = Vec::new();
        for a in 1..=lr.natts {
            let leaf_i = leaf_sl[a as usize];
            if leaf_i < 0 {
                continue;
            }
            let v = &mut val_sl[leaf_i as usize];
            if isnull_sl[(a - 1) as usize] {
                v.isnull = true;
                continue;
            }
            let def = &sv.cols()[leaf_i as usize];
            let ai = crate::table::f2::leaf_fast::tuple_attr(i64::from(a), desc)?;
            let attlen = ai.length as i16;
            let attbyval = ai.byval != 0;
            let d = values_sl[(a - 1) as usize] as u64;
            let mut fits = true;
            match def.store {
                SIFT_COLS_INT => {
                    if def.col_type == SIFT_COLT_NUMERIC {
                        let nk = crate::table::f2::pg::finite_key(d as usize, def.scale as i32)?;
                        if !nk.ok {
                            fits = false;
                        } else {
                            v.v = nk.key as usize;
                        }
                    } else {
                        let iv: i64 = match attlen {
                            1 => (d as u8 as i8) as i64,
                            2 => (d as u16 as i16) as i64,
                            4 => (d as u32 as i32) as i64,
                            _ => d as i64,
                        };
                        v.v = iv as usize;
                    }
                }
                SIFT_COLS_F4 | SIFT_COLS_F8 => {
                    let fv = if def.store == SIFT_COLS_F4 {
                        wide(f32::from_bits(d as u32))
                    } else {
                        f64::from_bits(d)
                    };
                    v.v = fv.to_bits() as usize;
                    let rt = f8_from_key_rs(f8_key_rs(fv));
                    fits = fv.to_bits() == rt.to_bits();
                }
                SIFT_COLS_STR => {
                    if is_uuid(&ai)? {
                        v.v = d as usize;
                        v.len = UUID_LEN as u32;
                    } else {
                        let td = crate::table::f2::pg::packed_data(d as usize)?;
                        v.v = td.data as usize;
                        v.len = td.length as u32;
                    }
                }
                _ => {
                    let (sp, slen) = image_of_rs(attbyval, attlen, d)?;
                    v.v = sp as usize;
                    v.len = slen;
                }
            }
            if !fits {
                let (sp, slen) = image_of_rs(attbyval, attlen, d)?;
                v.isnull = true;
                v.overflow = true;
                v.tag = SIFT_COLTAG_UNKNOWN;
                v.len = slen;
                exc.extend_from_slice(&(a as u16).to_ne_bytes());
                exc.extend_from_slice(&slen.to_ne_bytes());
                if slen > 0 {
                    exc.extend_from_slice(crate::guard::opt_slice(sp, slen as usize));
                }
            }
        }
        if !lr.shred.is_null() {
            crate::table::f2::pg::shred_row(
                lr.shred.cast(),
                values.cast::<u64>().cast_mut(),
                isnull.cast_mut(),
                row.cast(),
                lr.first.cast(),
            )?;
        }
        let exc_v = &mut val_sl[lr.exc as usize];
        if exc.is_empty() {
            exc_v.isnull = true;
        } else {
            let ep = pg_alloc_in(ptr::null_mut(), exc.len(), false)?.cast::<u8>();
            sift_pg_base::guard::write_slice(ep, exc.as_ref());
            exc_v.v = ep as usize;
            exc_v.len = exc.len() as u32;
        }
        Ok(())
    }
}

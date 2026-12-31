use crate::abi::consts::UUID_LEN;
use crate::core::batch::SiftColRowC;
use crate::dml::leaf::CSiftTblLayout;
use crate::dml::seal::RowDatums;
use crate::host::{sift_col_leaf_store, sift_col_numeric_scale};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use crate::table::common::pg_alloc_in;
use crate::table::f2::leaf_fast::TupleAttr;
use crate::table::f2::pg::base_type;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{
    SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_NUMERIC, SIFT_COLTAG_UNKNOWN,
};
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::{BPCHAROID, NUMERICOID, UUIDOID};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::float4::wide;
use sift_pg_col::host::types::SiftColVecC;
use sift_pg_col::types::sift_flip7_types_key_numeric;
#[inline]
fn f8_key_rs(f: f64) -> i64 {
    let b = if f.is_nan() { 0x7FF8_0000_0000_0000u64 } else { f.to_bits() };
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
    att: &sift_pg_sys::pg::FormData_pg_attribute,
    base_typid: u32,
    attbyval: bool,
    attlen: i16,
) -> (u8, u8) {
    let mut scale = 0u8;
    if base_typid == NUMERICOID {
        // SAFETY: `att` is a valid `FormData_pg_attribute`.
        let ok = unsafe { sift_col_numeric_scale(ptr::from_ref(att).cast(), &mut scale) };
        return (if ok { SIFT_COLS_INT } else { SIFT_COLS_VAR }, scale);
    }
    if base_typid == BPCHAROID || base_typid == UUIDOID {
        return (SIFT_COLS_STR, 0);
    }
    let mut store: c_int = 0;
    // SAFETY: pure OID lookup.
    if unsafe { sift_col_leaf_store(base_typid, &mut store) } {
        return (store as u8, 0);
    }
    let st = if attbyval && matches!(attlen, 1 | 2 | 4 | 8) { SIFT_COLS_INT } else { SIFT_COLS_VAR };
    (st, 0)
}
#[inline]
pub(crate) fn image_datum_rs(attbyval: bool, attlen: i16, src: &[u8]) -> Result<u64, SiftError> {
    if !attbyval {
        let sz = src.len().max(size_of::<usize>());
        let c = pg_alloc_in(ptr::null_mut(), sz, false)?;
        if !src.is_empty() {
            // SAFETY: `c` was allocated for `sz >= src.len()` writable bytes.
            unsafe { opt_slice_mut(c, src.len()) }.copy_from_slice(src);
        }
        return Ok(c as usize as u64);
    }
    let mut buf = [0u8; 8];
    let n = src.len().min(8);
    buf[..n].copy_from_slice(&src[..n]);
    Ok(sift_abi::datum::from_len(attlen, i64::from_le_bytes(buf)) as u64)
}
impl<'a> RowDatums<'a> {
    fn image(&self, index: usize, attr: &TupleAttr) -> Result<&[u8], SiftError> {
        let d = self.slices().0[index];
        let len = attr.length as i16;
        if attr.byval != 0 {
            let bytes = d.to_ne_bytes();
            let n = (len.max(0) as usize).min(bytes.len());
            let dst = pg_alloc_in(ptr::null_mut(), bytes.len(), false)?;
            // SAFETY: the current row context retains the allocated image until the row is consumed.
            let image = unsafe { opt_slice_mut(dst, n) };
            image.copy_from_slice(&bytes[..n]);
            return Ok(image);
        }
        if len > 0 {
            // SAFETY: this non-null fixed-width datum belongs to the live row.
            return Ok(unsafe { opt_slice(ptr::with_exposed_provenance(d), len as usize) });
        }
        let det = crate::table::f2::pg::packed_value(d)?;
        // SAFETY: the packed image lives in the row context or the original datum.
        Ok(unsafe { opt_slice(det.data.cast(), det.length) })
    }
}
pub(crate) fn value_out_rs(
    desc: &sift_abi::PgTupleDesc,
    attno: c_int,
    def: &SiftColDef,
    vec: &SiftColVecC,
    idx: u32,
) -> Result<u64, SiftError> {
    let ai = crate::table::f2::leaf_fast::tuple_attr(i64::from(attno), ptr::from_ref(desc).cast_mut())?;
    let (attlen, attbyval) = (ai.length as i16, ai.byval != 0);
    let i = idx as usize;
    // SAFETY: `vec` holds at least `i + 1` decoded values for `def.store`.
    unsafe {
        match def.store {
            SIFT_COLS_INT => {
                let iv = opt_slice(vec.i, i + 1)[i];
                if def.col_type == SIFT_COLT_NUMERIC {
                    return sift_flip7_types_key_numeric(c_int::from(def.scale), iv).map(|d| d as u64);
                }
                Ok(sift_abi::datum::from_len(attlen, iv) as u64)
            }
            SIFT_COLS_F4 => Ok(sift_pg_base::pg::float4::datum(opt_slice(vec.f, i + 1)[i]) as u64),
            SIFT_COLS_F8 => Ok(opt_slice(vec.f, i + 1)[i].to_bits()),
            SIFT_COLS_STR => {
                let code = opt_slice(vec.codes, i + 1)[i] as usize;
                let dict = &*vec.dict;
                let offs = opt_slice(dict.off, code + 2);
                let (o0, o1) = (offs[code] as usize, offs[code + 1] as usize);
                let len = o1 - o0;
                let bytes = opt_slice(dict.bytes.cast::<u8>().add(o0), len);
                if is_uuid(&ai)? {
                    return image_datum_rs(attbyval, attlen, bytes);
                }
                let total = 4 + len;
                let t = pg_alloc_in(ptr::null_mut(), total, false)?;
                let dst = opt_slice_mut(t, total);
                dst[..4].copy_from_slice(&((total as u32) << 2).to_ne_bytes());
                dst[4..].copy_from_slice(bytes);
                Ok(t as usize as u64)
            }
            _ => {
                let voff = opt_slice(vec.voff, i + 2);
                let (o0, o1) = (voff[i] as usize, voff[i + 1] as usize);
                let bytes = opt_slice(vec.vbytes.cast::<u8>().add(o0), o1 - o0);
                image_datum_rs(attbyval, attlen, bytes)
            }
        }
    }
}
pub(crate) fn row_in_rs(
    lr: &CSiftTblLayout,
    desc: &sift_abi::PgTupleDesc,
    tid: CItemPointerData,
    datums: RowDatums<'_>,
) -> Result<SiftColRowC, SiftError> {
    let (values, isnull) = datums.slices();
    let desc_ptr = ptr::from_ref(desc).cast_mut();
    // SAFETY: `lr.schema` is the live `SiftColSchema` owned by the table layout.
    let schema = unsafe { &*lr.schema.cast::<SiftColSchema>() };
    let nc = schema.ncols();
    let val_arr = pg_alloc_in(ptr::null_mut(), nc.max(1) * size_of::<SiftColValueC>(), true)?.cast::<SiftColValueC>();
    let elem_arr =
        pg_alloc_in(ptr::null_mut(), nc.max(1) * size_of::<*mut SiftColValueC>(), true)?.cast::<*mut SiftColValueC>();
    let mut row = SiftColRowC { tid, ncols: schema.ncols_raw(), val: val_arr, elem: elem_arr };
    let na = lr.natts.max(0) as usize;
    // SAFETY: `schema` is live, `val_arr` has `nc` entries, and `lr.leaf` has `na + 1` entries.
    let (sv, val_sl, leaf_sl) =
        unsafe { (crate::abi::F1SchemaView::from_ref(schema), opt_slice_mut(val_arr, nc), opt_slice(lr.leaf, na + 1)) };
    let (isnull_sl, values_sl) = (&isnull[..na], &values[..na]);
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
        let ai = crate::table::f2::leaf_fast::tuple_attr(i64::from(a), desc_ptr)?;
        let attlen = ai.length as i16;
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
                let fv = if def.store == SIFT_COLS_F4 { wide(f32::from_bits(d as u32)) } else { f64::from_bits(d) };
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
                let image = datums.image((a - 1) as usize, &ai)?;
                v.v = image.as_ptr() as usize;
                v.len = image.len() as u32;
            }
        }
        if !fits {
            let image = datums.image((a - 1) as usize, &ai)?;
            let slen = image.len() as u32;
            v.isnull = true;
            v.overflow = true;
            v.tag = SIFT_COLTAG_UNKNOWN;
            v.len = slen;
            exc.extend_from_slice(&(a as u16).to_ne_bytes());
            exc.extend_from_slice(&slen.to_ne_bytes());
            exc.extend_from_slice(image);
        }
    }
    if !lr.shred.is_null() {
        crate::table::f2::pg::shred_row(
            lr.shred.cast(),
            values.as_ptr().cast::<u64>().cast_mut(),
            isnull.as_ptr().cast_mut(),
            (&raw mut row).cast(),
            lr.first.cast(),
        )?;
    }
    let exc_v = &mut val_sl[lr.exc as usize];
    if exc.is_empty() {
        exc_v.isnull = true;
    } else {
        let ep = pg_alloc_in(ptr::null_mut(), exc.len(), false)?;
        // SAFETY: `ep` was allocated for `exc.len()` writable bytes.
        unsafe { opt_slice_mut(ep, exc.len()) }.copy_from_slice(&exc);
        exc_v.v = ep as usize;
        exc_v.len = exc.len() as u32;
    }
    Ok(row)
}

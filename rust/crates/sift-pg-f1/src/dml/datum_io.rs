use crate::abi::consts::UUID_LEN;
use crate::core::batch::SiftColRowC;
use crate::dml::seal::RowDatums;
use crate::dml::seg_layout::LayoutView;
use crate::host::{sift_col_leaf_store, sift_col_numeric_scale};
use crate::table::col::api::SiftColDef;
use crate::table::col::dict::SiftColValueC;
use crate::table::common::pg_alloc_in;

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
fn is_uuid(att: &Attribute<'_>) -> Result<bool, SiftError> {
    Ok(att.length == UUID_LEN as i16 && base_type(att.typid)? == UUIDOID)
}
pub(super) struct Attribute<'a> {
    pub name: &'a core::ffi::CStr,
    pub form: &'a sift_pg_sys::pg::FormData_pg_attribute,
    pub dropped: bool,
    pub typid: u32,
    pub length: i16,
    pub byval: bool,
}
pub(super) fn attribute(desc: &sift_abi::PgTupleDesc, number: usize) -> Result<Attribute<'_>, SiftError> {
    if number == 0 || number > crate::table::f2::leaf_fast::natts(desc) {
        return Err(SiftError::invariant("attribute outside tuple descriptor"));
    }
    let attr = crate::table::f2::leaf_fast::tuple_attr(number as i64, desc)?;
    if attr.name.is_null() || attr.attr.is_null() {
        return Err(SiftError::invariant("missing tuple attribute"));
    }
    // SAFETY: the checked descriptor entry owns the attribute and its terminated name.
    let (form, name) = unsafe { (&*attr.attr.cast(), core::ffi::CStr::from_ptr(attr.name)) };
    Ok(Attribute {
        name,
        form,
        dropped: attr.dropped != 0,
        typid: attr.typid as u32,
        length: attr.length as i16,
        byval: attr.byval != 0,
    })
}
pub(crate) fn att_store_rs(
    att: &sift_pg_sys::pg::FormData_pg_attribute,
    base_typid: u32,
    attbyval: bool,
    attlen: i16,
) -> (u8, u8) {
    if base_typid == NUMERICOID {
        return sift_col_numeric_scale(att).map_or((SIFT_COLS_VAR, 0), |scale| (SIFT_COLS_INT, scale));
    }
    if base_typid == BPCHAROID || base_typid == UUIDOID {
        return (SIFT_COLS_STR, 0);
    }
    if let Some(store) = sift_col_leaf_store(base_typid) {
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
    fn image(&self, index: usize, attr: &Attribute<'_>) -> Result<&[u8], SiftError> {
        unsafe {
            let d = self.slices().0[index];
            let len = attr.length;
            if attr.byval {
                let bytes = d.to_ne_bytes();
                let n = (len.max(0) as usize).min(bytes.len());
                let dst = pg_alloc_in(ptr::null_mut(), bytes.len(), false)?;
                // SAFETY: the current row context retains the allocated image until the row is consumed.
                let image = opt_slice_mut(dst, n);
                image.copy_from_slice(&bytes[..n]);
                return Ok(image);
            }
            if len > 0 {
                // SAFETY: this non-null fixed-width datum belongs to the live row.
                return Ok(opt_slice(ptr::with_exposed_provenance(d), len as usize));
            }
            let det = crate::table::f2::pg::packed_value(d)?;
            // SAFETY: the packed image lives in the row context or the original datum.
            Ok(opt_slice(det.data.cast(), det.length))
        }
    }
}
#[derive(Clone, Copy)]
enum ColumnValues<'a> {
    Int(&'a [i64]),
    Float(&'a [f64]),
    Dict { codes: &'a [u32], offsets: &'a [u32], data: &'a [u8] },
    Bytes { offsets: &'a [u64], data: &'a [u8] },
}
pub(super) struct Decoded<'a> {
    store: c_int,
    n: u32,
    nulls: &'a [u64],
    overflow: &'a [u64],
    values: ColumnValues<'a>,
}
impl<'a> Decoded<'a> {
    /// # Safety
    /// The active arrays and payloads stay readable for the borrow. Each array covers the window,
    /// and each offset array includes the terminal payload length.
    #[inline]
    pub(super) fn borrow(vec: &'a SiftColVecC) -> Self {
        let n = vec.n as usize;
        let words = n.div_ceil(64);
        // SAFETY: the decoder owns the arrays and payloads for the whole borrow.
        unsafe {
            let values = match u8::try_from(vec.store).ok() {
                Some(SIFT_COLS_INT) => ColumnValues::Int(opt_slice(vec.i, n)),
                Some(SIFT_COLS_F4 | SIFT_COLS_F8) => ColumnValues::Float(opt_slice(vec.f, n)),
                Some(SIFT_COLS_STR) => {
                    let (offsets, data) = vec.dict.as_ref().map_or((&[][..], &[][..]), |dict| {
                        let offsets = opt_slice(dict.off, dict.n as usize + 1);
                        let len = offsets.last().copied().unwrap_or(0) as usize;
                        (offsets, opt_slice(dict.bytes.cast(), len))
                    });
                    ColumnValues::Dict { codes: opt_slice(vec.codes, n), offsets, data }
                }
                _ => {
                    let offsets = opt_slice(vec.voff, n + 1);
                    let len = offsets.last().copied().unwrap_or(0) as usize;
                    ColumnValues::Bytes { offsets, data: opt_slice(vec.vbytes.cast(), len) }
                }
            };
            Self {
                store: vec.store,
                n: vec.n,
                nulls: opt_slice(vec.nulls, words),
                overflow: opt_slice(vec.ovf, words),
                values,
            }
        }
    }
    pub(super) fn flags(&self, index: u32) -> Result<(bool, bool), SiftError> {
        if index >= self.n {
            return Err(SiftError::invariant("row outside decoded column"));
        }
        let set = |bits: &[u64]| bits.get(index as usize >> 6).is_some_and(|w| w & (1 << (index & 63)) != 0);
        Ok((set(self.nulls), set(self.overflow)))
    }
    pub(super) fn bytes(&self, i: usize) -> Result<&'a [u8], SiftError> {
        let ColumnValues::Bytes { offsets, data } = self.values else {
            return Err(SiftError::invariant("missing byte column"));
        };
        if i >= self.n as usize || offsets.is_empty() {
            return Err(SiftError::invariant("invalid byte row"));
        }
        data.get(offsets[i] as usize..offsets[i + 1] as usize)
            .ok_or_else(|| SiftError::invariant("invalid byte offsets"))
    }
    pub(super) fn datum(&self, ai: &Attribute<'_>, def: &SiftColDef, i: usize) -> Result<u64, SiftError> {
        if i >= self.n as usize || self.store != i32::from(def.store) {
            return Err(SiftError::invariant("decoded column does not match layout"));
        }
        let missing = || SiftError::invariant("missing decoded value");
        match self.values {
            ColumnValues::Int(values) => {
                let iv = *values.get(i).ok_or_else(missing)?;
                if def.col_type == SIFT_COLT_NUMERIC {
                    return sift_flip7_types_key_numeric(c_int::from(def.scale), iv).map(|d| d as u64);
                }
                Ok(sift_abi::datum::from_len(ai.length, iv) as u64)
            }
            ColumnValues::Float(values) => {
                let f = *values.get(i).ok_or_else(missing)?;
                Ok(if def.store == SIFT_COLS_F4 { sift_pg_base::pg::float4::datum(f) as u64 } else { f.to_bits() })
            }
            ColumnValues::Dict { codes, offsets, data } => {
                let code = *codes.get(i).ok_or_else(missing)? as usize;
                if code + 1 >= offsets.len() {
                    return Err(SiftError::invariant("invalid dictionary code"));
                }
                let bytes = data
                    .get(offsets[code] as usize..offsets[code + 1] as usize)
                    .ok_or_else(|| SiftError::invariant("invalid dictionary offsets"))?;
                if is_uuid(ai)? {
                    return image_datum_rs(ai.byval, ai.length, bytes);
                }
                let total = 4 + bytes.len();
                let t = pg_alloc_in(ptr::null_mut(), total, false)?;
                // SAFETY: the new allocation holds the varlena header and payload.
                let dst = unsafe { opt_slice_mut(t, total) };
                dst[..4].copy_from_slice(&((total as u32) << 2).to_ne_bytes());
                dst[4..].copy_from_slice(bytes);
                Ok(t as usize as u64)
            }
            ColumnValues::Bytes { .. } => image_datum_rs(ai.byval, ai.length, self.bytes(i)?),
        }
    }
}
pub(super) struct ShreddedRow<'a> {
    tid: CItemPointerData,
    schema: crate::abi::F1SchemaView<'a>,
    values: &'a mut [SiftColValueC],
    elements: &'a mut [Option<ptr::NonNull<SiftColValueC>>],
}
impl ShreddedRow<'_> {
    pub(super) fn as_c(&mut self) -> SiftColRowC {
        SiftColRowC {
            tid: self.tid,
            ncols: self.values.len() as c_int,
            val: self.values.as_mut_ptr(),
            elem: self.elements.as_mut_ptr().cast(),
        }
    }
    pub(super) fn column(&self, col: usize) -> &[SiftColValueC] {
        let parent = self.schema.cols()[col].parent;
        if parent < 0 {
            return core::slice::from_ref(&self.values[col]);
        }
        let count = &self.values[parent as usize];
        // SAFETY: shred_row populated each child from this same schema and parent in the row context.
        unsafe {
            opt_slice(
                self.elements[col].map_or(ptr::null(), |p| p.as_ptr().cast_const()),
                if count.isnull { 0 } else { count.v },
            )
        }
    }
}
pub(super) fn row_in_rs(
    lr: LayoutView<'_>,
    desc: &sift_abi::PgTupleDesc,
    tid: CItemPointerData,
    datums: RowDatums<'_>,
    each: impl FnOnce(&mut ShreddedRow<'_>) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let (values, isnull) = datums.slices();
        let sv = lr.schema;
        let schema = sv.raw();
        let nc = schema.ncols();
        let val_arr =
            pg_alloc_in(ptr::null_mut(), nc.max(1) * size_of::<SiftColValueC>(), true)?.cast::<SiftColValueC>();
        let elem_arr =
            pg_alloc_in(ptr::null_mut(), nc.max(1) * size_of::<Option<ptr::NonNull<SiftColValueC>>>(), true)?
                .cast::<Option<ptr::NonNull<SiftColValueC>>>();

        let na = lr.leaf.len() - 1;
        // SAFETY: the new allocation contains nc zeroed column values.
        let val_sl = opt_slice_mut(val_arr, nc);
        let (isnull_sl, values_sl) = (&isnull[..na], &values[..na]);
        let mut exc: Vec<u8> = Vec::new();
        for a in 1..=na {
            let leaf_i = lr.leaf[a];
            if leaf_i < 0 {
                continue;
            }
            let v = &mut val_sl[leaf_i as usize];
            if isnull_sl[a - 1] {
                v.isnull = true;
                continue;
            }
            let def = &sv.cols()[leaf_i as usize];
            let ai = super::datum_io::attribute(desc, a)?;
            let attlen = ai.length;
            let d = values_sl[a - 1] as u64;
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
                    let image = datums.image(a - 1, &ai)?;
                    v.v = image.as_ptr() as usize;
                    v.len = image.len() as u32;
                }
            }
            if !fits {
                let image = datums.image(a - 1, &ai)?;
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
        // SAFETY: the element table was allocated for the same nc columns as val_sl.
        let elements = opt_slice_mut(elem_arr, nc);
        let mut row = ShreddedRow { tid, schema: sv, values: val_sl, elements };
        if let Some(adapter) = lr.shred {
            crate::table::f2::pg::shred_row(
                ptr::from_ref(adapter).cast_mut(),
                values.as_ptr().cast::<u64>().cast_mut(),
                isnull.as_ptr().cast_mut(),
                ptr::from_mut(&mut row.as_c()).cast(),
                lr.first.as_ptr().cast_mut(),
            )?;
        }
        let exc_v = &mut row.values[lr.exc];
        if exc.is_empty() {
            exc_v.isnull = true;
        } else {
            let ep = pg_alloc_in(ptr::null_mut(), exc.len(), false)?;
            // SAFETY: `ep` was allocated for `exc.len()` writable bytes.
            opt_slice_mut(ep, exc.len()).copy_from_slice(&exc);
            exc_v.v = ep as usize;
            exc_v.len = exc.len() as u32;
        }
        each(&mut row)
    }
}

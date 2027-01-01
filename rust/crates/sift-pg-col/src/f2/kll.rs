pub use crate::abi::consts::SIFT_F2_KLL_DIRTY_PPM;
pub use crate::abi::consts::SIFT_KLL_K_DEFAULT;
pub use crate::abi::consts::SIFT_KLL_WHOLE_PART;
use crate::f2::gpu_chunk::SIFT_CELL_F8;
use crate::host::types::{CGranuleView, CPartDesc, CSecInput, CSiftPart};
use core::ffi::{CStr, c_char, c_int};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
pub use sift_col_api::kll::{CSiftF2KllCols, SIFT_F2_KLL_MAX_COLS};
use sift_col_api::kll::{add_values, present_values};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef, PgBox, PgSlice};
use sift_pg_core::kll_wire::sift_kll_sec_build;

use sift_pg_core::{
    kll::SiftKll, kll::SiftKllSecIn, kll::sift_kll_add, kll::sift_kll_free, kll::sift_kll_init_seeded,
    kll::sift_kll_merge_wire,
};
use sift_sketches::kll::{KllSpecCol, sec_check, sec_find};
/// Opaque to C. The column specification lives through the last update.
#[derive(Debug)]
pub struct CSiftF2KllBuild<'a> {
    cxt: McxtRef<'a>,
    cols: &'a CSiftF2KllCols,
    sketches: PgSlice<'a, SiftKll>,
}
impl CSiftF2KllBuild<'_> {
    pub fn columns(&self) -> &[u16] {
        &self.cols.col[..self.sketches.len()]
    }
}
impl Drop for CSiftF2KllBuild<'_> {
    fn drop(&mut self) {
        for sketch in self.sketches.iter_mut() {
            unsafe { sift_kll_free(sketch) };
        }
    }
}
/// Prefix of `SiftColIn` (fields used by `sift_f2_kll_add_col`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColInPrefix {
    pub kind: c_int,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
    pub hint: u8,
    pub key_leaf: bool,
    pub scale: u8,
}
const _: () = assert!(core::mem::size_of::<CSiftF2KllCols>() == 2052);

use crate::host::f2_store::{sift_r3_kll_damage_data, sift_r3_kll_resolve_index_col};
pub fn sift_f2_kll_type_ok(typid: u32) -> bool {
    matches!(
        typid,
        INT2OID | INT4OID | INT8OID | FLOAT4OID | FLOAT8OID | NUMERICOID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
    )
}
fn parse_kll_spec_cols(
    spec: Option<&CStr>,
    index: Option<&HostRel>,
    relation: Option<&sift_abi::handles::SiftColRel>,
) -> Result<CSiftF2KllCols, SiftError> {
    let opt = spec.and_then(|s| s.to_str().ok()).ok_or_else(|| {
        let value = spec.unwrap_or(c"").to_string_lossy();
        SiftError::invalid(format!("invalid sketches option \"{value}\": expected hll(...) or kll(...)"))
    })?;
    let cols = KllSpecCol::parse_spec(opt, false)
        .map_err(|e| SiftError::invalid(format!("invalid sketches option \"{opt}\": {e}")))?;
    let (flags, ks): (Vec<_>, Vec<_>) = cols.iter().map(|c| (c.is_kll, c.k)).unzip();
    crate::host::table::sift_rs_col_sketch_validate(&flags, &ks)?;
    let mut resolved = CSiftF2KllCols::default();
    if let Some(index) = index {
        for c in cols.into_iter().filter(|c| c.is_kll) {
            let (typid, leaf) = unsafe { sift_r3_kll_resolve_index_col(index, relation, c)? };
            if relation.is_some() {
                resolved.insert(leaf, c.k, typid);
            }
        }
    }
    Ok(resolved)
}
pub unsafe extern "C" fn sift_f2_kll_validate(value: *const c_char) {
    unsafe { pg_global::result(|| sift_rs_f2_kll_validate((!value.is_null()).then(|| CStr::from_ptr(value)))) };
}
pub fn sift_rs_f2_kll_validate(value: Option<&CStr>) -> Result<(), SiftError> {
    if value.is_some() {
        parse_kll_spec_cols(value, None, None)?;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_f2_kll_columns(
    index: *mut HostRel,
    r: *const sift_abi::handles::SiftColRel,
    sketches: *const c_char,
    out: *mut CSiftF2KllCols,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            let spec = (!sketches.is_null()).then(|| CStr::from_ptr(sketches));
            let cols = sift_rs_f2_kll_columns(&*index, r.as_ref(), spec)?;
            sift_pg_base::guard::write_opt(out, cols);
            Ok(())
        });
    }
}
pub fn sift_rs_f2_kll_columns(
    index: &HostRel,
    r: Option<&sift_abi::handles::SiftColRel>,
    sketches: Option<&CStr>,
) -> Result<CSiftF2KllCols, SiftError> {
    parse_kll_spec_cols(sketches, Some(index), r)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_begin<'a>(
    cxt: *mut HostMemCtx,
    cols: *const CSiftF2KllCols,
    part_gen: u64,
) -> *mut CSiftF2KllBuild<'a> {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = sift_rs_f2_kll_begin(McxtRef::from_raw(cxt), &*cols, part_gen)?.into_raw();
            Ok(())
        })
    }
}
pub fn sift_rs_f2_kll_begin<'a>(
    cxt: McxtRef<'a>,
    cols: &'a CSiftF2KllCols,
    part_gen: u64,
) -> Result<PgBox<'a, CSiftF2KllBuild<'a>>, SiftError> {
    let n = cols.n as usize;
    if n > cols.col.len() {
        return Err(SiftError::invariant("sift: invalid sketch column count"));
    }
    let mut build = cxt.boxed(CSiftF2KllBuild { cxt, cols, sketches: cxt.zeroed_slice(n)? })?;
    if !cols.initialize(&mut build.sketches, part_gen, |sk, k, seed| unsafe {
        sift_kll_init_seeded(sk, k, seed, cxt.as_ptr())
    }) {
        return Err(SiftError::invariant("sift: sketch parameter k out of range"));
    }
    Ok(build)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_add_col(
    b: *mut CSiftF2KllBuild<'_>,
    slot: c_int,
    c: *const CSiftColInPrefix,
    nrows: u32,
) {
    unsafe {
        let (br, col) = (&mut *b, &*c);
        let Some(sk) = br.sketches.get_mut(slot as usize) else {
            return;
        };
        let Some(&typid) = br.cols.typid.get(slot as usize) else {
            return;
        };
        let n = nrows as usize;
        let nulls = opt_slice(col.isnull, n);
        let float = col.kind as u32 == SIFT_CELL_F8;
        let data = if float { col.f.cast::<i64>() } else { col.i };
        let values = opt_slice(data.cast::<MaybeUninit<i64>>(), n);
        // SAFETY: the column producer initializes exactly the non-null rows.
        let present = present_values(values, nulls).map(|v| *v.as_ptr());
        add_values(present, float, typid, col.scale, |v| {
            sift_kll_add(sk, v);
        });
    }
}
pub unsafe fn sift_f2_kll_add_granule(
    build: &mut CSiftF2KllBuild<'_>,
    view: &CGranuleView,
    kinds: &[c_int],
    scales: &[u8],
) {
    unsafe {
        pg_global::result(|| {
            let nrows = usize::from((*view.hdr).nrows);
            let mut nulls = vec![false; nrows.max(1)];
            let mut values = vec![0i64; nrows.max(1)];
            for ((&col, sk), &typid) in build.cols.col.iter().zip(build.sketches.iter_mut()).zip(&build.cols.typid) {
                let idx = usize::from(col);
                let kind = kinds.get(idx).ok_or_else(|| SiftError::invariant("sift: invalid sketch column"))?;
                let float = *kind as u32 == SIFT_CELL_F8;
                if float {
                    crate::host::f2_part::sift_rs_granule_f8(
                        view,
                        col.into(),
                        values.as_mut_ptr().cast(),
                        nulls.as_mut_ptr(),
                    )?;
                } else {
                    crate::host::f2_part::sift_rs_granule_ints(
                        view,
                        col.into(),
                        values.as_mut_ptr(),
                        nulls.as_mut_ptr(),
                    )?;
                }
                let scale = scales.get(idx).copied().unwrap_or(0);
                let present = present_values(&values[..nrows], &nulls).copied();
                add_values(present, float, typid, scale, |v| {
                    sift_kll_add(sk, v);
                });
            }
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_add_section(
    b: *mut CSiftF2KllBuild<'_>,
    secs: *mut sift_abi::handles::SiftSecInput,
    nsec: *mut c_int,
) {
    unsafe {
        pg_global::result(|| {
            if let Some(sec) = sift_rs_f2_kll_add_section(&mut *b) {
                secs.cast::<CSecInput>().add(*nsec as usize).write(sec);
                *nsec += 1;
            }
            Ok(())
        });
    }
}
pub fn sift_rs_f2_kll_add_section(build: &mut CSiftF2KllBuild<'_>) -> Option<CSecInput> {
    let inputs: Vec<_> = build
        .cols
        .col
        .iter()
        .zip(build.sketches.iter_mut())
        .map(|(&col, sketch)| SiftKllSecIn { col, granule: SIFT_KLL_WHOLE_PART, sketch })
        .collect();
    let mut len = 0u32;
    let data = unsafe { sift_kll_sec_build(&inputs, build.cxt.as_ptr().as_ref(), &mut len) };
    (!data.is_null()).then(|| CSecInput { tag: 0x020C, data, len: u64::from(len), ..CSecInput::default() })
}
/// The current context must stay live until the returned section is dropped.
pub unsafe fn sift_rs_f2_kll_load<'a>(
    rel: &HostRel,
    part: &'a CSiftPart,
) -> Result<Option<PgSlice<'a, u8>>, SiftError> {
    if part.secdir().binary_search_by_key(&0x020C, |e| e.tag).is_err() {
        return Ok(None);
    }
    let part_gen = part.hdr().part_gen;
    let (len, out_ptr) = sift_pg_base::guard::host_out((0u64, ptr::null_mut()), |(len_out, ptr_out), err| unsafe {
        crate::host::f2_part::sift_r3_part_read_section(
            rel.as_ptr(),
            ptr::from_ref(part).cast(),
            0x020C,
            len_out,
            ptr_out,
            err,
        )
    })?;
    if let Ok(len) = u32::try_from(len) {
        // The section reader transfers a fresh palloc chunk.
        let section = unsafe { PgSlice::from_raw(ptr::slice_from_raw_parts_mut(out_ptr.cast(), len as usize)) };
        if section.as_deref().is_some_and(|bytes| sec_check(bytes).is_ok()) {
            return Ok(section);
        }
    }
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_r3_kll_damage_data(rel, part_gen, &mut eb) };
    Err(sift_pg_base::guard::err_from_buf(st, &eb))
}
pub unsafe fn sift_f2_kll_load<'a>(rel: &HostRel, part: &'a CSiftPart) -> Option<PgSlice<'a, u8>> {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), None, |section| {
            *section = sift_rs_f2_kll_load(rel, part)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_f2_kll_merge_col(section: &[u8], col: u16, dst: &mut SiftKll) -> bool {
    sec_find(section, col, SIFT_KLL_WHOLE_PART)
        .ok()
        .flatten()
        .is_some_and(|found| unsafe { sift_kll_merge_wire(Some(dst), found.blob) })
}
pub unsafe fn sift_rs_f2_kll_merge_part(
    build: &mut CSiftF2KllBuild<'_>,
    rel: &HostRel,
    part: &CSiftPart,
    desc: &CPartDesc,
) -> Result<bool, SiftError> {
    if desc._rest[..8] != [0; 8] {
        return Ok(false);
    }
    let Some(section) = (unsafe { sift_rs_f2_kll_load(rel, part)? }) else {
        return Ok(false);
    };
    let cols = &build.cols.col[..build.sketches.len()];
    if !cols.iter().all(|&col| matches!(sec_find(&section, col, SIFT_KLL_WHOLE_PART), Ok(Some(_)))) {
        return Ok(false);
    }
    for (&col, sk) in cols.iter().zip(build.sketches.iter_mut()) {
        if !unsafe { sift_f2_kll_merge_col(&section, col, sk) } {
            return Err(SiftError::invariant("sift: a quantile sketch checked is missing"));
        }
    }
    Ok(true)
}

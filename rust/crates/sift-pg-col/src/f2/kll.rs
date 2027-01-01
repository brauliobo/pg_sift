pub use crate::abi::consts::SIFT_F2_KLL_DIRTY_PPM;
pub use crate::abi::consts::SIFT_KLL_K_DEFAULT;
pub use crate::abi::consts::SIFT_KLL_WHOLE_PART;
use crate::f2::gpu_chunk::SIFT_CELL_F8;
use crate::host::types::{CGranuleView, CPartDesc, CSiftPart};
use core::ffi::{CStr, c_char, c_int};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
pub use sift_col_api::kll::{CSiftF2KllCols, SIFT_F2_KLL_MAX_COLS};
use sift_col_api::kll::{add_values, present_values};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgSlice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_core::kll_wire::sift_kll_sec_build;
use sift_pg_core::{c::sift_host_alloc, c::sift_host_free};
use sift_pg_core::{
    kll::SiftKll, kll::SiftKllSecIn, kll::SiftKllSpecCol, kll::sift_kll_add, kll::sift_kll_free,
    kll::sift_kll_init_seeded, kll::sift_kll_merge_wire,
};
use sift_sketches::kll::{sec_check, sec_find};
/// C-ABI mirror of `SiftF2KllBuild` in `src/col/f2/kll/kll.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2KllBuild {
    pub cxt: *mut HostMemCtx,
    pub n: c_int,
    pub col: *const u16,
    pub typid: *const u32,
    pub sk: *mut SiftKll,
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
const _: () = assert!(core::mem::size_of::<CSiftF2KllBuild>() == 40);
use crate::host::f2_store::{sift_r3_kll_damage_data, sift_r3_kll_parse_sketch_cols, sift_r3_kll_resolve_index_col};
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
    let mut cols =
        [SiftKllSpecCol { name: ptr::null(), len: 0, k: 0, kll: false, quoted: false }; 2 * SIFT_F2_KLL_MAX_COLS];
    let mut n = 0u32;
    let mut resolved = CSiftF2KllCols::default();
    unsafe { sift_r3_kll_parse_sketch_cols(spec.map_or(ptr::null(), CStr::as_ptr), cols.as_mut_ptr(), &mut n) }?;
    if let Some(index) = index {
        let r = relation.map_or(ptr::null(), ptr::from_ref);
        for c in cols.iter().take(n as usize).filter(|c| c.kll) {
            let (mut typid, mut leaf) = (0u32, 0);
            unsafe { sift_r3_kll_resolve_index_col(index.as_ptr(), r.cast(), c, &mut typid, &mut leaf) }?;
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
pub unsafe extern "C" fn sift_f2_kll_begin(
    cxt: *mut HostMemCtx,
    cols: *const CSiftF2KllCols,
    part_gen: u64,
) -> *mut CSiftF2KllBuild {
    unsafe { pg_global::result_out(ptr::null_mut(), |out| sift_rs_f2_kll_begin(cxt, cols, part_gen, out)) }
}
pub unsafe fn sift_rs_f2_kll_begin(
    cxt: *mut HostMemCtx,
    cols: *const CSiftF2KllCols,
    part_gen: u64,
    out: *mut *mut CSiftF2KllBuild,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let b_ptr = sift_host_alloc(cxt, ptr::null_mut(), core::mem::size_of::<CSiftF2KllBuild>(), 8, false, &mut eb)
            .cast::<CSiftF2KllBuild>();
        if b_ptr.is_null() {
            return Err(sift_pg_base::guard::err_from_buf(SiftStatus::from_u32(eb.status), &eb));
        }
        let c = &*cols;
        let count = c.n.max(1) as usize;
        let sk_ptr = sift_host_alloc(cxt, ptr::null_mut(), count * core::mem::size_of::<SiftKll>(), 8, false, &mut eb)
            .cast::<SiftKll>();
        if sk_ptr.is_null() {
            return Err(sift_pg_base::guard::err_from_buf(SiftStatus::from_u32(eb.status), &eb));
        }
        let slots = opt_slice_mut(sk_ptr.cast::<MaybeUninit<SiftKll>>(), c.n.max(0) as usize);
        if !c.initialize(slots, part_gen, |slot, k, seed| sift_kll_init_seeded(slot.as_mut_ptr(), k, seed, cxt)) {
            return Err(SiftError::invariant("sift: sketch parameter k out of range"));
        }
        b_ptr.write(CSiftF2KllBuild { cxt, n: c.n, col: c.col.as_ptr(), typid: c.typid.as_ptr(), sk: sk_ptr });
        out.write(b_ptr);
        Ok(())
    }
}
pub unsafe fn sift_f2_kll_free(b: *mut CSiftF2KllBuild) {
    if b.is_null() {
        return;
    }
    unsafe {
        let br = &*b;
        for sk in opt_slice_mut(br.sk, br.n.max(0) as usize) {
            sift_kll_free(sk);
        }
        sift_host_free(br.sk);
        sift_host_free(b);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_add_col(
    b: *mut CSiftF2KllBuild,
    slot: c_int,
    c: *const CSiftColInPrefix,
    nrows: u32,
) {
    unsafe {
        let (br, col) = (&*b, &*c);
        let count = br.n.max(0) as usize;
        let Some(&typid) = opt_slice(br.typid, count).get(slot as usize) else {
            return;
        };
        let Some(sk) = opt_slice_mut(br.sk, count).get_mut(slot as usize) else {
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
    b: *mut CSiftF2KllBuild,
    v: *const CGranuleView,
    kinds: *const c_int,
    scales: *const u8,
) {
    unsafe {
        pg_global::result(|| {
            let (build, view) = (&*b, &*v);
            let nrows = usize::from((*view.hdr).nrows);
            let count = build.n.max(0) as usize;
            let cols = opt_slice(build.col, count);
            let mut nulls = vec![false; nrows.max(1)];
            let mut values = vec![0i64; nrows.max(1)];
            let sketches = opt_slice_mut(build.sk, count);
            let types = opt_slice(build.typid, count);
            for ((&col, sk), &typid) in cols.iter().zip(sketches).zip(types) {
                let idx = usize::from(col);
                let float = *kinds.add(idx) as u32 == SIFT_CELL_F8;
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
                let scale = if scales.is_null() { 0 } else { *scales.add(idx) };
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
    b: *mut CSiftF2KllBuild,
    secs: *mut sift_abi::handles::SiftSecInput,
    nsec: *mut c_int,
) {
    unsafe {
        pg_global::result(|| sift_rs_f2_kll_add_section(b, secs, nsec));
    }
}
pub unsafe fn sift_rs_f2_kll_add_section(
    b: *mut CSiftF2KllBuild,
    secs: *mut sift_abi::handles::SiftSecInput,
    nsec: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let br = &*b;
        let n = br.n.max(0) as usize;
        let inputs: Vec<_> = opt_slice(br.col, n)
            .iter()
            .zip(opt_slice_mut(br.sk, n))
            .map(|(&col, sketch)| SiftKllSecIn { col, granule: SIFT_KLL_WHOLE_PART, sketch })
            .collect();
        let mut len = 0u32;
        let sec = sift_kll_sec_build(&inputs, inputs.len() as u32, br.cxt, &mut len);
        if !sec.is_null() {
            crate::host::f2_part::sift_part_add_section(secs.cast(), nsec, 0x020C, 0, sec, u64::from(len), false);
        }
        Ok(())
    }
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
    let st = unsafe { sift_r3_kll_damage_data(rel.as_ptr(), part_gen, &mut eb) };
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
        .is_some_and(|found| unsafe { sift_kll_merge_wire(dst, found.blob.as_ptr(), found.blob.len() as u32) })
}
pub unsafe fn sift_rs_f2_kll_merge_part(
    build: &mut CSiftF2KllBuild,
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
    let n = build.n.max(0) as usize;
    let cols = unsafe { opt_slice(build.col, n) };
    if !cols.iter().all(|&col| matches!(sec_find(&section, col, SIFT_KLL_WHOLE_PART), Ok(Some(_)))) {
        return Ok(false);
    }
    for (&col, sk) in cols.iter().zip(unsafe { opt_slice_mut(build.sk, n) }) {
        if !unsafe { sift_f2_kll_merge_col(&section, col, sk) } {
            return Err(SiftError::invariant("sift: a quantile sketch checked is missing"));
        }
    }
    Ok(true)
}

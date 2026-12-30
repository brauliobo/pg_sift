pub use crate::abi::consts::SIFT_F2_KLL_DIRTY_PPM;
pub use crate::abi::consts::SIFT_KLL_K_DEFAULT;
pub use crate::abi::consts::SIFT_KLL_WHOLE_PART;
use crate::f2::gpu_chunk::SIFT_CELL_F8;
use crate::host::types::{CGranuleView, CPartDesc, CSiftPart};
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID,
    TIMESTAMPTZOID,
};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
pub use sift_col_api::kll::{CSiftF2KllCols, SIFT_F2_KLL_MAX_COLS};
use sift_col_api::kll::{add_values, present_values};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_core::kll_wire::{sift_kll_sec_build, sift_kll_sec_check, sift_kll_sec_find};
use sift_pg_core::{c::sift_host_alloc, c::sift_host_free};
use sift_pg_core::{
    kll::SiftKll, kll::SiftKllSecIn, kll::SiftKllSpecCol, kll::sift_kll_add, kll::sift_kll_free,
    kll::sift_kll_init_seeded, kll::sift_kll_merge_wire,
};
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
/// C-ABI mirror of `SiftF2KllSec` in `src/col/f2/kll/kll.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2KllSec {
    pub data: *mut u8,
    pub len: u32,
}
sift_pg_base::from_zeros!(CSiftF2KllSec);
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
const _: () = assert!(core::mem::size_of::<CSiftF2KllSec>() == 16);
unsafe fn sift_r3_kll_part_read_section(
    rel: *mut HostRel,
    part: *const CSiftPart,
) -> Result<(*mut u8, u64, u64), SiftError> {
    unsafe {
        let part_gen = (&*part).hdr.part_gen;
        let (len, out_ptr) =
            sift_pg_base::guard::host_out((0u64, ptr::null_mut()), |(len_out, ptr_out), err| {
                crate::host::f2_part::sift_r3_part_read_section(
                    rel,
                    part.cast(),
                    0x020C,
                    len_out,
                    ptr_out,
                    err,
                )
            })?;
        Ok((out_ptr.cast(), len, part_gen))
    }
}
use crate::host::f2_store::{
    sift_r3_kll_damage_data, sift_r3_kll_parse_sketch_cols, sift_r3_kll_resolve_index_col,
};
pub fn sift_f2_kll_type_ok(typid: u32) -> bool {
    matches!(
        typid,
        INT2OID
            | INT4OID
            | INT8OID
            | FLOAT4OID
            | FLOAT8OID
            | NUMERICOID
            | DATEOID
            | TIMESTAMPOID
            | TIMESTAMPTZOID
    )
}
unsafe fn parse_kll_spec_cols(
    spec: *const c_char,
) -> Result<([SiftKllSpecCol; 2 * SIFT_F2_KLL_MAX_COLS], u32), SiftError> {
    let mut cols = [SiftKllSpecCol {
        name: ptr::null(),
        len: 0,
        k: 0,
        kll: false,
        quoted: false,
    }; 2 * SIFT_F2_KLL_MAX_COLS];
    let mut n = 0u32;
    unsafe { sift_r3_kll_parse_sketch_cols(spec, cols.as_mut_ptr(), &mut n) }?;
    Ok((cols, n))
}
pub unsafe extern "C" fn sift_f2_kll_validate(value: *const c_char) {
    unsafe { pg_global::result(|| sift_rs_f2_kll_validate(value)) };
}
pub unsafe fn sift_rs_f2_kll_validate(value: *const c_char) -> Result<(), SiftError> {
    if !value.is_null() {
        unsafe { parse_kll_spec_cols(value) }?;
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
            sift_rs_f2_kll_columns(index, r.cast(), sketches, out)
        });
    }
}
pub unsafe fn sift_rs_f2_kll_columns(
    index: *mut HostRel,
    r: *const c_void,
    sketches: *const c_char,
    out: *mut CSiftF2KllCols,
) -> Result<(), SiftError> {
    unsafe {
        let (cols, n) = parse_kll_spec_cols(sketches)?;
        let mut resolved = CSiftF2KllCols::default();
        for c in cols.iter().take(n as usize).filter(|c| c.kll) {
            let (mut typid, mut leaf) = (0u32, 0);
            sift_r3_kll_resolve_index_col(index, r, c, &mut typid, &mut leaf)?;
            if !r.is_null() && !out.is_null() {
                resolved.insert(leaf, c.k, typid);
            }
        }
        if !out.is_null() {
            out.write(resolved);
        }
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_begin(
    cxt: *mut HostMemCtx,
    cols: *const CSiftF2KllCols,
    part_gen: u64,
) -> *mut CSiftF2KllBuild {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            sift_rs_f2_kll_begin(cxt, cols, part_gen, out)
        })
    }
}
pub unsafe fn sift_rs_f2_kll_begin(
    cxt: *mut HostMemCtx,
    cols: *const CSiftF2KllCols,
    part_gen: u64,
    out: *mut *mut CSiftF2KllBuild,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let b_ptr = sift_host_alloc(
            cxt,
            ptr::null_mut(),
            core::mem::size_of::<CSiftF2KllBuild>(),
            8,
            false,
            &mut eb,
        )
        .cast::<CSiftF2KllBuild>();
        if b_ptr.is_null() {
            return Err(SiftError::from_err_buf(
                SiftStatus::from_u32(eb.status),
                &eb,
            ));
        }
        let c = &*cols;
        let count = c.n.max(1) as usize;
        let sk_ptr = sift_host_alloc(
            cxt,
            ptr::null_mut(),
            count * core::mem::size_of::<SiftKll>(),
            8,
            false,
            &mut eb,
        )
        .cast::<SiftKll>();
        if sk_ptr.is_null() {
            return Err(SiftError::from_err_buf(
                SiftStatus::from_u32(eb.status),
                &eb,
            ));
        }
        let slots = opt_slice_mut(sk_ptr.cast::<MaybeUninit<SiftKll>>(), c.n.max(0) as usize);
        if !c.initialize(slots, part_gen, |slot, k, seed| {
            sift_kll_init_seeded(slot.as_mut_ptr(), k, seed, cxt)
        }) {
            return Err(SiftError::invariant(
                "sift: sketch parameter k out of range",
            ));
        }
        b_ptr.write(CSiftF2KllBuild {
            cxt,
            n: c.n,
            col: c.col.as_ptr(),
            typid: c.typid.as_ptr(),
            sk: sk_ptr,
        });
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
                let scale = if scales.is_null() {
                    0
                } else {
                    *scales.add(idx)
                };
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
            .map(|(&col, sketch)| SiftKllSecIn {
                col,
                granule: SIFT_KLL_WHOLE_PART,
                sketch,
            })
            .collect();
        let mut len = 0u32;
        let sec = sift_kll_sec_build(&inputs, inputs.len() as u32, br.cxt, &mut len);
        if !sec.is_null() {
            crate::host::f2_part::sift_part_add_section(
                secs.cast(),
                nsec,
                0x020C,
                0,
                sec,
                u64::from(len),
                false,
            );
        }
        Ok(())
    }
}
unsafe fn load_section(
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
) -> Result<Option<CSiftF2KllSec>, SiftError> {
    unsafe {
        if crate::host::f2_part::sift_part_section(part.cast(), 0x020C).is_null() {
            return Ok(None);
        }
        let (data, len, part_gen) = sift_r3_kll_part_read_section(rel, part.cast())?;
        if len > u64::from(u32::MAX) || !sift_kll_sec_check(data, len as u32) {
            let mut eb = SiftErrBuf::default();
            let st = sift_r3_kll_damage_data(rel, part_gen, &mut eb);
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(Some(CSiftF2KllSec {
            data,
            len: len as u32,
        }))
    }
}
pub unsafe fn sift_f2_kll_load(
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    out: *mut CSiftF2KllSec,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, false, |found| {
            sift_rs_f2_kll_load(rel, part.cast(), out, found)
        })
    }
}
pub unsafe fn sift_rs_f2_kll_load(
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    out: *mut CSiftF2KllSec,
    found_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let section = load_section(rel, part)?;
        if let Some(sec) = section {
            out.write(sec);
        }
        found_out.write(section.is_some());
        Ok(())
    }
}
pub unsafe fn sift_f2_kll_merge_col(
    sec: *const CSiftF2KllSec,
    col: u16,
    dst: *mut SiftKll,
) -> bool {
    let (mut blob, mut len, mut n) = (ptr::null(), 0u32, 0u64);
    unsafe {
        sift_kll_sec_find(
            (*sec).data,
            (*sec).len,
            col,
            SIFT_KLL_WHOLE_PART,
            &mut blob,
            &mut len,
            &mut n,
        ) && sift_kll_merge_wire(dst, blob, len)
    }
}
pub unsafe fn sift_rs_f2_kll_merge_part(
    b: *mut CSiftF2KllBuild,
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    desc: *const CPartDesc,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let has_dead = {
            let r = &(*desc)._rest;
            u64::from_ne_bytes([r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7]]) != 0
        };
        if has_dead {
            *ok_out = false;
            return Ok(());
        }
        let Some(sec) = load_section(rel, part)? else {
            *ok_out = false;
            return Ok(());
        };
        let br = &*b;
        let n = br.n.max(0) as usize;
        let cols = opt_slice(br.col, n);
        let ok = cols.iter().all(|&col| {
            let (mut blob, mut len, mut cnt) = (ptr::null(), 0u32, 0u64);
            sift_kll_sec_find(
                sec.data,
                sec.len,
                col,
                SIFT_KLL_WHOLE_PART,
                &mut blob,
                &mut len,
                &mut cnt,
            )
        });
        let merged = !ok
            || cols
                .iter()
                .zip(opt_slice_mut(br.sk, n))
                .all(|(&col, sk)| sift_f2_kll_merge_col(&sec, col, sk));
        if !sec.data.is_null() {
            sift_host_free(sec.data);
        }
        if !merged {
            return Err(SiftError::invariant(
                "sift: a quantile sketch checked is missing",
            ));
        }
        *ok_out = ok;
        Ok(())
    }
}

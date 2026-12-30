use crate::f2::gpu_chunk::SIFT_CELL_F8;
use crate::host::types::{CGranuleView, CPartDesc, CSiftPart};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID,
    TIMESTAMPTZOID,
};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_core::kll_wire::{sift_kll_sec_build, sift_kll_sec_check, sift_kll_sec_find};
use sift_pg_core::{c::sift_host_alloc, c::sift_host_free};
use sift_pg_core::{
    kll::SiftKll, kll::SiftKllSecIn, kll::SiftKllSpecCol, kll::sift_kll_add, kll::sift_kll_free,
    kll::sift_kll_init_seeded, kll::sift_kll_merge_wire,
};
pub const SIFT_F2_KLL_MAX_COLS: usize = 256;
pub use crate::abi::consts::SIFT_F2_KLL_DIRTY_PPM;
pub use crate::abi::consts::SIFT_KLL_K_DEFAULT;
pub use crate::abi::consts::SIFT_KLL_WHOLE_PART;
/// C-ABI mirror of `SiftF2KllCols` in `src/col/f2/kll/kll.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2KllCols {
    pub n: c_int,
    pub col: [u16; SIFT_F2_KLL_MAX_COLS],
    pub k: [u16; SIFT_F2_KLL_MAX_COLS],
    pub typid: [u32; SIFT_F2_KLL_MAX_COLS],
}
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
unsafe fn sift_r3_kll_granule_read_col(
    v: *const CGranuleView,
    col: c_int,
    is_f8: bool,
    values: *mut c_void,
    isnull: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        if is_f8 {
            crate::host::f2_part::sift_rs_granule_f8(v, col, values.cast(), isnull)
        } else {
            crate::host::f2_part::sift_rs_granule_ints(v, col, values.cast(), isnull)
        }
    }
}
unsafe fn sift_r3_kll_part_add_section(
    secs: *mut c_void,
    nsec: *mut c_int,
    sec: *mut u8,
    len: u32,
) {
    unsafe {
        crate::host::f2_part::sift_part_add_section(
            secs.cast(),
            nsec,
            0x020C,
            0,
            sec.cast(),
            u64::from(len),
            false,
        );
    }
}
unsafe fn sift_r3_kll_part_has_section(part: *const sift_abi::handles::SiftPart) -> bool {
    unsafe { !crate::host::f2_part::sift_part_section(part.cast(), 0x020C).is_null() }
}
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
fn parse_kll_spec_cols(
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
pub fn sift_rs_f2_kll_validate(value: *const c_char) -> Result<(), SiftError> {
    if !value.is_null() {
        let _ = parse_kll_spec_cols(value)?;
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
        if let Some(o) = sift_pg_base::view::opt_mut(out) {
            o.n = 0;
        }
        for c in cols.iter().take(n as usize) {
            if !c.kll {
                continue;
            }
            let (mut typid, mut leaf) = (0u32, 0);
            sift_r3_kll_resolve_index_col(index, r, c, &mut typid, &mut leaf)?;
            if r.is_null() || out.is_null() {
                continue;
            }
            let o = &mut *out;
            let mut at = o.n as usize;
            o.n += 1;
            while at > 0 && c_int::from(o.col[at - 1]) > leaf {
                o.col[at] = o.col[at - 1];
                o.k[at] = o.k[at - 1];
                o.typid[at] = o.typid[at - 1];
                at -= 1;
            }
            o.col[at] = leaf as u16;
            o.k[at] = c.k;
            o.typid[at] = typid;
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
        *b_ptr = CSiftF2KllBuild {
            cxt,
            n: c.n,
            col: c.col.as_ptr(),
            typid: c.typid.as_ptr(),
            sk: sk_ptr,
        };
        let sk_slice = sift_pg_base::guard::opt_slice_mut(sk_ptr, c.n.max(0) as usize);
        for (i, sk) in sk_slice.iter_mut().enumerate() {
            let seed = part_gen
                .wrapping_mul(1_000_003)
                .wrapping_add(u64::from(c.col[i]));
            if !sift_kll_init_seeded(sk, c.k[i], seed, cxt) {
                return Err(SiftError::invariant(
                    "sift: sketch parameter k out of range",
                ));
            }
        }
        *out = b_ptr;
        Ok(())
    }
}
pub unsafe fn sift_f2_kll_free(b: *mut CSiftF2KllBuild) {
    if b.is_null() {
        return;
    }
    unsafe {
        let br = &*b;
        for sk in sift_pg_base::guard::opt_slice_mut(br.sk, br.n.max(0) as usize) {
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
        let su = slot as usize;
        let Some(&typid) = opt_slice(br.typid, su + 1).get(su) else {
            return;
        };
        let Some(sk) = sift_pg_base::guard::opt_slice_mut(br.sk, su + 1).get_mut(su) else {
            return;
        };
        let mut div = 1.0f64;
        for _ in 0..col.scale {
            div *= 10.0;
        }
        let n = nrows as usize;
        let isnulls = opt_slice(col.isnull, n);
        let f_vals = if col.kind as u32 == SIFT_CELL_F8 {
            opt_slice(col.f, n)
        } else {
            &[]
        };
        let i_vals = if col.kind as u32 != SIFT_CELL_F8 {
            opt_slice(col.i, n)
        } else {
            &[]
        };
        for r in 0..n {
            if isnulls.get(r).copied().unwrap_or(false) {
                continue;
            }
            let v = if col.kind as u32 == SIFT_CELL_F8 {
                let Some(&fv) = f_vals.get(r) else {
                    continue;
                };
                fv
            } else {
                let Some(&iv) = i_vals.get(r) else {
                    continue;
                };
                if typid == DATEOID {
                    let d = iv as i32;
                    if d == i32::MIN || d == i32::MAX {
                        continue;
                    }
                } else if (typid == TIMESTAMPOID || typid == TIMESTAMPTZOID)
                    && (iv == i64::MIN || iv == i64::MAX)
                {
                    continue;
                }
                (iv as f64) / div
            };
            if v.is_finite() {
                sift_kll_add(sk, v);
            }
        }
    }
}
pub unsafe fn sift_f2_kll_add_granule(
    b: *mut CSiftF2KllBuild,
    v: *const CGranuleView,
    kinds: *const c_int,
    scales: *const u8,
) {
    unsafe {
        pg_global::result(|| sift_rs_f2_kll_add_granule(b, v, kinds, scales));
    }
}
pub unsafe fn sift_rs_f2_kll_add_granule(
    b: *mut CSiftF2KllBuild,
    v: *const CGranuleView,
    kinds: *const c_int,
    scales: *const u8,
) -> Result<(), SiftError> {
    unsafe {
        let nrows = usize::from((*(*v).hdr).nrows);
        let mut isnull = vec![false; nrows.max(1)];
        let mut values = vec![0u64; nrows.max(1)];
        let n = (*b).n.max(0) as usize;
        for slot in 0..n {
            let col = usize::from(*(*b).col.add(slot));
            let kind = *kinds.add(col);
            let scale = if scales.is_null() {
                0
            } else {
                *scales.add(col)
            };
            sift_r3_kll_granule_read_col(
                v,
                col as i32,
                kind as u32 == SIFT_CELL_F8,
                values.as_mut_ptr().cast(),
                isnull.as_mut_ptr(),
            )?;
            let cin = CSiftColInPrefix {
                kind,
                i: values.as_ptr().cast::<i64>(),
                f: values.as_ptr().cast::<f64>(),
                s: ptr::null(),
                slen: ptr::null(),
                isnull: isnull.as_ptr(),
                tag: ptr::null(),
                hint: 0,
                key_leaf: false,
                scale,
            };
            sift_f2_kll_add_col(b, slot as i32, &cin, nrows as u32);
        }
        Ok(())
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
        let mut inputs = Vec::with_capacity(n.max(1));
        for i in 0..n {
            inputs.push(SiftKllSecIn {
                col: *br.col.add(i),
                granule: SIFT_KLL_WHOLE_PART,
                sketch: br.sk.add(i),
            });
        }
        let mut len = 0u32;
        let sec = sift_kll_sec_build(
            opt_slice(inputs.as_ptr(), (n as u32) as usize),
            n as u32,
            br.cxt,
            &mut len,
        );
        if !sec.is_null() {
            sift_r3_kll_part_add_section(secs.cast(), nsec, sec, len);
        }
        Ok(())
    }
}
pub unsafe fn kll_load_impl(
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    out: *mut CSiftF2KllSec,
) -> Result<bool, SiftError> {
    unsafe {
        if !sift_r3_kll_part_has_section(part) {
            return Ok(false);
        }
        let mut eb = SiftErrBuf::default();
        let (data, len, part_gen) = sift_r3_kll_part_read_section(rel, part.cast())?;
        (*out).data = data;
        (*out).len = len as u32;
        if len > u64::from(u32::MAX) || !sift_kll_sec_check(data, len as u32) {
            let st = sift_r3_kll_damage_data(rel, part_gen, &mut eb);
            return Err(SiftError::from_err_buf(st, &eb));
        }
        Ok(true)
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
        let found = kll_load_impl(rel, part, out)?;
        *found_out = found;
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
        let mut sec = CSiftF2KllSec {
            data: ptr::null_mut(),
            len: 0,
        };
        let has_dead = {
            let r = &(*desc)._rest;
            u64::from_ne_bytes([r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7]]) != 0
        };
        let loaded = if !has_dead {
            kll_load_impl(rel, part, &mut sec)?
        } else {
            false
        };
        let (mut ok, br) = (loaded, &*b);
        let n = br.n.max(0) as usize;
        if ok {
            let cols = opt_slice(br.col, n);
            for &col in cols {
                let (mut blob, mut len, mut cnt) = (ptr::null(), 0u32, 0u64);
                if !sift_kll_sec_find(
                    sec.data,
                    sec.len,
                    col,
                    SIFT_KLL_WHOLE_PART,
                    &mut blob,
                    &mut len,
                    &mut cnt,
                ) {
                    ok = false;
                    break;
                }
            }
            if ok {
                for (i, &col) in cols.iter().enumerate() {
                    if !sift_f2_kll_merge_col(&sec, col, br.sk.add(i)) {
                        if !sec.data.is_null() {
                            sift_host_free(sec.data);
                        }
                        return Err(SiftError::invariant(
                            "sift: a quantile sketch checked is missing",
                        ));
                    }
                }
            }
        }
        if loaded && !sec.data.is_null() {
            sift_host_free(sec.data);
        }
        *ok_out = ok;
        Ok(())
    }
}

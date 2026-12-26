//! Live C-ABI cutover for `src/col/f2/kll/kll.c` (`sift_f2_kll_*`).
//!
//! All sketch type validation, column sorting, seeded sketch lifecycle,
//! column/granule value feeding, section assembly, section verification, and
//! part-level sketch merging live in Rust, backed by `sift_ffi::{kll,kll_wire}`
//! and `sift-sketches`.

use crate::guard::host_try;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::col::f2::gpu_chunk::SIFT_CELL_F8;
use crate::f2d_storage_ffi::abi::CPartDesc;
use crate::f2d_storage_ffi::granule_abi::CGranuleView;
use crate::ffi_guard;
use crate::kll::{
    SiftKll, SiftKllSecIn, SiftKllSpecCol, sift_kll_add, sift_kll_free, sift_kll_init_seeded,
    sift_kll_merge_wire,
};
use crate::kll_wire::{sift_kll_sec_build, sift_kll_sec_check, sift_kll_sec_find};

pub const SIFT_F2_KLL_MAX_COLS: usize = 256;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_F2_KLL_DIRTY_PPM;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_KLL_K_DEFAULT;
#[allow(unused_imports)]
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust calls to `sift_rs_granule_f8` / `sift_rs_granule_ints`.
    unsafe {
        if is_f8 {
            crate::f2d_storage_ffi::granule_core_ffi::sift_rs_granule_f8(
                v,
                col,
                values.cast(),
                isnull,
                err,
            )
        } else {
            crate::f2d_storage_ffi::granule_core_ffi::sift_rs_granule_ints(
                v,
                col,
                values.cast(),
                isnull,
                err,
            )
        }
    }
}

unsafe fn sift_r3_kll_part_add_section(
    secs: *mut c_void,
    nsec: *mut c_int,
    sec: *mut u8,
    len: u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // `SEC_KLL = 0x020C`.
    // SAFETY: direct Rust call to `sift_part_add_section`.
    unsafe {
        crate::r3_f2_gp_ffi::granule_part_ffi::sift_part_add_section(
            secs.cast(),
            nsec,
            0x020C,
            0,
            sec.cast(),
            u64::from(len),
            false,
        );
    }
    SiftStatus::Ok
}

unsafe fn sift_r3_kll_part_has_section(part: *const c_void) -> bool {
    // `SEC_KLL = 0x020C`.
    // SAFETY: direct Rust call to `sift_part_section`.
    unsafe { !crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section(part, 0x020C).is_null() }
}

unsafe fn sift_r3_kll_part_read_section(
    rel: *mut c_void,
    part: *const c_void,
    data_out: *mut *mut u8,
    len_out: *mut u64,
    part_gen_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `part` is a valid `CSiftPart`; `SEC_KLL = 0x020C`.
    unsafe {
        *data_out = ptr::null_mut();
        *len_out = 0;
        *part_gen_out = (*part.cast::<crate::f2d_storage_ffi::abi_structs::CSiftPart>())
            .hdr
            .part_gen;
        let mut out_ptr = ptr::null_mut();
        let st = crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_section(
            rel,
            part,
            0x020C,
            len_out,
            &mut out_ptr,
            err,
        );
        *data_out = out_ptr.cast();
        st
    }
}

use crate::f2d_storage_ffi::stor_pg::{
    sift_r3_kll_damage_data, sift_r3_kll_parse_sketch_cols, sift_r3_kll_resolve_index_col,
};

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_kll_type_ok(typid: u32) -> bool {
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

/// # Safety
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
    crate::guard::host_try(|eb| {
        // SAFETY: parses sketch column specification under `SIFT_HOST_TRY`.
        unsafe { sift_r3_kll_parse_sketch_cols(spec, cols.as_mut_ptr(), &mut n, eb) }
    })?;
    Ok((cols, n))
}

/// Direct C-ABI entrypoint replacing `sift_f2_kll_validate`.
///
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_kll_validate`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_validate(value: *const c_char) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| sift_rs_f2_kll_validate(value, eb))
    };
}

/// # Safety
/// `value` is null or a valid NUL-terminated C string; `err` writable.
pub(crate) unsafe fn sift_rs_f2_kll_validate(
    value: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if !value.is_null() {
            let _ = parse_kll_spec_cols(value)?;
        }
        Ok(())
    })
}

/// Direct C-ABI entrypoint replacing `sift_f2_kll_columns`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_kll_columns`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_columns(
    index: *mut c_void,
    r: *const c_void,
    sketches: *const c_char,
    out: *mut CSiftF2KllCols,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(index, |eb| {
            sift_rs_f2_kll_columns(index, r, sketches, out, eb)
        });
    }
}

/// # Safety
/// `index` valid; `r` null or valid; `sketches` valid C string; `out` null or writable; `err` writable.
pub(crate) unsafe fn sift_rs_f2_kll_columns(
    index: *mut c_void,
    r: *const c_void,
    sketches: *const c_char,
    out: *mut CSiftF2KllCols,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (cols, n) = parse_kll_spec_cols(sketches)?;
        if !out.is_null() {
            // SAFETY: `out` is writable.
            unsafe { (*out).n = 0 };
        }
        for c in cols.iter().take(n as usize) {
            if !c.kll {
                continue;
            }
            let mut typid = 0u32;
            let mut leaf = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: checks attribute existence, type, numeric sketchability, and leaf index.
                unsafe { sift_r3_kll_resolve_index_col(index, r, c, &mut typid, &mut leaf, eb) }
            })?;
            if r.is_null() || out.is_null() {
                continue;
            }
            // SAFETY: `out` is writable and insertion-sorts by ascending leaf index.
            unsafe {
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
        }
        Ok(())
    })
}

/// Direct C-ABI entrypoint replacing `sift_f2_kll_begin`.
///
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_kll_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_begin(
    cxt: *mut HostMemCtx,
    cols: *const CSiftF2KllCols,
    part_gen: u64,
) -> *mut CSiftF2KllBuild {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_f2_kll_begin(cxt, cols, part_gen, out, eb)
        })
    }
}

/// # Safety
/// `cxt` valid `MemoryContext`; `cols` valid; `out` and `err` writable.
pub(crate) unsafe fn sift_rs_f2_kll_begin(
    cxt: *mut HostMemCtx,
    cols: *const CSiftF2KllCols,
    part_gen: u64,
    out: *mut *mut CSiftF2KllBuild,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: allocates `SiftF2KllBuild` and `SiftKll` array in `cxt`.
        let b_ptr = unsafe {
            sift_host_alloc(
                cxt,
                ptr::null_mut(),
                core::mem::size_of::<CSiftF2KllBuild>(),
                8,
                false,
                &mut eb,
            )
        }
        .cast::<CSiftF2KllBuild>();
        if b_ptr.is_null() {
            return Err(SiftError::from_err_buf(
                SiftStatus::from_u32(eb.status),
                &eb,
            ));
        }
        // SAFETY: caller guarantees valid `cols`.
        let c = unsafe { &*cols };
        let count = c.n.max(1) as usize;
        // SAFETY: allocates `count` `SiftKll` structs in `cxt`.
        let sk_ptr = unsafe {
            sift_host_alloc(
                cxt,
                ptr::null_mut(),
                count * core::mem::size_of::<SiftKll>(),
                8,
                false,
                &mut eb,
            )
        }
        .cast::<SiftKll>();
        if sk_ptr.is_null() {
            return Err(SiftError::from_err_buf(
                SiftStatus::from_u32(eb.status),
                &eb,
            ));
        }
        // SAFETY: initializes `b_ptr` and seeds each sketch deterministically.
        unsafe {
            *b_ptr = CSiftF2KllBuild {
                cxt,
                n: c.n,
                col: c.col.as_ptr(),
                typid: c.typid.as_ptr(),
                sk: sk_ptr,
            };
            for i in 0..c.n.max(0) as usize {
                let seed = part_gen
                    .wrapping_mul(1_000_003)
                    .wrapping_add(u64::from(c.col[i]));
                if !sift_kll_init_seeded(sk_ptr.add(i), c.k[i], seed, cxt) {
                    return Err(SiftError::Invariant {
                        msg: "sift: sketch parameter k out of range".to_owned(),
                    });
                }
            }
            *out = b_ptr;
        }
        Ok(())
    })
}

/// # Safety
/// `b` must be a valid `SiftF2KllBuild` created by `sift_f2_kll_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_free(b: *mut CSiftF2KllBuild) {
    if b.is_null() {
        return;
    }
    // SAFETY: frees each sketch and the build allocations.
    unsafe {
        let br = &*b;
        for i in 0..br.n.max(0) as usize {
            sift_kll_free(br.sk.add(i));
        }
        sift_host_free(br.sk.cast());
        sift_host_free(b.cast());
    }
}

/// # Safety
/// `b` and `c` must be valid pointers for `nrows` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_add_col(
    b: *mut CSiftF2KllBuild,
    slot: c_int,
    c: *const CSiftColInPrefix,
    nrows: u32,
) {
    // SAFETY: caller guarantees valid `b`, `slot < b.n`, and `c` arrays of `nrows`.
    unsafe {
        let br = &*b;
        let col = &*c;
        let typid = *br.typid.add(slot as usize);
        let sk = br.sk.add(slot as usize);
        let mut div = 1.0f64;
        for _ in 0..col.scale {
            div *= 10.0;
        }
        for r in 0..nrows as usize {
            if !col.isnull.is_null() && *col.isnull.add(r) {
                continue;
            }
            let v = if col.kind as u32 == SIFT_CELL_F8 {
                *col.f.add(r)
            } else {
                let iv = *col.i.add(r);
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

/// Direct C-ABI entrypoint replacing `sift_f2_kll_add_granule`.
///
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_kll_add_granule`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_add_granule(
    b: *mut CSiftF2KllBuild,
    v: *const CGranuleView,
    kinds: *const c_int,
    scales: *const u8,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2_kll_add_granule(b, v, kinds, scales, eb)
        });
    }
}

/// # Safety
/// `b`, `v`, `kinds`, `scales` (null or valid), `err` valid.
pub(crate) unsafe fn sift_rs_f2_kll_add_granule(
    b: *mut CSiftF2KllBuild,
    v: *const CGranuleView,
    kinds: *const c_int,
    scales: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `v.hdr` is valid.
        let nrows = usize::from(unsafe { (*(*v).hdr).nrows });
        let mut isnull = vec![false; nrows.max(1)];
        let mut values = vec![0u64; nrows.max(1)];
        // SAFETY: `b` is valid.
        let n = unsafe { (*b).n.max(0) as usize };
        for slot in 0..n {
            // SAFETY: `slot < n`.
            let col = usize::from(unsafe { *(*b).col.add(slot) });
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let kind = unsafe { *kinds.add(col) };
            let scale = if scales.is_null() {
                0
            } else {
                // SAFETY: `col` is valid in `scales`.
                unsafe { *scales.add(col) }
            };
            // SAFETY: decodes column `col` of granule `v` into `values`/`isnull`.
            host_try(|eb| unsafe {
                sift_r3_kll_granule_read_col(
                    v,
                    col as c_int,
                    kind as u32 == SIFT_CELL_F8,
                    values.as_mut_ptr().cast(),
                    isnull.as_mut_ptr(),
                    eb,
                )
            })?;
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
            // SAFETY: feeds `nrows` values into `b.sk[slot]`.
            unsafe { sift_f2_kll_add_col(b, slot as c_int, &cin, nrows as u32) };
        }
        Ok(())
    })
}

/// Direct C-ABI entrypoint replacing `sift_f2_kll_add_section`.
///
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_kll_add_section`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_add_section(
    b: *mut CSiftF2KllBuild,
    secs: *mut c_void,
    nsec: *mut c_int,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2_kll_add_section(b, secs, nsec, eb)
        });
    }
}

/// # Safety
/// `b`, `secs`, `nsec`, `err` valid.
pub(crate) unsafe fn sift_rs_f2_kll_add_section(
    b: *mut CSiftF2KllBuild,
    secs: *mut c_void,
    nsec: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `b` is valid.
        let br = unsafe { &*b };
        let n = br.n.max(0) as usize;
        let mut inputs = Vec::with_capacity(n.max(1));
        for i in 0..n {
            // SAFETY: `i < n`.
            inputs.push(SiftKllSecIn {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                col: unsafe { *br.col.add(i) },
                granule: SIFT_KLL_WHOLE_PART,
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                sketch: unsafe { br.sk.add(i) },
            });
        }
        let mut len = 0u32;
        // SAFETY: serializes `SEC_KLL` in `br.cxt`.
        let sec = unsafe { sift_kll_sec_build(inputs.as_ptr(), n as u32, br.cxt, &mut len) };
        if !sec.is_null() {
            crate::guard::host_try(|eb| {
                // SAFETY: appends `SEC_KLL` to `secs`.
                unsafe { sift_r3_kll_part_add_section(secs, nsec, sec, len, eb) }
            })?;
        }
        Ok(())
    })
}

pub(crate) unsafe fn kll_load_impl(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut CSiftF2KllSec,
) -> Result<bool, SiftError> {
    // SAFETY: checks whether `part` has `SEC_KLL`.
    if !unsafe { sift_r3_kll_part_has_section(part) } {
        return Ok(false);
    }
    let mut data: *mut u8 = ptr::null_mut();
    let mut len = 0u64;
    let mut part_gen = 0u64;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reads `SEC_KLL` section bytes from `part`.
    host_try(|eb| unsafe {
        sift_r3_kll_part_read_section(rel, part, &mut data, &mut len, &mut part_gen, eb)
    })?;
    // SAFETY: `out` is writable; checks `SEC_KLL` integrity.
    unsafe {
        (*out).data = data;
        (*out).len = len as u32;
        if len > u64::from(u32::MAX) || !sift_kll_sec_check(data, len as u32) {
            let st = sift_r3_kll_damage_data(rel, part_gen, &mut eb);
            return Err(SiftError::from_err_buf(st, &eb));
        }
    }
    Ok(true)
}

/// Direct C-ABI entrypoint replacing `sift_f2_kll_load`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_kll_load`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_load(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut CSiftF2KllSec,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, false, |found, eb| {
            sift_rs_f2_kll_load(rel, part, out, found, eb)
        })
    }
}

/// # Safety
/// `rel`, `part`, `out`, `found_out`, `err` valid.
pub(crate) unsafe fn sift_rs_f2_kll_load(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut CSiftF2KllSec,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid pointers.
        let found = unsafe { kll_load_impl(rel, part, out)? };
        // SAFETY: `found_out` is writable.
        unsafe { *found_out = found };
        Ok(())
    })
}

/// # Safety
/// `sec` and `dst` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_merge_col(
    sec: *const CSiftF2KllSec,
    col: u16,
    dst: *mut SiftKll,
) -> bool {
    let mut blob: *const u8 = ptr::null();
    let mut len = 0u32;
    let mut n = 0u64;
    // SAFETY: caller guarantees valid `sec` and `dst`.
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

/// Direct C-ABI entrypoint replacing `sift_f2_kll_merge_part`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_kll_merge_part`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_kll_merge_part(
    b: *mut CSiftF2KllBuild,
    rel: *mut c_void,
    part: *const c_void,
    desc: *const CPartDesc,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, false, |ok, eb| {
            sift_rs_f2_kll_merge_part(b, rel, part, desc, ok, eb)
        })
    }
}

/// # Safety
/// `b`, `rel`, `part`, `desc`, `ok_out`, `err` valid.
pub(crate) unsafe fn sift_rs_f2_kll_merge_part(
    b: *mut CSiftF2KllBuild,
    rel: *mut c_void,
    part: *const c_void,
    desc: *const CPartDesc,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut sec = CSiftF2KllSec {
            data: ptr::null_mut(),
            len: 0,
        };
        // SAFETY: `desc` is valid; `ndead` is the `u64` at byte offset 64 (`_rest[0..8]`).
        let has_dead = unsafe {
            let r = &(*desc)._rest;
            u64::from_ne_bytes([r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7]]) != 0
        };
        let loaded = if !has_dead {
            // SAFETY: loads `SEC_KLL` if present.
            unsafe { kll_load_impl(rel, part, &mut sec)? }
        } else {
            false
        };
        let mut ok = loaded;
        // SAFETY: `b` is valid.
        let br = unsafe { &*b };
        let n = br.n.max(0) as usize;
        if ok {
            // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
            let cols = unsafe { slice::from_raw_parts(br.col, n) };
            for &col in cols {
                let mut blob: *const u8 = ptr::null();
                let mut len = 0u32;
                let mut cnt = 0u64;
                // SAFETY: verifies every requested column exists before merging any.
                if !unsafe {
                    sift_kll_sec_find(
                        sec.data,
                        sec.len,
                        col,
                        SIFT_KLL_WHOLE_PART,
                        &mut blob,
                        &mut len,
                        &mut cnt,
                    )
                } {
                    ok = false;
                    break;
                }
            }
            if ok {
                for (i, &col) in cols.iter().enumerate() {
                    // SAFETY: merges verified column sketch into `br.sk[i]`.
                    if !unsafe { sift_f2_kll_merge_col(&sec, col, br.sk.add(i)) } {
                        if !sec.data.is_null() {
                            // SAFETY: frees loaded section before returning error.
                            unsafe { sift_host_free(sec.data.cast()) };
                        }
                        return Err(SiftError::Invariant {
                            msg: "sift: a quantile sketch checked is missing".to_owned(),
                        });
                    }
                }
            }
        }
        if loaded && !sec.data.is_null() {
            // SAFETY: `sec.data` was allocated by `sift_part_read_section`.
            unsafe { sift_host_free(sec.data.cast()) };
        }
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

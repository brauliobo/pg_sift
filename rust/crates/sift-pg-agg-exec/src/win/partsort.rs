//! Live C-ABI replacement for `src/agg/win/partsort.c` (799 LOC) — ABI, types,
//! comparison, and memory/chunk helpers.

use crate::abi::agg::SIFT_AGG_MAX_COLS;
use core::cmp::Ordering;
use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::float::f8_cmp;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::abi::vec::{
    CSiftStrView, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128,
    SVEC_STRVIEW,
};
use crate::c_host::sift_host_free;
use crate::common::{alloc_pg_bytes, realloc_pg_bytes, set_err};
use crate::shared::exec_abi_vec::CSiftVec;

pub const SIFT_CELL_STATE_NULL: u8 = 0;
pub const SIFT_CELL_STATE_VALUE: u8 = 1;
pub const SIFT_CELL_STATE_NAN: u8 = 2;
pub const PS_CHUNK: usize = 65536;
pub const PS_MIN_CAP: u32 = 256;

/// C-ABI mirror of `SiftWinPsKey` (size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinPsKey {
    pub slot: i32,
    pub desc: bool,
    pub nulls_first: bool,
    pub _pad: [u8; 2],
    pub typid: u32,
    pub collid: u32,
}

/// C-ABI mirror of `SiftWinPsSpec` (size 3632).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinPsSpec {
    pub ncols: i32,
    pub r#type: [u32; SIFT_AGG_MAX_COLS],
    pub scale: [i16; SIFT_AGG_MAX_COLS],
    pub typid: [u32; SIFT_AGG_MAX_COLS],
    pub collid: [u32; SIFT_AGG_MAX_COLS],
    pub n_part: i32,
    pub part_slot: *const i32,
    pub n_ord: i32,
    pub ord: *const CSiftWinPsKey,
    pub max_bytes: u64,
    pub keep: u64,
}

/// C-ABI mirror of `SiftWinSpillOut` (size 4120).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinSpillOut {
    pub cx: *mut HostMemCtx,
    pub col: [*mut u8; SIFT_AGG_MAX_COLS],
    pub state: [*mut u8; SIFT_AGG_MAX_COLS],
    pub tag: *mut u64,
    pub peer: *mut *mut i64,
}

/// C-ABI mirror of `SiftAggBatch` (`src/agg/batch_source.h`, size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggBatch {
    pub n: u16,
    pub col: *const CSiftVec,
    pub masks: *const c_void,
    pub mask: *const u64,
    pub tag: *const u64,
    pub raises: *const *const u64,
}

pub trait BatchAbi {
    type Callback<F: Copy + core::fmt::Debug>: Copy + core::fmt::Debug;
    type Datum;
}

impl BatchAbi for CSiftAggBatch {
    type Callback<F: Copy + core::fmt::Debug> = Option<F>;
    type Datum = u64;
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggSource<B: BatchAbi = CSiftAggBatch> {
    pub next: B::Callback<unsafe extern "C" fn(*mut Self, *mut B) -> bool>,
    pub skip: Option<unsafe extern "C" fn(*mut Self, *const i64, *const bool)>,
    pub fetch: B::Callback<
        unsafe extern "C" fn(*mut Self, u64, *const i16, i32, *mut B::Datum, *mut bool) -> bool,
    >,
    pub close: B::Callback<unsafe extern "C" fn(*mut Self)>,
    pub _pad: [u64; 2],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PsCol {
    pub r#type: u32,
    pub esz: usize,
    pub typid: u32,
    pub collid: u32,
    pub typlen: i16,
    pub typbyval: bool,
    pub cmp_set: bool,
    pub cmp_fn: *mut c_void,
    pub data: *mut u8,
    pub valid: *mut u8,
}

#[repr(C)]
#[derive(Debug)]
pub struct PsChunk {
    pub next: *mut PsChunk,
    pub used: usize,
}

/// Opaque PG-context-allocated `PartSort` with `SiftAggSource` at offset 0.
#[repr(C)]
#[derive(Debug)]
pub struct CPartSort {
    pub src: CSiftAggSource,
    pub in_src: *mut CSiftAggSource,
    pub cx: *mut HostMemCtx,
    pub part_mem: *mut HostMemCtx,
    pub spec: CSiftWinPsSpec,
    pub ib: CSiftAggBatch,
    pub ipos: u16,
    pub ib_live: bool,
    pub eof: bool,
    pub col: [PsCol; SIFT_AGG_MAX_COLS],
    pub tag: *mut u64,
    pub n: u32,
    pub cap: u32,
    pub row_bytes: u64,
    pub bytes: u64,
    pub chunks: *mut PsChunk,
    pub sp: *mut c_void,
    pub bcx: *mut HostMemCtx,
    pub ostate: [*mut u8; SIFT_AGG_MAX_COLS],
    pub speer: *mut [i64; VEC_LEN],
    pub spill_peer: *mut *mut i64,
    pub perm: *mut u32,
    pub peer: *mut *mut i64,
    pub opos: u32,
    pub part_no: i64,
    pub ovec: *mut CSiftVec,
    pub obuf: *mut *mut u8,
    pub ovalid: *mut [u64; VEC_WORDS],
    pub onan: *mut [u64; VEC_WORDS],
    pub otag: [u64; VEC_LEN],
}

pub use crate::common::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};
pub use crate::leaf::{
    sift_r3_datum_copy_in, sift_r3_datum_size, sift_r3_mcxt_create_allocset,
    sift_r3_ps_collate_is_c, sift_r3_ps_datum_cmp, sift_r3_ps_init_datum_col,
    sift_r3_ps_spill_begin, sift_r3_ps_spill_end, sift_r3_ps_spill_put, sift_r3_ps_spill_read,
    sift_r3_ps_spill_sort, sift_r3_ps_src_close, sift_r3_ps_src_next, sift_r3_ps_varstr_cmp,
    sift_r3_ps_vtable,
};

/// Element byte size for partition-sort column vector type `t`.
pub fn sift_win_ps_elem_size(t: u32) -> usize {
    match t {
        SVEC_BOOL => 1,
        SVEC_I32 => 4,
        SVEC_I64 | SVEC_F64 | SVEC_NUM64 | SVEC_DATUM => 8,
        SVEC_NUM128 => 16,
        _ => size_of::<CSiftStrView>(),
    }
}

/// Returns whether partition-sort supports vector type `t`.
pub fn sift_win_ps_type_ok(t: u32) -> bool {
    matches!(
        t,
        SVEC_I32
            | SVEC_I64
            | SVEC_F64
            | SVEC_NUM64
            | SVEC_NUM128
            | SVEC_STRVIEW
            | SVEC_BOOL
            | SVEC_DATUM
    )
}

#[inline]
pub unsafe fn sv_bytes(v: &CSiftStrView) -> *const u8 {
    if v.len > 12 {
        // SAFETY: `len > 12` selects heap pointer.
        unsafe { v.u.ptr.cast() }
    } else {
        v.prefix.as_ptr()
    }
}

pub unsafe fn sv_cmp(
    a: &CSiftStrView,
    b: &CSiftStrView,
    collid: u32,
    err: *mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    // SAFETY: checks collation and compares bytes or invokes PG `varstr_cmp`.
    unsafe {
        if collid != 0 && !sift_r3_ps_collate_is_c(collid) {
            let mut c = 0i32;
            let st = sift_r3_ps_varstr_cmp(
                sv_bytes(a),
                a.len as i32,
                sv_bytes(b),
                b.len as i32,
                collid,
                &mut c,
                err,
            );
            if !st.is_ok() {
                return Err(st);
            }
            return Ok(i32::from(c > 0) - i32::from(c < 0));
        }
        let m = a.len.min(b.len) as usize;
        if m > 0 {
            let sa = core::slice::from_raw_parts(sv_bytes(a), m);
            let sb = core::slice::from_raw_parts(sv_bytes(b), m);
            match sa.cmp(sb) {
                Ordering::Less => return Ok(-1),
                Ordering::Greater => return Ok(1),
                Ordering::Equal => {}
            }
        }
        Ok(i32::from(a.len > b.len) - i32::from(a.len < b.len))
    }
}

pub unsafe fn cell_cmp(
    c: &PsCol,
    i: usize,
    j: usize,
    collid: u32,
    err: *mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    // SAFETY: `i` and `j` are valid row indices in `c.data`.
    unsafe {
        match c.r#type {
            SVEC_BOOL => {
                let a = i32::from(*c.data.add(i) != 0);
                let b = i32::from(*c.data.add(j) != 0);
                Ok(a - b)
            }
            SVEC_I32 => {
                let p = c.data.cast::<i32>();
                let (a, b) = (*p.add(i), *p.add(j));
                Ok(i32::from(a > b) - i32::from(a < b))
            }
            SVEC_F64 => {
                let p = c.data.cast::<f64>();
                Ok(f8_cmp(*p.add(i), *p.add(j)))
            }
            SVEC_NUM128 => {
                let p = c.data.cast::<[u64; 2]>();
                let ra = *p.add(i);
                let rb = *p.add(j);
                let a = ((ra[1] as i64 as i128) << 64) | i128::from(ra[0]);
                let b = ((rb[1] as i64 as i128) << 64) | i128::from(rb[0]);
                Ok(i32::from(a > b) - i32::from(a < b))
            }
            SVEC_STRVIEW => {
                let p = c.data.cast::<CSiftStrView>();
                sv_cmp(&*p.add(i), &*p.add(j), collid, err)
            }
            SVEC_DATUM => {
                let p = c.data.cast::<u64>();
                let mut r = 0i32;
                let st = sift_r3_ps_datum_cmp(c.cmp_fn, collid, *p.add(i), *p.add(j), &mut r, err);
                if !st.is_ok() {
                    return Err(st);
                }
                Ok(i32::from(r > 0) - i32::from(r < 0))
            }
            _ => {
                let p = c.data.cast::<i64>();
                let (a, b) = (*p.add(i), *p.add(j));
                Ok(i32::from(a > b) - i32::from(a < b))
            }
        }
    }
}

pub unsafe fn key_cmp(
    ps: &CPartSort,
    k: &CSiftWinPsKey,
    i: usize,
    j: usize,
    err: *mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    let c = &ps.col[k.slot as usize];
    // SAFETY: `i` and `j` are within `0..ps.n`.
    let (si, sj) = unsafe { (*c.valid.add(i), *c.valid.add(j)) };
    if si == SIFT_CELL_STATE_NULL || sj == SIFT_CELL_STATE_NULL {
        return Ok(if si == sj {
            0
        } else if (si == SIFT_CELL_STATE_NULL) == k.nulls_first {
            -1
        } else {
            1
        });
    }
    let r = if si != sj {
        if si == SIFT_CELL_STATE_NAN { 1 } else { -1 }
    } else if si == SIFT_CELL_STATE_NAN {
        0
    } else {
        // SAFETY: both cells hold values.
        unsafe { cell_cmp(c, i, j, k.collid, err)? }
    };
    Ok(if k.desc { -r } else { r })
}

pub unsafe fn resize(ps: &mut CPartSort, cap: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let cap_u = cap as usize;
    let fresh = ps.cap == 0;
    // SAFETY: allocates or reallocates column/tag/perm/peer arrays in `ps.cx`.
    unsafe {
        for c in 0..(ps.spec.ncols as usize) {
            let pc = &mut ps.col[c];
            let d = if fresh {
                alloc_pg_bytes(
                    ps.cx,
                    pc.esz * cap_u,
                    align_of::<CSiftStrView>(),
                    false,
                    err,
                )
            } else {
                realloc_pg_bytes(pc.data.cast(), pc.esz * cap_u, err)
            };
            if d.is_null() {
                return SiftStatus::ErrOom;
            }
            pc.data = d.cast();
            let v = if fresh {
                alloc_pg_bytes(ps.cx, cap_u, 1, false, err)
            } else {
                realloc_pg_bytes(pc.valid.cast(), cap_u, err)
            };
            if v.is_null() {
                return SiftStatus::ErrOom;
            }
            pc.valid = v.cast();
        }
        let t = if fresh {
            alloc_pg_bytes(ps.cx, cap_u * size_of::<u64>(), 8, false, err)
        } else {
            realloc_pg_bytes(ps.tag.cast(), cap_u * size_of::<u64>(), err)
        };
        if t.is_null() {
            return SiftStatus::ErrOom;
        }
        ps.tag = t.cast();
        let pm = if fresh {
            alloc_pg_bytes(ps.cx, cap_u * size_of::<u32>(), 4, false, err)
        } else {
            realloc_pg_bytes(ps.perm.cast(), cap_u * size_of::<u32>(), err)
        };
        if pm.is_null() {
            return SiftStatus::ErrOom;
        }
        ps.perm = pm.cast();
        for k in 0..(ps.spec.n_ord as usize) {
            let pp = ps.peer.add(k);
            let p = if fresh {
                alloc_pg_bytes(ps.cx, cap_u * size_of::<i64>(), 8, false, err)
            } else {
                realloc_pg_bytes((*pp).cast(), cap_u * size_of::<i64>(), err)
            };
            if p.is_null() {
                return SiftStatus::ErrOom;
            }
            *pp = p.cast();
        }
        ps.cap = cap;
    }
    SiftStatus::Ok
}

pub unsafe fn arena_copy(
    ps: &mut CPartSort,
    p: *const u8,
    len: u32,
    out: &mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let len_u = len as usize;
    // SAFETY: appends `len_u` bytes into chunked arena in `ps.cx`.
    unsafe {
        let mut ch = ps.chunks;
        if ch.is_null() || (*ch).used + len_u > PS_CHUNK {
            let hdr = size_of::<PsChunk>();
            let need = (hdr + PS_CHUNK).max(hdr + len_u);
            if need > PG_MAX_ALLOC_SIZE {
                set_err(
                    err,
                    SiftStatus::ErrLimit,
                    "a value of a row of a window exceeds 1 GB",
                );
                return SiftStatus::ErrLimit;
            }
            ch = alloc_pg_bytes(ps.cx, need, 8, false, err).cast::<PsChunk>();
            if ch.is_null() {
                return SiftStatus::ErrOom;
            }
            (*ch).next = ps.chunks;
            (*ch).used = 0;
            ps.chunks = ch;
        }
        let dst = ch.cast::<u8>().add(size_of::<PsChunk>() + (*ch).used);
        ptr::copy_nonoverlapping(p, dst, len_u);
        (*ch).used += len_u;
        *out = dst;
    }
    SiftStatus::Ok
}

pub unsafe fn free_chunks(mut ch: *mut PsChunk) {
    // SAFETY: walks linked list of chunks allocated in `ps.cx`.
    unsafe {
        while !ch.is_null() {
            let next = (*ch).next;
            sift_host_free(ch.cast());
            ch = next;
        }
    }
}

pub unsafe fn release_chunks(ps: &mut CPartSort) {
    // SAFETY: frees string chunks and resets `part_mem`.
    unsafe {
        free_chunks(ps.chunks);
        ps.chunks = ptr::null_mut();
        sift_r3_mcxt_reset(ps.part_mem);
    }
}

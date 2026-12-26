//! Direct C-ABI entrypoints & internal helpers replacing `src/col/f2/compact/hybrid_dict.c` (234 C LOC).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{
    CColIn, CGranuleDesc, CPartDict, pg_alloc, pg_free, sift_f2d_alloc_huge, sift_f2d_current_mcxt,
    sift_f2d_part_section,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftHybridCtx, CSiftPart};
use crate::f2d_storage_ffi::compact_exec_ffi::CSiftCompactResult;
use crate::f2d_storage_ffi::corrupt_err;
use crate::f2d_storage_ffi::hybrid_dict_ffi::{
    CSiftHybridDictPlan, sift_rs_hyb_build_dict_plan_full,
};
use crate::f2d_storage_ffi::hybrid_exec_ffi::sift_rs_hyb_remap_pass_full;
use crate::f2d_storage_ffi::hybrid_ops_ffi::CSiftChunkRef;
use crate::f2d_storage_ffi::hybrid_splice_ffi::sift_rs_hyb_encode_col_dcodes;
use crate::r3_col_ffi::compress::sift_colz_zstd_create_cdict;
use crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section_bytes;
use crate::r3_f2_gp_ffi::granule_dec_ffi::exports::sift_chunk_close;
use crate::r3_f2_pc_ffi::pg_rs_call_out;

use super::pg_try::{pg_try, pg_try_void, run_pg_call_out};

#[allow(unused_imports)]
use crate::f2::consts::SEC_DICTS;
pub(crate) const SIFT_DICT_KIND_STR: u8 = 0;
pub(crate) const SIFT_DICT_KIND_FSST: u8 = 1;
pub(crate) const SIFT_DICT_KIND_ZSTD: u8 = 2;
use crate::f2::storage::abi::consts::SIFT_FSST_SIZE;

/// C-ABI mirror of `SiftDictsEntry` (`src/col/granule/part/int.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftDictsEntry {
    pub col: u16,
    pub _pad: [u8; 6],
    pub off: u64,
    pub len: u64,
}

/// C-ABI mirror of `SiftPartDicts` (`src/col/granule/granule.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftPartDicts {
    pub n: c_int,
    pub _pad: u32,
    pub d: *mut CPartDict,
    pub dir: *mut CSiftDictsEntry,
}

/// C-ABI mirror of `SiftPartCodecs` (`src/col/granule/part/int.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftPartCodecs {
    pub cx: *mut HostMemCtx,
    pub ncols: c_int,
    pub nentries: c_int,
    pub fsst: *mut *mut c_void,
    pub cdict: *mut *mut c_void,
    pub raw: *mut *mut u8,
    pub rawlen: *mut u32,
}

/// C-ABI mirror of `SiftChunk` (`src/col/granule/int.h`, 88 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftChunk {
    pub r#ref: *const CSiftChunkRef,
    pub _pad0: [u8; 8],
    pub idx: c_int,
    pub _pad1: u16,
    pub owned: u8,
    pub _pad2: u8,
    pub raw: *const c_char,
    pub validity: *const u8,
    pub _pad3: [u8; 24],
    pub body: *const c_char,
    pub body_len: u32,
    pub _pad4: u32,
    pub nnonnull: u32,
    pub _pad5: u32,
}

const _: () = assert!(size_of::<CSiftDictsEntry>() == 24);
const _: () = assert!(size_of::<CSiftPartDicts>() == 24);
const _: () = assert!(size_of::<CSiftPartCodecs>() == 48);
const _: () = assert!(size_of::<CSiftChunk>() == 88);

#[inline]
unsafe fn sift_part_codec_dicts(rel: *mut c_void, part: *const CSiftPart) -> *const CSiftPartDicts {
    (unsafe { crate::r3_col_ffi::gran_tramps_b::sift_part_codec_dicts(rel, part.cast()) }).cast()
}

#[inline]
unsafe fn sift_part_read_granule_into(
    rel: *mut c_void,
    part: *const CSiftPart,
    g: u32,
    want: *const bool,
    gd: *const CGranuleDesc,
    dst: *mut c_char,
) {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_part_read_granule_into(
            rel,
            part.cast(),
            g,
            want,
            gd.cast(),
            dst,
        )
    };
}

use crate::f2::storage::compact::sink::sift_granule_open_part;

#[inline]
unsafe fn sift_chunk_open(v: *const c_void, col_idx: c_int, ch: *mut CSiftChunk) {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_chunk_open(v, col_idx, ch.cast()) };
}

#[inline]
unsafe fn sift_cc_blob_ints(
    body: *const c_char,
    body_len: u32,
    nnonnull: u32,
    from: c_int,
    n: c_int,
    dst: *mut i64,
) {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_cc_blob_ints(body, body_len, nnonnull, from, n, dst)
    };
}
use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_f2c_derived_cubes_fields, sift_f2c_hyb_put_cc_ints,
};

use super::pg_leaves::sift_f2c_hyb_cdict_register;

/// Replaces `sift_w14_hyb_adopt_codecs_try` directly in Rust.
///
/// # Safety
/// `rel`, `dom_part`, and `dp` must be valid.
pub(crate) unsafe fn hyb_adopt_codecs_try(
    rel: *mut c_void,
    dom_part: *const CSiftPart,
    dp: *mut CSiftHybridDictPlan,
    nc: c_int,
) -> Result<(), SiftError> {
    // SAFETY: reads codec dicts and adopts FSST/ZSTD tables into `dp->codecs`.
    let ds = unsafe { pg_try(move || sift_part_codec_dicts(rel, dom_part))? };
    if ds.is_null() {
        return Ok(());
    }
    let bad_col = unsafe {
        pg_try(move || {
            let dsr = &*ds;
            let dpr = &mut *dp;
            let nc_u = nc.max(1) as usize;
            let pc = pg_alloc(ptr::null_mut(), size_of::<CSiftPartCodecs>(), true)
                .cast::<CSiftPartCodecs>();
            (*pc).cx =
                sift_mem_allocset_create(sift_f2d_current_mcxt(), c"sift hybrid codecs".as_ptr());
            (*pc).ncols = nc;
            (*pc).fsst = pg_alloc(ptr::null_mut(), nc_u * size_of::<*mut c_void>(), true).cast();
            (*pc).cdict = pg_alloc(ptr::null_mut(), nc_u * size_of::<*mut c_void>(), true).cast();
            (*pc).raw = pg_alloc(ptr::null_mut(), nc_u * size_of::<*mut u8>(), true).cast();
            (*pc).rawlen = pg_alloc(ptr::null_mut(), nc_u * size_of::<u32>(), true).cast();
            let sec = sift_f2d_part_section(dom_part.cast(), SEC_DICTS);
            for i in 0..dsr.n.max(0) as usize {
                let e = &*dsr.dir.add(i);
                let col = c_int::from(e.col);
                if col < 0 || col >= nc {
                    return col;
                }
                let cu = col as usize;
                let di = &*dsr.d.add(i);
                if !(*dpr.dicts.add(cu)).is_null()
                    || (di.kind != SIFT_DICT_KIND_FSST && di.kind != SIFT_DICT_KIND_ZSTD)
                {
                    continue;
                }
                let buf = pg_alloc(ptr::null_mut(), (e.len as usize).max(1), false);
                *dpr.fsst_raw.add(cu) = buf.cast();
                sift_part_read_section_bytes(
                    rel,
                    dom_part.cast(),
                    sec.cast(),
                    e.off,
                    e.len,
                    buf.cast(),
                );
                *dpr.fsst_rawlen.add(cu) = e.len as u32;
                *dpr.is_zstd.add(cu) = di.kind == SIFT_DICT_KIND_ZSTD;
                if di.kind == SIFT_DICT_KIND_FSST && !di.fsst.is_null() {
                    let fcopy = pg_alloc(ptr::null_mut(), SIFT_FSST_SIZE, false);
                    ptr::copy_nonoverlapping(di.fsst.cast::<u8>(), fcopy, SIFT_FSST_SIZE);
                    *(*pc).fsst.add(cu) = fcopy.cast();
                    *(*pc).raw.add(cu) = buf;
                    *(*pc).rawlen.add(cu) = e.len as u32;
                    (*pc).nentries += 1;
                } else if di.kind == SIFT_DICT_KIND_ZSTD && !di.bytes.is_null() {
                    let cd = sift_colz_zstd_create_cdict(di.bytes.cast(), e.len as usize);
                    *(*pc).cdict.add(cu) = cd;
                    if !cd.is_null() {
                        sift_f2c_hyb_cdict_register((*pc).cx, cd);
                        *(*pc).raw.add(cu) = buf;
                        *(*pc).rawlen.add(cu) = e.len as u32;
                        (*pc).nentries += 1;
                    }
                }
            }
            dpr.codecs = pc.cast();
            -1
        })?
    };
    if bad_col >= 0 {
        return Err(corrupt_err(format!(
            "A dictionary names column {bad_col} of {nc}."
        )));
    }
    Ok(())
}

/// Replaces `sift_w14_hyb_remap_chunk_try` directly in Rust.
///
/// # Safety
/// All pointers match `hybrid_exec_ffi` invariants.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn hyb_remap_chunk_try(
    hx_p: *const c_void,
    p: c_int,
    g: u32,
    want: *const bool,
    raw_rec_out: *mut *mut c_char,
    nchunks_out: *mut c_int,
    nrows_out: *mut u32,
    refs_out: *mut CSiftChunkRef,
) -> Result<(), SiftError> {
    // SAFETY: reads granule bytes and copies chunk ref array under `pg_try`.
    unsafe {
        pg_try_void(move || {
            let hx = &*hx_p.cast::<CSiftHybridCtx>();
            let inp = &*hx.in_parts.add(p as usize);
            let gd = &*inp.dir.add(g as usize);
            let mut eb = sift_abi::SiftErrBuf::default();
            let raw_rec =
                sift_f2d_alloc_huge(ptr::null_mut(), gd.data_len as usize, false, &mut eb)
                    .cast::<c_char>();
            sift_part_read_granule_into(hx.rel, inp.part.cast(), g, want, gd, raw_rec);
            let v = sift_granule_open_part(hx.rel, inp.part.cast(), raw_rec, gd.data_len, gd);
            let nchunks = (*hx.spec).ncols + 1;
            *raw_rec_out = raw_rec;
            *nchunks_out = nchunks;
            *nrows_out = u32::from((*v.hdr).nrows);
            let chunks_ptr = v.hdr.cast::<u8>().add(16).cast::<CSiftChunkRef>();
            ptr::copy_nonoverlapping(chunks_ptr, refs_out, nchunks as usize);
        })
    }
}

/// Replaces `sift_w14_hyb_remap_encode_col_try` directly in Rust.
///
/// # Safety
/// All pointers match `hybrid_exec_ffi` invariants.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn hyb_remap_encode_col_try(
    hx_p: *const c_void,
    raw_rec: *const c_char,
    gd: *const CGranuleDesc,
    p: c_int,
    k: c_int,
    head_out: *mut *const u8,
    head_len_out: *mut u64,
    codes_out: *mut *mut u8,
    codes_len_out: *mut u64,
    nnonnull_out: *mut u32,
) -> Result<(), SiftError> {
    // SAFETY: decodes column codes, remaps via union code map, re-encodes cc_ints under `pg_try`.
    unsafe {
        pg_try_void(move || {
            let hx = &*hx_p.cast::<CSiftHybridCtx>();
            let inp = &*hx.in_parts.add(p as usize);
            let v = sift_granule_open_part(hx.rel, inp.part.cast(), raw_rec, (*gd).data_len, gd);
            let mut ch: CSiftChunk = zeroed();
            sift_chunk_open((&raw const v).cast(), k, &mut ch);
            let nn = ch.nnonnull;
            let codes = pg_alloc(
                ptr::null_mut(),
                (nn.max(1) as usize) * size_of::<i64>(),
                false,
            )
            .cast::<i64>();
            sift_cc_blob_ints(ch.body, ch.body_len, nn, 0, nn as c_int, codes);
            for r in 0..nn as usize {
                let c = *codes.add(r) as u64;
                *codes.add(r) = i64::from(sift_hybrid_union_code(hx, p, k - 1, c));
            }
            *head_out = ch.raw.cast();
            *head_len_out = (ch.body as usize - ch.raw as usize) as u64;
            let mut clen = 0u64;
            let cdata =
                sift_f2c_hyb_put_cc_ints(codes, nn as c_int, (*hx.spec).compress_alg, &mut clen);
            pg_free(codes.cast());
            *codes_out = cdata;
            *codes_len_out = clen;
            *nnonnull_out = nn;
            if ch.idx != 0 || ch.owned != 0 {
                sift_chunk_close((&raw mut ch).cast());
            }
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_hybrid_encode_col_dcodes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_encode_col_dcodes(
    d: *const crate::f2d_storage_ffi::abi::CDictEnc,
    sl: *const CColIn,
    nv: c_int,
) -> *mut u32 {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |dc, eb| {
            sift_rs_hyb_encode_col_dcodes(d, sl, nv, dc, eb)
        })
    }
}

/// # Safety
/// `hx` must be valid; `p < ngens`, `c < ncols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_union_code(
    hx: *const CSiftHybridCtx,
    p: c_int,
    c: c_int,
    code: u64,
) -> u32 {
    // SAFETY: checks bounds and reads remapped dictionary code.
    unsafe {
        let h = &*hx;
        let nc = (*h.spec).ncols;
        if c < 0 || c >= nc {
            run_pg_call_out(h.rel, 0u32, || {
                Err(SiftError::InvalidParam {
                    msg: format!("column {c} of a hybrid compaction is past its {nc} columns"),
                })
            });
        }
        let k = (p * nc + c) as usize;
        let map_n = *h.dp.map_n.add(k);
        if code >= u64::from(map_n) {
            return run_pg_call_out(h.rel, 0u32, || {
                Err(corrupt_err(format!(
                    "A dictionary code {code} is past the {map_n} strings of its dictionary."
                )))
            });
        }
        *(*h.dp.code_map.add(k)).add(code as usize)
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_hybrid_build_dict_plan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_build_dict_plan(
    hx: *mut CSiftHybridCtx,
    he: *const c_void,
    dom_has_pass: bool,
    part_has_pass: *const bool,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        let h = &mut *hx;
        let (mut der_cubes, mut der_sketches, mut der_ncubes) = (ptr::null(), ptr::null(), 0);
        if !h.derived_cubes.is_null() {
            sift_f2c_derived_cubes_fields(
                h.derived_cubes,
                &mut der_cubes,
                &mut der_sketches,
                &mut der_ncubes,
            );
        }
        let pa_base = h.pa_plan.as_ptr();
        let pa_ncubes = *pa_base.add(4).cast::<c_int>();
        let pa_cubes = pa_base.add(32).cast();
        let pa_sketches = pa_base.add(7328).cast();
        pg_rs_call_out(h.rel, false, |ok, eb| {
            sift_rs_hyb_build_dict_plan_full(
                h.rel,
                h.in_parts,
                h.ngens,
                h.spec,
                &mut h.dp,
                he.cast(),
                dom_has_pass,
                part_has_pass,
                h.has_preagg,
                pa_cubes,
                pa_sketches,
                pa_ncubes,
                der_cubes.cast(),
                der_sketches.cast(),
                der_ncubes,
                ok,
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_hybrid_remap_pass_granule`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_remap_pass_granule(
    hx: *const CSiftHybridCtx,
    p: c_int,
    g: u32,
    gd_out: *mut CGranuleDesc,
    tid_end_out: *mut u32,
    rec_out: *mut *mut c_char,
    res: *mut CSiftCompactResult,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        let h = &*hx;
        pg_rs_call_out(h.rel, false, |remapped, eb| {
            sift_rs_hyb_remap_pass_full(
                hx.cast(),
                h.in_parts.add(p as usize),
                &h.dp,
                p,
                g,
                (*h.spec).ncols,
                gd_out,
                tid_end_out,
                rec_out,
                res,
                remapped,
                eb,
            )
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_mem_allocset_create(
    parent: *mut HostMemCtx,
    name: *const core::ffi::c_char,
) -> *mut HostMemCtx {
    // SAFETY: forwards opaque PG MemoryContext pointer across `HostMemCtx` alias.
    unsafe {
        crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent.cast(), name).cast()
    }
}

use crate::f2::consts::SEC_DICTS;
pub use crate::f2::consts::SIFT_DICT_KIND_STR;
pub(crate) use crate::f2::consts::{SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_ZSTD};
use crate::f2::storage::abi::base::{
    CColIn, CGranuleDesc, CPartDict, pg_alloc, pg_free, sift_f2d_alloc_huge, sift_f2d_current_mcxt,
    sift_f2d_part_section,
};
use crate::f2::storage::abi::consts::SIFT_FSST_SIZE;
use crate::f2::storage::abi::structs::{CSiftHybridCtx, CSiftPart};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::hybrid::dict::{
    AdoptedDict, HybridDicts, HybridEpochs, sift_rs_hyb_build_dict_plan_full,
};
use crate::f2::storage::compact::hybrid::exec::sift_rs_hyb_remap_pass_full;
use crate::f2::storage::compact::hybrid::ops::CSiftChunkRef;
use crate::f2::storage::compact::hybrid::splice::sift_rs_hyb_encode_col_dcodes;
use crate::f2::storage::granule::dec::exports::sift_chunk_close;
use crate::f2::storage::part::base::api::sift_part_read_section_bytes;
use crate::host::sift_colz_zstd_create_cdict;
use crate::storage::compact::runner::pg_try::{pg_try, pg_try_void};
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::SiftGranuleView;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_col::host::types::CPartCodecs;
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
/// C-ABI mirror of `SiftChunk` (`src/col/granule/filter.h`, 88 bytes).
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
sift_pg_base::from_zeros!(CSiftChunk);
const _: () = assert!(size_of::<CSiftDictsEntry>() == 24);
const _: () = assert!(size_of::<CSiftPartDicts>() == 24);
const _: () = assert!(size_of::<CSiftChunk>() == 88);
#[inline]
pub unsafe fn sift_part_read_granule_into(
    rel: *mut HostRel,
    part: *const CSiftPart,
    g: u32,
    want: *const bool,
    gd: *const CGranuleDesc,
    dst: *mut c_char,
) {
    unsafe { crate::host::sift_part_read_granule_into(rel, part.cast(), g, want, gd.cast(), dst) };
}
use crate::f2::storage::compact::sink::sift_granule_open_part;
#[inline]
unsafe fn sift_chunk_open(v: *const SiftGranuleView, col_idx: c_int, ch: *mut CSiftChunk) {
    unsafe { crate::host::sift_chunk_open(v, col_idx, ch.cast()) };
}
#[inline]
unsafe fn sift_cc_blob_ints(body: *const c_char, body_len: u32, nnonnull: u32, from: c_int, n: c_int, dst: *mut i64) {
    unsafe { crate::host::sift_cc_blob_ints(body, body_len, nnonnull, from, n, dst) };
}
use crate::f2::storage::compact::runner::f2cv_op::{sift_f2c_derived_cubes_fields, sift_f2c_hyb_put_cc_ints};
use crate::storage::compact::runner::pg_leaves::sift_f2c_hyb_cdict_register;
/// Takes over the trained compression tables of the dominant part for the columns without a union dictionary.
pub(crate) unsafe fn hyb_adopt_codecs(
    rel: &HostRel,
    dom_part: *const CSiftPart,
    dicts: &mut HybridDicts,
) -> Result<(), SiftError> {
    unsafe {
        let Some(ds) = pg_try(move || {
            crate::host::sift_part_codec_dicts(rel.as_ptr().cast(), dom_part.cast()).cast::<CSiftPartDicts>()
        })?
        .as_ref() else {
            return Ok(());
        };
        let nc = dicts.ncols();
        let pc = pg_try(move || {
            let pc = pg_alloc(ptr::null_mut(), size_of::<CPartCodecs>(), true).cast::<CPartCodecs>();
            (*pc).cx = sift_mem_allocset_create(sift_f2d_current_mcxt(), c"sift hybrid codecs".as_ptr());
            (*pc).ncols = nc as c_int;
            (*pc).fsst = pg_alloc(ptr::null_mut(), nc.max(1) * size_of::<usize>(), true).cast();
            (*pc).cdict = pg_alloc(ptr::null_mut(), nc.max(1) * size_of::<usize>(), true).cast();
            (*pc).raw = pg_alloc(ptr::null_mut(), nc.max(1) * size_of::<*mut u8>(), true).cast();
            (*pc).rawlen = pg_alloc(ptr::null_mut(), nc.max(1) * size_of::<u32>(), true).cast();
            pc
        })?;
        dicts.codecs = pc;
        let sec = sift_f2d_part_section(dom_part, SEC_DICTS);
        let n = ds.n.max(0) as usize;
        for (e, di) in opt_slice(ds.dir, n).iter().zip(opt_slice(ds.d, n)) {
            let c = usize::from(e.col);
            if c >= nc {
                return Err(corrupt_err(format!("A dictionary names column {c} of {nc}.")));
            }
            let (fsst, zstd) = (di.kind == SIFT_DICT_KIND_FSST as u8, di.kind == SIFT_DICT_KIND_ZSTD as u8);
            if dicts.encoder(c).is_some() || !(fsst || zstd) {
                continue;
            }
            let mut raw = vec![0u8; e.len as usize];
            let dst = raw.as_mut_ptr();
            pg_try(move || sift_part_read_section_bytes(rel.as_ptr(), dom_part, sec, e.off, e.len, dst))?;
            let adopted = if fsst && !di.fsst.is_null() {
                *(*pc).fsst.add(c) = pg_try(move || {
                    let copy = pg_alloc(ptr::null_mut(), SIFT_FSST_SIZE, false);
                    sift_pg_base::guard::copy_opt(di.fsst.cast::<u8>(), copy, SIFT_FSST_SIZE);
                    copy.cast()
                })?;
                true
            } else if zstd && !di.bytes.is_null() {
                let cdict = sift_colz_zstd_create_cdict(di.bytes.cast(), e.len as usize);
                *(*pc).cdict.add(c) = cdict;
                if !cdict.is_null() {
                    sift_f2c_hyb_cdict_register((*pc).cx, cdict)?;
                }
                !cdict.is_null()
            } else {
                false
            };
            if adopted {
                *(*pc).raw.add(c) = dst;
                *(*pc).rawlen.add(c) = e.len as u32;
                (*pc).nentries += 1;
            }
            dicts.adopt(c, AdoptedDict { raw, zstd });
        }
        Ok(())
    }
}

pub(crate) unsafe fn hyb_remap_chunk_try(
    hx_p: *const CSiftHybridCtx,
    p: c_int,
    g: u32,
    want: *const bool,
    raw_rec_out: *mut *mut c_char,
    nchunks_out: *mut c_int,
    nrows_out: *mut u32,
    refs_out: *mut CSiftChunkRef,
) -> Result<(), SiftError> {
    unsafe {
        pg_try_void(move || {
            let hx = &*hx_p;
            let inp = &*hx.in_parts.add(p as usize);
            let gd = &*inp.dir.add(g as usize);
            let raw_rec = sift_f2d_alloc_huge(ptr::null_mut(), gd.data_len as usize, false)
                .unwrap_or(ptr::null_mut())
                .cast::<c_char>();
            sift_part_read_granule_into(hx.rel, inp.part, g, want, gd, raw_rec);
            let v = sift_granule_open_part(&*hx.rel, inp.part, raw_rec, gd.data_len, gd);
            let nchunks = (*hx.spec).ncols + 1;
            *raw_rec_out = raw_rec;
            *nchunks_out = nchunks;
            *nrows_out = u32::from((*v.hdr).nrows);
            let chunks_ptr = v.hdr.add(1).cast::<CSiftChunkRef>();
            sift_pg_base::guard::copy_opt(chunks_ptr, refs_out, nchunks.max(0) as usize);
        })
    }
}

pub(crate) unsafe fn hyb_remap_encode_col_try(
    hx_p: *const CSiftHybridCtx,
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
    unsafe {
        pg_try_void(move || {
            let hx = &*hx_p;
            let inp = &*hx.in_parts.add(p as usize);
            let v = sift_granule_open_part(&*hx.rel, inp.part, raw_rec, (*gd).data_len, gd);
            let mut ch: CSiftChunk = sift_pg_base::zero::FromZeros::new_zeroed();
            sift_chunk_open((&raw const v).cast(), k, &mut ch);
            let nn = ch.nnonnull;
            let codes = pg_alloc(ptr::null_mut(), (nn.max(1) as usize) * size_of::<i64>(), false).cast::<i64>();
            sift_cc_blob_ints(ch.body, ch.body_len, nn, 0, nn as c_int, codes);
            pg_result(hx.rel, || {
                for code in opt_slice_mut(codes, nn as usize) {
                    *code = i64::from(hx.dp.union_code(p as usize, (k - 1) as usize, *code as u64)?);
                }
                Ok(())
            });
            *head_out = ch.raw.cast();
            *head_len_out = (ch.body as usize - ch.raw as usize) as u64;
            let mut clen = 0u64;
            let cdata = sift_f2c_hyb_put_cc_ints(codes, nn as c_int, (*hx.spec).compress_alg, &mut clen);
            pg_free(codes);
            *codes_out = cdata;
            *codes_len_out = clen;
            *nnonnull_out = nn;
            if ch.idx != 0 || ch.owned != 0 {
                sift_chunk_close((&raw mut ch).cast());
            }
        })
    }
}
pub unsafe fn sift_hybrid_encode_col_dcodes(
    d: *const crate::f2::storage::abi::base::CDictEnc,
    sl: *const CColIn,
    nv: c_int,
) -> *mut u32 {
    unsafe { pg_global::result_out(ptr::null_mut(), |dc| sift_rs_hyb_encode_col_dcodes(d, sl, nv, dc)) }
}
pub unsafe fn sift_hybrid_build_dict_plan(
    h: &mut CSiftHybridCtx,
    epochs: &HybridEpochs,
    dom_has_pass: bool,
    part_has_pass: &[bool],
) -> Result<bool, SiftError> {
    unsafe {
        let (mut der_cubes, mut der_sketches, mut der_ncubes) = (ptr::null(), ptr::null(), 0);
        if !h.derived_cubes.is_null() {
            sift_f2c_derived_cubes_fields(h.derived_cubes.cast(), &mut der_cubes, &mut der_sketches, &mut der_ncubes);
        }
        sift_rs_hyb_build_dict_plan_full(
            &*h.rel,
            h.in_parts,
            h.ngens,
            h.spec,
            &mut h.dp,
            epochs,
            dom_has_pass,
            part_has_pass,
            h.has_preagg,
            h.pa_plan.cube.as_ptr(),
            h.pa_plan.sketches.as_ptr(),
            h.pa_plan.ncubes,
            der_cubes.cast(),
            der_sketches.cast(),
            der_ncubes,
        )
    }
}
pub unsafe fn sift_hybrid_remap_pass_granule(
    hx: *const CSiftHybridCtx,
    p: c_int,
    g: u32,
    gd_out: &mut CGranuleDesc,
    tid_end_out: *mut u32,
    rec_out: *mut *mut c_char,
    res: *mut CSiftCompactResult,
) -> bool {
    unsafe {
        let h = &*hx;
        pg_result_out(h.rel, false, |remapped| {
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
            )
        })
    }
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;

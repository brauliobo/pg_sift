//! Format 1 byte accounting (`src/col/f1/acct.c` cutover).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftCUnitViewC;
use crate::flip2_f1::unit_read::sift_cunit_parse;
use crate::r3_f1_bm_ffi::abi::{
    BLCKSZ, SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS,
    SIFT_SEG_IMMUTABLE, SiftSegHeaderDataC,
};
use crate::r3_f1_bm_ffi::corrupt_err;
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::dict_ffi::sift_rs_cseg_dict_stored;
use crate::r3_f1_bm_ffi::seg::net_ffi::sift_rs_cseg_net_pages;
use crate::r3_f1_bm_ffi::seg::pagg::{
    sift_rs_cseg_hll_bytes, sift_rs_cseg_preagg_bytes, sift_rs_cseg_run_bytes,
    sift_rs_cseg_set_bytes,
};
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl, cseg_unit_impl};
use crate::r3_f1_bm_ffi::seg::seg_points_read::{
    sift_rs_cseg_gorder_bytes, sift_rs_cseg_point_bytes,
};

#[derive(Default)]
struct SegSums {
    unit_dir: i64,
    dict_other: i64,
    point_dir: i64,
    order_arrays: i64,
    zones: i64,
    preagg: i64,
    sets: i64,
    runs: i64,
    hlls: i64,
    sbdir_schema: i64,
    net: i64,
    page_overhead: i64,
    headers: i64,
}

unsafe extern "C" {
    fn sift_r3_acct_put_row(
        rsi: *mut c_void,
        section: *const c_char,
        leaf: *const c_char,
        bytes: i64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_acct_leaf_name(
        rel: *mut c_void,
        def: *const c_void,
        out_name: *mut *const c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_acct_dir_read(
        rel: *mut c_void,
        out_snap: *mut *mut c_void,
        out_segs: *mut *const SiftSegEntry,
        out_n: *mut c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_acct_free_and_size(
        rel: *mut c_void,
        out_free_blocks: *mut i64,
        out_rel_blocks: *mut i64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_acct_hdr_stream_pages(hdr: *const c_void) -> u64;
}

fn emit_row(
    rsi: *mut c_void,
    total: &mut i64,
    section: &'static [u8],
    leaf: *const c_char,
    bytes: i64,
) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: `rsi` is a valid `ReturnSetInfo *`, `section` is NUL-terminated static bytes.
        unsafe { sift_r3_acct_put_row(rsi, section.as_ptr().cast::<c_char>(), leaf, bytes, eb) }
    })?;
    *total += bytes;
    Ok(())
}

fn add_segment(
    seg: *mut SiftColSegmentC,
    chunks: &mut [i64],
    dicts: &mut [i64],
    s: &mut SegSums,
) -> Result<(), SiftError> {
    // SAFETY: `seg` is an open `SiftColSegmentC`.
    let sr = unsafe { &*seg };
    // SAFETY: `sr.schema` and `sr.hdr` are valid pointers owned by `seg`.
    let sc = unsafe { &*sr.schema };
    // SAFETY: `sr.hdr` points to `SiftSegHeaderDataC`.
    let h = unsafe { &*(sr.hdr.cast::<SiftSegHeaderDataC>()) };
    let ncols = sc.ncols as usize;

    let mut chunk_total: i64 = 0;
    let mut dict_total: i64 = 0;

    for u in 0..sr.nsb {
        let mut len: u32 = 0;
        // SAFETY: `seg` is valid and `u < sr.nsb`.
        let rec = unsafe { cseg_unit_impl(seg, u, &mut len)? };
        // SAFETY: `SiftCUnitViewC` is a plain C-ABI POD struct; zeroed is a valid initial state.
        let mut v: SiftCUnitViewC = unsafe { core::mem::zeroed() };
        // SAFETY: `rec` has `len` bytes and `sr.schema` is valid.
        if !unsafe { sift_cunit_parse(rec, len, sr.schema, &mut v) } {
            return Err(corrupt_err(format!(
                "Unit {u} of segment {} does not parse.",
                sr.entry.seg_gen
            )));
        }
        for (c, chunk_c) in chunks.iter_mut().enumerate().take(ncols) {
            // SAFETY: `v.chunk_len` has `ncols` entries.
            let cl = i64::from(unsafe { *v.chunk_len.add(c) });
            if cl > 0 {
                *chunk_c += cl;
                chunk_total += cl;
            }
        }
    }

    for (c, dict_c) in dicts.iter_mut().enumerate().take(ncols) {
        let mut stored: u64 = 0;
        crate::guard::host_try(|eb_s| {
            // SAFETY: `seg` is valid and `c < ncols`.
            unsafe { sift_rs_cseg_dict_stored(seg, c as c_int, &mut stored, eb_s) }
        })?;
        *dict_c += stored as i64;
        dict_total += stored as i64;
    }

    // SAFETY: `sr.hdr` points to a valid `SiftSegHeaderData`.
    let stream_pages = unsafe { sift_r3_acct_hdr_stream_pages(sr.hdr.cast::<c_void>()) };
    let mut preagg_u: u64 = 0;
    let mut point_u: u64 = 0;
    let mut gorder_u: u64 = 0;
    let mut sets_u: u64 = 0;
    let mut runs_u: u64 = 0;
    let mut hlls_u: u64 = 0;
    crate::guard::host_try(|eb_s| {
        // SAFETY: `seg` is valid for all segment accounting helpers.
        unsafe { sift_rs_cseg_preagg_bytes(seg, &mut preagg_u, eb_s) }
    })?;
    crate::guard::host_try(|eb_s| {
        // SAFETY: `seg` is valid.
        unsafe { sift_rs_cseg_point_bytes(seg, &mut point_u, eb_s) }
    })?;
    crate::guard::host_try(|eb_s| {
        // SAFETY: `seg` is valid.
        unsafe { sift_rs_cseg_gorder_bytes(seg, &mut gorder_u, eb_s) }
    })?;
    crate::guard::host_try(|eb_s| {
        // SAFETY: `seg` is valid.
        unsafe { sift_rs_cseg_set_bytes(seg, &mut sets_u, eb_s) }
    })?;
    crate::guard::host_try(|eb_s| {
        // SAFETY: `seg` is valid.
        unsafe { sift_rs_cseg_run_bytes(seg, &mut runs_u, eb_s) }
    })?;
    crate::guard::host_try(|eb_s| {
        // SAFETY: `seg` is valid.
        unsafe { sift_rs_cseg_hll_bytes(seg, &mut hlls_u, eb_s) }
    })?;
    let (preagg_b, point_b, gorder_b, sets_b, runs_b, hlls_b) = (
        preagg_u as i64,
        point_u as i64,
        gorder_u as i64,
        sets_u as i64,
        runs_u as i64,
        hlls_u as i64,
    );
    let mut net_at: u64 = 0;
    let mut net_pages: u32 = 0;
    crate::guard::host_try(|eb_s| {
        // SAFETY: `seg` is valid.
        unsafe { sift_rs_cseg_net_pages(seg, &mut net_at, &mut net_pages, eb_s) }
    })?;

    s.preagg += preagg_b;
    s.unit_dir += (h.sections[SIFT_SEC_POSTINGS].len as i64) - chunk_total;
    s.point_dir += point_b;
    s.order_arrays += gorder_b;
    s.dict_other += (h.sections[SIFT_SEC_DICT].len as i64) - dict_total - point_b - gorder_b;
    s.sets += sets_b;
    s.runs += runs_b;
    s.hlls += hlls_b;
    s.zones += (h.sections[SIFT_SEC_DICTIDX].len as i64) - preagg_b - sets_b - runs_b - hlls_b;
    s.sbdir_schema += h.sections[SIFT_SEC_DOCMAP].len as i64;
    s.net += i64::from(net_pages) * (BLCKSZ as i64);
    let docmap_end = (h.sections[SIFT_SEC_DOCMAP].off + h.sections[SIFT_SEC_DOCMAP].len) as i64;
    s.page_overhead +=
        ((stream_pages - u64::from(net_pages)) as i64) * (BLCKSZ as i64) - docmap_end;
    s.headers += (1 + i64::from(h.live_npages)) * (BLCKSZ as i64);
    Ok(())
}

/// # Safety
/// `rel`, `rsi`, `cur_mcxt`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_f1_sections(
    rel: *mut c_void,
    rsi: *mut c_void,
    cur_mcxt: *mut HostMemCtx,
    only_gen: i64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut snap: *mut c_void = ptr::null_mut();
        let mut segs: *const SiftSegEntry = ptr::null();
        let mut nsegs: c_int = 0;
        crate::guard::host_try(|heb| {
            // SAFETY: `rel` is a valid open Relation.
            unsafe { sift_r3_acct_dir_read(rel, &mut snap, &mut segs, &mut nsegs, heb) }
        })?;

        let res: Result<(), SiftError> = (|| {
            // SAFETY: caller guarantees `segs` holds `nsegs as usize` readable elements when non-null.
            let entries = unsafe { crate::guard::opt_slice(segs, nsegs as usize) };
            let mut schema_ptr: *const crate::am_table_ffi::col_api::SiftColSchema = ptr::null();
            let mut chunks: Vec<i64> = Vec::new();
            let mut dicts: Vec<i64> = Vec::new();
            let mut sums = SegSums::default();

            for e in entries {
                if e.kind != SIFT_SEG_IMMUTABLE || (only_gen != 0 && (e.seg_gen as i64) != only_gen)
                {
                    continue;
                }
                // SAFETY: `rel`, `e`, `cur_mcxt` are valid.
                let seg = unsafe { cseg_open_impl(rel, e as *const SiftSegEntry, cur_mcxt)? };
                if schema_ptr.is_null() {
                    // SAFETY: `seg` is valid.
                    schema_ptr = unsafe { (*seg).schema };
                    // SAFETY: `schema_ptr` is valid.
                    let nc = unsafe { (*schema_ptr).ncols as usize };
                    chunks.resize(nc, 0);
                    dicts.resize(nc, 0);
                }
                let add_r = add_segment(seg, &mut chunks, &mut dicts, &mut sums);
                // SAFETY: `seg` was opened by `cseg_open_impl`.
                let close_r = unsafe { cseg_close_impl(seg) };
                add_r?;
                close_r?;
            }

            let mut total: i64 = 0;
            if !schema_ptr.is_null() {
                // SAFETY: `schema_ptr` points to schema allocated in `cur_mcxt`.
                let sc = unsafe { &*schema_ptr };
                let ncols = sc.ncols as usize;
                for c in 0..ncols {
                    let mut lname: *const c_char = ptr::null();
                    // SAFETY: `sc.cols` has `ncols` entries.
                    let def_ptr = unsafe { sc.cols.add(c).cast::<c_void>() };
                    crate::guard::host_try(|heb_n| {
                        // SAFETY: `rel` and `def_ptr` are valid.
                        unsafe { sift_r3_acct_leaf_name(rel, def_ptr, &mut lname, heb_n) }
                    })?;
                    emit_row(rsi, &mut total, b"chunks\0", lname, chunks[c])?;
                    if dicts[c] > 0 {
                        emit_row(rsi, &mut total, b"dict\0", lname, dicts[c])?;
                    }
                }
            }

            let entries: [(&[u8], i64, bool); 11] = [
                (b"unit_dir\0", sums.unit_dir, true),
                (b"point_dir\0", sums.point_dir, false),
                (b"order_arrays\0", sums.order_arrays, false),
                (b"dict_other\0", sums.dict_other, true),
                (b"zones\0", sums.zones, true),
                (b"preagg\0", sums.preagg, true),
                (b"sets\0", sums.sets, false),
                (b"runs\0", sums.runs, false),
                (b"sketches\0", sums.hlls, false),
                (b"net\0", sums.net, false),
                (b"sbdir_schema\0", sums.sbdir_schema, true),
            ];
            for (label, val, always) in entries {
                if always || val > 0 {
                    emit_row(rsi, &mut total, label, ptr::null(), val)?;
                }
            }
            emit_row(
                rsi,
                &mut total,
                b"page_overhead\0",
                ptr::null(),
                sums.page_overhead,
            )?;
            emit_row(rsi, &mut total, b"headers\0", ptr::null(), sums.headers)?;

            if only_gen != 0 {
                return Ok(());
            }
            let mut free_blocks: i64 = 0;
            let mut rel_blocks: i64 = 0;
            crate::guard::host_try(|heb_f| {
                // SAFETY: `rel` is valid.
                unsafe { sift_r3_acct_free_and_size(rel, &mut free_blocks, &mut rel_blocks, heb_f) }
            })?;
            emit_row(
                rsi,
                &mut total,
                b"free\0",
                ptr::null(),
                free_blocks * (BLCKSZ as i64),
            )?;
            let size = rel_blocks * (BLCKSZ as i64);
            let rem = size - total;
            emit_row(rsi, &mut total, b"other\0", ptr::null(), rem)?;
            Ok(())
        })();

        if !snap.is_null() {
            // SAFETY: `snap` was returned by `sift_r3_acct_dir_read`.
            unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
        }
        res
    })
}

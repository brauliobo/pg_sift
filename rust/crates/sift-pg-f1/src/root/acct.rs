//! Format 1 byte accounting (`src/col/f1/acct.c` cutover).

use crate::abi::pg_req::{RootArgument, RootFormat, RootOpen, RootPredicate, RootStats};
use crate::common::host_out;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;

use crate::abi::bm::{
    BLCKSZ, SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS,
    SIFT_SEG_IMMUTABLE, SiftSegHeaderDataC,
};

use crate::bm25::SiftSegEntry;
use crate::common::corrupt_err;
use crate::core::SiftCUnitViewC;
use crate::core::unit_read::sift_cunit_parse;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, ERRCODE_WRONG_OBJECT_TYPE, cur_mcxt, dir_read_snap, pg_error, rel_meta_info,
};
use crate::seg::SiftColSegmentC;
use crate::seg::dict_exports::sift_rs_cseg_dict_stored;
use crate::seg::net_exports::sift_rs_cseg_net_pages;
use crate::seg::pagg::{
    sift_rs_cseg_hll_bytes, sift_rs_cseg_preagg_bytes, sift_rs_cseg_run_bytes,
    sift_rs_cseg_set_bytes,
};
use crate::seg::seg_core::{cseg_close_impl, cseg_open_impl, cseg_unit_impl};
use crate::seg::seg_points_read::{sift_rs_cseg_gorder_bytes, sift_rs_cseg_point_bytes};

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

fn emit_row(
    rsi: *mut c_void,
    total: &mut i64,
    section: &'static [u8],
    leaf: *const c_char,
    bytes: i64,
) -> Result<(), SiftError> {
    let mut r = pg_leaf!(RootArgument; i32s_0: 1, p0: rsi, p1: section.as_ptr().cast_mut().cast(), p2: leaf.cast_mut().cast(), i64s_0: bytes);
    // SAFETY: `rsi` is a valid `ReturnSetInfo *`, `section` is NUL-terminated static bytes.
    unsafe { r.try_call()? };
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
        // SAFETY: `seg` is valid and `c < ncols`.
        unsafe { sift_rs_cseg_dict_stored(seg, c as c_int, &mut stored) }?;
        *dict_c += stored as i64;
        dict_total += stored as i64;
    }

    let mut r_sp = pg_leaf!(RootStats; i32s_0: 6, p0: sr.hdr.cast());
    // SAFETY: `sr.hdr` points to a valid `SiftSegHeaderData`.
    unsafe { r_sp.try_call()? };
    let stream_pages = r_sp.u64s_0;
    let mut preagg_u: u64 = 0;
    let mut point_u: u64 = 0;
    let mut gorder_u: u64 = 0;
    let mut sets_u: u64 = 0;
    let mut runs_u: u64 = 0;
    let mut hlls_u: u64 = 0;
    // SAFETY: `seg` is valid for all segment accounting helpers.
    unsafe { sift_rs_cseg_preagg_bytes(seg, &mut preagg_u) }?;
    // SAFETY: `seg` is valid.
    unsafe { sift_rs_cseg_point_bytes(seg, &mut point_u) }?;
    // SAFETY: `seg` is valid.
    unsafe { sift_rs_cseg_gorder_bytes(seg, &mut gorder_u) }?;
    // SAFETY: `seg` is valid.
    unsafe { sift_rs_cseg_set_bytes(seg, &mut sets_u) }?;
    // SAFETY: `seg` is valid.
    unsafe { sift_rs_cseg_run_bytes(seg, &mut runs_u) }?;
    // SAFETY: `seg` is valid.
    unsafe { sift_rs_cseg_hll_bytes(seg, &mut hlls_u) }?;
    let (preagg_b, point_b, gorder_b, sets_b, runs_b, hlls_b) = (
        preagg_u as i64,
        point_u as i64,
        gorder_u as i64,
        sets_u as i64,
        runs_u as i64,
        hlls_u as i64,
    );
    let mut net_at: u64 = 0;
    // SAFETY: `seg` is valid.
    let net_pages: u32 = host_out(0, |output, err| unsafe {
        sift_rs_cseg_net_pages(seg, &mut net_at, output, err)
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

unsafe fn col_f1_sections_impl(
    rel: *mut HostRel,
    rsi: *mut c_void,
    cur_mcxt: *mut HostMemCtx,
    only_gen: i64,
) -> Result<(), SiftError> {
    let (snap, segs, nsegs, _, _, _, _, _, _) = unsafe { dir_read_snap(rel, 0, false, false)? };

    let res: Result<(), SiftError> = (|| {
        // SAFETY: caller guarantees `segs` holds `nsegs as usize` readable elements when non-null.
        let entries = unsafe { crate::guard::opt_slice(segs, nsegs as usize) };
        let mut schema_ptr: *const crate::table::col::api::SiftColSchema = ptr::null();
        let mut chunks: Vec<i64> = Vec::new();
        let mut dicts: Vec<i64> = Vec::new();
        let mut sums = SegSums::default();

        for e in entries {
            if e.kind != SIFT_SEG_IMMUTABLE || (only_gen != 0 && (e.seg_gen as i64) != only_gen) {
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
                // SAFETY: `sc.cols` has `ncols` entries.
                let def_ptr = unsafe { sc.cols.add(c).cast::<c_void>() };
                let mut r_ln = pg_leaf!(RootFormat; i32s_0: 6, p0: rel.cast(), p2: def_ptr);
                // SAFETY: `rel` and `def_ptr` are valid.
                unsafe { r_ln.try_call()? };
                let lname: *const c_char = r_ln.p1.cast();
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
        let mut r_fr = pg_leaf!(RootStats; i32s_0: 0, p0: rel.cast());
        unsafe { r_fr.try_call()? };
        let free_blocks = r_fr.i64s_0;
        let mut r_nb = pg_leaf!(RootFormat; i32s_0: 14, p0: rel.cast());
        unsafe { r_nb.try_call()? };
        let rel_blocks = i64::from(r_nb.u32s_1);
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
        // SAFETY: `snap` was returned by `dir_read_snap`.
        unsafe { crate::execution_kernels::sift_dir_free(snap) };
    }
    res
}

unsafe fn run_sections_sql(
    fcinfo: *mut sift_abi::HostCallInfo,
    has_gen_arg: bool,
) -> Result<(), SiftError> {
    let mut r_arg = pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo.cast(), b0: true, b1: has_gen_arg);
    unsafe { r_arg.try_call()? };
    let relid = r_arg.u32s_0;
    let only_gen = if has_gen_arg { r_arg.i64s_0 } else { 0 };
    let mut r_op =
        pg_leaf!(RootOpen; i32s_0: 1, u32s_0: relid, i32s_2: ACCESS_SHARE_LOCK, b0: true);
    unsafe { r_op.try_call()? };
    let rel = r_op.p0;
    let res = (|| -> Result<(), SiftError> {
        let meta = unsafe { rel_meta_info(rel.cast())? };
        let ok = if meta.relkind == b'i' as c_char {
            meta.is_col_index
        } else if meta.relkind == b'r' as c_char {
            let mut r_tb = pg_leaf!(RootPredicate; i32s_0: 11, p0: rel);
            unsafe { r_tb.try_call()? };
            r_tb.b0
        } else {
            false
        };
        if !ok {
            let nm = unsafe { CStr::from_ptr(meta.name) }.to_str().unwrap_or("");
            return unsafe {
                pg_error(
                    ERRCODE_WRONG_OBJECT_TYPE,
                    &format!("\"{nm}\" is not a sift_col index or a sift_table"),
                    None,
                    None,
                )
            };
        }
        if meta.relkind == b'i' as c_char {
            let mut r_rq = pg_leaf!(RootOpen; i32s_0: 8, p0: rel, b0: true);
            unsafe { r_rq.try_call()? };
        }
        let mut r_ci = pg_leaf!(RootOpen; i32s_0: 8, u32s_0: meta.oid, b1: true);
        unsafe { r_ci.try_call()? };
        let mut r_srf = pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo.cast(), b5: true);
        unsafe { r_srf.try_call()? };
        let rsi = r_srf.p1;
        let mut r_nb = pg_leaf!(RootFormat; i32s_0: 14, p0: rel);
        unsafe { r_nb.try_call()? };
        if r_nb.u32s_1 != 0 {
            let cx = unsafe { cur_mcxt() };
            unsafe { col_f1_sections_impl(rel.cast(), rsi, cx, only_gen)? };
        }
        Ok(())
    })();
    let mut r_cl = pg_leaf!(RootOpen; i32s_0: 5, p0: rel, i32s_2: ACCESS_SHARE_LOCK);
    unsafe {
        let _ = r_cl.try_call();
    };
    res
}

/// Public C entrypoint `sift_col_f1_sections(PG_FUNCTION_ARGS)`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` values on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_sections(fcinfo: *mut sift_abi::HostCallInfo) -> u64 {
    unsafe {
        pg_result(ptr::null_mut(), || run_sections_sql(fcinfo, false));
    }
    0
}

/// Public C entrypoint `sift_test_col_sections(PG_FUNCTION_ARGS)`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` values on the stack.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_col_sections(fcinfo: *mut sift_abi::HostCallInfo) -> u64 {
    unsafe {
        pg_result(ptr::null_mut(), || run_sections_sql(fcinfo, true));
    }
    0
}

use crate::abi::bm::{BLCKSZ, SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS, SIFT_SEG_IMMUTABLE};
use crate::abi::pg_req::{RootArgument, RootFormat, RootStats};
use crate::bm25::SiftSegEntry;
use crate::common::corrupt_err;
use crate::core::SiftCUnitViewC;
use crate::root::pg_callbacks::{ERRCODE_WRONG_OBJECT_TYPE, cur_mcxt, dir_read_snap, pg_error, rel_meta_info};
use crate::seg::core::{cseg_close_impl, cseg_open_impl, cseg_unit};
use crate::seg::dict_exports::dict_stored;
use crate::seg::net_exports::net_pages;
use crate::seg::pagg::pagg_bytes;
use crate::seg::points_read::{gorder_bytes, point_bytes};
use crate::seg::segment::Segment;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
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
    rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo,
    total: &mut i64,
    section: &'static [u8],
    leaf: Option<&CStr>,
    bytes: i64,
) -> Result<(), SiftError> {
    let _r = unsafe {
        pg_leaf!(RootArgument; i32s_0: 1, p0: ptr::from_mut(rsi), p1: section.as_ptr().cast_mut(), p2: leaf.map_or(ptr::null(), CStr::as_ptr).cast_mut(), i64s_0: bytes)
            .try_run()?
    };
    *total += bytes;
    Ok(())
}
fn add_segment(seg: Segment<'_>, chunks: &mut [i64], dicts: &mut [i64], s: &mut SegSums) -> Result<(), SiftError> {
    unsafe {
        let (sc, h) = (&*seg.schema, &*(seg.hdr));
        let (ncols, mut chunk_total, mut dict_total) = (sc.ncols(), 0i64, 0i64);
        for u in 0..seg.nsb {
            let record = cseg_unit(seg, u)?;
            let mut v = SiftCUnitViewC::default();
            if !record.parse(&mut v) {
                return Err(corrupt_err(format!("Unit {u} of segment {} does not parse.", seg.entry.seg_gen)));
            }
            for (c, chunk_c) in chunks.iter_mut().enumerate().take(ncols) {
                let cl = i64::from(*v.chunk_len.add(c));
                if cl > 0 {
                    *chunk_c += cl;
                    chunk_total += cl;
                }
            }
        }
        for (c, dict_c) in dicts.iter_mut().enumerate().take(ncols) {
            let stored = dict_stored(seg, c as c_int)?;
            *dict_c += stored as i64;
            dict_total += stored as i64;
        }
        let r_sp = pg_leaf!(RootStats; i32s_0: 6, p0: seg.hdr).try_run()?;
        let stream_pages = r_sp.u64s_0;
        let pagg = pagg_bytes(seg)?;
        let point_u = point_bytes(seg)?;
        let gorder_u = gorder_bytes(seg)?;
        let (preagg_b, point_b, gorder_b, sets_b, runs_b, hlls_b) = (
            pagg.rest as i64,
            point_u as i64,
            gorder_u as i64,
            pagg.sets as i64,
            pagg.runs as i64,
            pagg.sketches as i64,
        );
        let (_net_at, net_pages) = net_pages(seg)?;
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
        s.page_overhead += ((stream_pages - u64::from(net_pages)) as i64) * (BLCKSZ as i64) - docmap_end;
        s.headers += (1 + i64::from(h.live_npages)) * (BLCKSZ as i64);
        Ok(())
    }
}
unsafe fn col_f1_sections_impl(
    rel: &HostRel,
    rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo,
    cur_mcxt: &HostMemCtx,
    only_gen: i64,
) -> Result<(), SiftError> {
    unsafe {
        let (snap, segs, nsegs, _, _, _, _, _, _) = dir_read_snap(rel, 0, false, false)?;
        let res: Result<(), SiftError> = (|| {
            let entries = crate::guard::opt_slice(segs, nsegs.max(0) as usize);
            let mut schema_ptr: *const crate::table::col::api::SiftColSchema = ptr::null();
            let mut chunks: Vec<i64> = Vec::new();
            let mut dicts: Vec<i64> = Vec::new();
            let mut sums = SegSums::default();
            for e in entries {
                if e.kind != SIFT_SEG_IMMUTABLE || (only_gen != 0 && (e.seg_gen as i64) != only_gen) {
                    continue;
                }
                let seg = cseg_open_impl(
                    rel.as_ptr(),
                    e as *const SiftSegEntry,
                    sift_pg_base::pg::context(cur_mcxt.as_ptr()),
                )?;
                if schema_ptr.is_null() {
                    schema_ptr = (*seg).schema;
                    let nc = (*schema_ptr).ncols();
                    chunks.resize(nc, 0);
                    dicts.resize(nc, 0);
                }
                let add_r = add_segment(Segment::from_raw(seg), &mut chunks, &mut dicts, &mut sums);
                let close_r = cseg_close_impl(seg);
                add_r?;
                close_r?;
            }
            let mut total = 0i64;
            if !schema_ptr.is_null() {
                let sc = &*schema_ptr;
                let ncols = sc.ncols();
                for c in 0..ncols {
                    let def_ptr = sc.cols_ptr().add(c).cast_mut().cast::<u8>();
                    let r_ln = pg_leaf!(RootFormat; i32s_0: 6, p0: rel.as_ptr(), p2: def_ptr).try_run()?;
                    let lname = (!r_ln.p1.is_null()).then(|| CStr::from_ptr(r_ln.p1.cast()));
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
                    emit_row(rsi, &mut total, label, None, val)?;
                }
            }
            emit_row(rsi, &mut total, b"page_overhead\0", None, sums.page_overhead)?;
            emit_row(rsi, &mut total, b"headers\0", None, sums.headers)?;
            if only_gen != 0 {
                return Ok(());
            }
            let r_fr = pg_leaf!(RootStats; i32s_0: 0, p0: rel.as_ptr()).try_run()?;
            let free_blocks = r_fr.i64s_0;
            let r_nb = pg_leaf!(RootFormat; i32s_0: 14, p0: rel.as_ptr()).try_run()?;
            let rel_blocks = i64::from(r_nb.u32s_1);
            emit_row(rsi, &mut total, b"free\0", None, free_blocks * (BLCKSZ as i64))?;
            let size = rel_blocks * (BLCKSZ as i64);
            let rem = size - total;
            emit_row(rsi, &mut total, b"other\0", None, rem)?;
            Ok(())
        })();
        if !snap.is_null() {
            crate::execution_kernels::sift_dir_free(snap.cast());
        }
        res
    }
}
unsafe fn run_sections_sql(
    fcinfo: sift_pg_base::pg::borrow::PgRef<'_, sift_abi::HostCallInfo>,
    has_gen_arg: bool,
) -> Result<(), SiftError> {
    unsafe {
        let r_arg = pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo.as_ptr(), b0: true, b1: has_gen_arg).try_run()?;
        let relid = r_arg.u32s_0;
        let only_gen = if has_gen_arg { r_arg.i64s_0 } else { 0 };
        let rel = super::pg_callbacks::relation_open(relid)?;
        let res = (|| -> Result<(), SiftError> {
            let meta = rel_meta_info(&rel)?;
            let ok = if meta.relkind == b'i' as c_char {
                meta.is_col_index
            } else if meta.relkind == b'r' as c_char {
                crate::pg::pg_try_call(|| crate::pg::externs::sift_tbl_is_table(rel.as_ptr()))?
            } else {
                false
            };
            if !ok {
                let nm = sift_pg_base::guard::cstr_or_empty(meta.name);
                return pg_error(
                    ERRCODE_WRONG_OBJECT_TYPE,
                    &format!("\"{nm}\" is not a sift_col index or a sift_table"),
                    None,
                    None,
                );
            }
            if meta.relkind == b'i' as c_char {
                crate::pg::pg_try_call(|| crate::bm25::bm25::sift_inspect_require_ready(rel.as_ptr()))?;
            }
            crate::pg::pg_try_call(|| crate::bm25::bm25::sift_check_inspect(meta.oid))?;
            let r_srf = pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo.as_ptr(), b5: true).try_run()?;
            let rsi = r_srf.p1;
            let r_nb = pg_leaf!(RootFormat; i32s_0: 14, p0: rel.as_ptr()).try_run()?;
            if r_nb.u32s_1 != 0 {
                let cx = cur_mcxt();
                col_f1_sections_impl(&rel, &mut *rsi.cast(), &*cx, only_gen)?;
            }
            Ok(())
        })();
        drop(rel);
        res
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_sections(fcinfo: *mut sift_abi::HostCallInfo) -> u64 {
    unsafe {
        pg_global::result(|| {
            let fc = sift_pg_base::pg::borrow::PgRef::from_raw(fcinfo)
                .ok_or_else(|| SiftError::invariant("missing fcinfo"))?;
            run_sections_sql(fc, false)
        })
    };
    0
}
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_col_sections(fcinfo: *mut sift_abi::HostCallInfo) -> u64 {
    unsafe {
        pg_global::result(|| {
            let fc = sift_pg_base::pg::borrow::PgRef::from_raw(fcinfo)
                .ok_or_else(|| SiftError::invariant("missing fcinfo"))?;
            run_sections_sql(fc, true)
        })
    };
    0
}

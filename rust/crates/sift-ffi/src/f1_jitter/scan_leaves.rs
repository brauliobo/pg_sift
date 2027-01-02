//! Scan, expression, fold, and delta leaf exports formerly in `postgres/am/col/jitter.c`.

use super::{F1Morsel, F1Open, SIFT_FORMAT_MAJOR, SiftSrcDictRaw, SiftStoreQualsRaw, open_morsel_cb, open_zone_cb};
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::{
    SiftAggFuseCohort, SiftAggGroup, SiftAggScanArm, SiftAggStarRun, SiftAggVexpr, SiftF1Scan, SiftTidBridge,
};
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgList, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::abi::handles::{sift_agg_vexpr_cover, sift_agg_vexpr_dup};
use sift_pg_agg_exec::vexpr::dkey::sift_vexpr_ctx_new;
use sift_pg_agg_plan::plan::expr::lower::sift_agg_vexpr_filter;
use sift_pg_agg_plan::plan::host::srcfold::{
    CSiftSrcFoldArgs, sift_srcfold_bounds, sift_srcfold_joins_none, sift_srcfold_range, sift_srcfold_set_into,
};
use sift_pg_agg_plan::plan::pb::exports::join::{sift_agg_json_exception_raise, sift_agg_json_exception_read};
use sift_pg_agg_plan::plan::qual::exports::sift_agg_json_payload_member;
use sift_pg_agg_plan::plan::star::run_exports::sift_agg_star_attr_pushes;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{externs as pg_externs, pg_try_eb, server as pg_server};
use sift_pg_base::sys::pg;
use sift_pg_col::am::index_api::{sift_col_am_oid, sift_col_index_oid_engine, sift_col_index_stale};
use sift_pg_col::am::index_options::{CSiftColIndexMeta, CSiftColIndexStats};
use sift_pg_col::fold_driver::{
    sift_srcfold_arms, sift_srcfold_count_chunk, sift_srcfold_drain, sift_srcfold_finish, sift_srcfold_heap_quals,
    sift_srcfold_new, sift_srcfold_open, sift_srcfold_run, sift_srcfold_scankey_quals, sift_srcfold_unmatched,
};
use sift_pg_f1::abi::src::SiftF1SrcC;
use sift_pg_f1::abi::ws::{SiftF1RangeC, SiftF1ScanC};
use sift_pg_f1::engine::pg::cube::{sift_f1_cube_begin, sift_f1_cube_set_group, sift_f1_sinks_begin};
use sift_pg_f1::engine::pg::src_docs::sift_f1_src_fetch_row;
use sift_pg_f1::engine::pg::src_jsonb::{sift_f1_src_bind_tests, sift_f1_src_tid_pages};
use sift_pg_f1::leaf::reader_exports::sift_f1_source_range;
use sift_pg_f1::root::rel_cache_api::sift_col_index_meta;
use sift_pg_f1::store::eng::{sift_f1_rel_close, sift_f1_tbl_owns};
use sift_pg_f1::store::page_edit::sift_f1_delta_ops;
use sift_pg_f1::store_run::par::F1ParScanC;
use sift_pg_f1::store_run::zone::sift_f1_spec_scan;
use sift_pg_f2_agg::ops_vtables::f1_jsonb_ops;
use sift_pg_runtime::crt::cachebudget_ops::sift_cache_delete_context;
use sift_pg_runtime::crt::host::memory_transactions::sift_mem_allocset_create;
use sift_pg_runtime::crt::host::misc::sift_default_btree_opclass;
use sift_pg_runtime::root::col::shape::{sift_col_shape_apply, sift_col_shape_test, sift_colw_alts};
use sift_pg_runtime::root::col::types::{
    sift_col_datum_values, sift_col_def_typid, sift_col_interval_lanes, sift_col_key_numeric, sift_col_lanes_interval,
    sift_col_nan_numeric, sift_col_numeric_image, sift_col_numeric_wide_key,
};

macro_rules! jitter_exports {
    ($($name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;)*) => {
        $(
            #[unsafe(no_mangle)]
            #[allow(unused_braces, unused_unsafe)]
            pub unsafe extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller upholds PostgreSQL FFI contract.
                unsafe { $body }
            }
        )*
    };
}

jitter_exports! {
    sift_pg_f1_dict_get(dict: *const u8, code: u64, len: *mut u32, buf: *mut c_char, out_result: *mut *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let d = &*dict.cast::<SiftSrcDictRaw>();
            *out_result = d.get.map_or(ptr::null_mut(), |f| f(d.gctx, code as u32, len, buf).cast_mut().cast());
        })
    };
    sift_pg_f1_numeric_input(txt: *const c_char, dst: *mut u8, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let d = pg::DirectFunctionCall3Coll(Some(pg::numeric_in), 0, txt.addr(), 0, (-1i32) as u32 as usize);
            let p = d as *mut u8;
            let len = pg::VARSIZE_ANY(p.cast());
            ptr::copy_nonoverlapping(p, dst, len);
            pg::pfree(p.cast());
            *out_result = len as u64;
        })
    };
    sift_pg_f1_col_lanes_interval(l0: i64, l1: i64, l2: i64, dst: *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let p = sift_col_lanes_interval(l0, l1, l2);
            ptr::copy_nonoverlapping(p.cast::<u8>(), dst, size_of::<pg::Interval>());
            pg::pfree(p.cast());
        })
    };
    sift_pg_f1_colw_alts(p: *const u8, alt: *mut u8, npred: *mut u8, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || *out_result = i64::from(sift_colw_alts(p.cast(), alt.cast(), npred.cast())) as u64)
    };
    sift_pg_f1_col_numeric_wide_key(scale: i64, value: u64, round: i64, hi: *mut i64, lo: *mut i64, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *out_result = i64::from(sift_col_numeric_wide_key(scale as c_int, value as usize, round as c_int, hi.as_mut(), lo.as_mut())) as u64;
        })
    };
    sift_pg_f1_col_datum_values(def: *const u8, value: u64, lanes: *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || sift_col_datum_values(def.cast(), value as usize, false, lanes.cast()))
    };
    sift_pg_f1_col_interval_lanes(value: u64, l0: *mut i64, l1: *mut i64, l2: *mut i64) -> () => {
        sift_col_interval_lanes(
            (value as usize as *const sift_host::sys_root_col_wire_types::PgInterval).as_ref(),
            l0.as_mut(),
            l1.as_mut(),
            l2.as_mut(),
        );
    };
    sift_pg_f1_col_numeric_image(value: u64, len: *mut u32, dscale: *mut i32, out_result: *mut *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || *out_result = sift_col_numeric_image(value as usize, len.as_mut(), dscale.as_mut()))
    };
    sift_pg_f1_col_shape_test(def: *const u8, typid: u64, op: i64, value: u64, mcxt: *mut HostMemCtx, p: *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || sift_col_shape_test(def.cast(), typid as u32, op as c_int, value as usize, mcxt, p.cast()))
    };
    sift_pg_f1_col_shape_apply(unit: *const u8, p: *const u8, sel: *mut u8, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *out_result = u64::from(sift_col_shape_apply(
                unit.cast::<sift_abi::handles::SiftColUnit>().as_ref(),
                p.cast::<sift_pg_runtime::root::col::abi::SiftColWTest>().as_ref(),
                sel.cast::<sift_pg_runtime::root::col::abi::SiftColSel>().as_mut(),
            ));
        })
    };
    sift_pg_f1_col_def_typid(desc: *const u8, def: *const u8, out_result: *mut u64) -> () => {
        *out_result = u64::from(sift_col_def_typid(desc.cast::<sift_abi::PgTupleDesc>().as_ref(), def.cast::<sift_pg_base::abi::sift_types::SiftColDef>().as_ref()));
    };
    sift_pg_f1_col_index_meta(p: *mut HostRel, memo: *mut u8, stats_out: *mut u8, out_num: *mut i64, out_ptr2: *mut *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let m = &*sift_col_index_meta(&*p, memo.cast::<sift_pg_f1::abi::ws::SiftColLeafMemoC>().as_mut()).cast::<CSiftColIndexMeta>();
            *out_num = i64::from(m.ncols);
            *out_ptr2 = m.cols.cast();
            ptr::copy_nonoverlapping((&raw const m.stats).cast::<u8>(), stats_out, size_of::<CSiftColIndexStats>());
        })
    };
    sift_pg_f1_get_rel_relkind(value: u64, is_table: bool, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let relid = value as u32;
            let rk = pg::get_rel_relkind(relid) as u8;
            let ok = if is_table {
                (rk == b'r' || rk == b'm') && sift_f1_tbl_owns(relid)
            } else {
                let am = sift_col_am_oid();
                am != 0 && pg::get_rel_relam(relid) == am && sift_col_index_oid_engine(relid) == SIFT_FORMAT_MAJOR && !sift_col_index_stale(relid)
            };
            *out_result = u64::from(ok);
        })
    };
    sift_pg_f1_table_relation_size(heap: *mut HostRel, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let rel = heap.cast::<pg::RelationData>();
            let sz = (*(*rel).rd_tableam).relation_size.map_or(0, |f| f(rel, pg::ForkNumber::MAIN_FORKNUM));
            *out_result = sz;
        })
    };
    sift_pg_f1_agg_vexpr_cover(p: *mut u8, p2: *mut u8, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let s = &mut *p.cast::<SiftF1SrcC<'_>>();
            let q = s.quals.map_or(ptr::null(), |r| r.as_ptr().cast::<SiftAggVexpr>());
            sift_agg_vexpr_cover(
                q.as_ref(),
                (&raw const s.r#in).cast::<sift_abi::handles::SiftAggInput>().as_ref(),
                p2.cast::<sift_pg_agg_exec::win::partsort::CSiftAggBatch>().as_ref(),
            );
            let vctx = s.vctx.map_or(ptr::null_mut(), |v| v.as_ptr());
            let kept = sift_agg_vexpr_filter(vctx.cast(), q.cast(), p2.cast(), s.mask.as_mut_ptr());
            *out_result = i64::from(kept) as u64;
        })
    };
    sift_pg_f1_f1_src_fetch_row(p: *mut u8, tag: u64, num: i64, values: *mut usize, attnos: *const i16, isnull: *mut bool, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let s = &mut *p.cast::<SiftF1SrcC<'_>>();
            if !sift_f1_src_fetch_row(s, tag) {
                *out_result = 0;
                return;
            }
            let fslot = s.fslot.map_or(ptr::null_mut(), |r| r.as_ptr().cast::<pg::TupleTableSlot>());
            for i in 0..num.max(0) as usize {
                *values.add(i) = pg::slot_getattr(fslot, i32::from(*attnos.add(i)), &mut *isnull.add(i));
            }
            *out_result = 1;
        })
    };
    sift_pg_f1_source_close(p: *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let s = &mut *p.cast::<SiftF1SrcC<'_>>();
            if let Some(fetch) = s.index_fetch {
                pg::table_index_fetch_end(fetch.as_ptr());
            }
            if let Some(es) = s.doc_estate {
                pg::FreeExecutorState(es.as_ptr().cast());
            }
            if let Some(slot) = s.fslot {
                pg::ExecDropSingleTupleTableSlot(slot.as_ptr().cast());
            }
            sift_f1_rel_close(&s.rels);
            sift_cache_delete_context(s.cx.as_ptr());
        })
    };
    sift_pg_f1_agg_vexpr_dup(p: *mut u8, p2: *const u8, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let s = &mut *p.cast::<SiftF1SrcC<'_>>();
            if !p2.is_null() {
                let dup = sift_agg_vexpr_dup(s.cx.as_ptr().as_mut(), p2.as_ref());
                s.quals = PgRef::from_raw(dup.cast());
            }
            *out_result = 0;
        })
    };
    sift_pg_f1_source_bind(p: *mut u8, p2: *const SiftF1ScanC, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let s = &mut *p.cast::<SiftF1SrcC<'_>>();
            let scan = &*p2;
            let heap = s.rels.heap.cast::<pg::RelationData>();
            s.fslot = PgRef::from_raw(pg::table_slot_create(heap, ptr::null_mut()).cast());
            if !s.r#in.is_table {
                s.index_fetch = PgRef::from_raw(pg::table_index_fetch_begin(heap));
            }
            s.vctx = ptr::NonNull::new(sift_vexpr_ctx_new(s.cx.as_ptr()).cast());
            if scan.keep.is_null() && s.tid_range {
                let pages = sift_f1_src_tid_pages(s);
                if let Some(src) = s.src.and_then(|r| PgRef::from_raw(r.as_ptr().cast())) {
                    (s.rd.select)(src, PgRef::from_raw(pages.cast_mut().cast()));
                }
            }
            sift_f1_src_bind_tests(s, scan);
        })
    };
    sift_pg_f1_col_nan_numeric(is_nan: bool, scale: i64, num: i64, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *out_result = if is_nan { sift_col_nan_numeric() } else { sift_col_key_numeric(scale as c_int, num) } as u64;
        })
    };
    sift_pg_f1_srcfold_range(flag: bool, quals: *const SiftAggVexpr, set: i64, idx: i64, bound: *mut u8, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let n = if flag {
                sift_srcfold_range(quals, set as c_int, idx as c_int, bound.cast())
            } else {
                sift_srcfold_bounds(quals, bound.cast())
            };
            *out_result = i64::from(n) as u64;
        })
    };
    sift_pg_f1_datum_get_jsonb_p(doc: u64, path: *const PgList, cx: *mut HostMemCtx, pay: *mut c_char, plen: *mut u32, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let jb = pg::pg_detoast_datum(doc as usize as *mut pg::varlena);
            let sz = pg::VARSIZE_ANY(jb.cast()) as u32;
            *out_result = u64::from(sift_agg_json_payload_member(jb.cast(), sz, path.cast(), cx.cast(), pay.cast(), plen));
        })
    };
    sift_pg_f1_agg_json_exception_raise(flag: bool, typid: u64, jsonb_cast: bool, pay: *const c_char, plen: u64, cx: *mut HostMemCtx, p: *mut u8, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            if flag {
                sift_agg_json_exception_raise(typid as u32, jsonb_cast, PgRef::from_raw(pay.cast_mut()), plen as u32, cx.as_ref());
                *out_result = 0;
            } else {
                let r = sift_agg_json_exception_read(
                    typid as u32,
                    jsonb_cast,
                    PgRef::from_raw(pay.cast_mut()),
                    plen as u32,
                    cx.as_ref(),
                    PgRef::from_raw(p.cast()),
                );
                *out_result = i64::from(r) as u64;
            }
        })
    };
    sift_pg_f1_fold_begin(p: *mut F1ParScanC<'static>, nview: u64, p2: *const u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let s = &mut *p;
            let is_table = s.index.is_none();
            let host = if is_table { s.heap } else { s.index }.map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut());
            let q = s.quals.map(|r| &*r.as_ptr().cast::<SiftStoreQualsRaw>());
            let quals = if is_table {
                q.map_or(ptr::null_mut(), |qr| qr.clauses)
            } else {
                sift_srcfold_scankey_quals(host, s.keys.map_or(ptr::null_mut(), |k| k.as_ptr()), s.nkeys)
            };
            let emit_fn: Option<unsafe extern "C" fn(*mut core::ffi::c_void, *const sift_pg_col::host::types::agg::CSiftBatchSel, *const *mut sift_pg_col::host::types::agg::CSiftVec, *const *mut sift_pg_col::host::types::agg::CSiftVec)> =
                s.emit.map(|f| core::ptr::read((&raw const f).cast()));
            let a = CSiftSrcFoldArgs {
                spec: (s.spec as *const sift_pg_base::abi::agg_types::CSiftAggSpec).cast(),
                group: ptr::null_mut(),
                stats: s.stats.map_or(ptr::null_mut(), |r| r.as_ptr().cast()),
                star: s.star.map_or(ptr::null_mut(), |r| r.as_ptr()),
                rows: ptr::null_mut(),
                gate: ptr::null(),
                emit: emit_fn,
                emit_arg: s.emit_arg.map_or(ptr::null_mut(), |a| a.as_ptr()),
                host,
                is_table,
                quals,
                estate: if is_table { q.map_or(ptr::null_mut(), |qr| qr.estate) } else { ptr::null_mut() },
            };
            let ks = sift_f1_spec_scan(Some(&s.key_scan), &*(s.spec as *const _ as *const sift_abi::handles::SiftAggSpec));
            s.view = if nview > 0 { ptr::NonNull::new(p2.cast_mut().cast()) } else { None };
            let fcx = sift_mem_allocset_create(s.cx.as_ptr(), c"sift f1 parallel fold".as_ptr());
            s.fold = ptr::NonNull::new(sift_srcfold_new((&raw const a).cast::<sift_abi::handles::SiftSrcFoldArgs>().as_ref(), fcx.as_ref()));
            s.cube = if s.star.is_some() {
                None
            } else {
                let ca = CSiftSrcFoldArgs { group: ptr::null_mut(), star: ptr::null_mut(), rows: ptr::null_mut(), gate: ptr::null(), emit: None, emit_arg: ptr::null_mut(), ..a };
                ptr::NonNull::new(sift_f1_cube_begin(&*(&raw const ca).cast(), Some(&ks), s.cx.as_ptr().as_ref()).cast())
            };
        })
    };
    sift_pg_f1_fold_range(p: *mut F1ParScanC<'static>, first: u64, value: u64, into: *mut SiftAggGroup, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let s = &mut *p;
            let cube = if !into.is_null() { s.cube.map_or(ptr::null(), |c| c.as_ptr()) } else { ptr::null() };
            let mut m = F1Morsel {
                s: ptr::from_ref(s),
                range: SiftF1RangeC { view: s.view.map_or(ptr::null(), |v| v.as_ptr()), sb_lo: first as u32, sb_hi: (first as u32).wrapping_add(value as u32) },
                cube,
            };
            let fold = s.fold.map_or(ptr::null_mut(), |f| f.as_ptr());
            if !sift_srcfold_joins_none(fold) {
                if !m.cube.is_null() {
                    sift_f1_cube_set_group(m.cube.cast_mut().cast::<sift_abi::handles::SiftF1UnitSink>().as_mut(), into.as_ref());
                }
                sift_srcfold_set_into(fold, into);
                if s.src.is_none() {
                    let cb_ptr: *const u8 = open_morsel_cb as *const u8;
                    let open_fn: sift_pg_col::fold_driver::SiftSrcOpen = core::ptr::read((&raw const cb_ptr).cast());
                    s.src = ptr::NonNull::new(sift_srcfold_open(fold.as_ref(), open_fn, (&raw mut m).cast::<sift_abi::handles::SiftSrcOpenArg>().as_ref()));
                } else if let Some(src) = s.src {
                    sift_f1_source_range(PgRef::from_raw(src.as_ptr()), Some(&m.range), m.cube.as_ref());
                }
                if let Some(src) = s.src {
                    sift_srcfold_drain(fold.as_ref(), src.as_ptr().as_ref());
                }
            }
        })
    };
    sift_pg_f1_fold_unmatched(p: *mut F1ParScanC<'static>, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            if let Some(fold) = (*p).fold {
                sift_srcfold_unmatched(fold.as_ptr().as_ref());
            }
        })
    };
    sift_pg_f1_fold_close(p: *mut F1ParScanC<'static>, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let s = &mut *p;
            if let Some(src) = s.src {
                let close = (*src.as_ptr().cast::<sift_pg_f1::abi::src::SiftAggSourceC>()).close;
                if !close.is_null() {
                    let close_fn: unsafe extern "C" fn(*mut sift_abi::handles::SiftAggSource) = core::ptr::read((&raw const close).cast());
                    close_fn(src.as_ptr());
                }
            }
            sift_cache_delete_context(s.cx.as_ptr());
        })
    };
    sift_pg_f1_parallel_open(cx: *mut HostMemCtx, heap: *mut HostRel, indexqual: *const PgList, out_result: *mut *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let old = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let q = pg_server::MemoryContextAllocZero(pg_externs::CurrentMemoryContext, size_of::<SiftStoreQualsRaw>()).cast::<SiftStoreQualsRaw>();
            (*q).clauses = sift_srcfold_heap_quals(heap, indexqual);
            drop(old);
            *out_result = q.cast();
        })
    };
    sift_pg_f1_parallel_context(args: *mut *mut u8, flag: bool, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let nc_raw = *args.add(9);
            let nc: Option<unsafe extern "C" fn(*mut u8, *mut *const SiftTidBridge) -> bool> = if nc_raw.is_null() {
                None
            } else {
                Some(core::ptr::read((&raw const nc_raw).cast()))
            };
            let fa = CSiftSrcFoldArgs {
                spec: (*args).cast(),
                group: (*args.add(1)).cast(),
                stats: (*args.add(5)).cast(),
                star: (*args.add(6)).cast(),
                rows: ptr::null_mut(),
                gate: ptr::null(),
                emit: None,
                emit_arg: ptr::null_mut(),
                host: (*args.add(2)).cast(),
                is_table: flag,
                quals: (*args.add(3)).cast(),
                estate: (*args.add(4)).cast(),
            };
            let cx = sift_mem_allocset_create(pg_externs::CurrentMemoryContext, c"sift f1 zone scan".as_ptr());
            let mut scan = sift_f1_spec_scan((*args.add(8)).cast::<SiftF1ScanC>().as_ref(), &*(*args).cast::<sift_abi::handles::SiftAggSpec>());
            let cube = if nc.is_none() { sift_f1_sinks_begin(&*(&raw const fa).cast(), Some(&scan), &*cx).cast() } else { ptr::null() };
            let mut o = F1Open { cx, snap: (*args.add(7)).cast(), scan: &raw const scan, cube };
            let fcx = sift_mem_allocset_create(cx, c"sift f1 zone fold".as_ptr());
            let f = sift_srcfold_new((&raw const fa).cast::<sift_abi::handles::SiftSrcFoldArgs>().as_ref(), fcx.as_ref());
            let cb_ptr: *const u8 = open_zone_cb as *const u8;
            let open_fn: sift_pg_col::fold_driver::SiftSrcOpen = core::ptr::read((&raw const cb_ptr).cast());
            let mut bridge: *const SiftTidBridge = ptr::null();
            if let Some(next_chunk) = nc {
                while next_chunk(*args.add(10), &mut bridge) {
                    sift_srcfold_count_chunk((*args.add(5)).cast::<sift_abi::handles::SiftAggScanStats>().as_mut(), bridge.as_ref());
                    scan.bridge = bridge.cast();
                    o.scan = &raw const scan;
                    sift_srcfold_run(f.as_ref(), open_fn, (&raw mut o).cast::<sift_abi::handles::SiftSrcOpenArg>().as_ref());
                }
            } else {
                sift_srcfold_run(f.as_ref(), open_fn, (&raw mut o).cast::<sift_abi::handles::SiftSrcOpenArg>().as_ref());
            }
            sift_srcfold_finish(f.as_ref());
            sift_pg_base::pg::mcxt::pg_mcxt_delete(cx);
        })
    };
    sift_pg_f1_parallel_scan(p: *mut HostSnap, p2: *const SiftF1Scan, cohort: *mut SiftAggFuseCohort, p3: *const SiftAggScanArm, p4: *mut HostRel, heap: *mut HostRel, keys: *mut pg::ScanKeyData, nkeys: i64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let cx = sift_mem_allocset_create(pg_externs::CurrentMemoryContext, c"sift f1 zone arms".as_ptr());
            let mut o = F1Open { cx, snap: p, scan: p2.cast(), cube: ptr::null() };
            let quals = if !p4.is_null() { sift_srcfold_scankey_quals(p4, keys, nkeys as c_int) } else { ptr::null_mut() };
            let common = CSiftSrcFoldArgs {
                spec: ptr::null(),
                group: ptr::null_mut(),
                stats: ptr::null_mut(),
                star: ptr::null_mut(),
                rows: ptr::null_mut(),
                gate: ptr::null(),
                emit: None,
                emit_arg: ptr::null_mut(),
                host: if !p4.is_null() { p4 } else { heap },
                is_table: p4.is_null(),
                quals,
                estate: ptr::null_mut(),
            };
            let cb_ptr: *const u8 = open_zone_cb as *const u8;
            let open_fn: sift_pg_col::fold_driver::SiftSrcOpen = core::ptr::read((&raw const cb_ptr).cast());
            sift_srcfold_arms(
                cohort.as_mut(),
                p3.as_ref(),
                (&raw const common).cast::<sift_abi::handles::SiftSrcFoldArgs>().as_ref(),
                open_fn,
                (&raw mut o).cast::<sift_abi::handles::SiftSrcOpenArg>().as_mut(),
            );
            sift_pg_base::pg::mcxt::pg_mcxt_delete(cx);
        })
    };
    sift_pg_f1_key_leaf(indexoid: u64, attno: i64, name: *mut c_char, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let path = pg_server::lappend(ptr::null_mut(), pg::makeString(name).cast());
            let kl: unsafe extern "C" fn(u32, bool, i16, *mut PgList) -> c_int = core::ptr::read((&raw const f1_jsonb_ops.key_leaf).cast());
            let leaf = kl(indexoid as u32, false, attno as i16, path);
            *out_result = i64::from(leaf) as u64;
        })
    };
    sift_pg_f1_agg_star_attr_pushes(star: *const SiftAggStarRun, att: *mut c_int, push: *mut u8, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            const MAX_K: usize = 8 * 4;
            let mut key = [0 as c_int; MAX_K];
            let mut xdim = [ptr::null(); MAX_K];
            let mut dim = [ptr::null(); MAX_K];
            let n = sift_agg_star_attr_pushes(star.cast(), att, xdim.as_mut_ptr(), dim.as_mut_ptr(), key.as_mut_ptr(), push.cast());
            *out_result = i64::from(n) as u64;
        })
    };
    sift_pg_f1_default_btree_opclass(typid: u64, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let tid = typid as u32;
            let opc = if tid != 0 { sift_default_btree_opclass(tid) } else { 0 };
            *out_result = u64::from(if opc != 0 { pg::get_opclass_family(opc) } else { 0 });
        })
    };
    sift_pg_f1_delta_open(p: *mut SiftF1SrcC<'_>, range: *const u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || if let Some(f) = sift_f1_delta_ops.open { f((&raw mut (*p).delta).cast(), range.cast()) })
    };
    sift_pg_f1_delta_next(p: *mut SiftF1SrcC<'_>, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || *out_result = u64::from(sift_f1_delta_ops.next.is_some_and(|f| !f((&raw mut (*p).delta).cast()).is_null())))
    };
    sift_pg_f1_delta_changes(p: *mut SiftF1SrcC<'_>, sb: u64, out_result: *mut *mut u8, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || *out_result = sift_f1_delta_ops.changes.map_or(ptr::null_mut(), |f| f(p.cast(), sb as u32).cast_mut().cast()))
    };
    sift_pg_f1_delta_close(p: *mut SiftF1SrcC<'_>, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || if let Some(f) = sift_f1_delta_ops.close { f((&raw mut (*p).delta).cast()) })
    };
}

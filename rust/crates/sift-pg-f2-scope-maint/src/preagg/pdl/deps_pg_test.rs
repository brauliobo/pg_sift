//! Testing-only PostgreSQL leaf helpers ported from `postgres/buf/derived/deps.c`.

use super::deps_pg::sift_derived_request_keys;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::{HostCallInfo, HostRel};
use sift_host::{SiftError, SqlState};
use sift_pg_base::guard::{cstr_or_empty, opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::error::pg_ereport;
use sift_pg_base::pg::{externs as pge, pg_try_call, server as pgs};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg;

static PDL_PAGES_READ: AtomicU64 = AtomicU64::new(0);
static PDL_RECORDS_READ: AtomicU64 = AtomicU64::new(0);
static PDL_DEPS_SCANS: AtomicU64 = AtomicU64::new(0);
static PDL_DEPS_HITS: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" {
    static mut sift_test_derived_entity_batches: c_int;
    static mut sift_test_granule_dir_loads: u64;
    static mut sift_compact_dict_remap: c_int;
    static mut sift_compact_fold: *const c_void;
    static mut sift_test_compact_delete: c_int;
    static mut sift_test_compact_delete_xid: bool;
    static mut sift_vacuum_parallel_workers: c_int;
}

unsafe extern "C-unwind" fn pdl_retired_reset_cb(arg: *mut c_void) {
    unsafe {
        let p = arg.cast::<u64>();
        *p = (*p).wrapping_sub(1);
    }
}

pub(super) fn sift_pdl_pg_palloc_object(p0: *mut c_void, p1: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            let cb = pg::palloc(size_of::<pg::MemoryContextCallback>()).cast::<pg::MemoryContextCallback>();
            *cb = pg::MemoryContextCallback { func: Some(pdl_retired_reset_cb), arg: p1, next: ptr::null_mut() };
            pge::MemoryContextRegisterResetCallback(p0.cast(), cb.cast());
        })
    }
}

pub(super) fn sift_pdl_pg_tuple_result(
    p0: *mut HostCallInfo,
    p1: *const u64,
    p2: *const bool,
) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| {
            let mut td: pg::TupleDesc = ptr::null_mut();
            let tc = pg::get_call_result_type(p0.cast(), ptr::null_mut(), &raw mut td);
            if tc != pg::TYPEFUNC_COMPOSITE {
                pg_ereport(pg::ERROR, SqlState::new(b"XX000"), "return type must be a row type", None);
            }
            let tup = pg::heap_form_tuple(td, p1.cast::<usize>().cast_mut(), p2.cast_mut());
            (*tup).t_data as usize as u64
        })
    }
}

pub(super) fn sift_pdl_pg_f2t_srf_begin(p0: *mut HostCallInfo) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| {
            pgs::InitMaterializedSRF(p0, 0);
            (*p0.cast::<pg::FunctionCallInfoBaseData>()).resultinfo as usize as u64
        })
    }
}

pub(super) fn sift_pdl_pg_f2t_srf_put(p0: *mut c_void, p1: *const u64, p2: *const bool) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            let rsi = &*p0.cast::<pg::ReturnSetInfo>();
            pg::tuplestore_putvalues(rsi.setResult, rsi.setDesc, p1.cast::<usize>(), p2);
        })
    }
}

pub(super) fn sift_pdl_pg_f2t_record_result(
    p0: *mut HostCallInfo,
    p1: *const u64,
    p2: *const bool,
) -> Result<u64, SiftError> {
    sift_pdl_pg_tuple_result(p0, p1, p2)
}

pub(super) fn sift_pdl_pg_f2t_find_parts(
    i1: i64,
    i2: i64,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
) -> Result<(i64, *mut c_void), SiftError> {
    unsafe {
        pg_try_call(|| {
            let mut n: c_int = 0;
            let parts = sift_pg_f2_storage_maint::storage::test_sql::common_capi::f2t_find_parts(
                p1.cast::<HostRel>().as_mut(),
                p0.cast::<HostCallInfo>().as_mut(),
                i1 as c_int,
                i2 as c_int,
                Some(&mut n),
                p2.cast::<sift_pg_table::types::CSiftPartitionEntry>().as_mut(),
            );
            (i64::from(n), parts.cast())
        })
    }
}

pub(super) fn sift_pdl_pg_f2t_find_gen(i1: i64, p0: *mut c_void, u0: u64) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| {
            let parts = PgRef::from_raw(p0.cast());
            sift_pg_f2_storage_maint::storage::test_sql::common_capi::f2t_find_gen(parts, i1 as c_int, u0) as usize
                as u64
        })
    }
}

pub(super) fn sift_pdl_pg_f2t_compact_gens(
    p0: *mut HostCallInfo,
    p1: *mut HostRel,
) -> Result<(i64, *mut c_void), SiftError> {
    unsafe {
        pg_try_call(|| {
            if sift_pg_col::am::index_api::sift_col_is_index(p1)
                && sift_pg_col::am::index_api::sift_col_format_major(p1.as_ref()) != 2
            {
                let name = cstr_or_empty(pge::sift_r3_host_rel_name(p1));
                pg_ereport(
                    pg::ERROR,
                    SqlState::new(b"0A000"),
                    &format!("sift_col index \"{name}\" is not in format major 2"),
                    Some("Run REINDEX INDEX to rebuild it in format major 2."),
                );
            }
            sift_pdl_pg_f2t_require_nonnull_inner(1, p0, c"part_id".as_ptr());
            let mut ng: c_int = 0;
            let gens =
                sift_pg_f2_storage_maint::storage::test_sql::common_capi::f2t_arg_gens(p0.as_mut(), 3, Some(&mut ng));
            (i64::from(ng), gens.cast())
        })
    }
}

pub(super) fn sift_pdl_pg_f2t_spec(p0: *mut HostRel, p1: *mut c_void, u0: u64, u1: u64) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            let out = p1.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftPartSpec>();
            if u0 != 0 {
                *out = (*sift_pg_f2_storage::storage::root::rel::rel::sift_f2_rel(p0)).spec;
            } else {
                *out = sift_pg_f2_storage_maint::storage::test_sql::common_capi::f2t_spec(u1 != 0);
            }
        })
    }
}

pub(super) fn sift_pdl_pg_f2t_arg_bound(i1: i64, p0: *mut HostCallInfo, p1: *mut u8) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_pg_f2_storage_maint::storage::test_sql::common_capi::f2t_arg_bound(
                p0.as_mut(),
                i1 as c_int,
                p1.cast::<[u8; sift_abi::format::SIFT_BOUND_BYTES]>().as_mut(),
            ) as usize as u64
        })
    }
}

unsafe fn sift_pdl_pg_f2t_require_nonnull_inner(argno: c_int, fc: *mut HostCallInfo, what: *const c_char) {
    unsafe {
        let base = fc.cast::<pg::FunctionCallInfoBaseData>();
        let args = (&raw const (*base).args).cast::<pg::NullableDatum>();
        if (*args.add(argno as usize)).isnull {
            let w = cstr_or_empty(what);
            pg_ereport(pg::ERROR, SqlState::new(b"22004"), &format!("sift: {w} must not be null"), None);
        }
    }
}

pub(super) fn sift_pdl_pg_f2t_require_nonnull(
    i1: i64,
    p0: *mut HostCallInfo,
    p1: *const c_char,
) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| sift_pdl_pg_f2t_require_nonnull_inner(i1 as c_int, p0, p1)) }
}

pub(super) fn sift_pdl_pg_test_for_each_part(
    p0: *mut HostRel,
    p1: *mut c_void,
    p2: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            let f: unsafe extern "C" fn(
                *mut HostRel,
                u64,
                *const crate::shared::store::abi::SiftPartDesc,
                *mut c_void,
            ) = if !p1.is_null() {
                ptr::read((&raw const p1).cast())
            } else {
                crate::preagg::pdl::test_sql::sift_rs_pdl_test_list_visit_desc
            };
            crate::preagg::api::test_stats::sift_test_for_each_part(p0, f, p2);
        })
    }
}

pub(super) fn sift_pdl_pg_construct_array_builtin(i1: i64, p0: *mut c_void, u0: u64) -> Result<u64, SiftError> {
    unsafe { pg_try_call(|| pg::construct_array_builtin(p0.cast(), i1 as c_int, u0 as u32) as usize as u64) }
}

pub(super) fn sift_pdl_pg_test_text(i1: i64, p0: *const c_char) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| {
            let t = if i1 >= 0 { pg::cstring_to_text_with_len(p0, i1 as c_int) } else { pg::cstring_to_text(p0) };
            t as usize as u64
        })
    }
}

pub(super) fn sift_pdl_pg_palloc(p0: *mut c_void, u0: u64) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| {
            let total = 4 + (u0 as usize);
            let b = pg::palloc(total).cast::<u8>();
            opt_slice_mut(b, 4).copy_from_slice(&((total as u32) << 2).to_ne_bytes());
            if u0 > 0 && !p0.is_null() {
                opt_slice_mut(b.add(4), u0 as usize).copy_from_slice(opt_slice(p0.cast::<u8>(), u0 as usize));
            }
            b as usize as u64
        })
    }
}

pub(super) fn sift_pdl_pg_compact_candidates(i1: i64, p0: *mut c_void) -> Result<(i64, *mut c_void), SiftError> {
    unsafe {
        pg_try_call(|| {
            let mut nc: c_int = 0;
            let res = sift_pg_f2_storage::storage::compact::runner::plan_api::sift_compact_candidates(
                p0.cast(),
                i1 as c_int,
                &mut nc,
            );
            (i64::from(nc), res.cast())
        })
    }
}

pub(super) fn sift_pdl_pg_compact_hot_cut(
    i1: i64,
    p0: *mut HostRel,
    p1: *mut c_void,
    p2: *mut c_void,
    p3: *mut c_void,
    p4: *mut c_void,
    u1: u64,
    u2: u64,
    u3: u64,
) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| {
            let cut = if u2 != 0 {
                let hc = sift_pg_f2_storage::storage::part::prune::sift_f2_hot_cut(
                    sift_pg_f2_storage::storage::root::rel::rel::sift_f2_rel(p0).cast(),
                );
                sift_pg_table::types::CCompactCut {
                    slot: 0,
                    at: hc,
                    tier: true,
                    epoch_kind: 0,
                    epoch_mult: 1,
                    time_unit: 0,
                    ..Default::default()
                }
            } else if u1 != 0 {
                sift_pg_f2_storage::storage::part::prune::sift_f2_rel_cut(
                    sift_pg_f2_storage::storage::root::rel::rel::sift_f2_rel(p0).cast(),
                )
            } else {
                sift_pg_table::types::CCompactCut {
                    slot: 0,
                    at: i64::MIN,
                    tier: true,
                    epoch_kind: 0,
                    epoch_mult: 1,
                    time_unit: 0,
                    ..Default::default()
                }
            };
            let horizon = (sift_pg_f2_storage::host::bindings().crt.sift_horizon)(p0).value;
            u64::from(sift_pg_f2_storage::storage::compact::runner::compact_api::sift_partition_compact_opts(
                p0,
                u3,
                p1.cast(),
                p2.cast(),
                i1 as c_int,
                p3.cast(),
                ptr::read((&raw const cut).cast()),
                horizon,
                sift_pg_f2_storage::storage::abi::consts::SIFT_COMPACT_TRY_JOIN,
                false,
                false,
                false,
                p4.cast(),
            ))
        })
    }
}

pub(super) fn sift_pdl_pg_compact_test_delete_aborted(
    i1: i64,
    p0: *mut HostRel,
    p1: *mut c_void,
    u0: u64,
    u1: u64,
) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            let f2 = sift_pg_f2_storage::storage::root::rel::rel::sift_f2_rel(p0);
            sift_pg_f2_storage::storage::compact::runner::adopt_api::sift_compact_test_delete_aborted(
                &*p0,
                u0,
                p1.cast::<sift_f2_manifest::bounds::BoundBytes>().as_ref(),
                u1,
                &(*f2).spec,
                i1 as c_int,
            );
        })
    }
}

pub(super) fn sift_pdl_pg_test_index(
    i1: i64,
    p0: *mut HostRel,
    p1: *mut c_void,
) -> Result<(i64, *mut c_void), SiftError> {
    unsafe {
        pg_try_call(|| {
            let cut = if sift_pg_col::am::index_api::sift_col_is_index(p0)
                && sift_pg_col::am::index_api::sift_col_format_major(p0.as_ref()) == 2
            {
                sift_pg_f2_storage::storage::part::prune::sift_f2_rel_cut(
                    sift_pg_f2_storage::storage::root::rel::rel::sift_f2_rel(p0).cast(),
                )
            } else {
                sift_pg_table::types::CCompactCut {
                    slot: 0,
                    at: i64::MIN,
                    tier: true,
                    epoch_kind: 0,
                    epoch_mult: 1,
                    time_unit: 0,
                    ..Default::default()
                }
            };
            let mut ng: c_int = 0;
            let budget = ((sift_pg_f2_storage::host::bindings().crt.sift_mem_maint_kb)() as u64) * 1024 / 4;
            let res = sift_pg_f2_storage::storage::compact::runner::plan_api::sift_compact_plan_cut(
                p1.cast(),
                i1 as c_int,
                budget,
                Some(&*(&raw const cut).cast()),
                Some(&mut ng),
            );
            (i64::from(ng), res.cast())
        })
    }
}

pub(super) fn sift_pdl_pg_f4_datum_wide(u0: u64, u1: u64, u2: u64) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| {
            let da = f64::from_bits(u0);
            let db = f64::from_bits(u1);
            let dr = if u2 != 0 {
                let fa = (da as f32).to_bits() as usize;
                let fb = (db as f32).to_bits() as usize;
                let d = pg::DirectFunctionCall2Coll(Some(pg::float4pl), pg::InvalidOid, fa, fb);
                sift_pg_agg_plan::plan::bridge::support::sift_f4_datum_wide(d)
            } else {
                let d = pg::DirectFunctionCall2Coll(Some(pg::float8pl), pg::InvalidOid, u0 as usize, u1 as usize);
                f64::from_bits(d as u64)
            };
            dr.to_bits()
        })
    }
}

pub(super) fn sift_pdl_pg_test_spec(i1: i64, p0: *mut HostRel) -> Result<(u64, u64), SiftError> {
    unsafe {
        pg_try_call(|| {
            const F2_NCOLS: usize = 2;
            const FROZEN_XID: u32 = 2;
            let mut sp = sift_pg_f2_storage_maint::storage::test_sql::common_capi::f2t_spec(false);
            sp.time_col = 1;
            let rb = crate::host::sift_rowbuf_new(&raw const sp);
            for i in 0..(i1 as c_int) {
                let mut cells: [sift_pg_base::abi::sift_types::CSiftCell; F2_NCOLS] =
                    [FromZeros::new_zeroed(); F2_NCOLS];
                let mut key = [0u8; sift_abi::format::SIFT_BOUND_BYTES];
                cells[0].i = i64::from(i);
                cells[1].s = c"".as_ptr();
                cells[1].slen = 0;
                sift_pg_f2_storage_maint::storage::test_sql::common_capi::f2t_key(i64::from(i), Some(&mut key));
                let tid = sift_pg_f2_storage_maint::storage::test_sql::common_capi::f2t_tid(0, i);
                sift_pg_f2_storage::storage::l0::rowbuf::api::sift_rowbuf_add(
                    &mut *rb,
                    tid,
                    FROZEN_XID,
                    0,
                    0,
                    Some(&key),
                    cells.as_ptr(),
                    ptr::null(),
                );
            }
            sift_pg_f2_storage::storage::l0::rowbuf_sort::sift_rowbuf_sort(rb, &raw const sp);
            let mut cols: [sift_pg_agg_abi::f1_core_wide::CColIn; F2_NCOLS] = [FromZeros::new_zeroed(); F2_NCOLS];
            let r = crate::host::sift_rowbuf_rows(&*rb, &mut cols, &sp);
            let r = match r {
                Ok(rows) => rows,
                Err(_) => {
                    pg_ereport(pg::ERROR, SqlState::new(b"XX000"), "sift_rowbuf_rows failed", None);
                    return (0, 0);
                }
            };
            let part_gen = pge::sift_manifest_new_gen(p0, 1) as u32;
            let d = sift_pg_col::gran::chunk_api::sift_part_write_rows(
                p0,
                1,
                u64::from(part_gen),
                1,
                2,
                (&raw const r).cast(),
            );
            (u64::from(d.header_blk), u64::from(part_gen))
        })
    }
}

pub(super) fn sift_pdl_dependency_stats(p0: *mut u64, p1: *const c_void) -> u64 {
    unsafe {
        let out = opt_slice_mut(p0, 2);
        out[0] = PDL_DEPS_SCANS.load(Ordering::Relaxed);
        out[1] = PDL_DEPS_HITS.load(Ordering::Relaxed);
    }
    if !p1.is_null() {
        PDL_DEPS_SCANS.store(0, Ordering::Relaxed);
        PDL_DEPS_HITS.store(0, Ordering::Relaxed);
    }
    0
}

pub(super) fn sift_pdl_dependency_hit() -> u64 {
    PDL_DEPS_HITS.fetch_add(1, Ordering::Relaxed);
    0
}

pub(super) fn sift_pdl_dependency_scan() -> u64 {
    PDL_DEPS_SCANS.fetch_add(1, Ordering::Relaxed);
    0
}

pub(super) fn sift_pdl_note_reads(p0: usize, p1: usize) -> u64 {
    PDL_PAGES_READ.fetch_add(p0 as u64, Ordering::Relaxed);
    PDL_RECORDS_READ.fetch_add(p1 as u64, Ordering::Relaxed);
    0
}

pub(super) fn sift_pdl_read_stats(p0: *mut u64) -> u64 {
    unsafe {
        let out = opt_slice_mut(p0, 2);
        out[0] = PDL_PAGES_READ.swap(0, Ordering::Relaxed);
        out[1] = PDL_RECORDS_READ.swap(0, Ordering::Relaxed);
    }
    0
}

pub(super) fn sift_pdl_cancel() -> u64 {
    unsafe {
        pg::QueryCancelPending = 1;
        pg::InterruptPending = 1;
    }
    0
}

pub(super) fn sift_pdl_entity_batches() -> u32 {
    unsafe { sift_test_derived_entity_batches as u32 }
}

pub(super) fn sift_pdl_note_batches(p0: usize) -> u64 {
    unsafe {
        if (p0 as c_int) > sift_test_derived_entity_batches {
            sift_test_derived_entity_batches = p0 as c_int;
        }
    }
    0
}

pub(super) fn sift_pdl_arguments(p0: *const HostCallInfo, p1: *mut u64) -> u64 {
    unsafe {
        let fc = p0.cast::<pg::FunctionCallInfoBaseData>();
        let nargs = (*fc).nargs as usize;
        let out = opt_slice_mut(p1, 17);
        out[0] = nargs as u64;
        let args = opt_slice((&raw const (*fc).args).cast::<pg::NullableDatum>(), nargs.min(8));
        for (k, a) in args.iter().enumerate() {
            out[1 + k] = if a.isnull { 0 } else { a.value as u64 };
            out[9 + k] = u64::from(a.isnull);
        }
    }
    0
}

pub(crate) fn sift_pdl_reset_loads() -> u64 {
    unsafe { sift_test_granule_dir_loads = 0 };
    0
}

pub(super) fn sift_pdl_date_month(p0: usize) -> i32 {
    sift_abi::calendar::date_month(p0 as i64 as i32)
}

pub(super) fn sift_pdl_first_key(p0: *const HostRel) -> i32 {
    unsafe { i32::from((*sift_pg_f2_storage::storage::root::rel::rel::sift_f2_rel(p0.cast_mut())).key_cols()[0]) }
}

pub(super) fn sift_pdl_compact_globals(p0: *mut u64) -> u64 {
    unsafe {
        let out = opt_slice_mut(p0, 5);
        out[0] = (&raw mut sift_compact_dict_remap) as usize as u64;
        out[1] = (&raw mut sift_compact_fold) as usize as u64;
        out[2] = (&raw mut sift_test_compact_delete) as usize as u64;
        out[3] = (&raw mut sift_test_compact_delete_xid) as usize as u64;
        out[4] = (&raw mut sift_vacuum_parallel_workers) as usize as u64;
    }
    0
}

pub(super) fn sift_pdl_request_keys() -> *mut u64 {
    (&raw const sift_derived_request_keys).cast::<u64>().cast_mut()
}

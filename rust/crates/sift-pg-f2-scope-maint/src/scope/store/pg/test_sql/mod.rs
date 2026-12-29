#![cfg(feature = "testing")]
#[cfg(feature = "testing")]
pub(crate) mod cases;
#[cfg(feature = "testing")]
pub mod inspect;
use super::{host_try_copy, reads, storage};
pub(super) use crate::f2::consts::WRONG_OBJECT_SQLSTATE;
use crate::f2::cube::abi::SiftScopeMetaC;
use crate::f2::cube::opt_stream::sift_f2_scope_opt_stats;
use crate::f2::cube::route_api::object::sift_scope_meta_close;
pub(super) use crate::f2::scope::common::SIFT_SCOPE_NO_MONTH;
use crate::scope::store::CStaticCell;
use crate::scope::store::abi::{
    CScopeStorageFull, SIFT_F2_SCOPE_REFRESHES, SIFT_TEST_F2_SCOPE_CAS_MISSES,
};
use crate::scope::store::pg::phase_stats::{
    sift_pg_mcxt_create, sift_pg_mcxt_switch, sift_pg_rel_name, sift_pg_rel_nblocks,
    sift_pg_rel_oid, sift_pg_w4_index_close_nolock, sift_pg_w4_rel_close_nolock,
    sift_pg_w4_table_close_nolock, sift_pg_w5b_rel_is_scope_am,
};
use crate::scope::store::pg::test_sql::cases::*;
use crate::scope::store::test_rt::{
    sift_rs_f2b_test_digest, sift_rs_f2b_test_meta_linear, sift_rs_f2b_test_v3_info,
};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
pub(super) use sift_abi::pg::{FLOAT8OID, INT8OID, TEXTOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::pg_rs_call;
pub(super) const ERRCODE_NO_DATA_FOUND: i32 = 0x0200_0020;
pub(super) const ERRCODE_DATATYPE_MISMATCH: i32 = 0x0400_8084;
pub(super) const TEST_INTERNAL_ERROR: i32 =
    sift_pg_base::abi::consts::ERRCODE_INTERNAL_ERROR as i32;
/// Exact C ABI mirror of `SiftScopeProjEmTestStats` (40 bytes).
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub struct CScopeProjEmTestStats {
    pub non_member_payload_decodes: i64,
    pub member_first_skips: i64,
    pub em_post_sparse_cube_reads: i64,
    pub em_sparse_drops: i64,
    pub em_slot_cache_hits: i64,
}
pub(crate) static SIFT_F2_SCOPE_LAST_BUILD: CStaticCell<CScopeBuildStatsIn> =
    CStaticCell::new(CScopeBuildStatsIn {
        granules: 0,
        skipped: 0,
        pure: 0,
        impure: 0,
        cube_reads: 0,
        tail_reads: 0,
        route_granules: 0,
        row_decodes: 0,
        l1_flushes: 0,
        evictions: 0,
        l2_spills: 0,
        l2_spill_bytes: 0,
        peak_live: 0,
        runs: 0,
        between_granules: 0,
        split_granules: 0,
        before_evict: 0,
        exact_posting_hit_granules: 0,
        granules_after_part_expand: 0,
        granules_after_key_expand: 0,
        em_repair_rows: 0,
        internal_full_rebuilds: 0,
        internal_rebuild_reason: ptr::null(),
    });
#[unsafe(no_mangle)]
pub static sift_f2_scope_proj_em_stats: CStaticCell<CScopeProjEmTestStats> =
    CStaticCell::new(CScopeProjEmTestStats {
        non_member_payload_decodes: 0,
        member_first_skips: 0,
        em_post_sparse_cube_reads: 0,
        em_sparse_drops: 0,
        em_slot_cache_hits: 0,
    });
pub(crate) unsafe fn sift_pg_w6a_md5_hex(
    data: *const c_char,
    len: usize,
    hex_out: *mut c_char,
) -> Result<(), sift_host::SiftError> {
    let ok = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let mut merr: *const c_char = ptr::null();
            pg_md5_hash(data, len, hex_out, &raw mut merr)
        })
    }?;
    if !ok {
        return Err(crate::err_of(
            SiftStatus::ErrInvariant,
            "could not compute the digest of the summary",
        ));
    }
    Ok(())
}
pub unsafe extern "C" fn sift_rs_f2b_scope_note(mode: *const c_char, built: bool) {
    let (mut df, mut dp, mut dc) = (0i32, 0i32, 0i32);
    unsafe {
        let last = SIFT_F2_SCOPE_LAST_BUILD.as_ptr();
        sift_rs_f2b_telemetry_note(mode, built, &*last, &mut df, &mut dp, &mut dc);
        let r = &mut *SIFT_F2_SCOPE_REFRESHES.as_ptr();
        if df > 0 {
            r.full += df;
        }
        if dp < 0 && r.parts > 0 {
            r.parts += dp;
        }
        if dc < 0 && r.combined > 0 {
            r.combined += dc;
        }
        ptr::write_bytes(last, 0, 1);
    }
}
/* ---- Test SQL Arg / Datum Helpers (zero live Drop across pg_rs_call) ---- */
pub(super) unsafe fn sql_output<T: Copy + Default>(
    rel: *mut HostRel,
    call: impl FnOnce(*mut T, *mut SiftErrBuf) -> SiftStatus,
) -> T {
    let mut output = T::default();
    unsafe { pg_rs_call(rel, |err| call(&raw mut output, err)) };
    output
}
pub(super) unsafe fn sql_try<T: Copy>(rel: *mut HostRel, f: impl FnOnce() -> T) -> T {
    let mut output = core::mem::MaybeUninit::<T>::uninit();
    unsafe {
        pg_rs_call(rel, |eb| match sift_pg_base::pg::pg_try_call(f) {
            Ok(v) => {
                output.write(v);
                SiftStatus::Ok
            }
            Err(e) => crate::status_of(eb, Err(e)),
        });
        output.assume_init()
    }
}
pub(super) unsafe fn open_column_index(
    fcinfo: *mut sift_abi::HostCallInfo,
    lock: u64,
) -> *mut c_void {
    let mode = match lock {
        0 => sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
        1 => sift_pg_base::abi::consts::SHARE_UPDATE_EXCLUSIVE_LOCK,
        _ => sift_pg_base::abi::consts::ACCESS_EXCLUSIVE_LOCK,
    };
    unsafe {
        sql_try(ptr::null_mut(), || {
            sift_pg_f2_storage_maint::storage::test_sql::common_capi::f2t_open_col_index(
                fcinfo, mode,
            )
            .cast()
        })
    }
}
pub(super) unsafe fn index_heap(rel: *mut HostRel, oid: u32, missing_ok: bool) -> u64 {
    unsafe {
        u64::from(sql_try(rel, || {
            sift_pg_base::pg::externs::IndexGetRelation(oid, missing_ok)
        }))
    }
}
pub(super) unsafe fn open_share(rel: *mut HostRel, oid: u64) -> *mut c_void {
    unsafe {
        sql_try(rel, || {
            sift_pg_base::pg::server::table_open(oid as u32, sift_pg_base::abi::consts::SHARE_LOCK)
                .cast()
        })
    }
}
pub(super) unsafe fn nargs(fcinfo: *mut sift_abi::HostCallInfo) -> u64 {
    unsafe { sift_pg_base::sys::pg_fcinfo_nargs(fcinfo.cast()) as u64 }
}
pub(super) unsafe fn arg_is_null(fcinfo: *mut sift_abi::HostCallInfo, idx: i32) -> bool {
    unsafe {
        sql_output(ptr::null_mut(), |out, err| {
            sift_pg_scope_test_pg_argisnull(fcinfo.cast(), i64::from(idx), out, err)
        }) != 0
    }
}
pub(super) unsafe fn arg_bool(fcinfo: *mut sift_abi::HostCallInfo, idx: i32) -> bool {
    unsafe {
        sql_output(ptr::null_mut(), |out, err| {
            sift_pg_scope_test_pg_getarg_bool(fcinfo.cast(), i64::from(idx), out, err)
        }) != 0
    }
}
pub(super) unsafe fn arg_int32(fcinfo: *mut sift_abi::HostCallInfo, idx: i32) -> i32 {
    unsafe {
        sql_output(ptr::null_mut(), |out, err| {
            sift_pg_scope_test_pg_getarg_int32(fcinfo.cast(), i64::from(idx), out, err)
        }) as i32
    }
}
pub(super) unsafe fn arg_int64(fcinfo: *mut sift_abi::HostCallInfo, idx: i32) -> i64 {
    unsafe {
        sql_output(ptr::null_mut(), |out, err| {
            sift_pg_scope_test_pg_getarg_int64(fcinfo.cast(), i64::from(idx), out, err)
        })
    }
}
pub(super) unsafe fn arg_oid(fcinfo: *mut sift_abi::HostCallInfo, idx: i32) -> u32 {
    unsafe {
        sql_output(ptr::null_mut(), |out, err| {
            sift_pg_scope_test_pg_getarg_oid(fcinfo.cast(), i64::from(idx), out, err)
        }) as u32
    }
}
pub(super) unsafe fn arg_cstr(fcinfo: *mut sift_abi::HostCallInfo, idx: i32) -> *mut c_char {
    unsafe {
        sql_output(ptr::null_mut(), |out, err| {
            sift_pg_scope_test_text_to_cstring(fcinfo.cast(), out, i64::from(idx), err)
        })
        .cast()
    }
}
pub(super) unsafe fn text_datum(data: *const u8) -> usize {
    unsafe {
        let len = CStr::from_ptr(data.cast()).to_bytes().len() as core::ffi::c_int;
        sql_try(ptr::null_mut(), || {
            sift_pg_base::pg::server::cstring_to_text_with_len(data.cast(), len) as usize
        })
    }
}
pub(super) unsafe fn jsonb_datum(data: *const u8) -> usize {
    unsafe {
        sql_output(ptr::null_mut(), |out, err| {
            sift_pg_scope_test_direct_function_call1(data.cast_mut().cast(), out, err)
        }) as usize
    }
}
pub(super) unsafe fn text_with_length(data: *const u8, length: i64) -> usize {
    unsafe {
        sql_try(ptr::null_mut(), || {
            sift_pg_base::pg::server::cstring_to_text_with_len(
                data.cast(),
                length as core::ffi::c_int,
            ) as usize
        })
    }
}
pub(super) unsafe fn float_array(data: *const u8, length: i64) -> usize {
    unsafe {
        sql_try(ptr::null_mut(), || {
            // PG 17's construct_array_builtin() does not support FLOAT8OID (added in PG 18).
            construct_array(
                data.cast_mut().cast(),
                length as core::ffi::c_int,
                FLOAT8OID,
                8,
                true,
                b'd' as c_char,
            ) as usize
        })
    }
}
pub(super) unsafe fn array_datum(data: *const u8, length: i64, oid: u64) -> usize {
    unsafe {
        sql_try(ptr::null_mut(), || {
            construct_array_builtin(
                data.cast_mut().cast(),
                length as core::ffi::c_int,
                oid as u32,
            ) as usize
        })
    }
}
pub(super) unsafe fn result_row(
    fcinfo: *mut sift_abi::HostCallInfo,
    values: *const c_void,
    nulls: *const c_void,
) -> usize {
    unsafe {
        sql_try(ptr::null_mut(), || {
            sift_pg_agg_plan_cold::plan::quarantine::pg_entry::sift_result_row(
                fcinfo,
                values.cast_mut().cast(),
                nulls.cast_mut().cast(),
            ) as usize
        })
    }
}
pub(super) unsafe fn record_result(
    fcinfo: *mut sift_abi::HostCallInfo,
    values: *const c_void,
    nulls: *const c_void,
) -> usize {
    unsafe {
        sql_try(ptr::null_mut(), || {
            f2t_record_result(fcinfo, values.cast_mut().cast(), nulls.cast_mut().cast())
        })
    }
}
pub(super) unsafe fn composite_result(
    fcinfo: *mut sift_abi::HostCallInfo,
    values: *const c_void,
    nulls: *const c_void,
) -> usize {
    unsafe {
        sql_output(ptr::null_mut(), |out, err| {
            sift_pg_scope_test_get_call_result_type(
                fcinfo.cast(),
                values.cast_mut(),
                nulls.cast_mut().cast(),
                out,
                err,
            )
        }) as usize
    }
}
pub(super) unsafe fn float_datum(bits: u64) -> usize {
    bits as usize
}
pub(super) unsafe fn raise_err(code: i32, msg: *const c_char) -> ! {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_pg_scope_test_ereport(msg.cast_mut().cast(), i64::from(code), eb)
        })
    };
    unreachable!()
}
pub(crate) unsafe fn return_reset_stats_row<T>(
    fcinfo: *mut sift_abi::HostCallInfo,
    st: *mut T,
    vals: &[i64],
) -> usize {
    unsafe {
        if arg_bool(fcinfo, 0) {
            ptr::write_bytes(st, 0, 1);
        }
        return_i64_row(fcinfo, vals)
    }
}
unsafe fn open_rel_and_heap(
    fcinfo: *mut sift_abi::HostCallInfo,
    lock: u64,
) -> (*mut c_void, *mut c_void) {
    unsafe {
        let rel = open_column_index(fcinfo, lock);
        let idx = sift_pg_sys::pg_relation_index(rel.cast());
        let hoid = if idx.is_null() {
            0
        } else {
            sift_pg_sys::pg_pg_index_indrelid(idx)
        };
        let fact = open_share(rel.cast(), u64::from(hoid));
        (rel, fact)
    }
}
pub(crate) unsafe fn return_i64_row(fcinfo: *mut sift_abi::HostCallInfo, vals: &[i64]) -> usize {
    let mut v = [0usize; 24];
    let n = [false; 24];
    for (dst, &val) in v.iter_mut().zip(vals.iter()) {
        *dst = val as usize;
    }
    unsafe { composite_result(fcinfo, v.as_ptr().cast(), n.as_ptr().cast()) }
}
pub(super) fn rel_must_exist(oid: u32) -> u32 {
    unsafe {
        sql_output(ptr::null_mut(), |out, eb| {
            sift_pg_scope_test_rel_must_exist(u64::from(oid), out, eb)
        }) as u32
    }
}
pub(super) fn active_snap() -> *mut sift_abi::HostSnap {
    unsafe {
        sql_try(ptr::null_mut(), || {
            sift_pg_base::pg::server::GetActiveSnapshot()
        })
    }
}
pub(super) fn test_scoped_relid(relid: u32) -> u32 {
    unsafe {
        let mut ca_u1: u64 = 0;
        let mut ca_u2: u64 = 0;
        let mut ca_u3: u64 = 0;
        let mut ca_u4: u64 = 0;
        {
            pg_rs_call(ptr::null_mut(), |eb| {
                storage::sift_f2s_pg_catalog_ams(
                    &raw mut ca_u1,
                    &raw mut ca_u2,
                    &raw mut ca_u3,
                    &raw mut ca_u4,
                    eb,
                )
            })
        };
        let mut ra_u2: u64 = 0;
        {
            pg_rs_call(ptr::null_mut(), |eb| {
                storage::sift_f2s_pg_relid_relam(u64::from(relid), &raw mut ra_u2, eb)
            })
        };
        let am = ra_u2 as u32;
        if am != ca_u3 as u32 && am != ca_u4 as u32 {
            let name = sql_try(ptr::null_mut(), || {
                sift_pg_base::pg::externs::get_rel_name(relid)
            });
            let rname = if name.is_null() {
                "?"
            } else {
                { CStr::from_ptr(name.cast()) }.to_str().unwrap_or("?")
            };
            let mut buf = [0u8; 256];
            let s = format!("\"{rname}\" is not a sift_col index or sift_table\0");
            let n = s.len().min(buf.len() - 1);
            buf[..n].copy_from_slice(&s.as_bytes()[..n]);
            drop(s);
            raise_err(WRONG_OBJECT_SQLSTATE, buf.as_ptr().cast());
        }
        relid
    }
}
pub(super) unsafe fn test_open_scoped_rel(fcinfo: *mut sift_abi::HostCallInfo) -> *mut c_void {
    let oid = unsafe { arg_oid(fcinfo, 0) };
    let _ = test_scoped_relid(rel_must_exist(oid));
    unsafe {
        sql_try(ptr::null_mut(), || {
            sift_pg_f2_storage_maint::storage::test_sql::common_capi::f2t_open_index(
                fcinfo,
                sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
            )
            .cast()
        })
    }
}
pub(crate) unsafe fn err_no_summary(rel: *mut HostRel, ord: i32) -> ! {
    let rname = unsafe { CStr::from_ptr(sift_pg_rel_name(rel)) }
        .to_str()
        .unwrap_or("?");
    let mut buf = [0u8; 256];
    let s = format!("index \"{rname}\" has no summary for scope {ord}\0");
    let n = s.len().min(buf.len() - 1);
    buf[..n].copy_from_slice(&s.as_bytes()[..n]);
    drop(s);
    unsafe { raise_err(ERRCODE_NO_DATA_FOUND, buf.as_ptr().cast()) };
}
pub(super) fn test_scope_refresh_do(relid: u32, force: bool) -> i32 {
    unsafe {
        let heap = index_heap(ptr::null_mut(), relid, true);
        let heapoid = heap as u32;
        if heapoid != 0 {
            sql_try(ptr::null_mut(), || {
                LockRelationOid(
                    heapoid,
                    sift_pg_base::abi::consts::SHARE_UPDATE_EXCLUSIVE_LOCK,
                )
            });
        }
        let rel = sql_try(ptr::null_mut(), || {
            sift_pg_base::pg::server::relation_open(
                relid,
                sift_pg_base::abi::consts::ROW_EXCLUSIVE_LOCK,
            )
        });
        let n = if force {
            crate::scope::store::refresh::main_rt::sift_f2_scope_refresh_stale(rel.cast())
        } else {
            crate::scope::store::refresh::main_rt::sift_f2_scope_refresh(rel.cast())
        };
        sift_pg_w4_rel_close_nolock(rel.cast());
        n
    }
}
/* ---- Master SQL Dispatcher (28 Functions) ---- */
pub unsafe extern "C" fn sift_rs_f2b_test_sql(
    fcinfo: *mut sift_abi::HostCallInfo,
    which: i32,
) -> usize {
    unsafe {
        match which {
            0 => crate::scope::store::impact_members::sift_rs_f2b_member_probes_get(arg_bool(
                fcinfo, 0,
            )) as usize,
            1 => 1,
            2 => {
                let mut st = [0i64; 3];
                let mut v = [0usize; 3];
                let n = [false; 3];
                {
                    crate::scope::store::prebuilt_lineage::sift_rs_f2b_fast_flip_stats_get(
                        arg_bool(fcinfo, 0),
                        st.as_mut_ptr(),
                    );
                    for i in 0..3 {
                        v[i] = st[i] as usize;
                    }
                    result_row(fcinfo, v.as_ptr().cast(), n.as_ptr().cast())
                }
            }
            3 => {
                let r = &*SIFT_F2_SCOPE_REFRESHES.as_ptr();
                let cur_base = [r.full, r.parts, r.dirty, r.combined];
                let mut s = [0i64; 18];
                let mut base = [0i32; 4];
                let mut mode_buf = [0; 64];
                let mut v = [0usize; 25];
                let nulls = [false; 25];
                {
                    sift_rs_f2b_telemetry_build_read(
                        arg_bool(fcinfo, 0),
                        cur_base.as_ptr(),
                        s.as_mut_ptr(),
                        base.as_mut_ptr(),
                        mode_buf.as_mut_ptr(),
                        mode_buf.len(),
                    );
                    for i in 0..13 {
                        v[i] = s[i] as usize;
                    }
                    v[13] = (r.full - base[0]) as u32 as usize;
                    v[14] = (r.parts - base[1]) as u32 as usize;
                    v[15] = (r.dirty - base[2]) as u32 as usize;
                    v[16] = (r.combined - base[3]) as u32 as usize;
                    v[17] = s[13] as usize;
                    v[18] = s[14] as usize;
                    v[19] = text_datum(mode_buf.as_ptr().cast());
                    v[20] = r.fused_sources as u32 as usize;
                    v[21] = r.merge_peak_bytes as usize;
                    v[22] = s[15] as usize;
                    v[23] = s[16] as usize;
                    v[24] = s[17] as usize;
                    composite_result(fcinfo, v.as_ptr().cast(), nulls.as_ptr().cast())
                }
            }
            4 => {
                let mut s = [0i64; 12];
                let mut reason = [0; 128];
                let mut json_buf = ptr::null_mut::<c_char>();
                {
                    pg_rs_call(ptr::null_mut(), |eb| {
                        json_buf =
                            crate::f2::scope::store::common::host_alloc_cur(16384, false, eb)
                                .cast();
                        if json_buf.is_null() {
                            SiftStatus::ErrOom
                        } else {
                            SiftStatus::Ok
                        }
                    });
                    sift_rs_f2b_telemetry_refresh_read(
                        arg_bool(fcinfo, 0),
                        s.as_mut_ptr(),
                        reason.as_mut_ptr(),
                        reason.len(),
                        json_buf,
                        16384,
                    );
                    let mut v = [0usize; 14];
                    let nulls = [false; 14];
                    v[0] = s[0] as usize;
                    v[1] = text_datum(reason.as_ptr().cast());
                    v[2] = jsonb_datum(json_buf.cast());
                    for i in 1..12 {
                        v[i + 2] = s[i] as usize;
                    }
                    crate::c::sift_host_free(json_buf);
                    composite_result(fcinfo, v.as_ptr().cast(), nulls.as_ptr().cast())
                }
            }
            5 => {
                let oid = rel_must_exist(arg_oid(fcinfo, 0));
                let part_id = arg_int64(fcinfo, 1) as u64;
                let rel = open_rel_by_oid(oid);
                let dropped =
                    crate::scope::store::bridge_rt::sift_f2s_bridge_drop_part(rel.cast(), part_id);
                sift_pg_base::pg::externs::relation_close(
                    rel,
                    sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
                );
                dropped as u32 as usize
            }
            6 => {
                let rel = open_column_index(fcinfo, 1);
                let part_id = arg_int64(fcinfo, 1) as u64;
                let compacted = {
                    sql_output(rel.cast(), |out, eb| {
                        sift_pg_scope_test_partition_compact_opts(
                            fcinfo.cast(),
                            rel.cast(),
                            part_id,
                            out,
                            eb,
                        )
                    })
                };
                usize::from(compacted != 0)
            }
            7 => test_v3_info(fcinfo),
            8 => {
                let st = sift_f2_scope_opt_stats.as_ptr();
                let s = &*st;
                return_reset_stats_row(
                    fcinfo,
                    st,
                    &[
                        s.dset_stream_reads,
                        s.dset_stream_bytes,
                        s.lazy_group_reads,
                        s.lazy_group_bytes,
                        s.dset_packed_bytes,
                        s.lazy_group_packed_bytes,
                    ],
                )
            }
            9 => sift_rs_f2b_telemetry_map_puts(arg_bool(fcinfo, 0)) as usize,
            10 => {
                let st = &mut *sift_f2_scope_opt_stats.as_ptr();
                let vals = [st.fanout_folds, st.membership_spills];
                if arg_bool(fcinfo, 0) {
                    st.fanout_folds = 0;
                    st.membership_spills = 0;
                }
                return_i64_row(fcinfo, &vals)
            }
            11 => {
                let st = sift_f2_scope_proj_em_stats.as_ptr();
                let s = &*st;
                return_reset_stats_row(
                    fcinfo,
                    st,
                    &[
                        s.non_member_payload_decodes,
                        s.member_first_skips,
                        s.em_post_sparse_cube_reads,
                        s.em_sparse_drops,
                        s.em_slot_cache_hits,
                    ],
                )
            }
            12 => test_scope_totals(fcinfo),
            13 => test_stale_chunk_move(fcinfo),
            14 => test_scope_storage(fcinfo),
            15 => test_scope_keys(fcinfo),
            16 => test_scope_latest(fcinfo),
            17 => test_scope_info(fcinfo),
            18 => test_scope_map_keys(fcinfo),
            19 => {
                let rel = test_open_scoped_rel(fcinfo);
                let ord = arg_int32(fcinfo, 1);
                let cur = crate::scope::store::cur_rt::sift_f2_scope_current(rel.cast(), ord);
                sift_pg_w4_index_close_nolock(rel.cast());
                usize::from(cur)
            }
            20 => {
                let oid = test_scoped_relid(rel_must_exist(arg_oid(fcinfo, 0)));
                let nargs = nargs(fcinfo);
                let force = nargs > 1 && { arg_bool(fcinfo, 1) };
                test_scope_refresh_do(oid, force) as u32 as usize
            }
            21 => {
                let oid = test_scoped_relid(rel_must_exist(arg_oid(fcinfo, 0)));
                let misses = arg_int32(fcinfo, 1);
                let cm = SIFT_TEST_F2_SCOPE_CAS_MISSES.as_ptr();
                *cm = misses;
                let mut n = 0i32;
                let mut eb = SiftErrBuf::default();
                let st = {
                    host_try_copy(&mut eb, || {
                        n = test_scope_refresh_do(oid, true);
                    })
                };
                let rem = *cm;
                *cm = 0;
                if st != SiftStatus::Ok {
                    {
                        pg_rs_call(ptr::null_mut(), |out| {
                            *out = eb;
                            st
                        })
                    };
                }
                let values = [n as u32 as usize, (misses - rem) as u32 as usize];
                let nulls = [false; 2];
                record_result(fcinfo, values.as_ptr().cast(), nulls.as_ptr().cast())
            }
            22 => {
                let (rel, heap) = open_rel_and_heap(fcinfo, 2);
                {
                    (*SIFT_F2_SCOPE_REFRESHES.as_ptr()).par_workers = 0;
                    crate::scope::store::build_rt::sift_f2_scope_build(heap.cast(), rel.cast(), 0);
                    sift_pg_w4_table_close_nolock(heap.cast());
                    sift_pg_w4_index_close_nolock(rel.cast());
                    (*SIFT_F2_SCOPE_REFRESHES.as_ptr()).par_workers as u32 as usize
                }
            }
            23 => {
                let rel = test_open_scoped_rel(fcinfo);
                let ord = arg_int32(fcinfo, 1);
                let sc = {
                    crate::scope::store::scope_open_rt::sift_f2_scope_open(
                        rel.cast(),
                        ord,
                        active_snap(),
                        0,
                    )
                };
                if sc.is_null() || !{ crate::scope::store::scope_open_rt::sift_f2_scope_rings(sc) }
                {
                    err_no_summary(rel.cast(), ord);
                }
                let mut hex = [0; 33];
                {
                    sift_rs_f2b_test_digest(&(*sc).meta, hex.as_mut_ptr());
                    crate::scope::store::scope_open_rt::sift_f2_scope_close(sc);
                    sift_pg_w4_index_close_nolock(rel.cast());
                    text_datum(hex.as_ptr().cast())
                }
            }
            24 => {
                let c_ptr = sift_f2_scope_chunk_stats.as_ptr();
                let c = &*c_ptr;
                return_reset_stats_row(
                    fcinfo,
                    c_ptr,
                    &[
                        c.last_reused_chunks,
                        c.last_total_chunks,
                        c.decompressed_bytes,
                        c.extent_writes,
                        c.extent_reuses,
                        c.reused_bytes_written,
                        c.extent_payload_written,
                        c.reused_hot_hits,
                        c.reused_hot_misses,
                        c.extent_bytes_written,
                        c.reused_decompressed_bytes,
                        c.root_payload_written,
                        c.hot_packed_bytes,
                        c.cold_packed_bytes,
                        c.header_packed_bytes,
                        c.route_packed_bytes,
                        c.entity_month_packed_bytes,
                        c.dict_packed_bytes,
                        c.monthmap_packed_bytes,
                    ],
                )
            }
            25 | 26 => {
                let c = &mut *sift_f2_scope_chunk_stats.as_ptr();
                let slot = if which == 25 {
                    &mut c.scope_chunks_rewritten
                } else {
                    &mut c.packed_read_blocks
                };
                let n = *slot;
                if arg_bool(fcinfo, 0) {
                    *slot = 0;
                }
                n as usize
            }
            27 => {
                let nparts = arg_int32(fcinfo, 0);
                if nparts <= 0 || nparts > 65536 {
                    raise_err(TEST_INTERNAL_ERROR, c"nparts out of range".as_ptr());
                }
                let cur_cx = sift_pg_base::pg::mcxt::mcxt_current();
                let mut cx = ptr::null_mut();
                {
                    pg_rs_call(ptr::null_mut(), |eb| {
                        sift_pg_mcxt_create(
                            cur_cx,
                            c"sift test scope meta linear".as_ptr(),
                            false,
                            &mut cx,
                            eb,
                        )
                    });
                }
                let old = sift_pg_mcxt_switch(cx);
                let mut ok = true;
                let steps_ptr = crate::scope::store::slot_rt::SIFT_F2S_META_PROBE_STEPS.as_ptr();
                {
                    *steps_ptr = 0;
                    sift_rs_f2b_test_meta_linear(cx, active_snap(), nparts, &mut ok);
                }
                let v = [{ *steps_ptr } as usize, usize::from(ok)];
                let n = [false; 2];
                {
                    let _ = sift_pg_mcxt_switch(old);
                    pg_rs_call(ptr::null_mut(), |eb| {
                        crate::scope::store::pg::access::sift_f2s_pg_memory_context_delete(cx, eb)
                    });
                    result_row(fcinfo, v.as_ptr().cast(), n.as_ptr().cast())
                }
            }
            _ => 0,
        }
    }
}
pub(super) unsafe fn test_v3_info(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe {
        let oid = rel_must_exist(arg_oid(fcinfo, 0));
        let ord = arg_int32(fcinfo, 1);
        let mut oa_p0 = core::ptr::null_mut();
        {
            pg_rs_call(ptr::null_mut(), |eb| {
                storage::sift_f2s_pg_relation_open(u64::from(oid), &raw mut oa_p0, eb)
            })
        };
        let rel = oa_p0;
        let mut meta: SiftScopeMetaC = core::mem::zeroed();
        let opened = if sift_pg_w5b_rel_is_scope_am(rel.cast()) {
            let idx = sift_pg_sys::pg_relation_index(rel.cast());
            let hoid = if idx.is_null() {
                0
            } else {
                sift_pg_sys::pg_pg_index_indrelid(idx)
            };
            let heap = {
                open_test_relation(
                    rel.cast(),
                    hoid,
                    storage::sift_f2s_pg_table_open_collect_derived_vec,
                )
            };
            let mut ba_u2: u64 = 0;
            {
                pg_rs_call(rel.cast(), |eb| {
                    storage::sift_f2s_pg_derived_base_oid(
                        heap,
                        u64::from(sift_pg_rel_oid(rel.cast())),
                        &raw mut ba_u2,
                        eb,
                    )
                })
            };
            let base_oid = ba_u2 as u32;
            let mut op = false;
            if base_oid != 0 {
                let base =
                    open_test_relation(rel.cast(), base_oid, storage::sift_f2s_pg_relation_open);
                let stg = CScopeStorageFull {
                    base: base.cast(),
                    summaries: rel.cast(),
                    summary_gen: 0,
                    build: ptr::null_mut(),
                    publication_cost: 0,
                };
                op = crate::scope::store::storage_api::sift_scope_storage_open(
                    (&raw const stg).cast(),
                    ord,
                    (&raw mut meta).cast(),
                    0,
                );
                sift_pg_base::pg::externs::relation_close(
                    base,
                    sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
                );
            }
            sift_pg_base::pg::externs::table_close(
                heap,
                sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
            );
            op
        } else {
            crate::scope::store::cur_rt::sift_f2s_object(rel.cast(), ord, &mut meta, 0)
        };
        if !opened {
            sift_pg_base::pg::externs::relation_close(
                rel,
                sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
            );
            err_no_summary(rel.cast(), ord);
        }
        let compat_v3 = {
            sift_pg_rel_nblocks(rel.cast()) > 0
                && reads::sift_f2s_pg_meta_is_f2(rel) != 0
                && (crate::scope::store::pg::phase_stats::sift_pg_col_meta_compat_flags(rel.cast())
                    & sift_f2_wire::caps::SIFT_F23_SCOPE_NATIVE)
                    != 0
        };
        let mut s = [0i64; 10];
        let mut is_v3 = false;
        sift_rs_f2b_test_v3_info(&meta, s.as_mut_ptr(), &mut is_v3);
        let mut v = [0usize; 12];
        let nulls = [false; 12];
        v[0] = (s[0] as i32) as u32 as usize;
        v[1] = usize::from(is_v3);
        for i in 1..10 {
            v[i + 1] = s[i] as usize;
        }
        v[11] = usize::from(compat_v3);
        let res = composite_result(fcinfo, v.as_ptr().cast(), nulls.as_ptr().cast());
        {
            sift_scope_meta_close(&mut meta);
            let _ = sift_pg_base::pg::externs::relation_close(
                rel,
                sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
            );
        }
        res
    }
}
use crate::scope::store::pg::test_sql::inspect::*;
unsafe fn open_test_relation(
    rel: *mut HostRel,
    oid: u32,
    open: unsafe extern "C" fn(u64, *mut *mut HostRel, *mut SiftErrBuf) -> SiftStatus,
) -> *mut HostRel {
    let mut result = core::ptr::null_mut();
    unsafe { pg_rs_call(rel, |eb| open(u64::from(oid), &mut result, eb)) };
    result
}
pub(super) unsafe fn open_rel_by_oid(oid: u32) -> *mut sift_abi::HostRel {
    let mut rel = core::ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            storage::sift_f2s_pg_relation_open(u64::from(oid), &raw mut rel, eb)
        })
    };
    rel
}
use crate::scope::store::chunk::tree_types::sift_f2_scope_chunk_stats;
use crate::scope::store::stats_test::{
    CScopeBuildStatsIn, sift_rs_f2b_telemetry_build_read, sift_rs_f2b_telemetry_map_puts,
    sift_rs_f2b_telemetry_note, sift_rs_f2b_telemetry_refresh_read,
};

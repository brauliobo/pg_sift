use crate::guard::call_host;
use crate::host::f1::{
    sift_rs_test_col_damage_step, sift_rs_test_col_pagg_fold, sift_rs_test_col_tids, sift_rs_test_col_types,
    sift_rs_test_col_zone_flags, sift_rs_test_col_zones, sift_rs_test_part_bounds, sift_rs_test_seg_inspect,
    sift_rs_test_seg_span, sift_rs_test_unit_cube_damage, sift_rs_test_unit_run_damage, sift_rs_test_unit_set_damage,
};
use crate::host::types::{CBlobDamage, SiftTestDamageC};
use crate::leaves::testing;
use crate::pg_prim::init_srf;
use crate::pg_prim::sift_cpg_mcxt_current;
use crate::test::granule::{sift_rs_test_f2_framed_chunks, sift_rs_test_granule_point};
use crate::test::misc::dispatch_extra_test;
use crate::test::scope_sql::dispatch_scope;
use crate::test::shred::{
    sift_rs_test_shred, sift_rs_test_shred_payloads, sift_rs_test_shred_recheck, sift_rs_test_shred_summary,
};
use crate::test::store;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostCallInfo;
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::CallArgs;
use sift_pg_base::pg::externs::index_close;
use std::ffi::CString;
pub(super) const TEST_NOWBUF: i64 = 1;
pub(super) use crate::abi::consts::ACCESS_SHARE;
pub(super) const ROW_EXCL: i64 = 3;

pub(super) fn f1t_open_col(oid: u32, lock: i64, am_check: i64) -> Result<*mut c_void, SiftError> {
    crate::test::scope::open_col(oid, lock as c_int, am_check)
}
impl crate::ks::KeyDirectory {
    pub(super) fn write_buffer_entries(&self) -> &[crate::host::types::SiftSegEntryC] {
        let segs = self.segments();
        unsafe { sift_pg_base::guard::opt_slice(segs.as_ptr().cast(), segs.len()) }
    }
}
pub(super) use crate::test::misc::cstr_arg as f1t_cstr;
pub(super) use crate::test::misc::res_row as f1t_result_row;
use crate::test::store::next_stored_unit;
pub(super) fn f1t_text_datum(s: &str) -> Result<usize, SiftError> {
    crate::pg_prim::text_datum_bytes(s.as_bytes())
}
pub(super) fn run_seg_srf(
    fcinfo: &HostCallInfo,
    which: c_int,
    am_check: i64,
    leaf: c_int,
    arg_i64: i64,
    text: &[u8],
    op_code: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let oid = fcinfo.args().value::<u32>(0);
        let index = f1t_open_col(oid, ACCESS_SHARE, am_check)?;
        let mut rsi = ptr::null_mut();
        let res = (|| -> Result<(), SiftError> {
            rsi = init_srf(fcinfo)?.as_ptr();
            if which == 10 && crate::leaves::safe::rel_major(&*index.cast())? != 1 {
                return Ok(());
            }
            let dir = crate::ks::KeyDirectory::read(&*index.cast(), false)?;
            let mcxt = sift_cpg_mcxt_current();
            sift_rs_test_seg_inspect(
                which,
                &mut *rsi.cast(),
                &*index.cast(),
                &*mcxt,
                dir.segments(),
                leaf,
                arg_i64,
                text,
                op_code,
            )
        })();
        index_close(index.cast(), ACCESS_SHARE as c_int);
        res
    }
}
use crate::test::misc::with_test_scan;
fn run_blob_damage(fcinfo: &HostCallInfo, is_run: bool) -> Result<usize, SiftError> {
    let (oid, maxunits) = (fcinfo.args().value::<u32>(0), fcinfo.args().value::<i32>(1));
    let mut d = CBlobDamage::default();
    with_test_scan(oid, c"", TEST_NOWBUF, false, |sc| {
        while d.blobs < i64::from(maxunits) {
            let Some((seg, u)) = next_stored_unit(sc)? else {
                break;
            };
            call_host(|eb| {
                if is_run {
                    sift_rs_test_unit_run_damage(seg.as_ptr(), u, i64::from(maxunits), &mut d, eb)
                } else {
                    sift_rs_test_unit_set_damage(seg.as_ptr(), u, i64::from(maxunits), &mut d, eb)
                }
            })?;
        }
        Ok(())
    })?;
    let vals = [
        d.blobs as usize,
        d.kinds[0] as usize,
        d.kinds[1] as usize,
        d.intact as usize,
        d.matching as usize,
        d.cut as usize,
        d.cut_accepted as usize,
        d.named as usize,
        d.named_accepted as usize,
        d.damaged as usize,
        d.accepted as usize,
        d.missed as usize,
    ];
    f1t_result_row(fcinfo, &vals, &[false; 12])
}
fn run_section_damage(fcinfo: &HostCallInfo, which: c_int) -> Result<usize, SiftError> {
    unsafe {
        let oid = fcinfo.args().value::<u32>(0);
        let stride = if which == 0 { 1u64 } else { fcinfo.args().value::<i32>(1).max(1) as u64 };
        let index = f1t_open_col(oid, ACCESS_SHARE, 0)?;
        let (mut items, mut damaged, mut refused, mut unnoticed) = (0i64, 0i64, 0i64, 0i64);
        let work = (|| -> Result<(), SiftError> {
            let dir = crate::ks::KeyDirectory::read(&*index.cast(), false)?;
            let masks: [u8; 2] = [0x01, 0x80];
            for segment in dir.segments() {
                if segment.kind != sift_abi::format::SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let mut entry = crate::host::types::agg::SiftSegEntry::from(*segment);
                let (mut off, mut len, mut used, mut has) = (0u64, 0u64, ptr::null_mut::<u8>(), false);
                crate::host::f1::with_test_segment(&*index.cast(), &entry, &*sift_cpg_mcxt_current(), &mut |seg| {
                    sift_rs_test_seg_span(which, ptr::from_ref(seg).cast_mut(), &mut off, &mut len, &mut used, &mut has)
                })?;
                if !has {
                    continue;
                }
                items += 1;
                let used_s = sift_pg_base::view::slice_i32(used, len as i32);
                for b in 0..len {
                    let ub = used_s.get(b as usize).copied().unwrap_or(0);
                    for &m in &masks {
                        if which != 0 && !(ub == 2 || (ub == 1 && b % stride == 0)) {
                            continue;
                        }
                        damaged += 1;
                        let fc_res = host_out(Default::default(), |fc_res, eb| {
                            testing::sift_cm_test_flip_refused(
                                index,
                                ptr::from_mut(&mut entry).cast(),
                                off + b,
                                u64::from(m),
                                which == 0,
                                fc_res,
                                eb,
                            )
                        })?;
                        if fc_res {
                            refused += 1;
                        } else if which == 0 || ub != 0 {
                            unnoticed += 1;
                        }
                    }
                }
            }
            Ok(())
        })();
        index_close(index.cast(), ACCESS_SHARE as c_int);
        work?;
        let vals = [items as usize, damaged as usize, refused as usize, unnoticed as usize];
        f1t_result_row(fcinfo, &vals, &[false; 4])
    }
}
#[derive(Clone, Copy, Debug)]
struct F1TestDatum(Option<u64>);

impl sift_pg_base::pg::sql_call::IntoDatum for F1TestDatum {
    #[inline]
    fn into_datum(self) -> Option<u64> {
        self.0
    }
}

fn dispatch_f1_sql(id: i32, fcinfo: &HostCallInfo) -> Result<F1TestDatum, SiftError> {
    let mut isnull = false;
    let d = if id >= 141 {
        dispatch_extra_test(id, fcinfo, &mut isnull)?
    } else if id >= 80 {
        dispatch_scope(id, fcinfo, &mut isnull)?
    } else {
        dispatch_store(id, fcinfo, &mut isnull)?
    };
    Ok(F1TestDatum(if isnull { None } else { Some(d as u64) }))
}

macro_rules! f1t_sql_entries {
    ($($name:ident => $id:expr),* $(,)?) => {
        $(
            #[sift_pg_base::pg::pg_entry(sql)]
            pub fn $name(call: sift_pg_base::pg::SqlCall<'_>) -> Result<F1TestDatum, sift_pg_base::pg::PgError> {
                Ok(dispatch_f1_sql($id, call.host())?)
            }
        )*
    };
}

f1t_sql_entries! {
    sift_test_eq_sel_calls => 0,
    sift_test_vet_offsets => 1,
    sift_test_gorder_decoded => 2,
    sift_test_gorder_answered => 3,
    sift_test_key_sorts => 4,
    sift_test_col_log_hidden => 5,
    sift_test_hf_taken => 6,
    sift_test_hf_pages_asked => 7,
    sift_test_col_segments_opened => 8,
    sift_test_col_dead_segments => 9,
    sift_test_probe_dead => 10,
    sift_test_hf_block_hits => 11,
    sift_test_catalog_memos => 12,
    sift_test_col_cut_probes => 13,
    sift_test_col_cut_sort_rows => 14,
    sift_test_col_cut_sort_disk_kb => 15,
    sift_test_col_cut_sort_cut => 16,
    sift_test_col_fold_counts => 17,
    sift_test_col_mem_encodes => 18,
    sift_test_col_segment_keys => 20,
    sift_test_col_cuts => 21,
    sift_test_col_mirror => 22,
    sift_test_col_dict_tsig => 23,
    sift_test_col_dict_count => 24,
    sift_test_col_unit_of_block => 25,
    sift_test_col_gorder => 26,
    sift_test_col_scope_stamps => 27,
    sift_test_col_scope_journal_stamps => 28,
    sift_test_col_conn_stamps => 29,
    sift_test_col_formats => 30,
    sift_test_col_cube_damage => 31,
    sift_test_col_damage => 32,
    sift_test_col_set_damage => 33,
    sift_test_col_run_damage => 34,
    sift_test_col_super_damage => 35,
    sift_test_col_run_file_damage => 36,
    sift_test_col_set_file_damage => 37,
    sift_test_col_ktab_file_damage => 38,
    sift_test_col_point_file_damage => 39,
    sift_test_col_tids => 41,
    sift_test_col_zones => 42,
    sift_test_col_types => 43,
    sift_test_col_pagg_fold => 44,
    sift_test_col_zone_flags => 45,
    sift_test_col_read => 46,
    sift_test_col_counters => 47,
    sift_test_col_pre_stats => 48,
    sift_test_leaf_fold => 49,
    sift_test_col_pre_folds => 50,
    sift_test_dyn_jsonb_roundtrip => 51,
    sift_test_shred => 52,
    sift_test_shred_count => 53,
    sift_test_shred_payloads => 54,
    sift_test_shred_recheck => 55,
    sift_test_shred_summary => 56,
    sift_test_f2_framed_chunks => 58,
    sift_test_s55_granule_point => 59,
    sift_test_store_agg => 60,
    sift_test_store_dict => 61,
    sift_test_simd_detected => 62,
    sift_test_row_key_bytes => 63,
    sift_test_option_syntax_bytes => 64,
    sift_test_unit_room_failure => 65,
    sift_test_col_dict_cache => 66,
    sift_test_col_dict_pinned => 67,
    sift_test_col_stream_dicts => 68,
    sift_test_scope_exact => 69,
    sift_test_col_leaf_stats => 70,
    sift_test_col_part_bounds => 71,
    sift_test_col_part_shift => 72,
    sift_test_col_cut_near => 73,
    sift_test_col_part_damage => 74,
    sift_test_col_adopt => 75,
    sift_test_col_cut_sorts_reset => 76,
    sift_test_seg_flip => 77,
    sift_test_eq_sel => 78,
    sift_test_vis_counts => 79,
    sift_test_member_hash => 80,
    sift_test_scope_expand => 81,
    sift_test_col_scope_entries => 82,
    sift_test_col_scope_filled => 83,
    sift_test_col_scope_floor => 84,
    sift_test_col_scope_unfill => 85,
    sift_test_in_scope => 86,
    sift_test_in_scope_set => 87,
    sift_test_scope_legs => 88,
    sift_test_scope_preagg_kept => 89,
    sift_test_scope_take => 90,
    sift_test_scope_price => 91,
    sift_test_scope_journal_changes => 92,
    sift_test_scope_vouch => 93,
    sift_test_scope_stamps => 94,
    sift_test_scope_journals_open => 95,
    sift_test_scope_refresh => 96,
    sift_test_scope_paid => 97,
    sift_test_scope_balance => 98,
    sift_test_scope_paid_flush => 99,
    sift_test_col_log_create => 100,
    sift_test_col_fold_marks => 101,
    sift_test_col_relocate => 102,
    sift_test_col_marks_paid => 103,
    sift_test_col_fold_due => 104,
    sift_test_col_log_append => 105,
    sift_test_col_log_entries => 106,
    sift_test_col_log_records => 107,
    sift_test_col_log_format => 108,
    sift_test_col_log_cache => 109,
    sift_test_tomb_header => 110,
    sift_test_log_chan => 111,
    sift_test_xid_state => 112,
    sift_test_col_unit_tombs => 113,
    sift_test_conn_enable => 114,
    sift_test_conn_connect => 115,
    sift_test_conn_take => 116,
    sift_test_conn_changed => 117,
    sift_test_conn_gen => 118,
    sift_test_conn_inserted_since => 119,
    sift_test_col_wbuf_prepare => 121,
    sift_test_col_wbuf_append => 122,
    sift_test_col_wbuf_torn => 123,
    sift_test_col_wbuf_long => 124,
    sift_test_col_wbuf_rows => 125,
    sift_test_col_wbuf_batches => 126,
    sift_test_col_wbuf_keyed => 127,
    sift_test_col_wbuf_pages => 128,
    sift_test_col_dir_version => 129,
    sift_test_col_gkept_stats => 130,
    sift_test_col_set_stats => 131,
    sift_test_col_gdead_stats => 132,
    sift_test_col_wbuf_delete => 133,
    sift_test_col_wbuf_seal => 134,
    sift_test_col_hold_maint => 135,
    sift_test_col_wbuf_segments => 136,
    sift_test_col_wbuf_reads => 137,
    sift_test_arena_slots => 138,
    sift_test_arena_gc => 139,
    sift_test_wbuf_format => 140,
    sift_test_store_par => 141,
    sift_test_cfilt_stats => 142,
    sift_test_col_ioss_pending => 143,
    sift_test_unit_room_at_exit => 144,
}
fn dispatch_store(id: i32, fcinfo: &HostCallInfo, isnull: &mut bool) -> Result<usize, SiftError> {
    unsafe {
        if (0..=18).contains(&id) {
            let reset = id <= 11 && fcinfo.args().value::<bool>(0);
            return Ok(crate::test::misc::read_counter(id, reset) as usize);
        }
        match id {
            20..=30 => {
                let which = id - 20;
                let am = if which == 7 || which == 8 || which == 10 { 1 } else { 0 };
                let (mut leaf, mut arg64, mut text, mut opc) = (0, 0i64, CString::default(), 0);
                if which == 3 {
                    leaf = fcinfo.args().value::<i32>(1);
                    text = f1t_cstr(fcinfo, 2)?;
                } else if which == 4 {
                    leaf = fcinfo.args().value::<i32>(1);
                    let op_p = f1t_cstr(fcinfo, 2)?;
                    let op_s = op_p.to_str().unwrap_or("");
                    opc = match op_s {
                        "eq" => sift_abi::col::SIFT_COL_CMP_EQ,
                        "lt" => sift_abi::col::SIFT_COL_CMP_LT,
                        "le" => sift_abi::col::SIFT_COL_CMP_LE,
                        "gt" => sift_abi::col::SIFT_COL_CMP_GT,
                        "ge" => sift_abi::col::SIFT_COL_CMP_GE,
                        _ => sift_abi::col::SIFT_COL_CMP_PREFIX,
                    } as c_int;
                    text = f1t_cstr(fcinfo, 3)?;
                } else if which == 5 {
                    arg64 = fcinfo.args().value::<i64>(1);
                } else if which == 6 {
                    leaf = fcinfo.args().value::<i32>(1);
                }
                run_seg_srf(fcinfo, which, am, leaf, arg64, text.as_bytes(), opc)?;
                Ok(0)
            }
            31 => {
                let (oid, maxunits, rows) =
                    (fcinfo.args().value::<u32>(0), fcinfo.args().value::<i32>(1), fcinfo.args().value::<bool>(2));
                let mut r = SiftTestDamageC::default();
                with_test_scan(oid, c"", TEST_NOWBUF, true, |sc| {
                    let pagg = sc.pagg.map_or(ptr::null_mut(), |p| p.as_ptr());
                    let cx = sc.unit.ok_or_else(|| SiftError::invariant("missing unit context"))?.as_ptr();
                    while r.blobs < i64::from(maxunits) {
                        let Some((seg, u)) = next_stored_unit(sc)? else {
                            break;
                        };
                        sift_rs_test_unit_cube_damage(seg.as_ptr(), u, rows, pagg.cast(), &*cx, &mut r)?;
                    }
                    Ok(())
                })?;
                let vals = [
                    r.blobs as usize,
                    r.intact as usize,
                    r.minmax as usize,
                    r.cut as usize,
                    r.cut_accepted as usize,
                    r.damaged as usize,
                    r.accepted as usize,
                    r.unsound as usize,
                    r.census_cut_odd as usize,
                    r.census_odd as usize,
                ];
                f1t_result_row(fcinfo, &vals, &[false; 10])
            }
            32 => {
                let oid = fcinfo.args().value::<u32>(0);
                let sp = f1t_cstr(fcinfo, 1)?;
                let ss = sp.to_str().unwrap_or("");
                let sec = match ss {
                    "unit" => 0,
                    "chunk" => 1,
                    "schema" => 2,
                    _ => {
                        return Err(SiftError::invalid(format!("sift test: unknown section \"{ss}\"")));
                    }
                };
                let maxunits = fcinfo.args().value::<i32>(2);
                let mut tally = [0i64; 7];
                let mut flags = 0u32;
                with_test_scan(oid, c"", TEST_NOWBUF, false, |sc| {
                    let schema = sc.schema.as_ptr();
                    if sec == 2 {
                        sift_rs_test_col_damage_step(
                            sec,
                            schema.cast(),
                            ptr::null_mut(),
                            0,
                            tally.as_mut_ptr(),
                            &mut flags,
                        )?;
                    } else {
                        for _ in 0..i64::from(maxunits) {
                            let Some((seg, u)) = next_stored_unit(sc)? else {
                                break;
                            };
                            sift_rs_test_col_damage_step(
                                sec,
                                schema.cast(),
                                seg.as_ptr(),
                                u,
                                tally.as_mut_ptr(),
                                &mut flags,
                            )?;
                        }
                    }
                    Ok(())
                })?;
                let mut vals = [0usize; 8];
                for i in 0..7 {
                    vals[i] = tally[i] as usize;
                }
                vals[7] = flags as usize;
                f1t_result_row(fcinfo, &vals, &[false; 8])
            }
            33 => run_blob_damage(fcinfo, false),
            34 => run_blob_damage(fcinfo, true),
            35..=39 => run_section_damage(fcinfo, id - 35),
            41..=45 => {
                let oid = fcinfo.args().value::<u32>(0);
                let rsi = if id <= 43 { Some(init_srf(fcinfo)?) } else { None };
                let rows = || rsi.ok_or_else(|| SiftError::invariant("test call without a result set"));
                let preds = match id {
                    41 => f1t_cstr(fcinfo, 1)?,
                    42 => f1t_cstr(fcinfo, 2)?,
                    _ => CString::default(),
                };
                let flags = if id == 41 {
                    i64::from(fcinfo.args().value::<i32>(2))
                } else if id >= 44 {
                    TEST_NOWBUF
                } else {
                    0
                };
                let mut out_d = 0usize;
                with_test_scan(oid, &preds, flags, id == 44, |sc| {
                    let (schema, src, qtcbs, ncols) =
                        (sc.schema.as_ptr(), sc.src.as_ptr(), sc.callbacks.as_ptr(), sc.ncols);
                    match id {
                        41 => sift_rs_test_col_tids(
                            rows()?.as_ptr().cast(),
                            src.cast(),
                            sc.top.as_ptr(),
                            sc.top.len() as i32,
                            sc.groups.as_ptr(),
                            sc.groups.len() as i32,
                            flags as c_int,
                            sc.sb_shift,
                            qtcbs.cast(),
                        ),
                        42 => {
                            let leaf = fcinfo.args().value::<i32>(1);
                            sift_rs_test_col_zones(&mut *rows()?.as_ptr(), &mut *src.cast(), leaf, &*qtcbs.cast())
                        }
                        43 => {
                            let leaf = fcinfo.args().value::<i32>(1);
                            let mask = fcinfo.args().value::<i32>(2) as u32;
                            let (deftag, mixed) = (fcinfo.args().value::<i32>(3), fcinfo.args().value::<bool>(4));
                            sift_rs_test_col_types(
                                rows()?.as_ptr().cast(),
                                src.cast(),
                                ncols,
                                leaf,
                                mask,
                                deftag,
                                mixed,
                                qtcbs.cast(),
                            )
                        }
                        44 => {
                            let (dim, meas) = (fcinfo.args().value::<i32>(1), fcinfo.args().value::<i32>(2));
                            let (mut u, mut a, mut ng, mut r, mut tot) = (0i64, 0i64, 0i32, 0i64, 0i64);
                            sift_rs_test_col_pagg_fold(
                                src.cast(),
                                schema.cast(),
                                dim,
                                meas,
                                &*(sc
                                    .unit
                                    .ok_or_else(|| SiftError::invariant("missing unit context"))?
                                    .as_ptr()
                                    .cast()),
                                &mut u,
                                &mut a,
                                &mut ng,
                                &mut r,
                                &mut tot,
                                qtcbs.cast(),
                            )?;
                            out_d = store::fold_result(fcinfo, tot, u, a, ng, r)?;
                            Ok(())
                        }
                        _ => {
                            let (u, jn) = sift_rs_test_col_zone_flags(&mut *src.cast(), ncols, &*qtcbs.cast())?;
                            out_d = f1t_result_row(fcinfo, &[u as usize, jn as usize], &[false; 2])?;
                            Ok(())
                        }
                    }
                })?;
                Ok(out_d)
            }
            46 | 47 => crate::test::misc::run_col_read_or_counters(fcinfo, id == 47),
            48..=50 => crate::test::store::leaf_stats(fcinfo, i64::from(id - 48)),
            51 => {
                let (ac_p1, ac_p2, ac_p3, ac_p4, ac_p5, ac_i1) = {
                    let mut ac_p1 = Default::default();
                    let mut ac_p2 = Default::default();
                    let mut ac_p3 = Default::default();
                    let mut ac_p4 = Default::default();
                    let mut ac_p5 = Default::default();
                    let mut ac_i1 = Default::default();
                    host_result!(testing::sift_cm_test_json_array(
                        fcinfo.as_ptr().cast(),
                        &mut ac_p1,
                        &mut ac_p2,
                        &mut ac_p3,
                        &mut ac_p4,
                        &mut ac_p5,
                        &mut ac_i1
                    ))
                    .map(|()| (ac_p1, ac_p2, ac_p3, ac_p4, ac_p5, ac_i1))
                }?;
                let (pk, ps) = (f1t_cstr(fcinfo, 3)?, f1t_cstr(fcinfo, 7)?);
                let n = ac_i1 as usize;
                let json = sift_pg_base::guard::opt_slice(ac_p1.cast::<*const u8>(), n);
                let lengths: &[usize] = sift_pg_base::guard::opt_slice(ac_p2.cast(), n);
                let nulls = sift_pg_base::guard::opt_slice(ac_p3.cast::<bool>(), n);
                let rows = (0..n).map(|i| (!nulls[i]).then(|| sift_pg_base::guard::opt_slice(json[i], lengths[i])));
                let equal: unsafe extern "C" fn(*const u8, *const u8, usize) -> bool = *(&raw const ac_p4).cast();
                let rsi = crate::pg_prim::Rows::from_raw(ac_p5.cast())
                    .ok_or_else(|| SiftError::invalid("missing result set"))?;
                let args = fcinfo.args();
                let probe = super::shred::DynJsonbProbe {
                    key: pk.as_bytes(),
                    lo: args.value(4),
                    hi: args.value(5),
                    val: args.value(6),
                    text: ps.as_bytes(),
                };
                crate::guard::call_host(|eb| {
                    super::shred::sift_rs_test_dyn_jsonb_roundtrip(
                        rsi,
                        (args.value(1), args.value(2)),
                        probe,
                        rows,
                        |orig, got| equal(orig.as_ptr(), got.as_ptr(), got.len()),
                        eb,
                    )
                })?;
                Ok(0)
            }
            52..=56 => {
                if id == 53 {
                    return store::shred_count(fcinfo);
                }
                let jb = host_out(Default::default(), |ac_res, eb| {
                    testing::sift_cm_test_json_arg(fcinfo.as_ptr().cast(), ac_res, eb)
                })?;
                let jb = crate::shred::host::JbContainer::from_pg_jsonb(sift_pg_base::pg::borrow::PgRef::from_raw(
                    jb.cast(),
                ))?;
                let spec = f1t_cstr(fcinfo, 1)?;
                match id {
                    52 => {
                        let me = fcinfo.args().value::<i32>(2) as u32;
                        let mb = fcinfo.args().value::<i32>(3) as u32;
                        sift_rs_test_shred(fcinfo, jb, &spec, me, mb)?;
                    }
                    54 => {
                        let att = f1t_cstr(fcinfo, 2)?;
                        sift_rs_test_shred_payloads(fcinfo, jb, &spec, att.to_bytes())?;
                    }
                    55 => {
                        let mode = f1t_cstr(fcinfo, 2)?;
                        sift_rs_test_shred_recheck(fcinfo, jb, &spec, mode.to_str().unwrap_or(""))?;
                    }
                    _ => sift_rs_test_shred_summary(fcinfo, jb, &spec)?,
                }
                Ok(0)
            }
            58 => {
                let (is_str, n, seed) =
                    (fcinfo.args().value::<bool>(0), fcinfo.args().value::<i32>(1), fcinfo.args().value::<i32>(2));
                let (mut framed, mut ab, mut bb, mut fail) = (0, 0u32, 0u32, 0);
                sift_rs_test_f2_framed_chunks(is_str, n, seed, &mut framed, &mut ab, &mut bb, &mut fail)?;
                let s = format!("{framed} {ab} {bb} {fail}");
                f1t_text_datum(&s)
            }
            59 => {
                let (n, seed) = (fcinfo.args().value::<i32>(0), fcinfo.args().value::<i32>(1));
                let fail = sift_rs_test_granule_point(n, seed)?;
                Ok(fail as usize)
            }
            60..=70 => crate::test::store::run_store_alloc_cache(i64::from(id - 60), fcinfo, isnull),
            71 => {
                let oid = fcinfo.args().value::<u32>(0);
                let index = f1t_open_col(oid, ACCESS_SHARE, 0)?;
                let work = (|| -> Result<(), SiftError> {
                    let (pc_i0, pc_p2, pc_p3, pc_p4) = {
                        let mut pc_i0 = Default::default();
                        let mut pc_p2 = Default::default();
                        let mut pc_p3 = Default::default();
                        let mut pc_p4 = Default::default();
                        host_result!(testing::sift_cm_test_dir_parts(
                            fcinfo.as_ptr().cast(),
                            index,
                            &mut pc_i0,
                            &mut pc_p2,
                            &mut pc_p3,
                            &mut pc_p4
                        ))
                        .map(|()| (pc_i0, pc_p2, pc_p3, pc_p4))
                    }?;
                    let mcxt = sift_cpg_mcxt_current();
                    let parts = sift_pg_base::guard::opt_slice(pc_p4.cast(), pc_i0.max(0) as usize);
                    let parts: &[crate::host::types::SiftDirPartC] = parts;
                    let nsegs = parts.iter().map(|p| (p.first + p.n) as usize).max().unwrap_or(0);
                    sift_rs_test_part_bounds(
                        &mut *pc_p2.cast(),
                        &*index.cast(),
                        &*mcxt,
                        sift_pg_base::guard::opt_slice(pc_p3.cast(), nsegs),
                        parts,
                    )
                })();
                index_close(index.cast(), ACCESS_SHARE as c_int);
                work?;
                Ok(0)
            }
            72..=78 => crate::test::store::run_part_op(i64::from(id - 72), fcinfo),
            79 => crate::test::store::visibility_counts(fcinfo),
            _ => Ok(0),
        }
    }
}

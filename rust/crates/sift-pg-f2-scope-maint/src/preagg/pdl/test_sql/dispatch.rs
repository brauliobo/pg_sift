//! Split submodule of `pdl_pg::test_sql`.

use crate::preagg::pdl::test_sql::*;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;

fn with_derived_ledger<R>(
    oid: u32,
    lock: u64,
    guard_horizon: bool,
    f: impl FnOnce(
        *mut sift_abi::HostRel,
        &mut CColMetaPageData,
        &mut SiftDerivedLedger,
    ) -> Result<R, SiftError>,
) -> Result<R, SiftError> {
    let index = sift_pdl_pg_index_open(u64::from(oid), lock, u64::from(true))?;
    let guarded = if guard_horizon {
        sift_pdl_pg_horizon_read_guard(index)? != 0
    } else {
        false
    };
    let mut meta = <CColMetaPageData as FromZeros>::new_zeroed();
    sift_pdl_pg_col_meta_read(index, (&raw mut meta).cast())?;
    let mut ledger = <SiftDerivedLedger as FromZeros>::new_zeroed();
    unsafe { sift_derived_ledger_read(index.cast(), (&raw const meta).cast(), &mut ledger, false) };
    let res = f(index, &mut meta, &mut ledger);
    if guard_horizon {
        let _ = sift_pdl_pg_horizon_read_unguard(index, u64::from(guarded));
    }
    let _ = sift_pdl_pg_index_close(index, lock);
    res
}

pub(super) fn dispatch_sql(fcinfo: *mut sift_abi::HostCallInfo, id: i32) -> Result<u64, SiftError> {
    let (nargs, args, isnull) = fc_args(fcinfo);
    match id {
        0 => {
            let mut o = [0u64; 2];
            sift_pdl_dependency_stats(
                o.as_mut_ptr().cast(),
                if args[0] != 0 {
                    1usize as *const c_void
                } else {
                    ptr::null()
                },
            );
            cstr_text_datum(&format!("{}|{}", o[0], o[1]))
        }
        1 => {
            let v = unsafe {
                let arr = [
                    sift_merge_width,
                    sift_link_reused,
                    sift_link_streamed,
                    sift_retired_peak,
                ];
                sift_merge_width = 0;
                sift_link_reused = 0;
                sift_link_streamed = 0;
                sift_retired_peak = 0;
                arr
            };
            result_row(fcinfo, &v, &[false; 4])
        }
        2 => {
            let v = unsafe {
                let arr = [
                    sift_test_dirty_plan_builds,
                    sift_test_full_ledger_walks,
                    sift_test_epoch_pages_read,
                ];
                sift_test_dirty_plan_builds = 0;
                sift_test_full_ledger_walks = 0;
                sift_test_epoch_pages_read = 0;
                arr
            };
            result_row(fcinfo, &v, &[false; 3])
        }
        3 => {
            let mut o = [0u64; 2];
            sift_pdl_read_stats(o.as_mut_ptr().cast());
            result_row(fcinfo, &o, &[false; 2])
        }
        4 => {
            let mut l = <SiftDerivedLedger as FromZeros>::new_zeroed();
            let (mut lv, mut nl) = (0, 0);
            read_derived_state(args[0] as u32, &mut l, &mut lv, &mut nl)?;
            let v = [
                u64::from(l.v4),
                lv as u32 as u64,
                nl as u32 as u64,
                u64::from(l.epoch_levels),
                u64::from(l.epoch_pages),
                u64::from(l.epoch_digest != 0),
                u64::from(l.validated.count),
            ];
            result_row(fcinfo, &v, &[false; 7])
        }
        5 => {
            let mut l = <SiftDerivedLedger as FromZeros>::new_zeroed();
            let (mut lv, mut nl) = (0, 0);
            read_derived_state(args[0] as u32, &mut l, &mut lv, &mut nl)?;
            let v = [
                u64::from(l.v3),
                lv as u32 as u64,
                nl as u32 as u64,
                l.validated.part_gen,
                u64::from(l.validated.count),
                l.resume.src_gen,
                u64::from(l.resume.granule),
            ];
            result_row(fcinfo, &v, &[false; 7])
        }
        6 => {
            let ledger =
                with_derived_ledger(args[0] as u32, PDL_ACCESS_SHARE_LOCK, true, |_, _, l| {
                    Ok(*l)
                })?;
            if ledger.validated.count != 1 || ledger.n == 0 {
                ereport_err(
                    PDL_ERR_INVALID_PARAM,
                    "expected one validated source",
                    None,
                    None,
                )?;
            }
            let link = unsafe { &(*ledger.records.add((ledger.n - 1) as usize)).link };
            let epoch = unsafe { &*ledger.epochs };
            Ok(u64::from(
                link.src_gen == epoch.src_gen
                    && u64::from(link.src_ndead) < epoch.ndead
                    && link.src_dv_gen <= epoch.dv_gen
                    && ledger.validated.part_gen > 0,
            ))
        }
        7 => {
            let legacy = args[1] as i32;
            with_derived_ledger(
                args[0] as u32,
                PDL_SHARE_UPDATE_EXCL_LOCK,
                false,
                |index, meta, ledger| {
                    let am = rel_am(index.cast_const().cast());
                    if am != sift_pdl_proj_am() && am != sift_pdl_preagg_am() {
                        ereport_err(
                            PDL_ERR_WRONG_OBJ_TYPE,
                            "expected a projection or preaggregate",
                            None,
                            None,
                        )?;
                    }
                    if legacy != 0 {
                        let mut next = *ledger;
                        next.legacy = legacy;
                        next.validated = Default::default();
                        let mut gbuf = [0u64; 175];
                        sift_pdl_pg_uncommitted_guard_init(gbuf.as_mut_ptr().cast(), index)?;
                        unsafe {
                            sift_derived_ledger_write(
                                index.cast(),
                                &next,
                                ledger,
                                gbuf.as_mut_ptr().cast(),
                            )
                        };
                        let _ = sift_pdl_pg_col_meta_read(
                            index,
                            (meta as *mut CColMetaPageData).cast(),
                        )?;
                        unsafe {
                            sift_derived_ledger_read(
                                index.cast(),
                                (meta as *const CColMetaPageData).cast(),
                                ledger,
                                false,
                            )
                        };
                    }
                    Ok(if ledger.v3 {
                        60
                    } else if ledger.keyed {
                        22
                    } else if ledger.directory {
                        21
                    } else {
                        20
                    })
                },
            )
        }
        8 => with_derived_ledger(
            args[0] as u32,
            PDL_SHARE_UPDATE_EXCL_LOCK,
            false,
            |index, _, ledger| {
                if rel_am(index.cast_const().cast()) != sift_pdl_scope_am() {
                    ereport_err(PDL_ERR_WRONG_OBJ_TYPE, "expected a scope", None, None)?;
                }
                let mut next = *ledger;
                next.links_base_rows = false;
                next.header.total_linked_rows = 0;
                for rec in unsafe { opt_slice(ledger.records, ledger.n.max(0) as usize) } {
                    if rec.link.src_gen < SIFT_DERIVED_CONTRIB_GEN_BASE {
                        next.header.total_linked_rows += rec.part.nrows;
                    }
                }
                let mut gbuf = [0u8; 1400];
                sift_pdl_pg_uncommitted_guard_init(gbuf.as_mut_ptr().cast(), index)?;
                unsafe {
                    sift_derived_ledger_write(index.cast(), &next, ledger, gbuf.as_mut_ptr().cast())
                };
                Ok(next.header.total_linked_rows)
            },
        ),
        9 => {
            let v = unsafe {
                [
                    sift_derived_request_keys,
                    sift_test_derived_plan_hydrations,
                    sift_test_derived_l1_parts_walked,
                ]
            };
            result_row(fcinfo, &v, &[false; 3])
        }
        10 | 11 | 12 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let rsi = f2t_srf_begin_rs(fcinfo)?;
            let mut ctx = ListVisitCtx {
                mode: id - 10,
                rsi: rsi.cast(),
                paired: id == 10 && nargs > 1 && args[1] != 0,
            };
            sift_pdl_pg_test_for_each_part(rel, ptr::null_mut(), (&raw mut ctx).cast())?;
            sift_pdl_pg_index_close(rel.cast(), PDL_NO_LOCK)?;
            Ok(0)
        }
        13 => Ok(sift_pdl_entity_batches() as u64),
        14 => {
            let snap = unsafe { sift_preagg_refresh_stats };
            let vals = [
                snap.base_granules_decoded,
                snap.summary_granules_reused,
                snap.lookup_exact_matches,
                snap.summary_only_compaction_merges,
                snap.payload_bytes_written,
                snap.dep_postings_decoded,
                snap.logical_slices_changed,
                snap.intermediate_cube_remaps,
            ];
            if args[0] != 0 {
                unsafe { sift_preagg_refresh_stats = Default::default() };
            }
            return_i64_row_rs(fcinfo, &vals)
        }
        15 | 16 | 17 | 19 | 21 => {
            let s = &raw mut sift_preagg_refresh_stats;
            let ptrs = unsafe {
                let r = &mut *s;
                macro_rules! q {
                    ($($f:ident),+) => { [$(&raw mut r.$f),+] };
                }
                match id {
                    15 => [
                        &raw mut r.dict_reverse_lookups,
                        &raw mut sift_preagg_engine_probes,
                        &raw mut r.pred_measure_decodes_skipped,
                        &raw mut r.pred_measure_decodes_unnecessary,
                    ],
                    16 => q!(
                        prior_payload_opens,
                        base_rows_rescanned,
                        payload_bytes_written,
                        summary_granules_reused
                    ),
                    17 => q!(
                        contrib_children_merged,
                        unchanged_payload_bytes_rewritten,
                        base_granules_decoded,
                        payload_bytes_written
                    ),
                    19 => q!(
                        blocks_read,
                        blocks_pruned,
                        stream_bytes_decoded,
                        svec_dict32_batches
                    ),
                    _ => q!(
                        raw_cube_reads,
                        deps_sec_validations,
                        rdep_payload_evals,
                        rdep_parts_written
                    ),
                }
            };
            return_stats_ptrs(fcinfo, &ptrs, args[0] != 0)
        }
        18 | 20 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let rsi = f2t_srf_begin_rs(fcinfo)?;
            if id == 18 {
                let mut agg =
                    [crate::f2::preagg::api::test_stats::CPreaggBreakdownAgg::default(); 2];
                unsafe { sift_rs_test_preagg_storage_breakdown(rel.cast(), agg.as_mut_ptr()) };
                for (a, name) in agg.iter().zip(["SEC_PREAGG", "SEC_PREAGG_ROLLUP"]) {
                    if a.parts == 0 {
                        continue;
                    }
                    let vals = [
                        cstr_text_datum(name)?,
                        u64::from(a.parts as u32),
                        a.rows as u64,
                        u64::from(a.version as u32),
                        u64::from(a.compressed),
                        a.stored_bytes as u64,
                        a.raw_bytes as u64,
                        a.header_bytes as u64,
                        a.cell_bytes as u64,
                        a.dist_bytes as u64,
                    ];
                    f2t_srf_put_rs(rsi.cast(), &vals, &[false; 10])?;
                }
            } else {
                let mut agg = [crate::f2::preagg::api::test_stats::CPreaggSoaInfoAgg::default(); 2];
                unsafe { sift_rs_test_preagg_soa_info(rel.cast(), agg.as_mut_ptr()) };
                for (t, name) in ["SEC_PREAGG", "SEC_PREAGG_ROLLUP"].iter().enumerate() {
                    if agg[t].parts == 0 {
                        continue;
                    }
                    let vals = [
                        cstr_text_datum(name)?,
                        agg[t].version as u32 as u64,
                        agg[t].total_blocks as u64,
                        agg[t].total_cells as u64,
                        agg[t].soa_bytes as u64,
                        agg[t].row_bytes as u64,
                    ];
                    f2t_srf_put_rs(rsi.cast(), &vals, &[false; 6])?;
                }
            }
            sift_pdl_pg_relation_close(rel, PDL_ACCESS_SHARE_LOCK)?;
            Ok(0)
        }
        22 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let mut vals = [0i64; 7];
            let fb = unsafe { sift_preagg_refresh_stats.contrib_tree_fallbacks };
            unsafe {
                sift_rs_test_preagg_contrib_tree_state(
                    rel.cast(),
                    fb,
                    opt_slice_mut(vals.as_mut_ptr(), 7),
                )
            };
            sift_pdl_pg_index_close(rel, PDL_ACCESS_SHARE_LOCK)?;
            return_i64_row_rs(fcinfo, &vals)
        }
        23 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let mut vals = [0i64; 6];
            unsafe {
                sift_rs_test_derived_granule_coverage(
                    rel.cast(),
                    args[1],
                    opt_slice_mut(vals.as_mut_ptr(), 6),
                )
            };
            sift_pdl_pg_index_close(rel, PDL_ACCESS_SHARE_LOCK)?;
            return_i64_row_rs(fcinfo, &vals)
        }
        24 | 26 | 27 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let rsi = f2t_srf_begin_rs(fcinfo)?;
            let run_cb =
                |cb: *mut c_void, arg: *mut c_void| sift_pdl_pg_test_for_each_part(rel, cb, arg);
            if id == 24 {
                let mut t = crate::f2::preagg::api::test_oracle::CCheckTally::default();
                run_cb(
                    sift_rs_test_preagg_check_part as *mut c_void,
                    (&raw mut t).cast(),
                )?;
                let v = [
                    t.parts as u32 as u64,
                    t.with_preagg as u32 as u64,
                    t.cubes as u32 as u64,
                    t.granules as u32 as u64,
                    t.skipped as u32 as u64,
                    t.cells as u64,
                    t.mismatched as u32 as u64,
                ];
                f2t_srf_put_rs(rsi.cast(), &v, &[false; 7])?;
            } else if id == 26 {
                let mut arg = crate::f2::preagg::api::test_oracle::CPreaggIndexArg {
                    dim: args[1] as i32,
                    ..Default::default()
                };
                run_cb(
                    sift_rs_test_preagg_index_part as *mut c_void,
                    (&raw mut arg).cast(),
                )?;
                let v = [
                    arg.nparts as u32 as u64,
                    arg.tally.granules as u32 as u64,
                    arg.tally.with_dead as u32 as u64,
                    arg.tally.corrected as u32 as u64,
                    arg.tally.rescanned as u32 as u64,
                    arg.tally.mismatched as u32 as u64,
                    arg.tally.dead as u64,
                ];
                f2t_srf_put_rs(rsi.cast(), &v, &[false; 7])?;
            } else {
                let mut arg = crate::f2::preagg::api::test_oracle::CPreaggExclArg {
                    dim: args[1] as i32,
                    nullcol: args[3] as i32,
                    ..Default::default()
                };
                run_cb(
                    sift_rs_test_preagg_excl_part as *mut c_void,
                    (&raw mut arg).cast(),
                )?;
                let v = [
                    arg.tally.granules as u32 as u64,
                    arg.tally.with_excl as u32 as u64,
                    arg.tally.corrected as u32 as u64,
                    arg.tally.rescanned as u32 as u64,
                    arg.tally.mismatched as u32 as u64,
                    arg.tally.naive_mismatched as u32 as u64,
                    arg.tally.dead as u64,
                    arg.tally.not_null as u64,
                    arg.tally.overlap as u64,
                ];
                f2t_srf_put_rs(rsi.cast(), &v, &[false; 9])?;
            }
            sift_pdl_pg_index_close(rel, PDL_NO_LOCK)?;
            Ok(0)
        }
        25 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let mut entry = [0u8; 192];
            let (parts, n) = f2t_find_parts_rs(rel.cast(), fcinfo, &mut entry)?;
            let fg = sift_pdl_pg_f2t_find_gen(i64::from(n), parts.cast(), args[3])?;
            let d = fg as *const crate::shared::SiftPartDesc;
            let g = args[4] as u32;
            let pid = unsafe { core::ptr::read_unaligned(entry.as_ptr().cast::<u64>()) } as u32;
            let mut out = crate::f2::preagg::api::test_stats::CTestPreaggRunOut::default();
            if !unsafe { sift_rs_test_f2_preagg_run(rel.cast(), d, pid, g, &mut out) } {
                ereport_err(
                    0,
                    &format!("the part has no pre-aggregate or no dead rows in granule {g}"),
                    None,
                    None,
                )?;
            }
            let res = if out.fallback {
                format!(
                    "fallback ndead={} rows={} delta_ok={}",
                    out.ndead, out.nrows, out.delta_ok
                )
            } else {
                format!(
                    "delta ok={} cells={} live={}",
                    if out.ok { "true" } else { "false" },
                    out.cells,
                    out.live
                )
            };
            sift_pdl_pg_index_close(rel, PDL_NO_LOCK)?;
            cstr_text_datum(&res)
        }
        28 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let mut entry = [0u8; 192];
            let (parts, n) = f2t_find_parts_rs(rel.cast(), fcinfo, &mut entry)?;
            let cc = sift_pdl_pg_compact_candidates(i64::from(n), parts.cast())?;
            let nc = cc.0 as usize;
            let c = cc.1.cast::<u64>();
            let mut elems = Vec::with_capacity(nc.max(1));
            for i in 0..nc {
                elems.push(unsafe { *c.add(i) });
            }
            sift_pdl_pg_index_close(rel, PDL_NO_LOCK)?;
            let arr = sift_pdl_pg_construct_array_builtin(
                nc as i64,
                elems.as_mut_ptr().cast(),
                u64::from(PDL_INT8OID),
            )?;
            Ok(arr)
        }
        29 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ROW_EXCL_LOCK)?;
            let mut lo = [0u8; sift_abi::format::SIFT_BOUND_BYTES];
            let cg = sift_pdl_pg_f2t_compact_gens(fcinfo.cast(), rel)?;
            let gens = cg.1;
            let ng = cg.0;
            let isc = sift_pdl_pg_col_is_index(rel.cast())?;
            let f2 = isc != 0;
            let mut spec = [0u8; 176];
            sift_pdl_pg_f2t_spec(
                rel,
                spec.as_mut_ptr().cast(),
                u64::from(f2),
                u64::from(nargs >= 5 && !isnull[4] && args[4] != 0),
            )?;
            let mut globals = [0u64; 5];
            sift_pdl_compact_globals(globals.as_mut_ptr().cast());
            let remap_p = globals[0] as *mut bool;
            let fold_p = globals[1] as *mut *const c_void;
            let saved_fold = unsafe { *fold_p };
            unsafe {
                *remap_p = nargs < 6 || isnull[5] || args[5] != 0;
                if !f2 {
                    *fold_p = ptr::null();
                }
            }
            let ab = sift_pdl_pg_f2t_arg_bound(2, fcinfo.cast(), lo.as_mut_ptr().cast())?;
            let mut cres = CCompactResult::default();

            let run_r = sift_pdl_pg_compact_hot_cut(
                ng,
                rel,
                ab as *mut c_void,
                gens,
                spec.as_mut_ptr().cast(),
                (&raw mut cres).cast(),
                u64::from(f2),
                0,
                args[1],
            );
            unsafe {
                *remap_p = true;
                *fold_p = saved_fold;
            }
            let _ = sift_pdl_pg_f2t_check_compact_locks(rel, args[1]);
            let co = run_r?;
            let v = [
                co,
                cres.new_gen,
                cres.rows_in,
                cres.rows_out,
                cres.dead_dropped,
                cres.aborted_dropped,
                cres.frozen,
                cres.granules_copied,
                cres.granules_written,
                cres.bytes_out,
                cres.dict_cols_remapped,
                cres.dict_codes_remapped,
                cres.writer_bytes,
            ];
            sift_pdl_pg_index_close(rel, PDL_NO_LOCK)?;

            let rr = sift_pdl_pg_f2t_record_result(
                fcinfo.cast(),
                v.as_ptr().cast(),
                [false; 13].as_ptr().cast(),
            )?;
            Ok(rr)
        }
        30 => {
            let rel = sift_pdl_pg_f2t_open_col_index(fcinfo.cast(), PDL_ROW_EXCL_LOCK)?.cast();
            let mut lo = [0u8; sift_abi::format::SIFT_BOUND_BYTES];
            let cg = sift_pdl_pg_f2t_compact_gens(fcinfo.cast(), rel)?;
            let gens = cg.1;
            let ng = cg.0;
            sift_pdl_pg_f2t_require_nonnull(
                4,
                fcinfo.cast(),
                c"deleted_meanwhile".as_ptr().cast(),
            )?;
            sift_pdl_pg_f2t_arg_bound(2, fcinfo.cast(), lo.as_mut_ptr().cast())?;
            if nargs > 5 && !isnull[5] && args[5] != 0 {
                if ng == 0 {
                    ereport_err(
                        PDL_ERR_INVALID_PARAM,
                        "sift: generations array must not be empty",
                        None,
                        None,
                    )?;
                }
                sift_pdl_pg_compact_test_delete_aborted(
                    i64::from(args[4] as i32),
                    rel,
                    lo.as_mut_ptr().cast(),
                    args[1],
                    unsafe { core::ptr::read_unaligned(gens.cast::<u64>()) },
                )?;
            }
            let mut globals = [0u64; 5];
            sift_pdl_compact_globals(globals.as_mut_ptr().cast());
            let del_p = globals[2] as *mut i32;
            let xid_p = globals[3] as *mut bool;
            let wrk_p = globals[4] as *mut i32;
            let saved_workers = unsafe { *wrk_p };
            unsafe {
                *del_p = args[4] as i32;
                *xid_p = nargs > 6 && !isnull[6] && args[6] != 0;
                if nargs > 7 && !isnull[7] {
                    *wrk_p = args[7] as i32;
                }
            }
            let mut spec = [0u8; 176];
            sift_pdl_pg_f2t_spec(rel, spec.as_mut_ptr().cast(), 1, 0)?;
            let mut cres = CCompactResult::default();

            let run_r = sift_pdl_pg_compact_hot_cut(
                ng,
                rel,
                lo.as_mut_ptr().cast(),
                gens,
                spec.as_mut_ptr().cast(),
                (&raw mut cres).cast(),
                1,
                1,
                args[1],
            );
            unsafe {
                *del_p = 0;
                *xid_p = false;
                *wrk_p = saved_workers;
            }
            let _ = sift_pdl_pg_f2t_check_compact_locks(rel, args[1]);
            let co = run_r?;
            sift_pdl_pg_index_close(rel, PDL_NO_LOCK)?;
            Ok(co)
        }
        31 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let mut entry = [0u8; 192];
            let (parts, n) = f2t_find_parts_rs(rel.cast(), fcinfo, &mut entry)?;
            let pl = sift_pdl_pg_test_index(i64::from(n), rel, parts.cast())?;
            let ng = pl.0 as usize;
            let groups = pl.1.cast::<CCompactGroup>();
            let mut out = String::new();
            for k in 0..ng {
                if k > 0 {
                    out.push_str(" / ");
                }
                let g = unsafe { &*groups.add(k) };
                for i in 0..(g.n as usize) {
                    if i > 0 {
                        out.push(',');
                    }
                    use core::fmt::Write;
                    let _ = write!(out, "{}", unsafe { *g.gens.add(i) });
                }
            }
            sift_pdl_pg_index_close(rel, PDL_NO_LOCK)?;
            cstr_text_datum(&out)
        }
        32 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ROW_EXCL_LOCK)?;
            let n = args[1] as i32;
            let ts = sift_pdl_pg_test_spec(i64::from(n), rel)?;
            let part = unsafe {
                crate::host::sift_part_open(rel.cast(), ts.0 as u32, ts.1, 1).cast::<CPart>()
            };
            let (mut good, mut strides) = (0i32, 0i32);
            unsafe { sift_rs_test_f2_tstride_verify(rel.cast(), part, n, &mut good, &mut strides) };
            let mut nb = 0i32;
            let blocks = unsafe { crate::host::sift_part_blocks(part.cast(), &mut nb) };
            unsafe { crate::host::sift_fsm_release(rel.cast(), blocks, nb, 0) };
            let ngran = unsafe { (*part).hdr.ngranules };
            sift_pdl_pg_index_close(rel, PDL_NO_LOCK)?;
            cstr_text_datum(&format!(
                "granules={ngran} verified={good} strides={strides}"
            ))
        }
        33 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let mut entry = [0u8; 192];
            let (parts, n) = f2t_find_parts_rs(rel.cast(), fcinfo, &mut entry)?;
            let mut by_level = [0i64; 8];
            for p in unsafe { opt_slice(parts, n.max(0) as usize) } {
                let lv = (p.level as usize).min(7);
                by_level[lv] += p.nbytes as i64;
            }
            let mut d = [0u64; 8];
            for i in 0..8 {
                d[i] = by_level[i] as u64;
            }
            sift_pdl_pg_index_close(rel, PDL_NO_LOCK)?;
            let arr = sift_pdl_pg_construct_array_builtin(
                8,
                d.as_mut_ptr().cast(),
                u64::from(PDL_INT8OID),
            )?;
            Ok(arr)
        }
        34 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let mut entry = [0u8; 192];
            let (parts, n) = f2t_find_parts_rs(rel.cast(), fcinfo, &mut entry)?;
            let mut out = String::new();
            for i in 0..(n as usize) {
                let mut ng = 0u32;
                let crc = unsafe {
                    sift_rs_test_f2_part_digest_one(
                        rel.cast(),
                        parts.add(i),
                        args[1] as u32,
                        &mut ng,
                    )
                };
                if i > 0 {
                    out.push(',');
                }
                use core::fmt::Write;
                let _ = write!(out, "{ng}:{crc:08x}");
            }
            sift_pdl_pg_index_close(rel, PDL_NO_LOCK)?;
            cstr_text_datum(&out)
        }
        35 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let key_col0 = sift_pdl_first_key(rel);
            let mut entry = [0u8; 192];
            let (parts, n) = f2t_find_parts_rs(rel.cast(), fcinfo, &mut entry)?;
            let pid = unsafe { core::ptr::read_unaligned(entry.as_ptr().cast::<u64>()) } as u32;
            let mut o = crate::f2::preagg::api::test_stats::COrderScanOut::default();
            unsafe { sift_rs_test_f2_order_scan(rel.cast(), parts, n, pid, key_col0, &mut o) };
            sift_pdl_pg_index_close(rel, PDL_NO_LOCK)?;
            cstr_text_datum(&format!(
                "rows={} nulls={} ups={} downs={} parts_nulls_first={} parts_nulls_last={} parts_nulls_broken={}",
                o.rows, o.nulls, o.ups, o.downs, o.first, o.last, o.broken
            ))
        }
        36 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let ts = sift_pdl_pg_text_to_cstring(args[1])?;
            let op = unsafe { cstr_to_str(ts) };
            let loc = [
                sift_pdl_tablespace(rel.cast()),
                sift_pdl_database(rel.cast()),
                sift_pdl_rel_number(rel.cast()),
            ];
            let r: i64 = match op {
                "add" => {
                    sift_pdl_pg_qset_add(rel)?;
                    0
                }
                "remove" => {
                    unsafe { crate::host::sift_qset_remove(loc.as_ptr().cast()) };
                    0
                }
                "has" => i64::from(unsafe { crate::host::sift_qset_has(loc.as_ptr().cast()) }),
                "count" => i64::from(crate::host::sift_qset_count()),
                _ => (crate::host::sift_qset_generation()) as i64,
            };
            sift_pdl_pg_index_close(rel, PDL_NO_LOCK)?;
            Ok(r as u64)
        }
        _ => Ok(0),
    }
}

/* ---- C-ABI Exports & Rust-internal Test Helpers ---- */

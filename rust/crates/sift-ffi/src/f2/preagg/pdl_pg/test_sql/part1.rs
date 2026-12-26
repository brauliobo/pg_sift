//! Split submodule of `pdl_pg::test_sql`.

use super::*;

pub(super) fn dispatch_sql(fcinfo: *mut c_void, id: i32) -> Result<u64, SiftError> {
    let (nargs, args, isnull) = fc_args(fcinfo);
    match id {
        0 => {
            let mut o = [0u64; 2];
            qc(
                0,
                o.as_mut_ptr().cast(),
                if args[0] != 0 {
                    1usize as *const c_void
                } else {
                    ptr::null()
                },
                0,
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
            qc(0, o.as_mut_ptr().cast(), ptr::null(), 4);
            result_row(fcinfo, &o, &[false; 2])
        }
        4 => {
            let mut l = unsafe { core::mem::zeroed::<SiftDerivedLedger>() };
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
            let mut l = unsafe { core::mem::zeroed::<SiftDerivedLedger>() };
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
            let index = rel_open_op(2, args[0] as u32, PDL_ACCESS_SHARE_LOCK, true)?;
            let hg = call_a(6, &[index], &[], &[16, 0])?;
            let guarded = hg.u[0] != 0;
            let mut meta = unsafe { core::mem::zeroed::<CColMetaPageData>() };
            let _ma = call_a(6, &[index, (&raw mut meta).cast()], &[], &[7])?;
            let mut ledger = unsafe { core::mem::zeroed::<SiftDerivedLedger>() };
            unsafe {
                sift_derived_ledger_read(index, (&raw const meta).cast(), &mut ledger, false)
            };
            let _hu = call_a(6, &[index], &[u64::from(guarded)], &[16, 1])?;
            rel_close_op(3, index, PDL_ACCESS_SHARE_LOCK)?;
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
            let index = rel_open_op(2, args[0] as u32, PDL_SHARE_UPDATE_EXCL_LOCK, true)?;
            let am = rel_am(index);
            if am != qa(1, ptr::null(), ptr::null(), 0) as u32
                && am != qa(1, ptr::null(), ptr::null(), 1) as u32
            {
                ereport_err(
                    PDL_ERR_WRONG_OBJ_TYPE,
                    "expected a projection or preaggregate",
                    None,
                    None,
                )?;
            }
            let mut meta = unsafe { core::mem::zeroed::<CColMetaPageData>() };
            let mut ma = call_a(6, &[index, (&raw mut meta).cast()], &[], &[7])?;
            let mut ledger = unsafe { core::mem::zeroed::<SiftDerivedLedger>() };
            unsafe {
                sift_derived_ledger_read(index, (&raw const meta).cast(), &mut ledger, false)
            };
            if legacy != 0 {
                let mut next = ledger;
                next.legacy = legacy;
                next.validated = Default::default();
                let mut gbuf = [0u64; 175];
                let _gi = call_c(7, &[gbuf.as_mut_ptr().cast(), index], &[], &[6, 20])?;
                unsafe {
                    sift_derived_ledger_write(index, &next, &ledger, gbuf.as_mut_ptr().cast())
                };
                leaf_a(6, &mut ma)?;
                unsafe {
                    sift_derived_ledger_read(index, (&raw const meta).cast(), &mut ledger, false)
                };
            }
            rel_close_op(3, index, PDL_SHARE_UPDATE_EXCL_LOCK)?;
            Ok(if ledger.v3 {
                60
            } else if ledger.keyed {
                22
            } else if ledger.directory {
                21
            } else {
                20
            })
        }
        8 => {
            let index = rel_open_op(2, args[0] as u32, PDL_SHARE_UPDATE_EXCL_LOCK, true)?;
            if rel_am(index) != qa(1, ptr::null(), ptr::null(), 2) as u32 {
                ereport_err(PDL_ERR_WRONG_OBJ_TYPE, "expected a scope", None, None)?;
            }
            let mut meta = unsafe { core::mem::zeroed::<CColMetaPageData>() };
            let _ma = call_a(6, &[index, (&raw mut meta).cast()], &[], &[7])?;
            let mut ledger = unsafe { core::mem::zeroed::<SiftDerivedLedger>() };
            unsafe {
                sift_derived_ledger_read(index, (&raw const meta).cast(), &mut ledger, false)
            };
            let mut next = ledger;
            next.links_base_rows = false;
            next.header.total_linked_rows = 0;
            for i in 0..(ledger.n as usize) {
                let rec = unsafe { &*ledger.records.add(i) };
                if rec.link.src_gen < SIFT_DERIVED_CONTRIB_GEN_BASE {
                    next.header.total_linked_rows += rec.part.nrows;
                }
            }
            let mut gbuf = [0u8; 1400];
            let _gi = call_c(7, &[gbuf.as_mut_ptr().cast(), index], &[], &[6, 20])?;
            unsafe { sift_derived_ledger_write(index, &next, &ledger, gbuf.as_mut_ptr().cast()) };
            rel_close_op(3, index, PDL_SHARE_UPDATE_EXCL_LOCK)?;
            Ok(next.header.total_linked_rows)
        }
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
                rsi,
                paired: id == 10 && nargs > 1 && args[1] != 0,
            };
            let _a = call_c(
                9,
                &[rel, ptr::null_mut(), (&raw mut ctx).cast()],
                &[],
                &[15],
            )?;
            rel_close_op(3, rel, PDL_NO_LOCK)?;
            Ok(0)
        }
        13 => Ok(qc(0, ptr::null(), ptr::null(), 6) as u32 as u64),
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
                unsafe { sift_rs_test_preagg_storage_breakdown(rel, agg.as_mut_ptr()) };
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
                    f2t_srf_put_rs(rsi, &vals, &[false; 10])?;
                }
            } else {
                let mut agg = [crate::f2::preagg::api::test_stats::CPreaggSoaInfoAgg::default(); 2];
                unsafe { sift_rs_test_preagg_soa_info(rel, agg.as_mut_ptr()) };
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
                    f2t_srf_put_rs(rsi, &vals, &[false; 6])?;
                }
            }
            rel_close_op(5, rel, PDL_ACCESS_SHARE_LOCK)?;
            Ok(0)
        }
        22 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let mut vals = [0i64; 7];
            let fb = unsafe { sift_preagg_refresh_stats.contrib_tree_fallbacks };
            unsafe { sift_rs_test_preagg_contrib_tree_state(rel, fb, vals.as_mut_ptr()) };
            rel_close_op(3, rel, PDL_ACCESS_SHARE_LOCK)?;
            return_i64_row_rs(fcinfo, &vals)
        }
        23 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let mut vals = [0i64; 6];
            unsafe { sift_rs_test_derived_granule_coverage(rel, args[1], vals.as_mut_ptr()) };
            rel_close_op(3, rel, PDL_ACCESS_SHARE_LOCK)?;
            return_i64_row_rs(fcinfo, &vals)
        }
        24 | 26 | 27 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let rsi = f2t_srf_begin_rs(fcinfo)?;
            let run_cb = |cb: *mut c_void, arg: *mut c_void| call_c(9, &[rel, cb, arg], &[], &[15]);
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
                f2t_srf_put_rs(rsi, &v, &[false; 7])?;
            } else if id == 26 {
                let mut arg = crate::f2::preagg::api::test_oracle::CPreaggIndexArg {
                    dim: args[1] as c_int,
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
                f2t_srf_put_rs(rsi, &v, &[false; 7])?;
            } else {
                let mut arg = crate::f2::preagg::api::test_oracle::CPreaggExclArg {
                    dim: args[1] as c_int,
                    nullcol: args[3] as c_int,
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
                f2t_srf_put_rs(rsi, &v, &[false; 9])?;
            }
            rel_close_op(3, rel, PDL_NO_LOCK)?;
            Ok(0)
        }
        25 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let mut entry = [0u8; 192];
            let (parts, n) = f2t_find_parts_rs(rel, fcinfo, &mut entry)?;
            let fg = call_c(9, &[parts.cast()], &[args[3]], &[9, i64::from(n)])?;
            let d = fg.u[0] as *const crate::f2_derived_compact_ffi::SiftPartDesc;
            let g = args[4] as u32;
            let pid = unsafe { *(entry.as_ptr().cast::<u64>()) } as u32;
            let mut out = crate::f2::preagg::api::test_stats::CTestPreaggRunOut::default();
            if !unsafe { sift_rs_test_f2_preagg_run(rel, d, pid, g, &mut out) } {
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
            rel_close_op(3, rel, PDL_NO_LOCK)?;
            cstr_text_datum(&res)
        }
        28 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let mut entry = [0u8; 192];
            let (parts, n) = f2t_find_parts_rs(rel, fcinfo, &mut entry)?;
            let cc = call_c(9, &[parts.cast()], &[], &[20, i64::from(n)])?;
            let nc = cc.i[2] as usize;
            let c = cc.p[1].cast::<u64>();
            let mut elems = Vec::with_capacity(nc.max(1));
            for i in 0..nc {
                elems.push(unsafe { *c.add(i) });
            }
            rel_close_op(3, rel, PDL_NO_LOCK)?;
            let arr = call_c(
                9,
                &[elems.as_mut_ptr().cast()],
                &[u64::from(PDL_INT8OID)],
                &[16, nc as i64],
            )?;
            Ok(arr.u[0])
        }
        29 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ROW_EXCL_LOCK)?;
            let mut lo = [0u8; 32];
            let cg = call_c(9, &[fcinfo, rel], &[], &[10])?;
            let gens = cg.p[2];
            let ng = cg.i[1];
            let isc = call_b(2, &[rel], &[], &[0, 17])?;
            let f2 = isc.u[0] != 0;
            let mut spec = [0u8; 176];
            let _sp = call_c(
                9,
                &[rel, spec.as_mut_ptr().cast()],
                &[
                    u64::from(f2),
                    u64::from(nargs >= 5 && !isnull[4] && args[4] != 0),
                ],
                &[11],
            )?;
            let mut globals = [0u64; 5];
            qc(0, globals.as_mut_ptr().cast(), ptr::null(), 13);
            let remap_p = globals[0] as *mut bool;
            let fold_p = globals[1] as *mut *const c_void;
            let saved_fold = unsafe { *fold_p };
            unsafe {
                *remap_p = nargs < 6 || isnull[5] || args[5] != 0;
                if !f2 {
                    *fold_p = ptr::null();
                }
            }
            let ab = call_c(9, &[fcinfo, lo.as_mut_ptr().cast()], &[], &[12, 2])?;
            let mut cres = CCompactResult::default();
            let mut co = SiftPdlArgs::default();
            co.i[0] = 21;
            co.i[1] = ng;
            co.p[0] = rel;
            co.p[1] = ab.u[0] as *mut c_void;
            co.p[2] = gens;
            co.p[3] = spec.as_mut_ptr().cast();
            co.p[4] = (&raw mut cres).cast();
            co.u[1] = u64::from(f2);
            co.u[3] = args[1];
            let run_r = leaf_c(9, &mut co);
            unsafe {
                *remap_p = true;
                *fold_p = saved_fold;
            }
            let _ = call_c(9, &[rel], &[args[1]], &[13]);
            run_r?;
            let v = [
                co.u[0],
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
            rel_close_op(3, rel, PDL_NO_LOCK)?;
            let mut rr = SiftPdlArgs::default();
            rr.i[0] = 7;
            rr.p[0] = fcinfo;
            rr.p[1] = v.as_ptr().cast_mut().cast();
            rr.p[2] = [false; 13].as_ptr().cast_mut().cast();
            leaf_c(9, &mut rr)?;
            Ok(rr.u[0])
        }
        30 => {
            let oc = call_c(9, &[fcinfo], &[PDL_ROW_EXCL_LOCK], &[4])?;
            let rel = oc.u[0] as *mut c_void;
            let mut lo = [0u8; 32];
            let cg = call_c(9, &[fcinfo, rel], &[], &[10])?;
            let gens = cg.p[2];
            let ng = cg.i[1];
            let _rn = call_c(
                9,
                &[fcinfo, c"deleted_meanwhile".as_ptr().cast_mut().cast()],
                &[],
                &[14, 4],
            )?;
            let _ab = call_c(9, &[fcinfo, lo.as_mut_ptr().cast()], &[], &[12, 2])?;
            if nargs > 5 && !isnull[5] && args[5] != 0 {
                if ng == 0 {
                    ereport_err(
                        PDL_ERR_INVALID_PARAM,
                        "sift: generations array must not be empty",
                        None,
                        None,
                    )?;
                }
                let _da = call_c(
                    9,
                    &[rel, lo.as_mut_ptr().cast()],
                    &[args[1], unsafe { *gens.cast::<u64>() }],
                    &[22, i64::from(args[4] as i32)],
                )?;
            }
            let mut globals = [0u64; 5];
            qc(0, globals.as_mut_ptr().cast(), ptr::null(), 13);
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
            let _sp = call_c(9, &[rel, spec.as_mut_ptr().cast()], &[1], &[11])?;
            let mut cres = CCompactResult::default();
            let mut co = SiftPdlArgs::default();
            co.i[0] = 21;
            co.i[1] = ng;
            co.p[0] = rel;
            co.p[1] = lo.as_mut_ptr().cast();
            co.p[2] = gens;
            co.p[3] = spec.as_mut_ptr().cast();
            co.p[4] = (&raw mut cres).cast();
            co.u[1] = 1;
            co.u[2] = 1;
            co.u[3] = args[1];
            let run_r = leaf_c(9, &mut co);
            unsafe {
                *del_p = 0;
                *xid_p = false;
                *wrk_p = saved_workers;
            }
            let _ = call_c(9, &[rel], &[args[1]], &[13]);
            run_r?;
            rel_close_op(3, rel, PDL_NO_LOCK)?;
            Ok(co.u[0])
        }
        31 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let mut entry = [0u8; 192];
            let (parts, n) = f2t_find_parts_rs(rel, fcinfo, &mut entry)?;
            let pl = call_c(9, &[rel, parts.cast()], &[], &[23, i64::from(n)])?;
            let ng = pl.i[2] as usize;
            let groups = pl.p[2].cast::<CCompactGroup>();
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
            rel_close_op(3, rel, PDL_NO_LOCK)?;
            cstr_text_datum(&out)
        }
        32 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ROW_EXCL_LOCK)?;
            let n = args[1] as i32;
            let ts = call_c(9, &[rel], &[], &[26, i64::from(n)])?;
            let part = unsafe {
                crate::r3_f2_gp_ffi::f2_part_ffi::sift_part_open(rel, ts.u[0] as u32, ts.u[1], 1)
                    .cast::<CPart>()
            };
            let (mut good, mut strides) = (0i32, 0i32);
            unsafe { sift_rs_test_f2_tstride_verify(rel, part, n, &mut good, &mut strides) };
            let mut nb = 0i32;
            let blocks = unsafe {
                crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_blocks(part.cast(), &mut nb)
            };
            unsafe {
                crate::f2::manifest::fsm_rt_release::sift_fsm_release(rel, blocks.cast(), nb, 0);
            }
            let ngran = unsafe { (*part).hdr.ngranules };
            rel_close_op(3, rel, PDL_NO_LOCK)?;
            cstr_text_datum(&format!(
                "granules={ngran} verified={good} strides={strides}"
            ))
        }
        33 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let mut entry = [0u8; 192];
            let (parts, n) = f2t_find_parts_rs(rel, fcinfo, &mut entry)?;
            let mut by_level = [0i64; 8];
            for i in 0..(n as usize) {
                let p = unsafe { &*parts.add(i) };
                let lv = (p.level as usize).min(7);
                by_level[lv] += p.nbytes as i64;
            }
            let mut d = [0u64; 8];
            for i in 0..8 {
                d[i] = by_level[i] as u64;
            }
            rel_close_op(3, rel, PDL_NO_LOCK)?;
            let arr = call_c(
                9,
                &[d.as_mut_ptr().cast()],
                &[u64::from(PDL_INT8OID)],
                &[16, 8],
            )?;
            Ok(arr.u[0])
        }
        34 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let mut entry = [0u8; 192];
            let (parts, n) = f2t_find_parts_rs(rel, fcinfo, &mut entry)?;
            let mut out = String::new();
            for i in 0..(n as usize) {
                let mut ng = 0u32;
                let crc = unsafe {
                    sift_rs_test_f2_part_digest_one(rel, parts.add(i), args[1] as u32, &mut ng)
                };
                if i > 0 {
                    out.push(',');
                }
                use core::fmt::Write;
                let _ = write!(out, "{ng}:{crc:08x}");
            }
            rel_close_op(3, rel, PDL_NO_LOCK)?;
            cstr_text_datum(&out)
        }
        35 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let key_col0 = qc(0, rel, ptr::null(), 12) as i32;
            let mut entry = [0u8; 192];
            let (parts, n) = f2t_find_parts_rs(rel, fcinfo, &mut entry)?;
            let pid = unsafe { *(entry.as_ptr().cast::<u64>()) } as u32;
            let mut o = crate::f2::preagg::api::test_stats::COrderScanOut::default();
            unsafe { sift_rs_test_f2_order_scan(rel, parts, n, pid, key_col0, &mut o) };
            rel_close_op(3, rel, PDL_NO_LOCK)?;
            cstr_text_datum(&format!(
                "rows={} nulls={} ups={} downs={} parts_nulls_first={} parts_nulls_last={} parts_nulls_broken={}",
                o.rows, o.nulls, o.ups, o.downs, o.first, o.last, o.broken
            ))
        }
        36 => {
            let rel = f2t_open_index_rs(fcinfo, PDL_ACCESS_SHARE_LOCK)?;
            let ts = call_c(9, &[], &[args[1]], &[18])?;
            let op = unsafe { cstr_to_str(ts.u[0] as *const c_char) };
            let loc = [
                qa(0, rel, ptr::null(), 9) as u32,
                qa(0, rel, ptr::null(), 10) as u32,
                qa(0, rel, ptr::null(), 8) as u32,
            ];
            let r: i64 = match op {
                "add" => {
                    let _a = call_c(9, &[rel], &[], &[24])?;
                    0
                }
                "remove" => {
                    unsafe {
                        crate::tbc_rest_ffi::quar_qset::sift_qset_remove(loc.as_ptr().cast());
                    }
                    0
                }
                "has" => i64::from(unsafe {
                    crate::tbc_rest_ffi::quar_qset::sift_qset_has(loc.as_ptr().cast())
                }),
                "count" => i64::from({ crate::tbc_rest_ffi::quar_qset::sift_qset_count() }),
                _ => ({ crate::tbc_rest_ffi::quar_qset::sift_qset_generation() }) as i64,
            };
            rel_close_op(3, rel, PDL_NO_LOCK)?;
            Ok(r as u64)
        }
        _ => Ok(0),
    }
}

/* ---- C-ABI Exports & Rust-internal Test Helpers ---- */

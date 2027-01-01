#[cfg(feature = "host-pg")]
use sift_pg_base::pg::McxtOps;
#[cfg(all(feature = "host-pg", feature = "testing"))]
macro_rules! wbuf_test {
    ($run:ident, $args:ident { $($field:ident),+ $(,)? }) => {
        |$($field),+| unsafe {
            crate::f1::wbuf::test_sql::$run(crate::f1::wbuf::test_sql::$args { $($field),+ })
        }
    };
}
#[cfg(all(feature = "host-pg", feature = "testing"))]
macro_rules! unit_damage {
    ($run:ident) => {
        |seg, u, max_blobs, d, err| unsafe {
            sift_pg_base::guard::run_ffi(err, || crate::f1::seg::test_set_damage::$run(&*seg, u, max_blobs, &mut *d))
        }
    };
}
pub(super) const COL_F1: sift_pg_col::host::f1::F1Host = sift_pg_col::host::f1::F1Host {
    #[cfg(feature = "host-pg")]
    sift_col_returns_str: crate::f1::amscan::core::sift_col_returns_str,
    #[cfg(feature = "host-pg")]
    sift_rs_conn_enable: crate::f1::conn::driver::sift_rs_conn_enable,
    #[cfg(feature = "host-pg")]
    sift_rs_conn_inserted_rows: crate::f1::conn::driver::sift_rs_conn_inserted_rows,
    #[cfg(feature = "host-pg")]
    sift_conn_integer_type: crate::f1::conn::decl::sift_conn_integer_type,
    #[cfg(feature = "host-pg")]
    sift_conn_parse: crate::f1::conn::decl::sift_conn_parse,
    #[cfg(feature = "host-pg")]
    sift_conn_specs_free: crate::f1::conn::decl::sift_conn_specs_free,
    #[cfg(feature = "host-pg")]
    sift_conn_keys_free: crate::f1::conn::sift_conn_keys_free,
    #[cfg(feature = "host-pg")]
    sift_conn_tags_add: crate::f1::conn::sift_conn_tags_add,
    #[cfg(feature = "host-pg")]
    sift_conn_why_name: crate::f1::conn::sift_conn_why_name,
    #[cfg(feature = "host-pg")]
    sift_rs_conn_changed: |heap, index, stamp, snap, cap, adds, mode, tags, keys_out, out| unsafe {
        crate::f1::conn::sift_rs_conn_changed(crate::f1::conn::SiftRsConnChangedArgs {
            heap,
            index,
            stamp,
            snap,
            cap,
            adds,
            mode,
            tags,
            keys_out,
            out,
        })
    },
    #[cfg(feature = "host-pg")]
    sift_rs_conn_gen: crate::f1::conn::sift_rs_conn_gen,
    #[cfg(feature = "host-pg")]
    sift_rs_conn_take: crate::f1::conn::sift_rs_conn_take,
    sift_colk_cut_near: crate::f1::core::order_bound::sift_colk_cut_near,
    sift_col_decimal_to_w128: crate::f1::core::wide::sift_col_decimal_to_w128,
    sift_col_numimg_from_text: crate::f1::core::wide::sift_col_numimg_from_text,
    sift_col_numimg_to_text: crate::f1::core::wide::sift_col_numimg_to_text,
    sift_col_w128_to_decimal: crate::f1::core::wide::sift_col_w128_to_decimal,
    sift_dv_slots_of: crate::f1::dml::tomb_dv::sift_dv_slots_of,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_ensure_all: crate::f1::ks::rel::sift_rs_ks_ensure_all,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_find: crate::f1::ks::rel::sift_rs_ks_find,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_finish_drops: crate::f1::ks::rel::sift_rs_ks_finish_drops,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_finish_layout: crate::f1::ks::rel::sift_rs_ks_finish_layout,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_follow_names: crate::f1::ks::rel::sift_rs_ks_follow_names,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_follow_owner: crate::f1::ks::rel::sift_rs_ks_follow_owner,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_note_drop: crate::f1::ks::rel::sift_rs_ks_note_drop,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_close: crate::f1::ks::run::sift_rs_ks_close,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_find_code: crate::f1::ks::run::sift_rs_ks_find_code,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_name_matches: crate::f1::ks::run::sift_rs_ks_name_matches,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_open_epoch: crate::f1::ks::run::sift_rs_ks_open_epoch,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_refresh: crate::f1::ks::run::sift_rs_ks_refresh,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_string: crate::f1::ks::run::sift_rs_ks_string,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_word_codes: |ks_ptr,
                            words,
                            nwords,
                            out_ptr,
                            nout_ptr,
                            cap_ptr,
                            all_matched_out,
                            limit,
                            room_out,
                            err| unsafe {
        crate::f1::ks::run::sift_rs_ks_word_codes(crate::f1::ks::run::SiftRsKsWordCodesArgs {
            ks_ptr,
            words,
            nwords,
            out_ptr,
            nout_ptr,
            cap_ptr,
            all_matched_out,
            limit,
            room_out,
            err,
        })
    },
    #[cfg(feature = "host-pg")]
    sift_rs_ks_collect_old_extents: crate::f1::ks::run_write::sift_rs_ks_collect_old_extents,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_intern: crate::f1::ks::run_write::sift_rs_ks_intern,
    #[cfg(feature = "host-pg")]
    sift_rs_ks_merge_current_check: crate::f1::ks::run_write::sift_rs_ks_merge_current_check,
    #[cfg(feature = "host-pg")]
    sift_rs_col_fold_due: |index, out| unsafe { *out = crate::f1::maint::fold::sift_rs_col_fold_due(&*index)?; Ok(()) },
    #[cfg(feature = "host-pg")]
    sift_rs_col_fold_marks: |index, out| unsafe { *out = crate::f1::maint::fold::sift_rs_col_fold_marks(&*index)?; Ok(()) },
    #[cfg(feature = "host-pg")]
    sift_rs_maint_wbuf_read_due_idx: |index, out| unsafe { *out = crate::f1::maint::merge::driver::sift_rs_maint_wbuf_read_due_idx(&*index)?; Ok(()) },
    #[cfg(feature = "host-pg")]
    sift_rs_col_adopt_partitions: |index, out| unsafe { *out = crate::f1::maint::ops::sift_rs_col_adopt_partitions(&*index)?; Ok(()) },
    sift_cpagg_auto_list: |opt, autolist| unsafe { let (list, auto) = crate::f1::pagg::opt::sift_cpagg_auto_list(opt.as_ref().map(|c| core::ffi::CStr::from_ptr(c))); sift_pg_base::guard::write_opt(autolist, auto); list.as_ptr() },
    sift_cpagg_leaf_list: crate::f1::pagg::opt::sift_cpagg_leaf_list,
    sift_cpagg_calendar_syntax: crate::f1::pagg::opt_parse::sift_cpagg_calendar_syntax,
    sift_cpagg_rollup_syntax: crate::f1::pagg::opt_parse::sift_cpagg_rollup_syntax,
    sift_cpagg_rows_syntax: |opt| unsafe { crate::f1::pagg::opt_parse::sift_cpagg_rows_syntax(sift_pg_base::guard::opt_cstr(opt)) },
    sift_cpagg_syntax: crate::f1::pagg::opt_parse::sift_cpagg_syntax,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    col_leaf_fold_check_impl: crate::f1::root::rel_cache_api::col_leaf_fold_check_impl,
    #[cfg(feature = "host-pg")]
    col_pre_stats_impl: crate::f1::root::rel_cache_api::col_pre_stats_impl,
    #[cfg(feature = "host-pg")]
    row_key_attno_impl: crate::f1::root::rowkey::row_key_attno_impl,
    #[cfg(feature = "host-pg")]
    sift_col_row_key_check: crate::f1::root::rowkey::sift_col_row_key_check,
    #[cfg(feature = "host-pg")]
    sift_col_row_key_on: crate::f1::root::rowkey::sift_col_row_key_on,
    #[cfg(feature = "host-pg")]
    sift_col_track_on: crate::f1::root::rowkey::sift_col_track_on,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    unit_room_after_failure: crate::f1::seg::test::unit_room_after_failure,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    unit_room_at_exit: crate::f1::seg::test::unit_room_at_exit,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_changed_emit: |rsi, why, keys, nkeys| unsafe { crate::f1::root::test_scope_sql::sift_rs_test_changed_emit(&mut *rsi, why, sift_pg_base::guard::opt_slice(keys, nkeys as usize)) },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_i64_contains: |members, n, fk| unsafe { crate::f1::root::test_scope_sql::sift_rs_test_i64_contains(sift_pg_base::guard::opt_slice(members, n as usize), fk) },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_scope_expand_emit: |rsi, rows, keys, n| unsafe { crate::f1::root::test_scope_sql::sift_rs_test_scope_expand_emit(&mut *rsi, sift_pg_base::guard::opt_slice(rows, n as usize), sift_pg_base::guard::opt_slice(keys, n as usize)) },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_scope_floor_emit: crate::f1::root::test_scope_sql::sift_rs_test_scope_floor_emit,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_scope_legs_emit: crate::f1::root::test_scope_sql::sift_rs_test_scope_legs_emit,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_scope_price_sql: |fcinfo, is_refresh, out, err| unsafe { sift_pg_base::guard::run_ffi(err, || crate::f1::root::test_scope_sql::sift_rs_test_scope_price_sql(&mut *fcinfo, is_refresh, &mut *out)) },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_scope_stamps_emit: |rsi, why, nj, st| unsafe { crate::f1::root::test_scope_sql::sift_rs_test_scope_stamps_emit(&mut *rsi, why, sift_pg_base::guard::opt_slice(st, if why == crate::f1::consts::SIFT_CONN_OK { nj.max(0) as usize } else { 1 })) },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_take_or_gen_tuple: |fcinfo, mode, a_i64, b_u64, c_u32, b_f64, flag, why, out| unsafe {
        crate::f1::root::test_scope_sql::sift_rs_test_take_or_gen_tuple(
            crate::f1::root::test_scope_sql::SiftRsTestTakeOrGenTupleArgs {
                fcinfo,
                mode,
                a_i64,
                b_u64,
                c_u32,
                b_f64,
                flag,
                why,
                out,
            },
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_page_tombs: |a, na, lo, offmask, any_io, own_io| unsafe { crate::f1::root::test_sql::sift_rs_test_page_tombs(sift_pg_base::guard::opt_slice(a, na as usize), lo, sift_pg_base::guard::opt_slice(offmask, sift_abi::format::SIFT_OFFMASK_WORDS), &mut *any_io, &mut *own_io) },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_part_bounds: |rsi, index, mcxt, segs, parts, np, rows_within| unsafe { let parts = sift_pg_base::guard::opt_slice(parts, np.max(0) as usize);
        let nsegs = parts.iter().map(|p| (p.first + p.n) as usize).max().unwrap_or(0);
        crate::f1::root::test_sql::sift_rs_test_part_bounds(&mut *rsi, index, &*mcxt, sift_pg_base::guard::opt_slice(segs, nsegs), parts, |seg, lo, hi| {
            let mut ok = false;
            let bound = |b: Option<&_>| b.map_or(core::ptr::null(), core::ptr::from_ref);
            let seg = core::ptr::from_ref(seg).cast_mut();
            sift_pg_base::host_result!(rows_within(seg.cast(), bound(lo), bound(hi), &mut ok)).map(|()| ok)
        }) },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_seg_inspect: |which, rsi, index, mcxt, segs, nsegs, leaf, arg_i64, s_ptr, s_len, op_code, err| unsafe {
        crate::f1::root::test_sql::sift_rs_test_seg_inspect(crate::f1::root::test_sql::SiftRsTestSegInspectArgs {
            which,
            rsi,
            index,
            mcxt,
            segs,
            nsegs,
            leaf,
            arg_i64,
            s_ptr,
            s_len,
            op_code,
            err,
        })
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_sort_tombs_by_seq: |all, n| unsafe { crate::f1::root::test_sql::sift_rs_test_sort_tombs_by_seq(sift_pg_base::guard::opt_slice_mut(all, n as usize)) },
    #[cfg(feature = "host-pg")]
    sift_rs_col_log: |index, entries, out_log| unsafe { *out_log = crate::f1::root::tomblog::sift_rs_col_log(index, entries)?; Ok(()) },
    #[cfg(feature = "host-pg")]
    sift_rs_col_log_cache_stats: |entries_out, bytes_out| unsafe { (*entries_out, *bytes_out) = crate::f1::root::tomblog::sift_rs_col_log_cache_stats() },
    #[cfg(feature = "host-pg")]
    sift_rs_col_log_create: |index, err| unsafe { sift_pg_base::guard::run_ffi(err, || crate::f1::root::tomblog::sift_rs_col_log_create(index)) },
    #[cfg(feature = "host-pg")]
    sift_rs_col_filter_group: crate::f1::scan::filter::sift_rs_col_filter_group,
    #[cfg(feature = "host-pg")]
    sift_rs_col_filter_points: crate::f1::scan::filter::sift_rs_col_filter_points,
    #[cfg(feature = "host-pg")]
    sift_rs_col_vet: crate::f1::scan::filter::sift_rs_col_vet,
    #[cfg(feature = "host-pg")]
    sift_rs_col_read: crate::f1::scan::read::ops::sift_rs_col_read,
    #[cfg(feature = "host-pg")]
    sift_rs_col_tids: crate::f1::scan::read::ops::sift_rs_col_tids,
    #[cfg(feature = "host-pg")]
    sift_col_counters: crate::f1::scan::source::ops::sift_col_counters,
    #[cfg(feature = "host-pg")]
    sift_col_def: crate::f1::scan::source::ops::sift_col_def,
    #[cfg(feature = "host-pg")]
    sift_col_ncols: crate::f1::scan::source::ops::sift_col_ncols,
    #[cfg(feature = "host-pg")]
    sift_col_sel_count: crate::f1::scan::source::ops::sift_col_sel_count,
    #[cfg(feature = "host-pg")]
    sift_col_sel_idx: crate::f1::scan::source::ops::sift_col_sel_idx,
    #[cfg(feature = "host-pg")]
    sift_rs_col_begin_zones: |src, preds, npreds, zones, nzones, sb_lo, sb_hi, err| unsafe {
        crate::f1::scan::source::ops::sift_rs_col_begin_zones(crate::f1::scan::source::ops::SiftRsColBeginZonesArgs {
            src: &mut *src.cast(),
            preds,
            npreds,
            zones,
            nzones,
            sb_lo,
            sb_hi,
            err,
        })
    },
    #[cfg(feature = "host-pg")]
    sift_rs_col_close: crate::f1::scan::source::ops::sift_rs_col_close,
    #[cfg(feature = "host-pg")]
    sift_rs_col_next: crate::f1::scan::source::ops::sift_rs_col_next,
    #[cfg(feature = "host-pg")]
    sift_rs_col_open: |heap, index, snapshot, mcxt, flags, view, keys, out, err| unsafe {
        crate::f1::scan::source::ops::sift_rs_col_open(crate::f1::scan::source::ops::SiftRsColOpenArgs {
            heap: &*heap,
            index: &*index,
            snapshot,
            mcxt,
            flags,
            view,
            keys,
            out,
            err,
        })
    },
    #[cfg(feature = "host-pg")]
    sift_rs_col_sel_all: crate::f1::scan::source::ops::sift_rs_col_sel_all,
    #[cfg(feature = "host-pg")]
    sift_col_unit_stored: crate::f1::scan::unit::seg::sift_col_unit_stored,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_scope_fill_begin_rel: |mcxt, rel, btree, member, key, rows, out, err| unsafe {
        crate::f1::scope::fill::sift_rs_scope_fill_begin_rel(crate::f1::scope::fill::SiftRsScopeFillBeginRelArgs {
            mcxt,
            rel,
            btree,
            member,
            key,
            rows,
            out,
            err,
        })
    },
    #[cfg(feature = "host-pg")]
    sift_rs_scope_fill_end: crate::f1::scope::fill::sift_rs_scope_fill_end,
    #[cfg(feature = "host-pg")]
    sift_rs_scope_fill_expand: |f, scope, fk, nulls, nrows, row_out, key_out, cap_io, out_n| unsafe {
        crate::f1::scope::fill_expand::sift_rs_scope_fill_expand(
            crate::f1::scope::fill_expand::SiftRsScopeFillExpandArgs {
                st: crate::f1::scope::fill::ScopeFillState::borrow_mut(&mut *f),
                scope,
                fk,
                nulls,
                nrows,
                row_out,
                key_out,
                cap_io,
                out_n,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_cseg_close: crate::f1::seg::core_exports::sift_rs_cseg_close,
    #[cfg(feature = "host-pg")]
    sift_rs_cseg_open: crate::f1::seg::core_exports::sift_rs_cseg_open,
    #[cfg(feature = "host-pg")]
    sift_rs_cseg_unit_view: crate::f1::seg::core_exports::sift_rs_cseg_unit_view,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_seg_span: |which, seg, off, len, used, out, err| unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            let cx = sift_pg_base::pg::McxtRef::from_raw(core::ptr::null_mut());
            let span = crate::f1::seg::test::damage_span(&*seg, cx, which)?;
            *out = span.is_some();
            if let Some(span) = span {
                *off = span.offset;
                *len = span.len;
                *used = span.used.map_or(core::ptr::null_mut(), <[u8]>::as_mut_ptr);
            }
            Ok(())
        })
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_unit_run_damage: unit_damage!(sift_rs_test_unit_run_damage),
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_unit_set_damage: unit_damage!(sift_rs_test_unit_set_damage),
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_col_damage_step: |section, sc, seg, u, tally, flags| unsafe {
        crate::f1::seg::test_unit_cube_damage::sift_rs_test_col_damage_step(
            section,
            &*sc,
            seg.as_ref(),
            u,
            &mut *tally.cast(),
            &mut *flags,
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_unit_cube_damage: |seg, u, rows, spec, cx, r| unsafe {
        crate::f1::seg::test_unit_cube_damage::sift_rs_test_unit_cube_damage(
            &*seg,
            u,
            rows,
            spec.as_ref(),
            sift_pg_base::pg::McxtRef::from_raw(cx),
            &mut *r,
        )
    },
    #[cfg(feature = "host-pg")]
    sift_scope_paid: crate::f1::store::eng::sift_scope_paid,
    #[cfg(feature = "host-pg")]
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_col_pagg_fold: |src,
                                 sc,
                                 dim,
                                 meas,
                                 unitcx,
                                 units_out,
                                 answered_out,
                                 ng_out,
                                 rows_out,
                                 total_out,
                                 cbs| unsafe {
        let (units, answered, ng, rows, total) = crate::f1::store_run::test_query::sift_rs_test_col_pagg_fold(
            &mut *src.cast(),
            &*sc,
            dim,
            meas,
            sift_pg_base::pg::McxtRef::from_raw(unitcx),
            &*cbs,
        )?;
        units_out.write(units);
        answered_out.write(answered);
        ng_out.write(ng);
        rows_out.write(rows);
        total_out.write(total);
        Ok(())
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_col_tids: |rsi, src, top, ntop, grp, ngrp, flags, sb_shift, cbs| unsafe {
        let rows = sift_pg_base::pg::borrow::PgRef::from_raw(rsi.cast())
            .ok_or_else(|| sift_host::SiftError::invariant("a query test has a result set"))?;
        crate::f1::store_run::test_query::sift_rs_test_col_tids(
            rows,
            &mut *src.cast(),
            sift_pg_base::guard::opt_slice(top, ntop.max(0) as usize),
            sift_pg_base::guard::opt_slice(grp, ngrp.max(0) as usize),
            flags,
            sb_shift,
            &*cbs,
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_col_types: |rsi, src, ncols, leaf, tagmask, deftag, mixed, cbs| unsafe {
        let rows = sift_pg_base::pg::borrow::PgRef::from_raw(rsi.cast())
            .ok_or_else(|| sift_host::SiftError::invariant("a query test has a result set"))?;
        crate::f1::store_run::test_query::sift_rs_test_col_types(
            rows,
            &mut *src.cast(),
            ncols,
            leaf,
            tagmask,
            deftag,
            mixed,
            &*cbs,
        )
    },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_col_zone_flags: crate::f1::store_run::test_query::sift_rs_test_col_zone_flags,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_col_zones: crate::f1::store_run::test_query::sift_rs_test_col_zones,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_parse_query: |sc, text, mcxt, cbs, out_top, out_ntop, out_grp, out_ngrp, out_gpreds| unsafe {
        let q = crate::f1::store_run::test_query::sift_rs_test_parse_query(
            &*sc,
            sift_pg_base::guard::cstr_or_empty(text),
            sift_pg_base::pg::McxtRef::from_raw(mcxt),
            &*cbs,
        )?;
        out_top.write(q.top.as_mut_ptr());
        out_ntop.write(q.top.len() as i32);
        out_grp.write(q.groups.as_mut_ptr());
        out_ngrp.write(q.groups.len() as i32);
        out_gpreds.write(q.predicates.as_ptr().cast_mut());
        Ok(())
    },
    #[cfg(feature = "host-pg")]
    sift_rs_colw_test: |def, typid, op, nvals, vals, isnull, mcxt, t| unsafe {
        let n = nvals.max(0) as usize;
        t.write(Default::default());
        crate::f1::store_run::widescan::sift_rs_colw_test(
            &*def,
            typid,
            op,
            sift_pg_base::guard::opt_slice(vals, n),
            sift_pg_base::guard::opt_slice(isnull, n),
            sift_pg_base::pg::McxtRef::from_raw(mcxt),
            &mut *t,
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_cwbuf_arena_gc: crate::f1::wbuf::arena::ops::sift_rs_cwbuf_arena_gc,
    #[cfg(feature = "host-pg")]
    sift_rs_wbuf_arena_test_slots: crate::f1::wbuf::arena::ops::sift_rs_wbuf_arena_test_slots,
    #[cfg(feature = "host-pg")]
    sift_cwbuf_key_reads_reset: crate::f1::wbuf::batches::sift_cwbuf_key_reads_reset,
    #[cfg(feature = "host-pg")]
    sift_cwbuf_last_set: |out| unsafe { sift_pg_base::guard::write_opt(out, crate::f1::wbuf::batches::sift_cwbuf_last_set()) },
    #[cfg(feature = "host-pg")]
    sift_cwbuf_key_leaf: |index| unsafe { crate::f1::wbuf::core_wbuf::wbuf_key_leaf_ref(&*index) },
    #[cfg(feature = "host-pg")]
    sift_rs_cwbuf_summary: |index, entry, rows, pages| unsafe { let (nr, np) = crate::f1::wbuf::lookup::sift_rs_cwbuf_summary(&*index, &*entry)?; sift_pg_base::guard::write_opt(rows, nr); sift_pg_base::guard::write_opt(pages, np); Ok(()) },
    #[cfg(feature = "host-pg")]
    sift_rs_cwbuf_seal: |index, force, out| unsafe { sift_pg_base::guard::write_opt(out, crate::f1::wbuf::pending::sift_rs_cwbuf_seal(&*index, force)?); Ok(()) },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_append: wbuf_test!(
        sift_rs_test_wbuf_append,
        SiftRsTestWbufAppendArgs { index, sc, seed, first, n, busy, cbs, crossed_out }
    ),
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_batches: wbuf_test!(
        sift_rs_test_wbuf_batches,
        SiftRsTestWbufBatchesArgs { rsinfo, index, sc, mcxt, segs, nsegs, snap_ver, seed, shared, dirver, cbs }
    ),
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_delete: |index, segs, n, modulus, stats, removed, err| unsafe { sift_pg_base::guard::run_ffi(err, || { *removed = crate::f1::wbuf::test_sql::sift_rs_test_wbuf_delete(&*index, sift_pg_base::guard::opt_slice(segs, n.max(0) as usize), modulus, stats.cast::<sift_abi::handles::SiftAggScanStats>().as_ref())?; Ok(()) }) },
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_inspect: wbuf_test!(
        sift_rs_test_wbuf_inspect,
        SiftRsTestWbufInspectArgs { rsinfo, index, sc, segs, nsegs, want_pages, cbs, err }
    ),
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_keyed: wbuf_test!(
        sift_rs_test_wbuf_keyed,
        SiftRsTestWbufKeyedArgs {
            rsinfo,
            index,
            sc,
            mcxt,
            segs,
            nsegs,
            snap_ver,
            seed,
            key_leaf,
            any_range,
            lo,
            hi,
            cbs
        }
    ),
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_rows: wbuf_test!(
        sift_rs_test_wbuf_rows,
        SiftRsTestWbufRowsArgs { rsinfo, index, sc, mcxt, segs, nsegs, seed, cbs }
    ),
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_set_small: crate::f1::wbuf::test_sql::sift_rs_test_wbuf_set_small,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    sift_rs_test_wbuf_special: |index, sc, long, seed, id, fail, cbs| unsafe { crate::f1::wbuf::test_sql::sift_rs_test_wbuf_special(&*index, &*sc, long, seed, id, fail, &*cbs) },
};

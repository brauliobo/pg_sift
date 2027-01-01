pub(super) const COL_F2: sift_pg_col::host::f2::F2Host = sift_pg_col::host::f2::F2Host {
    #[cfg(feature = "host-pg")]
    sift_f2_str_verdict: crate::f2::agg::source::pred::eval::sift_f2_str_verdict,
    #[cfg(feature = "host-pg")]
    sift_f2_icontains_utf8: crate::f2::agg::source::pred::set::sift_f2_icontains_utf8,
    #[cfg(feature = "host-pg")]
    sift_f2_str_pred: crate::f2::agg::source::pred::set::sift_f2_str_pred,
    #[cfg(feature = "host-pg")]
    sift_preagg_buckets_parse: crate::f2::preagg::decl::sift_preagg_buckets_parse,
    #[cfg(feature = "host-pg")]
    sift_preagg_decl_parse: crate::f2::preagg::decl::sift_preagg_decl_parse,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_btree_memo_get: crate::f2::scope::store::build_cur::sift_rs_f2b_btree_memo_get,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_btree_memo_put: |slot, index_oid, index_hash, btree_hash, rel_oid, member, key, btree_oid| {
        crate::f2::scope::store::build_cur::sift_rs_f2b_btree_memo_put(
            crate::f2::scope::store::build_cur::SiftRsF2bBtreeMemoPutArgs {
                slot,
                index_oid,
                index_hash,
                btree_hash,
                rel_oid,
                member,
                key,
                btree_oid,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_find_dup_hop: |r0, a0, b0, r1, a1, b1, r2, a2, b2| {
        crate::f2::scope::store::build_cur::sift_rs_f2b_find_dup_hop(
            crate::f2::scope::store::build_cur::SiftRsF2bFindDupHopArgs { r0, a0, b0, r1, a1, b1, r2, a2, b2 },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_select_pair_btree: crate::f2::scope::store::build_cur::sift_rs_f2b_select_pair_btree,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_group_journals_by_heap: crate::f2::scope::store::sibling::sift_rs_f2b_group_journals_by_heap,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_journal_floor_changed: crate::f2::scope::store::sibling::sift_rs_f2b_journal_floor_changed,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_journal_merge_two_path: |k0_keys,
                                         k0_kept,
                                         k0_added,
                                         k0_n,
                                         k2_keys,
                                         k2_kept,
                                         k2_added,
                                         k2_n,
                                         grouped,
                                         ngrouped,
                                         cap,
                                         via_added,
                                         overflow_out,
                                         keys_out,
                                         kept_out,
                                         added_out,
                                         n_out| unsafe {
        crate::f2::scope::store::sibling::sift_rs_f2b_journal_merge_two_path(
            crate::f2::scope::store::sibling::SiftRsF2bJournalMergeTwoPathArgs {
                k0_keys,
                k0_kept,
                k0_added,
                k0_n,
                k2_keys,
                k2_kept,
                k2_added,
                k2_n,
                grouped,
                ngrouped,
                cap,
                via_added,
                overflow_out,
                keys_out,
                kept_out,
                added_out,
                n_out,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_journal_order_start: crate::f2::scope::store::sibling::sift_rs_f2b_journal_order_start,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_managed_journal_comment: crate::f2::scope::store::sibling::sift_rs_f2b_managed_journal_comment,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_pending_journal_clear: crate::f2::scope::store::sibling::sift_rs_f2b_pending_journal_clear,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_pending_journal_has: crate::f2::scope::store::sibling::sift_rs_f2b_pending_journal_has,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_pending_journal_list: crate::f2::scope::store::sibling::sift_rs_f2b_pending_journal_list,
};

pub(super) const F2_PART: sift_pg_col::host::f2_part::F2PartHost = sift_pg_col::host::f2_part::F2PartHost {
    #[cfg(feature = "host-pg")]
    sift_rs_granule_dict_code: crate::f2::storage::granule::codes::sift_rs_granule_dict_code,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_point_str: crate::f2::storage::granule::codes::sift_rs_granule_point_str,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_point_str_codes: |v, col, rows, nrows, codes, isnull, dict, coded_out| unsafe {
        crate::f2::storage::granule::codes::sift_rs_granule_point_str_codes(
            crate::f2::storage::granule::codes::SiftRsGranulePointStrCodesArgs {
                v,
                col,
                rows,
                nrows,
                codes,
                isnull,
                dict,
                coded_out,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_granule_point_strs: crate::f2::storage::granule::codes::sift_rs_granule_point_strs,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_point_tag: crate::f2::storage::granule::codes::sift_rs_granule_point_tag,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_str_codes_cap: crate::f2::storage::granule::codes::sift_rs_granule_str_codes_cap,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_str_codes_runs: |v, col, runs, nruns, codes, valid, dict, coded_out, err| unsafe {
        crate::f2::storage::granule::codes::sift_rs_granule_str_codes_runs(
            crate::f2::storage::granule::codes::SiftRsGranuleStrCodesRunsArgs {
                v,
                col,
                runs,
                nruns,
                codes,
                valid,
                dict,
                coded_out,
                err,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_granule_chunk_len: crate::f2::storage::granule::core::ext::sift_rs_granule_chunk_len,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_exc_payload_in: crate::f2::storage::granule::core::ext::sift_rs_granule_exc_payload_in,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_strs_range: crate::f2::storage::granule::core::ext::sift_rs_granule_strs_range,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_tags: crate::f2::storage::granule::core::ext::sift_rs_granule_tags,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_visit_wide: |v, c0_in, c1_in, cols, r0_in, r1_in, visit, arg, stopped_out| unsafe {
        crate::f2::storage::granule::core::ext::sift_rs_granule_visit_wide(
            crate::f2::storage::granule::core::ext::SiftRsGranuleVisitWideArgs {
                v,
                c0_in,
                c1_in,
                cols,
                r0_in,
                r1_in,
                visit,
                arg,
                stopped_out,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_exc_reader_close: crate::f2::storage::granule::core::sift_exc_reader_close,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_f8: crate::f2::storage::granule::core::sift_rs_granule_f8,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_ints: crate::f2::storage::granule::core::sift_rs_granule_ints,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_open: crate::f2::storage::granule::core::sift_rs_granule_open,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_open_part: crate::f2::storage::granule::core::sift_rs_granule_open_part,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_point_f8: crate::f2::storage::granule::core::sift_rs_granule_point_f8,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_point_ints: crate::f2::storage::granule::core::sift_rs_granule_point_ints,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_tids_head: crate::f2::storage::granule::core::sift_rs_granule_tids_head,
    #[cfg(feature = "host-pg")]
    sift_r3_chunk_dict: crate::f2::storage::granule::dec::chunk_dict_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_chunk_exc_mask: |c| crate::f2::storage::granule::dec::chunk_exc_mask_impl(c).map(<[u64]>::as_ptr),
    #[cfg(feature = "host-pg")]
    sift_r3_chunk_f8: crate::f2::storage::granule::dec::chunk_f8_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_chunk_f8_sel: crate::f2::storage::granule::dec::chunk_f8_sel_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_chunk_nonnull_rows: crate::f2::storage::granule::dec::chunk_nonnull_rows_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_chunk_open: crate::f2::storage::granule::dec::chunk_open_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_chunk_strs_own: |c, k0, k1, pointers, lengths, own| {
        crate::f2::storage::granule::dec::chunk_strs_own_impl(
            c,
            k0,
            k1,
            crate::f2::storage::granule::StringSlots { pointers, lengths },
            own,
        )
    },
    #[cfg(feature = "host-pg")]
    sift_r3_chunk_validity_len: crate::f2::storage::granule::dec::chunk_validity_len_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_granule_nonnull_rows: crate::f2::storage::granule::dec::granule_nonnull_rows_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_chunk_put: crate::f2::storage::granule::enc::f8::chunk_put_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_put_cc_ints: crate::f2::storage::granule::enc::put_cc_ints_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_dict_enc_build: |col, n| unsafe {
        use sift_pg_base::pg::borrow::PgRefOpt;
        Ok(crate::f2::storage::granule::enc_str::dict::sift_r3_dict_enc_build(col, n)?.as_ptr())
    },
    #[cfg(feature = "host-pg")]
    sift_r3_cfilt_compile: crate::f2::storage::granule::filter::cfilt_compile_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_dict_pred_prepare: |pred, dict| unsafe {
        Ok(core::ptr::from_mut(crate::f2::storage::granule::filter::dict_pred_prepare_impl(pred, dict)?.leak()?))
    },
    #[cfg(feature = "host-pg")]
    sift_r3_granule_filter_compressed_live: |v, cp, live, out, res, err| unsafe {
        use crate::f2::storage::{
            abi::granule_gp::SIFT_CFILT_WORDS, granule::filter::fsst::sift_r3_granule_filter_compressed_live,
        };
        sift_pg_base::guard::run_ffi(err, || {
            *res = sift_r3_granule_filter_compressed_live(
                &*v,
                &*cp,
                sift_pg_base::guard::some_slice(live, SIFT_CFILT_WORDS),
                sift_pg_base::view::counted_mut(out, SIFT_CFILT_WORDS),
            )?;
            Ok(())
        })
    },
    #[cfg(feature = "host-pg")]
    sift_rs_fsst_chunk_open: crate::f2::storage::granule::fsst::sift_rs_fsst_chunk_open,
    #[cfg(feature = "host-pg")]
    sift_rs_fsst_chunk_range: |c, k0, k1, pointers, lengths| unsafe {
        crate::f2::storage::granule::fsst::sift_rs_fsst_chunk_range(
            c,
            k0,
            k1,
            crate::f2::storage::granule::StringSlots { pointers, lengths },
        )
        .map(|b| b.map_or(core::ptr::null_mut(), <[u8]>::as_mut_ptr))
    },
    #[cfg(feature = "host-pg")]
    sift_r3_lazy_granule_load: crate::f2::storage::granule::part::read_exports::sift_r3_lazy_granule_load,
    #[cfg(feature = "host-pg")]
    sift_r3_lazy_granule_load_framed: |rel, lg, chunks, n, rows, nrows, sparse_decodes, out| unsafe {
        crate::f2::storage::granule::part::read_exports::sift_r3_lazy_granule_load_framed(
            crate::f2::storage::granule::part::read_exports::SiftR3LazyGranuleLoadFramedArgs {
                rel,
                lg,
                chunks,
                n,
                rows,
                nrows,
                sparse_decodes,
                out,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_r3_lazy_granule_open_batch: crate::f2::storage::granule::part::read_exports::sift_r3_lazy_granule_open_batch,
    #[cfg(feature = "host-pg")]
    sift_r3_lazy_granule_open_desc: crate::f2::storage::granule::part::read_exports::sift_r3_lazy_granule_open_desc,
    #[cfg(feature = "host-pg")]
    sift_r3_part_dict_load: crate::f2::storage::granule::part::read_exports::sift_r3_part_dict_load,
    #[cfg(feature = "host-pg")]
    sift_r3_part_dicts: |rel, part| {
        crate::f2::storage::granule::part::read::part_dicts(rel, part.into())
            .map(|d| d.map_or(core::ptr::null(), |d| core::ptr::from_ref(d.as_raw())))
    },
    #[cfg(feature = "host-pg")]
    sift_r3_part_dicts_verify: |rel, part| {
        crate::f2::storage::granule::part::read_exports::part_dicts_verify(rel, part.into())
    },
    #[cfg(feature = "host-pg")]
    sift_r3_part_granule_dir: crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir,
    #[cfg(feature = "host-pg")]
    sift_r3_part_read_gdesc: |rel, part, g| {
        crate::f2::storage::granule::part::read::part_read_gdesc(rel, part.into(), g)
    },
    #[cfg(feature = "host-pg")]
    sift_r3_part_read_granule_cols: crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_cols,
    #[cfg(feature = "host-pg")]
    sift_r3_part_read_granule_into: crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_into,
    #[cfg(feature = "host-pg")]
    sift_r3_part_read_nonnull_rows:
        sift_pg_f2_storage::storage::granule::part::read_exports::sift_r3_part_read_nonnull_rows,
    #[cfg(feature = "host-pg")]
    sift_r3_part_read_tstride: sift_pg_f2_storage::storage::granule::part::read_exports::sift_r3_part_read_tstride,
    #[cfg(feature = "host-pg")]
    sift_r3_part_read_vers: sift_pg_f2_storage::storage::granule::part::read_exports::sift_r3_part_read_vers,
    #[cfg(feature = "host-pg")]
    sift_r3_part_read_tids: crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids,
    #[cfg(feature = "host-pg")]
    sift_r3_part_write_rows: |rel, part_id, part_gen, level, tier, rows| unsafe {
        crate::f2::storage::granule::part::write::sift_r3_part_write_rows(
            rel,
            part_id,
            part_gen,
            level,
            tier,
            &*core::ptr::from_ref(rows).cast(),
            None,
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_promo_strs: |c, k0, k1, pointers, lengths| unsafe {
        crate::f2::storage::granule::promo::ext::decode_promoted_strings(
            c,
            k0,
            k1,
            crate::f2::storage::granule::StringSlots { pointers, lengths },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_promo_literal: crate::f2::storage::granule::promo::sift_rs_promo_literal,

    #[cfg(feature = "host-pg")]
    sift_rs_granule_encode: crate::f2::storage::granule::put::sift_rs_granule_encode,
    #[cfg(feature = "host-pg")]
    sift_rs_granule_encode_buf: crate::f2::storage::granule::put::sift_rs_granule_encode_buf,
    #[cfg(feature = "host-pg")]
    sift_rs_range_zone_read: crate::f2::storage::granule::put::sift_rs_range_zone_read,
    #[cfg(feature = "host-pg")]
    sift_r3_cfstr_bits_live: |cp, c, dense_live, live_nn, dense, handled_out, err| unsafe {
        use crate::f2::storage::{
            abi::granule_gp::sift_cfstr_memo_active,
            granule::str_simd::{SiftR3CfstrBitsLiveInArgs, sift_r3_cfstr_bits_live_in},
        };
        sift_r3_cfstr_bits_live_in(SiftR3CfstrBitsLiveInArgs {
            m: sift_cfstr_memo_active(),
            cp,
            c,
            dense_live,
            live_nn,
            dense,
            handled_out,
            err,
        })
    },
    #[cfg(feature = "host-pg")]
    sift_r3_cfstr_bits_live_in: |m, cp, c, dense_live, live_nn, dense, handled_out, err| unsafe {
        crate::f2::storage::granule::str_simd::sift_r3_cfstr_bits_live_in(
            crate::f2::storage::granule::str_simd::SiftR3CfstrBitsLiveInArgs {
                m: m.as_mut(),
                cp,
                c,
                dense_live,
                live_nn,
                dense,
                handled_out,
                err,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_r3_cfstr_memo_strs_in: |m, v, col, rows, nrows, out, found_out, err| unsafe {
        crate::f2::storage::granule::str_simd::sift_r3_cfstr_memo_strs_in(
            crate::f2::storage::granule::str_simd::SiftR3CfstrMemoStrsInArgs {
                m,
                v,
                col,
                rows,
                nrows,
                out,
                found_out,
                err,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_r3_array_layout_from_lengths: crate::f2::storage::granule::vec::layout::array_layout_from_lengths_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_granule_array_layout_valid: crate::f2::storage::granule::vec::layout::granule_array_layout_valid_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_granule_decode_vec: |v, col, off, n, dst, want| {
        crate::f2::storage::granule::vec::granule_decode_vec_impl(v, col, off, n, dst, want)
            .map(|e| e.map_or(core::ptr::null(), core::ptr::from_ref))
    },
    #[cfg(feature = "host-pg")]
    sift_r3_vec_cursor_decode: |cur, off, n, dst, want| {
        crate::f2::storage::granule::vec::vec_cursor_decode_impl(cur, off, n, dst, want)
            .map(|e| e.map_or(core::ptr::null(), core::ptr::from_ref))
    },
    #[cfg(feature = "host-pg")]
    sift_r3_vec_cursor_key_present: crate::f2::storage::granule::vec::layout::vec_cursor_key_present_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_vec_cursor_open: crate::f2::storage::granule::vec::vec_cursor_open_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_vec_cursor_open_key_present: crate::f2::storage::granule::vec::layout::vec_cursor_open_key_present_impl,
    #[cfg(feature = "host-pg")]
    sift_r3_pin_dv_granule: |rel, pin, g| unsafe {
        crate::f2::storage::l0::gbuf::dv::sift_r3_pin_dv_granule(rel, pin, g)
            .map(|gran| gran.map_or(core::ptr::null(), core::ptr::from_ref))
    },
    #[cfg(feature = "host-pg")]
    sift_part_page_block: crate::f2::storage::part::base::api::sift_part_page_block,
    #[cfg(feature = "host-pg")]
    sift_part_slice_ranges: crate::f2::storage::part::base::api::sift_part_slice_ranges,
    #[cfg(feature = "host-pg")]
    sift_r3_part_read_ranges: |rel, part, ranges, dst, mode| {
        crate::f2::storage::abi::PartViewRef::from(part).read_ranges(rel, ranges, dst, mode)
    },
    #[cfg(feature = "host-pg")]
    sift_r3_part_read_section: crate::f2::storage::part::base::api::sift_r3_part_read_section,
    #[cfg(feature = "host-pg")]
    sift_r3_wide_prefetch_pages: |rel, part, spans, want, tids, pages| {
        crate::f2::storage::part::base::wide::wide_prefetch_pages(rel, part.into(), spans, want, tids, pages)
    },
    #[cfg(feature = "host-pg")]
    sift_vis_granule_class: crate::f2::storage::part::vis::sift_vis_granule_class,
    #[cfg(feature = "host-pg")]
    sift_vis_part_class: crate::f2::storage::part::vis::sift_vis_part_class,
    #[cfg(feature = "host-pg")]
    sift_r3_gpu_load_granule_view: |rel,
                                    part,
                                    gl,
                                    expected_nrows,
                                    chunks,
                                    nchunks,
                                    _load_cx,
                                    view_out,
                                    nrows_ok_out,
                                    err| unsafe {
        crate::f2::storage::root::stor::gpu::sift_r3_gpu_load_granule_view(
            crate::f2::storage::root::stor::gpu::SiftR3GpuLoadGranuleViewArgs {
                rel,
                part,
                gl,
                expected_nrows,
                chunks,
                nchunks,
                _load_cx,
                view_out,
                nrows_ok_out,
                err,
            },
        )
    },
};

pub(super) const F2_STORE: sift_pg_col::host::f2_store::F2StoreHost = sift_pg_col::host::f2_store::F2StoreHost {
    #[cfg(feature = "host-pg")]
    sift_f2d_current_mcxt: crate::f2::storage::build::hooks_c::sift_f2d_current_mcxt,
    sift_rs_shred_spec_parse: |text, one_level, out, err| unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            if out.is_null() {
                return Err(sift_host::SiftError::invalid("sift_shred_spec_parse: null output pointer"));
            }
            let arena = crate::f2::storage::codec::shred_spec::ShredArena::current();
            *out = arena.parse(sift_pg_base::guard::opt_cstr_bytes(text), one_level)?;
            Ok(())
        })
    },
    #[cfg(feature = "host-pg")]
    pg_mcxt_delete: crate::f2::storage::common::pg_mcxt_delete,
    #[cfg(feature = "host-pg")]
    pg_mcxt_reset: crate::f2::storage::common::pg_mcxt_reset,
    #[cfg(feature = "host-pg")]
    sift_epoch_parse: crate::f2::storage::compact::epoch::sift_epoch_parse,
    #[cfg(feature = "host-pg")]
    sift_r3_dv_mask64: crate::f2::storage::l0::delvec::dv_exports::sift_r3_dv_mask64,
    #[cfg(feature = "host-pg")]
    sift_stage_has_pending: crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_has_pending,
    sift_mstats_set_ndv_exact: |b, c, n| {
        crate::f2::storage::meta::mstats_build::sift_mstats_set_ndv_exact(unsafe { b.as_mut() }, c, n)
    },
    #[cfg(feature = "host-pg")]
    resolve_identity: crate::f2::storage::root::journal::identity::resolve_identity,
    #[cfg(feature = "host-pg")]
    sift_r3_gpu_admit_part_pg: |walk_p, part_idx, d, _cls, _xmin_val, plan_cx, out, why_out, ok_out, err| unsafe {
        crate::f2::storage::root::stor::gpu::sift_r3_gpu_admit_part_pg(
            crate::f2::storage::root::stor::gpu::SiftR3GpuAdmitPartPgArgs {
                walk_p,
                part_idx,
                d,
                _cls,
                _xmin_val,
                plan_cx: plan_cx.as_ptr(),
                out,
                why_out,
                ok_out,
                err,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_r3_gpu_key_prune_begin: |q, plan_cx, kp_out, possible, has_in_vals, nkey, err| unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            let (kp, ok, has, n) = crate::f2::storage::root::stor::gpu::sift_r3_gpu_key_prune_begin(q, plan_cx)?;
            *kp_out = core::ptr::from_mut(kp).cast();
            *possible = ok;
            *has_in_vals = has;
            *nkey = n;
            Ok(())
        })
    },
    #[cfg(feature = "host-pg")]
    sift_r3_gpu_needs_heap_vet: crate::f2::storage::root::stor::gpu::sift_r3_gpu_needs_heap_vet,
    #[cfg(feature = "host-pg")]
    sift_r3_gpu_part_spans: |q, p, k, c, s, n, e| unsafe {
        sift_pg_base::guard::run_ffi(e, || {
            let spans = crate::f2::storage::root::stor::gpu::sift_r3_gpu_part_spans(q, &*p, &*k.cast(), c)?;
            *n = spans.len() as i32;
            *s = if spans.is_empty() { core::ptr::null_mut() } else { spans.as_mut_ptr() };
            Ok(())
        })
    },
    #[cfg(feature = "host-pg")]
    sift_r3_gpu_plan_begin_walk: |q, mcxt, plan_cx, vet, walk_out, view_out, manifest_out, parts, xmin_out, err| unsafe {
        crate::f2::storage::root::stor::gpu::sift_r3_gpu_plan_begin_walk(
            crate::f2::storage::root::stor::gpu::SiftR3GpuPlanBeginWalkArgs {
                q,
                mcxt: mcxt.map_or(core::ptr::null_mut(), |cx| cx.as_ptr()),
                plan_cx: plan_cx.as_ptr(),
                vet,
                walk_out,
                view_out,
                manifest_out,
                npartitions_out: parts,
                xmin_out,
                err,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_r3_gpu_plan_desc_at: |walk_p, part_idx, j, kp_p, has_in_vals, has_cd, desc_out, skip_out, _err| unsafe {
        crate::f2::storage::root::stor::gpu::sift_r3_gpu_plan_desc_at(
            crate::f2::storage::root::stor::gpu::SiftR3GpuPlanDescAtArgs {
                walk_p,
                part_idx,
                j,
                kp_p,
                has_in_vals,
                has_cd,
                desc_out,
                skip_out,
                _err,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_r3_gpu_plan_part_begin: |w, i, n, l, c, e| unsafe {
        crate::f2::storage::root::stor::gpu::sift_r3_gpu_plan_part_begin(&mut *w.cast(), i, n, l, c, e)
    },
    #[cfg(feature = "host-pg")]
    sift_r3_gpu_plan_part_end: |w| unsafe {
        crate::f2::storage::root::stor::gpu::sift_r3_gpu_plan_part_end(&mut *w.cast())
    },
    #[cfg(feature = "host-pg")]
    sift_r3_gpu_plan_walk_end: |w| unsafe {
        crate::f2::storage::root::stor::gpu::sift_r3_gpu_plan_walk_end(&mut *w.cast())
    },
    #[cfg(feature = "host-pg")]
    sift_r3_gpu_release_pin: |p| unsafe {
        crate::f2::storage::root::stor::gpu::sift_r3_gpu_release_pin(
            p.cast::<crate::f2::storage::root::stor::gbuf::CGbufPinSlot>().as_mut(),
        )
    },
    #[cfg(feature = "host-pg")]
    sift_f2d_prefetch_blocks_try: crate::f2::storage::root::stor::hooks::sift_f2d_prefetch_blocks_try,
    #[cfg(feature = "host-pg")]
    sift_r3_kll_damage_data: crate::f2::storage::root::stor::kll::sift_r3_kll_damage_data,
    #[cfg(feature = "host-pg")]
    sift_r3_kll_resolve_index_col: crate::f2::storage::root::stor::kll::sift_r3_kll_resolve_index_col,
    #[cfg(feature = "host-pg")]
    sift_r3_kll_sql_can_sketch: crate::f2::storage::root::stor::kll::sift_r3_kll_sql_can_sketch,
    #[cfg(feature = "host-pg")]
    sift_r3_kll_sql_exec_exact: crate::f2::storage::root::stor::kll::sift_r3_kll_sql_exec_exact,
    #[cfg(feature = "host-pg")]
    sift_r3_kll_sql_heap_qualname: crate::f2::storage::root::stor::kll::sift_r3_kll_sql_heap_qualname,
    #[cfg(feature = "host-pg")]
    sift_r3_kll_sql_index_sketch: crate::f2::storage::root::stor::kll::sift_r3_kll_sql_index_sketch,
    #[cfg(feature = "host-pg")]
    sift_r3_kll_sql_out_of_range: crate::f2::storage::root::stor::kll::sift_r3_kll_sql_out_of_range,
    #[cfg(feature = "host-pg")]
    sift_r3_kll_sql_quote_ident: crate::f2::storage::root::stor::kll::sift_r3_kll_sql_quote_ident,
    #[cfg(feature = "host-pg")]
    sift_r3_kll_sql_resolve_target: crate::f2::storage::root::stor::kll::sift_r3_kll_sql_resolve_target,
    #[cfg(feature = "host-pg")]
    sift_r3_kll_sql_type_mismatch: crate::f2::storage::root::stor::kll::sift_r3_kll_sql_type_mismatch,
};

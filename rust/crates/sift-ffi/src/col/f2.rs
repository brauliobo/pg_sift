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
    sift_rs_f2b_btree_memo_put: |slot,
                                 index_oid,
                                 index_hash,
                                 btree_hash,
                                 rel_oid,
                                 member,
                                 key,
                                 btree_oid| {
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
            crate::f2::scope::store::build_cur::SiftRsF2bFindDupHopArgs {
                r0,
                a0,
                b0,
                r1,
                a1,
                b1,
                r2,
                a2,
                b2,
            },
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_select_pair_btree:
        crate::f2::scope::store::build_cur::sift_rs_f2b_select_pair_btree,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_group_journals_by_heap:
        crate::f2::scope::store::sibling::sift_rs_f2b_group_journals_by_heap,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_journal_floor_changed:
        crate::f2::scope::store::sibling::sift_rs_f2b_journal_floor_changed,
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
    sift_rs_f2b_journal_order_start:
        crate::f2::scope::store::sibling::sift_rs_f2b_journal_order_start,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_managed_journal_comment:
        crate::f2::scope::store::sibling::sift_rs_f2b_managed_journal_comment,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_pending_journal_clear:
        crate::f2::scope::store::sibling::sift_rs_f2b_pending_journal_clear,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_pending_journal_has:
        crate::f2::scope::store::sibling::sift_rs_f2b_pending_journal_has,
    #[cfg(feature = "host-pg")]
    sift_rs_f2b_pending_journal_list:
        crate::f2::scope::store::sibling::sift_rs_f2b_pending_journal_list,
};

pub(super) const F2_PART: sift_pg_col::host::f2_part::F2PartHost =
    sift_pg_col::host::f2_part::F2PartHost {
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
        sift_rs_granule_str_codes_cap:
            crate::f2::storage::granule::codes::sift_rs_granule_str_codes_cap,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_str_codes_runs: |v,
                                         col,
                                         runs,
                                         nruns,
                                         codes,
                                         valid,
                                         dict,
                                         coded_out,
                                         err| unsafe {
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
        sift_rs_exc_reader_open: crate::f2::storage::granule::core::ext::sift_rs_exc_reader_open,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_chunk_len:
            crate::f2::storage::granule::core::ext::sift_rs_granule_chunk_len,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_exc_payload_in:
            crate::f2::storage::granule::core::ext::sift_rs_granule_exc_payload_in,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_strs_range:
            crate::f2::storage::granule::core::ext::sift_rs_granule_strs_range,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_tags: crate::f2::storage::granule::core::ext::sift_rs_granule_tags,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_visit_wide: |v,
                                     c0_in,
                                     c1_in,
                                     cols,
                                     r0_in,
                                     r1_in,
                                     visit,
                                     arg,
                                     stopped_out| unsafe {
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
        sift_r3_cc_blob_ints: crate::f2::storage::granule::dec::exports::sift_r3_cc_blob_ints,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_dict: crate::f2::storage::granule::dec::exports::sift_r3_chunk_dict,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_exc_mask: crate::f2::storage::granule::dec::exports::sift_r3_chunk_exc_mask,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_f8: crate::f2::storage::granule::dec::exports::sift_r3_chunk_f8,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_f8_sel: crate::f2::storage::granule::dec::exports::sift_r3_chunk_f8_sel,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_nonnull_rows:
            crate::f2::storage::granule::dec::exports::sift_r3_chunk_nonnull_rows,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_open: crate::f2::storage::granule::dec::exports::sift_r3_chunk_open,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_strs_own: crate::f2::storage::granule::dec::exports::sift_r3_chunk_strs_own,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_validity_len:
            crate::f2::storage::granule::dec::exports::sift_r3_chunk_validity_len,
        #[cfg(feature = "host-pg")]
        sift_r3_granule_nonnull_rows:
            crate::f2::storage::granule::dec::exports::sift_r3_granule_nonnull_rows,
        #[cfg(feature = "host-pg")]
        sift_r3_chunk_put: crate::f2::storage::granule::enc::f8::sift_r3_chunk_put,
        #[cfg(feature = "host-pg")]
        sift_r3_put_cc_ints: crate::f2::storage::granule::enc::f8::sift_r3_put_cc_ints,
        #[cfg(feature = "host-pg")]
        sift_r3_dict_code: crate::f2::storage::granule::enc_str::dict::sift_r3_dict_code,
        #[cfg(feature = "host-pg")]
        sift_r3_dict_enc_build: crate::f2::storage::granule::enc_str::dict::sift_r3_dict_enc_build,
        #[cfg(feature = "host-pg")]
        sift_r3_cfilt_compile:
            crate::f2::storage::granule::filter::fsst::eval::sift_r3_cfilt_compile,
        #[cfg(feature = "host-pg")]
        sift_r3_dict_pred_prepare:
            crate::f2::storage::granule::filter::fsst::eval::sift_r3_dict_pred_prepare,
        #[cfg(feature = "host-pg")]
        sift_r3_fsst_pred_prepare:
            crate::f2::storage::granule::filter::fsst::eval::sift_r3_fsst_pred_prepare,
        #[cfg(feature = "host-pg")]
        sift_r3_granule_filter_compressed_live:
            crate::f2::storage::granule::filter::fsst::eval::sift_r3_granule_filter_compressed_live,
        #[cfg(feature = "host-pg")]
        sift_r3_granule_filter_compressed_live_ex:
            |v, cp, live, out_mask, recheck_mask, has_recheck, res_out, err| unsafe {
                crate::f2::storage::granule::filter::fsst::eval::sift_r3_granule_filter_compressed_live_ex(crate::f2::storage::granule::filter::fsst::eval::SiftR3GranuleFilterCompressedLiveExArgs { v, cp, live, out_mask, recheck_mask, has_recheck, res_out, err })
            },
        #[cfg(feature = "host-pg")]
        sift_rs_fsst_chunk_open: crate::f2::storage::granule::fsst::sift_rs_fsst_chunk_open,
        #[cfg(feature = "host-pg")]
        sift_rs_fsst_chunk_range: crate::f2::storage::granule::fsst::sift_rs_fsst_chunk_range,
        #[cfg(feature = "host-pg")]
        part_flags: crate::f2::storage::granule::part::part_flags,
        #[cfg(feature = "host-pg")]
        part_remote: crate::f2::storage::granule::part::part_remote,
        #[cfg(feature = "host-pg")]
        sift_r3_lazy_granule_load:
            crate::f2::storage::granule::part::read_exports::sift_r3_lazy_granule_load,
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
        sift_r3_lazy_granule_open_batch:
            crate::f2::storage::granule::part::read_exports::sift_r3_lazy_granule_open_batch,
        #[cfg(feature = "host-pg")]
        sift_r3_lazy_granule_open_desc:
            crate::f2::storage::granule::part::read_exports::sift_r3_lazy_granule_open_desc,
        #[cfg(feature = "host-pg")]
        sift_r3_part_codec_dicts:
            crate::f2::storage::granule::part::read_exports::sift_r3_part_codec_dicts,
        #[cfg(feature = "host-pg")]
        sift_r3_part_dict_load:
            crate::f2::storage::granule::part::read_exports::sift_r3_part_dict_load,
        #[cfg(feature = "host-pg")]
        sift_r3_part_dicts: crate::f2::storage::granule::part::read_exports::sift_r3_part_dicts,
        #[cfg(feature = "host-pg")]
        sift_r3_part_dicts_verify:
            crate::f2::storage::granule::part::read_exports::sift_r3_part_dicts_verify,
        #[cfg(feature = "host-pg")]
        sift_r3_part_granule_dir:
            crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_gdesc:
            crate::f2::storage::granule::part::read_exports::sift_r3_part_read_gdesc,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_granule_cols:
            crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_cols,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_granule_into:
            crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_into,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_nonnull_rows:
            sift_pg_f2_storage::storage::granule::part::read_exports::sift_r3_part_read_nonnull_rows,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_tstride:
            sift_pg_f2_storage::storage::granule::part::read_exports::sift_r3_part_read_tstride,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_vers:
            sift_pg_f2_storage::storage::granule::part::read_exports::sift_r3_part_read_vers,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_tids:
            crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids,
        #[cfg(feature = "host-pg")]
        sift_part_add_section:
            crate::f2::storage::granule::part::write::schema::sift_part_add_section,
        #[cfg(feature = "host-pg")]
        sift_r3_part_add_tstride_section:
            crate::f2::storage::granule::part::write::schema::sift_r3_part_add_tstride_section,
        #[cfg(feature = "host-pg")]
        sift_r3_part_write_rows: |rel, part_id, part_gen, level, tier, rows, memory, out| unsafe {
            crate::f2::storage::granule::part::write::schema::sift_r3_part_write_rows(
                crate::f2::storage::granule::part::write::schema::SiftR3PartWriteRowsArgs {
                    rel,
                    part_id,
                    part_gen,
                    level,
                    tier,
                    rows,
                    memory,
                    out,
                },
            )
        },
        #[cfg(feature = "host-pg")]
        sift_r3_rows_granule_len:
            crate::f2::storage::granule::part::write::schema::sift_r3_rows_granule_len,
        #[cfg(feature = "host-pg")]
        rows_col_ids: crate::f2::storage::granule::part::write_abi::rows_col_ids,
        #[cfg(feature = "host-pg")]
        rows_ncol_ids: crate::f2::storage::granule::part::write_abi::rows_ncol_ids,
        #[cfg(feature = "host-pg")]
        sift_rs_promo_strs: crate::f2::storage::granule::promo::ext::sift_rs_promo_strs,
        #[cfg(feature = "host-pg")]
        sift_rs_promo_literal: crate::f2::storage::granule::promo::sift_rs_promo_literal,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_assemble_buf:
            crate::f2::storage::granule::put::sift_rs_granule_assemble_buf,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_chunk_put_buf:
            crate::f2::storage::granule::put::sift_rs_granule_chunk_put_buf,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_encode: crate::f2::storage::granule::put::sift_rs_granule_encode,
        #[cfg(feature = "host-pg")]
        sift_rs_granule_encode_buf: crate::f2::storage::granule::put::sift_rs_granule_encode_buf,
        #[cfg(feature = "host-pg")]
        sift_rs_range_zone_build: crate::f2::storage::granule::put::sift_rs_range_zone_build,
        #[cfg(feature = "host-pg")]
        sift_rs_range_zone_read: crate::f2::storage::granule::put::sift_rs_range_zone_read,
        #[cfg(feature = "host-pg")]
        sift_r3_cfstr_bits_live: crate::f2::storage::granule::str_simd::sift_r3_cfstr_bits_live,
        #[cfg(feature = "host-pg")]
        sift_r3_cfstr_bits_live_in: |m, cp, c, dense_live, live_nn, dense, handled_out, err| unsafe {
            crate::f2::storage::granule::str_simd::sift_r3_cfstr_bits_live_in(
                crate::f2::storage::granule::str_simd::SiftR3CfstrBitsLiveInArgs {
                    m,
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
        sift_r3_array_layout_from_lengths:
            crate::f2::storage::granule::vec::layout::sift_r3_array_layout_from_lengths,
        #[cfg(feature = "host-pg")]
        sift_r3_granule_array_layout_valid:
            crate::f2::storage::granule::vec::layout::sift_r3_granule_array_layout_valid,
        #[cfg(feature = "host-pg")]
        sift_r3_granule_decode_vec:
            crate::f2::storage::granule::vec::layout::sift_r3_granule_decode_vec,
        #[cfg(feature = "host-pg")]
        sift_r3_vec_cursor_decode:
            crate::f2::storage::granule::vec::layout::sift_r3_vec_cursor_decode,
        #[cfg(feature = "host-pg")]
        sift_r3_vec_cursor_key_present:
            crate::f2::storage::granule::vec::layout::sift_r3_vec_cursor_key_present,
        #[cfg(feature = "host-pg")]
        sift_r3_vec_cursor_open: crate::f2::storage::granule::vec::layout::sift_r3_vec_cursor_open,
        #[cfg(feature = "host-pg")]
        sift_r3_vec_cursor_open_key_present:
            crate::f2::storage::granule::vec::layout::sift_r3_vec_cursor_open_key_present,
        #[cfg(feature = "host-pg")]
        sift_r3_pin_dv_granule: crate::f2::storage::l0::gbuf::dv::sift_r3_pin_dv_granule,
        #[cfg(feature = "host-pg")]
        sift_part_page_block: crate::f2::storage::part::base::read::sift_part_page_block,
        #[cfg(feature = "host-pg")]
        sift_part_section: crate::f2::storage::part::base::read::sift_part_section,
        #[cfg(feature = "host-pg")]
        sift_part_slice_ranges: crate::f2::storage::part::base::read::sift_part_slice_ranges,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_ranges: crate::f2::storage::part::base::read::sift_r3_part_read_ranges,
        #[cfg(feature = "host-pg")]
        sift_r3_part_read_section: crate::f2::storage::part::base::read::sift_r3_part_read_section,
        #[cfg(feature = "host-pg")]
        sift_r3_wide_prefetch_pages: |rel,
                                      part,
                                      spans,
                                      nspans,
                                      want,
                                      want_tids,
                                      pages_out,
                                      max_pages,
                                      out,
                                      err| unsafe {
            sift_pg_f2_storage::storage::part::base::sift_r3_wide_prefetch_pages(
                sift_pg_f2_storage::storage::part::base::SiftR3WidePrefetchPagesArgs {
                    rel,
                    part,
                    spans,
                    nspans,
                    want,
                    want_tids,
                    pages_out,
                    max_pages,
                    out,
                    err,
                },
            )
        },
        #[cfg(feature = "host-pg")]
        sift_rs_point_dir_build: crate::f2::storage::part::point_dir::sift_rs_point_dir_build,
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

pub(super) const F2_STORE: sift_pg_col::host::f2_store::F2StoreHost =
    sift_pg_col::host::f2_store::F2StoreHost {
        #[cfg(feature = "host-pg")]
        sift_f2d_current_mcxt: crate::f2::storage::build::hooks_c::sift_f2d_current_mcxt,
        #[cfg(feature = "host-pg")]
        sift_f2d_mcxt_switch: crate::f2::storage::build::hooks_c::sift_f2d_mcxt_switch,
        sift_rs_cc_buf_free: crate::f2::storage::codec::core::sift_rs_cc_buf_free,
        #[cfg(feature = "host-pg")]
        sift_dyn_skip_may_match_i64:
            crate::f2::storage::codec::shred_dyn::sift_dyn_skip_may_match_i64,
        #[cfg(feature = "host-pg")]
        sift_dyn_skip_may_match_str:
            crate::f2::storage::codec::shred_dyn::sift_dyn_skip_may_match_str,
        #[cfg(feature = "host-pg")]
        sift_dyn_zone_may_match_i64:
            crate::f2::storage::codec::shred_dyn::sift_dyn_zone_may_match_i64,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_builder_add_jsonb_bytes:
            crate::f2::storage::codec::shred_dyn::sift_rs_dyn_builder_add_jsonb_bytes,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_builder_begin_row:
            crate::f2::storage::codec::shred_dyn::sift_rs_dyn_builder_begin_row,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_builder_create:
            crate::f2::storage::codec::shred_dyn::sift_rs_dyn_builder_create,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_builder_drop: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_builder_drop,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_builder_end_row:
            crate::f2::storage::codec::shred_dyn::sift_rs_dyn_builder_end_row,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_builder_finish:
            crate::f2::storage::codec::shred_dyn::sift_rs_dyn_builder_finish,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_deserialize: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_deserialize,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_find_subcol: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_find_subcol,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_part_drop: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_part_drop,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_part_stats: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_part_stats,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_reconstruct_jsonb:
            crate::f2::storage::codec::shred_dyn::sift_rs_dyn_reconstruct_jsonb,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_serialize: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_serialize,
        #[cfg(feature = "host-pg")]
        sift_rs_dyn_subcol_zone: crate::f2::storage::codec::shred_dyn::sift_rs_dyn_subcol_zone,
        find_member: crate::f2::storage::codec::shred_spec::find_member,
        sift_rs_shred_spec_parse: crate::f2::storage::codec::shred_spec::sift_rs_shred_spec_parse,
        #[cfg(feature = "host-pg")]
        pg_mcxt_delete: crate::f2::storage::common::pg_mcxt_delete,
        #[cfg(feature = "host-pg")]
        pg_mcxt_reset: crate::f2::storage::common::pg_mcxt_reset,
        #[cfg(feature = "host-pg")]
        sift_epoch_parse: crate::f2::storage::compact::epoch::sift_epoch_parse,
        #[cfg(feature = "host-pg")]
        sift_r3_dv_mask64: crate::f2::storage::l0::delvec::dv_exports::sift_r3_dv_mask64,
        #[cfg(feature = "host-pg")]
        sift_rs_uniq_filter_add_cols:
            crate::f2::storage::l0::gc_retire::sift_rs_uniq_filter_add_cols,
        #[cfg(feature = "host-pg")]
        sift_rs_uniq_filter_begin: crate::f2::storage::l0::gc_retire::sift_rs_uniq_filter_begin,
        #[cfg(feature = "host-pg")]
        sift_uniq_filter_finish: crate::f2::storage::l0::gc_retire::sift_uniq_filter_finish,
        #[cfg(feature = "host-pg")]
        sift_stage_has_pending:
            crate::f2::storage::l0::ops::stage::stage_exports::sift_stage_has_pending,
        sift_daymask_add_section: crate::f2::storage::meta::daymask::sift_daymask_add_section,
        sift_mstats_set_ndv_exact:
            crate::f2::storage::meta::mstats_build::sift_mstats_set_ndv_exact,
        #[cfg(feature = "host-pg")]
        resolve_identity: crate::f2::storage::root::journal::identity::resolve_identity,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_admit_part_pg: |walk_p,
                                    part_idx,
                                    d,
                                    _cls,
                                    _xmin_val,
                                    plan_cx,
                                    out,
                                    why_out,
                                    ok_out,
                                    err| unsafe {
            crate::f2::storage::root::stor::gpu::sift_r3_gpu_admit_part_pg(
                crate::f2::storage::root::stor::gpu::SiftR3GpuAdmitPartPgArgs {
                    walk_p,
                    part_idx,
                    d,
                    _cls,
                    _xmin_val,
                    plan_cx,
                    out,
                    why_out,
                    ok_out,
                    err,
                },
            )
        },
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_init_stringinfo:
            crate::f2::storage::root::stor::gpu::sift_r3_gpu_init_stringinfo,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_key_prune_begin:
            crate::f2::storage::root::stor::gpu::sift_r3_gpu_key_prune_begin,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_needs_heap_vet: crate::f2::storage::root::stor::gpu::sift_r3_gpu_needs_heap_vet,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_part_spans: crate::f2::storage::root::stor::gpu::sift_r3_gpu_part_spans,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_plan_begin_walk: |q_raw,
                                      mcxt,
                                      plan_cx,
                                      vet,
                                      walk_out,
                                      manifest_out,
                                      npartitions_out,
                                      xmin_out,
                                      err| unsafe {
            crate::f2::storage::root::stor::gpu::sift_r3_gpu_plan_begin_walk(
                crate::f2::storage::root::stor::gpu::SiftR3GpuPlanBeginWalkArgs {
                    q_raw,
                    mcxt,
                    plan_cx,
                    vet,
                    walk_out,
                    manifest_out,
                    npartitions_out,
                    xmin_out,
                    err,
                },
            )
        },
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_plan_cx_create: crate::f2::storage::root::stor::gpu::sift_r3_gpu_plan_cx_create,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_plan_desc_at: |walk_p,
                                   part_idx,
                                   j,
                                   kp_p,
                                   has_in_vals,
                                   has_cd,
                                   desc_out,
                                   skip_out,
                                   _err| unsafe {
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
        sift_r3_gpu_plan_part_begin:
            crate::f2::storage::root::stor::gpu::sift_r3_gpu_plan_part_begin,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_plan_part_end: crate::f2::storage::root::stor::gpu::sift_r3_gpu_plan_part_end,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_plan_walk_end: crate::f2::storage::root::stor::gpu::sift_r3_gpu_plan_walk_end,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_query_view: crate::f2::storage::root::stor::gpu::sift_r3_gpu_query_view,
        #[cfg(feature = "host-pg")]
        sift_r3_gpu_release_pin: crate::f2::storage::root::stor::gpu::sift_r3_gpu_release_pin,
        #[cfg(feature = "host-pg")]
        sift_f2d_prefetch_blocks_try:
            crate::f2::storage::root::stor::hooks::sift_f2d_prefetch_blocks_try,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_damage_data: crate::f2::storage::root::stor::kll::sift_r3_kll_damage_data,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_parse_sketch_cols:
            crate::f2::storage::root::stor::kll::sift_r3_kll_parse_sketch_cols,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_resolve_index_col:
            crate::f2::storage::root::stor::kll::sift_r3_kll_resolve_index_col,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_can_sketch: crate::f2::storage::root::stor::kll::sift_r3_kll_sql_can_sketch,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_exec_exact: crate::f2::storage::root::stor::kll::sift_r3_kll_sql_exec_exact,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_heap_qualname:
            crate::f2::storage::root::stor::kll::sift_r3_kll_sql_heap_qualname,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_index_sketch:
            crate::f2::storage::root::stor::kll::sift_r3_kll_sql_index_sketch,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_out_of_range:
            crate::f2::storage::root::stor::kll::sift_r3_kll_sql_out_of_range,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_quote_ident:
            crate::f2::storage::root::stor::kll::sift_r3_kll_sql_quote_ident,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_resolve_target:
            crate::f2::storage::root::stor::kll::sift_r3_kll_sql_resolve_target,
        #[cfg(feature = "host-pg")]
        sift_r3_kll_sql_type_mismatch:
            crate::f2::storage::root::stor::kll::sift_r3_kll_sql_type_mismatch,
    };

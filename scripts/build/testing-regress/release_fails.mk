# these assert the segments of a parallel build of an index with a key cut, which the release library builds in one process (build_pays in src/col/f1/build_par.c)
TESTING_REGRESS += agg/numeric/in_list
TESTING_REGRESS += agg/shape_widths
TESTING_REGRESS += col/cost_keys_sorted_once
TESTING_REGRESS += col/cost_selectivity_once
# Listed although scripts/check/testing-regress.sh would not select them (each fails on the release library, so the stock-library jobs must not run it):
# sift.test_run_docs, a setting only the testing build has
TESTING_REGRESS += bm25/build/memory
TESTING_REGRESS += bm25/build/parallel
TESTING_REGRESS += bm25/build/runs
# sift.test_par_workers, a setting only the testing build has
TESTING_REGRESS += bm25/parallel/build
TESTING_REGRESS += table/bulk/parallel
# sift.test_range_pieces and sift.test_range_bytes, settings only the testing build has
TESTING_REGRESS += bm25/build/ranges
TESTING_REGRESS += bm25/merge/ranges
# sift.test_page_text, a setting only the testing build has
TESTING_REGRESS += bm25/build/large_docs
# sift.grouped_min_df, a setting only the testing build has
TESTING_REGRESS += bm25/list_slice_seek
TESTING_REGRESS += bm25/rank/cached_bounds
TESTING_REGRESS += bm25/rank/or_union
TESTING_REGRESS += bm25/rank/page_live
# sift.test_rank_mode, a setting only the testing build has
TESTING_REGRESS += bm25/rank/modes
# sift.table_max_segments and sift.table_vblock_floor, settings only the testing build has
TESTING_REGRESS += table/bulk/groups
TESTING_REGRESS += table/cap
TESTING_REGRESS += table/vblocks
TESTING_REGRESS += table/verify_frozen
# an asserted value differs on the release library
TESTING_REGRESS += agg/count_not_null
TESTING_REGRESS += agg/preagg/distinct
TESTING_REGRESS += agg/preagg/linear
TESTING_REGRESS += agg/privileges
TESTING_REGRESS += agg/refusals
TESTING_REGRESS += agg/set_array
TESTING_REGRESS += agg/unstorable_values
TESTING_REGRESS += agg/window/basic
TESTING_REGRESS += bm25/facet_counts
TESTING_REGRESS += col/build/open_memory
TESTING_REGRESS += col/build/peers
TESTING_REGRESS += col/build/peers_unequal
TESTING_REGRESS += col/build/spool_memory
TESTING_REGRESS += col/conn/reads
TESTING_REGRESS += col/merge/memory
TESTING_REGRESS += col/scan/basic
TESTING_REGRESS += core/cache_discard
TESTING_REGRESS += core/roles/ddl
TESTING_REGRESS += core/roles/diagnostics_60
TESTING_REGRESS += core/roles/dml_query
TESTING_REGRESS += core/roles/maintenance
TESTING_REGRESS += table/agg/basic
# sift._test_s55_* functions, only the testing build has
TESTING_REGRESS += col/f2/point_dir
TESTING_REGRESS += col/granule/elem_bytes
TESTING_REGRESS += col/granule/point
TESTING_REGRESS += col/key/order
# the tests of the Format 1 settings that sift.test_* settings replaced (the testing build has them, the release library has not)
TESTING_REGRESS += agg/cte/inline_band
TESTING_REGRESS += agg/cte/inline_rows
TESTING_REGRESS += agg/lookup/basic
TESTING_REGRESS += agg/lookup/keyed_crossover
TESTING_REGRESS += agg/preagg/elem_parallel
TESTING_REGRESS += agg/preagg/exceptions
TESTING_REGRESS += agg/preagg/super
TESTING_REGRESS += agg/stats
TESTING_REGRESS += col/key_cut/advice
TESTING_REGRESS += col/key_cut/overlays_suite
TESTING_REGRESS += col/key_cut/point
TESTING_REGRESS += col/key_cut/search
TESTING_REGRESS += col/key_cut/split
TESTING_REGRESS += col/key_cut/switched
TESTING_REGRESS += col/key_cut/units
TESTING_REGRESS += col/merge/force
TESTING_REGRESS += col/merge/levels
TESTING_REGRESS += col/merge/runs
TESTING_REGRESS += col/overlay/lean
TESTING_REGRESS += col/overlay/wide_units
TESTING_REGRESS += col/search
TESTING_REGRESS += col/sections
TESTING_REGRESS += col/settings_surface
TESTING_REGRESS += col/topn/basic
TESTING_REGRESS += col/topn/order
TESTING_REGRESS += col/topn/parallel
TESTING_REGRESS += col/track/attach
TESTING_REGRESS += col/track/old_extension
TESTING_REGRESS += col/track/partitions
TESTING_REGRESS += col/track/pending
TESTING_REGRESS += col/track/reads
TESTING_REGRESS += col/track/update_window
TESTING_REGRESS += col/track/updates_option
TESTING_REGRESS += col/wbuf/batch
TESTING_REGRESS += col/wbuf/promote_stream
TESTING_REGRESS += col/wbuf/ref_hot
TESTING_REGRESS += col/wbuf/ref_prune
TESTING_REGRESS += col/wbuf/scan_seal_suite
TESTING_REGRESS += col/wbuf/slots
TESTING_REGRESS += table/lists_runs
TESTING_REGRESS += table/preagg/minmax
TESTING_REGRESS += table/topn
TESTING_REGRESS += table/topn_order
TESTING_REGRESS += table/unnest_subplan

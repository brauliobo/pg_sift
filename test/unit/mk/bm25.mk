# The text search index: the document of bm25/doc.c, the inverted buffer of bm25/inv.c and the bounds of bm25/tail.c, which their tests include (the symbols of the server it does not run link as stubs that trap: AUTOSTUB), and
# the buffers of the analyzer, the result of a parallel ranked search (bm25/parallel.c) and the doc a write buffer reader assembles (bm25/wread.c), the entries of the segment cache
# under a failed allocation (bm25/segcache.c), the name of a planner estimate (bm25/estimate.c), a cancel in the loops over the tokens of a doc and the hits a ranked search holds past 1 GB (bm25/rank/search.c).
BM25_TESTS = bm25/bitmap_seek_lim bm25/bounds_huge bm25/deadkeys_oom bm25/doc bm25/doc_interrupts bm25/doctext_window bm25/estimate_key bm25/eval_safety bm25/f21_64bit_roundtrip bm25/field_names bm25/interrupts bm25/inv_terms bm25/keyed bm25/livestream_huge bm25/par_collect bm25/par_units_spill bm25/phrase_huge bm25/post_attach_grouped \
             bm25/pos_records_huge bm25/posblk_huge bm25/posblk_postw bm25/post_bounds_huge bm25/query_caps bm25/rank_budget bm25/runs_batch_pos bm25/segcache_huge bm25/segcache_oom bm25/step_safety bm25/tail_bounds \
             bm25/wbind_export_huge bm25/wread_huge bm25/writer_posblk_huge

TESTS    += $(BM25_TESTS) bm25/analyze_huge bm25/analyze_fold_overflow bm25/field_terms
AUTOSTUB += $(BM25_TESTS)
$(foreach t,$(BM25_TESTS),$(eval XFLAGS_$(t) = -D_GNU_SOURCE -Wno-unused-function))
XFLAGS_bm25/query_caps += -DSIFT_TESTING
LIB_bm25/query_caps     = bm25/analyze/analyze.c bm25/analyze/config.c bm25/analyze/stem.c bm25/blob.c bm25/bitmap/bitmap.c bm25/bitmap/scalar.c bm25/bitmap/avx2.c bm25/bitmap/avx512.c bm25/bitmap/neon.c core/cpu.c
LIB_bm25/analyze_huge   = bm25/analyze/analyze.c bm25/analyze/config.c bm25/analyze/stem.c
LIB_bm25/analyze_fold_overflow = $(LIB_bm25/analyze_huge)
LIB_bm25/doc            = $(LIB_bm25/analyze_huge)
LIB_bm25/field_terms    = $(LIB_bm25/analyze_huge)
LIB_bm25/doc_interrupts = $(LIB_bm25/analyze_huge)
LIB_bm25/bitmap_seek_lim = $(BITMAP_KERNELS) bm25/blob.c core/cpu.c
LIB_bm25/field_names    = bm25/analyze/config.c
LIB_bm25/eval_safety    = bm25/bitmap/bitmap.c bm25/blob.c bm25/bitmap/scalar.c bm25/bitmap/avx2.c bm25/bitmap/avx512.c bm25/bitmap/neon.c core/cpu.c
LIB_bm25/f21_64bit_roundtrip = bm25/dict/dict.c bm25/dict/write.c bm25/dict/fst.c bm25/dict/fst_nfa.c bm25/posting/posting.c bm25/posting/bmw128.c bm25/bitmap/bitmap.c bm25/blob.c bm25/bitmap/scalar.c bm25/bitmap/avx2.c bm25/bitmap/avx512.c bm25/bitmap/neon.c core/cpu.c core/tidbridge.c core/spool.c bm25/segcache.c $(filter-out core/memtrack.c,$(CACHEBUDGET_LIB))
LIB_bm25/par_collect    = core/par/topk.c
LIB_bm25/rank_budget    = bm25/rank/rank.c
LIB_bm25/par_units_spill = core/par/topk.c bm25/bitmap/bitmap.c bm25/deadkeys.c bm25/eval/eval.c bm25/iter.c core/filter.c core/tidbridge.c $(filter-out core/memtrack.c,$(CACHEBUDGET_LIB))
LIB_bm25/posblk_postw   = bm25/blob.c bm25/posting/keys.c bm25/bitmap/bitmap.c bm25/bitmap/scalar.c bm25/bitmap/avx2.c bm25/bitmap/avx512.c bm25/bitmap/neon.c core/cpu.c core/spool.c
LIB_bm25/post_bounds_huge = $(BITMAP_KERNELS) bm25/blob.c bm25/segcache.c core/reader.c core/errctx.c core/f1/store/store.c core/f1/dirchain/dirchain.c core/f1/dirchain/memo.c core/f1/live/live.c core/range.c core/cache_lru.c $(CACHEBUDGET_LIB)
LIB_bm25/post_attach_grouped = $(BITMAP_KERNELS) bm25/blob.c core/reader.c core/errctx.c core/f1/store/store.c core/f1/dirchain/dirchain.c core/f1/dirchain/memo.c core/f1/live/live.c core/range.c core/cache_lru.c $(CACHEBUDGET_LIB)
LIB_bm25/step_safety     = bm25/runs/segs.c bm25/livestream.c bm25/merge/merge.c core/limits.c bm25/analyze/analyze.c bm25/analyze/index.c bm25/bitmap/bitmap.c bm25/dict/dict.c bm25/doctext.c bm25/fielddl.c bm25/inv.c bm25/livebounds.c bm25/liveness.c bm25/pos.c bm25/posting/posting.c bm25/posting/bmw128.c bm25/runs/reader.c bm25/runs/runs.c bm25/segment/segment.c bm25/step_run.c core/errctx.c core/f1/freelist/alloc.c core/maint/maint.c core/maint/vacuum.c core/spool.c core/writer.c
FX_bm25/step_safety      = $(FX_CONTEXT)
LIB_bm25/bounds_huge     = bm25/deadkeys.c bm25/parallel.c core/filter.c core/tidbridge.c $(CACHEBUDGET_LIB)
LIB_bm25/doctext_window  = core/visibility/visibility.c table/am.c core/meta_peek.c table/utility.c
LIB_bm25/interrupts      = bm25/dict/dict.c
LIB_bm25/inv_terms       = bm25/analyze/analyze.c
LIB_bm25/keyed           = bm25/hitspill.c core/spool.c
LIB_bm25/livestream_huge = bm25/fielddl.c bm25/segment/segment.c core/errctx.c bm25/docdir.c bm25/livebounds.c bm25/liveness.c core/f1/live/live.c core/reader.c
LIB_bm25/phrase_huge     = bm25/bitmap/bitmap.c bm25/pos.c bm25/posblk.c core/reader.c core/errctx.c core/f1/store/store.c core/f1/dirchain/dirchain.c core/f1/dirchain/memo.c core/f1/live/live.c core/range.c core/cache_lru.c $(CACHEBUDGET_LIB)
LIB_bm25/pos_records_huge = core/spool.c
LIB_bm25/runs_batch_pos  = bm25/runs/reader.c core/spool.c
LIB_bm25/wread_huge      = core/errctx.c
LIB_bm25/writer_posblk_huge = $(BITMAP_KERNELS) bm25/posting/keys.c core/cpu.c core/spool.c

TESTS    += bm25/corrupt_bounds bm25/analyze_doc_guards
AUTOSTUB += bm25/corrupt_bounds bm25/analyze_doc_guards
XFLAGS_bm25/corrupt_bounds = -D_GNU_SOURCE -Wno-unused-function
XFLAGS_bm25/analyze_doc_guards = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function
LIB_bm25/analyze_doc_guards = $(SIMD_CPU) bm25/analyze/config.c bm25/analyze/stem.c
FX_bm25/analyze_doc_guards  = $(SIMD_FX)

TESTS += bm25/build/decode
LIB_bm25/build/decode = bm25/build/decode.c

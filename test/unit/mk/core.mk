# The header-only structures of core/ (core/u64set.h, core/cmp.h): no source of src/ is linked.
TESTS += core/u64set core/part_lock core/cmp core/bounds core/store/fold

TESTS += col/batch_bits col/heapfree/stamp_words
AUTOSTUB += col/heapfree/stamp_words
LIB_col/heapfree/stamp_words = col/f1/xstamp.c
TESTS += core/radix_sort core/range core/vis_range
AUTOSTUB += core/vis_range
LIB_core/vis_range = core/f1/store/store.c
LIB_core/range = core/range.c
TESTS += table/f1/page_rec
LIB_table/f1/page_rec = table/f1/page_rec.c
TESTS += table/wal
AUTOSTUB += table/wal
XFLAGS_table/wal = -D_GNU_SOURCE -Wno-unused-function
TESTS += core/tidbridge
AUTOSTUB += core/tidbridge
LIB_core/tidbridge = core/tidbridge.c core/filter.c
TESTS += core/spool
TESTS += core/cachebudget_o1
AUTOSTUB += core/cachebudget_o1
XFLAGS_core/cachebudget_o1 = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function

TESTS += core/alloc_simd
LIB_core/alloc_simd = $(SIMD_CPU) bm25/analyze/analyze.c bm25/analyze/config.c bm25/analyze/stem.c
FX_core/alloc_simd  = $(SIMD_FX)

# PG_TRY in the code under test (test/common/pgtry.h): the catches that swallow an error, the error context frozen around an extension, the partitions of a directory mutator
TRY_TESTS = core/pg_catch_holdoff core/subxact core/dispatch_catmemo core/errctx_freeze_error core/f1/dirpart_error_cleanup core/f1/tomb_dv_bounds core/f2/vis_offset_bounds
LIB_core/subxact = core/subxact.c
LIB_core/dispatch_catmemo = agg/fuse/fuse.c col/f2/derived/am_base.c col/f2/meta.c col/f2/meta_plan.c
LIB_core/f2/vis_offset_bounds = col/f2/del/delvec_delta.c col/f2/meta.c col/f2/meta_plan.c core/f2/manifest/part_edit.c core/f2/manifest/partlist.c
TESTS += $(TRY_TESTS)
AUTOSTUB += $(TRY_TESTS)
$(foreach t,$(TRY_TESTS),$(eval XFLAGS_$(t) = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function))

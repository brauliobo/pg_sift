# The header-only structures of core/ (core/runtime.h, core/cachebudget.h): no source of src/ is linked.
TESTS += core/u64set core/part_lock core/cmp core/bounds core/store/fold

TESTS += col/batch_bits col/heapfree/stamp_words
AUTOSTUB += col/heapfree/stamp_words
TESTS += core/radix_sort core/range
LIB_core/range =
TESTS += table/f1/page_rec
AUTOSTUB += table/f1/page_rec
LIB_table/f1/page_rec = host_pg/core_rt_pg.c host_pg/core_rt_pg_sql.c
TESTS += core/tidbridge
AUTOSTUB += core/tidbridge
LIB_core/tidbridge =
TESTS += core/spool
AUTOSTUB += core/spool

TESTS += core/alloc_simd
LIB_core/alloc_simd = $(SIMD_CPU)
FX_core/alloc_simd = $(SIMD_FX)

# PG_TRY in the code under test (test/common/pgtry.h): the catches that swallow an error, the error context frozen around an extension, the partitions of a directory mutator
TRY_TESTS = core/pg_catch_holdoff core/subxact core/errctx_freeze_error core/f1/dirpart_error_cleanup core/f1/tomb_dv_bounds
LIB_core/subxact = host_pg/core_rt_pg.c host_pg/core_rt_pg_sql.c
LIB_core/errctx_freeze_error = host_pg/core_rt_pg.c host_pg/core_rt_pg_sql.c
LIB_core/f1/dirpart_error_cleanup = host_pg/core_f1_pg.c
TESTS += $(TRY_TESTS)
AUTOSTUB += $(TRY_TESTS)
$(foreach t,$(TRY_TESTS),$(eval XFLAGS_$(t) = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function))

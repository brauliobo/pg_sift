# BM25 C host unit tests (logic tests live in cargo test -p sift-bm25).
BM25_HOST_LIB = postgres/pg_bm25_rt.c
BM25_TESTS = bm25/bitmap_seek_lim bm25/doc bm25/keyed bm25/par_collect

TESTS += $(BM25_TESTS) bm25/analyze_huge bm25/field_terms
AUTOSTUB += $(BM25_TESTS) bm25/analyze_huge bm25/field_terms bm25/build/decode
$(foreach t,$(BM25_TESTS),$(eval XFLAGS_$(t) = -D_GNU_SOURCE -Wno-unused-function))
BM25_PG_A_UNIT_LIB = postgres/am/pg_am_11.c host_pg/core_f1_store_pg.c host_pg/core_f1_store_ext_pg.c postgres/pg_hooks.c postgres/rt/runtime.c postgres/rt/sql.c postgres/am/pg_am_12.c postgres/am/pg_am_17.c $(filter-out ,$(CACHEBUDGET_LIB))
LIB_bm25/analyze_huge = $(BM25_HOST_LIB) postgres/pg_mem.c
LIB_bm25/doc = $(LIB_bm25/analyze_huge) $(BM25_PG_A_UNIT_LIB) postgres/am/pg_am_06.c
LIB_bm25/field_terms = $(LIB_bm25/analyze_huge)
LIB_bm25/bitmap_seek_lim = $(BITMAP_KERNELS) $(BM25_HOST_LIB) postgres/pg_mem.c
LIB_bm25/par_collect = $(BM25_HOST_LIB) postgres/pg_mem.c
LIB_bm25/keyed = $(BM25_HOST_LIB) $(BM25_PG_A_UNIT_LIB) postgres/am/pg_am_07.c postgres/am/pg_am_06.c postgres/pg_mem.c

TESTS += bm25/build/decode
LIB_bm25/build/decode = postgres/am/pg_am_06.c

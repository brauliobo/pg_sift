# BM25 C host unit tests (logic tests live in cargo test -p sift-bm25).
BM25_HOST_LIB = postgres/rt/text_host.c
BM25_TESTS = bm25/bitmap_seek_lim bm25/doc bm25/keyed bm25/par_collect

TESTS += $(BM25_TESTS) bm25/analyze_huge bm25/field_terms
AUTOSTUB += $(BM25_TESTS) bm25/analyze_huge bm25/field_terms bm25/build/decode
$(foreach t,$(BM25_TESTS),$(eval XFLAGS_$(t) = -D_GNU_SOURCE -Wno-unused-function))
BM25_PG_A_UNIT_LIB = postgres/am/text/build.c host_pg/core_f1_store_pg.c host_pg/core_f1_store_ext_pg.c postgres/rt/hooks.c postgres/rt/session.c postgres/rt/sql.c postgres/am/table/dml.c postgres/am/table/keystore.c $(filter-out ,$(CACHEBUDGET_LIB))
LIB_bm25/analyze_huge = $(BM25_HOST_LIB) postgres/mem/context.c
LIB_bm25/doc = $(LIB_bm25/analyze_huge) $(BM25_PG_A_UNIT_LIB) postgres/am/col/granule.c
LIB_bm25/field_terms = $(LIB_bm25/analyze_huge)
LIB_bm25/bitmap_seek_lim = $(BITMAP_KERNELS) $(BM25_HOST_LIB) postgres/mem/context.c
LIB_bm25/par_collect = $(BM25_HOST_LIB) postgres/mem/context.c
LIB_bm25/keyed = $(BM25_HOST_LIB) $(BM25_PG_A_UNIT_LIB) postgres/am/text/match.c postgres/am/col/granule.c postgres/mem/context.c

TESTS += bm25/build/decode
LIB_bm25/build/decode = postgres/am/col/granule.c

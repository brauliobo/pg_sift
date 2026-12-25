# BM25 C host unit tests (logic tests live in cargo test -p sift-bm25).
BM25_HOST_LIB = host_pg/bm25_pg_b.c
BM25_TESTS = bm25/bitmap_seek_lim bm25/doc bm25/doctext_window bm25/f21_64bit_roundtrip bm25/keyed bm25/par_collect \
 bm25/step_safety

TESTS += $(BM25_TESTS) bm25/analyze_huge bm25/field_terms
AUTOSTUB += $(BM25_TESTS) bm25/analyze_huge bm25/field_terms bm25/build/decode
$(foreach t,$(BM25_TESTS),$(eval XFLAGS_$(t) = -D_GNU_SOURCE -Wno-unused-function))
BM25_PG_A_UNIT_LIB = host_pg/bm25_pg_a.c host_pg/core_f1_store_pg.c host_pg/core_f1_store_ext_pg.c host_pg/core_entry_pg.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c host_pg/table_f1_pg.c host_pg/table_f1_pg_ext.c $(filter-out ,$(CACHEBUDGET_LIB))
LIB_bm25/analyze_huge = $(BM25_HOST_LIB) host_pg/primitives.c
LIB_bm25/doc = $(LIB_bm25/analyze_huge) $(BM25_PG_A_UNIT_LIB) host_pg/col_admin.c
LIB_bm25/field_terms = $(LIB_bm25/analyze_huge)
LIB_bm25/bitmap_seek_lim = $(BITMAP_KERNELS) $(BM25_HOST_LIB) host_pg/primitives.c
LIB_bm25/f21_64bit_roundtrip = $(BM25_HOST_LIB) $(BM25_PG_A_UNIT_LIB) host_pg/col_admin.c host_pg/primitives.c
LIB_bm25/par_collect = $(BM25_HOST_LIB) host_pg/primitives.c
LIB_bm25/step_safety = $(BM25_HOST_LIB) host_pg/bm25_pg_b_ext.c host_pg/bm25_pg_b_maint.c host_pg/bm25_pg_b_plan_a.c host_pg/bm25_pg_b_plan_b.c $(BM25_PG_A_UNIT_LIB) host_pg/plan_maint_pg_ext.c host_pg/col_admin.c host_pg/primitives.c
FX_bm25/step_safety = $(FX_CONTEXT)
LIB_bm25/doctext_window = $(BM25_HOST_LIB) $(BM25_PG_A_UNIT_LIB) host_pg/col_admin.c host_pg/primitives.c
LIB_bm25/keyed = $(BM25_HOST_LIB) $(BM25_PG_A_UNIT_LIB) host_pg/bm25_pg_a_scan.c host_pg/bm25_pg_a_fb.c host_pg/col_admin.c host_pg/primitives.c

TESTS += bm25/build/decode
LIB_bm25/build/decode = host_pg/col_granule.c

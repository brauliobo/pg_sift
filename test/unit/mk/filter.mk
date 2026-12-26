# The filters of a granule on pool threads, over the granules of the fixture of granule.mk.
FILTER_LIB = col/granule/filter.c col/granule/filter_a.c host_pg/core_rt_pg.c host_pg/core_rt_pg_sql.c host_pg/f2_storage_pg.c \
 col/f2/pred/pred.c col/f2/pred/ext.c

TESTS += col/granule/filter col/granule/iin_keyexact col/granule/cfilt_simd
BENCHES += col/granule/filter_bench
AUTOSTUB += col/granule/filter col/granule/filter_bench col/granule/iin_keyexact
LIB_col/granule/filter = $(GRANULE_LIB) $(FILTER_LIB)
FX_col/granule/filter = $(GRANULE_FX) $(B)/col/granule/filter_stubs.o
LIB_col/granule/iin_keyexact = $(GRANULE_LIB) $(FILTER_LIB) host_pg/f2_agg_pg_primitives.c host_pg/core_rt_pg.c host_pg/core_rt_pg_sql.c
FX_col/granule/iin_keyexact = $(FX_col/granule/filter)
LIB_col/granule/filter_bench = $(LIB_col/granule/filter)
FX_col/granule/filter_bench = $(FX_col/granule/filter)
LIB_col/granule/cfilt_simd = $(filter-out bm25/bitmap/scalar.c,$(CODEC_SRC)) $(BITMAP_KERNELS)
FX_col/granule/cfilt_simd = $(B)/core/cpu_guc.o

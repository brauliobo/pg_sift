TESTS += col/shred/spec
LIB_col/shred/spec = $(SIMD_CPU) bm25/analyze/analyze.c bm25/analyze/config.c bm25/analyze/stem.c
FX_col/shred/spec = $(SIMD_FX)

TESTS += col/shred/kernels
LIB_col/shred/kernels = $(SIMD_CPU)
FX_col/shred/kernels = $(SIMD_FX)

TESTS += col/shred/dec
LIB_col/shred/dec = col/shred/dec.c

TESTS += col/shred/held_int
AUTOSTUB += col/shred/held_int
LIB_col/shred/held_int = host_pg/col_shred_pg.c host_pg/col_types.c

TESTS += col/shred/dyn_jsonb
AUTOSTUB += col/shred/dyn_jsonb
XFLAGS_col/shred/dyn_jsonb = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function
LIB_col/shred/dyn_jsonb = host_pg/f2_storage_pg.c

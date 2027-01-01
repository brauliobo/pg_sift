TESTS += col/shred/spec
LIB_col/shred/spec = $(SIMD_CPU) bm25/analyze/analyze.c bm25/analyze/config.c bm25/analyze/stem.c
FX_col/shred/spec = $(SIMD_FX)

TESTS += col/shred/dec
LIB_col/shred/dec = col/shred/dec.c

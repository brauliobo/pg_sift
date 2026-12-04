TESTS += col/shred/spec
LIB_col/shred/spec = $(SIMD_CPU) col/shred/spec.c bm25/analyze/analyze.c bm25/analyze/config.c bm25/analyze/stem.c
FX_col/shred/spec = $(SIMD_FX)

TESTS += col/shred/kernels
LIB_col/shred/kernels = $(SIMD_CPU) col/shred/kern.c col/shred/avx2.c col/shred/avx512.c col/shred/neon.c
FX_col/shred/kernels  = $(SIMD_FX)

TESTS += col/shred/dec
LIB_col/shred/dec = col/shred/dec.c

TESTS    += col/shred/held_int
AUTOSTUB += col/shred/held_int
LIB_col/shred/held_int = col/shred/pg.c core/par/arena.c

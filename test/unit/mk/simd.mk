SIMD_CPU = core/cpu.c
SIMD_FX  = $(B)/core/cpu_guc.o
BM25_KERNELS = bm25/kernels/kernels.c bm25/kernels/avx2.c bm25/kernels/avx512.c bm25/kernels/neon.c
COL_KERNELS  = col/f1/kern/kern.c col/f1/kern/avx2.c col/f1/kern/avx512.c col/f1/kern/neon.c \
               col/codec/kern.c col/codec/avx2.c col/codec/avx512.c col/codec/neon.c
BITMAP_KERNELS = bm25/bitmap/bitmap.c bm25/bitmap/scalar.c bm25/bitmap/avx2.c bm25/bitmap/avx512.c bm25/bitmap/neon.c

TESTS += bm25/kernels/simd bm25/kernels/score bm25/kernels/attr_window col/kernels_simd
LIB_bm25/kernels/simd  = $(SIMD_CPU) $(BM25_KERNELS)
LIB_bm25/kernels/attr_window = $(LIB_bm25/kernels/simd)
FX_bm25/kernels/attr_window  = $(SIMD_FX)
LIB_bm25/kernels/score = $(LIB_bm25/kernels/simd)
LIB_col/kernels_simd   = $(SIMD_CPU) $(COL_KERNELS) $(BITMAP_KERNELS)
FX_bm25/kernels/simd   = $(SIMD_FX)
FX_bm25/kernels/score  = $(SIMD_FX)
FX_col/kernels_simd    = $(SIMD_FX)
AUTOSTUB += col/kernels_simd

AGG_KERNELS = agg/kern/kern.c agg/kern/hash.c agg/kern/cmp.c agg/kern/avx2.c agg/kern/avx2_cmp.c agg/kern/avx2_fold.c \
              agg/kern/avx512.c agg/kern/avx512_cmp.c agg/kern/avx512_fold.c agg/kern/neon.c agg/kern/neon_cmp.c agg/kern/neon_fold.c \
              agg/kern/sbbf.c core/sbbf.c

TESTS += agg/kernels agg/sip
LIB_agg/kernels = $(SIMD_CPU) $(AGG_KERNELS)
LIB_agg/sip     = $(LIB_agg/kernels) agg/sip.c
FX_agg/kernels  = $(SIMD_FX)
FX_agg/sip      = $(SIMD_FX) $(B)/agg/sip_host.o

TESTS += agg/adaptive
LIB_agg/adaptive = $(LIB_agg/sip) core/adapt_pipe.c
FX_agg/adaptive  = $(FX_agg/sip)

TESTS += agg/vexpr/compile
AUTOSTUB += agg/vexpr/compile
LIB_agg/vexpr/compile = agg/vexpr/compile.c agg/vexpr/cal.c agg/vexpr/kern.c
FX_agg/vexpr/compile  = $(SIMD_FX)

TESTS += agg/kern_edges
LIB_agg/kern_edges = $(LIB_agg/kernels)
FX_agg/kern_edges  = $(SIMD_FX)

TESTS += core/simd_dispatch
AUTOSTUB += core/simd_dispatch
LIB_core/simd_dispatch = $(SIMD_CPU) $(BITMAP_KERNELS) core/f2/bitscatter.c core/par/arena.c core/par/radix.c \
                         col/codec/kern.c col/codec/avx2.c col/codec/avx512.c col/codec/neon.c \
                         col/granule/cfilt/kern.c col/granule/cfilt/simd.c col/granule/cfilt/simd_x86.c col/granule/cfilt/simd_neon.c \
                         col/like/simd.c col/like/x86.c col/like/neon.c col/hll.c col/kll.c \
                         agg/kern/hash.c agg/ht/ht.c agg/ht/dist.c
FX_core/simd_dispatch  = $(SIMD_FX)

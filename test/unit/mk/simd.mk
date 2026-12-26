SIMD_CPU =
SIMD_FX = $(B)/core/cpu_guc.o
BM25_KERNELS = bm25/kernels/kernels.c
COL_KERNELS =

BITMAP_KERNELS =

TESTS += bm25/kernels/simd bm25/kernels/score bm25/kernels/attr_window col/kernels_simd
LIB_bm25/kernels/simd = $(SIMD_CPU) $(BM25_KERNELS)
LIB_bm25/kernels/attr_window = $(LIB_bm25/kernels/simd)
FX_bm25/kernels/attr_window = $(SIMD_FX)
LIB_bm25/kernels/score = $(LIB_bm25/kernels/simd)
LIB_col/kernels_simd = $(SIMD_CPU) $(COL_KERNELS) $(BITMAP_KERNELS)
FX_bm25/kernels/simd = $(SIMD_FX)
FX_bm25/kernels/score = $(SIMD_FX)
FX_col/kernels_simd = $(SIMD_FX)
AUTOSTUB += col/kernels_simd

AGG_KERNELS =

TESTS += agg/kernels agg/sip
LIB_agg/kernels = $(SIMD_CPU) $(AGG_KERNELS)
LIB_agg/sip = $(LIB_agg/kernels)
FX_agg/kernels = $(SIMD_FX)
FX_agg/sip = $(SIMD_FX) $(B)/agg/sip_host.o

TESTS += agg/adaptive
LIB_agg/adaptive = $(LIB_agg/sip)
FX_agg/adaptive = $(FX_agg/sip)

TESTS += agg/vexpr/compile
AUTOSTUB += agg/vexpr/compile
LIB_agg/vexpr/compile =
FX_agg/vexpr/compile = $(SIMD_FX)

TESTS += agg/kern_edges
LIB_agg/kern_edges = $(LIB_agg/kernels)
FX_agg/kern_edges = $(SIMD_FX)

TESTS += core/simd_dispatch
AUTOSTUB += core/simd_dispatch
LIB_core/simd_dispatch = $(SIMD_CPU) $(BITMAP_KERNELS) host_pg/bm25_pg_runtime.c host_pg/primitives.c host_pg/agg_exec_pg_core.c host_pg/agg_exec_pg_group_spill.c
FX_core/simd_dispatch  = $(SIMD_FX)

# The skip index of a part (col/skip/build.c), included by its test; the symbols of the server it does not run link as stubs that trap (AUTOSTUB).
TESTS    += col/skip/build col/skip/explicit_budget col/skip/stream_check col/skip/join
AUTOSTUB += col/skip/build col/skip/explicit_budget col/skip/stream_check col/skip/join
XFLAGS_col/skip/build = -D_GNU_SOURCE -Wno-unused-function
LIB_col/skip/build    = core/sbbf.c col/f2/aux_budget.c col/granule/enc_str.c
FX_col/skip/build     = $(B)/cpushim.o
XFLAGS_col/skip/explicit_budget = -D_GNU_SOURCE -Wno-unused-function
LIB_col/skip/explicit_budget    = core/sbbf.c col/f2/aux_budget.c col/f2/point_dir.c col/granule/enc_str.c
FX_col/skip/explicit_budget     = $(B)/cpushim.o
XFLAGS_col/skip/stream_check = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function
LIB_col/skip/stream_check    = col/f2/build/stream_aux.c col/skip/probe.c core/sbbf.c col/f2/aux_budget.c col/f2/build/p1_codecs.c col/f2/pred/pred.c col/granule/enc_str.c col/like/simd.c col/like/x86.c col/like/neon.c core/collation.c
FX_col/skip/stream_check     = $(B)/cpushim.o
XFLAGS_col/skip/join = -D_GNU_SOURCE -Wno-unused-function
LIB_col/skip/join    =

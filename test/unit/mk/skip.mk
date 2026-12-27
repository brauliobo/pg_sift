# The skip index of a part (col/skip/build.c), included by its test; the symbols of the server it does not run link as stubs that trap (AUTOSTUB).
TESTS += col/skip/stream_check
AUTOSTUB += col/skip/stream_check
XFLAGS_col/skip/stream_check = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function
LIB_col/skip/stream_check = postgres/rt/session.c postgres/rt/sql.c postgres/buf/store/agg.c col/f2/build/p1_pg.c col/f2/f2d_pg_hooks.c col/f2/f2d_pg_trampolines.c postgres/am/col/granule.c col/f2/pred/pred.c
FX_col/skip/stream_check = $(B)/cpushim.o

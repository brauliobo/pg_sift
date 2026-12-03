# The skip index of a part (col/skip/build.c), included by its test; the symbols of the server it does not run link as stubs that trap (AUTOSTUB).
TESTS    += col/skip/build col/skip/explicit_budget
AUTOSTUB += col/skip/build col/skip/explicit_budget
XFLAGS_col/skip/build = -D_GNU_SOURCE -Wno-unused-function
LIB_col/skip/build    = core/sbbf.c col/f2/aux_budget.c
FX_col/skip/build     = $(B)/cpushim.o
XFLAGS_col/skip/explicit_budget = -D_GNU_SOURCE -Wno-unused-function
LIB_col/skip/explicit_budget    = core/sbbf.c col/f2/aux_budget.c col/f2/point_dir.c
FX_col/skip/explicit_budget     = $(B)/cpushim.o

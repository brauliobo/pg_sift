# The filters of a granule on pool threads, over the granules of the fixture of granule.mk.
FILTER_LIB = col/granule/filter.c col/granule/filter_a.c col/granule/cfilt/cc.c col/granule/cfilt/kern.c \
             col/f2/pred/pred.c col/f2/pred/ext.c col/arr_img.c col/f1/ctest.c core/f2/bitscatter.c

TESTS   += col/granule/filter col/granule/iin_keyexact
BENCHES += col/granule/filter_bench
LIB_col/granule/filter       = $(GRANULE_LIB) $(FILTER_LIB)
FX_col/granule/filter        = $(GRANULE_FX) $(B)/col/granule/filter_stubs.o
LIB_col/granule/iin_keyexact = $(GRANULE_LIB) $(FILTER_LIB) col/f2/zone_verdict.c
FX_col/granule/iin_keyexact  = $(FX_col/granule/filter)
AUTOSTUB += col/granule/iin_keyexact
LIB_col/granule/filter_bench = $(LIB_col/granule/filter)
FX_col/granule/filter_bench  = $(FX_col/granule/filter)

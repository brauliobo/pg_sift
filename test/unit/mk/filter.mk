# The filters of a granule on pool threads, over the granules of the fixture of granule.mk.
FILTER_LIB = col/granule/filter.c col/granule/filter_a.c col/granule/cfilt/cc.c col/granule/cfilt/kern.c \
             col/granule/cfilt/simd.c col/granule/cfilt/simd_x86.c col/granule/cfilt/simd_neon.c \
             col/f2/pred/pred.c col/f2/pred/ext.c col/arr_img.c col/f1/ctest.c core/f2/bitscatter.c core/collation.c

TESTS   += col/granule/filter col/granule/iin_keyexact col/granule/cfilt_simd
BENCHES += col/granule/filter_bench
LIB_col/granule/filter       = $(GRANULE_LIB) $(FILTER_LIB)
FX_col/granule/filter        = $(GRANULE_FX) $(B)/col/granule/filter_stubs.o
LIB_col/granule/iin_keyexact = $(GRANULE_LIB) $(FILTER_LIB) col/f2/zone_verdict.c
FX_col/granule/iin_keyexact  = $(FX_col/granule/filter)
AUTOSTUB += col/granule/iin_keyexact
LIB_col/granule/filter_bench = $(LIB_col/granule/filter)
FX_col/granule/filter_bench  = $(FX_col/granule/filter)
LIB_col/granule/cfilt_simd   = col/granule/cfilt/kern.c col/granule/cfilt/simd.c col/granule/cfilt/simd_x86.c col/granule/cfilt/simd_neon.c $(CODEC_SRC) core/par/arena.c core/cpu.c
FX_col/granule/cfilt_simd    = $(B)/core/cpu_guc.o
TESTS    += col/granule/filter_validity
AUTOSTUB += col/granule/filter_validity
LIB_col/granule/filter_validity = core/par/arena.c
TESTS    += col/granule/wire_safety
AUTOSTUB += col/granule/wire_safety
XFLAGS_col/granule/wire_safety = -D_GNU_SOURCE -Wno-unused-function
LIB_col/granule/wire_safety    = $(GRANULE_LIB) $(filter-out col/granule/filter.c,$(FILTER_LIB)) col/f2/gbuf/gbuf.c $(CACHEBUDGET_LIB)
FX_col/granule/wire_safety     = $(B)/col/granule/filter_stubs.o $(CPU)

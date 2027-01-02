# The header-only structures of core/ (core/runtime.h, core/cachebudget.h): no source of src/ is linked.
TESTS += core/bounds

TESTS += col/batch_bits col/heapfree/stamp_words
AUTOSTUB += col/heapfree/stamp_words
TESTS += core/tidbridge
AUTOSTUB += core/tidbridge
LIB_core/tidbridge =
TESTS += core/spool
AUTOSTUB += core/spool

# PG_TRY in the code under test (test/common/pgtry.h): the catches that swallow an error, the error context frozen around an extension
TRY_TESTS = core/pg_catch_holdoff core/subxact core/errctx_freeze_error
LIB_core/subxact = postgres/rt/session.c
LIB_core/errctx_freeze_error = postgres/rt/session.c
TESTS += $(TRY_TESTS)
AUTOSTUB += $(TRY_TESTS)
$(foreach t,$(TRY_TESTS),$(eval XFLAGS_$(t) = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function))

# The tests of the shared-memory write layer (core/shm/, core/progress.c, col/dsmreg.c) that include the sources they cover: the server symbols they do not run link as stubs that trap (AUTOSTUB).
SHM_TESTS = core/shm/lease core/shm/combiner core/progress core/progress_scale core/qset_scale core/tid_lease_shard core/shm_unleased_full col/dsmreg core/shm_scale_64t core/shm/tid_lease_mixed core/shm/manifest_invalidate

TESTS    += $(SHM_TESTS)
AUTOSTUB += $(SHM_TESTS)
$(foreach t,$(SHM_TESTS),$(eval XFLAGS_$(t) = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function))
LIB_core/tid_lease_shard = core/shm/tid_dyn.c
LIB_core/shm_scale_64t = core/shm/manifest.c
LIB_core/progress = core/progress_sql.c core/format_ux.c core/worker.c
# col/dsmreg.c names its library by the code id the build writes
XFLAGS_col/dsmreg += -I$(B)/gen
$(B)/col/dsmreg.o: $(B)/gen/core/code_id.h
$(B)/gen/core/code_id.h:
	@mkdir -p $(@D) && echo '#define SIFT_CODE_ID "unit"' >$@

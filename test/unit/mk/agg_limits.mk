# The limits of the operators of src/agg at one allocation: a hash join row, a parallel record of a set of no keys, spill/sink/OSA limits.
TESTS += agg/spill agg/par/sink_limit agg/osa/ship agg/scope/fold_weight
AUTOSTUB += agg/spill agg/par/sink_limit agg/osa/ship agg/scope/fold_weight
XFLAGS_agg/par/sink_limit = -Wno-unused-function
XFLAGS_agg/osa/ship = -Wno-unused-function
XFLAGS_agg/scope/fold_weight = -Wno-unused-function
LIB_agg/osa/ship          = postgres/exec/agg/state.c
LIB_agg/spill             = postgres/exec/agg/state.c postgres/exec/agg/pipe.c postgres/exec/sort/bsort.c postgres/rt/session.c postgres/rt/sql.c
FX_agg/spill              = $(FX_CONTEXT)
LIB_agg/scope/fold_weight = agg/group/filter.c
LIB_agg/par/sink_limit    = postgres/exec/agg/state.c postgres/exec/agg/fast.c host_pg/agg_exec_inset_keys.c postgres/rt/session.c postgres/rt/sql.c core/shm/dsmreg.c

# The Datum an integer of the engine becomes, against the macros of the server.
TESTS += agg/datum
AUTOSTUB += agg/datum
XFLAGS_agg/datum = -Wno-unused-function
LIB_agg/datum =

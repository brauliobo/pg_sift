# The limits of the operators of src/agg at one allocation: a hash join row, a parallel record of a set of no keys, spill/sink/OSA limits.
TESTS += agg/spill agg/par/sink_limit agg/osa/ship agg/scope/fold_weight
AUTOSTUB += agg/spill agg/par/sink_limit agg/osa/ship agg/scope/fold_weight
XFLAGS_agg/par/sink_limit = -Wno-unused-function
XFLAGS_agg/osa/ship = -Wno-unused-function
XFLAGS_agg/scope/fold_weight = -Wno-unused-function
LIB_agg/osa/ship          = postgres/exec/pg_exec_12.c
LIB_agg/spill             = postgres/exec/pg_exec_12.c postgres/exec/pg_exec_08.c postgres/exec/pg_exec_09.c postgres/rt/runtime.c postgres/rt/sql.c
FX_agg/spill              = $(FX_CONTEXT)
LIB_agg/scope/fold_weight = agg/group/filter.c
LIB_agg/par/sink_limit    = postgres/exec/pg_exec_12.c postgres/exec/pg_exec_19.c host_pg/agg_exec_inset_keys.c postgres/rt/runtime.c postgres/rt/sql.c core/shm/dsmreg.c

# The limits of the operators of src/agg at one allocation: a hash join row, a parallel record of a set of no keys, spill/sink/OSA limits.
TESTS += agg/spill agg/par/sink_limit agg/osa/ship agg/scope/fold_weight
AUTOSTUB += agg/spill agg/par/sink_limit agg/osa/ship agg/scope/fold_weight
XFLAGS_agg/par/sink_limit = -Wno-unused-function
XFLAGS_agg/osa/ship = -Wno-unused-function
XFLAGS_agg/scope/fold_weight = -Wno-unused-function
LIB_agg/osa/ship          = host_pg/agg_exec_pg_core.c
LIB_agg/spill             = host_pg/agg_exec_pg_core.c host_pg/agg_exec_pg_group_spill.c host_pg/agg_exec_pg_sort_gpu.c host_pg/core_rt_pg.c host_pg/core_rt_pg_sql.c
FX_agg/spill              = $(FX_CONTEXT)
LIB_agg/scope/fold_weight = agg/group/filter.c
LIB_agg/par/sink_limit    = host_pg/agg_exec_pg_core.c host_pg/agg_exec_pg_host.c host_pg/agg_exec_inset_keys.c host_pg/core_rt_pg.c host_pg/core_rt_pg_sql.c core/shm/dsmreg.c

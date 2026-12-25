# The limits of the operators of src/agg at one allocation: a hash join row, a parallel record of a set of no keys, spill/sink/OSA limits.
TESTS += agg/spill agg/par/sink_limit agg/osa/ship agg/scope/fold_weight agg/plan/part_sig
AUTOSTUB += agg/spill agg/par/sink_limit agg/osa/ship agg/scope/fold_weight agg/plan/part_sig
XFLAGS_agg/par/sink_limit = -Wno-unused-function
XFLAGS_agg/osa/ship = -Wno-unused-function
XFLAGS_agg/scope/fold_weight = -Wno-unused-function
XFLAGS_agg/plan/part_sig  = -Wno-unused-function
LIB_agg/plan/part_sig     = col/schema.c agg/node_hash.c host_pg/agg_exec_inset_util.c
LIB_agg/osa/ship          = host_pg/agg_exec_pg_core_a.c
LIB_agg/spill             = host_pg/agg_exec_pg_core_a.c host_pg/agg_exec_leaf_ops.c host_pg/agg_exec_leaf_pg.c host_pg/agg_exec_leaf_two.c host_pg/agg_exec_leaf_api.c host_pg/agg_exec_leaf_ast.c host_pg/agg_exec_pg_tgv.c host_pg/agg_exec_pg_core_b.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c
FX_agg/spill              = $(FX_CONTEXT)
LIB_agg/scope/fold_weight = agg/group/filter.c
LIB_agg/par/sink_limit    = host_pg/agg_exec_pg_pwt.c host_pg/agg_exec_inset_keys.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c core/shm/dsmreg.c

# The engine threads: the pool, the arena and the operators of src/agg that run on pool threads, on the host stand-in of agg/par/host.c.
POOL_LIB = host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c core/par/radix.c core/par/topk.c
HOST         = $(B)/agg/par/host.o
GROUP_LIB    = agg/par/group.c agg/par/group_key.c core/nan_fold.c agg/group/cmp.c agg/distinct/u64.c
DISTINCT_LIB = agg/par/distinct.c agg/par/distinct_p2.c agg/par/keytab.c agg/distinct/u64.c
SINK_LIB     = $(POOL_LIB) agg/par/wordsink.c $(GROUP_LIB) host_pg/agg_exec_pg_core_b_scan.c agg/pipe_payload.c agg/join/series.c agg/star/exec.c agg/star/probe.c agg/star/dense.c agg/star/push.c agg/star/row.c agg/gather.c
WINDOW_LIB   = agg/win/datebin.c

TESTS += core/par/arena core/par/pool core/par/ring agg/inset agg/gather agg/pct agg/jsonb_order agg/par/rows agg/par/radix agg/par/distinct \
 agg/par/derive agg/par/tseries agg/par/star agg/par/unnest agg/par/win
BENCHES += core/par/arena_bench agg/par/radix_bench
AUTOSTUB += agg/pct agg/jsonb_order agg/par/star agg/par/unnest agg/par/win
XFLAGS_agg/jsonb_order = -Wno-unused-function

LIB_core/par/arena =
LIB_core/par/arena_bench =
LIB_core/par/pool         = $(POOL_LIB)
FX_core/par/pool          = $(HOST)
$(B)/core/par/pool: LDFLAGS += -Wl,--wrap=sift_colz_thread_fini
LIB_core/par/ring         = $(POOL_LIB)
FX_core/par/ring          = $(HOST)
LIB_agg/inset          = host_pg/agg_exec_inset_host.c
LIB_agg/jsonb_order    = host_pg/agg_exec_pg_tgv_vexpr.c
LIB_agg/gather         = agg/gather.c
LIB_agg/pct            = agg/pct.c
LIB_agg/par/rows       = $(POOL_LIB) agg/par/rows.c $(GROUP_LIB)
FX_agg/par/rows        = $(HOST)
LIB_agg/par/radix      = $(POOL_LIB) agg/par/group.c agg/par/group_key.c core/nan_fold.c $(DISTINCT_LIB) agg/group/cmp.c
FX_agg/par/radix       = $(HOST)
LIB_agg/par/radix_bench = $(LIB_agg/par/radix)
FX_agg/par/radix_bench = $(HOST)
LIB_agg/par/distinct = $(POOL_LIB) $(DISTINCT_LIB)
FX_agg/par/distinct = $(HOST)
LIB_agg/par/derive = agg/par/derive.c
LIB_agg/par/tseries = $(POOL_LIB) agg/par/tseries.c $(GROUP_LIB) $(WINDOW_LIB)
FX_agg/par/tseries = $(HOST)
LIB_agg/par/star = $(SINK_LIB) host_pg/agg_exec_pg_core_a.c agg/par/star.c host_pg/agg_exec_pg_pwt.c host_pg/agg_exec_leaf_ops.c host_pg/agg_exec_leaf_pg.c host_pg/agg_exec_leaf_two.c host_pg/agg_exec_leaf_api.c host_pg/agg_exec_leaf_ast.c host_pg/agg_exec_inset_host.c host_pg/core_entry_pg.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c host_pg/agg_exec_pg_core_b.c host_pg/plan_maint_pg.c host_pg/plan_bridge_pg.c host_pg/plan_bridge_pg_ext.c host_pg/plan_bridge_pg_sift.c host_pg/plan_bridge_pg_cte.c host_pg/plan_bridge_pg_jstar.c host_pg/plan_bridge_pg_scope.c agg/distinct/pg.c agg/expr/coal.c agg/filter/pg.c agg/join/found.c agg/star/lazy_probe.c
FX_agg/par/star = $(HOST) $(FX_CONTEXT) $(B)/agg/par/pipe_stubs.o
LIB_agg/par/unnest = $(SINK_LIB) host_pg/agg_exec_pg_core_a.c agg/par/unnest.c host_pg/agg_exec_pg_pwt.c host_pg/agg_exec_leaf_ops.c host_pg/agg_exec_leaf_pg.c host_pg/agg_exec_leaf_two.c host_pg/agg_exec_leaf_api.c host_pg/agg_exec_leaf_ast.c host_pg/agg_exec_inset_host.c host_pg/core_entry_pg.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c host_pg/agg_exec_pg_core_b.c host_pg/plan_maint_pg.c host_pg/plan_bridge_pg.c host_pg/plan_bridge_pg_ext.c host_pg/plan_bridge_pg_sift.c host_pg/plan_bridge_pg_cte.c host_pg/plan_bridge_pg_jstar.c host_pg/plan_bridge_pg_scope.c agg/unnest/unnest.c agg/unnest/pairs.c agg/distinct/pg.c agg/expr/coal.c agg/filter/pg.c agg/join/found.c agg/star/lazy_probe.c
FX_agg/par/unnest = $(HOST) $(FX_CONTEXT) $(B)/agg/par/pipe_stubs.o
LIB_agg/par/win = agg/par/winpart.c agg/window.c agg/win/frame.c $(WINDOW_LIB)
FX_agg/par/win = $(HOST)

TESTS += agg/group/topk
AUTOSTUB += agg/group/topk
LIB_agg/group/topk = agg/group/topk.c host_pg/agg_exec_leaf_ops.c host_pg/agg_exec_leaf_pg.c host_pg/agg_exec_leaf_two.c host_pg/agg_exec_leaf_api.c



TESTS += agg/group/ext agg/fsum
AUTOSTUB += agg/fsum

TESTS += agg/star/exec
AUTOSTUB += agg/star/exec
LIB_agg/star/exec = host_pg/plan_maint_pg.c agg/star/exec.c agg/star/probe.c agg/star/dense.c agg/star/push.c agg/distinct/pg.c

TESTS += agg/ht/core agg/ht/spill agg/ht/twolevel agg/order/bsort agg/osa/tdigest
AUTOSTUB += agg/ht/core agg/ht/spill agg/ht/twolevel agg/order/bsort agg/osa/tdigest
LIB_agg/ht/core  = host_pg/agg_exec_pg_core_b.c
LIB_agg/ht/spill = host_pg/agg_exec_pg_core_a.c host_pg/agg_exec_inset_keys.c host_pg/agg_exec_pg_tgv.c host_pg/agg_exec_pg_core_b.c
LIB_agg/ht/twolevel = host_pg/agg_exec_pg_core_a.c host_pg/agg_exec_inset_keys.c host_pg/agg_exec_pg_tgv.c host_pg/agg_exec_pg_core_b.c
LIB_agg/order/bsort = $(POOL_LIB) host_pg/agg_exec_inset_keys.c host_pg/agg_exec_pg_tgv.c
FX_agg/order/bsort = $(HOST)
LIB_agg/osa/tdigest = agg/osa/tdigest.c

TESTS += core/par/group
LIB_core/par/group = $(POOL_LIB) $(GROUP_LIB)
FX_core/par/group  = $(HOST)

ifeq ($(MODE),tsan)
TSAN_PAR_WRAP_TESTS = core/par/pool core/par/ring agg/par/rows agg/par/radix agg/par/distinct agg/par/tseries agg/par/star agg/par/unnest agg/par/win agg/order/bsort core/par/group
$(foreach t,$(TSAN_PAR_WRAP_TESTS),$(eval $(B)/$(t): LDFLAGS += -Wl,--wrap=sift_par_pool_start -Wl,--wrap=sift_par_pool_wait -Wl,--wrap=sift_par_pool_drain -Wl,--wrap=sift_par_run))
endif

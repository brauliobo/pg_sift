# The engine threads: the pool, the arena and the operators of src/agg that run on pool threads, on the host stand-in of agg/par/host.c.
POOL_LIB     = core/par/arena.c core/par/morsel.c core/par/pool.c core/par/radix.c core/par/topk.c col/compress.c
HOST         = $(B)/agg/par/host.o
GROUP_LIB    = agg/par/group.c agg/par/group_key.c core/nan_fold.c agg/group/cmp.c agg/distinct/u64.c agg/kern/hash.c
DISTINCT_LIB = agg/par/distinct.c agg/par/distinct_p2.c agg/par/keytab.c agg/distinct/u64.c agg/kern/hash.c
SINK_LIB     = $(POOL_LIB) agg/par/wordsink.c $(GROUP_LIB) agg/pipe.c agg/pipe_payload.c agg/join/series.c agg/star/exec.c agg/star/probe.c agg/star/dense.c agg/star/push.c agg/star/row.c agg/gather.c
WINDOW_LIB   = agg/win/datebin.c agg/tseries_fast.c agg/win/x_var.c

TESTS   += core/par/arena core/par/pool core/par/ring agg/inset agg/gather agg/pct agg/jsonb_order agg/par/rows agg/par/radix agg/par/distinct \
           agg/par/derive agg/par/tseries agg/par/star agg/par/unnest agg/par/win agg/par/group agg/par/run agg/par/dist agg/par/rows_dsm_pin
BENCHES += core/par/arena_bench agg/par/radix_bench
AUTOSTUB += agg/pct agg/jsonb_order agg/par/star agg/par/unnest agg/par/win agg/par/group agg/par/run agg/par/dist agg/par/rows_dsm_pin
XFLAGS_agg/jsonb_order = -Wno-unused-function
XFLAGS_agg/par/group = -Wno-unused-function
XFLAGS_agg/par/run = -Wno-unused-function
XFLAGS_agg/par/dist = -Wno-unused-function
XFLAGS_agg/par/rows_dsm_pin = -Wno-unused-function

LIB_core/par/arena        = core/par/arena.c col/compress.c
LIB_core/par/arena_bench  = core/par/arena.c
LIB_core/par/pool         = $(POOL_LIB)
FX_core/par/pool          = $(HOST)
$(B)/core/par/pool: LDFLAGS += -Wl,--wrap=sift_colz_thread_fini
LIB_core/par/ring         = $(POOL_LIB)
FX_core/par/ring          = $(HOST)
LIB_agg/inset          = agg/inset/filter.c
LIB_agg/gather         = agg/gather.c
LIB_agg/pct            = agg/pct.c
LIB_agg/par/rows       = $(POOL_LIB) agg/par/rows.c $(GROUP_LIB)
FX_agg/par/rows        = $(HOST)
LIB_agg/par/radix      = $(POOL_LIB) agg/par/group.c agg/par/group_key.c core/nan_fold.c $(DISTINCT_LIB) agg/group/cmp.c
FX_agg/par/radix       = $(HOST)
LIB_agg/par/radix_bench = $(LIB_agg/par/radix)
FX_agg/par/radix_bench = $(HOST)
LIB_agg/par/distinct   = $(POOL_LIB) $(DISTINCT_LIB)
FX_agg/par/distinct    = $(HOST)
LIB_agg/par/derive     = agg/par/derive.c agg/expr/str.c
LIB_agg/par/tseries    = $(POOL_LIB) agg/par/tseries.c $(GROUP_LIB) $(WINDOW_LIB)
FX_agg/par/tseries     = $(HOST)
LIB_agg/par/star       = $(SINK_LIB) agg/par/star.c agg/distinct/pg.c agg/expr/coal.c agg/filter/pg.c agg/join/found.c agg/star/lazy.c agg/star/lazy_probe.c
FX_agg/par/star        = $(HOST) $(B)/agg/par/pipe_stubs.o
LIB_agg/par/unnest     = $(SINK_LIB) agg/par/unnest.c agg/unnest/unnest.c agg/unnest/pairs.c agg/distinct/pg.c agg/expr/coal.c agg/filter/pg.c agg/join/found.c agg/star/lazy_probe.c
FX_agg/par/unnest      = $(HOST) $(B)/agg/par/pipe_stubs.o
LIB_agg/par/win        = core/par/arena.c agg/par/winpart.c agg/window.c agg/win/frame.c $(WINDOW_LIB)
FX_agg/par/win         = $(HOST)

TESTS    += agg/group/topk
AUTOSTUB += agg/group/topk
LIB_agg/group/topk = agg/group/topk.c

TESTS    += agg/group/rows
AUTOSTUB += agg/group/rows
XFLAGS_agg/group/rows = -Wno-unused-function

TESTS    += agg/sweep
AUTOSTUB += agg/sweep
XFLAGS_agg/sweep = -Wno-unused-function
LIB_agg/sweep    = agg/tseries_fast.c

TESTS    += agg/distinct/u64 agg/distinct/set agg/distinct/tiered_fused agg/distinct/key agg/group/ext agg/datum agg/fsum
AUTOSTUB += agg/distinct/u64 agg/distinct/set agg/distinct/tiered_fused agg/distinct/key agg/datum agg/fsum
XFLAGS_agg/distinct/u64          = -Wno-unused-function
XFLAGS_agg/distinct/set          = -Wno-unused-function
XFLAGS_agg/distinct/tiered_fused = -Wno-unused-function
LIB_agg/distinct/tiered_fused    = agg/distinct/u64.c
LIB_agg/distinct/key             = agg/distinct/pg.c

TESTS    += agg/star/exec agg/ht/rec agg/group/fast agg/dictseen agg/par/scan
AUTOSTUB += agg/star/exec agg/ht/rec agg/group/fast agg/dictseen agg/par/scan
LIB_agg/star/exec = agg/star/exec.c agg/star/probe.c agg/star/dense.c agg/star/push.c agg/distinct/pg.c agg/star/lazy.c
LIB_agg/dictseen  = agg/kern/hash.c
FX_agg/par/scan   = $(HOST)

TESTS    += agg/ht/core agg/ht/dist agg/ht/spill agg/ht/twolevel agg/order/bsort agg/osa/tdigest
AUTOSTUB += agg/ht/core agg/ht/dist agg/ht/spill agg/ht/twolevel agg/order/bsort agg/osa/tdigest
LIB_agg/ht/core  = agg/ht/ht.c agg/ht/dist.c agg/kern/hash.c
XFLAGS_agg/ht/dist = -Wno-unused-function
LIB_agg/ht/dist  = agg/kern/hash.c
LIB_agg/ht/spill = agg/ht/spill.c agg/ht/rec.c agg/ht/ht.c agg/ht/dist.c agg/kern/hash.c agg/order/bsort.c agg/order/bsort_merge.c
LIB_agg/ht/twolevel = agg/ht/twolevel.c $(LIB_agg/ht/spill)
LIB_agg/order/bsort = $(POOL_LIB) agg/order/bsort.c agg/order/bsort_merge.c
FX_agg/order/bsort  = $(HOST)
LIB_agg/osa/tdigest = agg/osa/tdigest.c

TESTS += core/par/group
LIB_core/par/group = $(POOL_LIB) $(GROUP_LIB)
FX_core/par/group  = $(HOST)
LIB_agg/par/group  = $(POOL_LIB) agg/par/group_key.c core/nan_fold.c agg/group/cmp.c agg/kern/hash.c
FX_agg/par/group   = $(HOST)
LIB_agg/par/run    = $(POOL_LIB) agg/par/run_group.c agg/par/run_distinct.c agg/par/run_rows.c agg/par/group.c agg/par/group_key.c core/nan_fold.c agg/group/cmp.c agg/par/distinct.c agg/par/distinct_p2.c agg/par/keytab.c agg/distinct/u64.c agg/kern/hash.c agg/par/qual.c agg/par/derive.c agg/expr/str.c agg/par/rows.c agg/group/dist.c agg/group/rec.c agg/text_qual.c agg/topn/rows.c agg/vexpr.c col/f2/pin_win.c
FX_agg/par/run     = $(HOST)
LIB_agg/par/dist   = agg/kern/hash.c agg/distinct/u64.c agg/group/dist.c agg/group/spill.c agg/distinct/key.c agg/datum.c agg/group/fast.c agg/ht/generic.c
LIB_agg/par/rows_dsm_pin = $(POOL_LIB) agg/par/gsink.c agg/par/tseries_run.c
FX_agg/par/rows_dsm_pin  = $(HOST)

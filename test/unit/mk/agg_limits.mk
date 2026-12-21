# The limits of the operators of src/agg at one allocation: a hash join row, a parallel record of a set of no keys, spill/sink/OSA limits.
TESTS    += agg/join/grace agg/par/group_fold agg/spill agg/par/sink_limit agg/osa/ship agg/ht/spill_limit agg/two/hash agg/distinct_ht_two agg/scope/fold_weight agg/cost/card_mem agg/plan/part_sig
AUTOSTUB += agg/join/grace agg/par/group_fold agg/par/sink_limit agg/osa/ship agg/ht/spill_limit agg/two/hash agg/distinct_ht_two agg/scope/fold_weight agg/cost/card_mem agg/plan/part_sig
XFLAGS_agg/join/grace     = -Wno-unused-function
XFLAGS_agg/par/group_fold = -Wno-unused-function
XFLAGS_agg/two/hash       = -Wno-unused-function
XFLAGS_agg/distinct_ht_two = -Wno-unused-function
XFLAGS_agg/par/sink_limit = -Wno-unused-function
XFLAGS_agg/osa/ship       = -Wno-unused-function
XFLAGS_agg/ht/spill_limit = -Wno-unused-function
XFLAGS_agg/scope/fold_weight = -Wno-unused-function
XFLAGS_agg/cost/card_mem  = -Wno-unused-function
XFLAGS_agg/plan/part_sig  = -Wno-unused-function
LIB_agg/cost/card_mem     = agg/qual/jsonb.c col/f2/mstats.c core/store/ops.c agg/cost/card_est.c agg/cost/key_share.c
LIB_agg/plan/part_sig     = col/schema.c agg/node_hash.c
LIB_agg/join/grace        = agg/spill.c agg/gj_bits.c
LIB_agg/osa/ship          = agg/osa/mode.c
LIB_agg/par/group_fold    = agg/par/dist.c agg/group/ext.c agg/group/sets.c agg/group/spill.c agg/ht/ht.c agg/kern/hash.c \
                            agg/datum.c agg/dictseen.c agg/distinct/distinct.c agg/distinct/u64.c agg/gen/gen.c agg/gen/par.c \
                            agg/group/compact.c agg/group/dist.c agg/group/dist_tiered.c agg/group/fast.c \
                            agg/group/out.c agg/group/rec.c agg/group/summary.c agg/ht/dist.c agg/ht/spill.c agg/ht/twolevel.c agg/par/scan.c
LIB_agg/spill             = agg/spill.c
LIB_agg/scope/fold_weight = agg/group/filter.c
LIB_agg/par/sink_limit    = agg/ht/ht.c agg/ht/rec.c agg/kern/hash.c
LIB_agg/ht/spill_limit    = agg/ht/rec.c agg/ht/ht.c agg/kern/hash.c
LIB_agg/distinct_ht_two   = agg/ht/ht.c agg/ht/dist.c agg/kern/hash.c agg/distinct/fused.c agg/distinct/u64.c agg/spill.c

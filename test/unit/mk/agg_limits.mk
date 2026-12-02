# The limits of the operators of src/agg at one allocation: a hash join row, a parallel record of a set of no keys, spill/sink/OSA limits.
TESTS    += agg/join/grace agg/par/group_fold agg/spill agg/par/sink_limit agg/osa/ship agg/ht/spill_limit agg/two/hash agg/distinct_ht_two
AUTOSTUB += agg/join/grace agg/par/group_fold agg/par/sink_limit agg/osa/ship agg/ht/spill_limit agg/two/hash agg/distinct_ht_two
XFLAGS_agg/join/grace     = -Wno-unused-function
XFLAGS_agg/par/group_fold = -Wno-unused-function
XFLAGS_agg/two/hash       = -Wno-unused-function
XFLAGS_agg/distinct_ht_two = -Wno-unused-function
XFLAGS_agg/par/sink_limit = -Wno-unused-function
XFLAGS_agg/osa/ship       = -Wno-unused-function
XFLAGS_agg/ht/spill_limit = -Wno-unused-function
LIB_agg/par/group_fold    = agg/par/dist.c agg/group/ext.c agg/group/sets.c agg/ht/ht.c agg/kern/hash.c
LIB_agg/spill             = agg/spill.c
LIB_agg/par/sink_limit    = agg/ht/ht.c agg/ht/rec.c agg/kern/hash.c
LIB_agg/ht/spill_limit    = agg/ht/rec.c agg/ht/ht.c agg/kern/hash.c
LIB_agg/distinct_ht_two   = agg/ht/ht.c agg/kern/hash.c agg/distinct/fused.c agg/distinct/u64.c agg/spill.c

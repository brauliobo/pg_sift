# The cases of runner.c (CASES) and the sources of src/ they run (TARGETS): both are compiled with the coverage instrumentation.
CASES   = cases/cache_eviction.c cases/card.c cases/cube.c cases/fact_slots.c cases/inset.c cases/months.c cases/pack.c cases/plan.c cases/qset.c cases/regex.c cases/stream.c cases/topn.c cases/negative.c
TARGETS = $(SRC)/core/cache_lru.c $(SRC)/core/cache_slot.c $(SRC)/agg/topn/tourn.c $(SRC)/agg/inset/filter.c $(SRC)/col/f2/cube/cube.c $(SRC)/col/f2/cube/dim.c $(SRC)/col/f2/compact/plan.c $(SRC)/agg/cost/card_est.c $(SRC)/agg/stream_exec.c
PREAGG_SRCS = v2.c v2_add.c v2_read.c v2_stage.c engine.c distinct.c delta.c v2_soa.c v2_soa_pack.c v2_soa_codec.c v2_soa_float.c v2_soa_prune.c v2_soa_fact.c sketch.c
TARGETS += $(addprefix $(SRC)/col/f2/preagg/,$(PREAGG_SRCS)) $(SRC)/col/codec/kern.c $(SRC)/col/f1/kern/kern.c $(SRC)/bm25/bitmap/scalar.c $(SRC)/agg/kern/kern.c $(SRC)/col/compress.c $(SRC)/col/hll.c $(SRC)/col/kll.c
$(addprefix $(OUT)/src/col/f2/preagg/,$(PREAGG_SRCS:.c=.o)): CFLAGS += -Dpalloc=fact_palloc -Dpalloc0=fact_palloc0 -Dpalloc_mul=fact_palloc_mul -Dpalloc0_mul=fact_palloc0_mul -Drepalloc=fact_repalloc -Dpfree=fact_pfree -DMemoryContextAlloc=fact_mcxt_alloc -DMemoryContextAllocZero=fact_mcxt_alloc0
# the host layer of the SQLite and MariaDB ports: its own host.h, not the one of the extension
HOSTSRC = $(SRC)/../sqlite/host/regex.c $(SRC)/../sqlite/host/regex_parse.c $(SRC)/../sqlite/host/regex_exec.c
TARGETS += $(SRC)/col/f2/cube/dset_filter.c $(SRC)/core/f2/col_delta/col_delta.c $(SRC)/core/f2/col_delta/batch_enc.c
TARGETS += $(addprefix $(SRC)/col/f2/compact/,epoch.c tiered.c ranges.c plan_due.c)
TARGETS += $(SRC)/col/f2/scan/scan.c $(SRC)/col/f2/prune.c $(SRC)/core/f2/manifest/manifest.c
FAST_CASES = locate delta compact pinned tracked snapshot bucket
CASES += $(addprefix cases/,$(addsuffix .c,$(FAST_CASES)))
$(addprefix $(OUT)/cases/,$(addsuffix .o,$(filter-out compact,$(FAST_CASES)))): CFLAGS += -DSIFT_TESTING

# The cases of runner.c (CASES) and the sources of src/ they run (TARGETS): both are compiled with the coverage instrumentation.
CASES   = cases/cache_eviction.c cases/card.c cases/cube.c cases/inset.c cases/months.c cases/pack.c cases/plan.c cases/qset.c cases/regex.c cases/stream.c cases/topn.c cases/negative.c
TARGETS = $(SRC)/core/cache_lru.c $(SRC)/core/cache_slot.c $(SRC)/agg/topn/tourn.c $(SRC)/agg/inset/filter.c $(SRC)/col/f2/cube/cube.c $(SRC)/col/f2/cube/dim.c $(SRC)/col/f2/compact/plan.c $(SRC)/agg/cost/card_est.c $(SRC)/agg/stream_exec.c
# the host layer of the SQLite and MariaDB ports: its own host.h, not the one of the extension
HOSTSRC = $(SRC)/../sqlite/host/regex.c $(SRC)/../sqlite/host/regex_parse.c $(SRC)/../sqlite/host/regex_exec.c
TARGETS += $(SRC)/col/f2/cube/dset_filter.c $(SRC)/core/f2/col_delta/col_delta.c $(SRC)/core/f2/col_delta/batch_enc.c
TARGETS += $(addprefix $(SRC)/col/f2/compact/,epoch.c tiered.c ranges.c)
TARGETS += $(SRC)/col/f2/scan/scan.c $(SRC)/col/f2/prune.c $(SRC)/core/f2/manifest/manifest.c
FAST_CASES = locate delta compact pinned tracked snapshot bucket
CASES += $(addprefix cases/,$(addsuffix .c,$(FAST_CASES)))
$(addprefix $(OUT)/cases/,$(addsuffix .o,$(filter-out compact,$(FAST_CASES)))): CFLAGS += -DSIFT_TESTING

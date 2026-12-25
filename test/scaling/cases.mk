# The cases of runner.c (CASES) and the sources of src/ they run (TARGETS): both are compiled with the coverage instrumentation.
CASES = cases/cache_eviction.c cases/card.c cases/cube.c cases/fact_slots.c cases/inset.c cases/months.c cases/pack.c cases/plan.c cases/regex.c cases/stream.c cases/topn.c cases/negative.c
TARGETS = $(addprefix $(SRC)/col/f2/preagg/,v2.c delta.c pg_engine_bridge.c pg_bridge.c) $(SRC)/col/f2/f2d_pg_hooks.c $(SRC)/col/f2/scan/scan.c $(SRC)/core/f2/manifest/manifest.c
TARGETS += $(SRC)/host_pg/plan_bridge.c $(SRC)/col/f2/compact/pg_bridge.c $(SRC)/col/f2/f2d_w4b_pg.c $(SRC)/host_pg/f2_cube_pg_leaf.c $(SRC)/agg/exec/aex_shells.c $(SRC)/host_pg/agg_exec_pg_core_b.c
# the host layer of the SQLite and MariaDB ports: its own host.h, not the one of the extension
HOSTSRC = $(SRC)/../sqlite/host/regex.c $(SRC)/../sqlite/host/regex_parse.c $(SRC)/../sqlite/host/regex_exec.c
$(OUT)/src/col/f2/preagg/pg_engine_bridge.o $(OUT)/cases/fact_slots.o: CFLAGS += -DSIFT_TESTING
FAST_CASES = locate delta compact snapshot
CASES += $(addprefix cases/,$(addsuffix .c,$(FAST_CASES)))
$(addprefix $(OUT)/cases/,$(addsuffix .o,$(filter-out compact,$(FAST_CASES)))): CFLAGS += -DSIFT_TESTING

# The cases of runner.c (CASES), compiled with the coverage instrumentation as the Rust crates and HOSTSRC they run are.
CASES = cases/cache_eviction.c cases/card.c cases/cube.c cases/fact_slots.c cases/inset.c cases/months.c cases/pack.c cases/plan.c cases/regex.c cases/stream.c cases/topn.c cases/negative.c
# the host layer of the SQLite and MariaDB ports: its own host.h, not the one of the extension
HOSTSRC = $(SRC)/../sqlite/host/regex.c $(SRC)/../sqlite/host/regex_parse.c $(SRC)/../sqlite/host/regex_exec.c
$(OUT)/cases/fact_slots.o: CFLAGS += -DSIFT_TESTING
FAST_CASES = locate delta compact snapshot
CASES += $(addprefix cases/,$(addsuffix .c,$(FAST_CASES)))
$(addprefix $(OUT)/cases/,$(addsuffix .o,$(filter-out compact,$(FAST_CASES)))): CFLAGS += -DSIFT_TESTING

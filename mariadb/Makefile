# sift for MariaDB: the portable core of pg_sift (the files of src/portable.list, compiled unmodified) against the host in
# host/, as one UDF library.
#   nice make -j4          builds $(OUT)/libsift_udf.so (the MariaDB plugin), $(OUT)/sift_cli (the engine without a server)
#                          and $(OUT)/mdbq, $(OUT)/stress (the statement runner and the client threads of the tests)
# Needs the MariaDB server headers (MDB_INC: found with mariadb_config / mysql_config, else /usr/include/mysql/server) and
# nothing else: the host vocabulary is the C library (host/host.h includes the one of sqlite/host). CMakeLists.txt builds the
# same library.
ROOT    := $(abspath ..)
SRC     := $(ROOT)/src
include $(SRC)/areas.mk
SQHOST  := $(ROOT)/sqlite/host
HERE    := $(abspath .)
OUT     ?= /tmp/sift-mariadb-build
SIFT_SRCDIR := $(ROOT)
SIFT_OUT := $(abspath $(OUT))
SIFT_RUST_HOST_FEATURE := host-embed
include $(ROOT)/scripts/build/rust.mk
.DEFAULT_GOAL := all
MDB_INC ?= $(shell for c in mariadb_config mysql_config; do d=$$($$c --variable=pkgincludedir 2>/dev/null) && [ -f "$$d/server/mysql_version.h" ] && echo "$$d/server" && exit; done; echo /usr/include/mysql/server)
MDB_CLI ?= $(patsubst %/server,%,$(MDB_INC))
# The release version: the repository tag without the "v" (scripts/package/mariadb.sh checks that VERSION matches the tag)
SIFT_VERSION ?= $(shell cat $(HERE)/VERSION)
MDB_VER := $(shell sed -n 's/^\#define MYSQL_SERVER_VERSION[[:space:]]*"\(.*\)"/\1/p' $(MDB_INC)/mysql_version.h)
CC      ?= gcc
include $(ROOT)/scripts/build/ccache.mk
override CC := $(SIFT_CCACHE_CC)$(CC)

CFLAGS  = -O2 -g $(SIFT_PREFIX_MAP) -std=gnu11 -fPIC -ffp-contract=off -fwrapv -fno-strict-aliasing -D_GNU_SOURCE -MMD -MP -MQ $@ -Wall -Werror \
          -Wno-declaration-after-statement -Wno-unused-function -Wno-misleading-indentation $(SIFT_BASE_ISA) $(SIFT_FMV_CPPFLAGS) \
          -fvisibility=hidden -DSIFT_HOST_MARIADB -I$(HERE)/host -I$(HERE) $(SIFT_INC) -DSIFT_MDB_SERVER_VERSION='"$(MDB_VER)"' \
          -DSIFT_MDB_RELEASE='"$(SIFT_VERSION)"'
LIBS    = -lm -lpthread -ldl
# what the UDFs take from the server process (isa-check: nothing else may stay undefined)
SERVER_SYMBOLS = my_printf_error mysql_real_data_home sql_service_handler

# the portable core, one list for every host and for scripts/check/portable.sh
PORTABLE := $(basename $(filter %.c,$(shell grep -v '^[\#]' $(SRC)/portable.list)))
HOSTC    := $(addprefix sqhost/,host container mb spool regex regex_parse regex_exec stubs rs_host bm25_host core_util_host)
OWN      := store stubs rs_store
GLUE     := engine docs persist delta query feed merge cfg_check
UDFOBJS  := $(addprefix $(OUT)/,udf.o udf_host.o udf_query.o udf_drain.o)
OBJS     := $(addprefix $(OUT)/,$(addsuffix .o,$(PORTABLE) $(HOSTC) $(OWN) $(GLUE)))

all: $(OUT)/sift_cli $(OUT)/libsift_udf.so $(OUT)/mdbq $(OUT)/stress

PORTOBJS := $(addprefix $(OUT)/,$(addsuffix .o,$(PORTABLE)))
$(PORTOBJS): $(OUT)/%.o: $(SRC)/%.c | $(OUT)
	@mkdir -p $(@D)
	$(CC) $(CFLAGS) -c -o $@ $<

$(OUT)/%.o: $(HERE)/host/%.c | $(OUT)
	$(CC) $(CFLAGS) -c -o $@ $<

# the memory, error and string vocabulary of the SQLite host, its regular expression engine and its stubs, as they are
$(OUT)/sqhost/rs_host.o: $(SQHOST)/rs_host.c | $(OUT)
	@mkdir -p $(@D)
	$(CC) $(CFLAGS) -DSIFT_RS_EXTERNAL_STORE -c -o $@ $<

$(OUT)/sqhost/%.o: $(SQHOST)/%.c | $(OUT)
	@mkdir -p $(@D)
	$(CC) $(CFLAGS) -c -o $@ $<

$(OUT)/%.o: $(HERE)/%.c $(HERE)/ix.h $(HERE)/engine.h | $(OUT)
	$(CC) $(CFLAGS) -c -o $@ $<

$(OUT):
	mkdir -p $@

$(OUT)/sift_cli: $(OUT)/cli.o $(OBJS) $(SIFT_RS_LIB)
	$(CC) -o $@ $(OUT)/cli.o $(OBJS) $(SIFT_RS_LIB) $(SIFT_RS_LINK_FLAGS) $(LIBS)

# the UDFs include MariaDB headers and nothing of the engine; the engine is linked in with its symbols hidden
$(UDFOBJS): $(OUT)/%.o: $(HERE)/%.c $(HERE)/engine.h | $(OUT)
	$(CC) -O2 -g $(SIFT_PREFIX_MAP) -fPIC -fvisibility=hidden -Wall -Werror -MMD -MP -MQ $@ -I$(MDB_INC) -I$(MDB_INC)/private -c -o $@ $<

$(OUT)/libsift_udf.so: $(UDFOBJS) $(OBJS) $(SIFT_RS_LIB)
	$(CC) -shared -o $@ $(UDFOBJS) $(OBJS) $(SIFT_RS_LIB) $(SIFT_RS_LINK_FLAGS) $(LIBS) -Wl,--exclude-libs,ALL -Wl,-Bsymbolic

# the statement runner of the tests and the benchmark (libmariadb client)
$(OUT)/mdbq: $(HERE)/bench/mdbq.c | $(OUT)
	$(CC) -O2 -Wall -Werror -I$(MDB_CLI) -o $@ $< -lmariadb

# the client threads of tests/stress.sh
$(OUT)/stress: $(HERE)/tests/stress.c | $(OUT)
	$(CC) -O2 -Wall -Werror -pthread -I$(MDB_CLI) -o $@ $< -lmariadb

# the check of an index definition (cfg_check.c) against injection payloads and the forms sift_attach writes: no server
$(OUT)/cfg_check_test: $(HERE)/tests/cfg_check.c $(HERE)/cfg_check.c $(HERE)/cfg_check.h | $(OUT)
	$(CC) -O2 -g -Wall -Wextra -Werror -D_GNU_SOURCE -I$(HERE) -o $@ $< $(HERE)/cfg_check.c

cfg-check-test: $(OUT)/cfg_check_test
	$(OUT)/cfg_check_test

mdb-inc:
	@echo $(MDB_INC)

# The fallback path must run on any x86-64: outside the AVX2 and AVX-512 objects there is no POPCNT or 256/512-bit instruction, and
# nothing links libgcc's __popcountdi2 (a distribution may build it with POPCNT). Release builds run this (scripts/package/mariadb.sh).
isa-check: $(OUT)/libsift_udf.so
	@HOST_SYMBOLS="$(SERVER_SYMBOLS)" sh ../scripts/build/port-isa.sh $(OUT)/libsift_udf.so $$(find $(OUT) -path $(OUT)/cargo -prune -o -name '*.o' -print)

.PHONY: FORCE all mdb-inc isa-check cfg-check-test
FORCE:

-include $(wildcard $(OUT)/*.d $(OUT)/*/*.d $(OUT)/*/*/*.d $(OUT)/*/*/*/*.d)

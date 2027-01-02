# sift for MariaDB: the plugin is the crate rust/crates/sift-mariadb.
#   nice make -j4          builds $(OUT)/libsift_udf.so (the MariaDB plugin), $(OUT)/sift_cli (the indexes without a server)
#                          and $(OUT)/mdbq, $(OUT)/stress (the statement runner and the client threads of the tests)
# Needs the MariaDB server headers (MDB_INC: found with mariadb_config / mysql_config, else /usr/include/mysql/server), cargo.
# CMakeLists.txt builds the same library.
ROOT    := $(abspath ..)
SIFT_ROOT := $(ROOT)
include $(ROOT)/scripts/build/flags.mk
HERE    := $(abspath .)
OUT     ?= /tmp/sift-mariadb-build
SIFT_SRCDIR := $(ROOT)
SIFT_OUT := $(abspath $(OUT))
SIFT_RUST_HOST_FEATURE := plugin
SIFT_RUST_CRATE := sift-mariadb
SIFT_RUST_ARCHIVE := libsift_udf.a
include $(ROOT)/scripts/build/rust.mk
.DEFAULT_GOAL := all
MDB_INC ?= $(shell for c in mariadb_config mysql_config; do d=$$($$c --variable=pkgincludedir 2>/dev/null) && [ -f "$$d/server/mysql_version.h" ] && echo "$$d/server" && exit; done; echo /usr/include/mysql/server)
# The release version: the repository tag without the "v" (scripts/package/mariadb.sh checks that VERSION matches the tag)
SIFT_VERSION ?= $(shell cat $(HERE)/VERSION)
MDB_VER := $(shell sed -n 's/^\#define MYSQL_SERVER_VERSION[[:space:]]*"\(.*\)"/\1/p' $(MDB_INC)/mysql_version.h)
# the crate reads both when it is compiled
export SIFT_MDB_SERVER_VERSION := $(MDB_VER)
export SIFT_MDB_RELEASE := $(SIFT_VERSION)
CC      ?= gcc
include $(ROOT)/scripts/build/ccache.mk
override CC := $(SIFT_CCACHE_CC)$(CC)

LIBS    = -lm -lpthread -ldl
# what the UDFs take from the server process (isa-check: nothing else may stay undefined)
SERVER_SYMBOLS = my_printf_error mysql_real_data_home sql_service_handler

# the functions of sql/functions.sql with their companions: what the library exports
FUNCTIONS := $(shell sed -n 's/^CREATE OR REPLACE FUNCTION \([a-z_]*\) .*/\1/p' $(HERE)/sql/functions.sql)
AGGREGATES := $(shell sed -n 's/^CREATE OR REPLACE AGGREGATE FUNCTION \([a-z_]*\) .*/\1/p' $(HERE)/sql/functions.sql)
EXPORTS  := $(foreach f,$(FUNCTIONS) $(AGGREGATES),$(f) $(f)_init $(f)_deinit) $(foreach f,$(AGGREGATES),$(f)_clear $(f)_add)

all: $(OUT)/libsift_udf.so $(OUT)/sift_cli $(OUT)/mdbq $(OUT)/stress

$(OUT):
	mkdir -p $@

# the declarations of the crate are those of the headers this library is built for
$(OUT)/abi.ok: $(HERE)/server_abi.c $(MDB_INC)/mysql_version.h | $(OUT)
	$(CC) -fsyntax-only -w -I$(MDB_INC) -I$(MDB_INC)/private $<
	@touch $@

$(OUT)/exports.map: $(HERE)/sql/functions.sql | $(OUT)
	@echo '{ global: $(EXPORTS:=;) local: *; };' >$@

$(OUT)/libsift_udf.so: $(SIFT_RS_LIB) $(OUT)/abi.ok $(OUT)/exports.map
	$(CC) -shared -o $@ $(EXPORTS:%=-Wl,-u,%) $(SIFT_RS_LIB) $(SIFT_RS_RUNTIME_FLAGS) $(LIBS) -Wl,--version-script,$(OUT)/exports.map -Wl,-Bsymbolic -Wl,--gc-sections

# the indexes without a server: what only the plugin asks of a server is never called
$(OUT)/sift_cli: $(SIFT_RS_LIB)
	$(CC) -no-pie -o $@ $(SIFT_RS_LIB) $(SIFT_RS_RUNTIME_FLAGS) $(LIBS) -Wl,--gc-sections $(SERVER_SYMBOLS:%=-Wl,--defsym,%=0)

# the statement runner and the client threads of the tests (safe Rust, no libmariadb)
$(OUT)/mdbq $(OUT)/stress: $(SIFT_RS_LIB) | $(OUT)
	@mkdir -p $(SIFT_CARGO_TARGET)
	CARGO_NET_OFFLINE=true CARGO_TARGET_DIR=$(SIFT_CARGO_TARGET) RUSTFLAGS="$(SIFT_RUSTFLAGS) $(RUSTFLAGS)" \
		$(CARGO) build --manifest-path $(SIFT_RUST_DIR)/Cargo.toml -p sift-mariadb --bin $(notdir $@) --locked --profile $(SIFT_CARGO_PROFILE) --no-default-features
	cp $(SIFT_CARGO_OUT)/$(notdir $@) $@

mdb-inc:
	@echo $(MDB_INC)

# The fallback path must run on any x86-64: outside the AVX2 and AVX-512 objects there is no POPCNT or 256/512-bit instruction, and
# nothing links libgcc's __popcountdi2 (a distribution may build it with POPCNT). Release builds run this (scripts/package/mariadb.sh).
isa-check: $(OUT)/libsift_udf.so
	@HOST_SYMBOLS="$(SERVER_SYMBOLS)" sh ../scripts/build/port-isa.sh $(OUT)/libsift_udf.so $$(find $(OUT) -path $(OUT)/cargo -prune -o -name '*.o' -print)

.PHONY: FORCE all mdb-inc isa-check
FORCE:

-include $(wildcard $(OUT)/*.d $(OUT)/*/*.d $(OUT)/*/*/*.d $(OUT)/*/*/*/*.d)

# scripts/build/ccache.mk - the compiler cache of the PostgreSQL, SQLite and MariaDB hosts; the includer sets SIFT_SRCDIR and prefixes CC with $(SIFT_CCACHE_CC).
# SIFT_CCACHE=auto (default): compile through ccache when it is installed; SIFT_CCACHE=0 runs the compiler itself. The checkout is always mapped to a fixed prefix,
# so that worktrees share cache entries and neither the debug info nor __FILE__ tells them apart or holds the path of the machine that built the library.
SIFT_CCACHE ?= auto
SIFT_USE_CCACHE := $(and $(filter-out 0,$(SIFT_CCACHE)),$(shell command -v ccache 2>/dev/null))
ifneq ($(SIFT_USE_CCACHE),)
ifeq ($(CCACHE_DIR),)
$(foreach kv,$(shell bash "$(dir $(lastword $(MAKEFILE_LIST)))ccache-env.sh" --make-env),$(eval export $(kv)))
endif
export CCACHE_BASEDIR ?= $(abspath $(SIFT_SRCDIR))
export CCACHE_NOHASHDIR ?= 1
export CCACHE_SLOPPINESS ?= time_macros,include_file_mtime,file_stat_matches
endif
SIFT_PREFIX_MAP = -ffile-prefix-map=$(abspath $(SIFT_SRCDIR))=.
SIFT_CCACHE_CC = $(if $(SIFT_USE_CCACHE),$(if $(findstring ccache,$(CC)),,ccache ))

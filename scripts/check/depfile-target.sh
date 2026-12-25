#!/usr/bin/env bash
# The .d of an object names the object as make names it, else a header edit does not rebuild it and the library mixes two layouts of a struct. An object of
# SIFT_BUILD_DIR (Makefile) and one of test/unit are compiled on a ccache miss into a temporary directory, under CCACHE_BASEDIR (/): the case where ccache writes
# the paths it makes relative. Without ccache the compiler alone writes the .d.
# Both run their own object rule against a stand-in pg_config and PGXS that compile src/core/spool.c for the SQLite host, so the check needs no PostgreSQL headers.
#
#   scripts/check/depfile-target.sh
set -euo pipefail
cd "$(dirname "$0")/../.."
d=$(mktemp -d) && trap 'rm -rf "$d"' EXIT
export CCACHE_DIR=$d/cache CCACHE_BASEDIR=/ PATH=$d/bin:$PATH

mkdir "$d/bin"
cat >"$d/bin/pg_config" <<STUB
#!/bin/sh
case "\$1" in
--version) echo 'PostgreSQL 18.0' ;;
--pgxs) echo '$d/pgxs.mk' ;;
--cppflags) echo '-D_GNU_SOURCE -DSIFT_HOST_SQLITE -I$PWD/sqlite/host -I$PWD/sqlite' ;;
--includedir-server|--pkglibdir|--libdir) echo '$d' ;;
esac
STUB
chmod +x "$d/bin/pg_config"
cat >"$d/pgxs.mk" <<'PGXS'
override CPPFLAGS := $(PG_CPPFLAGS) $(shell $(PG_CONFIG) --cppflags)
override CFLAGS   := $(PG_CFLAGS)
PGXS

check() {
	local named; named=$(sed -n '1s/:.*//p' "${1%.o}.d")
	[[ $named == "$1" ]] && return
	echo "depfile-target: FAIL: ${1%.o}.d names '$named', make reads '$1': name the target of the object rule with -MQ \$@" >&2
	exit 1
}

make -s USE_PGXS=1 PG_CONFIG="$d/bin/pg_config" SIFT_NO_LZ4=1 SIFT_NO_ZSTD=1 SIFT_BUILD_DIR="$d/lib" "$d/lib/src/host_pg/core_util_pg.o"
check "$d/lib/src/host_pg/core_util_pg.o"
make -s -C test/unit PG_CONFIG="$d/bin/pg_config" OUT="$d/unit" "$d/unit/plain/lib/host_pg/core_util_pg.o"
check "$d/unit/plain/lib/host_pg/core_util_pg.o"
echo "depfile-target: ok"

#!/bin/sh
# Builds pg_sift on the musl libc and proves it loads there. Runs as root inside postgres:<major>-alpine with the repository at /src (read only):
# musl has no GNU IFUNC, so a library with an IFUNC symbol or an IRELATIVE relocation fails at dlopen (scripts/check/no-ifunc.sh); then the
# library is installed in the image's server and packaging/smoke.sql runs on it (the FMV dispatch of src/core keeps the target_clones, which are IFUNCs, off musl).
#
#   docker run --rm -v "$PWD:/src:ro" postgres:18-alpine sh /src/scripts/build/musl.sh
set -eu
DLSUFFIX=.so

apk add --no-cache build-base cargo lz4-dev zstd-dev icu-dev ccache bash su-exec python3 coreutils >/dev/null
data=$(mktemp -d)
cleanup() {
	su-exec postgres pg_ctl -D "$data" -m fast stop >/dev/null 2>&1 || true
	rm -rf "$data"
	[ -z "${CACHE_OWNER:-}" ] || chown -R "$CACHE_OWNER" "$CCACHE_DIR"
}
trap cleanup EXIT
cp -r /src /build && cd /build
ver=$(sed -n "s/^default_version *= *'\(.*\)'/\1/p" pg_sift.control)
export CCACHE_BASEDIR=$PWD CCACHE_NOHASHDIR=1 CCACHE_MAXSIZE=${CCACHE_MAXSIZE:-500M} SIFT_FAST_DEBUG=1
nice make -j4 USE_PGXS=1
scripts/check/no-ifunc.sh "pg_sift$DLSUFFIX"
make USE_PGXS=1 install
ccache -c >/dev/null || true
ccache -s

chown postgres "$data"
su-exec postgres initdb -D "$data" >/dev/null
su-exec postgres pg_ctl -D "$data" -o "-p ${SIFT_PORT:-5432} -c listen_addresses=''" -w start >/dev/null
su-exec postgres psql -X -q -p "${SIFT_PORT:-5432}" -v ON_ERROR_STOP=1 -v from="$ver" -v to="$ver" -d postgres -f packaging/smoke.sql
echo "musl-check: ok, pg_sift $ver loads and passes packaging/smoke.sql on $(. /etc/os-release && echo "$PRETTY_NAME") (musl)"

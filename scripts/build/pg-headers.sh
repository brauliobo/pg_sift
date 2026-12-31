#!/usr/bin/env bash
# The server headers of the first release of a PostgreSQL major, which scripts/build/pg-bindings.py reads: what they declare holds in every later minor release.
#
#   scripts/build/pg-headers.sh 17|18|19     makes them when missing and prints the directory on stdout
#
# The C standard is fixed: with that of a newer compiler 17 would declare its own bool.
# Directory: $SIFT_PG_CACHE (default ${XDG_CACHE_HOME:-~/.cache}/sift/pg)/<major>.0-headers. Needs: curl, bzip2, a C compiler, make, perl.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail
declare -A SHA256=(
	[17]=7e276131c0fdd6b62588dbad9b3bb24b8c3498d5009328dba59af16e819109de
	[18]=0d5b903b1e5fe361bca7aa9507519933773eb34266b1357c4e7780fdee6d6078
	[19]=a89fd70efbad6a08c7dbed8d4872e3af30170d9e5ca9dc7906523be95b4e692d
)
V=$1.0 SUM=${SHA256[$1]} HERE=$(cd "$(dirname "$0")" && pwd)
OUT=${SIFT_PG_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/sift/pg}/$V-headers
if [[ ! -d $OUT ]]; then
	WORK=$(mktemp -d "${SIFT_TMP:-/tmp}/sift-pg-headers-XXXXXX")
	trap 'rm -rf "$WORK"' EXIT
	{
		cd "$WORK"
		curl -fsSL --retry 5 -o source.tar.bz2 "https://ftp.postgresql.org/pub/source/v$V/postgresql-$V.tar.bz2"
		echo "$SUM  source.tar.bz2" | "$HERE/sha256.sh" -c --quiet
		tar -xjf source.tar.bz2 --strip-components=1
		./configure CC="${CC:-cc} -std=gnu17" --prefix="$WORK/prefix" --without-icu --without-readline --without-zlib >configure.log || { tail -n 20 configure.log; exit 1; }
		make -s -C src/backend generated-headers
		make -s -C src/include install includedir_server="$WORK/headers"
		mkdir -p "$(dirname "$OUT")"
		mv "$WORK/headers" "$OUT"
	} >&2
fi
echo "$OUT"

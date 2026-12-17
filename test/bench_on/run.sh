#!/bin/bash
# test/bench_on/run.sh: the standalone harnesses of the header-only structures, built with ASan and UBSan and run: u64set (core/u64set.h), touched_rows (table/f2/lock/touched.c) and f1_keyidx (table/f1/keyidx.h)
set -euo pipefail
cd "$(dirname "$0")/../.."
inc=$(pg_config --includedir-server)
mode=${1:-}
case $mode in
	--build) out=$2; mkdir -p "$out" ;;
	--run) out=$2 ;;
	'') out=$(mktemp -d); trap 'rm -rf "$out"' EXIT ;;
	*) echo 'usage: run.sh [--build DIR | --run DIR]' >&2; exit 2 ;;
esac
for b in u64set touched_rows f1_keyidx; do
	if [[ $mode != --run ]]; then
		gcc -std=gnu17 -O1 -g -Wall -Wextra -Werror -Wno-unused-parameter -fsanitize=address,undefined -fno-sanitize-recover=undefined -D_GNU_SOURCE \
			-I. -Isrc -I"$inc" -o "$out/$b" "test/bench_on/$b.c" test/bench_on/host.c
	fi
	if [[ $mode != --build ]]; then ASAN_OPTIONS=detect_leaks=0 "$out/$b"; fi
done

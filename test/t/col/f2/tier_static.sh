#!/usr/bin/env bash
# What the tiering code of the host must not do, read from the sources: no part opened by the block of its header where it may be in object storage, no PostgreSQL allocation inside a libcurl
# callback (an error raised there would jump out of libcurl), and the library name of the platform that is not Linux.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 3
SCOPE_SRC=${SIFT_REPO:?}/rust/crates/sift-pg-f2-scope-maint/src/scope/store
TIER_SRC=${SIFT_REPO:?}/rust/crates/sift-pg-f2-storage-maint/src/storage/tier
overlay=$(find "$SCOPE_SRC/over" -name '*.rs' -exec cat {} +)
write_cb=$(sed -n '/fn sift_tier_curl_write_cb(/,/^}/p' "$TIER_SRC/curl_cb.rs")
check "the scope overlay opens a part by its descriptor, which may be in object storage" \
	test "$(grep -c 'slot_part_open(\|part_open_desc(' <<<"$overlay")" -gt 0 -a "$(grep -cE '\bsift(_pg|_pg_w5a)?_part_open\(' <<<"$overlay")" == 0
check "write_cb allocates nothing from PostgreSQL" \
	test -n "$write_cb" -a "$(grep -cE 'palloc|repalloc|ereport|elog' <<<"$write_cb")" == 0
check "libcurl is looked for under its name on macOS too" grep -q 'libcurl.4.dylib' "$TIER_SRC/curl_policy.rs"

finish

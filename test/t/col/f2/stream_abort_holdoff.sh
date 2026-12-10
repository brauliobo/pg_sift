#!/usr/bin/env bash
# A failed fallback write puts the caller's InterruptHoldoffCount back on a temporary relation and on a shared-buffer relation.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
node_init holdoff 1 "autovacuum = off
sift.async_maintenance = off"
node_start holdoff || bail "start failed"
out=$(sql holdoff <<'SQL'
CREATE EXTENSION pg_sift;
CREATE FUNCTION abort_holdoff(rel regclass, holdoff int4) RETURNS text
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_part_stream_abort_holdoff';
CREATE TEMP TABLE holdoff_local (id int);
CREATE TABLE holdoff_shared (id int);
SELECT abort_holdoff('holdoff_local', 0);
SELECT abort_holdoff('holdoff_local', 1);
SELECT abort_holdoff('holdoff_shared', 0);
SELECT abort_holdoff('holdoff_shared', 4);
SQL
) || out=
check "a failed fallback write on a temporary relation restores a zero holdoff" test "$(sed -n 1p <<<"$out")" = "local 0"
check "a failed fallback write on a temporary relation restores a positive holdoff" test "$(sed -n 2p <<<"$out")" = "local 1"
check "a failed fallback write on a shared-buffer relation restores a zero holdoff" test "$(sed -n 3p <<<"$out")" = "shared 0"
check "a failed fallback write on a shared-buffer relation restores a positive holdoff" test "$(sed -n 4p <<<"$out")" = "shared 4"
finish

#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
((PG_MAJOR >= 18)) || { echo '1..0 # SKIP EXPLAIN (SIFT) needs PostgreSQL 18'; exit 0; }

plan 13

# run_case NODE OFFSET SHARED_CACHE_KB: the reused DV prefix lives in the backend cache (0 kB) or in shared memory, where
# another backend reads it while the first one keeps the area attached
run_case() {
	local node=$1 kb=$3 b decoded peer peer_out
	node_init "$node" "$2" "autovacuum = off
sift.async_maintenance = off
sift.shared_cache_kb = $kb
sift.test_create_format1 = off
sift.test_limits = 'f2_granule_rows=64'"
	node_start "$node" || bail "start failed"
	export PGHOST="$(node_sock "$node")" PGPORT="$(port "$node")" PGUSER=postgres PGDATABASE="$(node_db "$node")"

	out=$(sql "$node" <<'SQL'
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET maintenance_work_mem = '2MB';
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE links (member_id int, group_id int, PRIMARY KEY (member_id, group_id));
INSERT INTO links SELECT i, i % 2 FROM generate_series(0, 3) i;
CREATE TABLE facts (id int PRIMARY KEY, member_id int, at date, v int, attrs jsonb);
INSERT INTO facts SELECT i, (i / 16) % 4, date '2026-01-01' + i / 8, i % 81, jsonb_build_object('n', i % 7) FROM generate_series(0, 1023) i;
VACUUM (FREEZE, ANALYZE) facts, links;
CREATE INDEX facts_col ON facts USING sift_col (id, member_id, at, v, attrs)
	WITH (paths = 'attrs.n int', scope = 'group_id: member_id -> links(member_id, group_id)', key_order = 'id');

CREATE FUNCTION check_read(batch text, aggs text DEFAULT 'sum(v)') RETURNS text LANGUAGE plpgsql
SET sift.enable_agg = on SET sift.enable_col_scan = on AS $$
DECLARE
	q constant text := 'SELECT count(*), ' || aggs ||
		' FROM facts f WHERE EXISTS (SELECT 1 FROM links l WHERE l.member_id = f.member_id AND l.group_id = 1)';
	p jsonb;
	scoped jsonb[];
	plain jsonb[];
	same boolean;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, SIFT, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO p;
	EXECUTE 'SELECT ARRAY(SELECT to_jsonb(r) FROM (' || q || ') r)' INTO scoped;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	EXECUTE 'SELECT ARRAY(SELECT to_jsonb(r) FROM (' || q || ') r)' INTO plain;
	SELECT NOT EXISTS ((SELECT unnest(scoped) EXCEPT ALL SELECT unnest(plain))
		UNION ALL (SELECT unnest(plain) EXCEPT ALL SELECT unnest(scoped))) INTO same;
	RETURN concat_ws('|', batch, jsonb_path_query_first(p, '$.**."Scope Source"') #>> '{}',
		jsonb_path_query_first(p, '$.**."DV Rows Decoded"'), same,
		(SELECT first_block FROM sift.col_extents('facts_col') WHERE what = 'delvec' AND NOT pending),
		(SELECT sum(k.ndead) FROM sift._test_f2_parts('facts_col', 1, NULL) d,
			LATERAL sift._test_f2_dv('facts_col', 1, NULL, d.part_gen) k));
END $$;

DELETE FROM facts WHERE id % 16 = 0;
SELECT check_read('0');
SELECT format('DELETE FROM facts WHERE id %% 16 = %s;', i), format('SELECT check_read(%L);', i)
FROM generate_series(1, 8) i \gexec

BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT pg_current_snapshot() IS NOT NULL AS snapshot_taken \gset
\! psql -Xq -v ON_ERROR_STOP=1 -c 'DELETE FROM facts WHERE id % 16 = 9'
\if :SHELL_ERROR
\quit 1
\endif
SELECT check_read('old');
COMMIT;
SELECT check_read('fresh');
\! psql -XAtq -v ON_ERROR_STOP=1 -c "LOAD 'pg_sift'" -c "SELECT check_read('peer')" -c 'DELETE FROM facts WHERE id % 16 = 10' -c "SELECT check_read('peer_append')"
\if :SHELL_ERROR
\quit 1
\endif
SQL
) || bail "fixture failed"
	diag "$out"
	peer_out=$(grep '^peer' <<<"$out")
	out=$(grep -v '^peer' <<<"$out")
	check "$node: all reads use the stored summary and match the stock plan" \
		test "$(awk -F'|' '$2 == "Stored summary" && $4 == "t" {n++} END {print n}' <<<"$out")" = 11
	check "$node: the same DV extent accumulates exactly 64 marks per batch" awk -F'|' '
		NR == 1 { block = $5 }
		$5 != block || $6 != 64 * (NR < 10 ? NR : 10) {exit 1}
		END {if (NR != 11) exit 1}' <<<"$out"
	for b in 4 8; do
		decoded=$(awk -F'|' -v b="$b" '$1 ~ /^[1-8]$/ && $1 <= b {sum += $3} END {print sum}' <<<"$out")
		diag "$node: $b appends decoded $decoded rows"
		check "$node: $b appends decode exactly $((64 * b)) new rows" test "$decoded" = "$((64 * b))"
	done
	check "$node: the old snapshot sees no new deletions and the fresh snapshot decodes only the new batch" \
		test "$(awk -F'|' '$1 == "old" || $1 == "fresh" {print $1, $3}' <<<"$out")" = $'old 0\nfresh 64'

	((kb > 0)) && peer=0 || peer=640
	check "$node: another backend decodes $peer rows, then only the appended batch" \
		test "$(awk -F'|' '$4 == "t" {print $1, $3}' <<<"$peer_out")" = "peer $peer"$'\npeer_append 64'
	((kb > 0)) && check_evicted_prefix "$node"
}

# check_evicted_prefix NODE: a read whose best prefix lived in an evicted shared entry decodes from the next best slot in
# the backend: the deltas of a read of the path measure too, kept local while the shared cache refused them, which the
# narrower shared entry does not replace
check_evicted_prefix() {
	local node=$1 out
	out=$(sql "$node" <<'SQL'
LOAD 'pg_sift';
CREATE FUNCTION evict_block_cache() RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	b int8 := (SELECT setting::int8 * 1024 FROM pg_settings WHERE name = 'sift.shared_cache_kb');
BEGIN
	WHILE b > 0 AND (SELECT used_bytes FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache') > 0 LOOP
		IF sift._test_shm_reserve(0, b) THEN
			PERFORM sift._test_shm_release(0, b);
		END IF;
		b := b - 1024;
	END LOOP;
	RETURN (SELECT used_bytes FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache') = 0;
END $$;
SET sift.enable_shared_cache = off;
DELETE FROM facts WHERE id % 16 = 11;
SELECT check_read('wide_local', 'sum(v), sum((attrs->>''n'')::int)');
RESET sift.enable_shared_cache;
DELETE FROM facts WHERE id % 16 = 12;
SELECT check_read('shared');
SELECT evict_block_cache() AS evicted \gset
\if :evicted
DELETE FROM facts WHERE id % 16 = 13;
SELECT check_read('evicted');
\endif
SQL
) || bail "eviction fixture failed"
	diag "$out"
	check "$node: after its shared prefix is evicted, a read decodes only the batches past the local prefix" \
		test "$(awk -F'|' '$4 == "t" {print $1, $3}' <<<"$out")" = $'wide_local 768\nshared 64\nevicted 128'
}

run_case dv_local 1 0
run_case dv_shared 2 131072
finish

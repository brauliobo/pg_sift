#!/usr/bin/env bash
# Format 2.0 -> 2.1 cross-version restart & crash-recovery compatibility:
# creates Format 2.0 relations (sift_col, scoped sift_col summary, sift_table, BM25),
# restarts under default 2.1, verifies 2.0 auto-preservation, upgrades all in place
# (including BM25 1.9 -> 1.10 and scoped sift_col), writes mixed 2.0 + 2.1 parts and
# mixed 1.9 + 1.10 BM25 segments, crashes immediately, and verifies WAL recovery
# preserves mixed parts/segments and exact query results.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

node_init f21c 91 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.test_create_format1 = off
sift.format_version = '2.0'"
node_start f21c || bail "start failed"

sql f21c "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"
sql f21c "
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, dim_id int NOT NULL, metric int NOT NULL, label text NOT NULL);
INSERT INTO facts SELECT i, 1 + (i % 30), i % 6, (i * 11) % 400, 'l' || (i % 15) FROM generate_series(1, 2500) i;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim_id, metric, label) WITH (key_order = 'entity_id');

CREATE TABLE entity_groups (entity_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (entity_id, grp_id));
INSERT INTO entity_groups SELECT g, 1 + (g % 5) FROM generate_series(1, 30) g;
CREATE TABLE scoped_facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date timestamptz NOT NULL, excl_col timestamptz, metric int NOT NULL);
INSERT INTO scoped_facts
SELECT i, 1 + (i % 30),
	timestamptz '2025-01-01 00:00:00+00' + ((i % 45) * interval '1 day'),
	CASE WHEN i % 10 = 0 THEN timestamptz '2025-06-01 00:00:00+00' ELSE NULL END,
	(i % 50) + 1
FROM generate_series(1, 1200) i;
CREATE INDEX scoped_facts_col ON scoped_facts USING sift_col (entity_id, event_date, excl_col, metric)
	WITH (key_order = 'entity_id, event_date', scope = 'grp_id: entity_id -> entity_groups(entity_id, grp_id)', track_changes = 'ctid');

CREATE TABLE items (id int PRIMARY KEY, dim_id int NOT NULL, metric int NOT NULL) USING sift_table;
INSERT INTO items SELECT i, i % 6, (i * 5) % 250 FROM generate_series(1, 1500) i;
SELECT sift.promote('items');

CREATE TABLE docs (id int PRIMARY KEY, body text NOT NULL);
INSERT INTO docs SELECT i, 'columnar search engine doc' || (i % 20) FROM generate_series(1, 200) i;
CREATE INDEX docs_bm25 ON docs USING sift (body);
" >/dev/null || bail "2.0 fixture setup failed"

digest_sql="SELECT
	(SELECT count(*)::text || ':' || sum(metric)::text FROM facts) || '|' ||
	(SELECT count(*)::text || ':' || sum(metric)::text FROM items) || '|' ||
	(SELECT count(*)::text FROM docs WHERE body @@> '\"columnar search\"') || '|' ||
	(SELECT string_agg(grp_id::text || ':' || c::text || ':' || s::text, ',' ORDER BY grp_id) FROM (
		SELECT g.grp_id, count(*) AS c, sum(f.metric) AS s
		FROM scoped_facts f JOIN entity_groups g ON g.entity_id = f.entity_id
		WHERE f.excl_col IS NULL GROUP BY g.grp_id
	) sc)"
d0=$(sql f21c "$digest_sql")

# Restart under default sift.format_version = '2.4'
sed -i.bak "/sift\.format_version/d" "$(dir f21c)/data/postgresql.conf"
rm -f "$(dir f21c)/data/postgresql.conf.bak"
node_stop f21c || bail "stop failed"
node_start f21c || bail "restart under 2.4 failed"

plan 22
check "server defaults to sift.format_version = 2.4" test "$(sql f21c "SHOW sift.format_version")" == "2.4"
check "2.0 sift_col reopens at 2.0" test "$(sql f21c "SELECT major || '.' || minor FROM sift.index_format('facts_col')")" == "2.0"
check "2.0 scoped sift_col reopens at 2.0" test "$(sql f21c "SELECT major || '.' || minor FROM sift.index_format('scoped_facts_col')")" == "2.0"
check "2.0 sift_table reopens at 2.0" test "$(sql f21c "SELECT major || '.' || minor FROM sift.index_format('items')")" == "2.0"
check "2.0 BM25 stays <= 9 after restart under 2.4" test "$(sql f21c "SELECT max(format) <= 9 FROM sift._test_segment_formats('docs_bm25') WHERE kind = 'immutable'")" == "t"
check "digests match after restart under 2.4" test "$(sql f21c "$digest_sql")" == "$d0"

# Upgrade in place to 2.1 (and BM25 1.9 -> 1.11) and add mixed 2.0/2.1 parts + 1.9/1.11 BM25 segments
sql f21c \
	"SET sift.format_version = '2.1'" \
	"SELECT sift._test_f2_upgrade_format('facts_col', 1, 0)" \
	"SELECT sift._test_f2_upgrade_format('scoped_facts_col', 1, 0)" \
	"SELECT sift._test_f2_upgrade_format('items', 1, 0)" \
	"SELECT sift._test_bm25_upgrade_format('docs_bm25')" \
	"INSERT INTO facts SELECT i, 1 + (i % 30), i % 6, (i * 11) % 400, 'l' || (i % 15) FROM generate_series(2501, 3200) i" \
	"SELECT sift.promote('facts_col')" \
	"INSERT INTO scoped_facts SELECT i, 1 + (i % 30), timestamptz '2025-03-01 00:00:00+00' + ((i % 20) * interval '1 day'), CASE WHEN i % 10 = 0 THEN timestamptz '2025-07-01 00:00:00+00' ELSE NULL END, (i % 50) + 1 FROM generate_series(1201, 1600) i" \
	"VACUUM scoped_facts" \
	"INSERT INTO items SELECT i, i % 6, (i * 5) % 250 FROM generate_series(1501, 2200) i" \
	"INSERT INTO docs SELECT i, 'columnar search f21 doc' || (i % 20) FROM generate_series(201, 350) i" \
	"SELECT sift.promote('docs_bm25')" \
	"INSERT INTO docs SELECT i, 'columnar search wbuf doc' || (i % 10) FROM generate_series(351, 380) i" \
	"RESET sift.format_version" \
	"CREATE FUNCTION _part_dyn_inspect(rel regclass, probe_key text, probe_lo int8, probe_hi int8, probe_val int8, probe_str text) RETURNS TABLE(n_dyn_parts int4, total_rows int4, max_subcols int4, max_distinct_keys int4, mixed_subcols int4, blob_values int4, subcol_bytes int8, residual_bytes int8, zone_pruned int4, skip_i64_pruned int4, skip_str_pruned int4, recon_ok bool) AS 'pg_sift', 'sift_test_part_dyn_inspect' LANGUAGE C STRICT" \
	"SET sift.test_limits = 'f2_granule_rows=256'; CREATE TABLE facts_dyn (id int PRIMARY KEY, metrics jsonb NOT NULL) USING sift_table WITH (autovacuum_enabled = false); INSERT INTO facts_dyn SELECT i, jsonb_build_object('score', CASE WHEN i <= 512 AND i % 17 = 0 THEN to_jsonb('mixed_' || i) WHEN i <= 512 AND i % 29 = 0 THEN to_jsonb(true) ELSE to_jsonb(i * 10) END, 'tag', CASE WHEN i % 11 = 0 THEN to_jsonb(i) ELSE to_jsonb('cat_' || (i % 8)) END, 'blob', CASE WHEN i <= 600 AND i % 60 = 0 THEN to_jsonb(repeat('Z', 6144)) ELSE to_jsonb('s' || i) END, 'k_' || ((i * 7) % 1000), i) FROM generate_series(1, 2048) i; SELECT sift.promote('facts_dyn'); RESET sift.test_limits;" \
	"INSERT INTO facts_dyn SELECT i, jsonb_build_object('score', i * 10, 'tag', 'cat_' || (i % 8), 'blob', CASE WHEN i % 40 = 0 THEN repeat('W', 6144) ELSE 'l0_' || i END, 'l0_only', true) FROM generate_series(2049, 2148) i" \
	"DELETE FROM facts_dyn WHERE id % 23 = 0" \
	"UPDATE facts_dyn SET metrics = jsonb_set(metrics, '{updated}', 'true'::jsonb) WHERE id <= 512 AND id % 31 = 0" \
	"DELETE FROM facts_dyn WHERE id % 37 = 0" >/dev/null || bail "upgrade + mixed write failed"

# Hold a snapshot open while deleting + compacting/folding pending deletes to exercise chained waiting SIFT_XLOG_PD_APPEND
psql -X -qAt -U postgres -h "$(dir f21c)/sock" -p "$(port f21c)" -d postgres >/dev/null 2>&1 <<SQL &
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT count(*) FROM facts_dyn;
SELECT pg_sleep(10);
COMMIT;
SQL
snap_pid=$!
wait_for "[[ \$(sql f21c \"SELECT count(*) FROM pg_stat_activity WHERE query LIKE '%pg_sleep(10)%' AND pid <> pg_backend_pid()\") -ge 1 ]]" 10 || bail "snapshot holder failed"
sql f21c \
	"SET sift.test_limits = 'f2_granule_rows=256'" \
	"DELETE FROM facts_dyn WHERE id BETWEEN 100 AND 180" \
	"UPDATE facts_dyn SET metrics = jsonb_set(metrics, '{chain_upd}', '1'::jsonb) WHERE id BETWEEN 200 AND 240" \
	"SELECT sift.maintain('facts_dyn')" \
	"DELETE FROM facts_dyn WHERE id BETWEEN 250 AND 290" >/dev/null || bail "chained pend_del write failed"
sql f21c "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE query LIKE '%pg_sleep(10)%' AND pid <> pg_backend_pid()" >/dev/null
wait "$snap_pid" 2>/dev/null || true

dyn_digest_sql="SELECT md5(coalesce(string_agg(id::text || '=' || metrics::text, '|' ORDER BY id), '')) FROM facts_dyn"
dyn_d1=$(sql f21c "$dyn_digest_sql")

d1=$(sql f21c "$digest_sql")
check "facts_col holds mixed 2.0 + 2.1 parts before crash" test "$(sql f21c "SELECT (count(*) FILTER (WHERE hdr_version = 1) > 0 AND count(*) FILTER (WHERE hdr_version = 2) > 0) FROM sift._test_f2_part_versions('facts_col')")" == "t"
check "items holds mixed 2.0 + 2.1 parts before crash" test "$(sql f21c "SELECT (count(*) FILTER (WHERE hdr_version = 1) > 0 AND count(*) FILTER (WHERE hdr_version = 2) > 0) FROM sift._test_f2_part_versions('items')")" == "t"
check "docs_bm25 holds mixed 1.9 + 1.11 immutable segments before crash" test "$(sql f21c "SELECT (count(*) FILTER (WHERE format <= 9) > 0 AND count(*) FILTER (WHERE format >= 10) > 0) FROM sift._test_segment_formats('docs_bm25') WHERE kind = 'immutable'")" == "t"
check "facts_dyn holds Format 2.4 SEC_DYN_JSONB parts before crash" test "$(sql f21c "SELECT count(*) FILTER (WHERE hdr_version >= 3 AND (fmt21_flags & 2) = 2) > 0 FROM sift._test_f2_part_versions('facts_dyn')")" == "t"

# Crash immediately and verify WAL recovery preserves format 2.1 + mixed parts/segments + SEC_DYN_JSONB + L0/pend_del
pg_ctl -D "$(dir f21c)/data" -m immediate stop >/dev/null 2>&1 || bail "immediate stop failed"
node_start f21c || bail "recovery start failed"

check "facts_col stays 2.1 after crash recovery" test "$(sql f21c "SELECT major || '.' || minor FROM sift.index_format('facts_col')")" == "2.1"
check "scoped_facts_col stays 2.1 after crash recovery" test "$(sql f21c "SELECT major || '.' || minor FROM sift.index_format('scoped_facts_col')")" == "2.1"
check "facts_col keeps mixed 2.0 + 2.1 parts after crash recovery" test "$(sql f21c "SELECT (count(*) FILTER (WHERE hdr_version = 1) > 0 AND count(*) FILTER (WHERE hdr_version = 2) > 0) FROM sift._test_f2_part_versions('facts_col')")" == "t"
check "docs_bm25 keeps mixed 1.9 + 1.11 immutable segments after crash recovery" test "$(sql f21c "SELECT (count(*) FILTER (WHERE format <= 9) > 0 AND count(*) FILTER (WHERE format >= 10) > 0) FROM sift._test_segment_formats('docs_bm25') WHERE kind = 'immutable'")" == "t"
check "digests match after crash recovery" test "$(sql f21c "$digest_sql")" == "$d1"
check "scoped_facts matches heap oracle after crash recovery" test "$(sql f21c "SET sift.enable_agg = off" "$digest_sql")" == "$d1"
check "facts_dyn exact JSONB reconstruction matches pre-crash digest" test "$(sql f21c "$dyn_digest_sql")" == "$dyn_d1"
check "facts_dyn SEC_DYN_JSONB inspect recon + zone/skip pruning intact after crash" test "$(sql f21c "SELECT n_dyn_parts >= 1 AND recon_ok AND zone_pruned > 0 AND skip_i64_pruned > 0 AND blob_values >= 8 FROM _part_dyn_inspect('facts_dyn', 'score', 900000, 999999, 999999, 'missing_tag')")" == "t"
check "facts_dyn SQL dynamic subcolumn pruning active after crash" test "$(sql f21c "
DO \$\$
DECLARE p jsonb; pruned bigint;
BEGIN
	EXECUTE \$q\$EXPLAIN (ANALYZE, VERBOSE, TIMING OFF, SUMMARY OFF, FORMAT JSON) SELECT count(*) FROM facts_dyn WHERE CASE WHEN jsonb_typeof(metrics->'score') = 'number' THEN (metrics->>'score')::bigint END > 19000\$q\$ INTO p;
	WITH RECURSIVE nodes(n) AS (
		SELECT p->0->'Plan'
		UNION ALL
		SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
	)
	SELECT COALESCE(sum(COALESCE((n->'Sift'->'Granules'->>'Pruned By Zone Map')::bigint, 0) + COALESCE((n->'Sift'->'Granules'->>'Pruned By Skip Index')::bigint, 0)), 0)
	INTO pruned FROM nodes;
	IF pruned <= 0 THEN RAISE EXCEPTION 'expected dynamic pruning > 0, got %', pruned; END IF;
END \$\$; SELECT 'ok';
" | tail -n 1)" == "ok"
check "facts_dyn 0-row differential parity vs PG SeqScan after crash" test "$(sql f21c "
CREATE TEMP TABLE _s AS SELECT id, metrics->>'tag' AS tag, length(metrics->>'blob') AS blen FROM facts_dyn WHERE metrics->>'tag' = 'cat_3' OR length(metrics->>'blob') > 4000;
SET sift.enable_agg = off; SET sift.enable_col_scan = off;
CREATE TEMP TABLE _p AS SELECT id, metrics->>'tag' AS tag, length(metrics->>'blob') AS blen FROM facts_dyn WHERE metrics->>'tag' = 'cat_3' OR length(metrics->>'blob') > 4000;
SELECT count(*) FROM ((TABLE _s EXCEPT ALL TABLE _p) UNION ALL (TABLE _p EXCEPT ALL TABLE _s)) d;
" | tail -n 1)" == "0"
check "facts_dyn sift.check passes with 0 errors after crash" test "$(sql f21c "SELECT count(*) FROM sift.check('facts_dyn', true)")" == "0"
check "sift.check and BM25 verify pass with 0 errors after crash recovery" test "$(sql f21c "SELECT (SELECT count(*) FROM sift.check(NULL, true)) = 0 AND sift.verify('docs_bm25', true) IS NOT NULL")" == "t"

finish

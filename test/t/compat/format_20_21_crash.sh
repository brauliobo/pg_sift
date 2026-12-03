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

# Restart under default sift.format_version = '2.1'
sed -i.bak "/sift\.format_version/d" "$(dir f21c)/data/postgresql.conf"
rm -f "$(dir f21c)/data/postgresql.conf.bak"
node_stop f21c || bail "stop failed"
node_start f21c || bail "restart under 2.1 failed"

plan 16
check "server defaults to sift.format_version = 2.1" test "$(sql f21c "SHOW sift.format_version")" == "2.1"
check "2.0 sift_col reopens at 2.0" test "$(sql f21c "SELECT major || '.' || minor FROM sift.index_format('facts_col')")" == "2.0"
check "2.0 scoped sift_col reopens at 2.0" test "$(sql f21c "SELECT major || '.' || minor FROM sift.index_format('scoped_facts_col')")" == "2.0"
check "2.0 sift_table reopens at 2.0" test "$(sql f21c "SELECT major || '.' || minor FROM sift.index_format('items')")" == "2.0"
check "2.0 BM25 stays <= 9 after restart under 2.1" test "$(sql f21c "SELECT max(format) <= 9 FROM sift._test_segment_formats('docs_bm25') WHERE kind = 'immutable'")" == "t"
check "digests match after restart under 2.1" test "$(sql f21c "$digest_sql")" == "$d0"

# Upgrade in place to 2.1 (and BM25 1.9 -> 1.10) and add mixed 2.0/2.1 parts + 1.9/1.10 BM25 segments
sql f21c \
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
	"INSERT INTO docs SELECT i, 'columnar search wbuf doc' || (i % 10) FROM generate_series(351, 380) i" >/dev/null || bail "upgrade + mixed write failed"

d1=$(sql f21c "$digest_sql")
check "facts_col holds mixed 2.0 + 2.1 parts before crash" test "$(sql f21c "SELECT (count(*) FILTER (WHERE hdr_version = 1) > 0 AND count(*) FILTER (WHERE hdr_version = 2) > 0) FROM sift._test_f2_part_versions('facts_col')")" == "t"
check "items holds mixed 2.0 + 2.1 parts before crash" test "$(sql f21c "SELECT (count(*) FILTER (WHERE hdr_version = 1) > 0 AND count(*) FILTER (WHERE hdr_version = 2) > 0) FROM sift._test_f2_part_versions('items')")" == "t"
check "docs_bm25 holds mixed 1.9 + 1.10 immutable segments before crash" test "$(sql f21c "SELECT (count(*) FILTER (WHERE format <= 9) > 0 AND count(*) FILTER (WHERE format = 10) > 0) FROM sift._test_segment_formats('docs_bm25') WHERE kind = 'immutable'")" == "t"

# Crash immediately and verify WAL recovery preserves format 2.1 + mixed parts/segments + query answers
pg_ctl -D "$(dir f21c)/data" -m immediate stop >/dev/null 2>&1 || bail "immediate stop failed"
node_start f21c || bail "recovery start failed"

check "facts_col stays 2.1 after crash recovery" test "$(sql f21c "SELECT major || '.' || minor FROM sift.index_format('facts_col')")" == "2.1"
check "scoped_facts_col stays 2.1 after crash recovery" test "$(sql f21c "SELECT major || '.' || minor FROM sift.index_format('scoped_facts_col')")" == "2.1"
check "facts_col keeps mixed 2.0 + 2.1 parts after crash recovery" test "$(sql f21c "SELECT (count(*) FILTER (WHERE hdr_version = 1) > 0 AND count(*) FILTER (WHERE hdr_version = 2) > 0) FROM sift._test_f2_part_versions('facts_col')")" == "t"
check "docs_bm25 keeps mixed 1.9 + 1.10 immutable segments after crash recovery" test "$(sql f21c "SELECT (count(*) FILTER (WHERE format <= 9) > 0 AND count(*) FILTER (WHERE format = 10) > 0) FROM sift._test_segment_formats('docs_bm25') WHERE kind = 'immutable'")" == "t"
check "digests match after crash recovery" test "$(sql f21c "$digest_sql")" == "$d1"
check "scoped_facts matches heap oracle after crash recovery" test "$(sql f21c "SET sift.enable_agg = off" "$digest_sql")" == "$d1"
check "sift.check and BM25 verify pass with 0 errors after crash recovery" test "$(sql f21c "SELECT (SELECT count(*) FROM sift.check(NULL, true)) = 0 AND sift.verify('docs_bm25', true) IS NOT NULL")" == "t"

finish

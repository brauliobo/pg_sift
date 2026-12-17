#!/usr/bin/env bash
# RC9 Pillar 2: 4-Index Fusion (sift_scope + sift_preagg + sift_col + bm25) and
# parameter-sensitive runtime adaptive routing with exact bidirectional EXCEPT ALL parity.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 10
node_init hf 1 "autovacuum = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0"
node_start hf || bail "start failed"

sql hf "CREATE EXTENSION pg_sift" \
	"CREATE TABLE dim_pairs (member_id int NOT NULL, scope_key int NOT NULL, PRIMARY KEY (member_id, scope_key))" \
	"INSERT INTO dim_pairs SELECT m, 1 + (m * 17 + j * 7) % 10 FROM generate_series(1, 200) m, generate_series(0, 2) j GROUP BY 1, 2" \
	"CREATE TABLE facts (id int PRIMARY KEY, member_id int NOT NULL, cat_id int NOT NULL, grp int NOT NULL, event_date date NOT NULL, amount int NOT NULL, body text NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT i, 1 + (i * 37) % 200, i % 6, i % 8, DATE '2025-01-01' + (i % 90), (i % 50) + 1, concat_ws(' ', CASE WHEN i % 2 = 0 THEN 'commonterm' END, CASE WHEN i % 400 = 7 THEN 'rareterm' END, CASE WHEN i % 35 = 3 THEN 'exact phrase target' ELSE 'exact other target' END, 'tok' || (i % 19)), CASE WHEN i % 41 = 0 THEN timestamptz '2025-05-01 00:00:00Z' END FROM generate_series(1, 4000) i" \
	"CREATE INDEX facts_bm25 ON facts USING sift (body)" \
	"CREATE INDEX facts_col ON facts USING sift_col (id, member_id, cat_id, grp, event_date, amount, deleted_at) WITH (key_order = 'event_date, member_id')" \
	"CREATE INDEX facts_preagg ON facts USING sift_preagg (grp, cat_id) WITH (base = 'facts_col', measures = 'count(*), sum(amount)') WHERE deleted_at IS NULL" \
	"CREATE INDEX dim_pairs_scope ON dim_pairs (scope_key, member_id)" \
	"VACUUM (FREEZE, ANALYZE) facts" \
	"ANALYZE dim_pairs" \
	"CREATE FUNCTION hf_parity(q text) RETURNS int LANGUAGE plpgsql AS \$\$
	DECLARE d int;
	BEGIN
		SET LOCAL sift.enable_agg = on;
		EXECUTE 'CREATE TEMP TABLE _hf_on ON COMMIT DROP AS ' || q;
		SET LOCAL sift.enable_agg = off;
		EXECUTE 'CREATE TEMP TABLE _hf_off ON COMMIT DROP AS ' || q;
		SELECT count(*) INTO d FROM ((SELECT * FROM _hf_on EXCEPT ALL SELECT * FROM _hf_off) UNION ALL (SELECT * FROM _hf_off EXCEPT ALL SELECT * FROM _hf_on)) x;
		DROP TABLE _hf_on, _hf_off;
		RETURN d;
	END \$\$" \
	"CREATE FUNCTION hf_scan_parity(q_hyb text, q_std text) RETURNS int LANGUAGE plpgsql AS \$\$
	DECLARE d int;
	BEGIN
		EXECUTE 'CREATE TEMP TABLE _hs_a ON COMMIT DROP AS ' || q_hyb;
		EXECUTE 'CREATE TEMP TABLE _hs_b ON COMMIT DROP AS ' || q_std;
		SELECT count(*) INTO d FROM ((SELECT * FROM _hs_a EXCEPT ALL SELECT * FROM _hs_b) UNION ALL (SELECT * FROM _hs_b EXCEPT ALL SELECT * FROM _hs_a)) x;
		DROP TABLE _hs_a, _hs_b;
		RETURN d;
	END \$\$" >/dev/null || bail "setup failed"

# 1. Rare text term + structured filter + preagg-shaped GROUP BY
check "rare text + structured filter + group by parity" \
	test "$(sql hf "SELECT hf_parity(\$\$SELECT grp, cat_id, count(*), sum(amount) FROM facts WHERE body @@> 'rareterm' AND deleted_at IS NULL AND event_date >= DATE '2025-01-15' GROUP BY 1, 2\$\$)")" == 0

# 2. Common text term + selective structured filter + GROUP BY
check "common text + selective filter + group by parity" \
	test "$(sql hf "SELECT hf_parity(\$\$SELECT grp, cat_id, count(*), sum(amount) FROM facts WHERE body @@> 'commonterm' AND deleted_at IS NULL AND member_id IN (1, 2, 3, 4, 5) GROUP BY 1, 2\$\$)")" == 0

# 3. Preagg-only (no text) parity alongside hybrid indexes
check "preagg aggregate parity with all indexes present" \
	test "$(sql hf "SELECT hf_parity(\$\$SELECT grp, cat_id, count(*), sum(amount) FROM facts WHERE deleted_at IS NULL GROUP BY 1, 2\$\$)")" == 0

# 4. Phrase recheck + structured predicate + aggregate parity
check "phrase recheck + structured filter aggregate parity" \
	test "$(sql hf "SELECT hf_parity(\$\$SELECT grp, count(*), sum(amount) FROM facts WHERE body @@> '\"exact phrase\"' AND deleted_at IS NULL AND cat_id IN (0, 1, 2) GROUP BY 1\$\$)")" == 0

# 5. Ranked ORDER BY sift.score(ctid) DESC LIMIT 10 (rare & common)
check "ranked limit 10 rare term parity" \
	test "$(sql hf "SELECT hf_scan_parity(\$\$SELECT id, grp, amount FROM facts WHERE body @@> 'rareterm' AND deleted_at IS NULL ORDER BY sift.score(ctid) DESC, id LIMIT 10\$\$, \$\$SELECT id, grp, amount FROM facts WHERE random() < 2 AND body @@> 'rareterm' AND deleted_at IS NULL ORDER BY sift.score(ctid) DESC, id LIMIT 10\$\$)")" == 0

check "ranked limit 10 common term + filter parity" \
	test "$(sql hf "SELECT hf_scan_parity(\$\$SELECT id, grp, amount FROM facts WHERE body @@> 'commonterm' AND cat_id = 1 AND deleted_at IS NULL ORDER BY sift.score(ctid) DESC, id LIMIT 10\$\$, \$\$SELECT id, grp, amount FROM facts WHERE random() < 2 AND body @@> 'commonterm' AND cat_id = 1 AND deleted_at IS NULL ORDER BY sift.score(ctid) DESC, id LIMIT 10\$\$)")" == 0

# 6. Scoped EXISTS membership + text match + GROUP BY
check "scoped EXISTS membership + text match parity" \
	test "$(sql hf "SELECT hf_parity(\$\$SELECT f.grp, count(*), sum(f.amount) FROM facts f WHERE f.body @@> 'commonterm' AND f.deleted_at IS NULL AND EXISTS (SELECT 1 FROM dim_pairs p WHERE p.scope_key = 3 AND p.member_id = f.member_id) GROUP BY 1\$\$)")" == 0

# 7. Parameter-sensitive runtime adaptive routing (rare, common, empty text, empty granule)
PARAM_RES=$(sql hf "SET plan_cache_mode = force_generic_plan;
PREPARE p_hyb(text, date, date) AS
	SELECT grp, count(*), sum(amount) FROM facts
	WHERE body @@> \$1 AND event_date BETWEEN \$2 AND \$3 AND deleted_at IS NULL
	GROUP BY 1 ORDER BY 1;
PREPARE p_std(text, date, date) AS
	SELECT grp, count(*), sum(amount) FROM facts
	WHERE random() < 2 AND body @@> \$1 AND event_date BETWEEN \$2 AND \$3 AND deleted_at IS NULL
	GROUP BY 1 ORDER BY 1;
SELECT
	hf_scan_parity('EXECUTE p_hyb(''rareterm'', ''2025-01-01'', ''2025-04-01'')', 'EXECUTE p_std(''rareterm'', ''2025-01-01'', ''2025-04-01'')') +
	hf_scan_parity('EXECUTE p_hyb(''commonterm'', ''2025-01-01'', ''2025-01-05'')', 'EXECUTE p_std(''commonterm'', ''2025-01-01'', ''2025-01-05'')') +
	hf_scan_parity('EXECUTE p_hyb(''nosuchtoken'', ''2025-01-01'', ''2025-04-01'')', 'EXECUTE p_std(''nosuchtoken'', ''2025-01-01'', ''2025-04-01'')') +
	hf_scan_parity('EXECUTE p_hyb(''commonterm'', ''2026-01-01'', ''2026-01-10'')', 'EXECUTE p_std(''commonterm'', ''2026-01-01'', ''2026-01-10'')');")
check "parameterized adaptive routing across rare/common/empty-text/empty-granule" \
	test "$(echo "$PARAM_RES" | tail -n 1)" == 0

# 8. Phrase recheck on parameterized prepared statement
PHRASE_PARAM=$(sql hf "SET plan_cache_mode = force_generic_plan;
PREPARE p_phr(text, int) AS
	SELECT id, grp FROM facts
	WHERE body @@> \$1 AND cat_id = \$2 AND deleted_at IS NULL
	ORDER BY sift.score(ctid) DESC, id LIMIT 10;
PREPARE p_phr_std(text, int) AS
	SELECT id, grp FROM facts
	WHERE random() < 2 AND body @@> \$1 AND cat_id = \$2 AND deleted_at IS NULL
	ORDER BY sift.score(ctid) DESC, id LIMIT 10;
SELECT hf_scan_parity('EXECUTE p_phr(''\"exact phrase\"'', 3)', 'EXECUTE p_phr_std(''\"exact phrase\"'', 3)');")
check "parameterized phrase recheck + ranked limit parity" \
	test "$(echo "$PHRASE_PARAM" | tail -n 1)" == 0

# 9. Scoped sift_table + BM25 index fusion parity
sql hf "CREATE TABLE scoped_facts (id int, member_id int NOT NULL, ts timestamptz NOT NULL, amount int NOT NULL, body text NOT NULL) USING sift_table WITH (autovacuum_enabled = false)" \
	"CREATE TABLE scoped_heap (id int, member_id int NOT NULL, ts timestamptz NOT NULL, amount int NOT NULL, body text NOT NULL)" \
	"INSERT INTO scoped_heap SELECT i, 1 + (i * 37) % 200, timestamptz '2025-01-01' + i * interval '10 minutes', (i % 100) + 1, concat_ws(' ', CASE WHEN i % 2 = 0 THEN 'commonterm' END, CASE WHEN i % 250 = 5 THEN 'rareterm' END, 'tok' || (i % 13)) FROM generate_series(1, 2000) i" \
	"INSERT INTO scoped_facts SELECT * FROM scoped_heap" \
	"CREATE INDEX scoped_facts_bm25 ON scoped_facts USING sift (body)" \
	"SELECT sift.table_set_option('scoped_facts', 'scope', 'tenant: member_id -> dim_pairs(member_id, scope_key) cols(amount)')" \
	"VACUUM (FREEZE) scoped_facts" \
	"SELECT sift.maintain('scoped_facts')" >/dev/null || bail "scoped_facts setup failed"

check "sift_table scope + bm25 join parity" \
	test "$(sql hf "SELECT hf_scan_parity(\$\$SELECT p.scope_key, count(*), sum(f.amount) FROM scoped_facts f JOIN dim_pairs p ON f.member_id = p.member_id WHERE p.scope_key IN (2, 5) AND f.body @@> 'commonterm' GROUP BY 1 ORDER BY 1\$\$, \$\$SELECT p.scope_key, count(*), sum(f.amount) FROM scoped_heap f JOIN dim_pairs p ON f.member_id = p.member_id WHERE p.scope_key IN (2, 5) AND f.body @@> 'commonterm' GROUP BY 1 ORDER BY 1\$\$)")" == 0

node_stop hf
finish

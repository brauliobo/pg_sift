-- Wave F (Part 1: F1, F2, F3, F7): scope date_trunc / quarter + TZ safety, scope summary + window funcs,
-- cost model cold I/O cap + SubqueryScan/Agg/Unique unwrapping, DISTINCT ON sort_pathkeys, and stream arm tracking.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

SELECT coalesce(current_setting('sift.test_create_format1', true), 'off') = 'on' AS is_f1 \gset

CREATE TABLE wf_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (key_id, member_id)) WITH (autovacuum_enabled = false);
INSERT INTO wf_pairs SELECT m, 1 + m % 4 FROM generate_series(1, 40) m;
INSERT INTO wf_pairs SELECT m, 1 + (m + 1) % 4 FROM generate_series(1, 40, 7) m;

CREATE TABLE wf_facts (id int PRIMARY KEY, member_id int NOT NULL, dt date NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wf_facts
SELECT g, 1 + g % 40,
	CASE
		WHEN g <= 200 THEN DATE '2018-11-01' + (g % 25)
		WHEN g <= 400 THEN DATE '2019-02-01' + (g % 28)
		ELSE DATE '2025-01-01' + (g % 365)
	END,
	(g * 17) % 100 - 15
FROM generate_series(1, 4000) g;
CREATE INDEX wf_facts_col ON wf_facts USING sift_col (id, member_id, dt, amount)
	WITH (scope = 'key_id: member_id -> wf_pairs(member_id, key_id)', track_changes = 'ctid');

CREATE TABLE wf_ts (id int PRIMARY KEY, member_id int NOT NULL, ts timestamp NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wf_ts
SELECT g, 1 + g % 40, TIMESTAMP '2025-01-01 00:00:00' + (g % 8760) * interval '1 hour', (g * 19) % 100 - 10
FROM generate_series(1, 1000) g;
CREATE INDEX wf_ts_col ON wf_ts USING sift_col (id, member_id, ts, amount)
	WITH (scope = 'key_id: member_id -> wf_pairs(member_id, key_id)', track_changes = 'ctid');

CREATE TABLE wf_tz (id int PRIMARY KEY, member_id int NOT NULL, tz timestamptz NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wf_tz
SELECT g, 1 + g % 40, TIMESTAMPTZ '2025-01-01 00:00:00+00' + (g % 8760) * interval '1 hour', (g * 23) % 100 - 10
FROM generate_series(1, 1000) g;
CREATE INDEX wf_tz_col ON wf_tz USING sift_col (id, member_id, tz, amount)
	WITH (scope = 'key_id: member_id -> wf_pairs(member_id, key_id)', track_changes = 'ctid');

CREATE TABLE wf_dim (id int PRIMARY KEY, label text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wf_dim SELECT g, 'd' || (g % 10) FROM generate_series(1, 500) g;

CREATE TABLE wf_events (id int PRIMARY KEY, k int NOT NULL, ts timestamp NOT NULL, dim_id int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wf_events
SELECT g, 1 + (g % 20), TIMESTAMP '2025-01-01' + ((g * 31) % 5000) * interval '1 minute', 1 + (g % 500), g % 97
FROM generate_series(1, 10000) g;
CREATE INDEX wf_events_bt ON wf_events (k, ts);
CREATE INDEX wf_events_dim_bt ON wf_events (dim_id);
CREATE INDEX wf_events_col ON wf_events USING sift_col (id, k, ts, dim_id, amount) WITH (key_order = 'k, ts');

VACUUM (ANALYZE) wf_pairs, wf_facts, wf_ts, wf_tz, wf_dim, wf_events;

CREATE FUNCTION pg_temp.check_q(q text, OUT plan text, OUT has_summary bool, OUT no_sort bool, OUT zero_granules bool, OUT same bool) LANGUAGE plpgsql AS $$
DECLARE l text; a text; b text; saw_custom bool := false;
BEGIN
	plan := '';
	has_summary := false;
	no_sort := true;
	zero_granules := true;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		plan := plan || l || E'\n';
		saw_custom := saw_custom OR l ~ 'Custom Scan';
		has_summary := has_summary OR l ~ 'Scope Source: Stored summary';
		no_sort := no_sort AND (saw_custom OR l !~ '(^|->  )(Incremental )?Sort\y');
		zero_granules := zero_granules AND l !~ 'Granules: [1-9][0-9]* scanned';
	END LOOP;
	EXECUTE 'SELECT coalesce(string_agg(r::text, ''|'' ORDER BY r::text), ''<empty>'') FROM (' || q || ') r' INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT coalesce(string_agg(r::text, ''|'' ORDER BY r::text), ''<empty>'') FROM (' || q || ') r' INTO b;
	PERFORM set_config('sift.enable_agg', 'on', true);
	same := a IS NOT DISTINCT FROM b;
END $$;

-- F1: date_trunc('month', dt), 3-arg UTC, and date_trunc('quarter', ...) across Sao_Paulo, Tokyo, and UTC
SET TimeZone = 'America/Sao_Paulo';
SELECT label,
	(CASE WHEN :'is_f1'::bool THEN true ELSE c.has_summary = expect_summary AND (NOT expect_summary OR c.zero_granules) END) AS ok_summary,
	c.same
FROM (VALUES
	('sp date month', 'SELECT date_trunc(''month'', f.dt), count(*), sum(f.amount) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1', true),
	('sp date month utc', 'SELECT date_trunc(''month'', f.dt::timestamptz, ''UTC''), count(*), sum(f.amount) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1', true),
	('sp date quarter', 'SELECT date_trunc(''quarter'', f.dt), count(*), sum(f.amount) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1', true),
	('sp date quarter::date', 'SELECT date_trunc(''quarter'', f.dt)::date, count(*), sum(f.amount) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.dt >= DATE ''2025-02-01'' AND f.dt < DATE ''2025-08-01'' GROUP BY 1', true),
	('sp ts quarter', 'SELECT date_trunc(''quarter'', f.ts), count(*), sum(f.amount) FROM wf_ts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 GROUP BY 1', true),
	('sp tz quarter utc', 'SELECT date_trunc(''quarter'', f.tz, ''UTC''), count(*), sum(f.amount) FROM wf_tz f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 GROUP BY 1', true),
	('sp tz quarter fallback', 'SELECT date_trunc(''quarter'', f.tz), count(*), sum(f.amount) FROM wf_tz f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 GROUP BY 1', false)
) v(label, q, expect_summary), LATERAL pg_temp.check_q(v.q) c ORDER BY label;

SET TimeZone = 'Asia/Tokyo';
SELECT label,
	(CASE WHEN :'is_f1'::bool THEN true ELSE c.has_summary = expect_summary AND (NOT expect_summary OR c.zero_granules) END) AS ok_summary,
	c.same
FROM (VALUES
	('tyo date month', 'SELECT date_trunc(''month'', f.dt), count(*), sum(f.amount) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1', true),
	('tyo date month utc fallback', 'SELECT date_trunc(''month'', f.dt::timestamptz, ''UTC''), count(*), sum(f.amount) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1', false),
	('tyo date quarter', 'SELECT date_trunc(''quarter'', f.dt), count(*), sum(f.amount) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1', true)
) v(label, q, expect_summary), LATERAL pg_temp.check_q(v.q) c ORDER BY label;

SET TimeZone = 'UTC';
SELECT label,
	(CASE WHEN :'is_f1'::bool THEN true ELSE c.has_summary AND c.zero_granules END) AS ok_summary,
	c.same
FROM (VALUES
	('utc date quarter', 'SELECT date_trunc(''quarter'', f.dt), count(*), sum(f.amount) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1'),
	('utc tz quarter', 'SELECT date_trunc(''quarter'', f.tz), count(*), sum(f.amount) FROM wf_tz f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 GROUP BY 1')
) v(label, q), LATERAL pg_temp.check_q(v.q) c ORDER BY label;

-- F2: Scope Summary with window functions (LAG, running sum, DESC sort, empty result) + pathkeys exposure
SELECT label,
	(CASE WHEN :'is_f1'::bool THEN true ELSE c.has_summary AND c.zero_granules END) AS ok_summary,
	(CASE WHEN :'is_f1'::bool OR NOT expect_nosort THEN true ELSE c.no_sort END) AS ok_nosort,
	c.same
FROM (VALUES
	('lag month asc', 'SELECT date_trunc(''month'', f.dt) m, sum(f.amount), lag(sum(f.amount)) OVER (ORDER BY date_trunc(''month'', f.dt)) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1', true),
	('running sum month', 'SELECT date_trunc(''month'', f.dt) m, sum(f.amount), sum(sum(f.amount)) OVER (ORDER BY date_trunc(''month'', f.dt)) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1', true),
	('lag month desc', 'SELECT date_trunc(''month'', f.dt) m, sum(f.amount), lag(sum(f.amount)) OVER (ORDER BY date_trunc(''month'', f.dt) DESC) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1', false),
	('lag quarter empty', 'SELECT date_trunc(''quarter'', f.dt) q, sum(f.amount), lag(sum(f.amount)) OVER (ORDER BY date_trunc(''quarter'', f.dt)) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 999 GROUP BY 1', true)
) v(label, q, expect_nosort), LATERAL pg_temp.check_q(v.q) c ORDER BY label;

CREATE FUNCTION pg_temp.check_order(q text, OUT has_summary bool, OUT ordered_same bool, OUT has_merge bool) LANGUAGE plpgsql AS $$
DECLARE l text; a text; b text;
BEGIN
	has_summary := false;
	has_merge := false;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		has_summary := has_summary OR l ~ 'Scope Source: Stored summary';
		has_merge := has_merge OR l ~ 'Merge Join';
	END LOOP;
	EXECUTE 'SELECT coalesce(string_agg(r::text, ''|''), ''<empty>'') FROM (' || q || ') r' INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT coalesce(string_agg(r::text, ''|''), ''<empty>'') FROM (' || q || ') r' INTO b;
	PERFORM set_config('sift.enable_agg', 'on', true);
	ordered_same := a IS NOT DISTINCT FROM b;
END $$;

SELECT label,
	(CASE WHEN :'is_f1'::bool THEN true ELSE d.has_summary END) AS ok_summary,
	(NOT expect_no_sort_bug OR NOT c.no_sort) AS has_sort,
	d.ordered_same
FROM (VALUES
	('order day desc', 'SELECT date_trunc(''day'', f.dt) d, count(*), sum(f.amount) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.dt >= DATE ''2025-01-01'' AND f.dt < DATE ''2025-02-01'' GROUP BY 1 ORDER BY 1 DESC', true),
	('order month desc', 'SELECT date_trunc(''month'', f.dt) m, count(*), sum(f.amount) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1 ORDER BY 1 DESC', true),
	('order quarter desc', 'SELECT date_trunc(''quarter'', f.dt) q, count(*), sum(f.amount) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1 ORDER BY 1 DESC', true),
	('order year desc', 'SELECT date_trunc(''year'', f.dt) y, count(*), sum(f.amount) FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1 ORDER BY 1 DESC', true),
	('lag quarter desc', 'SELECT date_trunc(''quarter'', f.dt) q, sum(f.amount) s, lag(sum(f.amount)) OVER (ORDER BY date_trunc(''quarter'', f.dt) DESC) prev FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1 ORDER BY 1 DESC', true)
) v(label, q, expect_no_sort_bug), LATERAL pg_temp.check_q(v.q) c, LATERAL pg_temp.check_order(v.q) d ORDER BY label;

BEGIN;
SET LOCAL enable_hashjoin = off;
SET LOCAL enable_nestloop = off;
SELECT (CASE WHEN :'is_f1'::bool THEN true ELSE d.has_summary END) AS ok_summary,
	d.has_merge, d.ordered_same
FROM pg_temp.check_order('SELECT a.q, a.s, b.s FROM (SELECT date_trunc(''quarter'', f.dt) q, sum(f.amount) s FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1 ORDER BY 1 DESC) a JOIN (SELECT date_trunc(''quarter'', f.dt) q, sum(f.amount) s FROM wf_facts f JOIN wf_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 GROUP BY 1 ORDER BY 1 DESC) b ON a.q = b.q ORDER BY 1 DESC') d;
COMMIT;

-- F3: Cold I/O page cost cap under seq_page_cost = 100, random_page_cost = 4 + SubqueryScan/Agg/Unique unwrapping
BEGIN;
SET LOCAL seq_page_cost = 100;
SET LOCAL random_page_cost = 4;
SELECT c.plan ~ 'Custom Scan \(Sift Aggregate\)' AS uses_sift, c.same
FROM pg_temp.check_q('SELECT dim_id, count(*), sum(amount) FROM wf_events GROUP BY dim_id') c;
SELECT c.plan ~ 'Custom Scan \(Sift Aggregate\)' AS distinct_dim_uses_sift, c.same
FROM pg_temp.check_q('SELECT d.id, count(*), sum(e.amount) FROM wf_events e JOIN (SELECT DISTINCT id, label FROM wf_dim) d ON d.id = e.dim_id GROUP BY d.id') c;
COMMIT;

-- F7: DISTINCT ON sort_pathkeys (no Incremental Sort) + stream arm tracking in sift.explain_why / EXPLAIN (SIFT)
SELECT c.plan ~ 'Custom Scan \(Sift (Window|Distinct On)\)' AS uses_win,
	(CASE WHEN :'is_f1'::bool THEN true ELSE c.no_sort END) AS ok_nosort,
	c.same
FROM pg_temp.check_q('SELECT DISTINCT ON (k) k, ts, id FROM wf_events ORDER BY k, ts DESC, id') c;

SELECT (CASE WHEN :'is_f1'::bool THEN true ELSE c.plan ~ 'Custom Scan \(Sift Streaming Aggregate\)' END) AS uses_stream,
	(CASE WHEN :'is_f1'::bool THEN true ELSE (SELECT bool_and(used) AND bool_and(slug IS NULL) FROM sift.explain_why('SELECT k, count(*), sum(amount) FROM wf_events WHERE dim_id > 0 GROUP BY k ORDER BY k') WHERE arm = 'single') END) AS stream_arm_used,
	c.same
FROM pg_temp.check_q('SELECT k, count(*), sum(amount) FROM wf_events WHERE dim_id > 0 GROUP BY k ORDER BY k') c;

-- Wave C dim_price() early-terminating Merge Join / Merge Semi Join: never negative cost, PK lookup stays native
CREATE TABLE wf_mfacts (id int PRIMARY KEY, lid int NOT NULL, x int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wf_mfacts SELECT g, 1 + (g % 20), g % 10 FROM generate_series(1, 30000) g;
CREATE INDEX wf_mfacts_col ON wf_mfacts USING sift_col (id, lid, x);
CREATE TABLE wf_big_dim (k int PRIMARY KEY, v int NOT NULL) WITH (autovacuum_enabled = false);
-- 50000 rows so Merge Join with wf_small_dim stops early on a small key prefix
INSERT INTO wf_big_dim SELECT g, g FROM generate_series(1, 50000) g;
CREATE TABLE wf_small_dim (k int PRIMARY KEY, grp text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wf_small_dim SELECT g, 'g' || (g % 5) FROM generate_series(1, 10) g;
VACUUM (ANALYZE) wf_mfacts, wf_big_dim, wf_small_dim;

CREATE FUNCTION pg_temp.check_nonneg(q text, OUT nonneg_cost bool, OUT uses_pk bool, OUT same bool) LANGUAGE plpgsql AS $$
DECLARE l text; has_neg bool := false; has_pk bool := false; a text; b text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS ON) ' || q LOOP
		has_neg := has_neg OR l ~ 'cost=-';
		has_pk := has_pk OR l ~ 'Index Scan using wf_mfacts_pkey';
	END LOOP;
	nonneg_cost := NOT has_neg AND coalesce((SELECT min(scan_cost) >= 0 FROM sift.explain_why(q) WHERE scan_cost IS NOT NULL), true);
	uses_pk := has_pk;
	EXECUTE 'SELECT coalesce(string_agg(r::text, ''|'' ORDER BY r::text), ''<empty>'') FROM (' || q || ') r' INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT coalesce(string_agg(r::text, ''|'' ORDER BY r::text), ''<empty>'') FROM (' || q || ') r' INTO b;
	PERFORM set_config('sift.enable_agg', 'on', true);
	same := a IS NOT DISTINCT FROM b;
END $$;

SELECT label, (pg_temp.check_nonneg(q)).*
FROM (VALUES
	('merge_join_pk', 'SELECT d2.grp, count(*), sum(f.x) FROM wf_mfacts f JOIN wf_big_dim d1 ON d1.k = f.lid JOIN wf_small_dim d2 ON d2.k = d1.k WHERE f.id = 100 GROUP BY d2.grp'),
	('merge_semi_pk', 'SELECT count(*), sum(f.x) FROM wf_mfacts f JOIN wf_big_dim d1 ON d1.k = f.lid WHERE f.id = 100 AND EXISTS (SELECT 1 FROM wf_small_dim d2 WHERE d2.k = d1.k)')
) v(label, q) ORDER BY label;

DROP TABLE wf_mfacts, wf_big_dim, wf_small_dim, wf_events, wf_dim, wf_tz, wf_ts, wf_facts, wf_pairs;

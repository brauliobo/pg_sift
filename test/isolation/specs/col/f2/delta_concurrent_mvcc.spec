# Concurrent-load & multi-session MVCC parity across unmaintained/unrefreshed deltas:
#   - sift_col scan + SEC_AGG_TOTALS disjoint bloom + col_delta TID remap
#   - sift_table AM + sift_preagg live-delta overlay
#   - sift_preagg scalar, partial-predicate, map, and two-level list overlays
#   - sift_scope summary, EM_DAY_MEMO day-range distinct, read_member, SLC1 v2 list-cube, Pck2Cache route
# Sessions:
#   s_rr    : REPEATABLE READ snapshot pinned before DML
#   s_dml   : uncommitted INSERT/UPDATE/DELETE + chained UPDATE->DELETE + SAVEPOINT/ROLLBACK TO SAVEPOINT
#             + self-read parity + ROLLBACK/COMMIT across facts, orders_tbl, key_sets, and dim_a
#   s_rc    : READ COMMITTED reader (serial + parallel) checking exact EXCEPT ALL parity at every stage
#   s_maint : concurrent sift.maintain() and VACUUM while snapshots & deltas are active
# requires: col tam

setup
{
	SET client_min_messages = warning;
	SET sift.async_maintenance = off;
	SET jit = off;
	SET TimeZone = 'UTC';

	CREATE TABLE dim_a (
		foreign_id int PRIMARY KEY,
		tenant_id  int NOT NULL,
		label      text NOT NULL
	) WITH (autovacuum_enabled = off);

	INSERT INTO dim_a
	SELECT m, (m % 4) + 1, 'grp_' || (m % 3)
	FROM generate_series(1, 30) m;

	CREATE TABLE key_sets (
		set_id     int NOT NULL,
		foreign_id int NOT NULL,
		deleted_at timestamptz,
		PRIMARY KEY (set_id, foreign_id)
	) WITH (autovacuum_enabled = off);

	CREATE INDEX key_sets_act ON key_sets (set_id, foreign_id) WHERE deleted_at IS NULL;

	INSERT INTO key_sets
	SELECT 1, m, NULL::timestamptz FROM generate_series(1, 16) m
	UNION ALL
	SELECT 2, m, NULL::timestamptz FROM generate_series(11, 24) m;

	CREATE TABLE facts (
		id         int PRIMARY KEY,
		foreign_id int NOT NULL,
		tenant_id  int NOT NULL,
		event_date date NOT NULL,
		status     text NOT NULL,
		kind       text NOT NULL,
		counter_a  int NOT NULL,
		value_num  int NOT NULL,
		label      text NOT NULL,
		metrics    jsonb NOT NULL,
		items      jsonb NOT NULL,
		deleted_at timestamptz
	) WITH (autovacuum_enabled = off);

	INSERT INTO facts
	SELECT
		i,
		((i - 1) % 24) + 1,
		((i - 1) % 4) + 1,
		DATE '2025-01-01' + ((i * 7) % 120),
		CASE WHEN i % 5 = 0 THEN 'off' ELSE 'on' END,
		'k' || (i % 3),
		(i % 11) + 1,
		(i % 50) + 10,
		'lbl_' || (i % 7),
		jsonb_build_object('m0', (i % 10) + 1.0, 'm1', ((i + 3) % 10) + 1.0),
		jsonb_build_object('entries', jsonb_build_array(
			jsonb_build_object('cat', 'c' || (i % 3), 'score', (i % 9) + 1.0),
			jsonb_build_object('cat', 'c' || ((i + 1) % 3), 'score', ((i + 4) % 9) + 1.0)
		)),
		CASE WHEN i % 29 = 0 THEN TIMESTAMPTZ '2025-02-01 00:00:00+00' ELSE NULL END
	FROM generate_series(1, 2400) i;

	CREATE INDEX facts_col ON facts
	USING sift_col (id, foreign_id, tenant_id, event_date, status, kind, counter_a, value_num, label, metrics, items, deleted_at)
	WITH (
		key_order = 'foreign_id, event_date, id',
		paths = 'metrics.* float8, items.entries[].cat astext, items.entries[].score float8',
		preagg = off,
		track_changes = 'ctid'
	);

	CREATE INDEX facts_pa_scalar ON facts
	USING sift_preagg (tenant_id, kind)
	WITH (base = 'facts_col', measures = 'count(*), sum(value_num), sum(counter_a)', granularity = 'granule');

	CREATE INDEX facts_pa_part ON facts
	USING sift_preagg (tenant_id, kind)
	WITH (base = 'facts_col', unnest = 'items.entries', dims = 'cat', measures = 'count(score), sum(score)', granularity = 'granule')
	WHERE status = 'on';

	CREATE INDEX facts_pa_map ON facts
	USING sift_preagg (tenant_id)
	WITH (base = 'facts_col', unnest = 'metrics.*', measures = 'count(*), sum(value)', granularity = 'granule');

	CREATE INDEX facts_pa_two ON facts
	USING sift_preagg (tenant_id, kind)
	WITH (base = 'facts_col', unnest = 'items.entries', dims = 'cat', measures = 'avg(score), count(score), per_fact', granularity = 'granule');

	CREATE INDEX facts_scope ON facts
	USING sift_scope (foreign_id, event_date)
	WITH (
		base = facts_col,
		pairs = 'key_sets(foreign_id, set_id) using key_sets_act',
		measures = 'value_num, counter_a, items.entries[].score: [3.0, 7.0]'
	) WHERE deleted_at IS NULL;

	CREATE TABLE orders_tbl (
		id        int NOT NULL,
		tenant_id int NOT NULL,
		value_num int NOT NULL,
		label     text NOT NULL
	) USING sift_table WITH (autovacuum_enabled = off);

	INSERT INTO orders_tbl
	SELECT i, (i % 4) + 1, (i % 30) + 5, 'ol_' || (i % 5)
	FROM generate_series(1, 1200) i;

	CREATE INDEX orders_tbl_pa ON orders_tbl
	USING sift_preagg (tenant_id)
	WITH (measures = 'count(*), sum(value_num)', granularity = 'granule');
}
setup { VACUUM ANALYZE facts, dim_a, key_sets, orders_tbl; }
setup
{
	CREATE FUNCTION w2_assert_eq(tag text, q text) RETURNS void LANGUAGE plpgsql AS $$
	DECLARE
		d1 int;
		d2 int;
	BEGIN
		SET LOCAL sift.enable_agg = on;
		SET LOCAL sift.enable_scan = on;
		SET LOCAL sift.enable_col_scan = on;
		EXECUTE 'CREATE TEMP TABLE pg_temp._w2_on ON COMMIT DROP AS ' || q;

		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_scan = off;
		SET LOCAL sift.enable_col_scan = off;
		EXECUTE 'CREATE TEMP TABLE pg_temp._w2_off ON COMMIT DROP AS ' || q;

		SET LOCAL sift.enable_agg = on;
		SET LOCAL sift.enable_scan = on;
		SET LOCAL sift.enable_col_scan = on;

		SELECT count(*) INTO d1 FROM (SELECT * FROM pg_temp._w2_on EXCEPT ALL SELECT * FROM pg_temp._w2_off) x;
		SELECT count(*) INTO d2 FROM (SELECT * FROM pg_temp._w2_off EXCEPT ALL SELECT * FROM pg_temp._w2_on) x;
		DROP TABLE pg_temp._w2_on, pg_temp._w2_off;

		IF d1 <> 0 OR d2 <> 0 THEN
			RAISE EXCEPTION 'MVCC parity mismatch [%]: on_minus_off=% off_minus_on=%', tag, d1, d2;
		END IF;
	END $$;

	CREATE FUNCTION w2_check_all(tag text) RETURNS text LANGUAGE plpgsql AS $$
	BEGIN
		-- 1. sift_col scan + SEC_AGG_TOTALS disjoint bloom
		PERFORM w2_assert_eq(tag || ':col_scan',
			'SELECT id, foreign_id, value_num, counter_a, label FROM facts WHERE tenant_id = 2 AND status = ''on'' ORDER BY id LIMIT 40');
		PERFORM w2_assert_eq(tag || ':totals',
			'SELECT count(*) AS n, sum(value_num) AS sv, min(value_num) AS mnv, max(value_num) AS mxv FROM facts WHERE deleted_at IS NULL');

		-- 2. sift_preagg scalar + partial + map + two-level + sift_table
		PERFORM w2_assert_eq(tag || ':pa_scalar',
			'SELECT tenant_id, kind, count(*) AS n, sum(value_num) AS sv, sum(counter_a) AS sc FROM facts GROUP BY tenant_id, kind ORDER BY tenant_id, kind');
		PERFORM w2_assert_eq(tag || ':pa_partial_list',
			'SELECT f.tenant_id, e.cat, count(e.score) AS n, round(sum(e.score)::numeric, 4) AS ss '
			|| 'FROM facts f CROSS JOIN LATERAL jsonb_to_recordset(f.items[''entries'']) AS e(cat text, score float8) '
			|| 'WHERE f.status = ''on'' GROUP BY f.tenant_id, e.cat ORDER BY f.tenant_id, e.cat');
		PERFORM w2_assert_eq(tag || ':pa_map',
			'SELECT f.tenant_id, m.key, count(*) AS n, round(sum(m.value::float8)::numeric, 4) AS sv '
			|| 'FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) AS m(key, value) '
			|| 'GROUP BY f.tenant_id, m.key ORDER BY f.tenant_id, m.key');
		PERFORM w2_assert_eq(tag || ':pa_two_level',
			'SELECT f.tenant_id, f.kind, e.cat, count(DISTINCT f.id) AS df, round(avg(e.score)::numeric, 4) AS avs '
			|| 'FROM facts f CROSS JOIN LATERAL jsonb_to_recordset(f.items[''entries'']) AS e(cat text, score float8) '
			|| 'GROUP BY f.tenant_id, f.kind, e.cat ORDER BY f.tenant_id, f.kind, e.cat');
		PERFORM w2_assert_eq(tag || ':sift_table_pa',
			'SELECT tenant_id, count(*) AS n, sum(value_num) AS sv FROM orders_tbl GROUP BY tenant_id ORDER BY tenant_id');

		-- 3. lookup join against dim_a
		PERFORM w2_assert_eq(tag || ':lookup_join',
			'SELECT d.label, count(*) AS n, sum(f.value_num) AS sv FROM facts f JOIN dim_a d ON d.foreign_id = f.foreign_id '
			|| 'WHERE f.deleted_at IS NULL GROUP BY d.label ORDER BY d.label');

		-- 4. sift_scope: summary + EM_DAY_MEMO day-range distinct + read_member + SLC1 list-cube + Pck2Cache route
		PERFORM w2_assert_eq(tag || ':scope_summary_day_distinct',
			'SELECT count(*) AS n, count(DISTINCT foreign_id) AS dm, sum(value_num) AS sv FROM facts '
			|| 'WHERE deleted_at IS NULL AND event_date BETWEEN DATE ''2025-01-15'' AND DATE ''2025-03-20'' '
			|| 'AND foreign_id IN (SELECT foreign_id FROM key_sets WHERE deleted_at IS NULL AND set_id = 1)');
		PERFORM w2_assert_eq(tag || ':scope_read_member',
			'SELECT foreign_id, count(*) AS n, sum(value_num) AS sv, sum(counter_a) AS sc FROM facts '
			|| 'WHERE deleted_at IS NULL AND event_date >= DATE ''2025-02-01'' AND event_date < DATE ''2025-04-01'' '
			|| 'AND foreign_id IN (SELECT foreign_id FROM key_sets WHERE deleted_at IS NULL AND set_id = 1) '
			|| 'GROUP BY foreign_id ORDER BY foreign_id');
		PERFORM w2_assert_eq(tag || ':scope_slc_elem',
			'SELECT e.cat, count(*) AS n, round(avg(e.score)::numeric, 4) AS avs '
			|| 'FROM facts f CROSS JOIN LATERAL jsonb_to_recordset(f.items[''entries'']) AS e(cat text, score float8) '
			|| 'WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE ''2025-01-10'' AND DATE ''2025-03-25'' '
			|| 'AND f.foreign_id IN (SELECT foreign_id FROM key_sets WHERE deleted_at IS NULL AND set_id = 1) '
			|| 'GROUP BY e.cat ORDER BY e.cat');
		PERFORM w2_assert_eq(tag || ':scope_slc_per_fact',
			'SELECT e.cat, count(DISTINCT f.foreign_id) AS dm, count(DISTINCT f.id) AS df '
			|| 'FROM facts f CROSS JOIN LATERAL jsonb_to_recordset(f.items[''entries'']) AS e(cat text, score float8) '
			|| 'WHERE f.deleted_at IS NULL AND f.event_date BETWEEN DATE ''2025-01-10'' AND DATE ''2025-03-25'' '
			|| 'AND f.foreign_id IN (SELECT foreign_id FROM key_sets WHERE deleted_at IS NULL AND set_id = 1) '
			|| 'GROUP BY e.cat ORDER BY e.cat');
		PERFORM w2_assert_eq(tag || ':scope_route',
			'SELECT id, foreign_id, value_num FROM facts '
			|| 'WHERE deleted_at IS NULL AND foreign_id IN (SELECT foreign_id FROM key_sets WHERE deleted_at IS NULL AND set_id = 1) '
			|| 'AND value_num >= 55 ORDER BY id LIMIT 30');

		RETURN tag || ':ok';
	END $$;
}

teardown
{
	DROP FUNCTION w2_check_all(text);
	DROP FUNCTION w2_assert_eq(text, text);
	DROP TABLE orders_tbl, facts, key_sets, dim_a;
}

session s_rr
setup
{
	SET max_parallel_workers_per_gather = 0;
	SET jit = off;
	SET TimeZone = 'UTC';
}
step rr_begin { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) > 0 AS pinned FROM facts; }
step rr_check { SELECT w2_check_all('rr'); }
step rr_end   { COMMIT; }

session s_dml
setup
{
	SET sift.async_maintenance = off;
	SET max_parallel_workers_per_gather = 0;
	SET jit = off;
	SET TimeZone = 'UTC';
}
step dml_begin_mix {
	BEGIN;
	-- Disjoint non-agg column update (exercises SEC_AGG_TOTALS bloom + col_delta remap)
	UPDATE facts SET label = 'lbl_upd' WHERE id IN (5, 29, 101, 205);
	-- Chained UPDATE -> UPDATE -> DELETE on same rows (col_delta TID remap chain)
	UPDATE facts SET value_num = value_num + 11 WHERE id IN (7, 14);
	UPDATE facts SET counter_a = counter_a + 2 WHERE id = 7;
	DELETE FROM facts WHERE id = 14;
	-- Predicate enter & leave + measure update + deleted_at toggle
	UPDATE facts SET status = CASE WHEN status = 'on' THEN 'off' ELSE 'on' END,
	                 value_num = value_num + 17,
	                 counter_a = counter_a + 3
	WHERE id IN (10, 15, 20, 25, 42, 77);
	UPDATE facts SET deleted_at = CASE WHEN deleted_at IS NULL THEN TIMESTAMPTZ '2025-02-05 00:00:00+00' ELSE NULL END
	WHERE id IN (29, 30, 58, 59);
	-- Deletes including wiping a member in window
	DELETE FROM facts WHERE id IN (12, 36, 60, 84) OR (foreign_id = 5 AND event_date BETWEEN DATE '2025-02-01' AND DATE '2025-03-15');
	-- New inserts across existing & newly added scope members
	INSERT INTO facts VALUES
		(9001, 6, 2, DATE '2025-02-14', 'on', 'k1', 9, 88, 'lbl_new',
		 jsonb_build_object('m0', 5.5, 'm1', 8.5),
		 jsonb_build_object('entries', jsonb_build_array(
			jsonb_build_object('cat', 'c0', 'score', 8.0),
			jsonb_build_object('cat', 'c9', 'score', 2.5)
		 )), NULL),
		(9002, 25, 1, DATE '2025-02-18', 'on', 'k2', 4, 72, 'lbl_new',
		 jsonb_build_object('m0', 3.0, 'm1', 9.0),
		 jsonb_build_object('entries', jsonb_build_array(
			jsonb_build_object('cat', 'c1', 'score', 6.0)
		 )), NULL);
	-- Pair table edits (add new member 25 to set 1, soft-delete member 2 from set 1)
	INSERT INTO key_sets VALUES (1, 25, NULL);
	UPDATE key_sets SET deleted_at = TIMESTAMPTZ '2025-03-01 00:00:00+00' WHERE set_id = 1 AND foreign_id = 2;
	-- Lookup table edit
	UPDATE dim_a SET label = 'grp_mut' WHERE foreign_id IN (1, 6, 25);
	-- sift_table AM live-delta updates + deletes + inserts
	UPDATE orders_tbl SET label = 'ol_upd' WHERE id IN (10, 20, 30);
	UPDATE orders_tbl SET value_num = value_num + 25 WHERE id IN (15, 25, 35);
	DELETE FROM orders_tbl WHERE id IN (40, 50, 60);
	INSERT INTO orders_tbl VALUES (9001, 2, 77, 'ol_new'), (9002, 3, 88, 'ol_new');
}
step dml_self_check { SELECT w2_check_all('dml'); }
step dml_sp_rollback {
	SAVEPOINT sp1;
	UPDATE facts SET value_num = value_num + 500, label = 'lbl_sp' WHERE id IN (5, 7, 10, 33, 9001);
	DELETE FROM facts WHERE id IN (11, 22, 9002);
	INSERT INTO key_sets VALUES (1, 26, NULL);
	UPDATE dim_a SET label = 'grp_sp' WHERE foreign_id = 3;
	UPDATE orders_tbl SET value_num = value_num + 999 WHERE id IN (10, 15, 9001);
	DELETE FROM orders_tbl WHERE id IN (70, 9002);
	ROLLBACK TO SAVEPOINT sp1;
	RELEASE SAVEPOINT sp1;
}
step dml_commit   { COMMIT; }
step dml_rollback { ROLLBACK; }

session s_rc
setup
{
	SET max_parallel_workers_per_gather = 0;
	SET jit = off;
	SET TimeZone = 'UTC';
}
step rc_check { SELECT w2_check_all('rc'); }
step rc_par_check {
	SET LOCAL max_parallel_workers_per_gather = 2;
	SET LOCAL parallel_tuple_cost = 0;
	SET LOCAL parallel_setup_cost = 0;
	SET LOCAL min_parallel_table_scan_size = 0;
	SELECT w2_check_all('rc_par');
}

session s_maint
setup
{
	SET sift.async_maintenance = off;
	SET client_min_messages = warning;
}
step maint_all {
	DO $$
	BEGIN
		PERFORM sift.maintain('facts_col');
		PERFORM sift.maintain('facts_pa_scalar');
		PERFORM sift.maintain('facts_pa_part');
		PERFORM sift.maintain('facts_pa_map');
		PERFORM sift.maintain('facts_pa_two');
		PERFORM sift.maintain('facts_scope');
		PERFORM sift.maintain('orders_tbl');
		PERFORM sift.maintain('orders_tbl_pa');
	END $$;
}
step vac_all { VACUUM facts, orders_tbl; }

# 1. Uncommitted DML + self-read + savepoint rollback + self-read + full ROLLBACK: RR, RC, and writer all stay exact
permutation rr_begin rr_check dml_begin_mix dml_self_check rr_check rc_check dml_sp_rollback dml_self_check rr_check rc_check dml_rollback rr_check rc_check rr_end rc_par_check

# 2. Uncommitted DML + savepoint rollback + COMMIT + concurrent maintain() & VACUUM while RR is still open
permutation rr_begin rr_check dml_begin_mix rr_check rc_check dml_sp_rollback dml_commit rr_check rc_check maint_all vac_all rr_check rc_check rr_end rc_par_check

-- A semi join (EXISTS, IN) that PostgreSQL plans as the inner join of the distinct join keys of its right side: the scan makes them distinct (a group-by of the keys under the
-- conditions of the right side) and the hash join takes them from it. Every query runs with and without the scan: the rows must be the same. The keys have NULLs and duplicates,
-- a condition leaves none, a key is of another type than the column it is compared with, two keys join, and an EXISTS holds another EXISTS; then the same on parallel plans.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
-- Format 2.0: the plans printed are its costs' choices; the rows agree on either format
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE dims (id int PRIMARY KEY, big_id bigint NOT NULL, quota int, region text) WITH (autovacuum_enabled = false);
INSERT INTO dims SELECT i, i, i % 7, 'r' || i % 5 FROM generate_series(1, 2000) i;
CREATE TABLE flags (dim_id int, on_hold bool) WITH (autovacuum_enabled = false);
INSERT INTO flags SELECT i * 3, i % 2 = 0 FROM generate_series(1, 300) i;
CREATE TABLE events (id int PRIMARY KEY, dim_id int, status text, d date, amount int) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT g, CASE WHEN g % 53 = 0 THEN NULL ELSE 1 + (hashint4(g) & 2147483647) % 1800 END, CASE WHEN g % 4 = 0 THEN 'paid' ELSE 'open' END,
	date '2026-01-01' + g % 200, g % 7 FROM generate_series(1, 48000) g;
CREATE INDEX events_col ON events USING sift_col (id, dim_id, status, d, amount) WITH (key_cut = 'dim_id');
VACUUM (FREEZE, ANALYZE) dims, flags, events;

-- the plan: the distinct keys of the scan under a join that is not a semi join, the scan that joins the dimension itself (Lookup Joins), PostgreSQL's own distinct step, or the semi join itself
CREATE FUNCTION plan_of(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; scan bool := false; keys bool := false; joins bool := false; semi bool := false;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		scan := scan OR l ~ 'Custom Scan \(Sift Aggregate\)';
		keys := keys OR l ~ 'Group Key:';
		joins := joins OR l ~ 'Lookup Joins:';
		semi := semi OR l ~ 'Semi Join';
	END LOOP;
	RETURN CASE WHEN scan AND joins THEN 'joined in the scan' WHEN scan AND keys AND NOT semi THEN 'distinct keys of the scan' WHEN semi THEN 'semi join' ELSE 'normal' END;
END $$;
-- the plan, the rows (the first ones, sorted) and the rows they differ by from the plan without the scan
CREATE FUNCTION check_semi(q text) RETURNS TABLE (plan text, answer text, differences bigint) LANGUAGE plpgsql AS $$
BEGIN
	plan := plan_of(q);
	differences := sift_helpers.agg_check(q);
	EXECUTE format('SELECT count(*) || '': '' || left(string_agg(x::text, '' '' ORDER BY x::text), 60) FROM (%s) x', q) INTO answer;
	RETURN NEXT;
END $$;

-- the keys of the paid events of June on: 1547 of the 2000 dimensions
SELECT * FROM check_semi($q$SELECT count(*) FROM dims e WHERE EXISTS (SELECT 1 FROM events v WHERE v.dim_id = e.id AND v.status = 'paid' AND v.d >= '2026-06-01')$q$);
SELECT * FROM check_semi($q$SELECT e.region, count(*), sum(e.quota) FROM dims e WHERE e.id IN (SELECT dim_id FROM events WHERE status = 'paid' AND d >= '2026-06-01') GROUP BY 1$q$);
SELECT * FROM check_semi($q$SELECT e.id FROM dims e WHERE EXISTS (SELECT 1 FROM events v WHERE v.dim_id = e.id AND v.amount = 3 AND v.d BETWEEN '2026-05-01' AND '2026-05-03')$q$);
-- a NULL key joins nothing: the keys of the events with no dimension
SELECT * FROM check_semi($q$SELECT count(*) FROM dims e WHERE EXISTS (SELECT 1 FROM events v WHERE v.dim_id = e.id AND v.id % 53 = 0)$q$);
-- a condition no event passes: no key
SELECT * FROM check_semi($q$SELECT count(*) FROM dims e WHERE EXISTS (SELECT 1 FROM events v WHERE v.dim_id = e.id AND v.d >= '2100-01-01')$q$);
-- a key of another type than the column it is compared with, and two keys
SELECT * FROM check_semi($q$SELECT count(*) FROM dims e WHERE EXISTS (SELECT 1 FROM events v WHERE v.dim_id = e.big_id AND v.status = 'paid' AND v.d >= '2026-06-01')$q$);
SELECT * FROM check_semi($q$SELECT count(*) FROM dims e WHERE EXISTS (SELECT 1 FROM events v WHERE v.dim_id = e.id AND v.amount = e.quota AND v.d >= '2026-06-01')$q$);
-- the group-by, order and limit of the statement are not those of the keys
SELECT * FROM check_semi($q$SELECT e.region, count(*) FROM dims e WHERE e.id IN (SELECT dim_id FROM events WHERE status = 'paid' AND d >= '2026-06-01') GROUP BY 1 LIMIT 5$q$);
SELECT * FROM check_semi($q$SELECT e.region, count(*) FROM dims e WHERE e.id IN (SELECT dim_id FROM events WHERE status = 'paid' AND d >= '2026-06-01') GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 2$q$);
SELECT * FROM check_semi($q$SELECT e.region, e.quota, count(*) FROM dims e WHERE e.id IN (SELECT dim_id FROM events WHERE status = 'paid' AND d >= '2026-06-01')
	GROUP BY GROUPING SETS ((1), (2), ()) ORDER BY 1, 2$q$);
SELECT * FROM check_semi($q$SELECT e.id FROM dims e WHERE EXISTS (SELECT 1 FROM events v WHERE v.dim_id = e.id AND v.status = 'paid' AND v.d >= '2026-06-01') ORDER BY 1 LIMIT 5$q$);
-- an EXISTS in an EXISTS, and the NOT EXISTS (an anti join, never made distinct)
SELECT * FROM check_semi($q$SELECT count(*) FROM dims e WHERE EXISTS (SELECT 1 FROM events v WHERE v.dim_id = e.id AND v.d >= '2026-06-01'
	AND EXISTS (SELECT 1 FROM flags f WHERE f.dim_id = v.dim_id AND f.on_hold))$q$);
SELECT * FROM check_semi($q$SELECT count(*) FROM dims e WHERE NOT EXISTS (SELECT 1 FROM events v WHERE v.dim_id = e.id AND v.status = 'paid' AND v.d >= '2026-06-01')$q$);

-- parallel plans: the same rows
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT answer, differences FROM check_semi($q$SELECT count(*) FROM dims e WHERE EXISTS (SELECT 1 FROM events v WHERE v.dim_id = e.id AND v.status = 'paid' AND v.d >= '2026-06-01')$q$);
SELECT answer, differences FROM check_semi($q$SELECT e.region, count(*) FROM dims e WHERE e.id IN (SELECT dim_id FROM events WHERE d >= '2026-03-01') GROUP BY 1$q$);
SELECT answer, differences FROM check_semi($q$SELECT count(*) FROM dims e WHERE EXISTS (SELECT 1 FROM events v WHERE v.dim_id = e.id AND v.d >= '2100-01-01')$q$);
RESET max_parallel_workers_per_gather;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;

DROP FUNCTION check_semi(text);
DROP FUNCTION plan_of(text);
DROP TABLE dims, flags, events;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift;

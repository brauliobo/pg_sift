# A Sift Aggregate that expands a list, run by a REPEATABLE READ transaction after another session committed rows and wrote them out as a new part: the
# verdict that a settled part needs no heap visibility check belongs to that part alone, so the rows of the new part are still checked and none is counted.
# requires: build col

setup
{
	CREATE TABLE iso_up (id int PRIMARY KEY, doc jsonb) WITH (autovacuum_enabled = off);
	INSERT INTO iso_up SELECT i, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('k', 'k' || i % 3, 'v', 1))) FROM generate_series(1, 3000) i;
	CREATE INDEX iso_up_col ON iso_up USING sift_col (id, doc) WITH (paths = 'doc.items[].k astext, doc.items[].v float8');
}

setup
{
	VACUUM (FREEZE, ANALYZE) iso_up;
}

# later rows go to new heap pages: the pages of the first part stay all-visible
setup
{
	ALTER TABLE iso_up SET (fillfactor = 10);
}

teardown
{
	DROP TABLE iso_up;
}

session s1
setup		{ SET max_parallel_workers_per_gather = 0; SET seq_page_cost = 1000; SET random_page_cost = 1000; }
step s1begin	{ BEGIN ISOLATION LEVEL REPEATABLE READ; }
step s1plan	{ EXPLAIN (COSTS OFF) SELECT e ->> 'k' AS k, count(*) AS n FROM iso_up, jsonb_array_elements(doc -> 'items') e GROUP BY 1 ORDER BY 1; }
step s1read	{ SELECT e ->> 'k' AS k, count(*) AS n FROM iso_up, jsonb_array_elements(doc -> 'items') e GROUP BY 1 ORDER BY 1; }
step s1end	{ COMMIT; }

session s2
step s2add	{ INSERT INTO iso_up SELECT i, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('k', 'k' || i % 3, 'v', 1))) FROM generate_series(3001, 6000) i; }
step s2part	{ SELECT count(*) > 0 AS maintained FROM sift.maintain('iso_up_col'); }

permutation s1begin s1plan s1read s2add s2part s1read s1end s1read

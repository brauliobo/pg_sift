-- The caches a scope read keeps across statements (col/f2/scope/hot_cache.c, probe_cache.c, tid_memo.c, over_cache.c, pairs.c, route.c on core/cache_slot.c)
-- under a budget too small for them, and with every ask for room dropping all that nobody pins (sift._test_cache_stress): an entry a read holds is pinned, so
-- the summary answers as the join does while the caches evict, invalidate and replace around it, and an error leaves no entry pinned.
-- Every query runs with the node and without it (sift.enable_agg): the first word compares the answers, the second says the stored summary answered or the join did.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE sg (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
-- group 9 holds every one of 6000 members: a probe of its pairs passes the 4096 edges after which it weighs the members against the summary
INSERT INTO sg SELECT e, 1 + e % 4 FROM generate_series(1, 6000) e;
INSERT INTO sg SELECT e, 9 FROM generate_series(1, 6000) e;
CREATE TABLE sf (id int PRIMARY KEY, entity_id int NOT NULL, event_date timestamptz NOT NULL, m jsonb NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO sf SELECT i, 1 + (i * 37) % 6000, timestamptz '2024-01-01 00:00:00+00' + (i % 120) * interval '1 day',
	CASE WHEN i % 13 = 0 THEN '{"b": 1}'::jsonb ELSE jsonb_build_object('a', (i % 21) * 0.5) END
FROM generate_series(1, 20000) i;
VACUUM (FREEZE, ANALYZE) sf, sg;
SET sift.test_limits = 'f2_granule_rows=256,rowbuf_rows=8000';
CREATE INDEX sf_col ON sf USING sift_col (id, entity_id, event_date, m) WITH (key_order = 'entity_id, event_date', paths = 'm.* float8',
	buckets = 'm.*: [6.0, 8.0]', scope = 'group_id: entity_id -> sg(entity_id, group_id)', track_changes = 'ctid');
VACUUM sf;
RESET sift.test_limits;

-- dirty parts (dead rows of the base parts: the DV mini-deltas and the granules of the pending deletes) and unmerged level-0 slabs (the slab mini-deltas)
DELETE FROM sf WHERE id % 97 = 0;
UPDATE sf SET m = jsonb_build_object('a', 7.5) WHERE id % 89 = 0;
INSERT INTO sf SELECT 20000 + i, 1 + (i * 13) % 6000, timestamptz '2024-03-01 00:00:00+00' + (i % 30) * interval '1 day', jsonb_build_object('a', (i % 17) * 0.5)
FROM generate_series(1, 600) i;

CREATE FUNCTION answer(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE r jsonb;
BEGIN
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO r;
	RETURN r;
END $$;
CREATE FUNCTION stored(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb; p jsonb;
BEGIN
	SET LOCAL sift.enable_agg = on;
	a := answer(q);
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO p;
	SET LOCAL sift.enable_agg = off;
	b := answer(q);
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERENT' ELSE 'same' END) || ' ' ||
		(CASE WHEN jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored summary" || @ == "Stored Top-N")') THEN 'stored' ELSE 'join' END);
END $$;

CREATE TABLE forms (n int, label text, q text);
INSERT INTO forms VALUES
  (1, 'bins',     $q$SELECT count(*), count(*) FILTER (WHERE (f.m->>'a')::float8 >= 8.0), count(*) FILTER (WHERE (f.m->>'a')::float8 < 6.0), count(*) FILTER (WHERE (f.m->>'a')::float8 IS NULL) FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = $K$q$),
  (2, 'sums',     $q$SELECT count(*), sum((f.m->>'a')::float8), min((f.m->>'a')::float8), max((f.m->>'a')::float8) FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = $K$q$),
  (3, 'month',    $q$SELECT count(*), sum((f.m->>'a')::float8) FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = $K AND f.event_date >= '2024-03-01' AND f.event_date < '2024-04-01'$q$),
  (4, 'newest',   $q$SELECT f.id, f.event_date FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = $K ORDER BY f.event_date DESC, f.id DESC LIMIT 5$q$),
  -- a fact predicate the summary does not hold: the scan of the members of the key (their pairs probed, the granules routed)
  (5, 'members',  $q$SELECT count(*), sum((f.m->>'a')::float8) FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = $K AND f.id % 3 = 0$q$);

-- C-01. A fresh backend under a budget of 64 kB: each read fills and evicts the caches of the others, twice (the second time from what the first kept)
\connect
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.backend_cache_kb = 64;
SELECT r AS round, k, n, label, stored(replace(q, '$K', k::text)) AS outcome FROM forms, (VALUES (1), (2)) v(k), generate_series(1, 2) r ORDER BY r, k, n;

-- C-02. Every ask for room drops all that nobody pins: a slab or DV mini-delta, a probe's members, a granule memo the read walks stays until it is done
\connect
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SELECT sift._test_cache_stress(true) AS stress;
SELECT r AS round, k, n, label, stored(replace(q, '$K', k::text)) AS outcome FROM forms, (VALUES (2), (9)) v(k), generate_series(1, 2) r ORDER BY r, k, n;

-- C-03. A change of the pairs and of the rows between reads invalidates the entries the next read would have found; the read after it answers the new rows
DELETE FROM sg WHERE group_id = 2 AND entity_id % 5 = 0;
DELETE FROM sf WHERE id % 89 = 1;
INSERT INTO sf SELECT 30000 + i, 1 + (i * 11) % 6000, timestamptz '2024-03-15 00:00:00+00', jsonb_build_object('a', 9.5) FROM generate_series(1, 50) i;
SELECT k, n, label, stored(replace(q, '$K', k::text)) AS outcome FROM forms, (VALUES (2), (9)) v(k) ORDER BY k, n;
SELECT sift._test_cache_stress(false) AS stress;

-- C-04. A statement that fails after its reads took their entries leaves none of them pinned: DISCARD ALL then drops every scope entry of the backend
SELECT sum(1 / (f.id - f.id)) FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = 1;
SELECT stored(replace(q, '$K', '1')) AS outcome FROM forms WHERE n = 2;
DISCARD ALL;
SELECT name, coalesce(bytes_used, 0) AS bytes FROM sift.cache_stats('backend') WHERE name IN ('scope_hot', 'scope_reader', 'scope_pairs', 'scope_tid_memo', 'scope_exclusions') ORDER BY name;

-- C-05. A smaller budget holds from the next statement on. The reads take the pairs and the headers first, so those are the oldest and go first: with none of them left the others follow
\connect
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SELECT count(*) AS same FROM forms, (VALUES (1), (9)) v(k) WHERE stored(replace(q, '$K', k::text)) LIKE 'same %';
SELECT sum(bytes_used) > 64 * 1024 AS holds_more FROM sift.cache_stats('backend');
SET sift.backend_cache_kb = 64;
SELECT count(*) AS found FROM sf WHERE entity_id = 1;
SELECT count(*) AS found FROM sf WHERE entity_id = 2;
SELECT sum(bytes_used) <= 64 * 1024 AS within_budget FROM sift.cache_stats('backend');
RESET sift.backend_cache_kb;

DROP TABLE forms, sf, sg;
DROP FUNCTION stored(text), answer(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;

CREATE EXTENSION dblink;
SET client_min_messages = warning;
SELECT current_setting('sift.test_create_format1') AS format1 \gset
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET seq_page_cost = 100;
SET jit = off;
CREATE TABLE t_dims (id int PRIMARY KEY, etype text);
INSERT INTO t_dims VALUES (1, 'a'), (2, 'b'), (3, NULL);
CREATE TABLE t_facts (id int PRIMARY KEY, entity_id int, event_date date, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO t_facts
SELECT i, 1 + (i / 11 % 3), date '2025-01-01' + (i / 401 % 88),
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('cat', 'c' || i % 15, 'sub', 's' || i % 7, 'score', i % 9),
           jsonb_build_object('cat', 'missing', 'sub', 's1', 'score', 2),
           jsonb_build_object('cat', 'c1', 'sub', NULL, 'score', 3),
           jsonb_build_object('cat', NULL, 'sub', 's1', 'score', 4),
           jsonb_build_object('cat', 'unscored', 'sub', 's1', 'score', NULL)))
FROM generate_series(1, 26000) i;
CREATE TABLE t_lmap (
  id bigserial UNIQUE NOT NULL, etype text, cat text, sub text,
  priority int NOT NULL, mapped_cat text, sub_ids int[]
) WITH (autovacuum_enabled = false);
INSERT INTO t_lmap (etype, cat, sub, priority, mapped_cat, sub_ids)
SELECT k, 'c' || c, 's' || s, p, CASE WHEN p = 3 THEN NULL ELSE k || c || '_' || s || '_' || p END,
       CASE WHEN p = 0 THEN ARRAY[1] ELSE NULL END
FROM unnest(ARRAY['a', 'b']) k, generate_series(0, 14) c, generate_series(0, 6) s, generate_series(0, 3) p
WHERE (c + s) % 3 <> 0;
INSERT INTO t_lmap (etype, cat, sub, priority, mapped_cat, sub_ids)
SELECT 'z', 'c' || i, 'pad', 1, 'padding', NULL FROM generate_series(1, 50000) i;
CREATE UNIQUE INDEX t_lmap_probe ON t_lmap (etype, cat, sub, priority);
VACUUM (FREEZE, ANALYZE) t_dims, t_facts, t_lmap;
CREATE INDEX t_facts_col ON t_facts USING sift_col (id, entity_id, event_date, doc)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.mapped_cat astext, doc.items[]{cat astext, sub astext, score float8}',
      buckets = 'doc.items[].score: [3.0, 6.0]');


CREATE FUNCTION pg_temp.lookup_query(lo date, hi date, payload text DEFAULT 'mapped_cat') RETURNS text LANGUAGE sql AS $$
  SELECT format($query$
    SELECT m.mapped_cat, count(*) AS n
      FROM t_facts f JOIN t_dims d ON d.id = f.entity_id
      CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') e(cat text, sub text, score float8)
      LEFT JOIN LATERAL (
        SELECT %s AS mapped_cat FROM t_lmap
        WHERE sub = e.sub AND etype = d.etype AND cat = e.cat AND mapped_cat IS NOT NULL
          AND coalesce(sub_ids, '{}') = '{}' AND NOT jsonb_exists(f.doc, 'mapped_cat')
        ORDER BY priority LIMIT 1
      ) m ON true
      WHERE f.event_date >= %L::date AND f.event_date < %L::date AND e.score IS NOT NULL
      GROUP BY m.mapped_cat
  $query$, payload, lo, hi)
$$;

CREATE FUNCTION pg_temp.probes(
  q text, only_scan text DEFAULT NULL, workers int DEFAULT NULL, idx text DEFAULT 't_lmap_probe'
) RETURNS int LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  RETURN (SELECT sum(coalesce((i ->> 'Index Searches')::int, (i ->> 'Actual Loops')::int))
    FROM jsonb_path_query(plan, 'strict $.** ? (@."Index Name" == $idx)', jsonb_build_object('idx', idx)) i
    WHERE (only_scan IS NULL OR i ->> 'Node Type' = only_scan)
      AND (workers IS NULL OR jsonb_path_exists(plan, 'strict $.** ? (@."Workers Planned" == $workers)',
                                               jsonb_build_object('workers', workers))));
END
$$;

CREATE FUNCTION pg_temp.parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb;
BEGIN
  q := 'SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (' || q || ') r';
  SET LOCAL sift.enable_agg = on;
  EXECUTE q INTO a;
  SET LOCAL sift.enable_agg = off;
  EXECUTE q INTO b;
  SET LOCAL sift.enable_agg = on;
  RETURN a IS NOT DISTINCT FROM b;
END
$$;


SELECT pg_temp.lookup_query('2025-01-01', '2025-01-02') AS q,
       pg_temp.lookup_query('2025-01-01', '2025-01-03') AS wider,
       pg_temp.lookup_query('2025-01-01', '2025-01-02', 'mapped_cat COLLATE "C"') AS collation_q,
       pg_temp.lookup_query('2025-01-01', '2025-01-02',
         $$mapped_cat || (timestamptz '2025-01-01 20:00+00'::date)::text$$) AS stable_q
\gset

\pset format unaligned
SELECT format('SELECT mapped_cat, sum(n), count(DISTINCT arm) FROM
    (SELECT 0 AS arm, a.* FROM (%s) a UNION ALL SELECT 1 AS arm, b.* FROM (%s) b) u GROUP BY mapped_cat',
    :'q', :'q') AS multi \gset
SELECT pg_temp.probes(:'q') AS one_arm \gset
SELECT :one_arm > 0 AND pg_temp.probes(:'q') = :one_arm AND pg_temp.parity(:'q') AS without_journal;
SELECT pg_temp.probes(:'multi') = :one_arm AND pg_temp.parity(:'multi') AS statement_shared;
SELECT pg_temp.probes(:'wider') AS all_probes \gset
SET sift.test_create_format1 = :'format1';
CREATE INDEX t_lmap_sift_journal ON t_lmap USING sift_col (id) WITH (track_changes = 'id');
CREATE TABLE t_link (id int PRIMARY KEY, entity_id bigint NOT NULL);
INSERT INTO t_link VALUES (1, 1);
CREATE INDEX t_link_col ON t_link USING sift_col (id, entity_id) WITH (connect = 'entity_id -> t_lmap(id)');
SELECT stamp = 'ok' AS journal FROM sift.col_connection_state('t_lmap_sift_journal');

SELECT pg_temp.probes(:'multi') = :one_arm AS cold;
SELECT pg_temp.probes(:'multi') = 0 AS warm;
SELECT pg_temp.probes(:'wider') AS new_probes \gset
SELECT :new_probes > 0 AND :new_probes < :all_probes AS only_new_keys;
SELECT pg_temp.probes(:'wider') = 0 AND pg_temp.parity(:'wider') AS warm_wider;

SET sift.backend_cache_kb = 0;
SELECT pg_temp.probes(:'q') > 0 AND pg_temp.parity(:'q') AS budget_zero;
RESET sift.backend_cache_kb;
-- Shared keyed entries survive a per-session backend_cache_kb = 0 toggle.
SELECT pg_temp.probes(:'q') = 0 AS budget_restored;
SELECT pg_temp.probes(:'q') = 0 AS warm_restored;

SET sift.enable_dim_cache = off;
SELECT pg_temp.probes(:'q') > 0 AS cache_disabled;
RESET sift.enable_dim_cache;
SET search_path = pg_catalog, public;
SET TimeZone = 'Pacific/Kiritimati';
SELECT pg_temp.probes(:'q') = 0 AND pg_temp.parity(:'stable_q') AS session_state;
RESET search_path;
RESET TimeZone;
SELECT pg_temp.parity(:'stable_q') AS timezone_reset;
SELECT pg_temp.probes(:'collation_q') > 0 AS collation_cold;
SELECT pg_temp.probes(:'collation_q') = 0 AND pg_temp.parity(:'collation_q') AS collation_warm;

INSERT INTO t_lmap (etype, cat, sub, priority, mapped_cat) VALUES ('a', 'missing', 's1', 1, 'new');
SELECT pg_temp.probes(:'q') > 0 AND pg_temp.parity(:'q') AS inserted;
SELECT pg_temp.probes(:'q') = 0 AS warm_insert;
BEGIN;
UPDATE t_lmap SET mapped_cat = 'updated' WHERE cat = 'missing';
SELECT n_tup_hot_upd > 0 AS hot_update FROM pg_stat_xact_user_tables WHERE relid = 't_lmap'::regclass;
SELECT pg_temp.probes(:'q') > 0 AND pg_temp.parity(:'q') AS own_hot_update;
COMMIT;
SELECT pg_temp.probes(:'q') > 0 AND pg_temp.parity(:'q') AS updated;
DELETE FROM t_lmap WHERE cat = 'missing';
SELECT pg_temp.probes(:'q') > 0 AND pg_temp.parity(:'q') AS deleted;
SELECT pg_temp.probes(:'q') = 0 AS warm_delete;

BEGIN;
UPDATE t_lmap SET mapped_cat = 'in transaction' WHERE etype = 'a' AND cat = 'c0';
INSERT INTO t_lmap (etype, cat, sub, priority, mapped_cat) VALUES ('b', 'missing', 's1', 1, 'in transaction');
DELETE FROM t_lmap WHERE etype = 'b' AND cat = 'c0';
SELECT pg_temp.probes(:'q') > 0 AND pg_temp.parity(:'q') AS own_writes;
ROLLBACK;
SELECT pg_temp.parity(:'q') AS rolled_back;

SELECT dblink_connect('writer', format('dbname=%L user=%L port=%L host=%L',
  current_database(), current_user, current_setting('port'), current_setting('unix_socket_directories')));
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT pg_temp.probes(:'q') = 0 AS old_snapshot_warm;
SELECT dblink_exec('writer', $$UPDATE t_lmap SET mapped_cat = 'concurrent' WHERE etype = 'a' AND cat = 'c1'$$);
SELECT pg_temp.parity(:'q') AS old_snapshot_same;
COMMIT;
SELECT pg_temp.probes(:'q') > 0 AND pg_temp.parity(:'q') AS new_snapshot_same;
SELECT dblink_disconnect('writer');

SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
ALTER TABLE t_facts SET (parallel_workers = 2);
SELECT pg_temp.probes(:'wider', workers => 2) > 0 AND pg_temp.parity(:'wider') AS pw2_new_keys;
SELECT pg_temp.probes(:'wider', workers => 2) = 0 AS pw2_warm;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;

DROP INDEX t_lmap_probe;
CREATE UNIQUE INDEX t_lmap_probe ON t_lmap (etype, cat, sub, priority) INCLUDE (mapped_cat, sub_ids);
VACUUM (FREEZE, ANALYZE) t_lmap;
SELECT pg_temp.probes(:'q', 'Index Only Scan') > 0 AS covering_cold;
SELECT pg_temp.probes(:'q', 'Index Only Scan') = 0 AND pg_temp.parity(:'q') AS covering_warm;

ALTER TABLE t_lmap ADD COLUMN tag int DEFAULT 1;
SELECT pg_temp.probes(:'q') > 0 AND pg_temp.parity(:'q') AS altered;
ALTER TABLE t_lmap ALTER COLUMN id DROP NOT NULL;
SELECT pg_temp.probes(:'q') > 0 AS nullable_cold;
SELECT (pg_temp.probes(:'q') = 0) = (NOT :'format1'::bool) AND pg_temp.parity(:'q') AS nullable_journal;
ALTER TABLE t_lmap ALTER COLUMN id SET NOT NULL;
TRUNCATE t_lmap;
SELECT pg_temp.parity(:'q') AS truncated;
INSERT INTO t_lmap (etype, cat, sub, priority, mapped_cat)
SELECT 'a', 'c' || i % 15, 's' || i % 7, i, 'mapped' FROM generate_series(1, 5000) i;
ANALYZE t_lmap;
SELECT pg_temp.parity(:'q') AS refilled;
DROP TABLE t_link;
DROP INDEX t_lmap_sift_journal;
SELECT pg_temp.probes(:'q') > 0 AND pg_temp.probes(:'q') > 0 AND pg_temp.parity(:'q') AS dropped_journal;

-- Fail after adding a key to an unpublished cache, then repeat with a published cache.
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
CREATE FUNCTION pg_temp.probe_compare(a int, b int) RETURNS int LANGUAGE plpgsql IMMUTABLE STRICT AS $$
BEGIN
  IF a = 99 OR b = 99 THEN RAISE division_by_zero; END IF;
  RETURN btint4cmp(a, b);
END $$;
CREATE OPERATOR CLASS probe_int_ops FOR TYPE int USING btree AS
  OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >,
  FUNCTION 1 pg_temp.probe_compare(int, int);
CREATE TABLE probe_fact (id int PRIMARY KEY, doc jsonb);
INSERT INTO probe_fact VALUES (0, '[{"k":2}]'), (1, '[{"k":1}]'), (2, '[{"k":1},{"k":99}]');
CREATE INDEX probe_fact_col ON probe_fact USING sift_col (id, doc) WITH (paths = 'doc[]{k int4}');
CREATE TABLE probe_dim (id int PRIMARY KEY, k int, payload int);
INSERT INTO probe_dim VALUES (1, 1, 2), (2, 2, 3);
CREATE UNIQUE INDEX probe_dim_k ON probe_dim (k probe_int_ops);
CREATE INDEX probe_dim_col ON probe_dim USING sift_col (id) WITH (track_changes = 'id');
CREATE TABLE probe_link (id int, dim_id int NOT NULL);
CREATE INDEX probe_link_col ON probe_link USING sift_col (id, dim_id) WITH (connect = 'dim_id -> probe_dim(id)');
VACUUM (FREEZE, ANALYZE) probe_fact, probe_dim, probe_link;

SELECT $q$
SELECT m.v, count(*) AS n
FROM probe_fact f
CROSS JOIN LATERAL jsonb_to_recordset(f.doc) e(k int)
LEFT JOIN LATERAL (SELECT payload AS v FROM probe_dim WHERE k = e.k LIMIT 1) m ON true
WHERE f.id >= %s AND f.id <= %s
GROUP BY m.v ORDER BY m.v
$q$ AS probe_template \gset
SELECT format(:'probe_template', 0, 0) AS seed_probe,
       format(:'probe_template', 1, 1) AS good_probe,
       format(:'probe_template', 2, 2) AS bad_probe \gset

CREATE FUNCTION pg_temp.cold_abort(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE plan text;
BEGIN
  EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) ' || q INTO plan;
  IF plan NOT LIKE '%Sift Aggregate%' OR plan NOT LIKE '%probe_dim_k%' THEN
    RAISE EXCEPTION 'cold miss did not use the Sift lookup plan';
  END IF;
  BEGIN
    EXECUTE q;
  EXCEPTION WHEN division_by_zero THEN
    RETURN SQLSTATE;
  END;
  RETURN 'no error';
END $$;
BEGIN;
SELECT pg_temp.cold_abort(:'bad_probe') AS unpublished_abort;
SELECT pg_temp.probes(:'seed_probe', idx => 'probe_dim_k') = 1 AS seeded;
SELECT pg_temp.cold_abort(:'bad_probe') AS published_abort;
SELECT pg_temp.probes(:'good_probe', idx => 'probe_dim_k') = 1 AS recovered_cold;
:good_probe;
COMMIT;
SELECT pg_temp.probes(:'good_probe', idx => 'probe_dim_k') = 0 AS recovered_warm;

DROP TABLE probe_link, probe_dim, probe_fact;
DROP OPERATOR CLASS probe_int_ops USING btree;
DROP OPERATOR FAMILY probe_int_ops USING btree;
RESET sift.agg_force;

DROP TABLE t_lmap, t_dims, t_facts;
DROP EXTENSION dblink;

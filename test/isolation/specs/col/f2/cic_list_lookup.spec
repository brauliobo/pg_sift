# requires: col format_pin gates

setup
{
  CREATE EXTENSION IF NOT EXISTS pg_sift_test;
  CREATE TABLE cll_entity (id int PRIMARY KEY, class text);
  CREATE TABLE cll_lookup (id int PRIMARY KEY, class text, cat text, label text);
  CREATE TABLE cll_fact (id int, entity_id int, doc jsonb);
  CREATE INDEX cll_entity_journal ON cll_entity USING sift_col (id) WITH (track_changes = 'id');
  CREATE INDEX cll_lookup_journal ON cll_lookup USING sift_col (id) WITH (track_changes = 'id');
  CREATE INDEX cll_lookup_key ON cll_lookup (class, cat);
  INSERT INTO cll_entity VALUES (1, 'a'), (3, 'c');
  INSERT INTO cll_lookup VALUES (1, 'a', 'x', 'before'), (3, 'c', 'x', 'delete');
  INSERT INTO cll_fact SELECT g, 1 + g % 3, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', 'x', 'score', 8)))
    FROM generate_series(1, 384) g;
  CREATE VIEW cll_rollup AS
    SELECT l.label, count(*) AS n, sum(x.score) AS score
    FROM cll_fact f JOIN cll_entity e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS x(cat text, score float8)
    JOIN cll_lookup l ON l.class = e.class AND l.cat = x.cat
    GROUP BY l.label;
  CREATE FUNCTION cll_derived(regclass)
    RETURNS TABLE(label text, facts bigint, score float8, bins int[], current boolean, has_enum boolean)
    AS '$libdir/pg_sift', 'sift_test_derived_list' LANGUAGE C STRICT;
}
setup { VACUUM (FREEZE, ANALYZE) cll_entity, cll_lookup, cll_fact; }

teardown
{
  DROP VIEW cll_rollup;
  DROP FUNCTION cll_derived(regclass);
  DROP TABLE cll_fact, cll_lookup, cll_entity;
}

session builder
setup
{
  SET application_name = 'cll_builder';
  SET max_parallel_maintenance_workers = 0;
  SET sift.test_phase_gate = 1280;
}
step build
{
  CREATE INDEX CONCURRENTLY cll_index ON cll_fact USING sift_col (id, entity_id, doc)
  WITH (key_order = 'entity_id',
        paths = 'doc.items[].cat astext, doc.items[].score float8',
        list_lookup = 'doc.items: entity_id -> cll_entity(id, class) | cll_lookup(class, cat=cat) -> (label)');
}

session gate
step hold { SELECT pg_advisory_lock(1280 + sift._test_phase('SIFT_F2_GATE_BUILD_SCAN')); }
step locks
{
  SELECT p.phase = 'building index: scanning table' AS scanning,
         NOT EXISTS (SELECT FROM pg_locks
                     WHERE pid = p.pid AND granted AND mode = 'ShareLock'
                       AND relation IN ('cll_entity'::regclass, 'cll_lookup'::regclass)) AS no_share_lock
  FROM pg_stat_progress_create_index p JOIN pg_stat_activity a USING (pid)
  WHERE a.application_name = 'cll_builder';
}
step release { SELECT pg_advisory_unlock(1280 + sift._test_phase('SIFT_F2_GATE_BUILD_SCAN')); }

session writer
step warm
{
  UPDATE cll_entity SET class = class WHERE id = 1;
  UPDATE cll_lookup SET label = label WHERE id = 1;
}
step change_entity
{
  UPDATE cll_entity SET class = 'b' WHERE id = 1;
  INSERT INTO cll_entity VALUES (2, 'a');
  DELETE FROM cll_entity WHERE id = 3;
}
step change_lookup
{
  UPDATE cll_lookup SET label = 'updated' WHERE id = 1;
  INSERT INTO cll_lookup VALUES (2, 'b', 'x', 'inserted');
  DELETE FROM cll_lookup WHERE id = 3;
}
step current
{
  SELECT count(*) > 0 AND bool_and(current) AS derived_current FROM cll_derived('cll_index');
}
step verify
{
  SELECT count(*) AS problems FROM sift.check('cll_index', true);
  SELECT count(*) > 0 AS has_derived, count(*) FILTER (WHERE current) AS stale_accepted
    FROM cll_derived('cll_index');
  SET sift.enable_agg = off;
  CREATE TEMP TABLE cll_reference ON COMMIT DROP AS SELECT * FROM cll_rollup;
  SET sift.enable_agg = on;
  SELECT * FROM cll_rollup ORDER BY label;
  SELECT NOT EXISTS (TABLE cll_rollup EXCEPT ALL TABLE cll_reference)
     AND NOT EXISTS (TABLE cll_reference EXCEPT ALL TABLE cll_rollup) AS matches_postgresql;
}

permutation warm hold build locks change_entity change_lookup release verify
permutation warm hold build locks change_entity release verify
permutation warm hold build locks change_lookup release verify
permutation warm hold build locks release current

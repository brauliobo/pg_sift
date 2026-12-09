# requires: col format_pin

setup
{
  CREATE TABLE dl_entities (id int PRIMARY KEY, class text NOT NULL);
  CREATE TABLE dl_labels (id int PRIMARY KEY, class text, cat text, sub text, label text, detail text);
  CREATE TABLE dl_facts (
    id int PRIMARY KEY, entity_id int, event_date date, deleted_at timestamp,
    doc jsonb, kind_code text
  );
  CREATE INDEX dl_entities_journal ON dl_entities USING sift_col (id) WITH (track_changes = 'id');
  CREATE INDEX dl_labels_journal ON dl_labels USING sift_col (id) WITH (track_changes = 'id');
  CREATE INDEX dl_labels_key ON dl_labels (class, cat, sub);
  INSERT INTO dl_entities VALUES (1, 'a'), (2, 'a');
  INSERT INTO dl_labels VALUES (1, 'a', 'x', 'u', 'm', 'n'), (2, 'a', 'y', 'v', 'm', 'o'), (3, 'a', 'z', 'w', 'm', 'o');
  INSERT INTO dl_facts
  SELECT g + (e - 1) * 128, e, DATE '2025-01-01' + g * (1 + 2 * (e - 1)) / 5, NULL,
         jsonb_build_object('items',
           jsonb_build_array(jsonb_build_object('cat', 'x', 'sub', 'u', 'pol', 'yes', 'score', 8 + 2 * (g % 4)),
                             jsonb_build_object('cat', CASE WHEN g % 2 = 0 THEN 'y' ELSE 'z' END,
                                                'sub', CASE WHEN g % 2 = 0 THEN 'v' ELSE 'w' END, 'pol', 'no', 'score', 6))),
         CASE WHEN g % 4 < 2 THEN 'k' ELSE 'l' END
  FROM generate_series(0, 127) g CROSS JOIN generate_series(1, 2) e;
}
setup { VACUUM (FREEZE, ANALYZE) dl_entities, dl_labels, dl_facts; }
setup
{
  SET sift.test_limits = 'f2_granule_rows=128';
  SET max_parallel_maintenance_workers = 0;
  CREATE INDEX dl_facts_col ON dl_facts USING sift_col
   (id, entity_id, event_date, deleted_at, doc, kind_code)
  WITH (key_order = 'entity_id, event_date',
        paths = 'doc.mapped astext, doc.items[].cat astext, doc.items[].sub astext, doc.items[].pol astext, doc.items[].score float8',
        preagg = 'cube(kind_code; deleted_at)',
        buckets = 'doc.items[].score: [6, 8]',
        list_lookup = 'doc.items: entity_id -> dl_entities(id, class) | dl_labels(class, cat=cat, sub=sub) -> (label, detail) where label IS NOT NULL bypass doc.mapped');
  CREATE FUNCTION dl_derived(regclass)
    RETURNS TABLE(label text, facts bigint, score float8, bins int[], current boolean, has_enum boolean)
    AS '$libdir/pg_sift', 'sift_test_derived_list' LANGUAGE C STRICT;
  CREATE FUNCTION dl_cubes(regclass)
    RETURNS TABLE(part_gen bigint, granules int, covered int, core boolean, bytes bigint)
    AS '$libdir/pg_sift', 'sift_test_derived_list_cubes' LANGUAGE C STRICT;
  CREATE FUNCTION dl_parts() RETURNS TABLE(level smallint, rows numeric, derived_rows numeric) LANGUAGE sql AS $$
    SELECT p.level, sum(p.rows), coalesce(sum(p.rows) FILTER (
      WHERE EXISTS (SELECT FROM dl_cubes('dl_facts_col') c WHERE c.part_gen = p.part_gen)), 0)
    FROM sift.parts('dl_facts_col') p GROUP BY p.level;
  $$;
  CREATE FUNCTION dl_preaggregated() RETURNS int LANGUAGE plpgsql AS $$
  DECLARE plan text;
  BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) EXECUTE dl_rollup' INTO plan;
    IF plan LIKE '%"Custom Plan Provider": "Sift Two-Level Aggregate"%' THEN
      RETURN coalesce(substring(plan FROM '"Pre-Aggregated Granules": ([0-9]+)')::int, 0);
    END IF;
    RAISE EXCEPTION 'the rollup did not use Sift Two-Level Aggregate';
  END $$;
}

teardown
{
    DROP FUNCTION dl_derived(regclass), dl_cubes(regclass), dl_parts(), dl_preaggregated();
    DROP TABLE dl_facts, dl_labels, dl_entities;
}

session ddl
step entity_lock { BEGIN; LOCK TABLE dl_entities IN ACCESS EXCLUSIVE MODE; }
step lookup_lock { BEGIN; LOCK TABLE dl_labels IN ACCESS EXCLUSIVE MODE; }
step journal_lock { BEGIN; REINDEX INDEX dl_labels_journal; }
step key_lock { BEGIN; REINDEX INDEX dl_labels_key; }
step fact_ddl { LOCK TABLE dl_facts IN ACCESS EXCLUSIVE MODE; }
step ddl_end { ROLLBACK; }

session reader
setup
{
  SET max_parallel_workers_per_gather = 0;
  SET jit = off;
  SET timezone = 'UTC';
  SET plan_cache_mode = force_generic_plan;
  PREPARE dl_rollup AS
  WITH periods AS (SELECT * FROM (VALUES
    ('a', daterange('2025-01-01','2025-02-01')), ('b', daterange('2025-02-01','2025-04-01'))) p(period, rng)),
  base AS NOT MATERIALIZED (
    SELECT f.id, f.doc, e.class, p.period, f.kind_code AS dim
    FROM dl_facts f JOIN periods p ON f.event_date <@ p.rng JOIN dl_entities e ON f.entity_id = e.id
    WHERE f.deleted_at IS NULL AND f.entity_id IN (1, 2)),
  mapped AS NOT MATERIALIZED (
    SELECT b.id, b.period, b.dim, m.cat, m.sub, m.pol, m.score
    FROM base b CROSS JOIN LATERAL (
      SELECT CASE WHEN jsonb_exists(b.doc, 'mapped') THEN i.cat ELSE l.label END AS cat,
             CASE WHEN jsonb_exists(b.doc, 'mapped') THEN i.sub ELSE l.detail END AS sub, i.pol, i.score
      FROM LATERAL (
        SELECT * FROM jsonb_to_recordset(b.doc->'items') AS i(cat text, sub text, pol text, score float8)
        WHERE i.score IS NOT NULL
      ) i
      LEFT JOIN LATERAL (
        SELECT label, detail FROM dl_labels
        WHERE label IS NOT NULL AND class = b.class AND cat = i.cat AND sub = i.sub
          AND NOT jsonb_exists(b.doc, 'mapped')
        LIMIT 1
      ) l ON true
    ) m
    WHERE m.cat IS NOT NULL),
  arms AS (
    SELECT id, period, dim, cat, sub, avg(score) AS score, count(*) FILTER (WHERE pol = 'yes') AS n
    FROM mapped GROUP BY id, period, dim, cat, sub
    UNION ALL
    SELECT id, period, dim, cat, NULL, avg(score), count(*) FILTER (WHERE pol = 'yes')
    FROM mapped GROUP BY id, period, dim, cat
    UNION ALL
    SELECT b.id, b.period, b.dim, NULL, NULL, avg(i.score), count(*) FILTER (WHERE i.pol = 'yes')
    FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc->'items') AS i(pol text, score float8)
    WHERE i.score IS NOT NULL GROUP BY b.id, b.period, b.dim)
  SELECT p.period, a.dim, a.cat, a.sub, avg(a.score), sum(a.n), count(DISTINCT a.id)
  FROM periods p LEFT JOIN arms a ON a.period = p.period
  GROUP BY p.period, a.dim, a.cat, a.sub
  ORDER BY 1, 2, 3, 4;
}
step rollup { SELECT dl_preaggregated() AS preaggregated; }
step results { EXECUTE dl_rollup; }
step fact_lock { BEGIN; LOCK TABLE dl_facts IN ACCESS SHARE MODE; }
step read_derived { SELECT bool_and(current)::int AS current FROM dl_derived('dl_facts_col'); }
step reader_end { COMMIT; }
teardown { DEALLOCATE dl_rollup; }

session writer
setup
{
  SET sift.async_maintenance = off;
  SET sift.test_limits = 'f2_granule_rows=128';
  SET max_parallel_maintenance_workers = 0;
}
step insert_l1 { INSERT INTO dl_facts
  SELECT id + 1000 * g, entity_id, event_date, deleted_at, doc, kind_code
  FROM dl_facts CROSS JOIN generate_series(1, 24) g WHERE id < 256; }
step delete_facts { DELETE FROM dl_facts WHERE id >= 1000 AND id % 2 = 0; }
step compact { VACUUM (INDEX_CLEANUP ON, TRUNCATE OFF) dl_facts; }
step parts { SELECT * FROM dl_parts() ORDER BY level; }
step facts { SELECT count(*) AS facts FROM dl_facts; }

step format1 { SET LOCAL sift.test_create_format1 = on;
  CREATE INDEX dl_facts_f1 ON dl_facts USING sift_col (entity_id, doc)
  WITH (paths = 'doc.items[].cat astext, doc.items[].sub astext',
        list_lookup = 'doc.items: entity_id -> dl_entities(id, class) | dl_labels(class, cat=cat, sub=sub) -> (label, detail)'); }

# The probe reaches the derived validator without SQL taking the dimension locks first.
permutation read_derived fact_lock entity_lock read_derived fact_ddl reader_end ddl_end
permutation read_derived fact_lock lookup_lock read_derived fact_ddl reader_end ddl_end
# Reuse the same plan while its lookup journal is exclusively locked.
permutation rollup results fact_lock journal_lock rollup results fact_ddl reader_end ddl_end

permutation insert_l1 parts delete_facts compact parts facts
permutation entity_lock insert_l1 ddl_end parts facts
permutation lookup_lock insert_l1 ddl_end parts facts
permutation journal_lock insert_l1 ddl_end parts facts
permutation key_lock insert_l1 ddl_end parts facts
permutation insert_l1 parts delete_facts journal_lock compact ddl_end parts facts
permutation insert_l1 delete_facts entity_lock compact ddl_end parts facts
permutation insert_l1 delete_facts lookup_lock compact ddl_end parts facts
permutation insert_l1 delete_facts key_lock compact ddl_end parts facts
permutation format1

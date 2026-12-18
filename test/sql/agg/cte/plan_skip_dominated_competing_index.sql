SET client_min_messages = warning;
LOAD 'pg_sift';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.agg_force = off;
SET sift.enable_scan = on;
SET sift.enable_col_scan = on;

CREATE TEMP TABLE dim_accounts (
  id int PRIMARY KEY,
  tier text NOT NULL
);
INSERT INTO dim_accounts SELECT i, 'k' || (i % 4) FROM generate_series(1, 40) i;

CREATE TEMP TABLE dim_groups (
  grp_id int NOT NULL,
  acct_id int NOT NULL,
  PRIMARY KEY (grp_id, acct_id)
);
INSERT INTO dim_groups SELECT 1, i FROM generate_series(1, 20) i;
INSERT INTO dim_groups VALUES (2, 1);

CREATE TEMP TABLE dim_map (
  id int PRIMARY KEY,
  tier text NOT NULL,
  cat text NOT NULL,
  code text NOT NULL,
  label text NOT NULL,
  band text NOT NULL
);
INSERT INTO dim_map
SELECT row_number() OVER (), k, c, d, 'L_' || c, 'B_' || d
FROM unnest(ARRAY['k0', 'k1', 'k2', 'k3']) k
CROSS JOIN unnest(ARRAY['c1', 'c2', 'c3', 'c4', 'c5', 'c6']) c
CROSS JOIN unnest(ARRAY['d1', 'd2', 'd3', 'd4']) d;
CREATE INDEX dim_map_lookup_idx ON dim_map (tier, cat, code);

CREATE TEMP TABLE ledger_events (
  id int PRIMARY KEY,
  acct_id int NOT NULL,
  ev_date date NOT NULL,
  payload jsonb NOT NULL
);
INSERT INTO ledger_events
SELECT i,
       1 + (i % 40),
       date '2024-01-01' + ((i * 19) % 365),
       jsonb_build_object(
         'entries', jsonb_build_array(
           jsonb_build_object('cat', 'c' || (1 + (i % 6)), 'code', 'd' || (1 + (i % 4)), 'amt', (1 + (i % 9))::float8),
           jsonb_build_object('cat', 'c' || (1 + ((i + 1) % 6)), 'code', 'd' || (1 + ((i + 2) % 4)), 'amt', (1 + ((i + 3) % 9))::float8)
         )
       )
FROM generate_series(1, 16384) i;

VACUUM (FREEZE, ANALYZE) dim_accounts, dim_groups, dim_map, ledger_events;

CREATE INDEX ledger_events_col ON ledger_events USING sift_col (id, acct_id, ev_date, payload)
  WITH (key_order = 'acct_id, ev_date',
        paths = 'payload.entries[]{cat astext, code astext, amt float8}',
        preagg = 'off');

CREATE FUNCTION pg_temp.plan_work() RETURNS text
  AS 'pg_sift', 'sift_test_plan_work' LANGUAGE C;

CREATE FUNCTION pg_temp.rollup_sql(p_grp int, d1 date, d2 date, d3 date, d4 date) RETURNS text
LANGUAGE sql IMMUTABLE AS $fn$
SELECT format($q$
WITH slots(slot) AS (VALUES ('s1'), ('s2')),
chosen AS MATERIALIZED (
  SELECT a.id AS acct_id, a.tier
  FROM dim_accounts a
  JOIN dim_groups g ON g.acct_id = a.id
  WHERE g.grp_id = %s
),
active AS (
  SELECT e.id, e.acct_id, c.tier, e.payload, 's1'::text AS slot
  FROM ledger_events e JOIN chosen c ON c.acct_id = e.acct_id
  WHERE e.ev_date BETWEEN %L::date AND %L::date
  UNION ALL
  SELECT e.id, e.acct_id, c.tier, e.payload, 's2'::text AS slot
  FROM ledger_events e JOIN chosen c ON c.acct_id = e.acct_id
  WHERE e.ev_date BETWEEN %L::date AND %L::date
),
expanded AS (
  SELECT a.id, a.acct_id, a.slot, m.label, m.band, x.amt
  FROM active a
  CROSS JOIN LATERAL jsonb_to_recordset(a.payload['entries']) AS x(cat text, code text, amt float8)
  LEFT JOIN LATERAL (
    SELECT r.label, r.band
    FROM dim_map r
    WHERE r.tier = a.tier AND r.cat = x.cat AND r.code = x.code
    LIMIT 1
  ) m ON true
  WHERE x.amt IS NOT NULL
),
cells AS (
  SELECT id, acct_id, slot, label, band, avg(amt) AS v, count(*) AS n
  FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5
  UNION ALL
  SELECT id, acct_id, slot, label, NULL::text, avg(amt), count(*)
  FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4
  UNION ALL
  SELECT id, acct_id, slot, NULL::text, NULL::text, avg(amt), count(*)
  FROM expanded GROUP BY 1, 2, 3
)
SELECT slot, label, band,
       round(avg(v)::numeric, 6) AS avg_v,
       sum(n) AS sn,
       count(DISTINCT id) AS nf
FROM slots LEFT JOIN cells USING (slot)
GROUP BY 1, 2, 3
ORDER BY 1, 2 NULLS LAST, 3 NULLS LAST
$q$, p_grp, d1, d2, d3, d4);
$fn$;

CREATE TEMP TABLE checks (
  case_name text PRIMARY KEY,
  uses_sift boolean NOT NULL,
  plan_passes int NOT NULL,
  plan_ok boolean NOT NULL,
  parity_ok boolean NOT NULL
);

-- Baseline hits without competing btree indexes
BEGIN READ ONLY;
DO $$
DECLARE
  q text := pg_temp.rollup_sql(1, '2024-07-01', '2024-12-31', '2024-01-01', '2024-06-30');
  j jsonb;
  hits bigint;
BEGIN
  EXECUTE 'EXPLAIN (SUMMARY ON, BUFFERS, FORMAT JSON) ' || q INTO j;
  EXECUTE 'EXPLAIN (SUMMARY ON, BUFFERS, FORMAT JSON) ' || q INTO j;
  hits := COALESCE((j->0->'Planning'->>'Shared Hit Blocks')::bigint, 0)
        + COALESCE((j->0->'Planning'->>'Local Hit Blocks')::bigint, 0);
  PERFORM set_config('sift_test.base_hits', hits::text, false);
END $$;
COMMIT;

-- Add competing btree indexes on both filter/join columns
CREATE INDEX ledger_date_acct_idx ON ledger_events (ev_date, acct_id);
CREATE INDEX ledger_acct_date_idx ON ledger_events (acct_id, ev_date);
ANALYZE ledger_events;

-- Case 1: dominated competing btree indexes -> skip second plan_postgres pass
DO $$
DECLARE
  q text := pg_temp.rollup_sql(1, '2024-07-01', '2024-12-31', '2024-01-01', '2024-06-30');
  j jsonb;
  warm int;
  passes int;
  hits bigint;
  base_hits bigint := current_setting('sift_test.base_hits')::bigint;
  uses_sift boolean;
  parity_ok boolean;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'CREATE TEMP TABLE actual AS ' || q;

  parity_ok := EXISTS (TABLE actual) AND NOT EXISTS (
    (TABLE actual EXCEPT ALL TABLE wanted)
    UNION ALL
    (TABLE wanted EXCEPT ALL TABLE actual)
  );
  DROP TABLE actual, wanted;

  FOR warm IN 1..2 LOOP
    EXECUTE 'EXPLAIN (SUMMARY ON, BUFFERS, FORMAT JSON) ' || q INTO j;
    passes := split_part(pg_temp.plan_work(), ',', 6)::int;
  END LOOP;
  hits := COALESCE((j->0->'Planning'->>'Shared Hit Blocks')::bigint, 0)
        + COALESCE((j->0->'Planning'->>'Local Hit Blocks')::bigint, 0);
  uses_sift := j::text LIKE '%Sift Two-Level Aggregate%';

  INSERT INTO checks VALUES (
    'dominated_btree_skip',
    uses_sift,
    passes,
    hits <= base_hits + 15,
    parity_ok
  );
END $$;

-- Case 2: selective competing btree index -> retain plan_postgres and let PG index scan win
DO $$
DECLARE
  q text := $q$
    WITH active AS (
      SELECT id, acct_id, 's1'::text AS slot FROM ledger_events WHERE id = 1
      UNION ALL
      SELECT id, acct_id, 's2'::text AS slot FROM ledger_events WHERE id = 2
    )
    SELECT slot, count(*), sum(acct_id) FROM active GROUP BY slot ORDER BY slot
  $q$;
  j jsonb;
  warm int;
  passes int;
  uses_sift boolean;
  uses_index boolean;
  parity_ok boolean;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'CREATE TEMP TABLE actual AS ' || q;

  parity_ok := EXISTS (TABLE actual) AND NOT EXISTS (
    (TABLE actual EXCEPT ALL TABLE wanted)
    UNION ALL
    (TABLE wanted EXCEPT ALL TABLE actual)
  );
  DROP TABLE actual, wanted;

  FOR warm IN 1..2 LOOP
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
    passes := split_part(pg_temp.plan_work(), ',', 6)::int;
  END LOOP;
  uses_sift := j::text LIKE '%Sift Two-Level Aggregate%' OR j::text LIKE '%Sift Aggregate%';
  uses_index := j::text LIKE '%ledger_events_pkey%';

  INSERT INTO checks VALUES (
    'selective_btree_wins',
    uses_sift,
    passes,
    uses_index,
    parity_ok
  );
END $$;

SELECT case_name, uses_sift, plan_passes, plan_ok, parity_ok
FROM checks
ORDER BY case_name;

DROP TABLE checks, ledger_events, dim_map, dim_groups, dim_accounts;
DROP FUNCTION pg_temp.rollup_sql(int, date, date, date, date);
DROP FUNCTION pg_temp.plan_work();
RESET sift.enable_col_scan;
RESET sift.enable_scan;
RESET sift.agg_force;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;

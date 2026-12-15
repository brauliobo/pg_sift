-- Track 10C-2 two_preagg regression test:
--   C0b: control (grouped by e.cat)
--   T2a: whole-fact base + all_dates LEFT JOIN spine + inner FILTER (pol) + e.score IS NOT NULL + Const NULL
--   T2b: whole-fact per=month (shifted month + periods.iv) + all_dates LEFT JOIN spine (incl. empty month)
--   T2c: whole-fact single entity + all_dates LEFT JOIN spine (incl. empty period)
--   perset=entity & perset=cluster (overlapping entities -> multiplicity 2)
--   Adversarial traps: g % 120 = 0 all-null-score facts, soft deletes (g % 100 = 0),
--   partial dirty/L0 granules mixed with preagg granules, and exact PG parity on both F2 and F1.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.test_create_format1 = off;

CREATE TABLE entity_clusters (
	id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
	entity_id bigint NOT NULL,
	cluster_id bigint NOT NULL,
	deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_clusters_active_pairs
	ON entity_clusters (entity_id, cluster_id)
	WHERE deleted_at IS NULL;

-- Cluster 1: entities 1..10; Cluster 2: entities 8..16 (entities 8..10 overlap -> multiplicity 2)
INSERT INTO entity_clusters (entity_id, cluster_id)
SELECT e, 1 FROM generate_series(1, 10) e
UNION ALL
SELECT e, 2 FROM generate_series(8, 16) e;

CREATE TABLE facts_10c2 (
	id bigint PRIMARY KEY,
	entity_id bigint NOT NULL,
	src_id int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_10c2
SELECT
	g,
	1 + ((g - 1) % 20) AS entity_id,
	1 + (g % 5) AS src_id,
	DATE '2024-07-01' + ((g * 7) % 730) AS event_date,
	CASE WHEN g % 100 = 0 THEN TIMESTAMPTZ '2026-01-15 00:00:00Z' ELSE NULL END AS deleted_at,
	CASE
		WHEN g % 120 = 0 THEN '{"entries":[{"cat":"cat_a","sub":"sub_1","pol":"neutral","score":null}]}'::jsonb
		ELSE format(
			'{"entries":[{"cat":"%s","sub":"%s","pol":"%s","score":%s},{"cat":"%s","sub":"%s","pol":"%s","score":%s}]}',
			(ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + (g % 4)],
			(ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + (g % 3)],
			(ARRAY['positive', 'negative', 'neutral'])[1 + (g % 3)],
			round((3.0 + (g % 71) * 0.1)::numeric, 1),
			(ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + ((g + 1) % 4)],
			(ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + ((g + 1) % 3)],
			(ARRAY['positive', 'negative', 'neutral'])[1 + ((g + 2) % 3)],
			round((3.0 + ((g * 7) % 71) * 0.1)::numeric, 1)
		)::jsonb
	END AS items
FROM generate_series(1, 12288) g;

VACUUM (FREEZE, ANALYZE) entity_clusters, facts_10c2;

CREATE INDEX facts_10c2_col ON facts_10c2 USING sift_col (
	id, entity_id, src_id, event_date, deleted_at, items
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'items.entries[]{cat astext, sub astext, pol astext, score float8}',
	buckets = 'items.entries[].score: [6.0, 8.0]',
	preagg = 'cube(deleted_at)'
);

CREATE FUNCTION c10c2_check(label text, q text)
RETURNS TABLE(test_name text, parity_ok bool, two_preagg int)
LANGUAGE plpgsql AS $$
DECLARE
	l text;
	n_two int := 0;
	sift_ans text;
	pg_ans text;
BEGIN
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		n_two := n_two + coalesce(substring(l from 'Pre-Aggregated Granules:\s*(\d+)')::int, 0);
	END LOOP;
	EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO sift_ans;

	PERFORM set_config('sift.enable_scan', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO pg_ans;

	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);

	IF sift_ans IS DISTINCT FROM pg_ans THEN
		RAISE EXCEPTION '% parity mismatch:\nsift=%\npg=%', label, sift_ans, pg_ans;
	END IF;
	RETURN QUERY SELECT label, true, n_two;
END $$;

-- C0b control
SELECT * FROM c10c2_check('C0b_ctrl_two_cat', $q$
SELECT cat, round(avg(avg_score)::numeric, 6), count(DISTINCT id),
       count(DISTINCT id) FILTER (WHERE avg_score >= 8.0)
FROM (
    SELECT f.id, e.cat, avg(e.score) AS avg_score
    FROM facts_10c2 f
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
    WHERE f.deleted_at IS NULL
    GROUP BY f.id, e.cat
) t
GROUP BY cat
$q$);

-- T2a: whole-fact base + spine LEFT JOIN (with an empty 'empty' period preserved by LEFT JOIN)
SELECT * FROM c10c2_check('T2a_two_overall_base', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year'),
           ('empty',   daterange('2020-01-01', '2020-12-31', '[]'), INTERVAL '0 day')
),
all_dates AS (SELECT period, NULL::date AS bdate FROM periods),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period, NULL::date AS bucket_date,
           NULL::text AS cat,
           avg(e.score) AS score,
           count(f.id) FILTER (WHERE e.pol = 'positive') AS pos_cnt,
           count(f.id) FILTER (WHERE e.pol = 'negative') AS neg_cnt,
           count(f.id) FILTER (WHERE e.pol = 'neutral')  AS neu_cnt,
           count(f.id) AS total_cnt
    FROM facts_10c2 f
    JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, sub text, pol text, score float8)
    WHERE f.deleted_at IS NULL
      AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
        OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
      AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period
)
SELECT m.cat, d.bdate, d.period,
       round(avg(m.score)::numeric, 6),
       coalesce(sum(m.pos_cnt), 0), coalesce(sum(m.neg_cnt), 0), coalesce(sum(m.neu_cnt), 0), coalesce(sum(m.total_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id),
       count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0),
       count(DISTINCT m.id) FILTER (WHERE m.score < 6.0)
FROM all_dates d
LEFT JOIN mapped m ON m.bucket_period = d.period
GROUP BY m.cat, d.bdate, d.period
$q$);

-- T2b: whole-fact per=month (shifted month + empty month in spine)
SELECT * FROM c10c2_check('T2b_two_overall_per_month', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year'),
           ('empty',   daterange('2020-01-01', '2020-02-29', '[]'), INTERVAL '0 day')
),
all_dates AS (
    SELECT period,
           generate_series(date_trunc('month', lower(rng))::date + iv,
                           date_trunc('month', (upper(rng) - INTERVAL '1 day')::date)::date + iv,
                           INTERVAL '1 month')::date AS bdate
    FROM periods
),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period,
           ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bucket_date,
           NULL::text AS cat,
           avg(e.score) AS score,
           count(f.id) FILTER (WHERE e.pol = 'positive') AS pos_cnt,
           count(f.id) FILTER (WHERE e.pol = 'negative') AS neg_cnt,
           count(f.id) FILTER (WHERE e.pol = 'neutral')  AS neu_cnt,
           count(f.id) AS total_cnt
    FROM facts_10c2 f
    JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, sub text, pol text, score float8)
    WHERE f.deleted_at IS NULL
      AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
        OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
      AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period, ((date_trunc('month', f.event_date)::date + p.iv)::date)
)
SELECT m.cat, d.bdate, d.period,
       round(avg(m.score)::numeric, 6),
       coalesce(sum(m.pos_cnt), 0), coalesce(sum(m.neg_cnt), 0), coalesce(sum(m.neu_cnt), 0), coalesce(sum(m.total_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id),
       count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0),
       count(DISTINCT m.id) FILTER (WHERE m.score < 6.0)
FROM all_dates d
LEFT JOIN mapped m ON m.bucket_period = d.period AND m.bucket_date = d.bdate
GROUP BY m.cat, d.bdate, d.period
$q$);

-- T2c: whole-fact single entity + spine LEFT JOIN
SELECT * FROM c10c2_check('T2c_two_overall_single_entity', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year'),
           ('empty',   daterange('2020-01-01', '2020-12-31', '[]'), INTERVAL '0 day')
),
all_dates AS (SELECT period, NULL::date AS bdate FROM periods),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period,
           avg(e.score) AS score,
           count(f.id) FILTER (WHERE e.pol = 'positive') AS pos_cnt,
           count(f.id) AS total_cnt
    FROM facts_10c2 f
    JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(pol text, score float8)
    WHERE f.deleted_at IS NULL
      AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
        OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
      AND f.entity_id IN (1)
      AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period
)
SELECT d.period, round(avg(m.score)::numeric, 6),
       coalesce(sum(m.pos_cnt), 0), coalesce(sum(m.total_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM all_dates d
LEFT JOIN mapped m ON m.bucket_period = d.period
GROUP BY d.period
$q$);

-- perset=entity (SAGG_SRC_ATTR + shifted month + spine LEFT JOIN)
SELECT * FROM c10c2_check('T2d_two_perset_entity_month', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year')
),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period,
           ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bucket_date,
           avg(e.score) AS score,
           count(f.id) FILTER (WHERE e.pol = 'positive') AS pos_cnt,
           count(f.id) AS total_cnt
    FROM facts_10c2 f
    JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(pol text, score float8)
    WHERE f.deleted_at IS NULL
      AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
        OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
      AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period, ((date_trunc('month', f.event_date)::date + p.iv)::date)
)
SELECT m.entity_id, m.bucket_period, m.bucket_date,
       round(avg(m.score)::numeric, 6),
       sum(m.pos_cnt), sum(m.total_cnt),
       count(DISTINCT m.id), count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM mapped m
GROUP BY m.entity_id, m.bucket_period, m.bucket_date
$q$);

-- perset=cluster (overlapping entities 8..10 -> multiplicity 2 + shifted month + spine LEFT JOIN)
SELECT * FROM c10c2_check('T2e_two_perset_cluster_month', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year'),
           ('empty',   daterange('2020-01-01', '2020-01-31', '[]'), INTERVAL '0 day')
),
all_dates AS (
    SELECT period,
           generate_series(date_trunc('month', lower(rng))::date + iv,
                           date_trunc('month', (upper(rng) - INTERVAL '1 day')::date)::date + iv,
                           INTERVAL '1 month')::date AS bdate
    FROM periods
),
mapped AS (
    SELECT f.id, f.entity_id, ec.cluster_id, p.period AS bucket_period,
           ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bucket_date,
           avg(e.score) AS score,
           count(f.id) FILTER (WHERE e.pol = 'negative') AS neg_cnt,
           count(f.id) AS total_cnt
    FROM facts_10c2 f
    JOIN periods p ON f.event_date <@ p.rng
    JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.deleted_at IS NULL
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(pol text, score float8)
    WHERE f.deleted_at IS NULL
      AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
        OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
      AND ec.cluster_id IN (1, 2)
      AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, ec.cluster_id, p.period, ((date_trunc('month', f.event_date)::date + p.iv)::date)
)
SELECT m.cluster_id, d.bdate, d.period,
       round(avg(m.score)::numeric, 6),
       coalesce(sum(m.neg_cnt), 0), coalesce(sum(m.total_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id),
       count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM all_dates d
LEFT JOIN mapped m ON m.bucket_period = d.period AND m.bucket_date = d.bdate
GROUP BY m.cluster_id, d.bdate, d.period
$q$);

-- Partial dirty granules + L0 rows mixed with preagg granules
DELETE FROM facts_10c2 WHERE entity_id = 1 AND id BETWEEN 1 AND 300;
UPDATE facts_10c2 SET items = '{"entries":[{"cat":"cat_a","sub":"sub_1","pol":"positive","score":9.5}]}'::jsonb
WHERE entity_id = 2 AND id BETWEEN 301 AND 600;
INSERT INTO facts_10c2 VALUES
    (12289, 1, 1, DATE '2025-08-15', NULL, '{"entries":[{"cat":"cat_a","sub":"sub_1","pol":"positive","score":9.0}]}'::jsonb),
    (12290, 12, 1, DATE '2025-08-16', NULL, '{"entries":[{"cat":"cat_b","sub":"sub_2","pol":"neutral","score":null}]}'::jsonb);

SELECT * FROM c10c2_check('T2f_dirty_before_vacuum', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year'),
           ('empty',   daterange('2020-01-01', '2020-12-31', '[]'), INTERVAL '0 day')
),
all_dates AS (SELECT period, NULL::date AS bdate FROM periods),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period,
           avg(e.score) AS score,
           count(f.id) FILTER (WHERE e.pol = 'positive') AS pos_cnt,
           count(f.id) AS total_cnt
    FROM facts_10c2 f
    JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(pol text, score float8)
    WHERE f.deleted_at IS NULL
      AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
        OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1, 2))
      AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period
)
SELECT d.period,
       round(avg(m.score)::numeric, 6),
       coalesce(sum(m.pos_cnt), 0), coalesce(sum(m.total_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id),
       count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM all_dates d
LEFT JOIN mapped m ON m.bucket_period = d.period
GROUP BY d.period
$q$);

VACUUM facts_10c2;

SELECT * FROM c10c2_check('T2f_dirty_and_l0_mix', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year'),
           ('empty',   daterange('2020-01-01', '2020-12-31', '[]'), INTERVAL '0 day')
),
all_dates AS (SELECT period, NULL::date AS bdate FROM periods),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period,
           avg(e.score) AS score,
           count(f.id) FILTER (WHERE e.pol = 'positive') AS pos_cnt,
           count(f.id) AS total_cnt
    FROM facts_10c2 f
    JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(pol text, score float8)
    WHERE f.deleted_at IS NULL
      AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
        OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id IN (1, 2))
      AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period
)
SELECT d.period,
       round(avg(m.score)::numeric, 6),
       coalesce(sum(m.pos_cnt), 0), coalesce(sum(m.total_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id),
       count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM all_dates d
LEFT JOIN mapped m ON m.bucket_period = d.period
GROUP BY d.period
$q$);

-- Multi-part (2 parts, 4 granules) period-join two_preagg parity & match_rows reset across parts
CREATE TABLE facts_10c2_mp (
    id bigint PRIMARY KEY,
    entity_id bigint NOT NULL,
    src_id int NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamptz,
    items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_10c2_mp
SELECT
    g,
    1 + ((g - 1) % 20) AS entity_id,
    1 + (g % 5) AS src_id,
    DATE '2024-07-01' + ((g * 7) % 730) AS event_date,
    CASE WHEN g % 100 = 0 THEN TIMESTAMPTZ '2026-01-15 00:00:00Z' ELSE NULL END AS deleted_at,
    CASE
        WHEN g % 120 = 0 THEN '{"entries":[{"cat":"cat_a","sub":"sub_1","pol":"neutral","score":null}]}'::jsonb
        ELSE format(
            '{"entries":[{"cat":"%s","sub":"%s","pol":"%s","score":%s},{"cat":"%s","sub":"%s","pol":"%s","score":%s}]}',
            (ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + (g % 4)],
            (ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + (g % 3)],
            (ARRAY['positive', 'negative', 'neutral'])[1 + (g % 3)],
            round((3.0 + (g % 71) * 0.1)::numeric, 1),
            (ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + ((g + 1) % 4)],
            (ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + ((g + 1) % 3)],
            (ARRAY['positive', 'negative', 'neutral'])[1 + ((g + 2) % 3)],
            round((3.0 + ((g * 7) % 71) * 0.1)::numeric, 1)
        )::jsonb
    END AS items
FROM generate_series(1, 12288) g;

VACUUM (FREEZE, ANALYZE) facts_10c2_mp;
CREATE INDEX facts_10c2_mp_col ON facts_10c2_mp USING sift_col (
    id, entity_id, src_id, event_date, deleted_at, items
) WITH (
    key_order = 'entity_id, event_date',
    paths = 'items.entries[]{cat astext, sub astext, pol astext, score float8}',
    buckets = 'items.entries[].score: [6.0, 8.0]'
);

INSERT INTO facts_10c2_mp
SELECT
    g,
    1 + ((g - 1) % 20) AS entity_id,
    1 + (g % 5) AS src_id,
    DATE '2024-07-01' + ((g * 7) % 730) AS event_date,
    CASE WHEN g % 100 = 0 THEN TIMESTAMPTZ '2026-01-15 00:00:00Z' ELSE NULL END AS deleted_at,
    CASE
        WHEN g % 120 = 0 THEN '{"entries":[{"cat":"cat_a","sub":"sub_1","pol":"neutral","score":null}]}'::jsonb
        ELSE format(
            '{"entries":[{"cat":"%s","sub":"%s","pol":"%s","score":%s},{"cat":"%s","sub":"%s","pol":"%s","score":%s}]}',
            (ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + (g % 4)],
            (ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + (g % 3)],
            (ARRAY['positive', 'negative', 'neutral'])[1 + (g % 3)],
            round((3.0 + (g % 71) * 0.1)::numeric, 1),
            (ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + ((g + 1) % 4)],
            (ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + ((g + 1) % 3)],
            (ARRAY['positive', 'negative', 'neutral'])[1 + ((g + 2) % 3)],
            round((3.0 + ((g * 7) % 71) * 0.1)::numeric, 1)
        )::jsonb
    END AS items
FROM generate_series(12289, 24576) g;

SELECT sift._test_f2_slab_flush('facts_10c2_mp_col', 1, NULL) IS NOT NULL AS mp_flushed;
VACUUM (FREEZE, ANALYZE) facts_10c2_mp;

SELECT count(*) >= 2 AS mp_has_2plus_parts,
       sum(granules) >= 4 AS mp_has_4plus_granules
FROM sift.parts('facts_10c2_mp_col')
WHERE kind = 'immutable';

SELECT * FROM c10c2_check('T2g_multipart_period_join', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year'),
           ('empty',   daterange('2020-01-01', '2020-12-31', '[]'), INTERVAL '0 day')
),
all_dates AS (SELECT period, NULL::date AS bdate FROM periods),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period,
           avg(e.score) AS score,
           count(f.id) FILTER (WHERE e.pol = 'positive') AS pos_cnt,
           count(f.id) AS total_cnt
    FROM facts_10c2_mp f
    JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(pol text, score float8)
    WHERE f.deleted_at IS NULL
      AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
        OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
      AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period
)
SELECT d.period,
       round(avg(m.score)::numeric, 6),
       coalesce(sum(m.pos_cnt), 0), coalesce(sum(m.total_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id),
       count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM all_dates d
LEFT JOIN mapped m ON m.bucket_period = d.period
GROUP BY d.period
$q$);

SELECT * FROM c10c2_check('T2h_multipart_shifted_month', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year'),
           ('empty',   daterange('2020-01-01', '2020-02-29', '[]'), INTERVAL '0 day')
),
all_dates AS (
    SELECT period,
           generate_series(date_trunc('month', lower(rng))::date + iv,
                           date_trunc('month', (upper(rng) - INTERVAL '1 day')::date)::date + iv,
                           INTERVAL '1 month')::date AS bdate
    FROM periods
),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period,
           ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bucket_date,
           avg(e.score) AS score,
           count(f.id) FILTER (WHERE e.pol = 'positive') AS pos_cnt,
           count(f.id) AS total_cnt
    FROM facts_10c2_mp f
    JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(pol text, score float8)
    WHERE f.deleted_at IS NULL
      AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
        OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
      AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period, ((date_trunc('month', f.event_date)::date + p.iv)::date)
)
SELECT d.bdate, d.period, round(avg(m.score)::numeric, 6),
       coalesce(sum(m.pos_cnt), 0), coalesce(sum(m.total_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id),
       count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM all_dates d
LEFT JOIN mapped m ON m.bucket_period = d.period AND m.bucket_date = d.bdate
GROUP BY d.bdate, d.period
$q$);

SELECT count(*) = 0 AS mp_col_check_clean FROM sift.check('facts_10c2_mp_col', true);
SELECT count(*) = 0 AS mp_not_quarantined FROM sift.quarantine WHERE index = 'facts_10c2_mp_col'::regclass;

-- Shifted-month guard parity: day shift (INTERVAL '1 day', iv.time = 0) + NULL interval bind with exact PG parity
SELECT * FROM c10c2_check('T2i_shift_day_fallback_and_null_iv', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('day_shift', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '1 day'),
           ('null_iv',   daterange('2024-07-01', '2025-06-30', '[]'), NULL::interval)
),
all_dates AS (
    SELECT period,
           generate_series(date_trunc('month', lower(rng))::date + iv,
                           date_trunc('month', (upper(rng) - INTERVAL '1 day')::date)::date + iv,
                           INTERVAL '1 month')::date AS bdate
    FROM periods
    WHERE iv IS NOT NULL
),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period,
           ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bucket_date,
           avg(e.score) AS score,
           count(f.id) FILTER (WHERE e.pol = 'positive') AS pos_cnt,
           count(f.id) AS total_cnt
    FROM facts_10c2_mp f
    JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(pol text, score float8)
    WHERE f.deleted_at IS NULL
      AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
        OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
      AND f.entity_id IN (1, 2)
      AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period, ((date_trunc('month', f.event_date)::date + p.iv)::date)
)
SELECT d.bdate, d.period, round(avg(m.score)::numeric, 6),
       coalesce(sum(m.pos_cnt), 0), coalesce(sum(m.total_cnt), 0),
       count(DISTINCT m.id)
FROM all_dates d
LEFT JOIN mapped m ON m.bucket_period = d.period AND m.bucket_date = d.bdate
GROUP BY d.bdate, d.period
$q$);

-- Nondeterministic collation on rdim/lookup_dim/COUNT(DISTINCT text) must fall back cleanly to scan with exact PG parity
CREATE COLLATION pg_temp.c10c2_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE cluster_names_nd (
    entity_id bigint NOT NULL,
    cname text COLLATE pg_temp.c10c2_ci NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO cluster_names_nd VALUES (1, 'Alpha'), (1, 'alpha'), (2, 'Alpha');

SELECT * FROM c10c2_check('T2j_nondet_collation_fallback', $q$
WITH periods(period, rng) AS (
    VALUES ('Cur' COLLATE pg_temp.c10c2_ci, daterange('2025-07-01', '2026-06-30', '[]')),
           ('cur' COLLATE pg_temp.c10c2_ci, daterange('2024-07-01', '2025-06-30', '[]'))
),
mapped AS (
    SELECT f.id, f.entity_id, cn.cname, p.period AS bucket_period, avg(e.score) AS score
    FROM facts_10c2_mp f
    JOIN periods p ON f.event_date <@ p.rng
    JOIN cluster_names_nd cn ON cn.entity_id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(score float8)
    WHERE f.deleted_at IS NULL AND e.score IS NOT NULL AND f.entity_id IN (1, 2)
    GROUP BY f.id, f.entity_id, cn.cname, p.period
)
SELECT lower(m.bucket_period), lower(m.cname), count(DISTINCT m.id), round(avg(m.score)::numeric, 6)
FROM mapped m
GROUP BY m.bucket_period, m.cname
$q$);
DROP TABLE cluster_names_nd;

DROP TABLE facts_10c2_mp;
-- Adversarial bug regression table (bugs 1..5 on F2 and F1)
CREATE TABLE facts_10c2_bugs (
    id bigint PRIMARY KEY,
    entity_id bigint NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamptz,
    items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_10c2_bugs
SELECT
    g,
    1 + ((g - 1) % 20) AS entity_id,
    CASE WHEN g % 2 = 0
         THEN DATE '2025-07-01' + ((g * 7) % 360)
         ELSE DATE '2024-07-01' + ((g * 7) % 360)
    END AS event_date,
    CASE WHEN g % 100 = 0 THEN TIMESTAMPTZ '2026-01-15 00:00:00Z' ELSE NULL END AS deleted_at,
    CASE
        WHEN g % 2 = 1 THEN format(
            '{"entries":[{"cat":"cat_b","code":%s,"score":%s,"weight":%s},{"cat":"cat_b","code":%s,"score":%s,"weight":%s}]}',
            (ARRAY[-2, 1, 2])[1 + (g % 3)],
            (ARRAY['4.0', '7.0', '8.5'])[1 + (g % 3)],
            (ARRAY['3.0', '5.0'])[1 + (g % 2)],
            (ARRAY[1, 2, -2])[1 + (g % 3)],
            (ARRAY['5.0', '8.0', '9.0'])[1 + ((g + 1) % 3)],
            (ARRAY['2.0', '6.0'])[1 + ((g + 1) % 2)]
        )::jsonb
        WHEN 1 + ((g - 1) % 20) >= 15 AND g % 6 = 0 THEN '{"entries":[{"cat":"cat_a","code":-2,"score":5.0,"weight":1.0},{"cat":"cat_a","code":1,"score":null,"weight":99.0}]}'::jsonb
        WHEN 1 + ((g - 1) % 20) >= 15 AND g % 6 = 2 THEN '{"entries":[{"cat":"cat_a","code":-2,"score":7.5,"weight":null},{"cat":"cat_a","code":2,"score":null,"weight":88.0}]}'::jsonb
        ELSE '{"entries":[{"cat":"cat_a","code":-2,"score":8.5,"weight":2.0},{"cat":"cat_a","code":1,"score":9.0,"weight":4.0}]}'::jsonb
    END AS items
FROM generate_series(1, 12288) g;

VACUUM (FREEZE, ANALYZE) facts_10c2_bugs;

CREATE INDEX facts_10c2_bugs_col ON facts_10c2_bugs USING sift_col (
    id, entity_id, event_date, deleted_at, items
) WITH (
    key_order = 'entity_id, event_date',
    paths = 'items.entries[]{cat astext, code int8, score float8, weight float8}',
    buckets = 'items.entries[].score: [6.0, 8.0]',
    preagg = 'cube(deleted_at)'
);

CREATE TABLE facts_10c2_code (
    id bigint PRIMARY KEY,
    entity_id bigint NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamptz,
    items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_10c2_code
SELECT
    g,
    1 + ((g - 1) % 20) AS entity_id,
    CASE WHEN g % 2 = 0
         THEN DATE '2025-07-01' + ((g * 7) % 360)
         ELSE DATE '2024-07-01' + ((g * 7) % 360)
    END AS event_date,
    CASE WHEN g % 100 = 0 THEN TIMESTAMPTZ '2026-01-15 00:00:00Z' ELSE NULL END AS deleted_at,
    format(
        '{"entries":[{"code":%s,"score":%s},{"code":%s,"score":%s}]}',
        (ARRAY[-2, 1, 2])[1 + (g % 3)],
        (ARRAY['5.0', '7.0', '8.5'])[1 + (g % 3)],
        (ARRAY[1, -2, 2])[1 + ((g + 1) % 3)],
        (ARRAY['4.0', '8.0', '9.0'])[1 + ((g + 1) % 3)]
    )::jsonb AS items
FROM generate_series(1, 12288) g;

VACUUM (FREEZE, ANALYZE) facts_10c2_code;

CREATE INDEX facts_10c2_code_col ON facts_10c2_code USING sift_col (
    id, entity_id, event_date, deleted_at, items
) WITH (
    key_order = 'entity_id, event_date',
    paths = 'items.entries[]{code int8, score float8}',
    buckets = 'items.entries[].score: [6.0, 8.0]',
    preagg = 'cube(deleted_at)'
);

CREATE FUNCTION c10c2_bug_suite(prefix text)
RETURNS TABLE(test_name text, parity_ok bool, two_preagg int)
LANGUAGE plpgsql AS $$
BEGIN
    -- Bug 1: elem_where filters out all cells for spine row 'only_b' -> LEFT JOIN must keep 'only_b'
    RETURN QUERY SELECT * FROM c10c2_check(prefix || '_bug1_elem_where_spine_only_b', $q$
WITH periods(period, rng) AS (
    VALUES ('only_a', daterange('2025-07-01', '2026-06-30', '[]')),
           ('only_b', daterange('2024-07-01', '2025-06-30', '[]'))
),
all_dates(period) AS (SELECT period FROM periods),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period, avg(e.score) AS score, count(f.id) AS total_cnt
    FROM facts_10c2_bugs f JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
    WHERE f.deleted_at IS NULL AND e.cat = 'cat_a' AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period
)
SELECT d.period, round(avg(m.score)::numeric, 6), coalesce(sum(m.total_cnt), 0), count(DISTINCT m.id)
FROM all_dates d LEFT JOIN mapped m ON m.bucket_period = d.period GROUP BY d.period
$q$);

    -- Bug 2a: duplicate spine join keys must not over-count COUNT(DISTINCT m.id)
    RETURN QUERY SELECT * FROM c10c2_check(prefix || '_bug2a_dup_spine_keys', $q$
WITH periods(period, rng) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]')),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'))
),
all_dates(period) AS (VALUES ('current'), ('current'), ('prev'), ('empty')),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period, avg(e.score) AS score, count(f.id) AS total_cnt
    FROM facts_10c2_bugs f JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(score float8)
    WHERE f.deleted_at IS NULL AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period
)
SELECT d.period, round(avg(m.score)::numeric, 6), coalesce(sum(m.total_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM all_dates d LEFT JOIN mapped m ON m.bucket_period = d.period GROUP BY d.period
$q$);

    -- Bug 2b: overlapping periods with spine join key omitted from outer GROUP BY
    RETURN QUERY SELECT * FROM c10c2_check(prefix || '_bug2b_overlap_no_outer_period', $q$
WITH periods(period, rng) AS (
    VALUES ('p1', daterange('2025-07-01', '2026-06-30', '[]')),
           ('p2', daterange('2025-10-01', '2026-06-30', '[]'))
),
all_dates(period, tag) AS (SELECT period, 'all'::text FROM periods),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period, avg(e.score) AS score, count(f.id) AS total_cnt
    FROM facts_10c2_bugs f JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(score float8)
    WHERE f.deleted_at IS NULL AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period
)
SELECT d.tag, coalesce(sum(m.total_cnt), 0), count(DISTINCT m.id), count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM all_dates d LEFT JOIN mapped m ON m.bucket_period = d.period GROUP BY d.tag
$q$);

    -- Bug 2c: lookup_dim multiplicity omitted from outer GROUP BY
    RETURN QUERY SELECT * FROM c10c2_check(prefix || '_bug2c_lookup_omitted', $q$
WITH periods(period, rng) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]')),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'))
),
all_dates(period, cid) AS (SELECT period, c FROM periods, (VALUES (1::bigint), (2::bigint)) AS cs(c)),
mapped AS (
    SELECT f.id, f.entity_id, ec.cluster_id, p.period AS bucket_period, avg(e.score) AS score, count(f.id) AS total_cnt
    FROM facts_10c2_bugs f JOIN periods p ON f.event_date <@ p.rng
    JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.deleted_at IS NULL
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(score float8)
    WHERE f.deleted_at IS NULL AND ec.cluster_id IN (1, 2) AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, ec.cluster_id, p.period
)
SELECT d.period, coalesce(sum(m.total_cnt), 0), count(DISTINCT m.id), count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM all_dates d LEFT JOIN mapped m ON m.bucket_period = d.period AND m.cluster_id = d.cid GROUP BY d.period
$q$);

    -- Bug 3: mixed-element WHERE e.score IS NOT NULL over weight + count(m.avg_w) (STWO_AGG_FACT_NONNULL)
    RETURN QUERY SELECT * FROM c10c2_check(prefix || '_bug3_mixed_nn_weight', $q$
WITH periods(period, rng) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]')),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'))
),
all_dates(period) AS (SELECT period FROM periods),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period, avg(e.weight) AS avg_w, avg(e.score) AS score, count(f.id) AS total_cnt
    FROM facts_10c2_bugs f JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(score float8, weight float8)
    WHERE f.deleted_at IS NULL AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period
)
SELECT d.period, round(avg(m.avg_w)::numeric, 6), count(m.avg_w),
       round(avg(m.score)::numeric, 6), coalesce(sum(m.total_cnt), 0), count(DISTINCT m.id)
FROM all_dates d LEFT JOIN mapped m ON m.bucket_period = d.period GROUP BY d.period
$q$);

    -- Bug 4: companion cube int8 filter WHERE e.code = -2 (not conflated with -2 dict-miss sentinel)
    RETURN QUERY SELECT * FROM c10c2_check(prefix || '_bug4_comp_int8_neg2', $q$
WITH periods(period, rng) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]')),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'))
),
all_dates(period) AS (SELECT period FROM periods),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period, avg(e.score) AS score,
           count(f.id) FILTER (WHERE e.code = -2) AS neg2_cnt, count(f.id) AS total_cnt
    FROM facts_10c2_code f JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(code int8, score float8)
    WHERE f.deleted_at IS NULL AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period
)
SELECT d.period, round(avg(m.score)::numeric, 6), coalesce(sum(m.neg2_cnt), 0), coalesce(sum(m.total_cnt), 0), count(DISTINCT m.id)
FROM all_dates d LEFT JOIN mapped m ON m.bucket_period = d.period GROUP BY d.period
$q$);

    -- Bug 5: FLOAT4OID (1.5::real) and INT2OID ((-3)::int2) spine keys
    RETURN QUERY SELECT * FROM c10c2_check(prefix || '_bug5_float4_int2_spine', $q$
WITH periods(period, rng) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]')),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'))
),
all_dates(period, rkey, skey) AS (
    VALUES ('current', 1.5::real, (-3)::int2), ('prev', 2.25::real, 7::int2), ('empty', (-0.5)::real, (-1)::int2)
),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period, avg(e.score) AS score, count(f.id) AS total_cnt
    FROM facts_10c2_bugs f JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(score float8)
    WHERE f.deleted_at IS NULL AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period
)
SELECT d.rkey, d.skey, d.period, round(avg(m.score)::numeric, 6), coalesce(sum(m.total_cnt), 0), count(DISTINCT m.id)
FROM all_dates d LEFT JOIN mapped m ON m.bucket_period = d.period GROUP BY d.rkey, d.skey, d.period
$q$);
END $$;

SELECT * FROM c10c2_bug_suite('T2');

-- Volatile spine: duplicate spine keys + count(DISTINCT) must not ExecReScan / double-eval nextval
CREATE SEQUENCE seq_10c2_vol;
DO $$
DECLARE s_res text; p_res text; s_cur bigint; p_cur bigint; plan_txt text := ''; l text;
    q text := $q$WITH periods(period, rng) AS (VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]')), ('prev', daterange('2024-07-01', '2025-06-30', '[]'))),
        mapped AS (SELECT f.id, f.entity_id, p.period AS bucket_period, avg(e.score) AS score, count(f.id) AS total_cnt
                   FROM facts_10c2_bugs f JOIN periods p ON f.event_date <@ p.rng CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(score float8)
                   WHERE f.deleted_at IS NULL AND e.score IS NOT NULL GROUP BY f.id, f.entity_id, p.period)
        SELECT d.period, round(avg(m.score)::numeric, 6), coalesce(sum(m.total_cnt), 0), count(DISTINCT m.id)
        FROM (VALUES ('current', nextval('seq_10c2_vol')), ('current', nextval('seq_10c2_vol')), ('prev', nextval('seq_10c2_vol'))) AS d(period, sv)
        LEFT JOIN mapped m ON m.bucket_period = d.period GROUP BY d.period$q$;
BEGIN
    FOR l IN EXECUTE 'EXPLAIN (COSTS off) ' || q LOOP plan_txt := plan_txt || l || E'\n'; END LOOP;
    IF position('Sift Two-Level Aggregate' in plan_txt) = 0 THEN RAISE EXCEPTION 'expected two-level plan: %', plan_txt; END IF;
    PERFORM setval('seq_10c2_vol', 1, false);
    EXECUTE 'SELECT string_agg(t::text, E''\n'' ORDER BY t::text) FROM (' || q || ') t' INTO s_res; s_cur := currval('seq_10c2_vol');
    PERFORM set_config('sift.enable_scan', 'off', true); PERFORM set_config('sift.enable_agg', 'off', true); PERFORM set_config('sift.enable_col_scan', 'off', true);
    PERFORM setval('seq_10c2_vol', 1, false);
    EXECUTE 'SELECT string_agg(t::text, E''\n'' ORDER BY t::text) FROM (' || q || ') t' INTO p_res; p_cur := currval('seq_10c2_vol');
    PERFORM set_config('sift.enable_scan', 'on', true); PERFORM set_config('sift.enable_agg', 'on', true); PERFORM set_config('sift.enable_col_scan', 'on', true);
    IF s_res IS DISTINCT FROM p_res OR s_cur <> p_cur OR s_cur <> 3 THEN
        RAISE EXCEPTION 'volatile spine mismatch: s_cur=% p_cur=% s=% p=%', s_cur, p_cur, s_res, p_res;
    END IF;
END $$;
DROP SEQUENCE seq_10c2_vol;
-- Map cube (!pb->is_list) with NULL map values (nn_meas >= 0) + count(DISTINCT)
CREATE TABLE facts_10c2_map (id bigint PRIMARY KEY, entity_id bigint NOT NULL, event_date date NOT NULL, deleted_at timestamptz, doc jsonb NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts_10c2_map SELECT g, 1 + ((g - 1) % 20), DATE '2024-07-01' + ((g * 7) % 730),
    CASE WHEN g % 100 = 0 THEN TIMESTAMPTZ '2026-01-15 00:00:00Z' ELSE NULL END,
    CASE WHEN g % 6 = 0 THEN '{"k1":null,"k2":null,"k3":null}'::jsonb
         WHEN g % 3 = 0 THEN format('{"k1":%s,"k2":null}', round((4.0 + (g % 50) * 0.1)::numeric, 1))::jsonb
         ELSE format('{"k1":%s,"k2":%s}', round((4.0 + (g % 50) * 0.1)::numeric, 1), round((5.0 + ((g * 3) % 50) * 0.1)::numeric, 1))::jsonb END
FROM generate_series(1, 12288) g;
VACUUM (FREEZE, ANALYZE) facts_10c2_map;
CREATE INDEX facts_10c2_map_col ON facts_10c2_map USING sift_col (id, entity_id, event_date, deleted_at, doc) WITH (key_order = 'entity_id, event_date', paths = 'doc.* float8', buckets = 'doc.*: [6.0, 8.0]', preagg = 'cube(deleted_at); rollup(doc.*)');
SELECT * FROM c10c2_check('T2_map_cube_nn_meas', $q$
SELECT m.k, round(avg(m.score)::numeric, 6), coalesce(sum(m.cnt), 0), count(DISTINCT m.id), count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM (SELECT f.id, r.key AS k, avg((r.value #>> '{}')::float8) AS score, count(f.id) AS cnt
      FROM facts_10c2_map f CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
      WHERE f.deleted_at IS NULL AND (r.value #>> '{}')::float8 IS NOT NULL GROUP BY f.id, r.key) m
GROUP BY m.k$q$);
DROP TABLE facts_10c2_map;
-- Exact PG parity on Format 1 index as well
DROP INDEX facts_10c2_col;
SET sift.test_create_format1 = on;
CREATE INDEX facts_10c2_col_f1 ON facts_10c2 USING sift_col (
	id, entity_id, src_id, event_date, deleted_at, items
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'items.entries[]{cat astext, sub astext, pol astext, score float8}',
	buckets = 'items.entries[].score: [6.0, 8.0]'
);

SELECT * FROM c10c2_check('F1_C0b_ctrl_two_cat', $q$
SELECT cat, round(avg(avg_score)::numeric, 6), count(DISTINCT id),
       count(DISTINCT id) FILTER (WHERE avg_score >= 8.0)
FROM (
    SELECT f.id, e.cat, avg(e.score) AS avg_score
    FROM facts_10c2 f
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(cat text, score float8)
    WHERE f.deleted_at IS NULL
    GROUP BY f.id, e.cat
) t
GROUP BY cat
$q$);

SELECT * FROM c10c2_check('F1_T2a_two_overall_base', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year'),
           ('empty',   daterange('2020-01-01', '2020-12-31', '[]'), INTERVAL '0 day')
),
all_dates AS (SELECT period, NULL::date AS bdate FROM periods),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period,
           avg(e.score) AS score,
           count(f.id) FILTER (WHERE e.pol = 'positive') AS pos_cnt,
           count(f.id) AS total_cnt
    FROM facts_10c2 f
    JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(pol text, score float8)
    WHERE f.deleted_at IS NULL
      AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
        OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
      AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period
)
SELECT d.period, round(avg(m.score)::numeric, 6),
       coalesce(sum(m.pos_cnt), 0), coalesce(sum(m.total_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id),
       count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0)
FROM all_dates d
LEFT JOIN mapped m ON m.bucket_period = d.period
GROUP BY d.period
$q$);

SELECT * FROM c10c2_check('F1_T2b_two_overall_per_month', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year'),
           ('empty',   daterange('2020-01-01', '2020-02-29', '[]'), INTERVAL '0 day')
),
all_dates AS (
    SELECT period,
           generate_series(date_trunc('month', lower(rng))::date + iv,
                           date_trunc('month', (upper(rng) - INTERVAL '1 day')::date)::date + iv,
                           INTERVAL '1 month')::date AS bdate
    FROM periods
),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period,
           ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bucket_date,
           avg(e.score) AS score,
           count(f.id) FILTER (WHERE e.pol = 'positive') AS pos_cnt,
           count(f.id) AS total_cnt
    FROM facts_10c2 f
    JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(pol text, score float8)
    WHERE f.deleted_at IS NULL
      AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
        OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
      AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period, ((date_trunc('month', f.event_date)::date + p.iv)::date)
)
SELECT d.bdate, d.period, round(avg(m.score)::numeric, 6),
       coalesce(sum(m.pos_cnt), 0), coalesce(sum(m.total_cnt), 0),
       count(DISTINCT m.id), count(DISTINCT m.entity_id)
FROM all_dates d
LEFT JOIN mapped m ON m.bucket_period = d.period AND m.bucket_date = d.bdate
GROUP BY d.bdate, d.period
$q$);

SELECT * FROM c10c2_check('F1_T2c_two_overall_single_entity', $q$
WITH periods(period, rng, iv) AS (
    VALUES ('current', daterange('2025-07-01', '2026-06-30', '[]'), INTERVAL '0 day'),
           ('prev',    daterange('2024-07-01', '2025-06-30', '[]'), INTERVAL '1 year'),
           ('empty',   daterange('2020-01-01', '2020-12-31', '[]'), INTERVAL '0 day')
),
all_dates AS (SELECT period, NULL::date AS bdate FROM periods),
mapped AS (
    SELECT f.id, f.entity_id, p.period AS bucket_period,
           avg(e.score) AS score,
           count(f.id) FILTER (WHERE e.pol = 'positive') AS pos_cnt,
           count(f.id) AS total_cnt
    FROM facts_10c2 f
    JOIN periods p ON f.event_date <@ p.rng
    CROSS JOIN LATERAL jsonb_to_recordset(f.items -> 'entries') AS e(pol text, score float8)
    WHERE f.deleted_at IS NULL
      AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30')
        OR (f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'))
      AND f.entity_id IN (1)
      AND e.score IS NOT NULL
    GROUP BY f.id, f.entity_id, p.period
)
SELECT d.period, round(avg(m.score)::numeric, 6),
       coalesce(sum(m.pos_cnt), 0), coalesce(sum(m.total_cnt), 0),
       count(DISTINCT m.id)
FROM all_dates d
LEFT JOIN mapped m ON m.bucket_period = d.period
GROUP BY d.period
$q$);

DROP INDEX facts_10c2_bugs_col, facts_10c2_code_col;
CREATE INDEX facts_10c2_bugs_col_f1 ON facts_10c2_bugs USING sift_col (
    id, entity_id, event_date, deleted_at, items
) WITH (
    key_order = 'entity_id, event_date',
    paths = 'items.entries[]{cat astext, code int8, score float8, weight float8}',
    buckets = 'items.entries[].score: [6.0, 8.0]'
);
CREATE INDEX facts_10c2_code_col_f1 ON facts_10c2_code USING sift_col (
    id, entity_id, event_date, deleted_at, items
) WITH (
    key_order = 'entity_id, event_date',
    paths = 'items.entries[]{code int8, score float8}',
    buckets = 'items.entries[].score: [6.0, 8.0]'
);

SELECT * FROM c10c2_bug_suite('F1');

DROP TABLE facts_10c2, facts_10c2_bugs, facts_10c2_code, entity_clusters;
DROP FUNCTION c10c2_check(text, text), c10c2_bug_suite(text);
DROP EXTENSION pg_sift_test;
RESET sift.async_maintenance;
RESET sift.test_create_format1;

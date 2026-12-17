-- Analytics Track 4: validated CHECK narrowing for JSON cast ordering (4A), scalar/containment FILTERs
-- beside jsonb_path_exists (4B), EXISTS (LATERAL jsonb_to_recordset [LEFT JOIN LATERAL]) beside outer
-- unnest (4C), and 3-arm CTE inlining cost parity + accurate explain_why() diagnostics (4D).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.agg_force = off;

CREATE TABLE t4_sources (
  id int PRIMARY KEY,
  slug text NOT NULL,
  enabled boolean NOT NULL
);

CREATE TABLE t4_clusters (
  cluster_id int NOT NULL,
  entity_id int NOT NULL,
  PRIMARY KEY (cluster_id, entity_id)
);

CREATE TABLE t4_label_maps (
  entity_id int NOT NULL,
  raw_label text NOT NULL,
  canonical_label text NOT NULL,
  PRIMARY KEY (entity_id, raw_label)
);

CREATE TABLE t4_label_empty (
  entity_id int NOT NULL,
  raw_label text NOT NULL,
  canonical_label text NOT NULL,
  PRIMARY KEY (entity_id, raw_label)
);

CREATE TABLE t4_facts (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  source_id int NOT NULL,
  event_date date NOT NULL,
  country_code text NOT NULL,
  scores jsonb NOT NULL,
  notes jsonb NOT NULL,
  doc jsonb NOT NULL,
  CONSTRAINT t4_scores_num_chk CHECK (
    jsonb_typeof(scores) = 'object'
    AND NOT jsonb_path_exists(scores, '$.* ? (@.type() != "number" && @.type() != "null")')
  )
) WITH (autovacuum_enabled = false);

CREATE TABLE t4_facts_nv (LIKE t4_facts) WITH (autovacuum_enabled = false);
ALTER TABLE t4_facts_nv ADD CONSTRAINT t4_nv_chk CHECK (
  jsonb_typeof(scores) = 'object'
  AND NOT jsonb_path_exists(scores, '$.* ? (@.type() != "number" && @.type() != "null")')
) NOT VALID;

CREATE TABLE t4_facts_ne (LIKE t4_facts) WITH (autovacuum_enabled = false);
DO $$
BEGIN
  IF current_setting('server_version_num')::int >= 180000 THEN
    EXECUTE $c$
      ALTER TABLE t4_facts_ne ADD CONSTRAINT t4_ne_chk CHECK (
        jsonb_typeof(scores) = 'object'
        AND NOT jsonb_path_exists(scores, '$.* ? (@.type() != "number" && @.type() != "null")')
      ) NOT ENFORCED
    $c$;
  END IF;
END $$;

CREATE TABLE t4_facts_inh (LIKE t4_facts) WITH (autovacuum_enabled = false);
ALTER TABLE t4_facts_inh ADD CONSTRAINT t4_inh_chk CHECK (
  jsonb_typeof(scores) = 'object'
  AND NOT jsonb_path_exists(scores, '$.* ? (@.type() != "number" && @.type() != "null")')
) NO INHERIT;
CREATE TABLE t4_facts_inh_child () INHERITS (t4_facts_inh) WITH (autovacuum_enabled = false);

INSERT INTO t4_sources
SELECT g, CASE WHEN g = 1 THEN 'alpha' ELSE 'src_' || g END, g <= 45
FROM generate_series(1, 50) g;

INSERT INTO t4_clusters SELECT 1, g FROM generate_series(1, 5) g;

INSERT INTO t4_label_maps
SELECT e, 'lbl_' || r, 'canon_' || (r % 5)
FROM generate_series(1, 50) e, generate_series(0, 9) r;

INSERT INTO t4_facts
SELECT
  g,
  (g % 500) + 1,
  (g % 50) + 1,
  date '2025-01-01' + (g % 365),
  CASE WHEN g % 50 = 0 THEN 'US' ELSE 'BR' END,
  jsonb_build_object('total', (g % 10) + 1, 'clean', (g % 5) + 1),
  CASE WHEN g % 3 = 0 THEN '[{"kind":"reply","body":"ok"}]'::jsonb ELSE '[]'::jsonb END,
  jsonb_build_object(
    'status', CASE WHEN g % 2 = 0 THEN 'ok' ELSE 'pending' END,
    'items', jsonb_build_array(
      jsonb_build_object(
        'label', 'lbl_' || (g % 10),
        'sign', CASE WHEN g % 2 = 0 THEN 'pos' ELSE 'neg' END,
        'weight', 1.5
      )
    )
  )
FROM generate_series(1, 60000) g; -- 60k rows exceeds the small-table cost threshold without agg_force

INSERT INTO t4_facts_nv SELECT * FROM t4_facts WHERE id <= 3000;
INSERT INTO t4_facts_ne SELECT * FROM t4_facts WHERE id <= 3000;
INSERT INTO t4_facts_inh SELECT * FROM t4_facts WHERE id <= 3000;
INSERT INTO t4_facts_inh_child
SELECT 90001, 1, 1, date '2025-01-02', 'US', '{"total":"bad"}'::jsonb, '[]'::jsonb, '{"status":"ok","items":[]}'::jsonb;

CREATE INDEX t4_facts_sift ON t4_facts USING sift_col (
  entity_id, event_date, source_id, country_code, id, scores, notes, doc
) WITH (
  paths = 'scores.* float8, notes[]{kind text}, doc.status text, doc.items[]{label text, sign text, weight float8}'
);
CREATE INDEX t4_nv_sift ON t4_facts_nv USING sift_col (entity_id, event_date, scores) WITH (paths = 'scores.* float8');
CREATE INDEX t4_ne_sift ON t4_facts_ne USING sift_col (entity_id, event_date, scores) WITH (paths = 'scores.* float8');
CREATE INDEX t4_inh_sift ON t4_facts_inh USING sift_col (entity_id, event_date, scores) WITH (paths = 'scores.* float8');

VACUUM ANALYZE t4_facts, t4_facts_nv, t4_facts_ne, t4_facts_inh, t4_facts_inh_child,
               t4_sources, t4_clusters, t4_label_maps, t4_label_empty;

CREATE FUNCTION t4_is_f2() RETURNS bool LANGUAGE sql STABLE AS $$
  SELECT coalesce(current_setting('sift.test_create_format1', true), 'off') <> 'on';
$$;

CREATE FUNCTION t4_check(q text, want_agg int DEFAULT 1) RETURNS TABLE (n bigint, diff bigint, plan_ok bool, has_cte bool) LANGUAGE plpgsql AS $$
DECLARE l text; agg_nodes int;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'CREATE TEMP TABLE t4_on ON COMMIT DROP AS ' || q;
	agg_nodes := 0;
	has_cte := false;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift (Aggregate|Top-N)\)' THEN agg_nodes := agg_nodes + 1; END IF;
		IF l ~ 'CTE Scan' THEN has_cte := true; END IF;
	END LOOP;
	plan_ok := NOT t4_is_f2() OR agg_nodes = want_agg;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE t4_off ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO n FROM t4_on;
	SELECT count(*) INTO diff FROM ((TABLE t4_on EXCEPT ALL TABLE t4_off) UNION ALL (TABLE t4_off EXCEPT ALL TABLE t4_on)) x;
	DROP TABLE t4_on, t4_off;
	RETURN NEXT;
END $$;

CREATE FUNCTION t4_why(k_in text, q text, want_arm text, want_used bool, want_slug text)
RETURNS TABLE (k text, ok bool) LANGUAGE plpgsql AS $$
DECLARE w record;
BEGIN
	k := k_in;
	IF NOT t4_is_f2() THEN
		ok := true;
		RETURN NEXT;
		RETURN;
	END IF;
	SELECT * INTO w FROM sift.explain_why(q) LIMIT 1;
	ok := w.arm = want_arm AND w.used = want_used AND coalesce(w.slug, '') = want_slug;
	RETURN NEXT;
END $$;

CREATE FUNCTION t4_err(q text, sift_on bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	PERFORM set_config('sift.enable_agg', CASE WHEN sift_on THEN 'on' ELSE 'off' END, true);
	EXECUTE 'SELECT count(*) FROM (' || q || ') x' INTO n;
	RETURN 'ok ' || n;
EXCEPTION WHEN OTHERS THEN
	RETURN 'err ' || SQLSTATE;
END $$;

-- 4A: validated CHECK narrows json_order across IN-list, joined unnests, and row Top-N
SELECT * FROM t4_why('4A_in_why', $$
  SELECT f.entity_id, count(*) FROM t4_facts f
  WHERE f.entity_id IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
    AND f.event_date >= '2025-01-01'
    AND (f.scores ->> 'total')::float8 = 10
  GROUP BY f.entity_id
$$, 'single', true, '');

SELECT '4A_in' AS q, * FROM t4_check($$
  SELECT f.entity_id, count(*) AS cnt FROM t4_facts f
  WHERE f.entity_id IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
    AND f.event_date >= '2025-01-01'
    AND (f.scores ->> 'total')::float8 = 10
  GROUP BY f.entity_id
$$);

SELECT '4A_rec' AS q, * FROM t4_check($$
  SELECT it.label, count(*) AS cnt FROM t4_facts f
  JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text, sign text, weight float8)
  WHERE f.event_date >= '2025-01-01'
    AND (f.scores ->> 'total')::float8 = 5
  GROUP BY it.label
$$);

SELECT '4A_each' AS q, * FROM t4_check($$
  SELECT e.key, count(*) AS cnt FROM t4_facts f
  JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  CROSS JOIN LATERAL jsonb_each(f.scores) AS e(key, value)
  WHERE f.event_date >= '2025-01-01'
    AND (f.scores ->> 'total')::float8 = 5
  GROUP BY e.key
$$);

SELECT * FROM t4_why('4A_topn_why', $$
  SELECT f.id, f.event_date FROM t4_facts f
  WHERE f.entity_id IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
    AND f.event_date >= '2025-01-01'
    AND (f.scores ->> 'total')::float8 >= 8
  ORDER BY f.event_date DESC, f.id DESC LIMIT 5
$$, 'topn', true, '');

SELECT '4A_topn' AS q, * FROM t4_check($$
  SELECT f.id, f.event_date FROM t4_facts f
  WHERE f.entity_id IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
    AND f.event_date >= '2025-01-01'
    AND (f.scores ->> 'total')::float8 >= 8
  ORDER BY f.event_date DESC, f.id DESC LIMIT 5
$$, 0);

-- Guardrails: NOT VALID, NOT ENFORCED, and NO INHERIT with child still refuse
SELECT * FROM t4_why('4A_nv', $$
  SELECT f.entity_id, count(*) FROM t4_facts_nv f
  WHERE f.entity_id IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
    AND f.event_date >= '2025-01-01'
    AND (f.scores ->> 'total')::float8 = 10
  GROUP BY f.entity_id
$$, 'single', false, 'json_order');

SELECT * FROM t4_why('4A_ne', $$
  SELECT f.entity_id, count(*) FROM t4_facts_ne f
  WHERE f.entity_id IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
    AND f.event_date >= '2025-01-01'
    AND (f.scores ->> 'total')::float8 = 10
  GROUP BY f.entity_id
$$, 'single', false, 'json_order');

SELECT '4A_inh' AS k, t4_err(q, true) = t4_err(q, false) AS parity, t4_err(q, false) AS err
FROM (VALUES ($$SELECT f.entity_id, count(*) FROM t4_facts_inh f WHERE f.entity_id IN (1, 2) AND (f.scores ->> 'total')::float8 = 10 GROUP BY f.entity_id$$)) v(q);

-- 1e400 passes jsonb_typeof CHECK but overflows float8: must raise 22003 identically to PG
INSERT INTO t4_facts VALUES (
  90002, 1, 1, date '2025-01-02', 'US', '{"total": 1e400}'::jsonb, '[]'::jsonb, '{"status":"ok","items":[]}'::jsonb
);
SELECT t4_err(q, true) = t4_err(q, false) AS ovf_parity, t4_err(q, false) AS ovf_err
FROM (VALUES ($$SELECT f.entity_id, count(*) FROM t4_facts f WHERE f.entity_id IN (1, 2) AND (f.scores ->> 'total')::float8 = 10 GROUP BY f.entity_id$$)) v(q);
DELETE FROM t4_facts WHERE id = 90002;
VACUUM t4_facts;

-- 4B: FILTER (@>, ?) and typed scalar reads alongside WHERE jsonb_path_exists
SELECT '4B_where' AS q, * FROM t4_check($$
  SELECT f.entity_id,
         count(*) FILTER (WHERE f.doc @> '{"status":"ok"}') AS ok_cnt,
         count(*) FILTER (WHERE f.doc ? 'status') AS has_cnt,
         sum((f.scores ->> 'clean')::float8) FILTER (WHERE (f.doc ->> 'status') = 'ok') AS clean_sum
  FROM t4_facts f
  JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  WHERE f.event_date >= '2025-01-01'
    AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")')
  GROUP BY f.entity_id
$$);

SELECT * FROM t4_why('4B_why', $$
  SELECT f.entity_id,
         count(*) FILTER (WHERE f.doc @> '{"status":"ok"}') AS ok_cnt,
         count(*) FILTER (WHERE f.doc ? 'status') AS has_cnt
  FROM t4_facts f
  JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  WHERE f.event_date >= '2025-01-01'
    AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")')
  GROUP BY f.entity_id
$$, 'single', true, '');

-- Failing WHERE candidate in unnest must NOT wipe FILTER candidates and misreport slug=aggregate
SELECT * FROM t4_why('4B_fail_where', $$
  SELECT it.label, count(*) FILTER (WHERE jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")')) AS cnt
  FROM t4_facts f
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text, sign text, weight float8)
  WHERE f.event_date >= '2025-01-01'
    AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "other" && @.extra > 1)')
  GROUP BY it.label
$$, 'single', false, 'where');

-- 4B regression: TEXT/JSONB map member reads beside WHERE jsonb_path_exists must fall back cleanly
-- (no SIGSEGV / wrong SVEC_I64), while valid numeric casts (e.g. ::int4) stay pushed
SELECT '4B_text_filter' AS q, * FROM t4_check($$
  SELECT f.entity_id,
         count(*) FILTER (WHERE (f.scores ->> 'total') = '10') AS txt_cnt,
         count(*) FILTER (WHERE f.scores @> '{"total": 10}') AS jb_cnt
  FROM t4_facts f
  JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  WHERE f.event_date >= '2025-01-01'
    AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")')
  GROUP BY f.entity_id
$$, 0);

SELECT '4B_text_groupby' AS q, * FROM t4_check($$
  SELECT (f.scores ->> 'total') AS total_txt, count(*) AS cnt
  FROM t4_facts f
  JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  WHERE f.event_date >= '2025-01-01'
    AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")')
  GROUP BY (f.scores ->> 'total')
$$, 0);

SELECT '4B_int4_filter' AS q, * FROM t4_check($$
  SELECT f.entity_id,
         count(*) FILTER (WHERE (f.scores -> 'total')::int4 = 10) AS i4_cnt
  FROM t4_facts f
  JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  WHERE f.event_date >= '2025-01-01'
    AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")')
  GROUP BY f.entity_id
$$, CASE WHEN current_setting('server_version_num')::int >= 180000 THEN 1 ELSE 0 END);

-- 4C: EXISTS (LATERAL jsonb_to_recordset ...) with and without LEFT JOIN LATERAL lookup beside outer unnest
SELECT '4C_plain' AS q, * FROM t4_check($$
  SELECT it.label, count(*) AS cnt
  FROM t4_facts f
  JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text, sign text, weight float8)
  WHERE f.event_date >= '2025-01-01'
    AND EXISTS (
      SELECT 1 FROM LATERAL jsonb_to_recordset(f.doc->'items') AS it2(label text, sign text, weight float8)
      WHERE it2.sign = 'neg'
    )
  GROUP BY it.label
$$);

SELECT '4C_dim' AS q, * FROM t4_check($$
  SELECT it.label, count(*) AS cnt
  FROM t4_facts f
  JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text, sign text, weight float8)
  WHERE f.event_date >= '2025-01-01'
    AND EXISTS (
      SELECT 1 FROM LATERAL jsonb_to_recordset(f.doc->'items') AS it2(label text, sign text, weight float8)
      LEFT JOIN LATERAL (
        SELECT lm.canonical_label FROM t4_label_maps lm
        WHERE lm.entity_id = f.entity_id AND lm.raw_label = it2.label
        LIMIT 1
      ) lm ON true
      WHERE COALESCE(lm.canonical_label, it2.label) = 'canon_1'
    )
  GROUP BY it.label
$$);

SELECT '4C_dim_empty' AS q, * FROM t4_check($$
  SELECT it.label, count(*) AS cnt
  FROM t4_facts f
  JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text, sign text, weight float8)
  WHERE f.event_date >= '2025-01-01'
    AND EXISTS (
      SELECT 1 FROM LATERAL jsonb_to_recordset(f.doc->'items') AS it2(label text, sign text, weight float8)
      LEFT JOIN LATERAL (
        SELECT lm.canonical_label FROM t4_label_empty lm
        WHERE lm.entity_id = f.entity_id AND lm.raw_label = it2.label
        LIMIT 1
      ) lm ON true
      WHERE COALESCE(lm.canonical_label, it2.label) = 'lbl_1'
    )
  GROUP BY it.label
$$);

-- 4C regressions: probe-side expression in test_dim and raising WHERE beside EXISTS (sift_col & sift_table)
CREATE TABLE t4_tbl (LIKE t4_facts) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO t4_tbl SELECT * FROM t4_facts WHERE id <= 1000;
SELECT sift.table_set_paths('t4_tbl', 'scores', 'scores.* float8');
SELECT sift.table_set_paths('t4_tbl', 'notes', 'notes[]{kind text}');
SELECT sift.table_set_paths('t4_tbl', 'doc', 'doc.status text, doc.items[]{label text, sign text, weight float8}');
VACUUM FULL ANALYZE t4_tbl;

SELECT '4C_probe_expr_col' AS q, * FROM t4_check($$
  SELECT it.label, count(*) AS cnt
  FROM t4_facts f
  JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text, sign text, weight float8)
  WHERE f.event_date >= '2025-01-01'
    AND EXISTS (
      SELECT 1 FROM LATERAL jsonb_to_recordset(f.doc->'items') AS it2(label text, sign text, weight float8)
      LEFT JOIN LATERAL (
        SELECT lm.canonical_label FROM t4_label_maps lm
        WHERE lm.entity_id = f.entity_id + 0 AND lm.raw_label = it2.label
        LIMIT 1
      ) lm ON true
      WHERE COALESCE(lm.canonical_label, it2.label) = 'canon_1'
    )
  GROUP BY it.label
$$, 1);

SET sift.agg_force = on;
SELECT '4C_probe_expr_tbl' AS q, * FROM t4_check($$
  SELECT it.label, count(*) AS cnt
  FROM t4_tbl f
  JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text, sign text, weight float8)
  WHERE f.event_date >= '2025-01-01'
    AND EXISTS (
      SELECT 1 FROM LATERAL jsonb_to_recordset(f.doc->'items') AS it2(label text, sign text, weight float8)
      LEFT JOIN LATERAL (
        SELECT lm.canonical_label FROM t4_label_maps lm
        WHERE lm.entity_id = f.entity_id + 0 AND lm.raw_label = it2.label
        LIMIT 1
      ) lm ON true
      WHERE COALESCE(lm.canonical_label, it2.label) = 'canon_1'
    )
  GROUP BY it.label
$$, 1);

SELECT k, t4_err(q, true) = t4_err(q, false) AS parity, t4_err(q, false) AS err
FROM (VALUES
  ('4C_raise_dim_col', $$SELECT it.label, count(*) FROM t4_facts f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text, sign text, weight float8) WHERE f.event_date >= '2025-01-01' AND (10 / (f.entity_id - 1)) > 0 AND EXISTS (SELECT 1 FROM LATERAL jsonb_to_recordset(f.doc->'items') AS it2(label text, sign text, weight float8) LEFT JOIN LATERAL (SELECT lm.canonical_label FROM t4_label_maps lm WHERE lm.entity_id = f.entity_id AND lm.raw_label = it2.label LIMIT 1) lm ON true WHERE COALESCE(lm.canonical_label, it2.label) = 'canon_1') GROUP BY it.label$$),
  ('4C_raise_dim_tbl', $$SELECT it.label, count(*) FROM t4_tbl f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text, sign text, weight float8) WHERE f.event_date >= '2025-01-01' AND (10 / (f.entity_id - 1)) > 0 AND EXISTS (SELECT 1 FROM LATERAL jsonb_to_recordset(f.doc->'items') AS it2(label text, sign text, weight float8) LEFT JOIN LATERAL (SELECT lm.canonical_label FROM t4_label_maps lm WHERE lm.entity_id = f.entity_id AND lm.raw_label = it2.label LIMIT 1) lm ON true WHERE COALESCE(lm.canonical_label, it2.label) = 'canon_1') GROUP BY it.label$$),
  ('4C_raise_plain_col', $$SELECT it.label, count(*) FROM t4_facts f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text, sign text, weight float8) WHERE f.event_date >= '2025-01-01' AND (10 / (f.entity_id - 1)) > 0 AND EXISTS (SELECT 1 FROM LATERAL jsonb_to_recordset(f.doc->'items') AS it2(label text, sign text, weight float8) WHERE it2.sign = 'neg') GROUP BY it.label$$),
  ('4C_raise_plain_tbl', $$SELECT it.label, count(*) FROM t4_tbl f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text, sign text, weight float8) WHERE f.event_date >= '2025-01-01' AND (10 / (f.entity_id - 1)) > 0 AND EXISTS (SELECT 1 FROM LATERAL jsonb_to_recordset(f.doc->'items') AS it2(label text, sign text, weight float8) WHERE it2.sign = 'neg') GROUP BY it.label$$)
) v(k, q);
SET sift.agg_force = off;

-- 4D: 3-arm CTE with selective dim JOIN (s.slug = 'alpha') inline parity + parallel first_row + accurate explain_why()
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET max_parallel_workers_per_gather = 4;

SELECT '4D_cte_join' AS q, * FROM t4_check($$
  WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date, f.doc
    FROM t4_facts f
    JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
    JOIN t4_sources s ON s.id = f.source_id AND s.enabled = true
    WHERE f.event_date >= '2025-01-01' AND s.slug = 'alpha'
  ),
  mapped_rows AS (
    SELECT bf.id, bf.entity_id,
           COALESCE(lm.canonical_label, it.label) AS canonical_label,
           it.sign
    FROM base_facts bf
    CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS it(label text, sign text, weight float8)
    LEFT JOIN LATERAL (
      SELECT lm.canonical_label FROM t4_label_maps lm
      WHERE lm.entity_id = bf.entity_id AND lm.raw_label = it.label
      LIMIT 1
    ) lm ON true
  )
  SELECT 'a1' AS arm, canonical_label, count(*) AS cnt FROM mapped_rows GROUP BY canonical_label
  UNION ALL
  SELECT 'a2' AS arm, canonical_label, count(*) FILTER (WHERE sign = 'pos') AS cnt FROM mapped_rows GROUP BY canonical_label
  UNION ALL
  SELECT 'a3' AS arm, canonical_label, count(DISTINCT id) AS cnt FROM mapped_rows GROUP BY canonical_label
$$, 3);

SELECT * FROM t4_why('4D_cte_why', $$
  WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date, f.doc
    FROM t4_facts f
    JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
    JOIN t4_sources s ON s.id = f.source_id AND s.enabled = true
    WHERE f.event_date >= '2025-01-01' AND s.slug = 'alpha'
  ),
  mapped_rows AS (
    SELECT bf.id, bf.entity_id,
           COALESCE(lm.canonical_label, it.label) AS canonical_label,
           it.sign
    FROM base_facts bf
    CROSS JOIN LATERAL jsonb_to_recordset(bf.doc->'items') AS it(label text, sign text, weight float8)
    LEFT JOIN LATERAL (
      SELECT lm.canonical_label FROM t4_label_maps lm
      WHERE lm.entity_id = bf.entity_id AND lm.raw_label = it.label
      LIMIT 1
    ) lm ON true
  )
  SELECT 'a1' AS arm, canonical_label, count(*) AS cnt FROM mapped_rows GROUP BY canonical_label
  UNION ALL
  SELECT 'a2' AS arm, canonical_label, count(*) FILTER (WHERE sign = 'pos') AS cnt FROM mapped_rows GROUP BY canonical_label
  UNION ALL
  SELECT 'a3' AS arm, canonical_label, count(DISTINCT id) AS cnt FROM mapped_rows GROUP BY canonical_label
$$, 'single', true, '');

-- When CTE rewrite genuinely loses on cost (many arms), explain_why() must report used=f, slug=cost
RESET min_parallel_table_scan_size;
RESET min_parallel_index_scan_size;
SET max_parallel_workers_per_gather = 0;

SELECT * FROM t4_why('4D_cost_rejected', $$
  WITH base_facts AS (
    SELECT f.id, f.entity_id, f.event_date, f.doc
    FROM t4_facts f
    JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
    WHERE f.event_date >= '2025-01-01' AND f.country_code = 'US'
  )
  SELECT 'a1' AS arm, entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a2', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a3', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a4', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a5', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a6', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a7', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a8', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a9', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a10', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a11', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a12', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a13', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a14', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a15', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a16', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a17', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a18', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a19', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a20', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a21', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a22', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a23', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a24', entity_id, count(*) FROM base_facts GROUP BY 2 UNION ALL
  SELECT 'a25', entity_id, count(*) FROM base_facts GROUP BY 2
$$, 'single', false, 'cost');

-- Declared scalar float8 leaf + raising WHERE ordering parity (sift_col & sift_table, agg_force = off)
CREATE TABLE t4_neon (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  bad_txt text NOT NULL,
  notes jsonb NOT NULL,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO t4_neon
SELECT
  g,
  (g % 500) + 1,
  date '2025-01-01' + (g % 365),
  CASE WHEN (g % 500) + 1 = 1 THEN 'bad' ELSE ((g % 10) + 1)::text END,
  CASE WHEN (g % 500) + 1 = 1 THEN '[]'::jsonb WHEN g % 3 = 0 THEN '[{"kind":"reply"}]'::jsonb ELSE '[]'::jsonb END,
  CASE
    WHEN g = 3 THEN '{"status":"ok","num":10.0,"items":[{"label":"lbl_3"}]}'::jsonb
    WHEN g = 6 THEN '{"status":"ok","num":"10","items":[{"label":"lbl_6"}]}'::jsonb
    WHEN g = 9 THEN '{"status":"ok","num":null,"items":[{"label":"lbl_9"}]}'::jsonb
    WHEN g = 12 THEN '{"status":"ok","items":[{"label":"lbl_2"}]}'::jsonb
    WHEN g = 15 THEN '{"status":"ok","num":9007199254740993,"items":[{"label":"lbl_5"}]}'::jsonb
    ELSE jsonb_build_object(
      'status', CASE WHEN (g % 500) + 1 = 1 THEN 'pending' WHEN g % 2 = 0 THEN 'ok' ELSE 'pending' END,
      'num', (g % 10) + 1,
      'items', jsonb_build_array(jsonb_build_object('label', 'lbl_' || (g % 10)))
    )
  END
FROM generate_series(1, 60000) g; -- 60k rows exceeds the small-table cost threshold without agg_force

CREATE INDEX t4_neon_sift ON t4_neon USING sift_col (entity_id, event_date, bad_txt, notes, doc)
WITH (paths = 'doc.status text, doc.num float8, doc.items[]{label text}, notes[]{kind text}');

CREATE TABLE t4_neon_tbl (LIKE t4_neon) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO t4_neon_tbl SELECT * FROM t4_neon;
SELECT sift.table_set_paths('t4_neon_tbl', 'notes', 'notes[]{kind text}');
SELECT sift.table_set_paths('t4_neon_tbl', 'doc', 'doc.status text, doc.num float8, doc.items[]{label text}');
VACUUM FULL ANALYZE t4_neon, t4_neon_tbl;

-- Bug #1: doc @> '{"num": N}' on declared scalar float8 leaf beside jsonb_path_exists & jsonb_to_recordset
SELECT 'neon1_path10_col' AS q, * FROM t4_check($$
  SELECT f.entity_id, count(*) AS cnt
  FROM t4_neon f
  JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  WHERE f.event_date >= '2025-01-01'
    AND f.doc @> '{"num": 10}'
    AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")')
  GROUP BY f.entity_id
$$);

SELECT 'neon1_path1_col' AS q, * FROM t4_check($$
  SELECT f.entity_id, count(*) AS cnt
  FROM t4_neon f
  JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  WHERE f.event_date >= '2025-01-01'
    AND f.doc @> '{"num": 1}'
    AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")')
  GROUP BY f.entity_id
$$);

SELECT 'neon1_rec10_col' AS q, * FROM t4_check($$
  SELECT it.label, count(*) AS cnt
  FROM t4_neon f
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text)
  WHERE f.event_date >= '2025-01-01'
    AND f.doc @> '{"num": 10}'
  GROUP BY it.label
$$);

SELECT 'neon1_rec1_col' AS q, * FROM t4_check($$
  SELECT it.label, count(*) AS cnt
  FROM t4_neon f
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text)
  WHERE f.event_date >= '2025-01-01'
    AND f.doc @> '{"num": 1}'
  GROUP BY it.label
$$);

SELECT 'neon1_rec10_tbl' AS q, * FROM t4_check($$
  SELECT it.label, count(*) AS cnt
  FROM t4_neon_tbl f
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text)
  WHERE f.event_date >= '2025-01-01'
    AND f.doc @> '{"num": 10}'
  GROUP BY it.label
$$, 0);

-- Bug #2: (doc ->> 'num')::int4 on decimal JSON 10.0 beside jsonb_path_exists / jsonb_to_recordset raises 22P02
SELECT k, t4_err(q, true) = t4_err(q, false) AS parity, t4_err(q, false) AS err
FROM (VALUES
  ('neon2_path_filter_col', $$SELECT f.entity_id, count(*) FILTER (WHERE (f.doc ->> 'num')::int4 = 10) AS c FROM t4_neon f JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 WHERE f.event_date >= '2025-01-01' AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")') GROUP BY f.entity_id HAVING count(*) FILTER (WHERE (f.doc ->> 'num')::int4 = 10) >= 0$$),
  ('neon2_path_where_col', $$SELECT f.entity_id, count(*) FROM t4_neon f JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 WHERE f.event_date >= '2025-01-01' AND (f.doc ->> 'num')::int4 = 10 AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")') GROUP BY f.entity_id$$),
  ('neon2_rec_filter_col', $$SELECT it.label, count(*) FILTER (WHERE (f.doc ->> 'num')::int4 = 10) AS c FROM t4_neon f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(label text) WHERE f.event_date >= '2025-01-01' GROUP BY it.label HAVING count(*) FILTER (WHERE (f.doc ->> 'num')::int4 = 10) >= 0$$),
  ('neon2_path_filter_tbl', $$SELECT f.entity_id, count(*) FILTER (WHERE (f.doc ->> 'num')::int4 = 10) AS c FROM t4_neon_tbl f JOIN t4_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 WHERE f.event_date >= '2025-01-01' AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")') GROUP BY f.entity_id HAVING count(*) FILTER (WHERE (f.doc ->> 'num')::int4 = 10) >= 0$$)
) v(k, q);

-- Bug #3: F2 sift_table raising WHERE beside jsonb_path_exists / @> (short-circuited by PG)
SELECT 'neon3_div_path_tbl' AS q, * FROM t4_check($$
  SELECT f.entity_id, count(*) AS cnt
  FROM t4_neon_tbl f
  WHERE f.event_date >= '2025-01-01'
    AND (100 / (f.entity_id - 1)) > 0
    AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")')
  GROUP BY f.entity_id
$$, 0);

SELECT 'neon3_div_contains_tbl' AS q, * FROM t4_check($$
  SELECT f.entity_id, count(*) AS cnt
  FROM t4_neon_tbl f
  WHERE f.event_date >= '2025-01-01'
    AND (100 / (f.entity_id - 1)) > 0
    AND f.doc @> '{"status":"ok"}'
  GROUP BY f.entity_id
$$, 0);

SELECT 'neon3_cast_path_tbl' AS q, * FROM t4_check($$
  SELECT f.entity_id, count(*) AS cnt
  FROM t4_neon_tbl f
  WHERE f.event_date >= '2025-01-01'
    AND (f.bad_txt::int) > 0
    AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")')
  GROUP BY f.entity_id
$$);

SELECT k, t4_err(q, true) = t4_err(q, false) AS parity, t4_err(q, false) AS err
FROM (VALUES
  ('neon3_div_path_ok', $$SELECT f.entity_id, count(*) FROM t4_neon_tbl f WHERE f.event_date >= '2025-01-01' AND (100 / (f.entity_id - 1)) > 0 AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")') GROUP BY f.entity_id$$),
  ('neon3_div_contains_ok', $$SELECT f.entity_id, count(*) FROM t4_neon_tbl f WHERE f.event_date >= '2025-01-01' AND (100 / (f.entity_id - 1)) > 0 AND f.doc @> '{"status":"ok"}' GROUP BY f.entity_id$$),
  ('neon3_cast_path_ok', $$SELECT f.entity_id, count(*) FROM t4_neon_tbl f WHERE f.event_date >= '2025-01-01' AND (f.bad_txt::int) > 0 AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "reply")') GROUP BY f.entity_id$$)
) v(k, q);

-- Bug #4: SIFT_BQ_VX 3VL NULL-LHS short-circuit on top-level WHERE conjuncts (sift_col & sift_table, agg_force = off)
CREATE TABLE t4_3vl (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  a int,
  b int
) WITH (autovacuum_enabled = false);

INSERT INTO t4_3vl
SELECT g, (g % 500) + 1, CASE WHEN (g % 500) + 1 = 1 THEN NULL ELSE 1 END, 2
FROM generate_series(1, 60000) g; -- 60k rows exceeds the small-table cost threshold without agg_force

CREATE INDEX t4_3vl_sift ON t4_3vl USING sift_col (id, entity_id, a, b);
CREATE TABLE t4_3vl_tbl (LIKE t4_3vl) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO t4_3vl_tbl SELECT * FROM t4_3vl;
VACUUM FULL ANALYZE t4_3vl, t4_3vl_tbl;

SELECT 'neon4_vx_3vl_col' AS q, * FROM t4_check($$
  SELECT entity_id, count(*) AS cnt
  FROM t4_3vl
  WHERE a < b AND (100 / (entity_id - 1)) > 0
  GROUP BY entity_id
$$);

SELECT 'neon4_vx_3vl_tbl' AS q, * FROM t4_check($$
  SELECT entity_id, count(*) AS cnt
  FROM t4_3vl_tbl
  WHERE a < b AND (100 / (entity_id - 1)) > 0
  GROUP BY entity_id
$$);

SELECT k, t4_err(q, true) = t4_err(q, false) AS parity, t4_err(q, false) AS err
FROM (VALUES
  ('neon4_vx_3vl_ok_col', $$SELECT entity_id, count(*) FROM t4_3vl WHERE a < b AND (100 / (entity_id - 1)) > 0 GROUP BY entity_id$$),
  ('neon4_vx_3vl_ok_tbl', $$SELECT entity_id, count(*) FROM t4_3vl_tbl WHERE a < b AND (100 / (entity_id - 1)) > 0 GROUP BY entity_id$$),
  ('neon4_vx_3vl_not_col', $$SELECT entity_id, count(*) FROM t4_3vl WHERE NOT (a < b AND (100 / (entity_id - 1)) > 0) GROUP BY entity_id$$),
  ('neon4_vx_3vl_not_tbl', $$SELECT entity_id, count(*) FROM t4_3vl_tbl WHERE NOT (a < b AND (100 / (entity_id - 1)) > 0) GROUP BY entity_id$$)
) v(k, q);

-- When a < b IS true for entity_id = 1, both PG and Sift must raise 22012
INSERT INTO t4_3vl VALUES (60001, 1, 1, 2);
INSERT INTO t4_3vl_tbl VALUES (60001, 1, 1, 2);
VACUUM ANALYZE t4_3vl, t4_3vl_tbl;

SELECT k, t4_err(q, true) = t4_err(q, false) AS parity, t4_err(q, false) AS err
FROM (VALUES
  ('neon4_vx_3vl_true_col', $$SELECT entity_id, count(*) FROM t4_3vl WHERE a < b AND (100 / (entity_id - 1)) > 0 GROUP BY entity_id$$),
  ('neon4_vx_3vl_true_tbl', $$SELECT entity_id, count(*) FROM t4_3vl_tbl WHERE a < b AND (100 / (entity_id - 1)) > 0 GROUP BY entity_id$$)
) v(k, q);

DROP FUNCTION t4_is_f2(), t4_check(text, int), t4_why(text, text, text, bool, text), t4_err(text, bool);
DROP TABLE t4_facts_inh_child, t4_facts_inh, t4_facts_ne, t4_facts_nv, t4_facts, t4_tbl,
           t4_neon, t4_neon_tbl, t4_3vl, t4_3vl_tbl, t4_label_empty, t4_label_maps, t4_clusters, t4_sources;

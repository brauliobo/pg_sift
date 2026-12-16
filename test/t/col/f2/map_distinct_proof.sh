#!/usr/bin/env bash
# Lane EF-B: Generalized count(DISTINCT id) -> count(*) proof (including alongside
# preagg indexes and disjoint period joins), removal of unrelated preagg heuristic,
# and hoisting of safe dimension-only expressions (including hashed IN SubPlans).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 25
node_init mdp 2 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
statement_timeout = '30s'
autovacuum = off"
node_start mdp || bail "start failed"

sql mdp "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

sql mdp \
	"SET sift.test_limits = 'f2_granule_rows=256'" \
	"CREATE TABLE dim_entities (
		id   int4 PRIMARY KEY,
		grp  text NOT NULL,
		code text NOT NULL
	)" \
	"INSERT INTO dim_entities VALUES
		(1, 'Alpha', 'a1'),
		(2, 'Beta',  'b1'),
		(3, 'Gamma', 'g1'),
		(4, 'Delta', 'd1')" \
	"CREATE TABLE target_entities (id int4 NOT NULL)" \
	"INSERT INTO target_entities VALUES (1), (3)" \
	"CREATE TABLE dim_fanout (
		entity_id int4 NOT NULL,
		tag       text NOT NULL
	)" \
	"INSERT INTO dim_fanout VALUES
		(1, 't1'), (1, 't2'),
		(2, 't1'), (2, 't2'),
		(3, 't1'),
		(4, 't1')" \
	"CREATE TABLE key_labels_collide (
		k     text PRIMARY KEY,
		label text NOT NULL
	)" \
	"INSERT INTO key_labels_collide VALUES
		('k1', 'shared'),
		('k2', 'shared'),
		('k3', 'solo')" \
	"CREATE TABLE key_labels_unique (
		k     text PRIMARY KEY,
		label text NOT NULL
	)" \
	"INSERT INTO key_labels_unique VALUES
		('k1', 'lbl_k1'),
		('k2', 'lbl_k2'),
		('k3', 'lbl_k3')" \
	"CREATE TABLE facts (
		id        int4 PRIMARY KEY,
		null_id   int4,
		entity_id int4 NOT NULL,
		ts        date NOT NULL,
		val       int4 NOT NULL,
		metrics   jsonb NOT NULL
	)" \
	"CREATE UNIQUE INDEX facts_null_id_uq ON facts (null_id)" \
	"INSERT INTO facts
	 SELECT g,
	        CASE WHEN g % 5 = 0 THEN NULL ELSE g END,
	        (g % 4) + 1,
	        DATE '2025-01-01' + ((g - 1) % 59),
	        (g % 10) + 1,
	        jsonb_build_object(
	            'k1', to_jsonb(((g % 5) + 1)::float8),
	            'k2', to_jsonb((((g + 2) % 5) + 1)::float8),
	            'k3', to_jsonb((((g + 4) % 5) + 1)::float8)
	        )
	 FROM generate_series(1, 512) g" \
	"CREATE INDEX facts_col ON facts
	 USING sift_col (id, null_id, entity_id, ts, val, metrics)
	 WITH (
	     key_order = 'ts, entity_id',
	     paths = 'metrics.* float8',
	     preagg = 'off'
	 )" \
	"CREATE INDEX facts_kv_pa ON facts
	 USING sift_preagg (entity_id, date_trunc('day', ts::timestamp))
	 WITH (
	     base = 'facts_col',
	     unnest = 'metrics.*',
	     measures = 'avg(value), count(value), buckets(value, 3.0, 4.0)',
	     granularity = 'granule'
	 )" \
	"VACUUM ANALYZE facts, dim_entities, target_entities, dim_fanout, key_labels_collide, key_labels_unique" \
	>/dev/null || bail "setup failed"

# Bidirectional EXCEPT ALL parity helper: returns 0 iff Sift and Postgres match identically.
parity() {
	local q=$1
	sql mdp "
		SET LOCAL sift.agg_force = on;
		CREATE TEMP TABLE _sift_res AS
		SELECT * FROM ($q) _q;
		SET LOCAL sift.agg_force = off;
		SET LOCAL sift.enable_agg = off;
		CREATE TEMP TABLE _pg_res AS
		SELECT * FROM ($q) _q;
		SELECT count(*) FROM (
			(SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _pg_res)
			UNION ALL
			(SELECT * FROM _pg_res EXCEPT ALL SELECT * FROM _sift_res)
		) _d;
	" | tail -n 1
}

explain_sift() {
	local q=$1
	sql mdp "SET max_parallel_workers_per_gather = 0; SET sift.agg_force = on; EXPLAIN (VERBOSE, COSTS OFF) $q"
}

explain_analyze_sift() {
	local q=$1
	sql mdp "SET max_parallel_workers_per_gather = 0; SET sift.agg_force = on; EXPLAIN (ANALYZE, VERBOSE, COSTS OFF) $q"
}

# --- POSITIVE 1: Plain STAR join count(DISTINCT id) -> count(*) with preserved FILTERs ---
q_star="SELECT d.grp,
               count(DISTINCT f.id) AS total_n,
               count(DISTINCT f.id) FILTER (WHERE f.val >= 5) AS hi_n
        FROM facts f
        JOIN dim_entities d ON d.id = f.entity_id
        GROUP BY d.grp"
p=$(parity "$q_star")
out="parity=$p"
check "P1: plain STAR count(DISTINCT id) + FILTER parity" test "$p" = "0"
plan_txt=$(explain_sift "$q_star")
out="$plan_txt"
check "P1: plain STAR uses Sift Aggregate without Distinct Row Key" bash -c 'grep -q "Sift Aggregate" <<<"$1" && ! grep -q "Distinct Row Key:" <<<"$1"' _ "$plan_txt"

# --- POSITIVE 2: Map unnest + 1:1 dim + preagg index + preserved FILTERs ---
q_map="SELECT d.grp, s.k,
              count(DISTINCT f.id) AS total_n,
              count(DISTINCT f.id) FILTER (WHERE (s.v)::float8 >= 3.0) AS hi_n
       FROM facts f
       JOIN dim_entities d ON d.id = f.entity_id
       CROSS JOIN LATERAL jsonb_each(f.metrics) AS s(k, v)
       GROUP BY d.grp, s.k"
p=$(parity "$q_map")
out="parity=$p"
check "P2: map unnest + 1:1 dim + preagg + FILTER parity" test "$p" = "0"
plan_txt=$(explain_sift "$q_map")
out="$plan_txt"
check "P2: map unnest + 1:1 dim rewrites DISTINCT away" bash -c 'grep -q "Sift Aggregate" <<<"$1" && ! grep -q "Distinct Row Key:" <<<"$1"' _ "$plan_txt"

# --- POSITIVE 3: Disjoint period join (VALUES ranges) + map unnest + preagg + FILTERs ---
q_disjoint_vals="WITH periods(rng, pname) AS (
                     VALUES (daterange('2025-01-01', '2025-02-01', '[)'), 'jan'),
                            (daterange('2025-02-01', '2025-03-01', '[)'), 'feb')
                 )
                 SELECT p.pname, s.k,
                        count(DISTINCT f.id) AS n_all,
                        count(DISTINCT f.id) FILTER (WHERE (s.v)::float8 >= 4.0) AS n_hi
                 FROM facts f
                 JOIN periods p ON f.ts <@ p.rng
                 CROSS JOIN LATERAL jsonb_each(f.metrics) AS s(k, v)
                 GROUP BY p.pname, s.k"
p=$(parity "$q_disjoint_vals")
out="parity=$p"
check "P3: disjoint VALUES period join + map unnest parity" test "$p" = "0"
plan_txt=$(explain_analyze_sift "$q_disjoint_vals")
out="$plan_txt"
check "P3: disjoint VALUES period join hits preagg without Distinct Row Key" bash -c 'grep -q "Sift Aggregate" <<<"$1" && grep -Eq "[1-9][0-9]* answered from stored aggregates" <<<"$1" && ! grep -q "Distinct Row Key:" <<<"$1"' _ "$plan_txt"

# --- POSITIVE 4: Disjoint UNION ALL period CTE collapsed into _sift_ub + map unnest ---
q_disjoint_union="WITH periods AS (
                      SELECT id, entity_id, ts, metrics, 'jan'::text AS pname
                      FROM facts WHERE ts >= DATE '2025-01-01' AND ts < DATE '2025-02-01'
                      UNION ALL
                      SELECT id, entity_id, ts, metrics, 'feb'::text AS pname
                      FROM facts WHERE ts >= DATE '2025-02-01' AND ts < DATE '2025-03-01'
                  )
                  SELECT p.pname, s.k,
                         count(DISTINCT p.id) AS n_all,
                         count(DISTINCT p.id) FILTER (WHERE (s.v)::float8 >= 3.0) AS n_hi
                  FROM periods p
                  CROSS JOIN LATERAL jsonb_each(p.metrics) AS s(k, v)
                  GROUP BY p.pname, s.k"
p=$(parity "$q_disjoint_union")
out="parity=$p"
check "P4: disjoint UNION ALL period collapse + map unnest parity" test "$p" = "0"
plan_txt=$(explain_analyze_sift "$q_disjoint_union")
out="$plan_txt"
check "P4: disjoint UNION ALL period collapse hits preagg without Distinct Row Key" bash -c 'grep -q "Sift Aggregate" <<<"$1" && grep -Eq "[1-9][0-9]* answered from stored aggregates" <<<"$1" && ! grep -q "Distinct Row Key:" <<<"$1"' _ "$plan_txt"

# --- POSITIVE 5: Element-key LEFT JOIN alongside preagg index uses SAGG_COUNT_ROWS (not suppressed) ---
q_kmap_uniq="SELECT COALESCE(kl.label, s.k) AS lbl,
                    count(DISTINCT f.id) AS n_ids
             FROM facts f
             CROSS JOIN LATERAL jsonb_each(f.metrics) AS s(k, v)
             LEFT JOIN key_labels_unique kl ON kl.k = s.k
             GROUP BY COALESCE(kl.label, s.k)"
p=$(parity "$q_kmap_uniq")
out="parity=$p"
check "P5: element-key LEFT JOIN (unique labels) + preagg parity" test "$p" = "0"
plan_txt=$(explain_sift "$q_kmap_uniq")
out="$plan_txt"
check "P5: element-key LEFT JOIN uses SAGG_COUNT_ROWS (Distinct Row Key: id)" bash -c 'grep -q "Sift Aggregate" <<<"$1" && grep -q "Distinct Row Key: id" <<<"$1"' _ "$plan_txt"

# --- POSITIVE 6: Hoisted dimension-only expressions (hashed IN SubPlan in GROUP BY & FILTER) ---
q_hoist_gb="SELECT CASE WHEN d.id IN (SELECT id FROM target_entities) THEN 'target' ELSE 'other' END AS bucket,
                   lower(d.grp) || ':' || d.code AS dtag,
                   s.k,
                   count(DISTINCT f.id) AS n_all
            FROM facts f
            JOIN dim_entities d ON d.id = f.entity_id
            CROSS JOIN LATERAL jsonb_each(f.metrics) AS s(k, v)
            GROUP BY 1, 2, 3"
p=$(parity "$q_hoist_gb")
out="parity=$p"
check "P6: hoisted dim-only hashed IN SubPlan + expr in GROUP BY parity" test "$p" = "0"
plan_txt=$(explain_sift "$q_hoist_gb")
out="$plan_txt"
check "P6: hashed IN SubPlan hoisted onto dim child plan" bash -c 'grep -q "Sift Aggregate" <<<"$1" && grep -q "hashed SubPlan 1" <<<"$1" && ! grep -q "Distinct Row Key:" <<<"$1"' _ "$plan_txt"

q_hoist_flt="SELECT s.k,
                    count(DISTINCT f.id) FILTER (WHERE d.id IN (SELECT id FROM target_entities)) AS n_target
             FROM facts f
             JOIN dim_entities d ON d.id = f.entity_id
             CROSS JOIN LATERAL jsonb_each(f.metrics) AS s(k, v)
             GROUP BY s.k"
p=$(parity "$q_hoist_flt")
out="parity=$p"
check "P7: hoisted dim-only hashed IN SubPlan in FILTER parity" test "$p" = "0"
plan_txt=$(explain_sift "$q_hoist_flt")
out="$plan_txt"
check "P7: FILTER hashed IN SubPlan hoisted onto dim child plan" bash -c 'grep -q "Sift Aggregate" <<<"$1" && grep -q "hashed SubPlan 1" <<<"$1" && ! grep -q "Distinct Row Key:" <<<"$1"' _ "$plan_txt"

q_left_nonstrict="SELECT CASE WHEN d.id IS NULL THEN 'missing' ELSE d.grp END AS lbl,
                         s.k,
                         count(DISTINCT f.id) AS n_all
                  FROM facts f
                  LEFT JOIN dim_entities d ON d.id = f.entity_id AND d.id <= 2
                  CROSS JOIN LATERAL jsonb_each(f.metrics) AS s(k, v)
                  GROUP BY 1, 2"
p=$(parity "$q_left_nonstrict")
out="parity=$p"
check "P8: LEFT JOIN non-strict dim expr not mis-hoisted parity" test "$p" = "0"

# --- NEGATIVE 1: Colliding mapped labels (MUST NOT over-count) ---
q_neg1="SELECT COALESCE(kl.label, s.k) AS lbl,
               count(DISTINCT f.id) AS n_ids
        FROM facts f
        CROSS JOIN LATERAL jsonb_each(f.metrics) AS s(k, v)
        LEFT JOIN key_labels_collide kl ON kl.k = s.k
        GROUP BY COALESCE(kl.label, s.k)"
p=$(parity "$q_neg1")
out="parity=$p"
check "N1: colliding mapped labels exact parity" test "$p" = "0"

# --- NEGATIVE 2: Duplicate lookup rows (fan-out; MUST NOT over-count) ---
q_neg2="SELECT s.k, count(DISTINCT f.id) AS n_ids
        FROM facts f
        JOIN dim_fanout df ON df.entity_id = f.entity_id
        CROSS JOIN LATERAL jsonb_each(f.metrics) AS s(k, v)
        GROUP BY s.k"
p=$(parity "$q_neg2")
out="parity=$p"
check "N2: duplicate lookup rows fan-out exact parity" test "$p" = "0"
plan_txt=$(explain_sift "$q_neg2")
out="$plan_txt"
check "N2: duplicate lookup rows keeps Distinct Row Key (no count(*) rewrite)" bash -c 'grep -q "Sift Aggregate" <<<"$1" && grep -q "Distinct Row Key: id" <<<"$1"' _ "$plan_txt"

# --- NEGATIVE 3: Nullable IDs (UNIQUE index but nullable; MUST NOT count NULLs) ---
q_neg3="SELECT s.k, count(DISTINCT f.null_id) AS n_ids
        FROM facts f
        CROSS JOIN LATERAL jsonb_each(f.metrics) AS s(k, v)
        GROUP BY s.k"
p=$(parity "$q_neg3")
out="parity=$p"
check "N3: nullable unique IDs exact parity" test "$p" = "0"

# --- NEGATIVE 4: Overlapping windows (VALUES & UNION ALL; MUST NOT over-count) ---
q_neg4="WITH periods(rng, pname) AS (
            VALUES (daterange('2025-01-01', '2025-01-25', '[)'), 'w1'),
                   (daterange('2025-01-15', '2025-02-10', '[)'), 'w2')
        )
        SELECT s.k, count(DISTINCT f.id) AS n_ids
        FROM facts f
        JOIN periods p ON f.ts <@ p.rng
        CROSS JOIN LATERAL jsonb_each(f.metrics) AS s(k, v)
        GROUP BY s.k"
p=$(parity "$q_neg4")
out="parity=$p"
check "N4: overlapping windows exact parity" test "$p" = "0"
plan_txt=$(explain_sift "$q_neg4")
out="$plan_txt"
check "N4: overlapping windows keeps Distinct Row Key (no count(*) rewrite)" bash -c 'grep -q "Sift Aggregate" <<<"$1" && grep -q "Distinct Row Key: id" <<<"$1"' _ "$plan_txt"

q_neg4_union="WITH periods AS (
                  SELECT id, entity_id, ts, metrics, 'w1'::text AS pname
                  FROM facts WHERE ts >= DATE '2025-01-01' AND ts < DATE '2025-01-25'
                  UNION ALL
                  SELECT id, entity_id, ts, metrics, 'w2'::text AS pname
                  FROM facts WHERE ts >= DATE '2025-01-15' AND ts < DATE '2025-02-10'
              )
              SELECT s.k, count(DISTINCT p.id) AS n_ids
              FROM periods p
              CROSS JOIN LATERAL jsonb_each(p.metrics) AS s(k, v)
              GROUP BY s.k"
p=$(parity "$q_neg4_union")
out="parity=$p"
check "N4b: overlapping UNION ALL windows exact parity" test "$p" = "0"

# --- NEGATIVE 5: Grouping sets omitting the map key (ROLLUP / GROUPING SETS) ---
q_neg5="SELECT d.grp, s.k, count(DISTINCT f.id) AS n_ids
        FROM facts f
        JOIN dim_entities d ON d.id = f.entity_id
        CROSS JOIN LATERAL jsonb_each(f.metrics) AS s(k, v)
        GROUP BY GROUPING SETS ((d.grp, s.k), (d.grp), ())"
p=$(parity "$q_neg5")
out="parity=$p"
check "N5: grouping sets omitting map key exact parity" test "$p" = "0"
plan_txt=$(explain_sift "$q_neg5")
out="$plan_txt"
check "N5: grouping sets omitting map key keeps Distinct Row Key" bash -c 'grep -q "Sift Aggregate" <<<"$1" && grep -q "Distinct Row Key: id" <<<"$1"' _ "$plan_txt"

# --- NEGATIVE 6: Exact entity DISTINCT (non-fact-id) ---
q_neg6="SELECT s.k, count(DISTINCT f.entity_id) AS n_entities
        FROM facts f
        CROSS JOIN LATERAL jsonb_each(f.metrics) AS s(k, v)
        GROUP BY s.k"
p=$(parity "$q_neg6")
out="parity=$p"
check "N6: exact entity DISTINCT (non-fact-id) exact parity" test "$p" = "0"

finish

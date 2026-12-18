# Shared node, dimension/facts DDL, and bidirectional EXCEPT ALL parity helpers
# for Format 2 lookup preaggregate maintenance and reverse-dependency TAP tests.

lookup_fixture_init_node() {
	local node=$1 maint_mem=${2:-64MB}
	node_init "$node" 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '${maint_mem}'"
	node_start "$node" || bail "start failed"
	sql "$node" "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"
}

lookup_fixture_schema_sql() {
	local granule_rows=${1:-16}
	cat <<SQL
SET TimeZone = 'UTC';
SET jit = off;
SET sift.test_limits = 'f2_granule_rows=${granule_rows}';

CREATE TABLE dim_entities (
	entity_id int PRIMARY KEY,
	etype text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE dim_mappings (
	id int PRIMARY KEY,
	etype text NOT NULL,
	raw_k1 text NOT NULL,
	raw_k2 text NOT NULL,
	mapped_k1 text,
	mapped_k2 text
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX dim_entities_j ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_j ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_key ON dim_mappings (etype, raw_k1, raw_k2);
SQL
}

lookup_fixture_setup() {
	local node=$1 granule_rows=${2:-16}
	{
		lookup_fixture_schema_sql "$granule_rows"
		cat
	} | node_psql "$node" >/dev/null || bail "fixture setup failed"
}

lookup_check_parity() {
	local node=$1 label=$2 diff
	diff=$(node_psql "$node" <<'SQL'
SET jit = off;
SET enable_seqscan = off;
SET sift.enable_agg = on;
CREATE TEMP TABLE _sift AS
SELECT m.mapped_k1, m.mapped_k2, count((e->>'score')::float8) AS cnt,
       round(sum((e->>'score')::float8)::numeric, 6) AS sm
FROM facts f
JOIN dim_entities de ON de.entity_id = f.entity_id
CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') e
LEFT JOIN dim_mappings m
  ON m.etype = de.etype AND m.raw_k1 = e->>'raw_k1' AND m.raw_k2 = e->>'raw_k2'
GROUP BY 1, 2;

SET sift.enable_agg = off;
SET enable_seqscan = on;
CREATE TEMP TABLE _heap AS
SELECT m.mapped_k1, m.mapped_k2, count((e->>'score')::float8) AS cnt,
       round(sum((e->>'score')::float8)::numeric, 6) AS sm
FROM facts f
JOIN dim_entities de ON de.entity_id = f.entity_id
CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') e
LEFT JOIN dim_mappings m
  ON m.etype = de.etype AND m.raw_k1 = e->>'raw_k1' AND m.raw_k2 = e->>'raw_k2'
GROUP BY 1, 2;

SELECT count(*) FROM (
  (SELECT * FROM _sift EXCEPT ALL SELECT * FROM _heap)
  UNION ALL
  (SELECT * FROM _heap EXCEPT ALL SELECT * FROM _sift)
) d;
SQL
)
	check "$label: exact EXCEPT ALL parity (diff=$diff)" test "$diff" = "0"
}

lookup_per_fact_query_sql() {
	cat <<'SQL'
WITH items AS NOT MATERIALIZED (
	SELECT f.id, f.entity_id, lm.mapped_k1 AS k1, lm.mapped_k2 AS k2, it.score
	FROM facts f
	JOIN dim_entities e ON e.entity_id = f.entity_id
	JOIN LATERAL (
		SELECT raw_k1, raw_k2, score
		FROM jsonb_to_recordset(f.doc -> 'items') AS it(raw_k1 text, raw_k2 text, pol text, score float8)
		WHERE it.score IS NOT NULL
	) it ON true
	LEFT JOIN LATERAL (
		SELECT mapped_k1, mapped_k2 FROM dim_mappings
		WHERE dim_mappings.etype = e.etype AND dim_mappings.raw_k1 = it.raw_k1 AND dim_mappings.raw_k2 = it.raw_k2
		LIMIT 1
	) lm ON true
	WHERE lm.mapped_k1 IS NOT NULL
)
SELECT a.entity_id, a.k1, a.k2, round(avg(a.score)::numeric, 6) AS avg_score, count(DISTINCT a.id) AS total_n
FROM (SELECT id, entity_id, k1, k2, avg(score) AS score FROM items GROUP BY id, entity_id, k1, k2) a
GROUP BY 1, 2, 3;
SQL
}

lookup_verify_per_fact_parity() {
	local node=$1 label=$2 diff_cnt
	diff_cnt=$({
		cat <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET sift.enable_agg = on;
CREATE TEMP TABLE got AS
SQL
		lookup_per_fact_query_sql
		cat <<'SQL'
SET sift.enable_agg = off;
CREATE TEMP TABLE exp AS
SQL
		lookup_per_fact_query_sql
		cat <<'SQL'
SELECT
	(SELECT count(*) FROM (SELECT * FROM got EXCEPT ALL SELECT * FROM exp) d1) +
	(SELECT count(*) FROM (SELECT * FROM exp EXCEPT ALL SELECT * FROM got) d2);
SQL
	} | node_psql "$node")
	check "$label: exact bidirectional EXCEPT ALL parity (diffs=${diff_cnt:-err})" test "$diff_cnt" = "0"
}

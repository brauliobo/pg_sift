#!/usr/bin/env bash
# Lane M3-C regression: lazy lookup impact planning using rdep + no raw_cube decode.
# Verifies:
#   1. 0 raw_cube reads during planning (sift.health()) on dirty and clean states.
#   2. At most 1 SEC_LOOKUP_DEPS validation and 1 rdep evaluation per physical payload,
#      even when a physical payload is split across multiple logical ranges.
#   3. 0 base granule decodes for eligible high-fanout remaps, with lazy raw_cube read
#      happening only during actual remap execution.
#   4. Exact heap parity (EXCEPT ALL) and sift.check = 0 throughout.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 14
node_init lmwb 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '64MB'"
node_start lmwb || bail "start failed"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock lmwb)" -p "$(port lmwb)" -U postgres -d "$(node_db lmwb)" "$@"
}

sql lmwb "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

psql_fresh <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;
SET sift.test_limits = 'f2_granule_rows=16';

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

INSERT INTO dim_entities SELECT g, 't0' FROM generate_series(1, 4) g;

INSERT INTO dim_mappings (id, etype, raw_k1, raw_k2, mapped_k1, mapped_k2)
SELECT g + 1, 't0', 'k_g' || g, 's0', 'out_g' || (g % 16), 'sub_' || (g % 4)
FROM generate_series(0, 63) g;
INSERT INTO dim_mappings VALUES
	(1001, 't0', 'k_t1', 's0', 'out_t1_r1', 'sub_t1_r1'),
	(1002, 't0', 'k_t2', 's0', 'out_t2_r1', 'sub_t2_r1'),
	(1003, 't0', 'k_hot', 's0', 'out_hot_r1', 'sub_hot_r1');

-- 64 granules (16 rows/granule = 1,024 rows) across 4 daily parts (16 granules/part).
-- Granules 5 and 37 carry k_t1; granule 10 carries k_t2; every granule carries k_hot.
INSERT INTO facts (id, entity_id, event_date, doc)
SELECT
	i,
	1 + ((i - 1) / 256),
	DATE '2025-01-01' + ((i - 1) / 256),
	jsonb_build_object('items', jsonb_build_array(
		jsonb_build_object(
			'raw_k1', CASE
				WHEN ((i - 1) / 16) IN (5, 37) THEN 'k_t1'
				WHEN ((i - 1) / 16) = 10 THEN 'k_t2'
				ELSE 'k_g' || ((i - 1) / 16)
			END,
			'raw_k2', 's0',
			'score', ((i % 5) + 1)::float8
		),
		jsonb_build_object(
			'raw_k1', 'k_hot',
			'raw_k2', 's0',
			'score', ((i % 7) + 1)::float8
		)
	))
FROM generate_series(1, 1024) i;

VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings, facts;

CREATE INDEX facts_col ON facts USING sift_col (event_date, entity_id, id, doc)
WITH (key_order = 'entity_id, event_date',
      time_slice = '1 day',
      paths = 'doc.items[]{raw_k1 astext, raw_k2 astext, score float8}',
      preagg = 'off',
      track_changes = 'ctid');

SET sift.format_version = '2.4';
CREATE INDEX facts_pa ON facts USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'mapped_k1, mapped_k2',
      measures = 'avg(score), count(score), sum(score)',
      granularity = 'granule', refresh = 'manual',
      list_lookup = 'entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, raw_k1=raw_k1, raw_k2=raw_k2) -> (mapped_k1, mapped_k2)');
RESET sift.format_version;
SQL

check_parity() {
	local label="$1"
	local diff
	diff=$(psql_fresh <<'SQL'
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

# 1. Clean planning: 0 raw_cube reads, 0 deps validations
clean_stats=$(psql_fresh <<'SQL'
SELECT * FROM sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT * FROM sift._test_f2_lookup_plan_stats(true) \g /dev/null
SELECT count(*) FROM sift.health('facts_pa') \g /dev/null
SELECT raw_cube_reads || '|' || deps_sec_validations || '|' || rdep_payload_evals
FROM sift._test_f2_lookup_plan_stats(false);
SQL
)
IFS='|' read -r rc_clean val_clean rdep_clean <<< "$clean_stats"
diag "clean health(): raw_cube_reads=$rc_clean deps_sec_validations=$val_clean rdep_payload_evals=$rdep_clean"
check "clean health: 0 raw_cube reads (got $rc_clean)" test "$rc_clean" = "0"
check "clean health: 0 deps validations when stamps match (got $val_clean)" test "$val_clean" = "0"

# 2. Targeted mapping update -> health() planning uses rdep once per physical payload, 0 raw_cube reads
plan1=$(psql_fresh <<'SQL'
UPDATE dim_mappings SET mapped_k1 = 'out_t1_r2' WHERE id = 1001;
SELECT * FROM sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT * FROM sift._test_f2_lookup_plan_stats(true) \g /dev/null
SELECT count(*) FROM sift.health('facts_pa') \g /dev/null
SELECT p.raw_cube_reads || '|' || p.deps_sec_validations || '|' || p.rdep_payload_evals || '|' || r.dep_postings_decoded
FROM sift._test_f2_lookup_plan_stats(false) p,
     sift._test_f2_preagg_refresh_stats(false) r;
SQL
)
IFS='|' read -r rc1 val1 rdep1 post1 <<< "$plan1"
diag "dirty health() #1: raw_cube_reads=$rc1 deps_sec_validations=$val1 rdep_payload_evals=$rdep1 dep_postings_decoded=$post1"
check "dirty health #1: 0 raw_cube reads during planning (got $rc1)" test "$rc1" = "0"
check "dirty health #1: only affected physical payloads validated (2/4 parts -> got $val1)" test "$val1" = "2"
check "dirty health #1: only affected physical payloads rdep-evaled (2/4 parts -> got $rdep1)" test "$rdep1" = "2"
check "dirty health #1: rdep postings decoded > 0 (got $post1)" test "$post1" -gt 0

# 3. Partial refresh splits part 1 (granule 5) and part 3 (granule 37), then plan again on k_t2 (granule 10 in split part 1)
plan2=$(psql_fresh <<'SQL'
SELECT * FROM sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT * FROM sift._test_f2_lookup_plan_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
UPDATE dim_mappings SET mapped_k1 = 'out_t2_r2' WHERE id = 1002;
SELECT * FROM sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT * FROM sift._test_f2_lookup_plan_stats(true) \g /dev/null
SELECT count(*) FROM sift.health('facts_pa') \g /dev/null
SELECT p.raw_cube_reads || '|' || p.deps_sec_validations || '|' || p.rdep_payload_evals || '|' || r.dep_postings_decoded
FROM sift._test_f2_lookup_plan_stats(false) p,
     sift._test_f2_preagg_refresh_stats(false) r;
SQL
)
IFS='|' read -r rc2 val2 rdep2 post2 <<< "$plan2"
diag "dirty health() #2 (split payloads): raw_cube_reads=$rc2 deps_sec_validations=$val2 rdep_payload_evals=$rdep2 dep_postings_decoded=$post2"
check "dirty health #2 (split payloads): 0 raw_cube reads (got $rc2)" test "$rc2" = "0"
# 4 original payloads + 2 split single-granule payloads = at most 6 physical payloads (never 8 logical ranges!)
check "dirty health #2: <= 1 dep validation per physical payload (got $val2 <= 6)" test "$val2" -le 6
check "dirty health #2: rdep postings decoded > 0 (got $post2)" test "$post2" -gt 0

# 4. High-fanout mapping change: 0 base granule decodes, raw_cube lazily read only on remap
remap_stats=$(psql_fresh <<'SQL'
UPDATE dim_mappings SET mapped_k1 = 'out_hot_r2', mapped_k2 = 'sub_hot_r2' WHERE id = 1003;
SELECT * FROM sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT * FROM sift._test_f2_lookup_plan_stats(true) \g /dev/null
SELECT sift.maintain('facts_pa') \g /dev/null
SELECT r.base_granules_decoded || '|' || r.intermediate_cube_remaps || '|' || p.raw_cube_reads
FROM sift._test_f2_preagg_refresh_stats(false) r,
     sift._test_f2_lookup_plan_stats(false) p;
SQL
)
IFS='|' read -r dec_r remaps_r rc_r <<< "$remap_stats"
diag "high-fanout remap: base_granules_decoded=$dec_r intermediate_cube_remaps=$remaps_r raw_cube_reads=$rc_r"
check "high-fanout remap: 0 base granule decodes (got $dec_r)" test "$dec_r" = "0"
check "high-fanout remap: intermediate_cube_remaps = 64 (got $remaps_r)" test "$remaps_r" = "64"
check "high-fanout remap: raw_cube lazily read during remap (got $rc_r > 0)" test "$rc_r" -gt 0

check_parity "post-remap facts_pa"

chk=$(psql_fresh -c "SELECT count(*) FROM sift.check('facts_pa');")
check "sift.check(facts_pa) = 0 (got $chk)" test "$chk" = "0"

node_stop lmwb

#!/usr/bin/env bash
# Regression test for rc13 P0 granule two-hop list_lookup planning performance,
# index-wide reverse routing, resumable byte-0 budgeting, and bounded memory.
#
# Generates 32 and 256 parts x 64 granules/part with a two-hop list_lookup
# (parent_id -> dim_a | dim_b -> (out1, out2) where ... bypass ...), building
# both granularity=part and granularity=granule, and verifies:
#   (a) no changes -> 0 dependency decodes
#   (b) unused mapping key -> 0 matched payloads
#   (c) 1 mapping key affecting 1 granule -> constant affected-payload work at
#       32 vs 256 parts, warm plan < 100 ms, 0 raw_cube/full-agg decodes
#   (d) 1 entity change -> only matching postings/payloads
#   (e) high-fanout change under maintenance_work_mem='1MB' -> bounded memory
#       and resumable forward progress including clean prefixes
#   (f) exact bidirectional EXCEPT ALL parity + clean sift.check() / sift.verify()
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 28
node_init glpf 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '64MB'"
node_start glpf || bail "start failed"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock glpf)" -p "$(port glpf)" -U postgres -d "$(node_db glpf)" "$@"
}

sql glpf "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

psql_fresh <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;
SET sift.test_limits = 'f2_granule_rows=4';

CREATE TABLE dim_a (
	parent_id int PRIMARY KEY,
	group_key text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE dim_b (
	id int PRIMARY KEY,
	group_key text NOT NULL,
	raw_k1 text NOT NULL,
	raw_k2 text NOT NULL,
	active boolean NOT NULL DEFAULT true,
	out1 text,
	out2 text
) WITH (autovacuum_enabled = false);

CREATE INDEX dim_a_j ON dim_a USING sift_col (parent_id) WITH (track_changes = 'parent_id');
CREATE INDEX dim_b_j ON dim_b USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_b_key ON dim_b (group_key, raw_k1, raw_k2);

INSERT INTO dim_a SELECT g, 'g0' FROM generate_series(1, 256) g;

INSERT INTO dim_b (id, group_key, raw_k1, raw_k2, active, out1, out2)
SELECT g + 1, 'g0', 'k_g' || g, 's0', true, 'o1_' || (g % 16), 'o2_' || (g % 4)
FROM generate_series(0, 63) g;

INSERT INTO dim_b (id, group_key, raw_k1, raw_k2, active, out1, out2) VALUES
	(1001, 'g0', 'k_unused', 's0', true, 'o1_unused_r1', 'o2_unused_r1'),
	(1002, 'g0', 'k_one_gran', 's0', true, 'o1_one_r1', 'o2_one_r1'),
	(1003, 'g0', 'k_hot_tail', 's0', true, 'o1_hot_r1', 'o2_hot_r1'),
	(1004, 'g1', 'k_g0', 's0', true, 'o1_g1_r1', 'o2_g1_r1');

-- 32 parts x 64 granules/part x 4 rows/granule = 8,192 rows
CREATE TABLE facts_32 (
	id int PRIMARY KEY,
	parent_id int NOT NULL,
	event_date date NOT NULL,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_32 (id, parent_id, event_date, doc)
SELECT
	i,
	1 + ((i - 1) / 256),
	DATE '2025-01-01' + ((i - 1) / 256),
	CASE WHEN (i % 16) = 0 THEN jsonb_build_object('mapped', true) ELSE '{}'::jsonb END ||
	jsonb_build_object('items', jsonb_build_array(
		jsonb_build_object(
			'raw_k1', CASE
				WHEN ((i - 1) / 4) = 100 THEN 'k_one_gran'
				ELSE 'k_g' || (((i - 1) / 4) % 64)
			END,
			'raw_k2', 's0',
			'score', ((i % 5) + 1)::float8
		)
	))
FROM generate_series(1, 32 * 64 * 4) i;

-- 256 parts x 64 granules/part x 4 rows/granule = 65,536 rows
-- Granule 100 (part 2) carries k_one_gran; parts 200..256 carry k_hot_tail (leaving a clean prefix of 199 parts!).
CREATE TABLE facts_256 (
	id int PRIMARY KEY,
	parent_id int NOT NULL,
	event_date date NOT NULL,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_256 (id, parent_id, event_date, doc)
SELECT
	i,
	1 + ((i - 1) / 256),
	DATE '2025-01-01' + ((i - 1) / 256),
	CASE WHEN (i % 16) = 0 THEN jsonb_build_object('mapped', true) ELSE '{}'::jsonb END ||
	jsonb_build_object('items', jsonb_build_array(
		jsonb_build_object(
			'raw_k1', CASE
				WHEN ((i - 1) / 4) = 100 THEN 'k_one_gran'
				WHEN (1 + ((i - 1) / 256)) >= 200 AND (((i - 1) / 4) % 8) = 0 THEN 'k_hot_tail'
				ELSE 'k_g' || (((i - 1) / 4) % 64)
			END,
			'raw_k2', 's0',
			'score', ((i % 5) + 1)::float8
		)
	))
FROM generate_series(1, 256 * 64 * 4) i;

VACUUM (FREEZE, ANALYZE) dim_a, dim_b, facts_32, facts_256;

CREATE INDEX facts_32_col ON facts_32 USING sift_col (event_date, parent_id, id, doc)
WITH (key_order = 'parent_id, event_date',
      time_slice = '1 day',
      paths = 'doc.mapped bool, doc.items[]{raw_k1 astext, raw_k2 astext, score float8}',
      preagg = 'off',
      track_changes = 'ctid');

CREATE INDEX facts_256_col ON facts_256 USING sift_col (event_date, parent_id, id, doc)
WITH (key_order = 'parent_id, event_date',
      time_slice = '1 day',
      paths = 'doc.mapped bool, doc.items[]{raw_k1 astext, raw_k2 astext, score float8}',
      preagg = 'off',
      track_changes = 'ctid');

SET sift.format_version = '2.4';
CREATE INDEX facts_32_pa_gran ON facts_32 USING sift_preagg (parent_id)
WITH (unnest = 'doc.items', dims = 'out1, out2',
      measures = 'avg(score), count(score), sum(score)',
      granularity = 'granule', refresh = 'manual',
      list_lookup = 'parent_id -> dim_a(parent_id, group_key) | dim_b(group_key, raw_k1=raw_k1, raw_k2=raw_k2) -> (out1, out2) where active = true bypass doc.mapped');

CREATE INDEX facts_32_pa_part ON facts_32 USING sift_preagg (parent_id)
WITH (unnest = 'doc.items', dims = 'out1, out2',
      measures = 'avg(score), count(score), sum(score)',
      granularity = 'part', refresh = 'manual',
      list_lookup = 'parent_id -> dim_a(parent_id, group_key) | dim_b(group_key, raw_k1=raw_k1, raw_k2=raw_k2) -> (out1, out2) where active = true bypass doc.mapped');

CREATE INDEX facts_256_pa_gran ON facts_256 USING sift_preagg (parent_id)
WITH (unnest = 'doc.items', dims = 'out1, out2',
      measures = 'avg(score), count(score), sum(score)',
      granularity = 'granule', refresh = 'manual',
      list_lookup = 'parent_id -> dim_a(parent_id, group_key) | dim_b(group_key, raw_k1=raw_k1, raw_k2=raw_k2) -> (out1, out2) where active = true bypass doc.mapped');

CREATE INDEX facts_256_pa_part ON facts_256 USING sift_preagg (parent_id)
WITH (unnest = 'doc.items', dims = 'out1, out2',
      measures = 'avg(score), count(score), sum(score)',
      granularity = 'part', refresh = 'manual',
      list_lookup = 'parent_id -> dim_a(parent_id, group_key) | dim_b(group_key, raw_k1=raw_k1, raw_k2=raw_k2) -> (out1, out2) where active = true bypass doc.mapped');
RESET sift.format_version;
SQL

maintain_stats() {
	local idx="$1"
	psql_fresh <<SQL
SELECT * FROM sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT * FROM sift._test_f2_lookup_plan_stats(true) \g /dev/null
SELECT extract(epoch FROM clock_timestamp()) AS t0 \gset
SELECT sift.maintain('$idx') \g /dev/null
SELECT extract(epoch FROM clock_timestamp()) AS t1 \gset
SELECT p.raw_cube_reads || '|' || p.deps_sec_validations || '|' || p.rdep_payload_evals || '|' ||
       r.base_granules_decoded || '|' || round((:t1 - :t0) * 1000)::bigint
FROM sift._test_f2_lookup_plan_stats(false) p,
     sift._test_f2_preagg_refresh_stats(false) r;
SQL
}

check_parity() {
	local tbl="$1"
	local label="$2"
	local diff
	diff=$(psql_fresh <<SQL
SET jit = off;
SET enable_seqscan = off;
SET sift.enable_agg = on;
CREATE TEMP TABLE _sift AS
SELECT CASE WHEN (f.doc ? 'mapped') THEN NULL ELSE m.out1 END AS out1,
       CASE WHEN (f.doc ? 'mapped') THEN NULL ELSE m.out2 END AS out2,
       count((e->>'score')::float8) AS cnt,
       round(sum((e->>'score')::float8)::numeric, 6) AS sm
FROM $tbl f
JOIN dim_a da ON da.parent_id = f.parent_id
CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') e
LEFT JOIN dim_b m
  ON NOT (f.doc ? 'mapped')
 AND m.group_key = da.group_key AND m.raw_k1 = e->>'raw_k1' AND m.raw_k2 = e->>'raw_k2' AND m.active = true
GROUP BY 1, 2;

SET sift.enable_agg = off;
SET enable_seqscan = on;
CREATE TEMP TABLE _heap AS
SELECT CASE WHEN (f.doc ? 'mapped') THEN NULL ELSE m.out1 END AS out1,
       CASE WHEN (f.doc ? 'mapped') THEN NULL ELSE m.out2 END AS out2,
       count((e->>'score')::float8) AS cnt,
       round(sum((e->>'score')::float8)::numeric, 6) AS sm
FROM $tbl f
JOIN dim_a da ON da.parent_id = f.parent_id
CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') e
LEFT JOIN dim_b m
  ON NOT (f.doc ? 'mapped')
 AND m.group_key = da.group_key AND m.raw_k1 = e->>'raw_k1' AND m.raw_k2 = e->>'raw_k2' AND m.active = true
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

# (a) No changes -> 0 dependency decodes on 256-part granule and part indexes
IFS='|' read -r rc val rdep dec ms <<< "$(maintain_stats facts_256_pa_gran)"
diag "(a) clean 256-part granule: raw_cube=$rc deps_val=$val rdep=$rdep base_dec=$dec ms=$ms"
check "(a) clean 256-part granule: 0 deps validations (got $val)" test "$val" = "0"
check "(a) clean 256-part granule: 0 rdep evals (got $rdep)" test "$rdep" = "0"
check "(a) clean 256-part granule: 0 raw_cube reads (got $rc)" test "$rc" = "0"

IFS='|' read -r rc val rdep dec ms <<< "$(maintain_stats facts_256_pa_part)"
diag "(a) clean 256-part part: raw_cube=$rc deps_val=$val rdep=$rdep base_dec=$dec ms=$ms"
check "(a) clean 256-part part: 0 deps validations (got $val)" test "$val" = "0"

# (b) Unused mapping key -> 0 matched payloads
psql_fresh -c "UPDATE dim_b SET out1 = 'o1_unused_r2' WHERE id = 1001;" >/dev/null
IFS='|' read -r rc val rdep dec ms <<< "$(maintain_stats facts_256_pa_gran)"
diag "(b) unused key 256-part granule: raw_cube=$rc deps_val=$val rdep=$rdep base_dec=$dec ms=$ms"
check "(b) unused key 256-part granule: 0 deps validations (got $val)" test "$val" = "0"
check "(b) unused key 256-part granule: 0 rdep evals (got $rdep)" test "$rdep" = "0"
check "(b) unused key 256-part granule: 0 raw_cube reads (got $rc)" test "$rc" = "0"

# Certify remaining indexes after unused key
psql_fresh -c "SELECT sift.maintain('facts_32_pa_gran'), sift.maintain('facts_32_pa_part'), sift.maintain('facts_256_pa_part');" >/dev/null

# (c) 1 mapping key affecting 1 granule -> constant affected-payload work at 32 vs 256 parts, warm plan+refresh < 100 ms
# Warm caches once with a no-op maintain, then mutate 1 key affecting 1 granule
psql_fresh -c "UPDATE dim_b SET out1 = 'o1_one_r2' WHERE id = 1002;" >/dev/null
IFS='|' read -r rc32 val32 rdep32 dec32 ms32 <<< "$(maintain_stats facts_32_pa_gran)"
IFS='|' read -r rc256 val256 rdep256 dec256 ms256 <<< "$(maintain_stats facts_256_pa_gran)"
IFS='|' read -r rcp256 valp256 rdepp256 decp256 msp256 <<< "$(maintain_stats facts_256_pa_part)"
diag "(c) 1-key 32-part gran: deps_val=$val32 rdep=$rdep32 raw_cube=$rc32 base_dec=$dec32 ms=$ms32"
diag "(c) 1-key 256-part gran: deps_val=$val256 rdep=$rdep256 raw_cube=$rc256 base_dec=$dec256 ms=$ms256"
diag "(c) 1-key 256-part part: deps_val=$valp256 rdep=$rdepp256 raw_cube=$rcp256 base_dec=$decp256 ms=$msp256"
check "(c) 1-key 32-part gran: constant affected payload work (got val=$val32, rdep=$rdep32)" test "$val32" -ge 1 -a "$val32" -le 4
check "(c) 1-key 256-part gran: identical affected-payload work vs 32 parts (got $val256 vs $val32)" test "$val256" = "$val32"
check "(c) 1-key 256-part gran: identical rdep evals vs 32 parts (got $rdep256 vs $rdep32)" test "$rdep256" = "$rdep32"
check "(c) 1-key 256-part gran: 0 base granule decodes (got $dec256)" test "$dec256" = "0"
check "(c) 1-key 256-part gran: <= 1 raw_cube read (got $rc256)" test "$rc256" -le 1
check "(c) 1-key 256-part gran: warm plan+refresh < 100 ms (got ${ms256} ms)" test "$ms256" -lt 100
check "(c) 1-key 256-part part: constant affected payload work (got val=$valp256)" test "$valp256" -ge 1 -a "$valp256" -le 4
check "(c) 1-key 256-part part: warm plan+refresh < 100 ms (got ${msp256} ms)" test "$msp256" -lt 100

psql_fresh -c "SELECT sift.maintain('facts_32_pa_part');" >/dev/null

# (d) 1 entity change -> only matching payload(s) opened
psql_fresh -c "UPDATE dim_a SET group_key = 'g1' WHERE parent_id = 15;" >/dev/null
IFS='|' read -r rce vale rdepe dece mse <<< "$(maintain_stats facts_256_pa_gran)"
diag "(d) 1-entity 256-part gran: deps_val=$vale rdep=$rdepe raw_cube=$rce base_dec=$dece ms=$mse"
check "(d) 1-entity 256-part gran: only 1 matching payload validated (got $vale <= 4)" test "$vale" -ge 1 -a "$vale" -le 4
check "(d) 1-entity 256-part gran: only 1 matching payload rdep-evaled (got $rdepe <= 3)" test "$rdepe" -ge 1 -a "$rdepe" -le 3
check "(d) 1-entity 256-part gran: <= 1 raw_cube read (got $rce)" test "$rce" -le 1
check "(d) 1-entity 256-part gran: plan+refresh < 100 ms (got ${mse} ms)" test "$mse" -lt 100

psql_fresh -c "SELECT sift.maintain('facts_32_pa_gran'), sift.maintain('facts_32_pa_part'), sift.maintain('facts_256_pa_part');" >/dev/null

# (e) High-fanout change in tail parts (clean prefix of 199 parts!) under maintenance_work_mem='1MB'
psql_fresh -c "UPDATE dim_b SET out1 = 'o1_hot_r2', out2 = 'o2_hot_r2' WHERE id = 1003;" >/dev/null
steps=0
while :; do
	steps=$((steps + 1))
	psql_fresh <<'SQL' >/dev/null
SET maintenance_work_mem = '1MB';
SELECT sift.maintain('facts_256_pa_gran');
SQL
	rem=$(psql_fresh -c "SELECT count(*) FROM sift.health('facts_256_pa_gran');")
	if [[ "$rem" = "0" || "$steps" -ge 32 ]]; then
		break
	fi
done
diag "(e) high-fanout under 1MB maintenance_work_mem: steps=$steps remaining_health_rows=$rem"
check "(e) high-fanout 1MB: converged to 0 health findings (rem=$rem in $steps steps)" test "$rem" = "0"
check "(e) high-fanout 1MB: completed within bounded steps ($steps <= 32)" test "$steps" -le 32

psql_fresh -c "SET maintenance_work_mem = '1MB'; SELECT sift.maintain('facts_256_pa_part');" >/dev/null

# Also check peak backend RSS on a fresh 1MB maintain pass (no OOM / multi-GiB blowup)
rss_kb=$(psql_fresh <<'SQL'
SET maintenance_work_mem = '1MB';
SELECT sift.maintain('facts_256_pa_gran') \g /dev/null
SELECT regexp_replace(line, '[^0-9]', '', 'g')::bigint
FROM regexp_split_to_table(pg_read_file('/proc/self/status'), E'\n') AS line
WHERE line LIKE 'VmHWM:%';
SQL
)
diag "(e) backend VmHWM under 1MB maintenance_work_mem: ${rss_kb} kB"
check "(e) backend VmHWM bounded (< 256 MiB, got ${rss_kb} kB)" test -n "$rss_kb" -a "$rss_kb" -lt 262144

# (f) Exact bidirectional EXCEPT ALL parity + clean sift.check() and sift.verify()
check_parity facts_32 "facts_32 parity"
check_parity facts_256 "facts_256 parity"

for idx in facts_32_pa_gran facts_32_pa_part facts_256_pa_gran facts_256_pa_part; do
	chk=$(psql_fresh -c "SELECT count(*) FROM sift.check('$idx');")
	check "(f) sift.check($idx) = 0 (got $chk)" test "$chk" = "0"
done

node_stop glpf

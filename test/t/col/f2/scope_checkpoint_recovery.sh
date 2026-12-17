#!/usr/bin/env bash
# First-class checkpoint reconciliation, compaction handoff, and no-op detection
# for sift_scope when pair journals are replaced, trimmed, or missing:
#   - 8 partitions x 512-row granules, 4 dims, 2 scalar measures + map cuts [6.0, 8.0]
#   - Replaced / trimmed / missing journals with:
#       (a) no changes + no-op 2nd pass
#       (b) direct, group, and bridge edits (0 unrelated control-partition decodes)
#       (c) simultaneous base compaction (pure metadata-only handoff & composed handoff)
#       (d) empty transitions (non-empty -> empty -> non-empty)
#   - Asserts full_builds = 0, 0 control-partition decodes, metadata-only reuse,
#     no-op 2nd pass, sift.check('facts_scope', true) = 0, and exact EXCEPT ALL parity.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP needs Format 2 and pg_sift_test'
	exit 0
fi

plan 38

node_init sck 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0
maintenance_work_mem = '64MB'"
node_start sck || bail "start failed"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock sck)" -p "$(port sck)" -U postgres -d "$(node_db sck)" "$@"
}

sql sck "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# Seed deterministic 8-partition fixture (512-row granules, 4 dims, 2 scalar measures,
# map cuts [6.0, 8.0], two-hop pairs: direct | group via bridge).
# Partition 1 (members 1..80) starts with members 1..40 so later non-overlapping
# batches (41..50, 51..60, 61..70) produce pure granule-order compactions.
psql_fresh <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '64MB';
SET sift.test_limits = 'f2_granule_rows=512';

CREATE TABLE org_members (
	org_id int NOT NULL,
	member_id int NOT NULL,
	PRIMARY KEY (org_id, member_id)
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX org_members_two ON org_members (org_id, member_id);

-- 640 members across 8 partitions (80 members/partition), 2 orgs per partition (16 orgs total).
INSERT INTO org_members
SELECT ((m - 1) / 40) + 1, m
FROM generate_series(1, 640) m;

CREATE TABLE tenant_grants (
	id int PRIMARY KEY,
	tenant_id int NOT NULL,
	member_id int,
	org_id int
) WITH (autovacuum_enabled = false);
CREATE INDEX tenant_grants_direct ON tenant_grants (member_id, tenant_id)
	WHERE member_id IS NOT NULL;
CREATE INDEX tenant_grants_org ON tenant_grants (org_id, tenant_id)
	WHERE org_id IS NOT NULL;

-- 8 tenants: tenant t covers partition t via orgs (2t-1, 2t) plus 2 direct member grants in partition t.
INSERT INTO tenant_grants (id, tenant_id, member_id, org_id)
SELECT g, ((g - 1) / 2) + 1, NULL, g
FROM generate_series(1, 16) g;

INSERT INTO tenant_grants (id, tenant_id, member_id, org_id)
SELECT 100 + t * 2 + k, t, (t - 1) * 80 + k + 1, NULL
FROM generate_series(1, 8) t, generate_series(0, 1) k;

CREATE VIEW live_pairs AS
SELECT member_id, tenant_id FROM tenant_grants WHERE member_id IS NOT NULL
UNION
SELECT om.member_id, tg.tenant_id
FROM tenant_grants tg
JOIN org_members om ON om.org_id = tg.org_id
WHERE tg.org_id IS NOT NULL;

CREATE TABLE facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_day date NOT NULL,
	d1 int NOT NULL,
	d2 int NOT NULL,
	d3 int NOT NULL,
	d4 text NOT NULL,
	m1 int NOT NULL,
	m2 float8 NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_base ON facts
	USING sift_col (id, member_id, event_day, d1, d2, d3, d4, m1, m2, metrics)
	WITH (key_order = 'member_id, event_day', preagg = 'off',
		  paths = 'metrics.* float8', track_changes = 'ctid');

-- Split into 8 equal member_id ranges: [1..80], [81..160], ..., [561..640].
SELECT sift._test_f2_split_many('facts_base', 1, NULL, 7, 80);

-- Partition 1: 1,024 rows on members 1..40 (2 granules of 512 rows).
INSERT INTO facts
SELECT
	i,
	1 + ((i - 1) % 40),
	date '2025-01-01' + ((i - 1) / 40),
	i % 4,
	(i / 4) % 3,
	(i / 12) % 5,
	'c' || (i % 4),
	10 + ((i * 17) % 200),
	round((1.25 + ((i * 13) % 70) * 0.1)::numeric, 2)::float8,
	jsonb_build_object(
		'overall', round((4.5 + (i % 6))::numeric, 1),
		'clean', round((5.0 + ((i * 3) % 6))::numeric, 1)
	)
FROM generate_series(1, 1024) i;

-- Partitions 2..8: 14,336 rows on members 81..640 (2,048 rows = 4 granules per partition).
INSERT INTO facts
SELECT
	2048 + i,
	81 + ((i - 1) % 560),
	date '2025-01-01' + ((i - 1) / 560),
	i % 4,
	(i / 4) % 3,
	(i / 12) % 5,
	'c' || (i % 4),
	10 + ((i * 17) % 200),
	round((1.25 + ((i * 13) % 70) * 0.1)::numeric, 2)::float8,
	jsonb_build_object(
		'overall', round((4.5 + (i % 6))::numeric, 1),
		'clean', round((5.0 + ((i * 3) % 6))::numeric, 1)
	)
FROM generate_series(1, 14336) i;

SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;

ANALYZE facts, org_members, tenant_grants;

CREATE INDEX facts_scope ON facts USING sift_scope (member_id, event_day)
	WITH (base = 'facts_base',
		  pairs = 'tenant_grants(member_id, tenant_id) using tenant_grants_direct | tenant_grants(org_id, tenant_id) using tenant_grants_org via org_members(org_id, member_id) using org_members_two',
		  dims = 'd1, d2, d3, d4',
		  measures = 'm1, m2, metrics.*: [6.0, 8.0]',
		  refresh = 'manual');
SQL

check "fixture: 8 base partitions created" \
	test "$(sql sck "SELECT count(*) FROM sift._test_f2_partitions('facts_base')")" = "8"

# Record the 6 control partition IDs (partitions 3..8, covering members 161..640).
CTRL_PARTS=$(sql sck "SELECT string_agg(part_id::text, ',') FROM (SELECT part_id FROM sift._test_f2_partitions('facts_base') ORDER BY key_lo NULLS FIRST OFFSET 2) t")
check "fixture: 6 control partitions identified ($CTRL_PARTS)" \
	test "$(tr ',' '\n' <<<"$CTRL_PARTS" | wc -l)" = "6"

# Discover the auto-created pair journal indexes for facts_scope.
J_DIRECT=$(sql sck "SELECT indexname FROM pg_indexes WHERE tablename = 'tenant_grants' AND indexname LIKE '%member_id%sift_journal'")
J_ORG=$(sql sck "SELECT indexname FROM pg_indexes WHERE tablename = 'tenant_grants' AND indexname LIKE '%org_id%sift_journal'")
J_BRIDGE=$(sql sck "SELECT indexname FROM pg_indexes WHERE tablename = 'org_members' AND indexname LIKE '%sift_journal'")
diag "journals: direct=$J_DIRECT org=$J_ORG bridge=$J_BRIDGE"
check "fixture: auto pair journals resolved" \
	test -n "$J_DIRECT" -a -n "$J_ORG" -a -n "$J_BRIDGE"

# Run one maintain cycle and return: full_builds|metadata_swaps|total_decoded|ctrl_decoded|ver_before|ver_after
run_maintain() {
	psql_fresh -v ctrl="$CTRL_PARTS" <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=512';
SELECT manifest_version AS v0 FROM sift._test_f2_meta('facts_scope') \gset
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \gset
SELECT * FROM sift.maintain('facts_scope') \g /dev/null
SELECT manifest_version AS v1 FROM sift._test_f2_meta('facts_scope') \gset
WITH st AS (SELECT * FROM sift._test_f2_scope_refresh_stats(false)),
dec AS (
	SELECT k::bigint AS pid, v::bigint AS rows
	FROM st, jsonb_each_text(COALESCE(st.decoded_rows_by_partition, '{}'::jsonb)) AS e(k, v)
)
SELECT format('%s|%s|%s|%s|%s|%s',
	st.full_builds,
	st.metadata_swaps,
	COALESCE((SELECT sum(rows) FROM dec), 0),
	COALESCE((SELECT sum(rows) FROM dec WHERE pid = ANY(string_to_array(:'ctrl', ',')::bigint[])), 0),
	:'v0',
	:'v1')
FROM st;
SQL
}

verify_parity() {
	local label=$1 diff_cnt chk_cnt
	diff_cnt=$(psql_fresh <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_workers_per_gather = 0;

SET sift.agg_force = on;
SET sift.enable_agg = on;
CREATE TEMP TABLE got_agg AS
SELECT p.tenant_id, f.d1, f.d2, f.d4,
	count(*) AS c,
	sum(f.m1) AS s1,
	round(sum(f.m2)::numeric, 4) AS s2,
	count(*) FILTER (WHERE (f.metrics->>'overall')::float8 < 6.0) AS lo_cut,
	count(*) FILTER (WHERE (f.metrics->>'overall')::float8 >= 6.0 AND (f.metrics->>'overall')::float8 < 8.0) AS mid_cut,
	count(*) FILTER (WHERE (f.metrics->>'overall')::float8 >= 8.0) AS hi_cut,
	round(sum((f.metrics->>'clean')::float8)::numeric, 4) AS clean_sum
FROM facts f
JOIN live_pairs p USING (member_id)
GROUP BY p.tenant_id, f.d1, f.d2, f.d4;

SET sift.agg_force = off;
SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
CREATE TEMP TABLE exp_agg AS
SELECT p.tenant_id, f.d1, f.d2, f.d4,
	count(*) AS c,
	sum(f.m1) AS s1,
	round(sum(f.m2)::numeric, 4) AS s2,
	count(*) FILTER (WHERE (f.metrics->>'overall')::float8 < 6.0) AS lo_cut,
	count(*) FILTER (WHERE (f.metrics->>'overall')::float8 >= 6.0 AND (f.metrics->>'overall')::float8 < 8.0) AS mid_cut,
	count(*) FILTER (WHERE (f.metrics->>'overall')::float8 >= 8.0) AS hi_cut,
	round(sum((f.metrics->>'clean')::float8)::numeric, 4) AS clean_sum
FROM facts f
JOIN live_pairs p USING (member_id)
GROUP BY p.tenant_id, f.d1, f.d2, f.d4;

SELECT
	(SELECT count(*) FROM (SELECT * FROM got_agg EXCEPT ALL SELECT * FROM exp_agg) a) +
	(SELECT count(*) FROM (SELECT * FROM exp_agg EXCEPT ALL SELECT * FROM got_agg) b);
SQL
	)
	chk_cnt=$(sql sck "SELECT count(*) FROM sift.check('facts_scope', true)")
	check "$label: exact EXCEPT ALL parity and sift.check=0 (diffs=${diff_cnt:-err}, check=${chk_cnt:-err})" \
		test "$diff_cnt" = "0" -a "$chk_cnt" = "0"
}

seed_nonoverlap_part1() {
	local id_base=$1 mem_lo=$2
	psql_fresh -v id_base="$id_base" -v mem_lo="$mem_lo" <<'SQL' >/dev/null || bail "seed part1 ($mem_lo) failed"
SET sift.test_limits = 'f2_granule_rows=512';
INSERT INTO facts
SELECT :id_base + i, :mem_lo + ((i - 1) % 4), date '2025-04-01' + ((i - 1) / 4),
	i % 4, (i / 4) % 3, (i / 12) % 5, 'c' || (i % 4),
	10 + ((i * 17) % 200),
	round((1.25 + ((i * 13) % 70) * 0.1)::numeric, 2)::float8,
	jsonb_build_object(
		'overall', round((4.5 + (i % 6))::numeric, 1),
		'clean', round((5.0 + ((i * 3) % 6))::numeric, 1)
	)
FROM generate_series(1, 512) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;
SELECT * FROM sift.maintain('facts_scope') \g /dev/null
SQL
}

compact_part1_bridged() {
	local level_filter=${1:-""}
	psql_fresh <<SQL >/dev/null || bail "compact part1 failed"
SET sift.test_limits = 'f2_granule_rows=512';
WITH p1 AS (SELECT part_id, key_lo FROM sift._test_f2_partitions('facts_base') ORDER BY key_lo NULLS FIRST LIMIT 1),
gens AS (SELECT p1.part_id, p1.key_lo, array_agg(p.part_gen ORDER BY p.part_gen)::bigint[] AS ids
	FROM p1, sift._test_f2_parts('facts_base', p1.part_id, p1.key_lo) p
	${level_filter}
	GROUP BY p1.part_id, p1.key_lo)
SELECT sift._test_f2_scope_compact_bridged('facts_base', gens.part_id, gens.key_lo, gens.ids)
FROM gens;
SQL
}

field() { cut -d'|' -f"$1" <<<"$2"; }

verify_parity "baseline"

# ============================================================================
# 1. Trimmed journal (overflow one journal slot via autocommit churn) + pure compaction
# ============================================================================
seed_nonoverlap_part1 22000 41

# Trim the direct pair journal past the summary's stored stamp, leaving pairs net-unchanged.
sql sck "SELECT sift._test_log_chan('$J_DIRECT', 0)" "SELECT sift._test_log_chan('$J_DIRECT', 3)" >/dev/null || bail "journal trim failed"

plan_before_trim=$(sql sck "SET sift.agg_force = on" \
	"EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF) SELECT d1, count(*), sum(m1) FROM facts WHERE member_id IN (SELECT member_id FROM live_pairs WHERE tenant_id = 3) GROUP BY d1")
check "trimmed journal: pre-maintain read detects trimmed journal" \
	test "$(grep -c 'Summary Coverage: Current' <<<"$plan_before_trim")" = "0"

# Simultaneously pure-compact partition 1 with 0 net pair edits -> metadata-only handoff + restamp!
compact_part1_bridged

r1=$(run_maintain)
diag "trimmed/compact pass1: $r1"
check "trimmed journal + pure compaction: full_builds=0" \
	test "$(field 1 "$r1")" = "0"
check "trimmed journal + pure compaction: metadata-only handoff (swaps>=1, 0 decoded)" \
	test "$(field 2 "$r1")" -ge 1 -a "$(field 3 "$r1")" = "0"

plan_trimmed=$(sql sck "SET sift.agg_force = on" \
	"EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF) SELECT d1, count(*), sum(m1) FROM facts WHERE member_id IN (SELECT member_id FROM live_pairs WHERE tenant_id = 3) GROUP BY d1")
check "trimmed journal: restamped summary immediately serves Stored summary (Current)" \
	test "$(grep -c 'Scope Source: Stored summary' <<<"$plan_trimmed")" -ge 1 -a "$(grep -c 'Summary Coverage: Current' <<<"$plan_trimmed")" -ge 1

r2=$(run_maintain)
r3=$(run_maintain)
diag "trimmed/compact pass2: $r2 pass3: $r3"
check "trimmed journal + pure compaction 2nd/3rd pass: pure no-op" \
	test "$(field 1 "$r2")" = "0" -a "$(field 2 "$r2")" = "0" -a "$(field 3 "$r2")" = "0" \
		-a "$(field 1 "$r3")" = "0" -a "$(field 3 "$r3")" = "0" -a "$(field 5 "$r3")" = "$(field 6 "$r3")"
verify_parity "trimmed/compact"

# ============================================================================
# 2. Replaced journals (REINDEX direct + bridge journals) + no changes + no-op 2nd pass
# ============================================================================
sql sck "REINDEX INDEX $J_DIRECT" "REINDEX INDEX $J_BRIDGE" >/dev/null || bail "replace journal failed"

plan_before_rep=$(sql sck "SET sift.agg_force = on" \
	"EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF) SELECT d1, count(*), sum(m1) FROM facts WHERE member_id IN (SELECT member_id FROM live_pairs WHERE tenant_id = 3) GROUP BY d1")
check "replaced journal: pre-maintain read detects replaced journal" \
	test "$(grep -c 'Summary Coverage: Current' <<<"$plan_before_rep")" = "0"

r1=$(run_maintain)
diag "replaced/noop pass1: $r1"
plan_after_rep=$(sql sck "SET sift.agg_force = on" \
	"EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF) SELECT d1, count(*), sum(m1) FROM facts WHERE member_id IN (SELECT member_id FROM live_pairs WHERE tenant_id = 3) GROUP BY d1")
check "replaced journal + no changes: full_builds=0, 0 decoded, restamped to Current" \
	test "$(field 1 "$r1")" = "0" -a "$(field 3 "$r1")" = "0" -a "$(field 5 "$r1")" != "$(field 6 "$r1")" \
		-a "$(grep -c 'Scope Source: Stored summary' <<<"$plan_after_rep")" -ge 1 \
		-a "$(grep -c 'Summary Coverage: Current' <<<"$plan_after_rep")" -ge 1

r2=$(run_maintain)
diag "replaced/noop pass2: $r2"
check "replaced journal + no changes 2nd pass: pure no-op" \
	test "$(field 1 "$r2")" = "0" -a "$(field 3 "$r2")" = "0" -a "$(field 5 "$r2")" = "$(field 6 "$r2")"
verify_parity "replaced/noop"

# ============================================================================
# 3. Missing journal + (a) no changes + no-op 2nd pass
# ============================================================================
sql sck "DELETE FROM pg_depend WHERE objid = 'facts_scope'::regclass AND refobjid = '$J_DIRECT'::regclass" \
	"DROP INDEX $J_DIRECT" >/dev/null || bail "drop journal failed"

r1=$(run_maintain)
diag "missing/noop pass1: $r1"
check "missing journal + no changes: full_builds=0, 0 decoded, version unchanged" \
	test "$(field 1 "$r1")" = "0" -a "$(field 3 "$r1")" = "0" -a "$(field 5 "$r1")" = "$(field 6 "$r1")"

r2=$(run_maintain)
diag "missing/noop pass2: $r2"
check "missing journal + no changes 2nd pass: pure no-op" \
	test "$(field 1 "$r2")" = "0" -a "$(field 3 "$r2")" = "0" -a "$(field 5 "$r2")" = "$(field 6 "$r2")"
verify_parity "missing/noop"

# ============================================================================
# 4. Missing journal + (b) direct, group, and bridge edits (partitions 1-2 only)
# ============================================================================
psql_fresh <<'SQL' >/dev/null || bail "missing edits failed"
-- Direct edit (partition 1 member 5 -> tenant 2)
INSERT INTO tenant_grants (id, tenant_id, member_id, org_id) VALUES (501, 2, 5, NULL);
DELETE FROM tenant_grants WHERE id = 102;
-- Group edit (partition 1 org 2 -> move from tenant 1 to tenant 2)
UPDATE tenant_grants SET tenant_id = 2 WHERE id = 2;
-- Bridge edit (partition 2 member 85 -> move from org 3 to org 1)
UPDATE org_members SET org_id = 1 WHERE org_id = 3 AND member_id = 85;
SQL

r1=$(run_maintain)
diag "missing/edits pass1: $r1"
check "missing journal + direct/group/bridge edits: full_builds=0" \
	test "$(field 1 "$r1")" = "0"
check "missing journal + direct/group/bridge edits: 0 control-partition decodes" \
	test "$(field 4 "$r1")" = "0"
check "missing journal + direct/group/bridge edits: version advanced" \
	test "$(field 5 "$r1")" != "$(field 6 "$r1")"

r2=$(run_maintain)
r3=$(run_maintain)
diag "missing/edits pass2: $r2 pass3: $r3"
check "missing journal + edits 2nd/3rd pass: pure no-op" \
	test "$(field 1 "$r2")" = "0" -a "$(field 2 "$r2")" = "0" -a "$(field 3 "$r2")" = "0" \
		-a "$(field 1 "$r3")" = "0" -a "$(field 3 "$r3")" = "0" -a "$(field 5 "$r3")" = "$(field 6 "$r3")"
verify_parity "missing/edits"

# ============================================================================
# 5. Missing journal + (c) simultaneous base compaction
#    5a: pure compaction -> metadata-only handoff (0 decoded rows)
#    5b: compaction + pair edit -> composed handoff (0 control-partition decodes)
# ============================================================================
seed_nonoverlap_part1 20000 51
seed_nonoverlap_part1 20600 55
compact_part1_bridged "WHERE p.level = 0"

r1=$(run_maintain)
diag "missing/pure-compact pass1: $r1"
check "missing journal + pure compaction: full_builds=0" \
	test "$(field 1 "$r1")" = "0"
check "missing journal + pure compaction: metadata-only handoff (swaps>=1, total_decoded=0)" \
	test "$(field 2 "$r1")" -ge 1 -a "$(field 3 "$r1")" = "0"

r2=$(run_maintain)
r3=$(run_maintain)
diag "missing/pure-compact pass2: $r2 pass3: $r3"
check "missing journal + pure compaction 2nd/3rd pass: pure no-op" \
	test "$(field 1 "$r2")" = "0" -a "$(field 2 "$r2")" = "0" -a "$(field 3 "$r2")" = "0" \
		-a "$(field 1 "$r3")" = "0" -a "$(field 3 "$r3")" = "0" -a "$(field 5 "$r3")" = "$(field 6 "$r3")"
verify_parity "missing/pure-compact"

# 5b: Simultaneous pure compaction on partition 1 + bridge edit in partition 2.
seed_nonoverlap_part1 21000 61
seed_nonoverlap_part1 21600 65
compact_part1_bridged "WHERE p.level = 0"
sql sck "UPDATE org_members SET org_id = 1 WHERE org_id = 3 AND member_id = 90" >/dev/null || bail "bridge edit 5b failed"

r1=$(run_maintain)
diag "missing/compact+edit pass1: $r1"
check "missing journal + compaction+edit: full_builds=0" \
	test "$(field 1 "$r1")" = "0"
check "missing journal + compaction+edit: composed handoff (swaps>=1, 0 control decodes)" \
	test "$(field 2 "$r1")" -ge 1 -a "$(field 4 "$r1")" = "0"

r2=$(run_maintain)
r3=$(run_maintain)
diag "missing/compact+edit pass2: $r2 pass3: $r3"
check "missing journal + compaction+edit 2nd/3rd pass: pure no-op" \
	test "$(field 1 "$r2")" = "0" -a "$(field 2 "$r2")" = "0" -a "$(field 3 "$r2")" = "0" \
		-a "$(field 1 "$r3")" = "0" -a "$(field 3 "$r3")" = "0" -a "$(field 5 "$r3")" = "$(field 6 "$r3")"
verify_parity "missing/compact+edit"

# ============================================================================
# 6. Missing journals + (d) empty transitions (non-empty -> empty -> non-empty)
# ============================================================================
sql sck "DELETE FROM pg_depend WHERE objid = 'facts_scope'::regclass AND refobjid = '$J_ORG'::regclass" \
	"DROP INDEX $J_ORG" >/dev/null || bail "drop org journal failed"
sql sck "DELETE FROM tenant_grants" >/dev/null || bail "empty grants failed"

r1=$(run_maintain)
diag "empty transition pass1: $r1"
check "empty transition (non-empty -> empty): full_builds=0" \
	test "$(field 1 "$r1")" = "0"
check "empty transition (non-empty -> empty): version advanced" \
	test "$(field 5 "$r1")" != "$(field 6 "$r1")"

r2=$(run_maintain)
diag "empty transition pass2: $r2"
check "empty transition 2nd pass: pure no-op" \
	test "$(field 1 "$r2")" = "0" -a "$(field 3 "$r2")" = "0" -a "$(field 5 "$r2")" = "$(field 6 "$r2")"
verify_parity "empty"

# Transition back: empty -> non-empty (only partitions 1-2 populated -> 0 control decodes!).
psql_fresh <<'SQL' >/dev/null || bail "repopulate grants failed"
INSERT INTO tenant_grants (id, tenant_id, member_id, org_id) VALUES
	(1, 1, NULL, 1),
	(2, 2, NULL, 3),
	(101, 1, 1, NULL);
SQL

r1=$(run_maintain)
diag "empty -> non-empty pass1: $r1"
check "empty -> non-empty transition: full_builds=0" \
	test "$(field 1 "$r1")" = "0"
check "empty -> non-empty transition: 0 control-partition decodes" \
	test "$(field 4 "$r1")" = "0"

r2=$(run_maintain)
diag "empty -> non-empty pass2: $r2"
check "empty -> non-empty 2nd pass: pure no-op" \
	test "$(field 1 "$r2")" = "0" -a "$(field 3 "$r2")" = "0" -a "$(field 5 "$r2")" = "$(field 6 "$r2")"
verify_parity "repopulated"

finish

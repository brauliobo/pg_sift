#!/usr/bin/env bash
# tap: pooled
# SOTA Pillar 2 Lane rc9-plan-lattice: Unified cube-lattice optimizer & serialized physical cube identity.
# Verifies optimal choice across unequal cube cardinalities/bytes/freshness, order-independence under
# reverse creation and cube-declaration order, and exact EXCEPT ALL parity against PostgreSQL.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 14

node_init rc9_lat 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
jit = off"
node_start rc9_lat || bail "start failed"

sql rc9_lat "CREATE EXTENSION pg_sift" \
	"CREATE TABLE facts (
		id      int4 NOT NULL,
		grp_id  int4 NOT NULL,
		hi_card int4 NOT NULL,
		mid_card int4 NOT NULL,
		lo_card int4 NOT NULL,
		status  int4 NOT NULL,
		m1      int4 NOT NULL,
		m2      int4 NOT NULL,
		m3      int4 NOT NULL,
		m4      int4 NOT NULL
	) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts
	 SELECT g,
	        (g % 5) + 1,
	        g % 512,
	        g % 64,
	        (g % 3) + 1,
	        (g % 4) + 1,
	        (g * 3) % 100,
	        (g * 5) % 100,
	        (g * 7) % 100,
	        (g * 11) % 100
	 FROM generate_series(1, 16384) g" \
	"CREATE INDEX facts_col ON facts
	 USING sift_col (id, grp_id, hi_card, mid_card, lo_card, status, m1, m2, m3, m4)
	 WITH (key_order = 'id', preagg = 'off')" \
	"VACUUM (FREEZE, ANALYZE) facts" \
	"CREATE FUNCTION check_parity(q text) RETURNS text LANGUAGE plpgsql AS \$\$
	 DECLARE d int;
	 BEGIN
	   EXECUTE 'SET LOCAL sift.enable_agg = on';
	   EXECUTE 'SET LOCAL enable_seqscan = off';
	   EXECUTE 'CREATE TEMP TABLE _s ON COMMIT DROP AS ' || q;
	   EXECUTE 'SET LOCAL sift.enable_agg = off';
	   EXECUTE 'SET LOCAL enable_seqscan = on';
	   EXECUTE 'CREATE TEMP TABLE _p ON COMMIT DROP AS ' || q;
	   SELECT count(*) INTO d FROM (
	     (SELECT * FROM _s EXCEPT ALL SELECT * FROM _p)
	     UNION ALL
	     (SELECT * FROM _p EXCEPT ALL SELECT * FROM _s)
	   ) x;
	   RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
	 END \$\$" \
	"CREATE FUNCTION chosen_index(q text) RETURNS text LANGUAGE plpgsql AS \$\$
	 DECLARE j jsonb;
	 BEGIN
	   EXECUTE 'SET LOCAL sift.enable_agg = on';
	   EXECUTE 'SET LOCAL enable_seqscan = off';
	   EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
	   RETURN coalesce(
	     (SELECT v #>> '{}' FROM jsonb_path_query(j, '\$.**.\"Derived Index\"') v LIMIT 1),
	     'NONE'
	   );
	 END \$\$" >/dev/null || bail "setup failed"

Q_GRP="SELECT grp_id, count(*), sum(m1) FROM facts GROUP BY grp_id ORDER BY grp_id"

# --- 1. Unequal cardinality & width: forward creation order (wide first, lean second) ---
sql rc9_lat \
	"CREATE INDEX pa_wide ON facts USING sift_preagg (grp_id, hi_card) INCLUDE (m1, m2, m3, m4)
	 WITH (measures = 'count(*), sum(m1), sum(m2), sum(m3), sum(m4)', granularity = 'granule', base = 'facts_col')" \
	"CREATE INDEX pa_lean ON facts USING sift_preagg (grp_id, lo_card) INCLUDE (m1)
	 WITH (measures = 'count(*), sum(m1)', granularity = 'granule', base = 'facts_col')" >/dev/null || bail "case 1 setup failed"

c1_idx=$(sql rc9_lat "SELECT chosen_index(\$\$${Q_GRP}\$\$)")
c1_par=$(sql rc9_lat "SELECT check_parity(\$\$${Q_GRP}\$\$)")
check "unequal cardinality forward order picks pa_lean (got $c1_idx)" test "$c1_idx" = "pa_lean"
check "unequal cardinality forward order EXCEPT ALL parity ($c1_par)" test "$c1_par" = "OK"

# --- 2. Unequal cardinality & width: reverse creation order (lean first, wide second) ---
sql rc9_lat "DROP INDEX pa_wide, pa_lean" \
	"CREATE INDEX pa_lean ON facts USING sift_preagg (grp_id, lo_card) INCLUDE (m1)
	 WITH (measures = 'count(*), sum(m1)', granularity = 'granule', base = 'facts_col')" \
	"CREATE INDEX pa_wide ON facts USING sift_preagg (grp_id, hi_card) INCLUDE (m1, m2, m3, m4)
	 WITH (measures = 'count(*), sum(m1), sum(m2), sum(m3), sum(m4)', granularity = 'granule', base = 'facts_col')" >/dev/null || bail "case 2 setup failed"

c2_idx=$(sql rc9_lat "SELECT chosen_index(\$\$${Q_GRP}\$\$)")
c2_par=$(sql rc9_lat "SELECT check_parity(\$\$${Q_GRP}\$\$)")
check "unequal cardinality reverse order picks pa_lean (got $c2_idx)" test "$c2_idx" = "pa_lean"
check "unequal cardinality reverse order EXCEPT ALL parity ($c2_par)" test "$c2_par" = "OK"

sql rc9_lat "DROP INDEX pa_wide, pa_lean" >/dev/null

# --- 3. Multi-cube grouping_sets per-cube stats vs single-cube medium (forward order) ---
# pa_multi has huge (grp_id, hi_card) cube + tiny (grp_id, lo_card) cube.
# Persisted per-cube stats must see the tiny cube (~15 groups) beats pa_med (~320 groups)
# instead of dividing total_bytes equally across cubes.
sql rc9_lat \
	"CREATE INDEX pa_med ON facts USING sift_preagg (grp_id, mid_card) INCLUDE (m1)
	 WITH (measures = 'count(*), sum(m1)', granularity = 'part', base = 'facts_col')" \
	"CREATE INDEX pa_multi ON facts USING sift_preagg (grp_id, hi_card, lo_card) INCLUDE (m1)
	 WITH (measures = 'count(*), sum(m1)', granularity = 'part', base = 'facts_col',
	       grouping_sets = '(grp_id, hi_card), (grp_id, lo_card)')" >/dev/null || bail "case 3 setup failed"

c3_idx=$(sql rc9_lat "SELECT chosen_index(\$\$${Q_GRP}\$\$)")
c3_par=$(sql rc9_lat "SELECT check_parity(\$\$${Q_GRP}\$\$)")
check "multi-cube per-cube stats picks pa_multi over pa_med (got $c3_idx)" test "$c3_idx" = "pa_multi"
check "multi-cube forward order EXCEPT ALL parity ($c3_par)" test "$c3_par" = "OK"

# --- 4. Multi-cube reverse creation & reverse grouping_sets order ---
sql rc9_lat "DROP INDEX pa_med, pa_multi" \
	"CREATE INDEX pa_multi ON facts USING sift_preagg (grp_id, hi_card, lo_card) INCLUDE (m1)
	 WITH (measures = 'count(*), sum(m1)', granularity = 'part', base = 'facts_col',
	       grouping_sets = '(grp_id, lo_card), (grp_id, hi_card)')" \
	"CREATE INDEX pa_med ON facts USING sift_preagg (grp_id, mid_card) INCLUDE (m1)
	 WITH (measures = 'count(*), sum(m1)', granularity = 'part', base = 'facts_col')" >/dev/null || bail "case 4 setup failed"

c4_idx=$(sql rc9_lat "SELECT chosen_index(\$\$${Q_GRP}\$\$)")
c4_par=$(sql rc9_lat "SELECT check_parity(\$\$${Q_GRP}\$\$)")
check "multi-cube reverse order picks pa_multi over pa_med (got $c4_idx)" test "$c4_idx" = "pa_multi"
check "multi-cube reverse order EXCEPT ALL parity ($c4_par)" test "$c4_par" = "OK"

# Verify query needing hi_card still picks pa_multi and returns exact parity
Q_HI="SELECT grp_id, hi_card, count(*), sum(m1) FROM facts WHERE hi_card < 10 GROUP BY grp_id, hi_card ORDER BY grp_id, hi_card"
c4_hi_par=$(sql rc9_lat "SELECT check_parity(\$\$${Q_HI}\$\$)")
check "multi-cube hi_card query EXCEPT ALL parity ($c4_hi_par)" test "$c4_hi_par" = "OK"

sql rc9_lat "DROP INDEX pa_med, pa_multi" >/dev/null

# --- 5. Freshness: stale vs fresh competing indexes (forward order: stale created first) ---
sql rc9_lat \
	"CREATE INDEX pa_stale ON facts USING sift_preagg (grp_id, lo_card) INCLUDE (m1)
	 WITH (measures = 'count(*), sum(m1)', granularity = 'part', refresh = 'manual', base = 'facts_col')" \
	"CREATE INDEX pa_fresh ON facts USING sift_preagg (grp_id, lo_card) INCLUDE (m1)
	 WITH (measures = 'count(*), sum(m1)', granularity = 'part', refresh = 'manual', base = 'facts_col')" \
	"INSERT INTO facts
	 SELECT g, (g % 5) + 1, g % 512, g % 64, (g % 3) + 1, (g % 4) + 1,
	        (g * 3) % 100, (g * 5) % 100, (g * 7) % 100, (g * 11) % 100
	 FROM generate_series(16385, 20480) g" \
	"VACUUM (FREEZE, ANALYZE) facts" \
	"SELECT sift.maintain('facts_col')" \
	"SELECT sift.maintain('pa_fresh')" >/dev/null || bail "case 5 setup failed"

c5_idx=$(sql rc9_lat "SELECT chosen_index(\$\$${Q_GRP}\$\$)")
c5_par=$(sql rc9_lat "SELECT check_parity(\$\$${Q_GRP}\$\$)")
check "freshness forward order picks pa_fresh over pa_stale (got $c5_idx)" test "$c5_idx" = "pa_fresh"
check "freshness forward order EXCEPT ALL parity ($c5_par)" test "$c5_par" = "OK"

# --- 6. Freshness: reverse creation order (fresh created first, stale created second) ---
sql rc9_lat "DROP INDEX pa_stale, pa_fresh" \
	"CREATE INDEX pa_fresh ON facts USING sift_preagg (grp_id, lo_card) INCLUDE (m1)
	 WITH (measures = 'count(*), sum(m1)', granularity = 'part', refresh = 'manual', base = 'facts_col')" \
	"CREATE INDEX pa_stale ON facts USING sift_preagg (grp_id, lo_card) INCLUDE (m1)
	 WITH (measures = 'count(*), sum(m1)', granularity = 'part', refresh = 'manual', base = 'facts_col')" \
	"INSERT INTO facts
	 SELECT g, (g % 5) + 1, g % 512, g % 64, (g % 3) + 1, (g % 4) + 1,
	        (g * 3) % 100, (g * 5) % 100, (g * 7) % 100, (g * 11) % 100
	 FROM generate_series(20481, 24576) g" \
	"VACUUM (FREEZE, ANALYZE) facts" \
	"SELECT sift.maintain('facts_col')" \
	"SELECT sift.maintain('pa_fresh')" >/dev/null || bail "case 6 setup failed"

c6_idx=$(sql rc9_lat "SELECT chosen_index(\$\$${Q_GRP}\$\$)")
c6_par=$(sql rc9_lat "SELECT check_parity(\$\$${Q_GRP}\$\$)")
check "freshness reverse order picks pa_fresh over pa_stale (got $c6_idx)" test "$c6_idx" = "pa_fresh"
check "freshness reverse order EXCEPT ALL parity ($c6_par)" test "$c6_par" = "OK"

traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log rc9_lat) || true)
check "server log has no crash ($traps)" test "$traps" -eq 0

finish

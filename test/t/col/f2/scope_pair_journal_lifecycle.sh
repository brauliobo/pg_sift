#!/usr/bin/env bash
# Standalone sift_scope pair-journal lifecycle across CREATE INDEX, ordinary REINDEX,
# and REINDEX CONCURRENTLY of direct and bridge journals (single-hop and two-hop):
# journals keep Format 1 with fresh non-NULL lineage, valid 'ok' stamp, and recovered
# tag columns; checkpoint-diff reconciles without full rebuild; subsequent direct,
# group, and bridge edits are detected with exact heap parity.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 28
node_init spjl 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off"
node_start spjl || bail "start failed"

sql spjl "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE direct_pairs (member int NOT NULL, tenant int NOT NULL, PRIMARY KEY (member, tenant))" \
	"INSERT INTO direct_pairs SELECT m, 1 + (m % 4) FROM generate_series(1, 64) m" \
	"CREATE TABLE facts1 (id int PRIMARY KEY, member int, day date, val int)" \
	"INSERT INTO facts1 SELECT i, 1 + (i % 64), date '2026-01-01' + (i % 30), i % 10 FROM generate_series(1, 3200) i" \
	"CREATE INDEX facts1_base ON facts1 USING sift_col (id, member, day, val)" \
	"VACUUM (FREEZE, ANALYZE) facts1, direct_pairs" \
	"CREATE INDEX facts1_scope ON facts1 USING sift_scope (member, day)
		WITH (pairs = 'direct_pairs(member, tenant)', base = 'facts1_base', measures = 'val')" \
	"CREATE TABLE bridge (grp int NOT NULL, member int NOT NULL, PRIMARY KEY (grp, member))" \
	"INSERT INTO bridge SELECT 1 + (m % 8), m FROM generate_series(1, 64) m" \
	"CREATE TABLE links (id int PRIMARY KEY, k int NOT NULL, member int, grp int)" \
	"CREATE UNIQUE INDEX links_direct ON links (member, k)" \
	"CREATE UNIQUE INDEX links_group ON links (grp, k)" \
	"INSERT INTO links SELECT g, 1 + ((g - 1) % 4), NULL, g FROM generate_series(1, 8) g" \
	"INSERT INTO links SELECT 100 + m, 1 + (m % 4), m, NULL FROM generate_series(1, 16) m" \
	"CREATE TABLE facts2 (id int PRIMARY KEY, member int, day date, val int)" \
	"INSERT INTO facts2 SELECT i, 1 + (i % 64), date '2026-01-01' + (i % 30), i % 10 FROM generate_series(1, 3200) i" \
	"CREATE INDEX facts2_base ON facts2 USING sift_col (id, member, day, val)" \
	"VACUUM (FREEZE, ANALYZE) facts2, links, bridge" \
	"CREATE INDEX facts2_scope ON facts2 USING sift_scope (member, day)
		WITH (pairs = 'links(member, k) | links(grp, k) via bridge(grp, member)', base = 'facts2_base', measures = 'val')" \
	"CREATE VIEW pairs2 AS
		SELECT member, k FROM links WHERE member IS NOT NULL
		UNION
		SELECT b.member, l.k FROM links l JOIN bridge b ON b.grp = l.grp" \
	"CREATE FUNCTION check_query(q text, OUT same boolean, OUT src text, OUT cov text) LANGUAGE plpgsql AS \$\$
DECLARE
	p jsonb;
	a text;
	b text;
BEGIN
	SET LOCAL max_parallel_workers_per_gather = 0;
	SET LOCAL sift.agg_force = on;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	src := jsonb_path_query_first(p, '\$.**.\"Scope Source\"') #>> '{}';
	cov := jsonb_path_query_first(p, '\$.**.\"Summary Coverage\"') #>> '{}';
	EXECUTE 'SELECT row(r.*)::text FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT row(r.*)::text FROM (' || q || ') r' INTO b;
	same := a IS NOT DISTINCT FROM b;
END \$\$" >/dev/null || bail "setup failed"

jstate() {
	sql spjl "SELECT coalesce(lineage::text, 'NULL') || '|' || stamp || '|' ||
		(SELECT format_major FROM sift.status('$1')) FROM sift.col_connection_state('$1')"
}

maintain_full() {
	sql spjl "SELECT sift._test_f2_scope_build_stats(true)" \
		"SELECT sift.maintain('$1')" \
		"SELECT b.full FROM sift._test_f2_scope_build_stats(false) b" | tail -n 1
}

q1() { echo "SELECT count(*), sum(f.val) FROM facts1 f JOIN direct_pairs p USING (member) WHERE p.tenant = $1"; }
q2() { echo "SELECT count(*), sum(f.val) FROM facts2 f WHERE f.member IN (SELECT member FROM pairs2 WHERE k = $1)"; }

probe() {
	sql spjl "SELECT same || '|' || coalesce(src, '-') || '|' || coalesce(cov, '-') FROM check_query(\$q\$$1\$q\$)"
}

# ---- Single-hop standalone sift_scope ----
j1=direct_pairs_member_tenant_sift_journal
s0=$(jstate "$j1")
lin0=${s0%%|*}
check "single-hop CREATE INDEX starts Format 1 pair journal with lineage and ok stamp ($s0)" \
	test "$lin0" != "NULL" -a "${s0#*|}" = "ok|1"
p1=$(probe "$(q1 1)")
check "single-hop initial query serves Stored summary with heap parity ($p1)" \
	test "$p1" = "true|Stored summary|Current"

# Ordinary REINDEX of single-hop pair journal
sql spjl "REINDEX INDEX $j1" >/dev/null || bail "single-hop REINDEX failed"
s1=$(jstate "$j1")
lin1=${s1%%|*}
check "single-hop REINDEX keeps Format 1 journal with fresh non-NULL lineage and ok stamp ($s1)" \
	test "$lin1" != "NULL" -a "$lin1" != "$lin0" -a "${s1#*|}" = "ok|1"
check "single-hop checkpoint-diff reconciles after REINDEX without full rebuild" \
	test "$(maintain_full facts1_scope)" = "0"

# Post-REINDEX direct edit on tenant 1 only: tenant 1 sees changes, tenant 2 stays Current (tag recovered)
sql spjl "INSERT INTO direct_pairs VALUES (2, 1) ON CONFLICT DO NOTHING" >/dev/null || bail "direct edit 1 failed"
check "single-hop post-REINDEX edit detected on edited key with heap parity" \
	test "$(probe "$(q1 1)")" = "true|Stored summary|Corrected with changes"
check "single-hop post-REINDEX untouched key stays Current (tag recovered)" \
	test "$(probe "$(q1 2)")" = "true|Stored summary|Current"

# REINDEX CONCURRENTLY of single-hop pair journal (VACUUM completes F1 track_changes log)
sql spjl "REINDEX INDEX CONCURRENTLY $j1" "VACUUM direct_pairs" >/dev/null || bail "single-hop RIC failed"
s2=$(jstate "$j1")
lin2=${s2%%|*}
check "single-hop REINDEX CONCURRENTLY keeps Format 1 journal with fresh lineage and ok stamp ($s2)" \
	test "$lin2" != "NULL" -a "$lin2" != "$lin1" -a "${s2#*|}" = "ok|1"
check "single-hop checkpoint-diff reconciles after RIC without full rebuild" \
	test "$(maintain_full facts1_scope)" = "0"

# Post-RIC direct edit on tenant 2 only: tenant 2 sees changes, tenant 1 stays Current (tag recovered)
sql spjl "INSERT INTO direct_pairs VALUES (3, 2) ON CONFLICT DO NOTHING" >/dev/null || bail "direct edit 2 failed"
check "single-hop post-RIC edit detected on edited key with heap parity" \
	test "$(probe "$(q1 2)")" = "true|Stored summary|Corrected with changes"
check "single-hop post-RIC untouched key stays Current (tag recovered)" \
	test "$(probe "$(q1 1)")" = "true|Stored summary|Current"

# ---- Two-hop standalone sift_scope ----
jd=links_member_k_sift_journal
jg=links_grp_k_sift_journal
jb=bridge_member_grp_sift_journal

sd0=$(jstate "$jd"); ld0=${sd0%%|*}
sg0=$(jstate "$jg"); lg0=${sg0%%|*}
sb0=$(jstate "$jb"); lb0=${sb0%%|*}
check "two-hop CREATE INDEX starts direct journal ($sd0)" \
	test "$ld0" != "NULL" -a "${sd0#*|}" = "ok|1"
check "two-hop CREATE INDEX starts group journal ($sg0)" \
	test "$lg0" != "NULL" -a "${sg0#*|}" = "ok|1"
check "two-hop CREATE INDEX starts bridge journal ($sb0)" \
	test "$lb0" != "NULL" -a "${sb0#*|}" = "ok|1"
check "two-hop initial query serves Stored summary with heap parity" \
	test "$(probe "$(q2 1)")" = "true|Stored summary|Current"

# Ordinary REINDEX of direct and bridge journals
sql spjl "REINDEX INDEX $jd" "REINDEX INDEX $jb" >/dev/null || bail "two-hop REINDEX failed"
sd1=$(jstate "$jd"); ld1=${sd1%%|*}
sb1=$(jstate "$jb"); lb1=${sb1%%|*}
check "two-hop REINDEX keeps direct journal Format 1 with fresh lineage and ok stamp ($sd1)" \
	test "$ld1" != "NULL" -a "$ld1" != "$ld0" -a "${sd1#*|}" = "ok|1"
check "two-hop REINDEX keeps bridge journal Format 1 with fresh lineage and ok stamp ($sb1)" \
	test "$lb1" != "NULL" -a "$lb1" != "$lb0" -a "${sb1#*|}" = "ok|1"
check "two-hop checkpoint-diff reconciles after REINDEX without full rebuild" \
	test "$(maintain_full facts2_scope)" = "0"

# Bridge edit on group 1 (belongs only to key 1): key 1 sees changes, key 2 stays Current (bridge tag recovered)
sql spjl "INSERT INTO bridge VALUES (1, 18) ON CONFLICT DO NOTHING" >/dev/null || bail "bridge edit 1 failed"
check "two-hop post-REINDEX bridge edit detected on key 1 with heap parity" \
	test "$(probe "$(q2 1)")" = "true|Stored summary|Corrected with changes"
check "two-hop post-REINDEX untouched key 2 stays Current (bridge tag recovered)" \
	test "$(probe "$(q2 2)")" = "true|Stored summary|Current"

# Direct and group edits after ordinary REINDEX (member 20 is in grp 5 -> k=1, not k=2)
sql spjl "INSERT INTO links VALUES (200, 2, 20, NULL)" \
	"INSERT INTO links VALUES (201, 3, NULL, 2)" >/dev/null || bail "direct/group edit 1 failed"
check "two-hop post-REINDEX direct edit detected on key 2 with heap parity" \
	test "$(probe "$(q2 2)")" = "true|Stored summary|Corrected with changes"
check "two-hop post-REINDEX group edit detected on key 3 with heap parity" \
	test "$(probe "$(q2 3)")" = "true|Stored summary|Corrected with changes"

# REINDEX CONCURRENTLY of direct and bridge journals (VACUUM completes F1 track_changes log)
sql spjl "REINDEX INDEX CONCURRENTLY $jd" "REINDEX INDEX CONCURRENTLY $jb" "VACUUM links, bridge" >/dev/null || bail "two-hop RIC failed"
sd2=$(jstate "$jd"); ld2=${sd2%%|*}
sb2=$(jstate "$jb"); lb2=${sb2%%|*}
check "two-hop RIC keeps direct journal Format 1 with fresh lineage and ok stamp ($sd2)" \
	test "$ld2" != "NULL" -a "$ld2" != "$ld1" -a "${sd2#*|}" = "ok|1"
check "two-hop RIC keeps bridge journal Format 1 with fresh lineage and ok stamp ($sb2)" \
	test "$lb2" != "NULL" -a "$lb2" != "$lb1" -a "${sb2#*|}" = "ok|1"
check "two-hop checkpoint-diff reconciles after RIC without full rebuild" \
	test "$(maintain_full facts2_scope)" = "0"

# Bridge edit on group 2 (belongs to key 2 and 3, NOT key 4): key 2 sees changes, key 4 stays Current (bridge tag recovered)
sql spjl "INSERT INTO bridge VALUES (2, 19) ON CONFLICT DO NOTHING" >/dev/null || bail "bridge edit 2 failed"
check "two-hop post-RIC bridge edit detected on key 2 with heap parity" \
	test "$(probe "$(q2 2)")" = "true|Stored summary|Corrected with changes"
check "two-hop post-RIC untouched key 4 stays Current (bridge tag recovered)" \
	test "$(probe "$(q2 4)")" = "true|Stored summary|Current"

# Direct and group edits after REINDEX CONCURRENTLY + sift.check
sql spjl "INSERT INTO links VALUES (202, 4, 22, NULL)" \
	"INSERT INTO links VALUES (203, 1, NULL, 4)" >/dev/null || bail "direct/group edit 2 failed"
check "two-hop post-RIC direct and group edits maintain exact heap parity" \
	test "$(probe "$(q2 4)")" = "true|Stored summary|Corrected with changes" -a "$(probe "$(q2 1)")" = "true|Stored summary|Corrected with changes"
check "both standalone scopes pass sift.check" \
	test "$(sql spjl "SELECT (SELECT count(*) FROM sift.check('facts1_scope', true)) + (SELECT count(*) FROM sift.check('facts2_scope', true))")" = "0"

finish

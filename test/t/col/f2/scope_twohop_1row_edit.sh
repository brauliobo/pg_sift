#!/usr/bin/env bash
# A scope of two paths whose via relation has only its (group, member) btree, read after one-row edits: a read of the members of a key probes that btree index only on the vacuumed
# via relation and, outside SERIALIZABLE, keeps the members of each group for the next statement of the snapshot; keys past work_mem stop the probe, and the read says so.
# A clean read is current and probes no member of the key. A backend that has read a key reads it again after an edit of the via relation or of the links with the changes (Summary Coverage: Corrected with changes), asking the journals and
# the btrees for the edited members only, and keeps the pairs of the key it reads when hundreds of members of other keys changed, also when it had to load every pair. Every read answers as the join does.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 18

n=f2_twohop_edit
node_init "$n" 6 "autovacuum = off
sift.async_maintenance = off"
node_start "$n" || bail "start failed"
sql "$n" "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "SET sift.test_create_format1 = off" \
	"CREATE TABLE members (g int NOT NULL, m int NOT NULL, PRIMARY KEY (g, m)) WITH (autovacuum_enabled = false)" \
	"CREATE TABLE links (id int PRIMARY KEY, k int NOT NULL, m int, g int) WITH (autovacuum_enabled = false)" \
	"CREATE UNIQUE INDEX links_direct ON links (m, k)" "CREATE UNIQUE INDEX links_group ON links (g, k)" "CREATE INDEX links_key ON links (k) INCLUDE (m, g)" \
	"CREATE INDEX links_by_member ON links USING sift_col (m, k) WITH (track_changes = 'ctid')" \
	"CREATE INDEX links_by_group ON links USING sift_col (g, k) WITH (track_changes = 'ctid')" \
	"CREATE INDEX members_by_member ON members USING sift_col (m, g) WITH (track_changes = 'ctid')" \
	"INSERT INTO members SELECT 1 + m % 400, m FROM generate_series(1, 80000) m" \
	"INSERT INTO links SELECT g, 1 + (g - 1) % 20, NULL, g FROM generate_series(1, 400) g" \
	"INSERT INTO links SELECT 1000 + m, 1, m, NULL FROM generate_series(1, 5) m" \
	"CREATE TABLE facts (id int PRIMARY KEY, m int, ts timestamptz, val int) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT i, 1 + (i * 7919) % 80000, timestamptz '2026-01-01' + i * interval '1 minute', i % 10 FROM generate_series(1, 100000) i" \
	"CREATE INDEX facts_col ON facts USING sift_col (id, m, ts, val) WITH (scope = 'k: m -> links(m, k) | links(g, k) via members(g, m)')" \
	"REINDEX INDEX facts_col" "VACUUM (FREEZE, ANALYZE) facts, links, members" \
	"CREATE VIEW pairs AS SELECT m, k FROM links WHERE m IS NOT NULL UNION SELECT s.m, l.k FROM links l JOIN members s ON s.g = l.g" >/dev/null || bail "setup failed"
# blocks(rels): the blocks the transaction has fetched of the relations; read(q): q through the summary and as the join (sift.enable_agg off), its Summary Coverage, and the blocks
# the summary read fetched of the btree of the via relation, of the via relation with its journal, and of the links with their btrees and journals
sql "$n" "CREATE FUNCTION blocks(rels regclass[]) RETURNS bigint LANGUAGE sql AS \$\$ SELECT sum(pg_stat_get_xact_blocks_fetched(r))::bigint FROM unnest(rels) r \$\$" \
	"CREATE FUNCTION read(q text, OUT same boolean, OUT coverage text, OUT via_btree bigint, OUT via bigint, OUT links bigint) LANGUAGE plpgsql AS \$\$
DECLARE
	vb regclass[] := ARRAY['members_pkey'::regclass];
	v regclass[] := ARRAY(SELECT 'members'::regclass UNION ALL SELECT indexrelid::regclass FROM pg_index WHERE indrelid = 'members'::regclass);
	l regclass[] := ARRAY(SELECT 'links'::regclass UNION ALL SELECT indexrelid::regclass FROM pg_index WHERE indrelid = 'links'::regclass);
	b0 bigint := blocks(vb);
	v0 bigint := blocks(v);
	l0 bigint := blocks(l);
	p jsonb;
	a text;
	b text;
BEGIN
	SET LOCAL max_parallel_workers_per_gather = 0;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO p;
	via_btree := blocks(vb) - b0;
	via := blocks(v) - v0;
	links := blocks(l) - l0;
	coverage := jsonb_path_query_first(p, '\$.**.\"Summary Coverage\"') #>> '{}';
	EXECUTE 'SELECT string_agg(r::text, ''|'') FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT string_agg(r::text, ''|'') FROM (' || q || ') r' INTO b;
	same := a = b;
END \$\$" >/dev/null || bail "functions failed"

q1="SELECT count(*), sum(val) FROM facts f WHERE f.m IN (SELECT m FROM pairs WHERE k = 1)"
scoped="SELECT (count(*), sum(val))::text FROM facts f WHERE sift.in_scope('facts_col'::regclass, 'k', f.m, 3)"
plain="SELECT (count(*), sum(val))::text FROM facts f WHERE f.m IN (SELECT m FROM pairs WHERE k = 3)"
rq="SELECT format('%s|%s|%s|%s|%s', same, coverage, via_btree, via, links) FROM read('$q1')"
field() { cut -d'|' -f"$1" <<<"$2"; }

# the members of key 3 (20 groups of 200 members) twice in one snapshot: index only on the vacuumed via relation, then from the probe cache
out=$(sql "$n" "BEGIN ISOLATION LEVEL REPEATABLE READ" "SELECT 'a:' || ($scoped)" \
	"SELECT 'h1:' || pg_stat_get_xact_blocks_fetched('members'::regclass) || ':' || pg_stat_get_xact_blocks_fetched('members_pkey'::regclass)" \
	"SELECT 'b:' || ($scoped)" \
	"SELECT 'h2:' || pg_stat_get_xact_blocks_fetched('members'::regclass) || ':' || pg_stat_get_xact_blocks_fetched('members_pkey'::regclass)" "COMMIT" \
	"SET sift.enable_agg = off" "SELECT 'j:' || ($plain)")
h1=$(grep '^h1:' <<<"$out"); h2=$(grep '^h2:' <<<"$out")
check "the scoped read answers as the join" test "$(grep '^a:' <<<"$out" | cut -c3-)" == "$(grep '^j:' <<<"$out" | cut -c3-)" -a "$(grep '^b:' <<<"$out" | cut -c3-)" == "$(grep '^j:' <<<"$out" | cut -c3-)"
check "the groups are probed in the btree of the via relation" test "$(cut -d: -f3 <<<"$h1")" -ge 20
check "index only: no heap page of the via relation but its visibility map" test "$(cut -d: -f2 <<<"$h1")" -le 1
check "the next statement of the snapshot takes the members from the probe cache" test "$(cut -d: -f3 <<<"$h2")" -eq "$(cut -d: -f3 <<<"$h1")"
out=$(sql "$n" "SET work_mem = '64kB'" "SELECT ($scoped) = ($plain)")
check "a key within work_mem answers as the join" test "$out" == t
out=$(sql "$n" "SET work_mem = '64kB'" "SELECT (count(*), sum(val))::text FROM facts f WHERE sift.in_scope('facts_col'::regclass, 'k', f.m, ARRAY[1, 2, 3]::int8[])" 2>&1)
check "keys past work_mem stop the probe of their groups" grep -q "more than work_mem (64 kB)" <<<"$out"

# a clean read of key 1 is Current without a probe of its members; after a member moves into key 1, a backend that read it reads it again after a one-row edit of the via
# relation, then of the links: with the changes, the edited members only
clean=$(sql "$n" "$rq")
check "a clean read is current without a probe of the members of the key" test "$(field 1 "$clean")|$(field 2 "$clean")" == "t|Current" -a "$(field 3 "$clean")" -lt 20
sql "$n" "UPDATE members SET g = 21 WHERE m = 6" >/dev/null || bail "move of a member into the key failed"
warm=$(sql "$n" "$rq" "$rq")
cold=$(sed -n 1p <<<"$warm")
base=$(sed -n 2p <<<"$warm")
check "the first read after the move probes the members of the key, with the changes" test "$(field 1 "$cold")|$(field 2 "$cold")" == "t|Corrected with changes" -a "$(field 3 "$cold")" -ge 20
# warm TAG: the warm backend reads key 1, done before the next edit, which would otherwise land between the summary read and the join of read()
w=$(dir "$n")/w.out
warm() { sess_say w "SELECT '$1:' || ($rq);"; wait_for "grep -q '^$1:' '$w' 2>/dev/null" 60 || bail "the warm read $1 did not end"; }
sess_open "$n" w
warm w0
sql "$n" "UPDATE members SET g = 21 WHERE m = 7" >/dev/null || bail "edit of the via relation failed"
warm w1
sql "$n" "INSERT INTO links VALUES (2000, 1, 70001, NULL)" >/dev/null || bail "edit of the links failed"
warm w2
sess_close w
w1=$(grep '^w1:' "$w" | cut -c4-); w2=$(grep '^w2:' "$w" | cut -c4-)
for e in "via relation:$w1" "links:$w2"; do
	r=${e#*:}
	check "warm backend, edit of the ${e%%:*}: answers as the join, with the changes" test "$(field 1 "$r")|$(field 2 "$r")" == "t|Corrected with changes"
	check "warm backend, edit of the ${e%%:*}: no probe of the members of the key" test "$(field 3 "$r")" -le "$(field 3 "$base")"
	check "warm backend, edit of the ${e%%:*}: a few blocks of the via relation and the links" test "$(($(field 4 "$r") + $(field 5 "$r")))" -lt "$(($(field 4 "$cold") + $(field 5 "$cold")))"
done
out=$(sql "$n" "$rq")
check "fresh backend after the edits: answers as the join, with the changes" test "$(field 1 "$out")|$(field 2 "$out")" == "t|Corrected with changes"
# without a btree led by the key, a read loads every pair; when 400 members of key 3 move between its groups, past the edits a backend tells for every key, it keeps the pairs
# of key 1 for the next statement, which then asks for the edited members only
sql "$n" "DROP INDEX links_key" "UPDATE members SET g = 23 WHERE g = 3" "UPDATE members SET g = 63 WHERE g = 43" >/dev/null || bail "churn failed"
out=$(sql "$n" "$rq" "$rq")
first=$(sed -n 1p <<<"$out"); second=$(sed -n 2p <<<"$out")
check "after the churn: both reads answer as the join, with the changes" test "$(field 1 "$first")|$(field 2 "$first")|$(field 1 "$second")|$(field 2 "$second")" == "t|Corrected with changes|t|Corrected with changes"
check "after the churn: the first read loads the pairs" test "$(field 3 "$first")" -ge 100
check "after the churn: the second read keeps the pairs of key 1" test "$(field 3 "$second")" -le "$(field 3 "$base")"
finish

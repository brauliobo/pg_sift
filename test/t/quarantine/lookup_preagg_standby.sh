#!/usr/bin/env bash
# A list-lookup sift_preagg (two-hop lookup) damaged on the disks of the primary and of its hot standby: the standby raises the damage at every read until the primary takes the index out of
# service (core/quarantine/quarantine.h: a standby never does). Once the primary reads it, its flag reaches the standby through WAL, and a two-level unnest aggregate on the standby,
# in a new session and in one that already met the damage, plans without the index and answers as the heap does.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 10
CONF="wal_level = replica
max_wal_senders = 5
autovacuum = off
synchronous_commit = on
max_parallel_workers_per_gather = 0
sift.async_maintenance = off
sift.on_corruption = quarantine"
node_init p 70 "$CONF"
node_start p || bail "start failed"
sql p "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "SET sift.test_create_format1 = off" \
	"CREATE TABLE owners (id int PRIMARY KEY, kind text NOT NULL)" \
	"INSERT INTO owners SELECT i, 'k' || (i % 3) FROM generate_series(1, 24) i" \
	"CREATE INDEX owners_col ON owners USING sift_col (id, kind) WITH (track_changes = id)" \
	"CREATE TABLE rules (id int PRIMARY KEY, kind text NOT NULL, tag text NOT NULL, code text NOT NULL, label text)" \
	"INSERT INTO rules SELECT i, 'k' || (i % 3), 't' || ((i / 3) % 4), 'c' || ((i / 12) % 4), 'lbl' || (i % 5) FROM generate_series(0, 47) i" \
	"CREATE UNIQUE INDEX rules_key ON rules (kind, tag, code)" \
	"CREATE INDEX rules_col ON rules USING sift_col (id) WITH (track_changes = id)" \
	"CREATE TABLE items (id bigint PRIMARY KEY, owner int NOT NULL, day date NOT NULL, doc jsonb NOT NULL)" \
	"INSERT INTO items SELECT i, 1 + i % 24, date '2025-01-01' + i % 60, jsonb_build_object('lines', jsonb_build_array(
		jsonb_build_object('tag', 't' || (i % 4), 'code', 'c' || ((i + 1) % 4), 'val', (i % 10)::float8),
		jsonb_build_object('tag', 't' || ((i + 2) % 4), 'code', 'c' || ((i + 3) % 4), 'val', ((i + 4) % 10)::float8))) FROM generate_series(1, 2000) i" \
	"CREATE INDEX items_col ON items USING sift_col (id, owner, day, doc)
		WITH (key_order = 'owner, day', paths = 'doc.fixed astext, doc.lines[]{tag astext, code astext, val float8}', preagg = 'off')" \
	"CREATE INDEX items_label ON items USING sift_preagg (owner, date_trunc('month'::text, day::timestamp))
		WITH (base = items_col, unnest = 'doc.lines', dims = label, measures = 'avg(val), count(val), per_fact', granularity = part,
			list_lookup = 'owner -> owners(id, kind) | rules(kind, tag=tag, code=code) -> (label) where label IS NOT NULL bypass doc.fixed')" \
	"VACUUM (ANALYZE) owners, rules, items" >/dev/null || bail "setup failed"

Q="WITH x AS NOT MATERIALIZED (SELECT f.id, f.owner, CASE WHEN jsonb_exists(f.doc, 'fixed') THEN l.tag ELSE r.label END AS label, l.val FROM items f
	JOIN owners o ON o.id = f.owner CROSS JOIN LATERAL jsonb_to_recordset(f.doc['lines']) AS l(tag text, code text, val float8)
	LEFT JOIN LATERAL (SELECT m.label FROM rules m WHERE m.label IS NOT NULL AND m.kind = o.kind AND m.tag = l.tag AND m.code = l.code AND NOT jsonb_exists(f.doc, 'fixed') LIMIT 1) r ON true
	WHERE l.val IS NOT NULL), c AS (SELECT id, owner, label, avg(val) AS v, count(id) AS n FROM x WHERE label IS NOT NULL GROUP BY 1, 2, 3)
	SELECT label, round(avg(v)::numeric, 6), sum(n), count(DISTINCT id) FROM c GROUP BY 1 ORDER BY 1"
HEAP=$(sql p "SET sift.enable_agg = off" "SET sift.enable_scan = off" "$Q") || bail "heap answer failed"
reads_preagg() { sql "$1" "EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF) $Q" | grep -q 'Pre-Aggregated Granules\|Stored Preaggregate Arms'; }
check "the primary reads the preaggregate before any damage" reads_preagg p

# a section of the first data page of the part, with the page checksum made again, on the disk the standby is cloned from
sql p "SELECT sift._test_f2_poke_sealed('items_label', b, 226, 255, 1) FROM generate_series(1, pg_relation_size('items_label') / 8192 - 1) b
	WHERE (sift._test_page('items_label', b)).type = 34 ORDER BY b LIMIT 1" "CHECKPOINT" >/dev/null || bail "damage failed"
node_clone p s 71 "sift.on_corruption = quarantine"
node_start s || bail "standby start failed"
catchup p s || bail "standby catchup failed"

D=$(dir s)
sess_open s early
sess_say early "$Q; \\echo read_1"
wait_for "grep -q '^read_1\$' $D/early.out" 60
out=$(cat "$D/early.out")
check "the standby meets the damage before the primary does: the read fails" grep -q 'corrupted' <<<"$out"
out=$(sql s "$Q" 2>&1) || true
check "every standby read fails until the primary meets the damage" grep -q 'corrupted' <<<"$out"

out=$(sql p "$Q" 2>&1) || true
check "the primary's statement that meets the damage fails" grep -q 'corrupted\|planned again' <<<"$out"
flagged() { [[ $(sql p "SELECT persisted FROM sift.quarantine WHERE index = 'items_label'::regclass") == t ]]; }
check "the primary flags the metapage of the preaggregate" wait_for flagged 60
check "the primary answers as the heap does" test "$(sql p "$Q")" == "$HEAP"
catchup p s || bail "standby catchup failed"

no_preagg() { ! reads_preagg "$1"; }
check "a new standby session plans without the preaggregate" no_preagg s
check "a new standby session answers as the heap does" test "$(sql s "$Q")" == "$HEAP"
sess_say early "$Q; \\echo read_2"
wait_for "grep -q '^read_2\$' $D/early.out" 60
check "the standby session that met the damage answers as the heap does" test "$(sed '1,/^read_1$/d; /^read_2$/d' "$D/early.out")" == "$HEAP"
check "the standby lists the index as flagged" test "$(sql s "SELECT persisted FROM sift.quarantine WHERE index = 'items_label'::regclass")" == t
sess_close early
finish

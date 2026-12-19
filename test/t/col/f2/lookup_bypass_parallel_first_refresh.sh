#!/usr/bin/env bash
# Two list_lookup sift_preagg indexes with a filtered two-output lookup and a bypass leaf, built concurrently on a partial
# predicate (one by granule, one by part), take their first refresh after DML in parallel workers: it completes, the indexes
# stay sift.check-clean and answer like the plain aggregate.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 7
NFACTS=$(knob NFACTS 120000 60000)

node_init lbp 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_worker_processes = 16
max_parallel_workers = 8
max_parallel_maintenance_workers = 4
max_wal_size = '2GB'"
node_start lbp || bail "start failed"

LOOKUP="entity_id -> ent(id, grp) | rul(grp, tag=tag, code=code) -> (label, band) where excl = ''{}''::int[] AND label IS NOT NULL bypass doc.mapped"
sql lbp "CREATE EXTENSION pg_sift_test CASCADE" "CREATE TABLE ent (id int PRIMARY KEY, grp text NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO ent SELECT i, 'g' || (i % 300) FROM generate_series(1, 3000) i" \
	"CREATE TABLE rul (id int PRIMARY KEY, grp text NOT NULL, tag text NOT NULL, code text NOT NULL, label text, band text,
		excl int[] NOT NULL DEFAULT '{}') WITH (autovacuum_enabled = false)" \
	"INSERT INTO rul SELECT g * 1000 + t * 30 + c, 'g' || g, 't' || t, 'c' || c,
		CASE WHEN (g + t + c) % 17 = 0 THEN NULL ELSE 'la' || ((g * 7 + t * 3 + c) % 900) END, 'lb' || ((g + c) % 50),
		CASE WHEN (g + t) % 23 = 0 THEN '{1}'::int[] ELSE '{}' END
		FROM generate_series(0, 299) g, generate_series(0, 15) t, generate_series(0, 23) c" \
	"CREATE INDEX rul_key ON rul (grp, tag, code)" \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, deleted_at timestamptz, doc jsonb NOT NULL)
		WITH (autovacuum_enabled = false, parallel_workers = 4)" \
	"INSERT INTO facts SELECT i, 1 + (i * 7919) % 3000, date '2020-01-01' + (i % 1500), CASE WHEN i % 41 = 0 THEN now() END,
		jsonb_build_object('mapped', CASE WHEN i % 9 = 0 THEN 'm' END, 'items', jsonb_build_array(
			jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 24), 'flag', 'f' || (i % 3), 'val', i % 9),
			jsonb_build_object('tag', 't' || ((i + 3) % 16), 'code', 'c' || ((i + 7) % 24), 'flag', 'f' || (i % 2), 'val', i % 5)))
		FROM generate_series(1, $NFACTS) i" \
	"VACUUM (FREEZE, ANALYZE) ent, rul, facts" \
	"CREATE INDEX ent_log ON ent USING sift_col (id) WITH (track_changes = 'id')" \
	"CREATE INDEX rul_log ON rul USING sift_col (id) WITH (track_changes = 'id')" \
	"CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, deleted_at, doc)
		WITH (key_order = 'entity_id,event_date', time_slice = '3 months',
		      paths = 'doc.mapped astext, doc.items[]{tag astext, code astext, flag astext, val float8}', preagg = 'off')" >/dev/null || bail "setup failed"

for spec in "pa_g|entity_id, event_date|granule" "pa_p|entity_id, date_trunc('month', event_date::timestamp)|part"; do
	IFS='|' read -r name keys gran <<<"$spec"
	sql lbp "CREATE INDEX CONCURRENTLY $name ON facts USING sift_preagg ($keys)
		WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label, band',
		      measures = 'avg(val), count(val), buckets(val, 3.0, 6.0), per_fact', element_enum = flag,
		      list_lookup = '$LOOKUP', granularity = $gran, refresh = 'manual') WHERE deleted_at IS NULL" >/dev/null ||
		bail "build of $name failed"
done

sql lbp "CREATE FUNCTION same() RETURNS boolean LANGUAGE plpgsql AS \$\$
	DECLARE a text; b text;
	BEGIN
		SET LOCAL max_parallel_workers_per_gather = 0;
		FOR i IN 0..1 LOOP
			PERFORM set_config('sift.enable_agg', CASE i WHEN 0 THEN 'on' ELSE 'off' END, true);
			SELECT md5(json_agg(t)::text) INTO b FROM (
				SELECT o.label, o.band, count(o.val) AS n, round(avg(o.val)::numeric, 6) AS avg_v
				FROM facts f JOIN ent e ON e.id = f.entity_id
				CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(tag text, code text, flag text, val float8)
				LEFT JOIN rul r ON r.grp = e.grp AND r.tag = it.tag AND r.code = it.code AND r.excl = '{}' AND r.label IS NOT NULL
				CROSS JOIN LATERAL (SELECT CASE WHEN f.doc->>'mapped' IS NOT NULL THEN it.tag ELSE r.label END AS label,
					CASE WHEN f.doc->>'mapped' IS NOT NULL THEN it.code ELSE r.band END AS band, it.val) o
				WHERE f.deleted_at IS NULL
				GROUP BY o.label, o.band ORDER BY o.label, o.band) t;
			IF i = 0 THEN a := b; END IF;
		END LOOP;
		RETURN a IS NOT NULL AND a = b;
	END \$\$" >/dev/null || bail "same() failed"

healthy() {
	out=$(sql lbp "SET client_min_messages = warning" \
		"SELECT coalesce(string_agg(problem || ': ' || detail, '; '), 'clean') FROM (SELECT * FROM sift.check('pa_g') UNION ALL SELECT * FROM sift.check('pa_p')) c" \
		"SELECT same()" 2>&1)
	[[ $out == $'clean\nt' ]] || { diag "$out"; return 1; }
}

# settle NAME: parallel sift.maintain(NAME) with a small work budget until a step reports done (OUT: the last error)
settle() {
	local i out
	for i in $(seq 30); do
		out=$(sql lbp "SET maintenance_work_mem = '2MB'" "SET max_parallel_maintenance_workers = 4" "SELECT status FROM sift.maintain('$1')" \
			"SELECT workers_launched FROM sift._test_build_stats()" 2>&1)
		diag "$1 step $i: ${out//$'\n'/ }"
		[[ $out == done$'\n'* ]] && return
		[[ $out == *ERROR* ]] && { OUT=$out; diag "$1: $out"; return 1; }
	done
	OUT="never done"
	return 1
}

check "the built indexes answer like the plain aggregate and are sift.check-clean" healthy

sql lbp "UPDATE facts SET doc = jsonb_set(doc, '{items,0,val}', '7') WHERE id % 13 = 1" \
	"UPDATE facts SET deleted_at = now() WHERE id % 29 = 2" \
	"UPDATE facts SET doc = jsonb_set(doc, '{mapped}', '\"m\"') WHERE id % 31 = 3" \
	"INSERT INTO facts SELECT $NFACTS + i, 1 + (i * 31) % 3000, date '2023-01-01' + (i % 400), NULL,
		jsonb_build_object('items', jsonb_build_array(jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 24), 'flag', 'f1', 'val', i % 7)))
		FROM generate_series(1, $((NFACTS / 10))) i" \
	"UPDATE rul SET label = 'lz' || (id % 500) WHERE id % 37 = 5" \
	"SELECT bool_or(sift._test_f2_slab_flush('facts_col', part_id, key_lo)) FROM sift._test_f2_partitions('facts_col') WHERE has_slab" >/dev/null || bail "dml failed"

check "the first parallel refresh of the granule index completes" settle pa_g
check "the first parallel refresh of the part index completes" settle pa_p
check "after them the indexes answer like the plain aggregate and are sift.check-clean" healthy

node_stop lbp; node_start lbp || bail "restart failed"
sql lbp "UPDATE facts SET doc = jsonb_set(doc, '{items,1,val}', '2') WHERE id % 17 = 4" >/dev/null || bail "dml 2 failed"
check "a refresh after a restart completes for the granule index" settle pa_g
check "a refresh after a restart completes for the part index" settle pa_p
check "the indexes answer like the plain aggregate and are sift.check-clean at the end" healthy

finish

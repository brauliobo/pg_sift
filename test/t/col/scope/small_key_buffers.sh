#!/usr/bin/env bash
# tap: pooled
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# Keep all probe members (including the deleted row of member 201) and force multiple stored parts.
ENTITIES=$(knob SIFT_SCOPE_BUFFER_ENTITIES 150000 37500)
EVENTS=$(knob SIFT_SCOPE_BUFFER_EVENTS 250000 125000)
MEM_MB=$(knob SIFT_SCOPE_BUFFER_MEM_MB 8 4)
done_testing
node_init pg 0 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off"
node_start pg || bail "start failed"
sql pg <<SQL || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE group_entities (entity_id int NOT NULL, group_id int NOT NULL, deleted_at date);
INSERT INTO group_entities
SELECT entity_id, 1 + (entity_id - 1) / 50 FROM generate_series(1, $ENTITIES) entity_id;
INSERT INTO group_entities VALUES (125, 1, CURRENT_DATE);
INSERT INTO group_entities SELECT entity_id, 0 FROM generate_series(501, 5450) entity_id;
INSERT INTO group_entities SELECT entity_id, 0 FROM generate_series(351, 400) entity_id;
CREATE UNIQUE INDEX group_entities_active ON group_entities (group_id, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX group_entities_journal ON group_entities USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');

CREATE TABLE events (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, metric int NOT NULL, deleted_at date, attributes jsonb);
INSERT INTO events
SELECT id, 1 + (id - 1) / 500, DATE '2025-01-01' + id % 365, id % 1000,
       CASE WHEN id % 317 = 0 THEN CURRENT_DATE END, jsonb_build_object('value', id % 17)
FROM generate_series(1, $EVENTS) id;
SET maintenance_work_mem = '${MEM_MB}MB';
CREATE INDEX events_scope ON events USING sift_col (id, entity_id, event_date, metric, deleted_at, attributes)
WITH (key_order = 'entity_id, event_date', paths = 'attributes.value int',
      scope = 'group_id: entity_id -> group_entities(entity_id, group_id) using group_entities_active');
VACUUM (FREEZE, ANALYZE) group_entities, events;
DO \$\$ BEGIN
	IF (SELECT parts FROM sift._test_f2_plan_snapshot('events_scope')) < 2 THEN
		RAISE EXCEPTION 'expected multiple stored parts';
	END IF;
END \$\$;

INSERT INTO events SELECT $EVENTS + id, id, DATE '2025-01-10', id, NULL, '{}' FROM generate_series(1, 100) id;
SELECT sift.col_promote('events_scope');
INSERT INTO events VALUES ($((EVENTS + 101)), 2, DATE '2025-01-10', 1, NULL, '{}'), ($((EVENTS + 102)), 3, DATE '2025-01-10', 2, CURRENT_DATE, '{}');
DELETE FROM events WHERE id IN (1, 501, 100001);
DO \$\$ BEGIN
	IF NOT (SELECT bool_or(l0_parts > 0) AND bool_or(has_slab) FROM sift._test_f2_partitions('events_scope')) THEN
		RAISE EXCEPTION 'expected an L0 part and slab';
	END IF;
END \$\$;

CREATE FUNCTION measure(query text, OUT node text, OUT source text, OUT coverage text, OUT buffers int, OUT milliseconds numeric)
LANGUAGE plpgsql AS \$\$
DECLARE
	p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, FORMAT JSON) ' || query INTO p;
	node := p->0->'Plan'->>'Custom Plan Provider';
	source := p->0->'Plan'->>'Scope Source';
	coverage := p->0->'Plan'->>'Summary Coverage';
	buffers := (p->0->'Plan'->>'Shared Hit Blocks')::int + (p->0->'Plan'->>'Shared Read Blocks')::int;
	milliseconds := (p->0->>'Execution Time')::numeric;
END \$\$;
SQL

on="SET sift.enable_agg = on; SET sift.enable_col_scan = on; SET sift.agg_force = on; SET max_parallel_workers_per_gather = 0; SET jit = off; SET seq_page_cost = 1000; SET random_page_cost = 1000"
off="SET sift.enable_agg = off; SET sift.enable_col_scan = off; SET max_parallel_workers_per_gather = 0; SET jit = off"
from="FROM events e JOIN group_entities g USING (entity_id) WHERE g.deleted_at IS NULL AND e.deleted_at IS NULL AND g.group_id"
scan="SELECT count(*), sum(e.metric) $from"
summary="SELECT count(*) $from"
date_filter="e.event_date >= DATE '2025-01-05' AND e.event_date < DATE '2025-01-20'"
same() {
	local actual expected
	actual=$(sql pg "$on" "$1") && expected=$(sql pg "$off" "$1") && [[ $actual == "$expected" ]]
}
bounded() {
	local label=$1 query=$2 provider=$3 source=$4 max_buffers=$5 max_ms=$6 coverage=${7:-} stats
	stats=$(sql pg "$on" "SELECT * FROM measure(\$q\$$query\$q\$)") || return 1
	diag "$label | $stats"
	awk -F'|' -v provider="$provider" -v source="$source" -v buffers="$max_buffers" -v ms="$max_ms" -v coverage="$coverage" '
		$1 == provider && $2 == source && $3 == coverage && $4 != "" && $4 <= buffers && $5 != "" && $5 < ms { pass = 1 }
		END { exit !pass }
	' <<<"$stats"
}

check "empty key uses at most 20 buffers and under 50 ms" bounded empty "$scan = -1 AND e.metric > -1" "Sift Scope Scan" "Member scan" 20 50
check "small key scan stays within its buffer and time budget" bounded scan "$scan = 1 AND e.metric > -1" "Sift Scope Scan" "Member scan" 350 75
check "small key date scan stays within its buffer and time budget" bounded date "$scan = 1 AND e.metric > -1 AND $date_filter" "Sift Scope Scan" "Member scan" 300 75
check "small key summary stays within its buffer and time budget" bounded summary "$summary = 1" "Sift Scope Summary" "Stored summary" 250 75 "Corrected with changes"
check "large key with a date filter stays within its buffer and time budget" bounded large_date "$scan = 0 AND e.metric > -1 AND $date_filter" "Sift Scope Scan" "Member scan" 800 100
check "large key with a date filter matches heap" same "$scan = 0 AND e.metric > -1 AND $date_filter"
check "empty key matches heap" same "$scan = -1 AND e.metric > -1"
check "all-time scan matches heap" same "$scan = 1 AND e.metric > -1"
check "date scan matches heap" same "$scan = 1 AND e.metric > -1 AND $date_filter"
check "corrected summary matches heap" same "$summary = 1"

sql pg "INSERT INTO group_entities VALUES (125, 1, NULL)" "DELETE FROM group_entities WHERE (entity_id, group_id) = (2, 1)" >/dev/null || bail "pair edits failed"
check "edited key still uses the member scan" bounded edited_scan "$scan = 1 AND e.metric > -1" "Sift Scope Scan" "Member scan" 500 75
check "edited key still uses the corrected summary" bounded edited_summary "$summary = 1" "Sift Scope Summary" "Stored summary" 500 75 "Corrected with changes"
check "scan matches heap after pair edits" same "$scan = 1 AND e.metric > -1"
check "summary matches heap after pair edits" same "$summary = 1"

sql pg <<'SQL' || bail "alternate index setup failed"
DROP INDEX events_scope;
CREATE UNIQUE INDEX group_entities_by_entity ON group_entities (entity_id, group_id) WHERE deleted_at IS NULL;
CREATE INDEX group_entities_by_group ON group_entities (group_id);
CREATE INDEX events_scope ON events USING sift_col (id, entity_id, event_date, metric, deleted_at, attributes)
WITH (key_order = 'entity_id, event_date', scope = 'group_id: entity_id -> group_entities(entity_id, group_id) using group_entities_by_entity');
SQL
check "a key-leading index with the same predicate serves the scan" bounded alternate "$scan = 1 AND e.metric > -1" "Sift Scope Scan" "Member scan" 350 75
check "the alternate index preserves the pair predicate" same "$scan = 1 AND e.metric > -1"

sql pg <<'SQL' || bail "two-path setup failed"
DROP INDEX events_scope;
CREATE TABLE group_links (group_id int NOT NULL, linked_id int NOT NULL, PRIMARY KEY (linked_id, group_id));
CREATE TABLE linked_entities (linked_id int NOT NULL, entity_id int NOT NULL, PRIMARY KEY (linked_id, entity_id));
CREATE INDEX group_links_journal ON group_links USING sift_col (linked_id, group_id) WITH (track_changes = 'ctid');
CREATE INDEX linked_entities_journal ON linked_entities USING sift_col (entity_id, linked_id) WITH (track_changes = 'ctid');
INSERT INTO group_links VALUES (1, 1);
INSERT INTO linked_entities VALUES (1, 1), (1, 150);
CREATE VIEW scope_entities AS
	SELECT entity_id, group_id FROM group_entities WHERE deleted_at IS NULL
	UNION
	SELECT entity_id, group_id FROM linked_entities JOIN group_links USING (linked_id);
CREATE INDEX events_scope ON events USING sift_col (id, entity_id, event_date, metric, deleted_at, attributes)
WITH (key_order = 'entity_id, event_date', scope = 'group_id: entity_id -> group_entities(entity_id, group_id) using group_entities_active
      | group_links(linked_id, group_id) via linked_entities(linked_id, entity_id)');
ANALYZE group_links;
ANALYZE linked_entities;
SQL
two_path="SELECT count(*) FROM events e JOIN scope_entities g USING (entity_id) WHERE e.deleted_at IS NULL AND g.group_id = 1"
check "two-path scope uses the stored summary and matches heap" test "$(sql pg "$on" "SELECT source FROM measure(\$q\$$two_path\$q\$)")|$(sql pg "$on" "$two_path")" == "Stored summary|$(sql pg "$off" "$two_path")"
sql pg "INSERT INTO linked_entities VALUES (1, 200)" "DELETE FROM linked_entities WHERE (linked_id, entity_id) = (1, 150)" >/dev/null || bail "two-path edits failed"
check "two-path scope still uses the stored summary after pair edits" test "$(sql pg "$on" "SELECT source FROM measure(\$q\$$two_path\$q\$)")" == "Stored summary"
check "two-path scope matches heap after pair edits" same "$two_path"

sql pg <<'SQL' || bail "text key setup failed"
DROP INDEX events_scope;
CREATE TABLE named_entities (entity_id int NOT NULL, group_name text NOT NULL, deleted_at date);
INSERT INTO named_entities
SELECT entity_id, group_id::text, deleted_at FROM group_entities;
CREATE UNIQUE INDEX named_entities_active ON named_entities (group_name text_pattern_ops, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX named_entities_journal ON named_entities USING sift_col (entity_id, group_name) WITH (track_changes = 'ctid');
CREATE INDEX events_scope ON events USING sift_col (id, entity_id, event_date, metric, deleted_at, attributes)
WITH (key_order = 'entity_id, event_date', scope = 'group_name: entity_id -> named_entities(entity_id, group_name) using named_entities_active');
VACUUM (FREEZE, ANALYZE) named_entities;
SQL
text_scan="SELECT count(*), sum(e.metric) FROM events e JOIN named_entities g USING (entity_id)
WHERE g.deleted_at IS NULL AND e.deleted_at IS NULL AND e.metric > -1 AND g.group_name"
check "unknown text key uses the keyed scan" bounded text_empty "$text_scan = 'new'" "Sift Scope Scan" "Member scan" 100 50
sql pg "INSERT INTO named_entities VALUES (175, 'new', NULL)" >/dev/null || bail "text pair edit failed"
check "a text key added after the build matches heap" same "$text_scan = 'new'"

finish

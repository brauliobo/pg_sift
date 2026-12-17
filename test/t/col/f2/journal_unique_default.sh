#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
plan 10
node_init ju 0 "autovacuum = off"
node_start ju || bail "start failed"
sql ju <<'SQL' >/dev/null || bail "fixture failed"
CREATE EXTENSION pg_sift;
CREATE TABLE tenants (id int PRIMARY KEY, kind text);
CREATE TABLE dim_a (id int UNIQUE NOT NULL, kind text, raw_key text, label text);
CREATE TABLE events (id int PRIMARY KEY, tenant_id int, doc jsonb);
INSERT INTO tenants VALUES (1, 'a');
INSERT INTO dim_a VALUES (1, 'a', 'x', 'first');
INSERT INTO events SELECT i, 1, '{"items":[{"key":"x","score":1}]}' FROM generate_series(1, 128) i;
VACUUM (FREEZE, ANALYZE) tenants, dim_a, events;
CREATE INDEX tenants_col ON tenants USING sift_col (id);
CREATE INDEX dim_a_col ON dim_a USING sift_col (kind, id);
CREATE INDEX dim_a_key ON dim_a (kind, raw_key);
CREATE INDEX events_col ON events USING sift_col (id, tenant_id, doc)
  WITH (paths = 'doc.items[]{key astext, score float8}', preagg = 'off');
CREATE TABLE dim_b (id int UNIQUE NOT NULL);
CREATE INDEX dim_b_col ON dim_b USING sift_col (id);
CREATE TABLE edits (dim_b_id int REFERENCES dim_b(id));
SQL

lookup() {
	sql ju <<'SQL'
CREATE INDEX events_pa ON events USING sift_preagg (tenant_id)
  WITH (unnest = 'doc.items', dims = 'label', measures = 'avg(score), per_fact',
        list_lookup = 'tenant_id -> tenants(id, kind) | dim_a(kind, raw_key=key) -> (label)');
UPDATE dim_a SET id = 2, label = 'second';
SELECT NOT busy FROM sift.maintain('events_pa');
SELECT state FROM sift.status('events_pa');
SQL
}
out=$(lookup)
check "lookup tracks edits through the sole non-null unique key" test "$out" = $'t\nready'
check "connect binds a referenced unique key with default tracking" sql ju \
	"CREATE INDEX edits_col ON edits USING sift_col (dim_b_id) WITH (connect = 'dim_b_id -> dim_b(id)')"

# DROP of the unique constraint/index is refused with 2BP01 for both lookup and connect
# (drop the FK on edits first so we prove edits_col itself blocks dropping dim_b_id_key)
out=$(sql ju <<'SQL'
ALTER TABLE edits DROP CONSTRAINT edits_dim_b_id_fkey;
DO $$
BEGIN
  ALTER TABLE dim_a DROP CONSTRAINT dim_a_id_key;
  RAISE EXCEPTION 'lookup allowed dropping unique constraint';
EXCEPTION WHEN dependent_objects_still_exist THEN
  RAISE NOTICE 'ok_a';
END $$;
DO $$
BEGIN
  ALTER TABLE dim_b DROP CONSTRAINT dim_b_id_key;
  RAISE EXCEPTION 'connect allowed dropping unique constraint';
EXCEPTION WHEN dependent_objects_still_exist THEN
  RAISE NOTICE 'ok_b';
END $$;
SELECT 'ok';
SQL
)
check "DROP of unique constraint refused while lookup or connect depends on it" test "$out" = "ok"

# DROP NOT NULL is refused with 2BP01 while lookup or connect depends on it
out=$(sql ju <<'SQL'
DO $$
BEGIN
  ALTER TABLE dim_a ALTER COLUMN id DROP NOT NULL;
  RAISE EXCEPTION 'lookup allowed DROP NOT NULL';
EXCEPTION WHEN dependent_objects_still_exist THEN NULL;
END $$;
DO $$
BEGIN
  ALTER TABLE dim_b ALTER COLUMN id DROP NOT NULL;
  RAISE EXCEPTION 'connect allowed DROP NOT NULL';
EXCEPTION WHEN dependent_objects_still_exist THEN NULL;
END $$;
SELECT 'ok';
SQL
)
check "DROP NOT NULL refused while lookup or connect depends on it" test "$out" = "ok"

# Active journal is never silently retargeted when a second eligible unique column appears,
# and survives writes, REINDEX, and REINDEX CONCURRENTLY
out=$(sql ju <<'SQL'
ALTER TABLE dim_a ADD COLUMN id2 int UNIQUE NOT NULL DEFAULT 100;
UPDATE dim_a SET label = 'third' WHERE id = 2;
REINDEX INDEX dim_a_col;
REINDEX INDEX CONCURRENTLY dim_a_col;
UPDATE dim_a SET label = 'fourth' WHERE id = 2;
SELECT NOT busy FROM sift.maintain('events_pa');
SELECT state FROM sift.status('events_pa');
SQL
)
check "active journal keeps bound key across new unique column, writes, and REINDEX" test "$out" = $'t\nready'

# Connecting to a different unique column on an already-bound journal is rejected (no silent retarget)
out=$(sql ju <<'SQL'
ALTER TABLE dim_b ADD COLUMN id2 int UNIQUE NOT NULL DEFAULT 10;
CREATE TABLE edits2 (dim_b_id2 int);
DO $$
BEGIN
  CREATE INDEX edits2_col ON edits2 USING sift_col (dim_b_id2) WITH (connect = 'dim_b_id2 -> dim_b(id2)');
  RAISE EXCEPTION 'connect silently retargeted active journal';
EXCEPTION WHEN undefined_object THEN NULL;
END $$;
SELECT 'ok';
SQL
)
check "connect does not silently retarget an active journal to another unique column" test "$out" = "ok"

# Dropping/resetting the dependent releases the unique constraint and NOT NULL locks
out=$(sql ju <<'SQL'
ALTER INDEX edits_col RESET (connect);
ALTER TABLE dim_b ALTER COLUMN id DROP NOT NULL;
ALTER TABLE dim_b DROP CONSTRAINT dim_b_id_key;
SELECT 'ok';
SQL
)
check "resetting connect allows DROP NOT NULL and DROP CONSTRAINT" test "$out" = "ok"

# Ambiguous case: two eligible unique columns with no PK and no explicit track_changes is rejected
out=$(sql ju <<'SQL'
CREATE TABLE dim_amb (k1 int UNIQUE NOT NULL, k2 int UNIQUE NOT NULL, kind text, raw_key text, label text);
INSERT INTO dim_amb VALUES (1, 10, 'a', 'x', 'amb');
CREATE INDEX dim_amb_col ON dim_amb USING sift_col (kind, k1, k2);
CREATE INDEX dim_amb_key ON dim_amb (kind, raw_key);
DO $$
BEGIN
  CREATE INDEX events_pa_amb ON events USING sift_preagg (tenant_id)
    WITH (unnest = 'doc.items', dims = 'label', measures = 'avg(score), per_fact',
          list_lookup = 'tenant_id -> tenants(id, kind) | dim_amb(kind, raw_key=key) -> (label)');
  RAISE EXCEPTION 'ambiguous unique keys were not rejected';
EXCEPTION WHEN ambiguous_column THEN NULL;
END $$;
SELECT 'ok';
SQL
)
check "ambiguous unique columns rejected with ambiguous_column error" test "$out" = "ok"

# Explicit track_changes disambiguates the ambiguous table
out=$(sql ju <<'SQL'
ALTER INDEX dim_amb_col SET (track_changes = 'k1');
CREATE INDEX events_pa_amb ON events USING sift_preagg (tenant_id)
  WITH (unnest = 'doc.items', dims = 'label', measures = 'avg(score), per_fact',
        list_lookup = 'tenant_id -> tenants(id, kind) | dim_amb(kind, raw_key=key) -> (label)');
UPDATE dim_amb SET label = 'amb2' WHERE k1 = 1;
SELECT NOT busy FROM sift.maintain('events_pa_amb');
SELECT state FROM sift.status('events_pa_amb');
SQL
)
check "explicit track_changes disambiguates multiple unique columns" test "$out" = $'t\nready'

# PK takes precedence over another eligible unique column
out=$(sql ju <<'SQL'
CREATE TABLE dim_pk (id int PRIMARY KEY, alt int UNIQUE NOT NULL, kind text, raw_key text, label text);
INSERT INTO dim_pk VALUES (1, 99, 'a', 'x', 'pk1');
CREATE INDEX dim_pk_col ON dim_pk USING sift_col (kind);
CREATE INDEX dim_pk_key ON dim_pk (kind, raw_key);
CREATE INDEX events_pa_pk ON events USING sift_preagg (tenant_id)
  WITH (unnest = 'doc.items', dims = 'label', measures = 'avg(score), per_fact',
        list_lookup = 'tenant_id -> tenants(id, kind) | dim_pk(kind, raw_key=key) -> (label)');
ALTER TABLE dim_pk DROP CONSTRAINT dim_pk_alt_key;
UPDATE dim_pk SET label = 'pk2' WHERE id = 1;
SELECT NOT busy FROM sift.maintain('events_pa_pk');
SELECT state FROM sift.status('events_pa_pk');
SQL
)
check "eligible PK takes precedence over additional unique columns" test "$out" = $'t\nready'

finish

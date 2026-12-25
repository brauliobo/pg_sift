-- sift.maint_history() exposes a bounded shared-memory ring buffer (maint_history_slots)
-- of recent completed maintenance runs (manual and background) with per-run audit metrics.
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET client_min_messages = warning;

CREATE TABLE mh_facts (
	id int NOT NULL,
	k1 int NOT NULL,
	c1 int NOT NULL,
	c2 int NOT NULL
);

INSERT INTO mh_facts
SELECT i, i, i % 4, i % 10
FROM generate_series(1, 500) AS i;

CREATE INDEX mh_col ON mh_facts USING sift_col (id, k1, c1, c2)
	WITH (key_order = 'k1', preagg = 'off', track_changes = 'ctid');

CREATE INDEX mh_pa ON mh_facts USING sift_preagg (c1) INCLUDE (c2);

CREATE TABLE mh_dims (
	id int NOT NULL,
	c1 int NOT NULL
) USING sift_table;

INSERT INTO mh_dims
SELECT i, i % 4
FROM generate_series(1, 500) AS i;

-- Mutate and run consecutive manual maintenance operations.
INSERT INTO mh_facts
SELECT i, i, i % 4, i % 10
FROM generate_series(501, 2500) AS i;

INSERT INTO mh_dims VALUES (501, 1);

SELECT status FROM sift.maintain('mh_col');
SELECT status FROM sift.maintain('mh_pa');
SELECT status FROM sift.maintain('mh_dims');

-- All three completed runs remain queryable (newest first) without evicting prior runs.
SELECT relation::text, am, job, status, trigger_reason,
	   started_at IS NOT NULL AS has_started,
	   finished_at >= started_at AS ordered_ts,
	   duration_ms >= 0 AS has_dur,
	   scanned_rows, copied_rows, carried_rows,
	   bytes_written > 0 AS wrote_bytes,
	   wal_bytes > 0 AS wrote_wal,
	   blocks_before > 0 AS has_before,
	   blocks_after > 0 AS has_after,
	   blocks_shrunk >= 0 AS has_shrunk,
	   rebuild_reasons, shrink_skip_reason, sqlstate
FROM sift.maint_history()
WHERE relation IN ('mh_col'::regclass, 'mh_pa'::regclass, 'mh_dims'::regclass);

-- Filtering by relation returns only matching rows, and total rows stay within the ring cap.
SELECT count(*) <= 256 AS maint_history_slots FROM sift.maint_history();
SELECT count(*) AS pa_runs,
	   bool_and(relation = 'mh_pa'::regclass) AS only_pa
FROM sift.maint_history('mh_pa');

-- Unprivileged role without table access sees no rows for these relations.
CREATE ROLE mh_unpriv;
SET ROLE mh_unpriv;
SELECT count(*) AS unpriv_rows
FROM sift.maint_history()
WHERE relation IN ('mh_col'::regclass, 'mh_pa'::regclass, 'mh_dims'::regclass);
RESET ROLE;
DROP ROLE mh_unpriv;

-- Dropped relations are omitted from history output.
DROP TABLE mh_dims;
SELECT count(*) AS dims_after_drop
FROM sift.maint_history()
WHERE am = 'sift_table';

DROP TABLE mh_facts;
DROP EXTENSION pg_sift;

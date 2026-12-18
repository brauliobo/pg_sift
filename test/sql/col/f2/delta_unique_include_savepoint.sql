-- Partial UNIQUE ... INCLUDE sift_col index: INCLUDE-only deltas, key-only and
-- predicate exit/re-entry refusals, chain-cap refusal before TID-only admission,
-- payload limit, conflict checks, and savepoint rollback/commit at the cap.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\pset format unaligned
\pset tuples_only on

CREATE TABLE facts (
	id int PRIMARY KEY,
	category_id int NOT NULL,
	counter_a int NOT NULL,
	body text NOT NULL,
	flag_a boolean NOT NULL,
	label text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE TABLE facts_heap (LIKE facts);

CREATE FUNCTION delta_bytes() RETURNS bigint LANGUAGE sql AS $$
	SELECT coalesce(sum(bytes), 0)::bigint
	FROM sift.index_size_breakdown('facts_u_inc'::text::regclass)
	WHERE category = 'col_delta'
$$;

CREATE FUNCTION same_active() RETURNS boolean LANGUAGE sql AS $$
	SELECT NOT EXISTS (
		((SELECT id, category_id, counter_a, body FROM facts WHERE flag_a)
		 EXCEPT ALL
		 (SELECT id, category_id, counter_a, body FROM facts_heap WHERE flag_a))
		UNION ALL
		((SELECT id, category_id, counter_a, body FROM facts_heap WHERE flag_a)
		 EXCEPT ALL
		 (SELECT id, category_id, counter_a, body FROM facts WHERE flag_a))
	)
$$;

CREATE FUNCTION try_sqlstate(stmt text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE stmt;
	RETURN '00000';
EXCEPTION WHEN OTHERS THEN
	RETURN SQLSTATE;
END $$;

INSERT INTO facts
SELECT i, i, i * 10, 'init_' || i, (i <= 40), 'lbl_' || i
FROM generate_series(1, 50) i;
INSERT INTO facts_heap TABLE facts;

-- Secondary index on label forces non-HOT updates (indexUnchanged TID-only moves).
CREATE INDEX facts_label_idx ON facts (label);
CREATE UNIQUE INDEX facts_u_inc ON facts USING sift_col (category_id)
	INCLUDE (counter_a, body)
	WITH (track_changes = 'ctid')
	WHERE (flag_a);
VACUUM facts;

SET enable_seqscan = off;

-- 1. INCLUDE-only update on partial UNIQUE INCLUDE is admitted to col_delta.
UPDATE facts SET counter_a = counter_a + 1, body = 'inc_1' WHERE id = 1;
UPDATE facts_heap SET counter_a = counter_a + 1, body = 'inc_1' WHERE id = 1;
SELECT 'include_only', delta_bytes() > 0, dirty_rows = 0, same_active()
FROM sift.status('facts_u_inc');

-- Duplicate active key still fails after INCLUDE-only delta.
SELECT 'dup_after_include',
	try_sqlstate($q$INSERT INTO facts VALUES (999, 1, 0, 'dup', true, 'dup')$q$);

-- 2. Key-only update is refused from col_delta (takes tombstone + new entry) and frees old key.
SELECT delta_bytes() AS before_key \gset
UPDATE facts SET category_id = 1002 WHERE id = 2;
UPDATE facts_heap SET category_id = 1002 WHERE id = 2;
SELECT 'key_only', delta_bytes() = :before_key, dirty_rows > 0, same_active()
FROM sift.status('facts_u_inc');

-- Old key 2 can now be claimed by another active row; conflicting active key 3 cannot.
UPDATE facts SET category_id = 2 WHERE id = 41;
UPDATE facts_heap SET category_id = 2 WHERE id = 41;
SELECT 'dup_key_update',
	try_sqlstate($q$UPDATE facts SET category_id = 3 WHERE id = 2$q$);

-- 3. Predicate exit, stay-outside, and re-entry.
SELECT delta_bytes() AS before_pred \gset
UPDATE facts SET flag_a = false WHERE id = 4;
UPDATE facts_heap SET flag_a = false WHERE id = 4;
UPDATE facts SET counter_a = counter_a + 5 WHERE id = 45;
UPDATE facts_heap SET counter_a = counter_a + 5 WHERE id = 45;
-- Row 42 (outside predicate) enters with exited key 4.
UPDATE facts SET category_id = 4, flag_a = true WHERE id = 42;
UPDATE facts_heap SET category_id = 4, flag_a = true WHERE id = 42;
-- Row 4 cannot re-enter with conflicting key 4.
SELECT 'dup_reentry',
	try_sqlstate($q$UPDATE facts SET flag_a = true WHERE id = 4$q$);
-- Row 4 re-enters with fresh key 1004.
UPDATE facts SET category_id = 1004, flag_a = true WHERE id = 4;
UPDATE facts_heap SET category_id = 1004, flag_a = true WHERE id = 4;
SELECT 'predicate_moves', delta_bytes() = :before_pred, same_active();

-- 4. Payload boundary on UNIQUE INCLUDE.
REINDEX INDEX facts_u_inc;
UPDATE facts SET body = repeat('a', 3810) WHERE id = 5;
UPDATE facts_heap SET body = repeat('a', 3810) WHERE id = 5;
SELECT 'payload_fit', delta_bytes() > 0, dirty_rows = 0, same_active()
FROM sift.status('facts_u_inc');
UPDATE facts SET body = repeat('b', 3840) WHERE id = 6;
UPDATE facts_heap SET body = repeat('b', 3840) WHERE id = 6;
SELECT 'payload_over', dirty_rows > 0, same_active()
FROM sift.status('facts_u_inc');

-- 5. TID-only update (non-HOT via facts_label_idx) admitted below cap, refused at cap.
REINDEX INDEX facts_u_inc;
UPDATE facts SET label = 'moved_below_cap' WHERE id = 7;
UPDATE facts_heap SET label = 'moved_below_cap' WHERE id = 7;
SELECT 'tid_only_below_cap', delta_bytes() > 0, dirty_rows = 0, same_active()
FROM sift.status('facts_u_inc');

REINDEX INDEX facts_u_inc;
SET sift.test_limits = 'col_delta_max_pages=1';
-- Fill the 1-page chain cap via INCLUDE-only updates, then issue TID-only moves
-- that exceed the remaining room on page 1: at cap they must fall back instead of
-- growing the chain.
UPDATE facts SET body = repeat(id::text, 1900) WHERE id IN (10, 11);
UPDATE facts SET body = repeat('c', 250) WHERE id = 12;
UPDATE facts_heap SET body = repeat(id::text, 1900) WHERE id IN (10, 11);
UPDATE facts_heap SET body = repeat('c', 250) WHERE id = 12;
SELECT dirty_rows AS dirty_at_cap, delta_bytes() AS bytes_at_cap
FROM sift.status('facts_u_inc') \gset
UPDATE facts SET label = 'moved1_' || id WHERE id BETWEEN 25 AND 39;
UPDATE facts SET label = 'moved2_' || id WHERE id BETWEEN 25 AND 39;
UPDATE facts_heap SET label = 'moved1_' || id WHERE id BETWEEN 25 AND 39;
UPDATE facts_heap SET label = 'moved2_' || id WHERE id BETWEEN 25 AND 39;
SELECT 'tid_only_at_cap',
	delta_bytes() = :bytes_at_cap,
	dirty_rows > :dirty_at_cap,
	same_active()
FROM sift.status('facts_u_inc');

-- 6. Savepoint rollback and commit at chain cap across all update paths.
BEGIN;
SAVEPOINT sp1;
UPDATE facts SET counter_a = -1, body = repeat('r', 3000) WHERE id IN (13, 14);
UPDATE facts SET category_id = 2015 WHERE id = 15;
UPDATE facts SET flag_a = false WHERE id = 16;
UPDATE facts SET category_id = 16, flag_a = true WHERE id = 43;
UPDATE facts SET label = 'sp_tid_rollback' WHERE id = 17;
SAVEPOINT sp_dup;
UPDATE facts SET category_id = 18 WHERE id = 19;
ROLLBACK TO SAVEPOINT sp_dup;
RELEASE SAVEPOINT sp_dup;
SELECT 'in_savepoint',
	(SELECT count(*) FROM facts WHERE flag_a AND counter_a = -1) = 2,
	(SELECT count(*) FROM facts WHERE flag_a AND category_id = 2015) = 1,
	(SELECT count(*) FROM facts WHERE flag_a AND id = 16) = 0,
	(SELECT count(*) FROM facts WHERE flag_a AND id = 43 AND category_id = 16) = 1;
ROLLBACK TO SAVEPOINT sp1;
SELECT 'after_rollback', same_active();

-- Commit mix of INCLUDE-only, key-only, predicate exit/re-entry, and TID-only at cap.
UPDATE facts SET counter_a = counter_a + 100, body = repeat('c', 3000) WHERE id IN (20, 21);
UPDATE facts SET category_id = 2022 WHERE id = 22;
UPDATE facts SET flag_a = false WHERE id = 23;
UPDATE facts SET category_id = 23, flag_a = true WHERE id = 44;
UPDATE facts SET label = 'sp_tid_commit' WHERE id = 24;
RELEASE SAVEPOINT sp1;
COMMIT;

UPDATE facts_heap SET counter_a = counter_a + 100, body = repeat('c', 3000) WHERE id IN (20, 21);
UPDATE facts_heap SET category_id = 2022 WHERE id = 22;
UPDATE facts_heap SET flag_a = false WHERE id = 23;
UPDATE facts_heap SET category_id = 23, flag_a = true WHERE id = 44;
UPDATE facts_heap SET label = 'sp_tid_commit' WHERE id = 24;

RESET sift.test_limits;
SELECT 'after_commit', delta_bytes() <= 8192, same_active();

VACUUM facts;
SELECT sift.col_verify('facts_u_inc', true);
SELECT 'verify', same_active(), count(*) = 0
FROM sift.check('facts_u_inc'::regclass, true);

DROP FUNCTION delta_bytes(), same_active(), try_sqlstate(text);
DROP TABLE facts, facts_heap;
DROP EXTENSION pg_sift_test, pg_sift;

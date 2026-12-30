\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_walinspect;
CREATE EXTENSION dblink;
\ir test/common/sql/col/f2/derived.sql
CREATE SCHEMA derived_scope_write_budget;
SET search_path = derived_scope_write_budget, public;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=128';

CREATE TABLE members (member int NOT NULL, tenant int NOT NULL, PRIMARY KEY (member, tenant));
INSERT INTO members SELECT i, i / 4 FROM generate_series(1, 512) i;
CREATE INDEX members_col ON members USING sift_col (member, tenant) WITH (track_changes = 'ctid');
CREATE TABLE facts (id int, member int, day date, score int);
INSERT INTO facts SELECT i, (i - 1) / 128 + 1, date '2025-01-01' + i % 28, (i * 11) % 31
FROM generate_series(1, 65536) i; -- 512 members need 128 facts each to build several entity-month ranges.
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_base ON facts USING sift_col (id, member, day, score)
WITH (key_order = 'member, day', track_changes = 'ctid', preagg = 'basic');
CREATE INDEX facts_scope ON facts USING sift_scope (member, day)
WITH (pairs = 'members(member, tenant) using members_pkey', measures = 'score', topk = 1, refresh = 'manual');

SELECT COALESCE(sum(bytes), 0) AS full_bytes FROM sift.parts('facts_scope') \gset
CREATE TEMP TABLE before_parts AS SELECT part_gen, kind FROM sift.parts('facts_scope');
SELECT 'section sizes', monthmap_raw_bytes > 0, monthmap_packed_bytes > 0,
	entity_month_raw_bytes > 0, entity_month_packed_bytes > 0 FROM sift.scope_section_sizes('facts_scope');

SELECT pg_current_wal_insert_lsn() AS noop_start \gset
SELECT NOT busy AS maintained FROM sift.maintain('facts_scope') \gset
SELECT pg_logical_emit_message(true, 'scope_test', 'end of no-op') AS wal_end \gset
SELECT 'no-op', :'maintained'::bool, NOT EXISTS (
	SELECT FROM pg_get_wal_block_info(:'noop_start', :'wal_end', false)
	WHERE reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database())
	  AND relfilenode = pg_relation_filenode('facts_scope')),
	NOT EXISTS (SELECT part_gen FROM sift.parts('facts_scope') EXCEPT SELECT part_gen FROM before_parts);

SELECT $$SELECT count(*), sum(score) FROM facts WHERE member IN (SELECT member FROM members WHERE tenant = 1)$$ AS q \gset
-- Measure the sparse edit on the clean initial layout before pair edit introduces COW dead bytes.
INSERT INTO facts VALUES (65537, 6, date '2025-01-07', 21);
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) AS flushed
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \gset
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT NOT busy AS maintained FROM sift.maintain('facts_scope') \gset
SELECT 'sparse edit', :'flushed'::bool, :'maintained'::bool, b.full = 0, pg_temp.derived_same(:'q'),
	(SELECT sum(p.bytes) * 4 <= :full_bytes FROM sift.parts('facts_scope') p
	 WHERE p.part_gen NOT IN (SELECT part_gen FROM before_parts)),
	pg_temp.derived_clean('facts_scope')
FROM sift._test_f2_scope_build_stats(false) b;

TRUNCATE before_parts;
INSERT INTO before_parts SELECT part_gen, kind FROM sift.parts('facts_scope');
SELECT dblink_connect('writer', format('host=%L port=%L dbname=%L user=%L',
	current_setting('unix_socket_directories'), current_setting('port'), current_database(), current_user)) AS connected \gset
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT count(*) AS old_count FROM facts WHERE member IN (SELECT member FROM members WHERE tenant = 1) \gset
SELECT dblink_exec('writer', 'UPDATE derived_scope_write_budget.members SET tenant = 1 WHERE member = 8') AS edit \gset
SELECT busy FROM dblink('writer', $$SELECT busy FROM sift.maintain('derived_scope_write_budget.facts_scope')$$) AS r(busy bool) \gset
SELECT 'pinned reader', NOT :'busy'::bool, pg_temp.derived_same(:'q'), pending_blocks > 0 FROM sift.space('facts_scope');
SELECT count(*) = :old_count AS old_result FROM facts WHERE member IN (SELECT member FROM members WHERE tenant = 1);
COMMIT;
SELECT dblink_disconnect('writer') AS disconnected \gset
-- Derived ledger retirement and _test_f2_reclaim take no XID; advance past safexid before reclaiming.
SELECT txid_current() > 0 AS xid_advanced \gset
SELECT 'reclaimed', sift._test_f2_reclaim('facts_scope') > 0;
SELECT 'pair edit', pg_temp.derived_same(:'q'), pg_temp.derived_clean('facts_scope'),
	NOT EXISTS (SELECT part_gen FROM sift.parts('facts_scope') WHERE kind = 'scope_entity_month'
		EXCEPT SELECT part_gen FROM before_parts WHERE kind = 'scope_entity_month');
DROP TABLE facts, members;
DROP SCHEMA derived_scope_write_budget;
DROP EXTENSION dblink, pg_walinspect, pg_sift_test, pg_sift;

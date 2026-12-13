CREATE TABLE facts (id bigint PRIMARY KEY, k bigint NOT NULL, kind int, amount int, active bool);
CREATE INDEX base ON facts USING sift_col (id, k, kind, amount, active)
WITH (key_order = 'k', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('base', 1, NULL, :parts - 1, 1000) \g /dev/null
INSERT INTO facts
SELECT p * 1000 + i, p * 1000 + i, i % 4, i, i % 2 = 0
FROM generate_series(0, :parts - 1) p CROSS JOIN generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
SELECT count(*) FROM sift._test_f2_partitions('base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('base') p
CROSS JOIN LATERAL sift._test_f2_compact('base', p.part_id, p.key_lo,
  ARRAY(SELECT part_gen FROM sift._test_f2_parts('base', p.part_id, p.key_lo) WHERE level = 0)) c WHERE c.done \g /dev/null
SELECT 'fixture', count(*), sum(nparts - l0_parts), sum(total_rows) FROM sift._test_f2_partitions('base');

CREATE TABLE members (k bigint, grp int, PRIMARY KEY (k, grp));
INSERT INTO members
SELECT p * 1000 + i, 1 FROM generate_series(0, :parts - 1) p CROSS JOIN (VALUES (2), (4), (6), (300), (301)) g(i);
CREATE INDEX members_journal ON members USING sift_col (k, grp) WITH (track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) members;

CREATE INDEX summary ON facts USING sift_preagg (kind) INCLUDE (amount) WHERE active;
CREATE INDEX scoped ON facts USING sift_scope (k)
WITH (pairs = 'members(k, grp) using members_pkey', dims = 'kind', measures = 'amount') WHERE active;
SELECT $$SELECT kind, count(*), sum(amount) FROM facts WHERE active GROUP BY kind$$ AS summary_q,
       $$SELECT kind, count(*), sum(amount) FROM facts
         WHERE active AND k IN (SELECT k FROM members WHERE grp = 1) GROUP BY kind$$ AS scope_q \gset

SELECT sift._test_maint_workers_hold(64) > 0 AS workers_held;
SELECT enqueued FROM sift._test_maint_rel_stats('summary', true) \g /dev/null
SET sift.async_maintenance = on;
SELECT * FROM sift._test_derived_requests() \gset before_
BEGIN;
INSERT INTO facts VALUES (300, 300, 0, 9, true);
SELECT sift._test_f2_stage_flush('base') \g /dev/null
INSERT INTO facts VALUES (301, 301, 0, 8, true), (1301, 1301, 0, 7, true);
SELECT sift._test_f2_stage_flush('base') \g /dev/null
SELECT 'slabs flushed', count(*) FROM sift._test_f2_partitions('base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('base', p.part_id, p.key_lo);
COMMIT;
SELECT 'L0', request_keys - :before_request_keys, plan_hydrations - :before_plan_hydrations,
       l1_parts_walked - :before_l1_parts_walked FROM sift._test_derived_requests();
SELECT 'L0 refresh jobs', enqueued,
       EXISTS (SELECT FROM sift_internal.maint_queue() WHERE relation = 'summary'::regclass AND queued AND next_run_at IS NOT NULL)
FROM sift._test_maint_rel_stats('summary');

SELECT * FROM sift._test_derived_requests() \gset before_
BEGIN;
INSERT INTO facts VALUES (302, 302, 0, 40, false), (1302, 1302, 0, 60, false);
SELECT sift._test_f2_stage_flush('base') \g /dev/null
INSERT INTO facts SELECT 100000 + i, 500 + i % 300, 1, i, CASE WHEN i > 1 THEN false END FROM generate_series(1, 1024) i;
SELECT sift._test_f2_stage_flush('base') \g /dev/null
SELECT 'unmatched promotion', sift._test_f2_slab_flush('base', 1, NULL);
COMMIT;
SELECT 'unmatched WHERE', request_keys - :before_request_keys, plan_hydrations - :before_plan_hydrations,
       l1_parts_walked - :before_l1_parts_walked FROM sift._test_derived_requests();
SELECT 'unmatched refresh jobs', enqueued FROM sift._test_maint_rel_stats('summary');

SELECT * FROM sift._test_derived_requests() \gset before_
BEGIN;
INSERT INTO facts SELECT 200000 + i, 500 + i % 300, 1, i, i = 1 FROM generate_series(1, 1024) i;
SELECT sift._test_f2_stage_flush('base') \g /dev/null
SELECT 'matching promotion', sift._test_f2_slab_flush('base', 1, NULL);
COMMIT;
SELECT 'L1 promotion', request_keys - :before_request_keys, plan_hydrations - :before_plan_hydrations,
       l1_parts_walked - :before_l1_parts_walked FROM sift._test_derived_requests();
SET sift.async_maintenance = off;

CREATE INDEX pending ON facts USING sift_preagg (kind) INCLUDE (amount)
WITH (populate = 'async', refresh = 'manual') WHERE active;
SELECT enqueued FROM sift._test_maint_rel_stats('pending', true) \g /dev/null
SET sift.async_maintenance = on;
INSERT INTO facts VALUES (305, 305, 0, 10, false);
SELECT 'pending build refresh jobs', enqueued FROM sift._test_maint_rel_stats('pending');
SET sift.async_maintenance = off;
DROP INDEX pending;

UPDATE facts SET active = NOT active, amount = amount + 1000 WHERE id IN (2, 3, 300, 302);
DELETE FROM facts WHERE id IN (4, 301, 1302);
INSERT INTO facts VALUES (304, 304, 0, 10, true);
UPDATE members SET grp = 2 WHERE k = 6;
DELETE FROM members WHERE k = 301;
INSERT INTO members VALUES (3, 1), (304, 1);

SELECT 'mixed preagg', pg_temp.same_rows(:'summary_q'),
       pg_temp.derived_uses(pg_temp.derived_plan(:'summary_q'), 'summary');
SELECT 'scope refresh', NOT busy FROM sift.maintain('scoped');
SELECT 'mixed scope', pg_temp.same_rows(:'scope_q'),
       pg_temp.derived_uses(pg_temp.derived_plan(:'scope_q'), 'scoped');
SELECT sift._test_maint_workers_hold(0) \g /dev/null
DROP TABLE facts, members;

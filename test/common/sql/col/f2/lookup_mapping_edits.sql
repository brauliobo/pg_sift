\ir lookup_batches.sql
\if :part
ALTER INDEX totals SET (granularity = 'part');
REINDEX INDEX totals;
\endif
SELECT :'shape', 'settled', steps < 10 FROM pg_temp.settle('totals');
\set zero true
\set edit 'unreferenced entity'
UPDATE links SET band = 'unused' WHERE id = (:n + 1) * 100;
\ir lookup_edit_step.sql
\set zero false
\set edit 'output only'
UPDATE links SET band = 'changed' WHERE id = 101;
\ir lookup_edit_step.sql
\set edit 'where transition'
UPDATE links SET active = false WHERE id = 102;
\ir lookup_edit_step.sql
\set edit 'first hop'
UPDATE entities SET kind = 'e2' WHERE id = 1;
\ir lookup_edit_step.sql
UPDATE facts SET doc = doc || '{"fixed":true}' WHERE entity = 3;
VACUUM (FREEZE) facts;
SELECT :'shape', 'bypassed granule', steps < 10 FROM pg_temp.settle('totals');
\set zero true
\set edit 'bypass only'
UPDATE links SET label = 'changed' WHERE id = 303;
\ir lookup_edit_step.sql
DROP TABLE facts, links, entities;
DROP FUNCTION pg_temp.refresh(regclass, int, int);

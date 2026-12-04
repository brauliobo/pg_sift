-- sift.upgrade_check() names the rows of the per-table definitions whose table is gone, with the DELETE that drops them; a projection that waits for the CREATE INDEX of a restore (rel 0
-- and the name of its index, 18-projections.sql) names no table yet and is not one of them, nor is it in that DELETE.
SET client_min_messages = warning;

BEGIN;
INSERT INTO sift.projection_defs (rel, name, spec, rel_name) VALUES ('0'::oid::sift.tblref, 'waits', 'x', 'public.later_idx');
SELECT count(*) AS reported FROM sift.upgrade_check() WHERE object = 'sift.projection_defs';
INSERT INTO sift.projection_defs (rel, name, spec, rel_name) VALUES ('4294967000'::oid::sift.tblref, 'gone', 'x', 'public.gone_idx');
SELECT detected, status FROM sift.upgrade_check() WHERE object = 'sift.projection_defs';
SELECT action_sql AS delete_sql FROM sift_internal.upgrade_findings() WHERE object = 'sift.projection_defs' \gset
:delete_sql
SELECT name, rel_name FROM sift.projection_defs ORDER BY name;
ROLLBACK;

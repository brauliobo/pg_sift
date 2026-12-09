# requires: col

setup
{
  SET sift.async_maintenance = off;
  CREATE TABLE members (member_id int NOT NULL, tenant_id int NOT NULL);
  CREATE UNIQUE INDEX members_key ON members (tenant_id, member_id);
  CREATE INDEX members_journal ON members USING sift_col (tenant_id, member_id) WITH (track_changes = 'ctid');
  INSERT INTO members VALUES (1, 1);
  CREATE TABLE events (member_id int, amount int);
  INSERT INTO events SELECT 1, i FROM generate_series(1, 128) i;
}
setup { VACUUM (FREEZE, ANALYZE) events, members; }
setup
{
  CREATE INDEX events_base ON events USING sift_col (member_id, amount) WITH (preagg = 'off');
  CREATE INDEX events_scope ON events USING sift_scope (member_id)
    WITH (pairs = 'members(member_id, tenant_id) using members_key', measures = 'amount');
}
teardown { DROP TABLE events, members; }

session observer
step begin { BEGIN READ ONLY; }
step health { SELECT count(*) AS findings FROM sift.health('events_scope') WHERE check_name = 'derived_lag'; }
step locks { SELECT count(*) AS held FROM pg_locks WHERE pid = pg_backend_pid() AND locktype = 'relation'
    AND relation IN ('events'::regclass, 'events_base'::regclass, 'events_scope'::regclass,
                     'members'::regclass, 'members_key'::regclass, 'members_journal'::regclass); }
step commit { COMMIT; }

session ddl
step lock_members { LOCK TABLE members IN ACCESS EXCLUSIVE MODE; }
step begin_ddl { BEGIN; }
step commit_ddl { COMMIT; }

permutation begin health locks begin_ddl lock_members commit commit_ddl
permutation begin_ddl lock_members begin health locks commit_ddl begin_ddl lock_members commit commit_ddl

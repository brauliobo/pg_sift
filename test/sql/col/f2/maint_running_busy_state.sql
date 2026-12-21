-- While manual sift.maintain() is running on sift_col, sift_preagg, or
-- sift_scope, sift.status().maint_running must be true, status.state must be
-- 'maintaining', and sift.worker_state().running must be true.
-- When idle, derived indexes must report maint_running = false (not NULL).

SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS dblink;

CREATE TABLE mem1 (
    k1 int NOT NULL,
    ent_id int NOT NULL,
    PRIMARY KEY (k1, ent_id)
);
INSERT INTO mem1 SELECT (g % 400) + 1, g FROM generate_series(1, 2000) g;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    ts timestamptz NOT NULL,
    val int NOT NULL,
    pad text NOT NULL
);
INSERT INTO facts
SELECT g,
       (g % 2000) + 1,
       '2024-01-01'::timestamptz + ((g % 365) || ' days')::interval,
       (g % 100),
       md5(g::text)
FROM generate_series(1, 70000) g; -- 70k rows make manual sift.maintain() run long enough to observe maint_running = true

CREATE INDEX facts_col_idx ON facts USING sift_col (id, ent_id, ts, val, pad);
CREATE INDEX facts_preagg_idx ON facts USING sift_preagg (ent_id, val)
    WITH (base = 'facts_col_idx');
CREATE INDEX facts_scope_idx ON facts USING sift_scope (ent_id, ts)
    WITH (base = 'facts_col_idx', pairs = 'mem1(ent_id, k1)', measures = 'val');

SELECT relation::text AS rel, am, state, maint_running
FROM sift.status()
WHERE relation::text IN ('facts_col_idx', 'facts_preagg_idx', 'facts_scope_idx')
ORDER BY am;

UPDATE facts SET val = val + 1 WHERE id <= 45000;

DO $$
DECLARE
    connstr text := format('dbname=%s user=%s host=%s port=%s',
        current_database(),
        current_user,
        split_part(current_setting('unix_socket_directories'), ',', 1),
        current_setting('port'));
    idx text;
    prog record;
    st record;
    ws record;
    caught bool;
BEGIN
    PERFORM dblink_connect('bg', connstr);
    FOREACH idx IN ARRAY ARRAY['facts_col_idx', 'facts_preagg_idx', 'facts_scope_idx'] LOOP
        PERFORM dblink_send_query('bg', format('SELECT * FROM sift.maintain(%L)', idx));
        caught := false;
        LOOP
            SELECT p.job INTO prog
            FROM sift.progress p
            WHERE p.index = idx::regclass
            LIMIT 1;
            IF FOUND THEN
                SELECT am, state, maint_running INTO st FROM sift.status(idx::regclass);
                SELECT running INTO ws FROM sift.worker_state(idx::regclass);
                IF st.maint_running IS DISTINCT FROM true THEN
                    RAISE EXCEPTION '%: expected maint_running=true, got %', idx, st.maint_running;
                END IF;
                IF st.state IS DISTINCT FROM 'maintaining' THEN
                    RAISE EXCEPTION '%: expected state=maintaining, got %', idx, st.state;
                END IF;
                IF ws.running IS DISTINCT FROM true THEN
                    RAISE EXCEPTION '%: expected worker_state.running=true, got %', idx, ws.running;
                END IF;
                caught := true;
                EXIT;
            END IF;
            EXIT WHEN dblink_is_busy('bg') = 0;
        END LOOP;

        PERFORM * FROM dblink_get_result('bg') AS t(busy bool, dead_rows int8, promoted int4, merged int4, blocks_before int8, blocks_after int8, status text);
        PERFORM * FROM dblink_get_result('bg') AS t(x text);

        IF NOT caught THEN
            PERFORM dblink_disconnect('bg');
            RAISE EXCEPTION 'did not observe active sift.progress row for %', idx;
        END IF;
    END LOOP;
    PERFORM dblink_disconnect('bg');
END $$;

DROP TABLE facts;
DROP TABLE mem1;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift;

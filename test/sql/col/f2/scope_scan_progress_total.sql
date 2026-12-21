-- During sift_scope incremental rollup refresh ('scan' phase),
-- sift.progress.segments_total must be populated (> 0) once scanning starts,
-- rather than staying 0 while segments_done advances row by row.

SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS dblink;

CREATE TABLE mem1 (
    k1 int NOT NULL,
    ent_id int NOT NULL,
    PRIMARY KEY (k1, ent_id)
);
INSERT INTO mem1 SELECT (g % 500) + 1, g FROM generate_series(1, 2500) g;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    ts timestamptz NOT NULL,
    val int NOT NULL
);
INSERT INTO facts
SELECT g,
       (g % 2500) + 1,
       '2024-01-01'::timestamptz + ((g % 365) || ' days')::interval,
       (g % 100)
FROM generate_series(1, 120000) g; -- 120k rows create enough segments for sift_scope refresh scan progress to be sampled

CREATE INDEX facts_col_idx ON facts USING sift_col (id, ent_id, ts, val);
CREATE INDEX facts_scope_idx ON facts USING sift_scope (ent_id, ts)
    WITH (base = 'facts_col_idx', pairs = 'mem1(ent_id, k1)', measures = 'val');

INSERT INTO facts
SELECT 200000 + g,
       (g % 2500) + 1,
       '2025-01-01'::timestamptz + ((g % 90) || ' days')::interval,
       (g % 100)
FROM generate_series(1, 40000) g;
DO $$ BEGIN PERFORM * FROM sift.maintain('facts_col_idx'); END $$;

DO $$
DECLARE
    connstr text := format('dbname=%s user=%s host=%s port=%s',
        current_database(),
        current_user,
        split_part(current_setting('unix_socket_directories'), ',', 1),
        current_setting('port'));
    prog record;
    m record;
    scan_samples int := 0;
    max_done int8 := 0;
    max_total int8 := 0;
BEGIN
    PERFORM dblink_connect('bg', connstr);
    PERFORM dblink_send_query('bg', 'SELECT * FROM sift.maintain(''facts_scope_idx'')');
    LOOP
        SELECT p.segments_done, p.segments_total
        INTO prog
        FROM sift.progress p
        WHERE p.index = 'facts_scope_idx'::regclass
          AND p.job = 'rollup'
          AND p.phase = 'scan'
        LIMIT 1;
        IF FOUND THEN
            scan_samples := scan_samples + 1;
            IF prog.segments_done > max_done THEN
                max_done := prog.segments_done;
            END IF;
            IF prog.segments_total > max_total THEN
                max_total := prog.segments_total;
            END IF;
        END IF;
        EXIT WHEN dblink_is_busy('bg') = 0;
    END LOOP;

    SELECT * INTO m FROM dblink_get_result('bg')
        AS t(busy bool, dead_rows int8, promoted int4, merged int4, blocks_before int8, blocks_after int8, status text);
    PERFORM * FROM dblink_get_result('bg') AS t(x text);
    PERFORM dblink_disconnect('bg');

    IF scan_samples = 0 OR m.status <> 'done' THEN
        RAISE EXCEPTION 'expected rollup scan samples>0 and status=done; got samples=% status=%',
            scan_samples, m.status;
    END IF;
    IF max_total = 0 THEN
        RAISE EXCEPTION 'expected segments_total>0 during sift_scope rollup scan (samples=%, max_done=%)',
            scan_samples, max_done;
    END IF;
END $$;

DROP TABLE facts;
DROP TABLE mem1;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift;

CREATE TABLE events(id int PRIMARY KEY, entity int, day date, grp smallint, region text, scores jsonb);
INSERT INTO events
SELECT i, 1 + (i - 1) / 128 % 16, DATE '2025-01-01' + (i - 1) / :span, i % 4,
       chr(65 + i % :regions / 25) || chr(65 + i % :regions % 25),
       jsonb_build_object('a', i % 10, 'b', i % 9, 'c', i % 7, 'd', i % 8)
FROM generate_series(1, :rows) i;
VACUUM (FREEZE, ANALYZE) events;
CREATE INDEX by_entity ON events(entity, day);
CREATE INDEX events_col ON events USING sift_col(entity, day, id, grp, region, scores)
    WITH (key_order = 'day, entity', time_slice = '1 day', paths = 'scores.* float8', preagg = 'off');

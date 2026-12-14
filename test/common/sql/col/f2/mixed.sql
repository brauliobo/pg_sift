CREATE TABLE mixed (id int, v int) PARTITION BY RANGE (id);
CREATE PROCEDURE pg_temp.add_leaves(lo int, hi int) LANGUAGE plpgsql AS $$
BEGIN
    FOR i IN lo..hi LOOP
        EXECUTE format('CREATE TABLE leaf%s PARTITION OF mixed FOR VALUES FROM (%s) TO (%s)', i, i*512, (i+1)*512);
        EXECUTE format('INSERT INTO leaf%s SELECT i, i %% 31 FROM generate_series(%s,%s) i', i, i*512, (i+1)*512-1);
        PERFORM set_config('sift.test_create_format1', (i % 2 = 1)::text, true);
        EXECUTE format('CREATE INDEX col%s ON leaf%s USING sift_col (id,v)', i, i);
        EXECUTE format('ANALYZE leaf%s', i);
    END LOOP;
END $$;
CALL pg_temp.add_leaves(0, 3);
SET sift.agg_force = on;
\set q 'SELECT v, count(*), sum(id) FROM mixed GROUP BY v'

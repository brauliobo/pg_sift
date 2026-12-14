CREATE FUNCTION pg_temp.work_plan(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE doc jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO doc;
    RETURN doc->0;
END $$;

CREATE FUNCTION pg_temp.blocks(node jsonb) RETURNS bigint LANGUAGE sql IMMUTABLE AS $$
    SELECT (node->>'Shared Hit Blocks')::bigint + (node->>'Shared Read Blocks')::bigint
$$;

CREATE FUNCTION pg_temp.require(ok boolean, invariant text) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    IF ok IS DISTINCT FROM true THEN RAISE EXCEPTION 'invariant failed: %', invariant; END IF;
END $$;

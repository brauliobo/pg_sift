-- Format 1: the statements of agg/cost/losers on a Format 1 index. The planner compares walking the entity's global order with a b-tree walk and PostgreSQL's sort.
-- Short limits keep the native plan. Larger limits can take the global order.
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/cost/losers.sql

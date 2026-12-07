-- float8 comparison against a jsonpath literal: Format 2 rechecks boundary-equal values from the heap; Format 1 keeps the normal plan
-- shape: trap
-- expect: agg
-- expect_f1: plain
-- sets: K4000
-- key: -
SELECT o.lang, count(*) AS orders
FROM orders o
WHERE o.tenant_id IN ({tenants}) AND o.deleted_at IS NULL
  AND jsonb_path_exists(o.items, '$[*] ? (@.price > 100)')
GROUP BY 1
ORDER BY 1

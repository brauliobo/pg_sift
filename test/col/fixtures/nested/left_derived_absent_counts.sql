-- Count all three states of the derived flag, including a tenant with no input row.
-- shape: join
-- expect: agg
-- key: 1
SELECT s.id, count(*) FILTER (WHERE w.active IS TRUE) AS active,
       count(*) FILTER (WHERE w.active IS FALSE) AS inactive,
       count(*) FILTER (WHERE w.active IS NULL) AS unmatched
FROM tenants s LEFT JOIN (
  SELECT x.dim_a_id, x.deleted_at IS NULL AS active
  FROM t_work x
  WHERE x.dim_a_id < 40
) w ON w.dim_a_id = s.id
WHERE s.id IN (1, 40)
GROUP BY s.id
ORDER BY s.id

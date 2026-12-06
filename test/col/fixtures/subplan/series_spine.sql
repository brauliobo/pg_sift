-- a date spine: a sub-select over an integer generate_series of days that PostgreSQL keeps a plan (OFFSET 0), joined to a date leaf (a series of timestamps may
-- raise past the end of their range, which keeps the normal plan)
-- shape: join
-- expect: agg
-- key: -
-- scenario: yes
SELECT d.day, count(o.id) AS n, sum(o.total) AS revenue
FROM orders o JOIN (SELECT date '2025-03-01' + g AS day FROM generate_series(0, 9) g OFFSET 0) d ON o.placed_at = d.day
WHERE o.deleted_at IS NULL
GROUP BY d.day ORDER BY d.day

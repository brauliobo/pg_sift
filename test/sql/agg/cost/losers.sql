-- The plan of the statements the b-tree plan answers faster. A list of 20 to 1,000 rows of one entity (ORDER BY .. LIMIT over WHERE entity = k) read the rows from
-- the heap in the order of the key, and the b-tree on (entity, key) reads the same pages without the sorted runs: measured, the top-N scan took 1.9 to 2.4 times its
-- instructions and 2.0 to 2.5 times its cycles (pgbench -c 4: 8,300 against 15,500 statements a second), while the cost model priced the fetch at half a page
-- (a fifth of the b-tree plan's cost with sorted runs); where a b-tree gives the first key of the order the price now has the pages of its plan as a floor.
-- `plan` is where the rows come from: the b-tree ("native") or the extension ("sift"). The lists a b-tree cannot give in order (another key, the whole table) stay with the extension: they
-- take 4 to 80 times fewer instructions; a filter on a column the b-tree does not hold is read by the extension's scan (kind = 3: 5 ms against 11 for the index-only scan of its index and a sort).
-- The lists of 200 and 1,000 rows of entities of 2,000 rows and fewer take the Top-N scan: PostgreSQL prices the b-tree that reads them at a random page a row and takes its own
-- sort instead, which the scan beats or matches (entity 10: 0.36 and 0.58 ms against 0.65 and 0.72; entity 40: 0.20 and 0.32 against 0.30 and 0.30; entities 120 and 300: 0.12 to 0.19 ms
-- against 0.12 to 0.18).
-- Format 2 (with the test library the index is Format 2 on every run); agg/cost/losers_f1 runs the same statements on Format 1.
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/agg/cost/losers.sql

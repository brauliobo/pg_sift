# Quickstart: pg_sift in Five Minutes

Try `pg_sift` locally with Docker — nothing is compiled or installed on your host, and cleanup is one command. The published multi-architecture image (`linux/amd64`, `linux/arm64`) is the official `postgres` image with the extension (see [CONTAINERS.md](CONTAINERS.md)); packages for your own server are in [INSTALL-REPOS.md](INSTALL-REPOS.md).

## Which Access Method?

Start with one of these access methods. A plain `CREATE INDEX` or `CREATE TABLE` with one of them needs no `WITH (...)` clause and no `SET`:

| You need | Use | Statement | Stores |
|---|---|---|---|
| Fast analytics on an existing OLTP table | `sift_col` *(index)* | `CREATE INDEX ... ON tbl USING sift_col (c1, c2, ...)` | A compressed columnar copy beside the heap |
| A native columnar table with no heap copy | `sift_table` *(table)* | `CREATE TABLE tbl (...) USING sift_table` | The columns only, compressed (see [TABLES.md](TABLES.md)) |
| Exact BM25 full-text search | `sift` *(index)* | `CREATE INDEX ... ON tbl USING sift (body)` | An inverted index (see [SEARCH.md](SEARCH.md)) |

A `sift` and a `sift_col` index on the same table work together automatically for text search plus analytics.

## 1. Start PostgreSQL with pg_sift

```sh
docker run -d --name sift-try -e POSTGRES_PASSWORD=example ghcr.io/brauliobo/pg_sift:pg18
docker exec -it sift-try psql -U postgres
```

The container runs `CREATE EXTENSION pg_sift` in `postgres` and `template1`, so `\dx` lists it and every new database inherits it. PostgreSQL 17 and 19 work the same way.

## 2. Load 100,000 Sample Records

Create a heap table and add a `sift_col` index for analytics and a `sift` index for exact BM25 search.

```sql
CREATE TABLE records AS
SELECT n AS id,
       n % 16 AS group_id,
       n % 100 AS value,
       timestamp '2026-01-01' + n * interval '1 minute' AS created_at,
       (ARRAY['alpha beta', 'beta gamma', 'alpha delta'])[1 + n % 3] AS body
FROM generate_series(1, 100000) AS n;

ALTER TABLE records ADD PRIMARY KEY (id);
CREATE INDEX records_col ON records USING sift_col (id, group_id, value, created_at);
CREATE INDEX records_body ON records USING sift (body);
VACUUM (FREEZE, ANALYZE) records;
```

The defaults include automatic physical ordering, `preagg = 'basic'` for one count summary per granule, and `sift.parallel_scan = on`. A Format 2 `sift_table` also uses `preagg = 'basic'`. See [ANALYTICS.md](ANALYTICS.md#4-shredding-jsonb-columns-paths) for automatic JSONB paths.

```sql
SELECT * FROM sift.health();   -- Without preload, may report shared_preload_missing and extension_not_preloaded.
SELECT relation, am, state, format, rows, size_bytes, util_pct FROM sift.indexes;
```

## 3. Run Columnar Analytics

```sql
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF)
SELECT group_id, count(*), sum(value)
FROM records WHERE created_at >= '2026-02-01'
GROUP BY group_id;
```

Use `sift.explain_why()` to see the planner's decision for a query.

```sql
SELECT arm, used, slug, reason, action
FROM sift.explain_why($$SELECT group_id, count(*) FROM records GROUP BY group_id$$);
```

Run a query in the current session, then read the index advice for the workload observed in that session. Review the returned DDL before running it.

```sql
SELECT group_id, count(*), sum(value) FROM records GROUP BY group_id;
SELECT reason, ddl FROM sift.suggest_indexes() WHERE relation = 'records'::regclass;
```

An ordered query can use its own projection index. Here `records_col` supplies the compressed base parts.

```sql
CREATE INDEX records_by_value ON records USING sift_proj (value DESC NULLS LAST, id)
  INCLUDE (group_id);
SELECT id, value, group_id FROM records ORDER BY value DESC NULLS LAST, id LIMIT 10;
```

See [TABLES.md](TABLES.md#8-derived-projections-using-sift_proj--sift_preagg) and [SCOPES.md](SCOPES.md#standalone-scope-indexes) for standalone summary indexes.

## 4. Run Exact BM25 Full-Text Search

```sql
SELECT id, body, round(sift.score(ctid)::numeric, 3) AS score
FROM records
WHERE body @@> 'alpha AND beta'
ORDER BY sift.score(ctid) DESC, id
LIMIT 3;

SELECT count(*) FROM records WHERE body @@> 'alpha AND beta';
```

`@@>` supports `AND`, `OR`, `NOT`, `"phrases"`, `prefix*`, `wild?cards`, `/regex/`, and `fuzzy~1`. See [SEARCH.md](SEARCH.md) for the full query language.

## 5. Three Essential Switches

`pg_sift` is designed to work out of the box with defaults. These three settings cover day-one testing and troubleshooting (see [OPTIONS.md](OPTIONS.md) for all settings):

| Setting | Default | When to change it |
|---|---:|---|
| `sift.enable_agg` | `on` | Set `off` in a session to compare results or bypass `SiftAgg` immediately |
| `sift.explain_refusals` | `off` | Set `on` (or use `EXPLAIN (SIFT)` on PG 18+) to see why a query stayed on the heap |
| `sift.backend_cache_kb` | `32768` (32 MB) | Lower for high connection counts; raise for analytical sessions with wide schemas |

## 6. Benchmark on Your Machine and Clean Up

Run the self-contained Docker comparison kit (loads 100,000 rows, verifies answer equality, and prints a comparison table):

```sh
bench/bench kit --rows 200000 --cpus 2 --runs 3
```

Remove the quickstart container when finished:

```sh
docker rm -f -v sift-try
```

`sift.indexes` includes `sift_proj`, `sift_preagg`, and `sift_scope`. Run `SELECT * FROM sift.check();` to verify integrity. Zero rows means the checked relations are sound.

Next steps: [ANALYTICS.md](ANALYTICS.md), [SCOPES.md](SCOPES.md), [TABLES.md](TABLES.md), [SEARCH.md](SEARCH.md), and [OPERATIONS.md](OPERATIONS.md) for `sift.indexes`, `sift.status()`, `sift.health()`, and `sift.activity()`.

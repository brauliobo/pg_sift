# Architecture

Internals of `pg_sift` 6.0: unified Format Major 2 storage (`sift_col` and `sift_table`), two-tier adaptive compression, the 2,048-row SIMD vectorized `Sift Aggregate` engine, the single-pass planner, refusal slugs, `EXPLAIN` labels, and C memory safety.

## 1. On-Disk Storage: Format Major 2

`pg_sift` 6.0 unifies `sift_col` and `sift_table` on Format Major 2. New base relations default to **Format `2.1`**. The reader supports **Format `2.2`**, which covers derived indexes and copy-on-write scope summaries. New fielded BM25 full-text indexes (`sift`) default to **Format `1.10`**, with 64-bit segments, 128-doc BMW, an FST dictionary, and inline write-buffer positions, and the reader supports **Format `1.11`** (pair-journal directory CRC32C headers and Format 11 BM25 segments). With `sift.format_version = '2.0'`, they use **Format `1.9`**, which stores vacuumed field-length totals in fielded segments. Format `1.8` stores field-length totals in write-buffer pages. Earlier BM25 indexes stay on their format and upgrade without rebuilding. Existing Format 2.0 columnar relations preserve their format until upgraded.

```text
Block 0: SiftColMetaPageData (432 B, CRC32C)
  ├── partdir_root_blk ──▶ 2-Level COW PartitionDirectory (SIFT_PT_PARTDIR)
  │                          └── SIFT_PT_PARTLIST ──▶ Immutable SiftPart containers
  │                                ├── SIFT_PT_PARTHDR + TLV Section Directory
  │                                ├── 8,192-row sorted granules (SEC_ZONES, SEC_GRANULES, SEC_DATA)
  │                                ├── SEC_PREAGG / SEC_PREAGG_ROLLUP / SEC_VARIANT_EXC
  │                                ├── COW Deletion Vectors (SIFT_PT_DELVEC + SIFT_PT_PEND_DEL)
  │                                └── O(1) MVCC [min_xid, max_xid] + auto-frozen SEC_VERS
  ├── scope_dir_blk    ──▶ Dynamic COW Scope Directory (SIFT_PT_SCOPEDIR, 507 scopes/page, chained)
  │                          └── SIFT_SEG_SCOPE_META (L0 slices, L1 nodes, L2 roots, 768 B Top-K, MonthMap)
  ├── derived_link_blk ──▶ Linked derived index slot (sift_proj / sift_preagg / sift_scope own files)
  ├── tier_dir_blk     ──▶ Chained COW Tier Directory (SIFT_PT_TIERDIR = 45, 84 refs/page)
  ├── jrnl_blk         ──▶ Key Journal of a connected parent (SIFT_PT_KEYJRNL = 46: a header and 16 record pages, 508 records/page, appended in place)
  └── Block 1: SiftFsmMetaPageData ──▶ 2-Zone Slab Allocator (low-block metadata slab + data extents)
```

### Core Storage Primitives

- **Immutable TLV `SiftPart` containers:** Every part is write-once and verified with CRC32C page checksums. A part holds 8,192-row granules sorted by `key_order` (1..8 columns, encoded into 40-byte big-endian `memcmp` bounds).
- **2-Level COW Manifest:** Partition directories (`SIFT_PT_PARTDIR`) and part lists (`SIFT_PT_PARTLIST`) publish atomically via a single `GenericXLog` metapage swap on Block 0. Readers see consistent snapshots with zero lock contention.
- **2-Zone `SiftFsm` Slab Allocator:** Separates low-block metadata pages from tightly packed data extents (targeting ≥ 95% page utilization), reclaiming obsolete COW pages once `safexid` passes `OldestXmin`.
- **3-Primitive Mutation Lifecycle:**
  1. *Ingest:* Small OLTP batches append to partition-local `SIFT_PT_L0_SLAB` pages; bulk writes (`>= 64` rows/partition or `COPY`) stage in `SiftTxnStage` and flush sorted L0 micro-parts.
  2. *Delete:* Row deletes append to per-part `SIFT_PT_PEND_DEL` logs and fold into immutable COW `SIFT_PT_DELVEC` bitmaps (`sift_dv_mask64`).
  3. *Visibility:* Each part records `[min_xid, max_xid]`. Once `max_xid < OldestXmin`, the part flips all-frozen and drops per-row `SEC_VERS` metadata on compaction.
- **Optional sections for ClickHouse-class scans:** `SEC_KEY_MARKS` (`0x020D`: the first and last composite key of every granule, binary-searched in memory), `SEC_COL_STATS` (`0x020E`: bytes, distinct estimate, and dominant encoding per column, which seed the `PREWHERE` ranking), and `SEC_SCHEMA_DEFAULTS` (`0x0305`: the defaults of columns added later, so `ALTER TABLE ADD/DROP COLUMN` rewrites nothing). None is required to read a part: a reader that does not know one skips it, and a part without it scans as before.
- **`SiftPartDesc` is 312 B.** The 224 B legacy prefix includes the one-byte `level` (`0` micro-part, `1` warm, `2` cold) and `ext_flags` (`REMOTE`, `KEY_MARKS`, `COL_STATS`, `EXPIRED`). A `REMOTE` part has `header_blk = InvalidBlockNumber`; `sift_part_open_desc()` and the byte readers dispatch to its object, so executors never see the difference. The metapage records `SIFT_COMPAT_REMOTE_PARTS` (required to read) and `SIFT_ROCOMPAT_TTL` (required to write) only on a relation that uses the feature.
- **Remote object (`.siftpart`):** `[64 B header][part header image][stream][range table with CRC32C per range][16 B footer]`, addressed with HTTP `Range` requests and no 8 KB page framing.
- **Derived index AMs (`sift_proj`, `sift_preagg`, `sift_scope`):** each derived index is its own PostgreSQL index relation with its own part directory and manifest, linked by `base` dependency and base part/DV generations (`SiftDerivedLedger`), maintained via PostgreSQL DDL (`CREATE INDEX`, `REINDEX`, `DROP INDEX`) and `VACUUM`/`sift.maintain`; a stale link falls back to reading the base.
- **Dynamic Scope Directory (`SIFT_PT_SCOPEDIR`):** Replaces fixed metapage scope slots with a chained COW page list (507 scopes per 8 KB page, no on-disk ceiling), storing zero extra pages when an index has no scopes.

## 2. Two-Tier Adaptive Compression

- **Tier 1 — Hot L0 (Write-Optimized):** Minimal-CPU encoding for `SIFT_PT_L0_SLAB` and L0 micro-parts to keep OLTP `INSERT` WAL ≤ 220 B/row.
- **Tier 2 — Cold L1/L2 (Analytics-Optimized):** Vertical SIMD bitpacking, Frame-of-Reference (`FOR`), `DELTA`, `RLE`, scaled integers, `ALP` floats, `FSST` string compression, and `LZ4`/`ZSTD` frame compression.
- **Chunked Streamed Dictionaries (`SEC_DICTS`):** Supports dictionary entries up to 1,024 bytes and flushes self-contained, CRC32C-verified dictionary chunks under `SiftMemTracker` pressure instead of failing at 64 MiB.
- **Connected Parent-Child Protocol (`connect`):** A parent index keeps a key journal (Format 2.0: `SIFT_PT_KEYJRNL` pages named by the metapage, WAL-logged like every page; Format 1: the tombstone log). Each `UPDATE` or `DELETE` of the parent table appends the key of the version it ended through the `track_changes` row trigger, each insert counts its rows; a record carries the transaction id, so an aborted writer leaves nothing a reader counts. In Format 1 a dimension map is stamped with the lineage of the journal and the `xmin` it was read under, and a later statement shares it when the journal vouches for its snapshot (lineage, trim, completeness of the triggers) and no key changed or row came in since; the Format 2.0 journal answers the same questions (`col/am/conn_route.h`), and the Format 2.0 aggregate (`Sift Aggregate`, `agg/dim_cache.c`) keeps the table of a star dimension that is a plain scan of a journaled parent, backend local under the cache budget of `core/cachebudget.h`, stamped before it is read and asked again after it: a statement reads it as kept when the journal vouches for its snapshot and no row came in and no key changed since, and a write of the parent (committed since the stamp, or the statement's own transaction's), an invalidation of the `pg_class` row of the table or its index, a row level security table, another user or a filter that is not immutable make it read the plan. A full record page is emptied and its trim says up to which transaction its records went; VACUUM and `sift.maintain()` drop the records of aborted and aged transactions. A Format 1 child keeps the per-row found flag of each connection (up to 32); a Format 2.0 child keeps none and joins through the parent lookup the journal vouches for.

## 3. 2,048-Row SIMD Vectorized Execution (`Sift Aggregate`)

`Sift Aggregate` operates directly on decoded 2,048-row column vectors (`SiftVec`) with bit-packed null masks across `AVX-512`, `AVX2`, `NEON`, and `scalar` kernels (selectable via `sift.simd`, bit-exact across all ISAs):

- **Native fixed-width types:** `SiftI128` (exact 128-bit `NUMERIC` arithmetic), `SiftUuid16` (16-byte `UUID`), and 16-byte `SiftStrView` (inline length + 4-byte prefix + pointer) eliminate PostgreSQL `Datum` boxing overhead inside inner loops.
- **Zero-heap-I/O JSONB variant exceptions:** Mismatched JSONB types on shredded paths spill into a per-granule `SEC_VARIANT_EXC` stream instead of forcing heap page fetches or invalidating clean granules.
- **64-Byte Cache-Line Salted Hash Table:** Group keys hash into a compact SwissTable-style open-addressed table (`SiftAggSlot64`) bounded strictly by `work_mem * hash_mem_multiplier`, spilling cleanly by hash partition when `SiftMemTracker` hits `SIFT_MEM_SOFT`.
- **2-Phase Radix-Partitioned Parallel Merge:** Parallel workers aggregate into thread-local hash tables, radix-partition partial states by group hash, and merge disjoint partitions in parallel — delivering ≥ 3.0× 4-worker scaling on high-cardinality `GROUP BY` and `count(DISTINCT)`.
- **Floating-point determinism:** By default (`sift.agg_exact_float = off`), the `float8` `sum` and `avg` of a Format Major 2 scan keep the three top 26-bit bins of every number they add as integer sums, so the answer has the same bits for any order of the rows and any number of workers (it can differ from the heap's row-order sum in the last digit); a sum of finite numbers that overflows raises `22003` as PostgreSQL's does. Enable `sift.agg_exact_float = on` for the row-order sum of one process.

## 4. Single-Pass Planner and Cost Model

- **Single-pass planning (< 2 ms):** The planner hook inspects each query block once (exactly one `standard_planner()` call) and prices candidate `Sift Aggregate` paths with a 5-parameter cost model (granules read, pre-agg hits, hash groups, lookup build, parallel merge).
- **Exactness invariant:** Any query shape `Sift Aggregate` cannot prove semantically equivalent to PostgreSQL's native plan is refused cleanly with a stable refusal slug and executes on PostgreSQL's own planner.

### Refusal Slugs

Inspect refusals with `SET sift.explain_refusals = on`, `EXPLAIN (SIFT)` (PG 18+), or `SELECT * FROM sift.explain_why(query);`. The reason of an arm names, in parentheses, the expression of the statement it refused (a key, an aggregate) or the capability its format lacks. List all slugs with `SELECT * FROM sift.refusal_slugs();`.

<!-- refusals:start -->
| Slug | Class | Reason | Action |
|---|---|---|---|
| `other` | semantic | the shape is not one the aggregate pushdown proves, and no more specific reason is recorded | Try a simpler form of the statement (one table, a plain GROUP BY) to find the part that is refused, and report the statement if it should be accepted. |
| `no_source` | semantic (by design) | no sift_col index or sift_table covers the table | Create a columnar index: CREATE INDEX ON <table> USING sift_col (<filter_and_group_cols>); |
| `where` | semantic | a condition of the WHERE or ON clause is not one the scan can test | Test a column of the index with a comparison, IN, BETWEEN, LIKE or IS NULL, or add the column or expression the condition reads to the sift_col index. |
| `aggregate` | semantic | an aggregate, or its FILTER, DISTINCT or ORDER BY, is not one the scan computes | Use aggregates supported by SiftAgg (see docs/AGG.md) without the unsupported clause, or compute the remaining aggregates in an outer query. |
| `key` | semantic | a GROUP BY key, a grouping set or an output of the statement is not one the scan computes | Group by columns of the index or expressions of them (date_trunc, date_bin, arithmetic), and compute the other outputs in an outer query. |
| `jsonb` | semantic | the statement reads both the JSON type and the value of a key, and the leaf of the key cannot hold the values of the other types its type test leaves out | Test the type in the WHERE clause (jsonb_typeof(doc -> 'k') = 'number'), whose scan keys drop the other rows before the value is read. |
| `json_order` | semantic | a cast of a JSON value that can raise would run for a row the normal plan tests first and drops | Guard the cast with a type test of the same key (jsonb_typeof(doc -> 'k') = 'number'), or declare the path with the type it is cast to. |
| `format` | semantic | the format of the index or sift_table lacks a capability the statement needs | Rebuild the index or sift_table in the current format (REINDEX, VACUUM FULL), or compute the part the detail names in an outer query. |
| `scope` | semantic | a join to the scope relation of a scope index is not one the scope read proves equal to the join: the join runs as written | Join the scope relation by its declared member column to the declared column of the table, bind its scope key with an equality or an IN list of constants or parameters, and read no other column of it; the detail names what differs. |
| `topn_shape` | semantic | the ORDER BY with LIMIT is not over the scanned table's columns with a condition the scan tests | ORDER BY columns of the scanned table with a WHERE filter the scan tests, followed by LIMIT; compute DISTINCT, set operations and windows that are not aggregates over the whole set in an outer query. |
| `cost` | semantic (by design) | the normal plan is estimated cheaper than the scan | None needed, the normal plan is estimated cheaper (compare scan_cost vs normal_cost); run ANALYZE <table> if row estimates are stale. |
| `join` | semantic | the statement joins more tables than the scan looks up, or joins them in a way it does not | Join the fact table to at most 16 small tables, each on equalities of its keys, or aggregate the rest of the join in an outer query. |
| `two_arms` | semantic | the arms of the two level aggregate are not UNION ALL branches of aggregates over one scan, each grouped by a unique row id | Write the arms as UNION ALL branches of aggregates over one scan, each grouped by a unique row id. |
| `window_first` | semantic | the first rows of each group, asked with a window function (rn = 1, rn <= N), are not the one window of a sub-select the scan computes | Ask the first rows of each group with one window (row_number(), rank() or dense_rank() OVER (PARTITION BY .. ORDER BY ..)) in the sub-select, and compute the others in an outer query. |
| `predicate` | semantic | the query does not imply the predicate of the derived or base index | Include the partial index predicate in the query's WHERE clause, or build an index that covers the rows requested. |
| `unlinked` | semantic | the derived index has no usable stored parts for its base | Run sift.maintain on the derived index to populate or refresh it. |
| `detached` | semantic | the derived index has no usable columnar base | Create or identify a covering Format 2 sift_col index, bind it with ALTER INDEX SET (base = ...), and run sift.maintain. |
| `stale` | semantic | the stored parts belong to an earlier base or index definition | Run sift.maintain on the derived index to rebuild its stored parts. |
| `serializable` | semantic (by design) | the stored summary cannot cover the scan under SERIALIZABLE | Keep SERIALIZABLE to use the regular plan, or use READ COMMITTED if the query can use that isolation level. |
| `tracking_unsealed` | semantic (by design) | the base index has no current delete tracking seal | Enable track_changes on the base index and run sift.maintain on it. |
| `snapshot` | semantic (by design) | the stored summary is unavailable to this snapshot | Start a new transaction to use a newer snapshot. |
| `staged` | semantic (by design) | the stored summary cannot cover this transaction's staged writes | Commit the writes before reading the stored summary. |
| `derived_shape` | semantic | the query does not match the stored order, grouping, measures or lookup keys | Inspect the index definition and use its ordering, grouping, measures or lookup keys, or build a derived index for the query. |
| `no_matching_cube` | semantic (by design) | no stored cube covers the requested window or grain | Add a derived summary matching the query window or grain. |
| `group_memory` | semantic (by design) | the groups do not fit the memory of a hash aggregate, and the spill of their partial states makes the scan dearer than the normal plan | None needed, the normal plan spills for less; raise work_mem or hash_mem_multiplier to hold the groups in memory. |
<!-- refusals:end -->

### `EXPLAIN` Labels

For each reported resource, `Path ID` identifies the phase variant and `Owner ID` identifies the registered site responsible for the resource.
`Measurement State` distinguishes a measured value (including zero) from an unavailable or incomplete reading.
`Bound State` indicates whether the bound is finite, pending, unbounded, observed only, or undeclared.

`EXPLAIN (ANALYZE, SIFT)` (PostgreSQL 18+) and `EXPLAIN (ANALYZE)` report execution counters across `Sift Aggregate`, `Sift BM25 Search`, and `Sift Top-N`:

- **Plan & index state:** `Index`, `Sift`, `Sift Index State`, `Sift Segments`, `Sift Buffered Rows`, `Sift Refusal`, `Candidate`, `Candidate Index`, `Arm`, `Slug`, `Reason`, `Scan Cost`, `Normal Cost`, `Linked Row Ratio`, `SIMD`, `Search Work`, `Name`, `Text Index`
- **Column & granule I/O:** `Units`, `Units Pruned`, `Units From Pre-aggregates`, `Units Net Of Dead Rows`, `Units With Dead Rows Scanned`, `Units Scanned By Cost`, `Units Read Without Filters`, `Units Reread From Heap`, `Units With Exceptions Scanned`, `Units Answered After Subtracting Exceptions`, `Units Without The Rollup`, `Units Without The Sketch`, `Units Pruned By Set Summary`, `Units From Point Directory`, `Units Filtered By Sorted Run`, `Storage Units Answered From Ordered Run Heads`, `Units Read By Sorted Run`, `Rows`, `Rows Scanned`, `Tuples Aggregated`, `Rows Read`, `Rows Decided By The Log`, `Rows From Point Lookups`, `Heap Fetches`, `Heap Pages`, `Heap Checks`, `Rows Vetted By Heap`, `Rows Reread From Heap`, `Partitions Considered`, `Partitions Removed`, `Superunits`, `Dense Chunks`
- **Grouping & distinct:** `Strategy`, `Group Key`, `Grouping Sets`, `Group Order`, `Aggregates`, `Groups`, `Group Finalization`, `Group Partitions`, `Group Passes`, `Group Pass Restarts`, `Group Hash Table Spills`, `Group Output Batches`, `Batch Input`, `Direct Batches`, `Input Rows`, `Distinct Counts`, `Distinct Row Key`, `Distinct Pairs`, `Distinct Values Per Sort Key`, `Distinct Sets Spilled`, `Distinct Chunks Merged`, `Ordered Distinct Abandoned`, `Superblocks Read In Key Order`, `Ordered Sets Flat`, `Ordered Sets Spilled`, `Approximate Distinct`, `Grouping Sets Derived From Finer Groups`, `Combo Caches Restarted`, `Intermediate Group Key`, `Intermediate Groups`, `Input Aggregate Count`, `Streamed Arms` (arms folded from a shared list scan as each fact finishes), `Stored Preaggregate Arms` (arms that consumed a standalone preaggregate)
- `Bridge Budget` reports each parallel participant’s share of half of `work_mem`, in bytes, for the bridge between search and column scans.
- `Disjoint Arms` counts the two-level aggregate arms whose outer groups were folded independently.
- **Filters & joins:** `Pushed Filter`, `Shared Filters`, `Join Key Filter`, `Join Key Values Pushed`, `Pushed Source Filters`, `Type Pushed Source Filters`, `Wide Pushed Source Filters`, `Lookup Work`, `Lookup Joins`, `Lookup Rows Loaded`, `Lookup Rows Read`, `Lookup Rows Shared`, `Lookup Load Time`, `Lookup Column Loads`, `Lookup Index Scans`, `Lookup Heap Fetches`, `Lookup Heap Reason`, `Lookup Pages All Visible`, `Lookup Hint`, `Lookup Rows Classed`, `Lookup Class Workers`, `Cached Lookup Tables`, `Shared Lookup Tables`, `Shared Dictionary Cache`, `Dimension Maps Built`, `Dimension Maps Shared`, `Semi Lookup Tables`, `Semi Lookup Table Size`, `Join Key Filters`, `Join Key Passes`, `Join Text Filters`, `Parent Index Leaf Reads`, `Parent Heap Fetches`, `First Row Lookups`, `First Row Lookup Tables`, `First Row Keys Differ`, `Lookup Existence Proofs`, `Lookup Proof Fallback`, `Lookup Keys Requiring Verification`, `Child Blocks Prefetched`, `Child Direct Probes`, `Child Probe Leaves`, `Child Probe Heap Fetches`, `Child Probe Index Only Entries`, `Child Probe Upper Pages Pinned`, `Expansion`, `Expanded Value Source`, `JSONB Fields Read`
- **Pre-aggregates & Top-N:** `Pre-aggregates`, `Pre-aggregate Dims`, `Pre-aggregate Measures`, `Pre-aggregate Rollup`, `Rollup Refresh Queued`, `Sort Key`, `Presorted Key`, `Row Bound`, `Row Bound Source`, `Group Bound`, `Top-N Candidate Rows`, `Top-N Sorted Rows`, `Top-N Restarts`, `Ordered Read`, `Top-N Units By Order Code`, `Order`, `Read Order`, `Group Sort Key Count`, `Includes Ties`, `Groups Dropped By Top-N`, `Superblocks Skipped By Top-N`, `Units Read From Their Ends`, `Sort Method`, `Sort Fallback`, `Sort Algorithm`, `Sort Space Type`, `Sort Space Used`, `Prefix Sort Keys`, `Tie Groups`, `Sort Memory`
- **Scopes:** `Scope Index`, `Summary Coverage`, `Scope Key`, `Scope Keys From`, `Scope Key Count`, `Scope Row Matching`, `Scope Columns`, `Scope Fallback`, `Remaining Scope Filter`, `Scope Units`, `Scope Units Read`, `Scope Storage Units Skipped`, `Scope Entries Read`, `Scope Changed Keys`, `Scope Patched Keys`, `Scope Patched Rows`, `Scope Patched Units`, `Scope Dedupe Keys`, `Scope Members Listed`, `Scope Members`, `Scope Group Key`, `Scope Delta Rows`, `Scope Granules Kept`, `Scope Granules Total`, `Scope Route`; with `EXPLAIN (ANALYZE, SIFT)`: `Scope Summary Work` (`Slice Fallback Reason`), `Scope Caches` (`Bypass`), `Heap Checks`, and for a member scan `Granules Scanned`, `Granules Pruned By Zone Map`, `Granules Pruned By Skip Index`, `Serial Because`
- **Hybrid scans (`Sift Hybrid Scan`, `Sift Hybrid Aggregate`):** `Search Strategy`, `Adaptive Strategy`, `Columnar Access`, `Columnar Source`, `Candidate Row Batches`, `Candidate Tuple IDs`, `Candidate Rows Read`, `Exact Candidate Pages`, `Lossy Candidate Pages`, `Candidate Point Lookup`, `Empty Candidate Set`, `Granules Considered`, `Granules Skipped`, `Rows Probed`, `Rows Returned`, `Heap Rechecks`, `Lossy Candidate Rechecks`, `Pushed Filter`, `Storage Parts Skipped`, `Rows Aggregated`, `Rows Checked Against Heap`, `Heap Recheck All Candidates`, `Read Heap Rows Directly`, `Grouping Method`
- **Aggregate Source:** `PostgreSQL` indicates that a numeric cast over a shredded integer path needed PostgreSQL evaluation because the stored integer leaf could not represent every input.
- **Projections:** `Derived Index`, `Projection Parts Used`, `Projection Parts Sought`, `Projection Parts Subtracted`, `Base Parts Read`, `Base Rows Read`, `Projection Granules Read`, `Projection Granules Skipped`
  In `EXPLAIN (FORMAT JSON)`, `Derived Index` names the standalone index on the projection scan node. `Projection Parts Used` gives the stored part count in a plan and the actual part count under `ANALYZE`. The `base_rows_rescanned` counter in `sift.stats(local => true)` records compressed rows decoded to build or refresh derived parts. A projection on a heap depends on its covering columnar index, so dumps restore the base first. `ALTER INDEX ... SET (base = 'index_name')` changes that dependency. With `base = 'auto'`, a restricted drop can move it to another covering base. A pinned base or the last covering base requires `CASCADE` to drop while the projection depends on it.
- **Fused pipelines, star joins and GPU:** `Aggregates Sharing Scan`, `Shared Scan Keys`, `Shared Scan Role`, `Shared Rows Checked For Visibility`, `Lookup Relation Count`, `Lookup Passes`, `Shared Lookup Relations`, `Join Type`, `Scope Source`, `GPU Storage Parts`
- **Window (`Sift Window`):** `Window Regroup Spilled` indicates that the partition and window order keys shared an external sort.
- **DISTINCT ON (`Sift Distinct On`):** `Distinct On Key Count`, `Order Key Count`, `Rows Read`, `Groups`, `Rows Spilled`, `Spill Passes`, `Worker Row Bound`
- **Parallelism:** `Workers Planned`, `Workers Launched`, `Workers Priced For`, `Parallel Strategy`, `Parallel Restriction`, `Groups Split By`, `Rows Split By`
- **BM25 Search (`Sift BM25 Search`):** `Query`, `Search Condition`, `Index Searches`, `Ranking Searches`, `Candidate Rows`, `Blocks Scored`, `Blocks Skipped`, `Superblocks Scanned`, `Candidate Limit Hint`, `Included-Column and Join Tests`, `Score Filter`, `Key Passes`, `Filter Mask`, `Filter Mask Match Threshold`, `Filter Mask Match Cap`, `Filter Superblocks`, `Exact Filter Pages`, `Lossy Filter Pages`

- **As-of joins:** `Match Direction`, `Strict Match`, `Fact Rows`, `Lookup Rows Read`, `Rows Matched`.
- **Execution:** `Storage Parts`, `Granules`, `Search and Columnar Work`, `Scope Work`, `Execution`, `Parallel Work`, `I/O and Memory`, and `Execution Fallback`.

## 5. C Memory Safety and Verification

Because `pg_sift` decodes on-disk bytes inside the PostgreSQL server process, corrupt data must always become a clean `ERRCODE_DATA_CORRUPTED` (`XX001`/`XX002`) error rather than an out-of-bounds read or write:

- **Length-checked `SiftSpan` decoders (`src/core/span.h`):** Every stored offset, length, and varint passes through a bounds-checked span before allocation (validate-before-allocate).
- **Hardened release builds (`SIFT_HARDEN=pkg`):** Release `.deb`/`.rpm`/AUR packages compile with `-fstack-protector-strong`, stack-clash protection, CET/branch protection, `-fstrict-flex-arrays=3`, `_FORTIFY_SOURCE=3`, and full RELRO (< 0.3% CPU overhead).
- **Continuous sanitizer & fuzz verification:** CI runs ASan/UBSan (`SANITIZE=1`), trap UBSan (`SIFT_HARDEN=1`), Valgrind memcheck, libFuzzer decoder targets (`scripts/run/fuzz.sh`), differential query fuzzers (`test/fuzz/`), PostgreSQL `--enable-cassert` builds with `CATCACHE_FORCE_RELEASE` and `debug_discard_caches = 1`, and automated backend leak detection (`scripts/mem/leakcheck.sh`).

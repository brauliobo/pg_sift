/*
 * core/limits.h - the registry of the fixed limits of the extension: one table, SIFT_LIMITS, read by the generator of docs/LIMITS.md
 * (scripts/gen/limits.sh), by scripts/check-limits.sh (a *_MAX_* or *_LIMIT* macro of src/ has a row or a reason to have none) and, in a
 * SIFT_TESTING build, by the setting sift.test_limits = 'id=value,...', which lowers a limit so that a test reaches it on a few rows.
 *
 * A row names a limit; it does not define it: value is the macro of its header (core/limits.c includes the headers), or the literal of a
 * macro that is private to a .c file or of a number that has no macro yet (macro "-"); check-limits.sh compares such a literal with the
 * #define. Columns:
 *   id        the name in sift.test_limits and in sift._test_limits()
 *   macro     the macro it mirrors, "-" if there is none
 *   file      where it is defined or checked, from src/
 *   value     the default, a constant expression
 *   unit      what the value counts
 *   what      the row of docs/LIMITS.md
 *   behaviour what the user sees at the limit: a normal plan (and its slug), an option rejected, an error
 *   setting   the setting or option that changes it, "-" if none
 *   hooked    1 when the code reads the limit through sift_limit(id, default), so sift.test_limits can lower it; 0 until the work that needs it
 *             wires the site (the setting refuses an id that is not hooked: a lowered limit that nothing reads would pass a test for the wrong reason)
 *
 * To lower a limit in a test: add or edit its row, replace the use at the site by sift_limit(id, MACRO) and set hooked to 1. A limit read in a
 * loop is read once before it. Outside a SIFT_TESTING build sift_limit(id, MACRO) is MACRO itself: no array, no setting, and a portable file
 * (portable.list) can use it. A limit that work_mem or another setting gives (the row shows its default) is read through sift_limit_or(id, derived):
 * the setting's value, unless a test lowered the limit.
 */
#ifndef SIFT_LIMITS_H
#define SIFT_LIMITS_H

#include <stdint.h>

#define SIFT_SEC_DECOMP_MAX 135266304
#define SIFT_DROP_PAGE_EVENTS 1024
#define SIFT_ROUTE_MEMO_MAX 256

#define SIFT_LIMITS(X) \
	X(route_memo_entries, "SIFT_ROUTE_MEMO_MAX", "core/limits.h", SIFT_ROUTE_MEMO_MAX, "entries", \
	  "entries cached per cross-cycle scope route memo table before reset", "the memo table resets and recomputes on the next lookup", "-", 1) \
	X(retry_tries, "-", "core/ffi.h", 64, "attempts", "optimistic writes and reads", "serialization failure", "-", 1) \
	X(chain_tries, "-", "core/ffi.h", 1048576, "versions", "row version traversal", "serialization failure", "-", 1) \
	X(scope_batch_granules, "SLOT_BATCH_MAX_GRANS", "col/f2/tier/ffi.h", SLOT_BATCH_MAX_GRANS, "granules", \
	  "granules in a scope payload batch", "split the batch", "-", 1) \
	X(scope_batch_bytes, "SLOT_BATCH_MAX_BYTES", "col/f2/tier/ffi.h", SLOT_BATCH_MAX_BYTES, "bytes", \
	  "scope payload batch target after the first record", "start another batch", "-", 1) \
	X(tourn_k, "SIFT_TOURN_MAX_K", "agg/two/ffi.h", SIFT_TOURN_MAX_K, "rows", \
	  "LIMIT plus OFFSET of a Top-N tournament", "a larger tournament is rejected", "-", 1) \
	X(topn_frontier, "SIFT_TOPN_FRONTIER", "agg/two/ffi.h", SIFT_TOPN_FRONTIER, "tokens", \
	  "declared Top-N frontier window", "page sibling descriptors at the declared boundary", "-", 1) \
	X(bm25_merge_inputs, "MAX_MERGE_FANIN", "bm25/runs.h", MAX_MERGE_FANIN, "segments", \
	  "inputs to one BM25 merge", "select a smaller group", "-", 1) \
	X(merge_fanin, "MERGE_MAX_FANIN", "col/f1/ffi.h", 64, "segments", \
	  "segments a step of a merge of sift_col segments opens at once (fewer when maintenance_work_mem holds fewer inputs of 192 kB)", "the step merges the cheapest window of them; a forced merge goes on in passes", "maintenance_work_mem", 1) \
	X(skip_pending, "GORD_PEND_MAX", "rust/crates/sift-pg-f1/src/amscan/ord_merge/skip.rs", 1048576, "entries", \
	  "the entries an OFFSET over a global order leaves to the heap to confirm, and the entries of one group of an order read group after group that it checks at once (12 bytes each); a longer one is walked", \
	  "the entries the skip leaves are read one by one, as without the skip (the rows are the same)", "-", 1) \
	X(gord_seek_pct, "SIFT_CGORD_SEEK_MAX_PCT", "rust/crates/sift-pg-table/src/col/gorder/chunks.rs", 115, "percent", \
	  "the bytes a seekable chunk of an order array (a fence key every 32 entries) may take, against the plain chunk of the same entries: the writer keeps the seekable form of a chunk up to this; 0 writes none", \
	  "the chunk is written plain and read by the old walk (the rows are the same)", "-", 1) \
	X(gord_pos_pct, "SIFT_CGORD_POS_MAX_PCT", "rust/crates/sift-pg-table/src/col/gorder/chunks.rs", 75, "percent", \
	  "the bytes a positional chunk of a grouped order array (its entries as positions in the plain order of the leaf, read through it) may take, against the other form of the same entries: the writer keeps the positional form of a chunk up to this; 0 writes none", \
	  "the chunk keeps the keys and addresses of its entries (the rows are the same)", "-", 1) \
	X(gord_pos_gap, "SIFT_CGORD_POS_MAX_GAP", "rust/crates/sift-pg-table/src/col/gorder/chunks.rs", 1024, "entries", \
	  "the mean distance between the positions of a group in a chunk of a grouped order array that the writer keeps positional (as many entries as two chunks of the plain order): farther apart, each entry a scan reads is in a chunk of the plain order of its own", \
	  "the chunk keeps the keys and addresses of its entries (the rows are the same)", "-", 1) \
	X(gord_mem_rows, "SIFT_CGORD_MEM_MAX", "col/f1/portable.h", SIFT_CGORD_MEM_MAX, "rows", \
	  "rows a top-N, range or count by an order array sorts in memory for one source: the write buffers' and those of the segments the overlays left without the array (a text key under a locale: at least 16,384 or 8 for each row wanted)", \
	  "the scan reads the units, and the planner prices no walk of the array (the rows are the same)", "-", 1) \
	X(gord_free_rows, "SIFT_CGORD_FREE_MAX", "col/f1/portable.h", SIFT_CGORD_FREE_MAX, "rows", \
	  "rows of the segments that keep no order array of a leaf (the overlays written lean) that a top-N, range or count by the array of the leaf decodes and sorts in memory once for the backend (the first scan; the next find the order kept)", \
	  "the scan reads the units, and the planner prices no walk of the array (the rows are the same)", "-", 1) \
	X(layout_leaves, "SIFT_COLSRC_MAX_LEAVES", "col/f1/ffi.h", SIFT_COLSRC_MAX_LEAVES, "leaves", \
	  "leaves of the layout of one scan", "normal plan", "-", 1) \
	X(merge_disk_peak, "-", "col/f1/ffi.h", 2, "times the live index", \
	  "disk the index needs while a merge or a rewrite runs: the output is written before the inputs are freed (measured 2.02, 1.86 and 2.07 times the live index), and the next VACUUM gives the end of the file back", "the step fails with PostgreSQL's disk-full error before it replaces a segment", "-", 0) \
	X(col_leaves, "SIFT_COL_MAX_COLS", "col/col.h", SIFT_COL_MAX_COLS, "leaves", \
	  "leaf slots of a sift_col index of format major 1 and columns of a sift_table of format major 1 (127 are usable)", "CREATE INDEX, CREATE TABLE or ALTER TABLE rejected", "-", 1) \
	X(f2_leaves, "SIFT_F2_MAX_COLS", "col/col.h", SIFT_F2_MAX_COLS, "leaves", \
	  "leaf slots (columns and shredded jsonb paths) of a sift_col index of format major 2", "CREATE INDEX rejected", "-", 1) \
	X(tbl_f2_columns, "SIFT_TBL_F2_MAX_COLS", "col/col.h", SIFT_TBL_F2_MAX_COLS, "columns", \
	  "columns of a sift_table of format major 2 (the 1,600 of PostgreSQL)", "CREATE TABLE or ALTER TABLE rejected", "-", 1) \
	X(string_bytes, "SIFT_COL_MAX_VALUE", "col/col.h", SIFT_COL_MAX_VALUE, "bytes", \
	  "one string value of a column leaf", "ERROR 54000 at build or merge", "-", 1) \
	X(unit_bytes, "SIFT_COL_UNIT_MAX_BYTES", "col/col.h", SIFT_COL_UNIT_MAX_BYTES, "bytes", \
	  "string bytes of one leaf in one column unit", "the values after it are stored as overflow and read from the heap (NOTICE)", "-", 1) \
	X(unit_rows, "SIFT_COL_UNIT_MAX_ROWS", "col/col.h", SIFT_COL_UNIT_MAX_ROWS, "rows", \
	  "rows of one column unit (256 heap pages)", "a new unit starts", "-", 1) \
	X(dict_entry, "SIFT_COL_DICT_MAX_ENTRY", "col/col.h", SIFT_COL_DICT_MAX_ENTRY, "bytes", \
	  "longest string that is a dictionary entry", "the unit stores its strings inline", "-", 1) \
	X(dict_bytes, "SIFT_COL_DICT_MAX_BYTES", "col/col.h", SIFT_COL_DICT_MAX_BYTES, "bytes", \
	  "one segment dictionary", "the unit stores its strings inline", "-", 1) \
	X(owner_run, "OWNER_RUN", "rust/crates/sift-f2-manifest/src/owners_ops.rs", 256, "edits", \
	  "packed slot changes per sorted run", "merge runs from temporary files", "-", 1) \
	X(par_build_rows, "PAR_BUILD_ROWS", "rust/crates/sift-pg-f1/src/build/pg/par_build.rs", 150000, "rows", \
	  "rows a participant of a parallel CREATE INDEX of a sift_col index takes at the least (a worker is launched for each further 150,000 rows of the table)", \
	  "fewer workers are launched, down to the build of the leader alone: one segment", "max_parallel_maintenance_workers, the parallel_workers option of the table", 1) \
	X(pre_census_units, "-", "rust/crates/sift-pg-f1/src/root/rel_cache.rs", 16, "units", \
	  "units of each segment of an index whose pre-aggregate sections its census counts (spread over the segment)", \
	  "the share of the units that hold a section is that of the units counted; a segment of fewer units is counted whole", "-", 1) \
	X(dict_lookup_min, "CDICT_LOOKUP_MIN", "rust/crates/sift-pg-f1/src/seg_write/mod.rs", 1024, "strings", \
	  "strings a segment dictionary needs before it is written in blocks (and with the codes in byte order for a lookup structure), so that a fetch or a lookup reads it in place (column format minor 14)", \
	  "the dictionary is written in the compact form and a fetch or a lookup loads it whole", "dict_lookup option", 1) \
	X(dict_tsig_min, "CDICT_TSIG_MIN_KB", "rust/crates/sift-pg-f1/src/seg_write/dict.rs", 1024, "kB", \
	  "bytes of the strings a segment dictionary in blocks needs before it is written with a trigram signature of each block, once the dictionary of its leaf, scaled to the index, no longer fits the parsed ones a backend keeps (dict_cache_kb), so that a substring test reads the blocks that may hold the part and not all of them (column format minor 29)", \
	  "no signature: a substring test reads every block of the dictionary", "-", 1) \
	X(lst_min_units, "LST_MIN_UNITS", "rust/crates/sift-pg-f1/src/seg_write/mod.rs", 64, "units", \
	  "units a segment needs before it keeps its leaf statistics after its sections, so that a plan reads a few pages of it, not the zone arrays of every leaf", \
	  "no statistics block: the plan reads the zone arrays of the segment (a few pages)", "-", 1) \
	X(mirror_bytes, "SEG_MIRROR_BYTES", "rust/crates/sift-pg-f1/src/seg_write/finish.rs", 6144, "bytes", \
	  "bytes of the header page of a segment that keep a copy of the small structures a plan and a first read of the segment open (the schema and the unit directory, the point directories, the order headers, the headers of the pre-aggregates), so that they cost no pages of their own", \
	  "no copy: each of them is read from its own page of the segment", "-", 1) \
	X(lst_share_div, "LST_SHARE_DIV", "rust/crates/sift-pg-f1/src/seg_write/finish.rs", 33, "1/n of a segment", \
	  "the share of its segment a leaf statistics block may take: a segment whose block would take more than 1/n of its bytes (3% at 33; units of a few rows and many leaves) keeps none", \
	  "no statistics block: the plan reads the zone arrays of the segment", "-", 1) \
	X(int_digits, "SIFT_COL_MAX_SCALE", "col/col.h", SIFT_COL_MAX_SCALE, "digits", \
	  "precision of a numeric the integer leaf class holds exactly", "the wide leaf class holds it", "-", 1) \
	X(wide_digits, "SIFT_COL_MAX_WIDE_SCALE", "col/hll.h", SIFT_COL_MAX_WIDE_SCALE, "digits", \
	  "precision of a numeric in a wide leaf", "ERROR 54000 at build or merge", "-", 1) \
	X(cube_dims, "SIFT_PAGG_MAX_DIMS", "col/f1/portable.h", SIFT_PAGG_MAX_DIMS, "dimensions", \
	  "dimensions of the cube of an index", "option rejected at CREATE or ALTER INDEX", "cube option", 1) \
	X(rollup_dims, "SIFT_PAGG_MAX_RDIMS", "col/f1/portable.h", SIFT_PAGG_MAX_RDIMS, "dimensions", \
	  "dimensions of one rollup", "option rejected at CREATE or ALTER INDEX", "rollup option", 1) \
	X(rollups, "SIFT_PAGG_MAX_ROLLUPS", "col/f1/portable.h", SIFT_PAGG_MAX_ROLLUPS, "rollups", \
	  "rollups of one index", "option rejected at CREATE or ALTER INDEX", "rollup option", 1) \
	X(cube_measures, "SIFT_PAGG_MAX_MEAS", "col/f1/portable.h", SIFT_PAGG_MAX_MEAS, "measures", \
	  "measures of a cube or rollup", "option rejected at CREATE or ALTER INDEX", "cube option", 1) \
	X(cube_groups, "SIFT_PAGG_DEF_GROUPS", "col/f1/portable.h", SIFT_PAGG_DEF_GROUPS, "groups", \
	  "groups of a default cube dimension in one unit", "the unit has no histogram for the dimension (it is scanned)", "-", 1) \
	X(calendar_groups, "SIFT_PAGG_CAL_GROUPS", "col/f1/portable.h", SIFT_PAGG_CAL_GROUPS, "groups", \
	  "groups of a calendar dimension (days, else months, else years) in one unit", "the unit tries the next grain, then has no histogram for the dimension (it is scanned)", "-", 1) \
	X(explicit_groups, "SIFT_PAGG_CUBE_GROUPS", "col/f1/portable.h", SIFT_PAGG_CUBE_GROUPS, "groups", \
	  "groups of a dimension of an explicit cube(...) in one unit", "the unit has no histogram for the dimension (it is scanned)", "cube option", 1) \
	X(rollup_tuples, "SIFT_PAGG_ROLLUP_TUPLES", "col/f1/portable.h", SIFT_PAGG_ROLLUP_TUPLES, "tuples", \
	  "tuples of an explicit rollup in one unit", "the unit has no rollup (it is scanned)", "rollup option", 1) \
	X(set_keys, "SIFT_CSET_LIMIT", "col/f1/ffi.h", SIFT_CSET_LIMIT, "keys", \
	  "distinct keys of a column of key_columns a unit keeps exactly in a summary, a bloom filter beyond", "a filter instead of the keys", "-", 1) \
	X(set_keys_max, "SIFT_CSET_LIMIT_MAX", "col/f1/ffi.h", SIFT_CSET_LIMIT_MAX, "keys", \
	  "distinct keys of a stored exact summary", "the summary is a bloom filter", "-", 1) \
	X(presence_pct, "SIFT_CSET_PRES_PCT", "col/f1/ffi.h", SIFT_CSET_PRES_PCT, "percent", \
	  "share of a unit's bytes the key lists and bitmaps of all its key_columns may take together", "a column past the share has no key list or bitmap in the unit (it is scanned)", "key_columns option", 1) \
	X(super_fan_max, "SIFT_SUPER_MAX_FAN", "col/f1/portable.h", SIFT_SUPER_MAX_FAN, "units", \
	  "largest value of the superunit option: units in one group summary", "option rejected at CREATE or ALTER INDEX", "superunit option", 1) \
	X(shred_spec_bytes, "SIFT_SHRED_MAX_SPEC_BYTES", "col/hll.h", SIFT_SHRED_MAX_SPEC_BYTES, "bytes", \
	  "size of a jsonb shredding spec", "ERROR at CREATE INDEX", "-", 1) \
	X(shred_leaves, "SIFT_SHRED_MAX_COLS", "col/hll.h", SIFT_SHRED_MAX_COLS, "leaves", \
	  "leaves of one jsonb shredding spec", "ERROR at CREATE INDEX", "-", 1) \
	X(shred_groups, "SIFT_SHRED_MAX_GROUPS", "col/hll.h", SIFT_SHRED_MAX_GROUPS, "groups", \
	  "arrays and wildcards of one jsonb shredding spec", "ERROR at CREATE INDEX", "-", 1) \
	X(shred_steps, "SIFT_SHRED_MAX_STEPS", "col/hll.h", SIFT_SHRED_MAX_STEPS, "steps", \
	  "steps of one jsonb path", "ERROR at CREATE INDEX", "-", 1) \
	X(shred_text, "SIFT_SHRED_MAX_TEXT", "col/hll.h", SIFT_SHRED_MAX_TEXT, "bytes", \
	  "one text value of a jsonb leaf", "the value is OVERFLOW (read from the heap)", "-", 1) \
	X(shred_key_bytes, "SIFT_SHRED_MAX_KEY_BYTES", "col/hll.h", SIFT_SHRED_MAX_KEY_BYTES, "bytes", \
	  "a key of a jsonb wildcard object", "the value is OVERFLOW (read from the heap)", "-", 1) \
	X(shred_elems, "SIFT_SHRED_DEFAULT_ELEMS", "col/hll.h", SIFT_SHRED_DEFAULT_ELEMS, "elements", \
	  "list and map elements of one document a unit stores", "the value is OVERFLOW (read from the heap: the scans that need it read the whole document again, which holds it in memory as SQL does)", "-", 1) \
	X(shred_keys, "SIFT_SHRED_DEFAULT_KEYS", "col/hll.h", SIFT_SHRED_DEFAULT_KEYS, "keys", \
	  "distinct keys of a jsonb wildcard object per segment", "the value is OVERFLOW (read from the heap); CREATE INDEX says how many units hold one (NOTICE)", "-", 1) \
	X(eset_rows, "SIFT_ESET_ROWS", "col/f1/portable.h", SIFT_ESET_ROWS, "entries", \
	  "the entries of one order array that a segment writer keeps in memory (16 bytes each, a leaf holds the entries of its values and of its NULL rows apart) before it writes them to a temp file as a sorted run", \
	  "none: past it the entries go to temp files (an error only from temp_file_limit or a full disk)", "-", 1) \
	X(wide_dict_bytes, "-", "rust/crates/sift-pg-f1/src/dml/reader_io.rs", 1073741823, "bytes", \
	  "the distinct values of a wide column (a numeric past 18 digits, an unconstrained numeric, money, an interval) in the rows of one unit of a sift_table, as the scan keeps them to compare and group", \
	  "ERROR 54000 naming the column", "-", 1) \
	X(max_segments, "SIFT_DIR_POLICY_MAX", "core/f1/page.h", SIFT_DIR_POLICY_MAX, "segments", \
	  "directory entries a writer of a sift or sift_col index keeps it within (a sift_table has sift.table_max_segments for a test); a directory of more is a chain of pages, which holds 32,768", \
	  "writers merge the smallest closed segments from 16 entries below it; a forced seal leaves the write buffer open (NOTICE)", "-", 1) \
	X(run_resident_bytes, "-", "rust/crates/sift-pg-bm25/src/pg_am/text_host.rs", 67108864, "bytes", \
	  "resident bytes of one parallel BM25 run at the default maintenance_work_mem, further limited by the shared arena", "the rest goes to a temporary file", "maintenance_work_mem", 1) \
	X(term_bytes, "SIFT_MAX_TERM_BYTES", "core/sift.h", SIFT_MAX_TERM_BYTES, "bytes", \
	  "a BM25 token", "the token is its first 236 bytes and a hash of all of it", "-", 1) \
	X(term_tf, "SIFT_MAX_TF", "core/sift.h", SIFT_MAX_TF, "occurrences", \
	  "term frequency in one document", "saturated", "-", 1) \
	X(doc_length, "SIFT_MAX_DL", "core/sift.h", SIFT_MAX_DL, "tokens", \
	  "length of one document", "saturated", "-", 1) \
	X(fields, "SIFT_MAX_FIELDS", "core/sift.h", SIFT_MAX_FIELDS, "fields", \
	  "fields of a BM25 index", "CREATE INDEX rejected", "fields option", 1) \
	X(prefix_index, "SIFT_MAX_PREFIX_INDEX", "core/sift.h", SIFT_MAX_PREFIX_INDEX, "characters", \
	  "prefix_index option", "option rejected at CREATE INDEX", "prefix_index option", 1) \
	X(write_buffer_kb, "SIFT_DEFAULT_WRITE_BUFFER_LIMIT", "core/sift.h", SIFT_DEFAULT_WRITE_BUFFER_LIMIT, "kB", \
	  "default write buffer; a sift_table row that does not fit it is accepted with sift.table_wide_rows (on)", "ERROR 54000 for a larger sift_table row only when sift.table_wide_rows is off (on, the default: up to 1 GB)", "sift.table_wide_rows", 1) \
	X(table_vblocks, "-", "rust/crates/sift-pg-f1/src/dml/load_exec.rs", 4294967294, "blocks", \
	  "virtual blocks of TIDs of a sift_table, never reused (sift.table_space: vblocks_left)", "ERROR 54000, VACUUM FULL renumbers them", "-", 1) \
	X(query_bytes, "SIFT_QUERY_MAX_BYTES", "bm25/query/query.h", SIFT_QUERY_MAX_BYTES, "bytes", \
	  "length of a search query", "ERROR 54000", "-", 1) \
	X(query_any_bytes, "SIFT_QUERY_ANY_MAX_BYTES", "bm25/query/query.h", SIFT_QUERY_ANY_MAX_BYTES, "bytes", \
	  "total length of the search queries of an ANY(array) filter", "ERROR 54000", "-", 1) \
	X(query_leaves, "SIFT_MAX_LEAVES", "core/sift.h", SIFT_MAX_LEAVES, "terms", \
	  "terms of a search query", "ERROR 54000", "-", 1) \
	X(query_depth, "SIFT_MAX_DEPTH", "core/sift.h", SIFT_MAX_DEPTH, "levels", \
	  "nesting of a search query", "ERROR 54000", "-", 1) \
	X(phrase_terms, "SIFT_MAX_PHRASE", "core/sift.h", SIFT_MAX_PHRASE, "terms", \
	  "terms of one phrase", "ERROR 54000", "-", 1) \
	X(boost, "SIFT_MAX_BOOST", "bm25/query/query.h", SIFT_MAX_BOOST, "factor", \
	  "combined boost of a query term", "ERROR 54000", "-", 1) \
	X(regex_bytes, "SIFT_MAX_REGEX_BYTES", "bm25/query/query.h", SIFT_MAX_REGEX_BYTES, "bytes", \
	  "a regular expression of a query", "ERROR 54000", "-", 1) \
	X(any_list_rows, "-", "rust/crates/sift-pg-bm25/src/pg_am/requests_wbuf.rs", 100000, "rows", \
	  "rows a query list (= ANY(array)) may match in one scan", "normal plan", "-", 1) \
	X(maint_backoff_ms, "-", "postgres/plan/maint/shmem.c", 3600000, "ms", \
	  "longest wait before a failing background maintenance retries", "retried once an hour", "-", 1) \
	X(idle_heap_ms, "-", "rust/crates/sift-pg-runtime/src/crt/memtrack.rs", 15000, "ms", \
	  "shortest time between two looks of a session at its unused heap, at the end of a transaction", "the unused memory is given back at a later transaction", "-", 1) \
	X(semi_set, "SIFT_SEMI_MAX_SET", "bm25/ffi.h", 65536, "rows", \
	  "rows of a table whose joined keys a ranked scan tests the INCLUDE column against (the planner offers a table of at most this many rows, the scan stops at this many keys)", "the join keeps every row the scan returns (the rows of the table are checked after it, as without INCLUDE columns)", "-", 1) \
	X(fold_bytes, "MAX_FOLDED", "rust/crates/sift-bm25/src/analyze/config.rs", 715827882, "bytes", \
	  "a text a word or a keyword of a sift_bm25 index is case or accent folded from (three bytes of folding a byte must have an int length)", "ERROR 54000", "-", 1) \
	X(key_store_codes, "SIFT_KEYSTORE_MAX_CODES", "col/ffi.h", SIFT_KEYSTORE_MAX_CODES, "codes", \
	  "keys of a scope key store (the distinct text, varchar or uuid values of a scope key column)", \
	  "ERROR 54000 before the strings are appended", "-", 1) \
	X(dict_block_bytes, "SIFT_DICT_BLOCK_MAX_BYTES", "bm25/segment/segment.h", SIFT_DICT_BLOCK_MAX_BYTES, "bytes", \
	  "one block of 32 terms of the dictionary of a BM25 segment, header included (a block takes about 22 kB at most: terms of 255 bytes with their inline postings and positions)", \
	  "ERROR 54000 at build or merge", "-", 1) \
	X(scope_batch_entries, "SIFT_SCOPE_BATCH_MAX_ENTRIES", "col/pg.h", SIFT_SCOPE_BATCH_MAX_ENTRIES, "entries", \
	  "entries (a row of the batch and a scope key) that the rows of one batch expand to when a scope index is built, promoted or refilled: each row has an entry for every key of its member, 12 bytes each", \
	  "ERROR 54000 naming max_multiplicity", "-", 1) \
	X(quarantine_entries, "-", "rust/crates/sift-quarantine/src/types.rs", 1024, "index files", \
	  "index files listed in the shared quarantine registry (sift.quarantine); a worker also records the quarantine on the index metapage when possible", \
	  "the registry reuses the oldest entry with a persistent flag and a writable metapage; if none qualifies, the session keeps the new entry locally and reports confirmed files to a bounded overflow list", "-", 1) \
	X(shared_tables, "-", "postgres/rt/hooks.c", 1024, "tables", \
	  "named shared tables (caches and registries in dynamic shared memory) of the libraries loaded in the server at one time; a table lasts as long as a backend maps it", \
	  "the table is not made and the backend goes without that cache (sift.shared_memory() says why)", "-", 1) \
	X(arena_slots, "ARENA_SLOTS", "postgres/am/col/jitter.c", 256, "write buffers", \
	  "write buffers of sift_col indexes that keep the values of their rows in the shared arena at one time (the test hook is sift._test_arena_slots)", \
	  "a row that finds no slot is written as a record that holds its values; the buffer written longest ago is sealed to give its slot back", "-", 1) \
	X(progress_attempts, "PROGRESS_ATTEMPTS", "rust/crates/sift-maint/src/progress_consts.rs", 3, "attempts", \
	  "attempts to copy a coherent checkpoint", "report the lost checkpoint in registry health", "-", 0) \
	X(progress_cells, "PROGRESS_CELLS", "core/scan_types.h", 5, "resources", \
	  "declared metrics per participant in a phase", "continue the operation and mark reporting incomplete", "-", 0) \
	X(progress_depth, "PROGRESS_DEPTH", "rust/crates/sift-maint/src/progress_consts.rs", 8, "operations", \
	  "nested operations reported in a backend", "continue the operation and mark reporting incomplete", "-", 0) \
	X(progress_history, "PROGRESS_HISTORY", "rust/crates/sift-maint/src/progress_consts.rs", 31, "snapshots", \
	  "phase snapshots of the last operation in a session", "continue the operation and mark reporting incomplete", "-", 0) \
	X(progress_pages, "PROGRESS_PAGES", "rust/crates/sift-maint/src/progress_consts.rs", 64, "pages", \
	  "page deliveries between live checkpoints", "publish all pending counters", "-", 0) \
	X(progress_participants, "PROGRESS_PARTICIPANTS", "core/scan_types.h", 5, "processes", \
	  "leader and worker records per operation", "continue the operation and mark reporting incomplete", "-", 0) \
	X(progress_summary, "-", "rust/crates/sift-pg-runtime/src/crt/progress.rs", 65536, "bytes", \
	  "storage for the last operation of a session", "continue the operation and mark reporting incomplete", "-", 0) \
	X(progress_total, "PROGRESS_TOTAL", "rust/crates/sift-pg-runtime/src/crt/host/cache_prog.rs", 528384, "bytes", \
	  "shared progress segment including its header", "continue the operation and mark reporting incomplete", "-", 0) \
	X(progress_slots, "PROGRESS_SLOTS", "postgres/rt/session.c", 256, "jobs", \
	  "operations that can publish live progress at one time", \
	  "the job runs and the reporting registry records the lost claim", "-", 1) \
	X(rollup_queue, "ROLLUP_QUEUE", "rust/crates/sift-pg-f1/src/leaf/rollup_callbacks.rs", 64, "segments", \
	  "segments waiting for the rollup refresh worker, for all databases (sift.col_rollup_queue)", \
	  "the request is dropped and counted (sift.col_rollup_counters); the scan reads the units and a later scan asks again", "-", 0) \
	X(rollup_workers, "ROLLUP_WORKERS", "rust/crates/sift-pg-f1/src/leaf/rollup_callbacks.rs", 8, "databases", \
	  "databases with a rollup refresh worker running", \
	  "no worker is started for the database; its requests wait in the queue, and sift.col_rollup_refresh(index) refreshes them in a session", "-", 0) \
	X(par_build_workers, "PAR_MAX_WORKERS", "rust/crates/sift-pg-f1/src/build/pg/par_build.rs", 15, "workers", \
	  "workers of a parallel CREATE INDEX of a sift_col index besides the leader (the directory is shared by the participants and leaves 7 segments to each of 16)", \
	  "fewer workers are launched than max_parallel_maintenance_workers allows", "max_parallel_maintenance_workers", 1) \
	X(blob_keep_min, "BLOB_KEEP_MIN", "rust/crates/sift-pg-bm25/src/posting_api.rs", 8192, "bytes", \
	  "minimum posting blob size for backend caching or streaming", "smaller blobs are copied into the query", "-", 1) \
	X(rank_batch_leaves, "RANK_BATCH_MAX_LEAVES", "rust/crates/sift-pg-bm25/src/pg_am/text_host.rs", 4, "terms", \
	  "scoring leaves of a top-k query up to which the batched block-max ranking is used", \
	  "normal plan: the query is ranked by max-score over the superblocks instead", "-", 1) \
	X(rank_batch_units, "RANK_BATCH_MAX_UNITS", "rust/crates/sift-pg-bm25/src/pg_am/text_host.rs", 65536, "units", \
	  "ranking units of a top-k query up to which the batched block-max ranking is used", \
	  "normal plan: the query is ranked by max-score over the superblocks instead", "-", 1) \
	X(prefetch_blocks, "SIFT_PREFETCH_MAX_BLKS", "rust/crates/sift-pg-runtime/src/crt/reader.rs", 512, "blocks", \
	  "blocks of segment pages one wave of the read-ahead of a ranked query asks for", \
	  "the next wave starts after the blocks of this one", "-", 1) \
	X(star_join_parts, "STAR_MAX_PARTS", "agg/star/ffi.h", 65536, "parts", \
	  "parts one small relation of a star join is read in when it does not fit hash memory: each part is one more pass over the facts", \
	  "ERROR 54000 naming work_mem and hash_mem_multiplier", "work_mem, hash_mem_multiplier", 1) \
	X(proj_cols, "SIFT_PROJ_MAX_COLS", "col/f2/preagg/ffi.h", SIFT_PROJ_MAX_COLS, "columns", \
	  "key and INCLUDE columns of one sift_proj projection", \
	  "CREATE INDEX ... USING sift_proj refuses the definition (too many columns)", "-", 1) \
	X(kll_cols, "SIFT_F2_KLL_MAX_COLS", "col/f2/f2.h", SIFT_F2_KLL_MAX_COLS, "columns", \
	  "columns a part keeps a quantile sketch of; the sketches option names at most twice this many columns", \
	  "ERROR 54000 naming the option", "-", 1) \
	X(point_cols, "SIFT_POINT_MAX_COLS", "col/f2/ffi.h", SIFT_POINT_MAX_COLS, "columns", \
	  "columns of a part that get a point directory: the ones with the most distinct values", \
	  "the other columns are read as before (the rows are the same)", "-", 1) \
	X(point_comp, "SIFT_POINT_MAX_COMP", "col/f2/ffi.h", SIFT_POINT_MAX_COMP, "columns", \
	  "columns of one key of a point directory (a key of several columns is nearly all distinct only together)", \
	  "a key of more columns is not made (the rows are the same)", "-", 1) \
	X(point_distinct_pct, "-", "rust/crates/sift-pg-f2-storage/src/storage/codec/p1/merge/codec_build.rs", 25, "percent", \
	  "distinct values among the values of a column that gets a point directory, at least", \
	  "the column gets none and is read as before (the rows are the same)", "-", 1) \
	X(point_values, "SIFT_POINT_MAX_VALUES", "col/f2/ffi.h", SIFT_POINT_MAX_VALUES, "values", \
	  "constants of an equality or IN list the point directory answers", \
	  "the granules are read (the rows are the same)", "-", 1) \
	X(defaults_attnum, "SIFT_DEFAULTS_MAX_ATTNUM", "col/f2/meta.h", SIFT_DEFAULTS_MAX_ATTNUM, "attributes", \
	  "highest attribute number a part records the default of an added column for (the PostgreSQL limit of the columns of a table)", \
	  "a record that names more is damage (the part is not read)", "-", 1) \
	X(defaults_bytes, "SIFT_DEFAULTS_MAX_VALUE", "col/f2/meta.h", SIFT_DEFAULTS_MAX_VALUE, "bytes", \
	  "the default of a text column added to a Format 2.0 table, which the parts record", \
	  "the default is refused: a default value is larger than a part keeps", "-", 1) \
	X(defaults_total_bytes, "SIFT_DEFAULTS_MAX_BYTES", "col/f2/meta.h", SIFT_DEFAULTS_MAX_BYTES, "bytes", \
	  "total value bytes across all defaults of a Format 2.0 table in SEC_SCHEMA_DEFAULTS", \
	  "the defaults section is refused (SIFT_DEFAULTS_TOO_BIG)", "-", 1) \
	X(win_offset, "SIFT_WIN_MAX_OFFSET", "agg/vec.h", 4096, "rows", \
	  "LAG and LEAD offset the window operator reads", \
	  "normal plan", "-", 1) \
	X(win_regroup_rows, "RG_MAX_ROWS", "rust/crates/sift-agg-exec/src/win/regroup.rs", 67108863, "rows", \
	  "rows a window of a SiftAgg scan holds while it puts them together by PARTITION BY (no array of them passes 1 GB; work_mem bounds them sooner at its default)", \
	  "ERROR 54000 naming work_mem", "work_mem", 1) \
	X(win_regroup_groups, "RG_MAX_GROUPS", "rust/crates/sift-agg-exec/src/win/regroup.rs", 33554431, "partitions", \
	  "partitions a window of a SiftAgg scan holds while it puts its rows together by PARTITION BY (no array of their keys passes 1 GB; work_mem bounds them sooner at its default)", \
	  "ERROR 54000 naming work_mem", "work_mem", 1) \
	X(rowbuf_rows, "ROWBUF_MAX_ROWS", "col/f2/preagg/v2.h", 26843545, "rows", \
	  "rows the buffer of a Format 2 load, build or compaction holds before it writes them (no array of their keys passes 1 GB; the memory budget writes them sooner at its default)", \
	  "ERROR 54000 naming maintenance_work_mem", "maintenance_work_mem", 1) \
	X(rowbuf_elems, "ROWBUF_MAX_ELEMS", "col/f2/preagg/v2.h", 134217727, "elements", \
	  "array elements of one column of elements the buffer of a Format 2 load, build or compaction holds before it writes them (no array of them passes 1 GB)", \
	  "ERROR 54000 naming maintenance_work_mem", "maintenance_work_mem", 1) \
	X(num_expr_bits, "-", "agg/expr/pg.h", 95, "bits", \
	  "magnitude of the scaled integer a row of an exact numeric product takes in a SiftAgg scan (below 2^95, so that 2^32 rows add up in the 128 bits of a sum)", \
	  "ERROR 22003, the hint names sift.enable_agg = off", "-", 0) \
	X(num_factors, "SIFT_VN_MAX_FACTORS", "agg/expr/pg.h", 3, "factors", \
	  "factors of an exact numeric product (a * b * c) of a SiftAgg scan, each a numeric column with a constant added and a constant multiplied", \
	  "normal plan", "-", 1) \
	X(agg_derived, "SIFT_AGG_MAX_DERIVE", "agg/engine.h", 64, "expressions", \
	  "different computed keys, arguments and FILTER clauses (length, extract, CASE, arithmetic, exact numeric products, expressions PostgreSQL evaluates) of one SiftAgg scan", \
	  "normal plan", "-", 1) \
	X(dist_fused_radix, "FUSED_RADIX_CAP", "agg/accumulator.h", 65536, "entries", \
	  "hash slots before filtered distinct counts share radix buckets", "pairs move to buckets or spill", "work_mem", 1) \
	X(dist_pair_radix, "DU64G_RADIX_CAP", "rust/crates/sift-pg-agg-exec/src/pipe/pg_exec.rs", 131072, "entries", \
	  "hash slots before grouped distinct counts use radix buckets", "pairs move to buckets or spill", "work_mem", 1) \
	X(dist_final_scratch, "-", "rust/crates/sift-pg-agg-exec/src/pipe/pg_exec.rs", PG_UINT32_MAX, "entries", \
	  "scratch table for the final reduction of one distinct bucket", "larger buckets reduce in place", "work_mem", 1) \
	X(dist_bucket_bytes, "-", "rust/crates/sift-pg-agg-exec/src/group/dist_tiered.rs", 4194304, "bytes", \
	  "share of hash memory for grouped distinct counts at the default settings", "larger sets spill", "work_mem", 1) \
	X(agg_case_conds, "SIFT_AGG_MAX_CASE", "agg/engine.h", 4, "conditions", \
	  "equalities ANDed in the WHEN of the CASE of a computed text key or argument of a SiftAgg scan (the columns of an arithmetic expression of an unnest are one more)", \
	  "normal plan", "-", 1) \
	X(arith_tokens, "SIFT_ARITH_MAX_TOKENS", "agg/expr/pg.h", 32, "tokens", \
	  "columns, constant and operators of an arithmetic expression of float8 columns in the scan of an unnest (postfix)", \
	  "normal plan", "-", 1) \
	X(arith_stack, "SIFT_ARITH_MAX_STACK", "agg/expr/pg.h", 8, "values", \
	  "operands an arithmetic expression of the scan of an unnest holds at once while it is computed", \
	  "normal plan", "-", 1) \
	X(agg_topk_items, "SIFT_AGG_MAX_TOPK_ITEMS", "agg/engine.h", 12, "columns", \
	  "ORDER BY columns of the Top-K of the groups or rows of a SiftAgg scan", \
	  "normal plan", "-", 1) \
	X(agg_text_arms, "SIFT_AGG_TEXT_MAX_ARMS", "agg/engine.h", 16, "arms", \
	  "arms of the search of a SiftAgg scan: the product of the branches of its ANDed search clauses on one text index ((a OR b) AND (c OR d) has four)", \
	  "normal plan (where)", "-", 1) \
	X(agg_topk_k, "SIFT_TOPK_MAX_K", "agg/gen/gen.h", 65536, "rows", \
	  "LIMIT + OFFSET of the Top-K of the groups of a SiftAgg scan (ORDER BY .. LIMIT)", \
	  "normal plan (a Sort of the groups)", "-", 1) \
	X(agg_lock_k, "SIFT_LOCK_MAX_K", "agg/expr/pg.h", 4096, "rows", \
	  "LIMIT + OFFSET of a GROUP BY .. LIMIT with no ORDER BY, HAVING or DISTINCT ON, for which the group table stops taking new groups once it holds them", \
	  "the table takes every group, as without a LIMIT", "-", 1) \
	X(winx_offset, "SIFT_WINX_MAX_OFFSET", "agg/engine.h", SIFT_WINX_MAX_OFFSET, "rows", \
	  "LAG and LEAD offset of a window of a SiftAgg scan", \
	  "normal plan", "-", 1) \
	X(vexpr_regs, "SIFT_VEXPR_MAX_REGS", "agg/vec.h", 16, "registers", \
	  "value registers of a compiled expression", \
	  "the expression is not compiled: normal plan", "-", 1) \
	X(vexpr_masks, "SIFT_VEXPR_MAX_MASKS", "agg/vec.h", 16, "masks", \
	  "boolean slots of a compiled expression", \
	  "the expression is not compiled: normal plan", "-", 1) \
	X(vexpr_ops, "SIFT_VEXPR_MAX_OPS", "agg/vec.h", 1024, "operations", \
	  "operations of a compiled expression", \
	  "the expression is not compiled: normal plan", "-", 1) \
	X(vexpr_args, "SIFT_VEXPR_MAX_ARGS", "agg/vec.h", 255, "arguments", \
	  "arguments of a call, and arms of a CASE, in a compiled expression", \
	  "the expression is not compiled: normal plan", "-", 1) \
	X(pivot_filters, "SIFT_PIVOT_MAX_FILTERS", "agg/ext.h", SIFT_PIVOT_MAX_FILTERS, "filters", \
	  "distinct FILTER clauses of the aggregates of one scan, evaluated once per batch", \
	  "normal plan", "-", 1) \
	X(maint_workers, "SIFT_MAINT_MAX_WORKERS", "core/maint/ffi.h", SIFT_MAINT_MAX_WORKERS, "workers", \
	  "background maintenance workers the scheduler runs at one time", \
	  "a larger sift.max_maint_workers runs this many", "sift.max_maint_workers", 1) \
	X(maint_history_slots, "SIFT_MAINT_HISTORY_SLOTS", "core/ffi.h", SIFT_MAINT_HISTORY_SLOTS, "runs", \
	  "completed manual and background maintenance runs kept in the shared-memory audit ring (sift.maint_history)", \
	  "the oldest run is overwritten", "-", 0) \
	X(zstd_dict_bytes, "SIFT_ZSTD_DICT_MAX_BYTES", "col/ffi.h", SIFT_ZSTD_DICT_MAX_BYTES, "bytes", \
	  "the dictionary of the zstd compression of a part", \
	  "a larger dictionary is not written; the part is compressed without it", "-", 1) \
	X(bsort_run_rows, "-", "rust/crates/sift-pg-agg-plan/src/plan/order/host.rs", PG_UINT32_MAX, "rows", \
	  "rows in one in-memory block sort run, also bounded by the sort budget", "write the run and start another", "work_mem", 1) \
	X(bsort_bytes, "-", "rust/crates/sift-pg-agg-plan/src/plan/group/order.rs", 268435455, "bytes", \
	  "memory for ordering the groups of a scan, at most work_mem", "merge sorted runs on temporary storage", "work_mem", 1) \
	X(pool_helpers, "-", "rust/crates/sift-pg-runtime/src/csys/par_pool.rs", 255, "threads", \
	  "helper threads one job of a session takes; the thread of the session works too", \
	  "the job runs with fewer helpers, or on the thread of the session alone (the rows are the same)", "max_parallel_workers", 1) \
	X(par_dist, "SIFT_PAR_MAX_DIST", "agg/gen/gen.h", PG_UINT16_MAX, "aggregates", \
	  "count(DISTINCT), sum(DISTINCT) and avg(DISTINCT) aggregates of one scan a parallel plan runs", \
	  "the scan runs without parallel workers", "-", 1) \
	X(par_group_keys, "SIFT_PAR_GROUP_MAX_KEYS", "agg/par/ffi.h", SIFT_PAR_GROUP_MAX_KEYS, "keys", \
	  "GROUP BY keys of a scan that a parallel plan groups", \
	  "the scan runs without parallel workers", "-", 1) \
	X(par_group_sums, "SIFT_PAR_GROUP_MAX_SUM", "agg/par/ffi.h", SIFT_PAR_GROUP_MAX_SUM, "words", \
	  "64-bit accumulator words after the row count, for the aggregates of one grouped scan on compute threads", \
	  "the scan runs without parallel workers", "-", 1) \
	X(par_rows_keys, "SIFT_PAR_ROWS_MAX_KEYS", "agg/par/ffi.h", SIFT_PAR_ROWS_MAX_KEYS, "columns", \
	  "ORDER BY columns of a Top-N of rows that a parallel plan sorts", \
	  "the scan runs without parallel workers", "-", 1) \
	X(preagg_dims, "SIFT_PREAGG_MAX_DIMS", "col/f2/preagg/v2.h", 16, "dimensions", \
	  "dimensions of the cube of a sift_col index of format major 2", "option rejected at CREATE or ALTER INDEX", "cube option", 1) \
	X(preagg_meas, "SIFT_PREAGG_MAX_MEAS", "col/f2/preagg/v2.h", 16, "measures", \
	  "measures of the cube of a sift_col index of format major 2", "option rejected at CREATE or ALTER INDEX", "cube option", 1) \
	X(preagg_rleaves, "SIFT_PREAGG_MAX_RLEAVES", "col/f2/preagg/v2.h", 16, "leaves", \
	  "leaves of the elements of lists a rollup of the option preagg of format major 2 names, dimensions or measures", "option rejected at CREATE or ALTER INDEX", "rollup option", 1) \
	X(first_cols, "SIFT_AGG_FIRST_MAX_COLS", "agg/ffi.h", SIFT_AGG_FIRST_MAX_COLS, "columns", \
	  "ORDER BY columns of a DISTINCT ON that Sift Distinct On keeps the first row of each group by (the DISTINCT ON columns are among them)", \
	  "the normal plan sorts the rows and keeps the first of each group", "-", 1) \
	X(float_sum_rows, "SIFT_AGG_FSUM_MAX_ROWS", "agg/accumulator.h", 137438953472, "rows", \
	  "rows one group adds in the float8 sum or average of a Format Major 2 scan (its bins are 64-bit integer sums of 26-bit digits)", \
	  "an error (the float8 sum is over more rows than the bins hold)", "-", 1) \
	X(fsm_release_batch, "SIFT_FSM_PAGE_CAP", "core/f2/meta.h", SIFT_FSM_PAGE_CAP, "extents", \
	  "retired extents per manifest release batch", "stage detached queue pages before publication", "-", 1) \
	X(fsm_root_slabs, "SIFT_FSM_ROOT_SLABS", "core/f2/meta.h", SIFT_FSM_ROOT_SLABS, "slabs", \
	  "slabs of the free-space map root", "further slabs go in the chain", "-", 1) \
	X(fsm_chain_slabs, "SIFT_FSM_CHAIN_SLABS", "core/f2/meta.h", SIFT_FSM_CHAIN_SLABS, "slabs", \
	  "slabs of each free-space map chain page", "a further slab needs a chain page", "-", 1) \
	X(fsm_sparse_scan, "SIFT_FSM_SPARSE_SCAN_MAX", "core/f2/meta.h", SIFT_FSM_SPARSE_SCAN_MAX, "pages", \
	  "list pages scanned per online sparse-slab repack step", "cursor resumes on the next maintenance step", "-", 1) \
	X(rowlock_escalate_at, "SIFT_ROWLOCK_ESCALATE_AT", "rust/crates/sift-table-f2/src/lock/esc.rs", 32768, "rows", \
	  "row locks held for a partition before escalation", "the transaction can lock the partition", "-", 1) \
	X(validation_words, "-", "rust/crates/sift-pg-f2-storage/src/storage/build/core/validate.rs", 1024, "words", \
	  "64-block masks of concurrent validation in one window", "the leader pages the remaining masks through a temporary file", "-", 1) \
	X(validation_tid_kb, "-", "postgres/exec/scan/delta.c", 32, "kB", \
	  "resident prefix of the slab address map in concurrent validation", "more addresses use one page of a temporary file", "-", 1) \
	X(f2_granule_rows, "SIFT_GRANULE_ROWS", "core/sift.h", 8192, "rows", \
	  "rows in a Format 2 granule", "the writer starts another granule", "-", 1) \
	X(l0_slab_flush_rows, "SIFT_L0_SLAB_FLUSH_ROWS", "col/f2/f2.h", 4096, "rows", \
	  "rows that seal a write slab", "the slab is flushed to a sorted part", "-", 1) \
	X(tbl_wbuf_min_kb, "SIFT_TBL_WBUF_MIN_KB", "rust/crates/sift-table-f1/src/options.rs", 2048, "kB", \
	  "smallest Format 1 table write buffer option", "a smaller option is rejected", "-", 1) \
	X(max_wide_alloc_bytes, "-", "agg/planning.h", MaxAllocSize, "bytes", \
	  "single allocation for wide aggregation keys", "groups spill before exceeding the cap", "-", 1) \
	X(lookup_dense_max, "-", "rust/crates/sift-pg-agg-plan/src/plan/star/dense.rs", 524288, "slots", \
	  "reference test ceiling for a lookup whose dense capacity depends on memory", "keys outside the dense span use a hash table", "-", 1) \
	X(tier_single_put_max, "SIFT_TIER_SINGLE_PUT_MAX", "col/f2/tier/ffi.h", SIFT_TIER_SINGLE_PUT_MAX, "bytes", \
	  "largest object sent in one PUT before multipart upload is used", "the object is uploaded in parts", "-", 1) \
	X(s3_part_min, "S3_PART_MIN", "rust/crates/sift-pg-f2-storage/src/storage/abi/mod.rs", 16777216, "bytes", \
	  "smallest part of an S3 or R2 multipart upload", "larger parts are used when needed to stay within S3_MAX_PARTS", "-", 1) \
	X(scope_build_mem_min, "SIFT_SCOPE_BUILD_MEM_MIN", "col/f2/del/pend.h", SIFT_SCOPE_BUILD_MEM_MIN, "bytes", \
	  "floor of the memory budget for a scope summary build", "larger maintenance_work_mem raises it; the floor is at most twice maintenance_work_mem", "maintenance_work_mem", 1) \
	X(scope_refresh_members, "-", "rust/crates/sift-pg-f2-scope-maint/src/scope/store/pg/reads.rs", 1048576, "members", \
	  "changed members a scope refresh reconciles when the journals cannot name them", "the next steps reconcile the members past it", "maintenance_work_mem", 1) \
	X(scope_em_budget, "-", "rust/crates/sift-pg-f2-scope-maint/src/cube/abi/externs/build.rs", 2097152, "bytes", \
	  "test override of the entity-month accumulator budget", "the accumulator spills its sorted slots", "maintenance_work_mem", 1) \
	X(scope_spill_blk, "SIFT_SCOPE_SPILL_BLK", "col/f2/cube/int.h", SIFT_SCOPE_SPILL_BLK, "bytes", \
	  "raw block size of a scope summary file", "each block is compressed and read independently", "-", 1) \
	X(scope_pool_inline, "SIFT_SCOPE_POOL_INLINE", "col/f2/cube/int.h", SIFT_SCOPE_POOL_INLINE, "bytes", \
	  "inline byte cap of a scope build or refresh pool before spilling to a temporary file", "the pool spills to a temporary file", "-", 1) \
	X(sec_decomp_max, "SIFT_SEC_DECOMP_MAX", "core/limits.h", SIFT_SEC_DECOMP_MAX, "bytes", \
	  "uncompressed bytes of a compressed part section", "a section exceeding the bound is written plain, or rejected as corrupt on read", "-", 0) \
	X(preagg_off_max, "SIFT_PREAGG_MAX_OFF", "col/f2/preagg/v2.h", SIFT_PREAGG_MAX_OFF, "bytes", \
	  "granule directory and distinct-value stream offset ceiling in SEC_PREAGG v2", "granules past the ceiling are marked SIFT_GDESC_PREAGG_SKIP and scanned", "-", 1) \
	X(skip_off_max, "SIFT_SKIP_MAX_OFF", "col/skip/skip.h", SIFT_SKIP_MAX_OFF, "bytes", \
	  "offset ceiling of SEC_SKIP_INDEX in a part", "excess streams are dropped when building or joining skipping indexes", "-", 1) \
	X(col_delta_max_pages, "SIFT_COL_DELTA_MAX_PAGES", "core/f2/ffi.h", 60000, "pages", \
	  "pages of one partition's column delta chain before updates fall back to delete and insert", "updates fall back to regular delete and insert", "-", 1) \
	X(col_delta_fold_budget, "SIFT_COL_DELTA_HIGH_FOLD_BUDGET", "core/f2/ffi.h", 16777216, "bytes", \
	  "write budget for high-watermark column delta folds per maintenance pass", "remaining folds stay queued", "-", 1) \
	X(scope_member_array_max, "-", "postgres/ast/walk.c", MaxAllocSize - 24, "bytes", \
	  "serialized member array passed to a scope scan", "falls back to the join", "-", 1) \
	X(probe_batch_bytes, "-", "postgres/buf/page/write.c", MaxAllocSize, "bytes", \
	  "validation TID batch read from the heap-ordered sort", "a heap page shared by consecutive batches is read once", "maintenance_work_mem", 1) \
	X(probe_vm_bytes, "-", "postgres/buf/page/write.c", MaxAllocSize, "bytes", \
	  "validation visibility bitset cache before falling back to per-block VM reads", "VM pages beyond the cached range are checked in heap block order", "maintenance_work_mem", 1) \
	X(check_heap_tids, "-", "postgres/buf/wal/redo.c", 33554432, "addresses", \
	  "live index addresses one pass of sift.check(..., heapallindexed) keeps in memory (half of maintenance_work_mem, 8 bytes each, at least 1 MB and at most 256 MB)", "the heap tuples of the blocks above the kept ones are looked up in the index by address, in batches", "maintenance_work_mem", 1) \
	X(cte_read_steps, "SIFT_CTE_READ_MAX_STEPS", "agg/expr/pg.h", 4096, "steps", \
	  "query-level visits while checking whether readers of a shared CTE raise alike", "the CTE stays materialized (normal plan)", "-", 1) \
	X(vexpr_in_elems, "SIFT_VEXPR_MAX_IN_ELEMS", "agg/vec.h", SIFT_VEXPR_MAX_IN_ELEMS, "elements", \
	  "elements of a constant IN list compiled into a batch filter expression", \
	  "larger IN lists are evaluated by PostgreSQL's expression evaluator", "-", 1) \
	X(bm25_facet_chunk_sbs, "-", "rust/crates/sift-pg-bm25/src/pg_am/text_host.rs", 4294967295, "superblocks", \
	  "matching superblocks in one keyword facet pass", "continue in the next pass when the groups reach this limit or fill work_mem", "work_mem", 1) \
	X(bm25_facet_sort_kb, "-", "rust/crates/sift-pg-bm25/src/pg_am/text_host.rs", 1024, "kB", \
	  "test ceiling for each facet count sort (normally a quarter of work_mem)", "larger sets spill to temporary files", "work_mem", 1) \
	X(doc_terms, "SIFT_MAX_DOC_TERMS", "core/sift.h", SIFT_MAX_DOC_TERMS, "terms", \
	  "distinct analyzed terms in a single BM25 document", \
	  "ERROR 54000 before the bag overflows", "-", 1) \
	X(vk_host_max_bytes, "SIFT_VK_HOST_MAX_BYTES", "rust/crates/sift-gpu/src/vk_types.rs", 67108864, "bytes", \
	  "host staging memory ceiling per GPU aggregate job", \
	  "jobs exceeding the budget fall back to CPU execution", "work_mem", 0) \
	X(plan_expansions, "SIFT_PLAN_MAX_EXPANSIONS", "bm25/runs.h", SIFT_PLAN_MAX_EXPANSIONS, "terms", \
	  "expanded terms across all wildcard, prefix, fuzzy and regex leaves of one search plan", "the remaining leaves widen to one union term (the rows and scores are the same)", "-", 1) \
	X(lateral_union_arms, "SIFT_LATERAL_UNION_MAX_ARMS", "agg/expr/pg.h", SIFT_LATERAL_UNION_MAX_ARMS, "arms", \
	  "arms of a LATERAL UNION [ALL] or elements of a LATERAL unnest(ARRAY[...]) rewritten to a numbered sub-select", "normal plan", "-", 1) \
	X(lateral_union_distinct, "SIFT_LATERAL_UNION_MAX_DISTINCT", "agg/expr/pg.h", SIFT_LATERAL_UNION_MAX_DISTINCT, "comparisons", \
	  "DistinctExpr nodes (arms * (arms - 1) / 2 * columns) generated for a deduplicated LATERAL UNION, and CaseWhen cells (arms * columns) for a LATERAL UNION [ALL]", "normal plan", "-", 1) \
	X(scope_max, "SIFT_SCOPE_MAX", "col/col.h", SIFT_SCOPE_MAX, "scopes", \
	  "scopes declared on one sift_col index", "CREATE INDEX or ALTER INDEX rejected", "scope option", 1) \
	X(key_order_cols, "SIFT_KEY_ORDER_MAX", "core/sift.h", SIFT_KEY_ORDER_MAX, "columns", \
	  "columns of the key_order option of a sift_col index or projection", "CREATE INDEX, ALTER INDEX or projection rejected", "key_order option", 1) \
	X(kll_k_max, "SIFT_KLL_K_MAX", "col/col.h", SIFT_KLL_K_MAX, "parameter k", \
	  "largest k parameter of a KLL quantile sketch in sketches option", "CREATE INDEX or ALTER INDEX rejected", "sketches option", 1) \
	X(compact_adopt_max, "SIFT_COMPACT_ADOPT_MAX", "col/f2/f2.h", SIFT_COMPACT_ADOPT_MAX, "deletes", \
	  "concurrent deletes adopted into a Format Major 2 compaction output", "compaction retries with current inputs", "-", 1) \
	X(compact_fanout, "SIFT_COMPACT_FANOUT", "col/f2/f2.h", SIFT_COMPACT_FANOUT, "parts", \
	  "L1+ parts merged in one Format Major 2 compaction pass", "remaining parts wait for the next pass", "-", 1) \
	X(compact_l0_fanout, "SIFT_COMPACT_L0_FANOUT", "col/f2/f2.h", SIFT_COMPACT_L0_FANOUT, "parts", \
	  "L0 parts merged into L1 in one Format Major 2 compaction pass", "remaining L0 parts wait for the next pass", "-", 1) \
	X(compact_l0_max, "SIFT_COMPACT_L0_MAX", "col/f2/f2.h", SIFT_COMPACT_L0_MAX, "parts", \
	  "L0 parts in a partition before compaction triggers", "background or inline compaction drains L0", "-", 1) \
	X(compact_l1_max, "SIFT_COMPACT_L1_MAX", "col/f2/f2.h", SIFT_COMPACT_L1_MAX, "parts", \
	  "L1 parts in a partition before compaction triggers", "compaction consolidates L1 parts", "-", 1) \
	X(granule_bytes_max, "SIFT_GRANULE_BYTES_MAX", "col/granule/filter.h", SIFT_GRANULE_BYTES_MAX, "bytes", \
	  "string payload bytes in one Format Major 2 granule before sealing it", "the writer starts another granule", "-", 1) \
	X(dv_array_max, "SIFT_DV_ARRAY_MAX", "col/f2/f2.h", SIFT_DV_ARRAY_MAX, "rows", \
	  "deleted row ordinals in a granule kept as a sorted array", "a denser deletion vector is stored as a bitmap (the rows are the same)", "-", 1) \
	X(stage_fanin_cap, "SIFT_STAGE_FANIN_CAP", "col/f2/l0/shard_dir.h", SIFT_STAGE_FANIN_CAP, "runs", \
	  "staged sorted runs opened together in one merge step during Format Major 2 build", "the merge reduces them in passes", "-", 1) \
	X(tid_index_max, "TID_INDEX_MAX", "rust/crates/sift-pg-f2-storage/src/storage/root/scan/locate.rs", 64, "partitions", \
	  "per-partition TID location indexes cached per backend", "least recently used index is evicted (the rows are the same)", "-", 1) \
	X(pf_budget_pages, "SIFT_PF_BUDGET_PAGES", "col/f2/portable.h", SIFT_PF_BUDGET_PAGES, "pages", \
	  "pages scheduled ahead by one Format Major 2 scan prefetch plan", "prefetch stops adding runs; remaining pages read on demand", "-", 1) \
	X(del_lockfree_retries, "SIFT_DEL_LOCKFREE_RETRIES", "rust/crates/sift-pg-f2-storage/src/storage/l0/del/bulk_orch/mod.rs", 4, "retries", \
	  "lock-free delete attempts before falling back to the locked path", "falls back to locked delete with identical semantics", "-", 1) \
	X(tbl_key_order_cols, "SIFT_TBL_KEY_MAX", "table/f1/ffi.h", SIFT_TBL_KEY_MAX, "columns", \
	  "columns of the key_order option of a sift_table", "CREATE TABLE or ALTER TABLE rejected", "key_order option", 1) \
	X(par_rows_k, "SIFT_PAR_ROWS_K_MAX", "agg/par/ffi.h", SIFT_PAR_ROWS_K_MAX, "rows", \
	  "LIMIT + OFFSET of an ordered row Top-N that a parallel plan runs on compute threads", "the scan runs serially (the rows are the same)", "-", 1) \
	X(rowlock_rel_rows, "SIFT_ROWLOCK_REL_ROW_CAP", "table/f2/ffi.h", SIFT_ROWLOCK_REL_ROW_CAP, "rows", \
	  "row locks held across all partitions of a sift_table before escalation", "heaviest partition or relation lock is acquired", "-", 1) \
	X(rowlock_part_rel, "SIFT_ROWLOCK_PART_TO_REL_AT", "table/f2/ffi.h", SIFT_ROWLOCK_PART_TO_REL_AT, "partitions", \
	  "partition locks held on one sift_table before escalating to a relation lock", "the transaction locks the whole relation", "-", 1) \
	X(rowlock_staged, "SIFT_ROWLOCK_STAGED_CAP", "rust/crates/sift-pg-table/src/lock/tier1_settle.rs", 4096, "rows", \
	  "staged row lock entries held by one transaction in shared memory", "falls back to coarse partition/relation locks", "-", 1) \
	X(agg_pattern_bytes, "-", "postgres/plan/maint/catalog.c", 4096, "bytes", \
	  "regular expression pattern length assumed safe against compilation failure", "treated as potentially raising; normal plan when required", "-", 1) \
	X(cscan_limit_hint, "LIMIT_HINT_MAX", "rust/crates/sift-pg-bm25/src/index_access/custom_scan.rs", 1048576, "rows", \
	  "LIMIT + OFFSET row hint accepted by BM25 custom scan plans", "clamped to the cap or planned without bounded hint", "-", 1) \
	X(wide_part_min_cols, "SIFT_WIDE_MIN_COLS", "rust/crates/sift-f2-part/src/wide/mod.rs", 32, "columns", \
	  "minimum columns in a Format 2.1 L1+ part before switching from compact PAX to wide column-stream layout", "narrower parts stay compact PAX", "-", 1) \
	X(drop_events, "SIFT_DROP_PAGE_EVENTS", "core/limits.h", SIFT_DROP_PAGE_EVENTS, "count", \
	  "column index drops sorted together before cleaning up their tables", "larger transactions merge sorted pages in temporary files", "-", 1) \
	X(check_key_units, "-", "postgres/buf/wal/redo.c", 32768, "units", \
	  "parts and L0 lists in one batch of the key check", "remaining units are checked in later batches", "maintenance_work_mem", 1) \
	X(derived_payload_levels, "SIFT_DERIVED_MAX_PAYLOAD_LEVELS", "rust/crates/sift-f2-preagg/src/merge_plan.rs", 64, "payloads", \
	  "distinct payload ids tracked before forcing a repack", "forces a repack", "-", 0)

typedef enum SiftLimitId
{
#define X(id, macro, file, value, unit, what, behaviour, setting, hooked) SIFT_LIM_##id,
	SIFT_LIMITS(X)
#undef X
	SIFT_LIM_COUNT
} SiftLimitId;

#ifdef SIFT_TESTING
extern const int64_t sift_limit_default[SIFT_LIM_COUNT];
extern int64_t sift_limit_eff[SIFT_LIM_COUNT];
#define sift_limit(id, dflt) (sift_limit_eff[SIFT_LIM_##id])
#define sift_limit_or(id, derived) (sift_limit_eff[SIFT_LIM_##id] != sift_limit_default[SIFT_LIM_##id] ? sift_limit_eff[SIFT_LIM_##id] : (int64_t) (derived))
#else
#define sift_limit(id, dflt) ((int64_t) (dflt))
#define sift_limit_or(id, derived) ((int64_t) (derived))
#endif

#endif

#ifndef SIFT_INSPECT_OPS_H
#define SIFT_INSPECT_OPS_H

#include "postgres.h"
#include "access/tupdesc.h"
#include "fmgr.h"
#include "storage/lockdefs.h"
#include "utils/rel.h"
#include "utils/timestamp.h"
#include "core/ffi.h"
#include "datatype/timestamp.h"
#include "funcapi.h"
#include "storage/lock.h"
#include "core/maint/sched.h"
#include "nodes/parsenodes.h"

typedef enum SiftApiAm
{
	SIFT_API_BM25,
	SIFT_API_COL,
	SIFT_API_TABLE,
	SIFT_API_PROJ,
	SIFT_API_PREAGG,
	SIFT_API_SCOPE
} SiftApiAm;

typedef struct SiftApiRel
{
	Relation	rel;
	SiftApiAm	am;
	SiftMetaPeek peek;
	const struct SiftInspectOps *inspect;
} SiftApiRel;

/* The relation, locked, after the checks of every inspector (a sift access method, not a partitioned index, the right to look: core/ffi.h); a block 0 of a newer format or damaged is an error */
extern SiftApiRel sift_api_open(Oid relid, LOCKMODE lock);
extern void sift_api_close(SiftApiRel *r, LOCKMODE lock);
extern const char *sift_api_am_name(SiftApiAm am);

static inline bool
sift_api_am_is_derived(SiftApiAm am)
{
	return am >= SIFT_API_PROJ && am <= SIFT_API_SCOPE;
}

/* The access method of a relation by its name in pg_am. */
extern bool sift_api_am_of(Relation rel, SiftApiAm *am);
extern bool sift_api_am_by_oid(Oid amoid, SiftApiAm *am);

/*
 * An error unless the row the SQL declared has these columns: the guard against a column that moved in the SQL or in the C. The SQL of an earlier release (the library is installed before
 * ALTER EXTENSION UPDATE, or the release candidate of the version) may lack the last columns: it has nmin of them at least, and tuplestore_putvalues reads only those it has.
 */
extern void sift_api_check_desc(TupleDesc desc, const Oid *types, int nmin, int ncols);

/* numeric of hundredths ("12.34" for 1234), the value of a numeric(n, 2) column; the share and the ratio round half up; the whole must not be 0 */
extern Datum sift_api_percent(uint64 part, uint64 whole);
extern Datum sift_api_ratio(uint64 num, uint64 den);

/* The name of why the end of the file is not cut (the SiftShrinkBlock of a metapage), NULL when nothing blocks it */
extern const char *sift_api_shrink_blocked_by(uint16 shrink_blocked);

/*
 * The space of a relation: the file, the blocks the allocator holds free (reusable: no snapshot reads them; pending: one may), the parts or segments and the rows. The row of sift.space, and what
 * sift.status takes its footprint from. busy_known is false on a standby (a lock probe writes nothing, but nobody maintains there).
 */
typedef struct SiftApiSpace
{
	int64		relation_blocks;
	int64		high_water;
	int64		used_blocks;
	int64		free_blocks;
	int64		reusable_blocks;
	int64		tail_blocks;
	int64		pending_blocks;
	int64		struct_pending_blocks;
	int64		free_extents;
	int64		largest_free_extent;
	bool		has_largest;
	int32		parts;
	int64		rows;
	int64		dead_rows;
	int64		bytes;
	bool		has_buffered;
	int64		buffered_rows;	/* the rows of the write buffers, not in a segment yet (Format 1 sift and sift_col) */
	bool		busy_known;
	bool		busy;
	TimestampTz last_shrink;	/* 0: never */
	const char *shrink_blocked_by;
	bool		has_vblocks;
	int64		vblocks_left;
	bool		has_dir_summary;
	int32		l0_open;
	int32		l0_sealed;
	int32		l1_parts;
	int64		granules;
	uint32		maint_failures;
	TimestampTz last_maint_at;
} SiftApiSpace;

enum PartCol
{
	PC_PART_ID,
	PC_PART_GEN,
	PC_LEVEL,
	PC_KIND,
	PC_ROWS,
	PC_DEAD_ROWS,
	PC_BYTES,
	PC_GRANULES,
	PC_EXTENTS,
	PC_HAS_DV,
	PC_UNFROZEN,
	PC_MIN_XID,
	PC_MAX_XID,
	PC_PREAGG_BYTES,
	PC_NCOLS
};

typedef struct PartRow
{
	ReturnSetInfo *rsi;
	Datum		v[PC_NCOLS];
	bool		nulls[PC_NCOLS];
} PartRow;

static inline void
part_row_begin(PartRow *row, const char *kind)
{
	memset(row->v, 0, sizeof(row->v));
	memset(row->nulls, true, sizeof(row->nulls));
	row->nulls[PC_KIND] = false;
	row->v[PC_KIND] = CStringGetTextDatum(kind);
}

static inline void
part_row_set(PartRow *row, int col, Datum d)
{
	row->v[col] = d;
	row->nulls[col] = false;
}

static inline void
part_row_emit(PartRow *row)
{
	tuplestore_putvalues(row->rsi->setResult, row->rsi->setDesc, row->v, row->nulls);
}

enum StatusCol
{
	ST_RELATION,
	ST_TABLE_NAME,
	ST_AM,
	ST_FORMAT_MAJOR,
	ST_FORMAT_MINOR,
	ST_FORMAT_NOTE,
	ST_STATE,
	ST_QUARANTINED,
	ST_QUARANTINE_REASON,
	ST_LIVE_ROWS,
	ST_DEAD_ROWS,
	ST_DIRTY_ROWS,
	ST_DEAD_PCT,
	ST_SIZE_BYTES,
	ST_HEAP_BYTES,
	ST_B_PER_ROW,
	ST_COMPRESSION_RATIO,
	ST_UTIL_PCT,
	ST_DATA_BYTES,
	ST_META_BYTES,
	ST_SCOPE_BYTES,
	ST_SKIP_BYTES,
	ST_FREE_BYTES,
	ST_REUSABLE_BYTES,
	ST_SLACK_BYTES,
	ST_PARTITIONS,
	ST_L0_SLABS,
	ST_L0_PARTS,
	ST_L1_PARTS,
	ST_L2_PARTS,
	ST_HOT_PARTS,
	ST_COLD_PARTS,
	ST_GRANULES,
	ST_SCOPES,
	ST_VBLOCKS_LEFT,
	ST_MAINT_RUNNING,
	ST_MAINT_DUE,
	ST_MAINT_FAILURES,
	ST_LAST_MAINT_AT,
	ST_LAST_SHRINK_AT,
	ST_SHRINK_BLOCKED_BY,
	ST_SHM_MANIFEST_CACHED,
	ST_SHM_MANIFEST_BYTES,
	ST_SHM_HIT_PCT,
	ST_DIRTY_GRANULES,
	ST_STALE_SCOPES,
	ST_STRUCT_PENDING_BLOCKS,
	ST_NCOLS
};

typedef struct StatusRow
{
	Datum		v[ST_NCOLS];
	bool		nulls[ST_NCOLS];
	const char *derived_lag;
	bool		check_derived_lag;
} StatusRow;

static inline void
put(StatusRow *row, int col, Datum d)
{
	row->v[col] = d;
	row->nulls[col] = false;
}

static inline void
put_i64(StatusRow *row, int col, int64 x)
{
	put(row, col, Int64GetDatum(x));
}

static inline void
put_i32(StatusRow *row, int col, int32 x)
{
	put(row, col, Int32GetDatum(x));
}

static inline void
put_bool(StatusRow *row, int col, bool x)
{
	put(row, col, BoolGetDatum(x));
}

static inline void
put_text(StatusRow *row, int col, const char *s)
{
	put(row, col, CStringGetTextDatum(s));
}

static inline void
put_ts(StatusRow *row, int col, TimestampTz t)
{
	if (t != 0)
		put(row, col, TimestampTzGetDatum(t));
}

static inline void
put_percent(StatusRow *row, int col, int64 part, int64 whole)
{
	if (whole > 0)
		put(row, col, sift_api_percent((uint64) Max(part, 0), (uint64) whole));
}

static inline void
put_ratio(StatusRow *row, int col, int64 num, int64 den)
{
	if (den > 0)
		put(row, col, sift_api_ratio((uint64) Max(num, 0), (uint64) den));
}

typedef struct MaintainResult
{
	bool		busy;
	int64		dead_rows;
	int32		promoted;
	int32		merged;
	int64		blocks_before;
	int64		blocks_after;
	SiftMaintStep step;
	uint16		shrink_blocked;
} MaintainResult;

typedef struct SiftInspectOps
{
	void		(*space) (const SiftApiRel *r, SiftApiSpace *space);
	void		(*parts) (PartRow *row, Relation rel);
	void		(*status) (StatusRow *row, const SiftApiRel *r, const SiftApiSpace *space);
	void		(*maintain) (const SiftApiRel *r, MaintainResult *result, bool force);
	int64		(*progress_total) (Relation rel, bool promote);
	void		(*quarantine_mark) (Relation rel, bool already_flagged, int sqlerrcode, const char *reason);
	uint32		(*quarantine_flags) (Relation rel);
	bool		maintain_with_promote;
	bool		quarantine_on_write;
	bool		(*long_words) (Relation rel);
	bool		(*l0_backlog_due) (Relation rel);
	const char *format_note[SIFT_API_SCOPE + 1];
} SiftInspectOps;

extern const SiftInspectOps sift_directory_inspect_ops;
extern const SiftInspectOps sift_f1_table_inspect_ops;
extern const SiftInspectOps sift_f2_inspect_ops;

extern bool sift_inspect_lock_busy(const LOCKTAG *tag, LOCKMODE mode);
extern void sift_inspect_maintain_table_acl(Relation rel);
extern const SiftInspectOps *sift_meta_inspect_ops(SiftMetaPeek peek, bool table);
extern const SiftInspectOps *sift_meta_quarantine_ops(SiftMetaPeek peek);

/* bm25/analyze/sql.c: requires an index OID, with no default selection */
struct SiftAnalyzerConfig;

/* core/handler.c */
extern PGDLLEXPORT Datum sift_handler(PG_FUNCTION_ARGS);
/* The result of a SQL function that returns a row type: the values and nulls in the columns its declaration gives */
extern Datum sift_result_row(FunctionCallInfo fcinfo, Datum *values, bool *nulls);

/* bm25/funcs.c */
extern PGDLLEXPORT Datum sift_match(PG_FUNCTION_ARGS);			/* (text, text) bool */
extern PGDLLEXPORT Datum sift_match_idx(PG_FUNCTION_ARGS);		/* (text, text, oid) bool */
extern PGDLLEXPORT Datum sift_match_support(PG_FUNCTION_ARGS);	/* (internal) internal */
extern PGDLLEXPORT Datum sift_matchsel(PG_FUNCTION_ARGS);		/* restrict estimator */
extern PGDLLEXPORT Datum sift_score(PG_FUNCTION_ARGS);			/* (tid) real, scan-projected */
extern PGDLLEXPORT Datum sift_max_score(PG_FUNCTION_ARGS);		/* (tid) real, scan-projected */
extern PGDLLEXPORT Datum sift_highlight(PG_FUNCTION_ARGS);		/* (text, text, text, text, regclass) text */
extern PGDLLEXPORT Datum sift_tokenize(PG_FUNCTION_ARGS);		/* SRF */
extern PGDLLEXPORT Datum sift_parse_query(PG_FUNCTION_ARGS);	/* (text, regclass) text */
extern PGDLLEXPORT Datum sift_field_query(PG_FUNCTION_ARGS);	/* (text, text, regclass) text */

/* bm25/maint.c (sift_segments, sift_segment_postings, sift_verify: bm25/segment/sql.c) */
extern PGDLLEXPORT Datum sift_promote(PG_FUNCTION_ARGS);		/* (regclass) int */
extern PGDLLEXPORT Datum sift_merge(PG_FUNCTION_ARGS);			/* (regclass) int */
extern PGDLLEXPORT Datum sift_segments(PG_FUNCTION_ARGS);		/* SRF */
extern PGDLLEXPORT Datum sift_segment_postings(PG_FUNCTION_ARGS);	/* SRF */
extern PGDLLEXPORT Datum sift_verify(PG_FUNCTION_ARGS);			/* (regclass, bool) void */

/* bm25/funcs.c, bm25/segment/sql.c */
extern PGDLLEXPORT Datum sift_version(PG_FUNCTION_ARGS);		/* () text */
extern PGDLLEXPORT Datum sift_build_info(PG_FUNCTION_ARGS);	/* () setof (name text, value text) */
extern PGDLLEXPORT Datum sift_index_info(PG_FUNCTION_ARGS);		/* (regclass) record */
extern PGDLLEXPORT Datum sift_index_format(PG_FUNCTION_ARGS);	/* (regclass) record */
extern PGDLLEXPORT Datum sift_worker_state(PG_FUNCTION_ARGS);	/* (regclass) record */
extern Datum sift_worker_state_dir(PG_FUNCTION_ARGS);
extern Datum sift_worker_history_dir(PG_FUNCTION_ARGS);
extern PGDLLEXPORT Datum sift_progress_rows(PG_FUNCTION_ARGS);	/* () setof record: the maintenance jobs that run now (sift.progress) */
extern PGDLLEXPORT Datum sift_quarantine_rows(PG_FUNCTION_ARGS);	/* () setof record: the index files recorded as damaged in this database */
extern PGDLLEXPORT Datum sift_worker_history(PG_FUNCTION_ARGS);	/* (regclass) record: when the last step ended well, its job and time, the failures noted */

/* core/jsonbuild.c */
extern PGDLLEXPORT Datum sift_json_build_object(PG_FUNCTION_ARGS);	/* (VARIADIC "any") json */
extern void sift_json_build_object_swap(Query *q);	/* the calls of json_build_object in a query tree call sift.json_build_object */

/* bm25/facet/facet.c */
extern PGDLLEXPORT Datum sift_facet_counts(PG_FUNCTION_ARGS);	/* SRF */

#endif	/* SIFT_INSPECT_OPS_H */

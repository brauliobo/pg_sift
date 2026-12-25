#ifndef SIFT_INSPECT_OPS_H
#define SIFT_INSPECT_OPS_H

#include "datatype/timestamp.h"
#include "funcapi.h"
#include "storage/lock.h"

#include "core/maint/sched.h"
#include "core/sql/api.h"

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
extern void sift_inspect_set_busy(SiftApiSpace *space, bool busy);
extern void sift_inspect_maintain_table_acl(Relation rel);
extern bool sift_meta_inspect_compatible(SiftMetaPeek peek, SiftApiAm am);
extern const SiftInspectOps *sift_meta_inspect_ops(SiftMetaPeek peek, bool table);
extern const SiftInspectOps *sift_meta_quarantine_ops(SiftMetaPeek peek);

#endif

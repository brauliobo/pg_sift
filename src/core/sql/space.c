/*
 * core/sql/space.c - sift.space(rel): the space of a sift index, a sift_col index or a sift_table in one row, Format 1 and Format 2.0, and the reader of it that sift.status shares (sql_api.h).
 *
 * Format 1 (sift, sift_col) walks the runs the directory and the free list account for, as sift.col_space did; a sift_table of Format 1 counts the free list of its file; Format 2.0 reads the
 * metapage and the allocator (core/f2/fsm/fsm.h) for either access method, and the manifest for the parts.
 */
#include "postgres.h"

#include "access/xlog.h"
#include "catalog/pg_type_d.h"
#include "funcapi.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "storage/lock.h"
#include "utils/builtins.h"

#include "core/sql/inspect_ops.h"

PG_FUNCTION_INFO_V1(sift_space);

/* columns of sift.space, in the order of sql/6.0/15-unified-api.sql */
enum SpaceCol
{
	SPC_AM,
	SPC_RELATION_BLOCKS,
	SPC_HIGH_WATER,
	SPC_USED_BLOCKS,
	SPC_FREE_BLOCKS,
	SPC_REUSABLE_BLOCKS,
	SPC_PENDING_BLOCKS,
	SPC_FREE_EXTENTS,
	SPC_LARGEST_FREE_EXTENT,
	SPC_PARTS,
	SPC_ROWS,
	SPC_DEAD_ROWS,
	SPC_BYTES,
	SPC_MAINTENANCE_BUSY,
	SPC_LAST_SHRINK,
	SPC_SHRINK_BLOCKED_BY,
	SPC_VBLOCKS_LEFT,
	SPC_TAIL_BLOCKS,
	SPC_NCOLS
};

static const Oid space_types[SPC_NCOLS] = {
	TEXTOID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT4OID, INT8OID, INT8OID, INT8OID, BOOLOID, TIMESTAMPTZOID, TEXTOID, INT8OID, INT8OID
};

/* Whether a lock of the mode would have to wait for another session, read from the lock manager: a read-only scrape acquires nothing */
bool
sift_inspect_lock_busy(const LOCKTAG *tag, LOCKMODE mode)
{
	int			holders;
	VirtualTransactionId *conflicts = GetLockConflicts(tag, mode, &holders);

	pfree(conflicts);
	return holders > 0;
}

void
sift_inspect_set_busy(SiftApiSpace *s, bool busy)
{
	s->busy_known = !RecoveryInProgress();
	s->busy = s->busy_known && busy;
}

SiftApiSpace
sift_api_space(const SiftApiRel *r)
{
	SiftApiSpace s = {0};

	s.relation_blocks = RelationGetNumberOfBlocks(r->rel);
	if (r->peek.status == SIFT_FMT_EMPTY)
	{
		s.busy_known = true;
		s.has_vblocks = r->am == SIFT_API_TABLE;
		s.vblocks_left = (int64) MaxBlockNumber;
		return s;
	}
	r->inspect->space(r, &s);
	return s;
}

Datum
sift_space(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	SiftApiRel	r;
	SiftApiSpace s;
	Datum		v[SPC_NCOLS] = {0};
	bool		nulls[SPC_NCOLS] = {false};

	InitMaterializedSRF(fcinfo, 0);
	sift_api_check_desc(rsi->setDesc, space_types, SPC_NCOLS - 1, SPC_NCOLS);
	r = sift_api_open(PG_GETARG_OID(0), AccessShareLock);
	s = sift_api_space(&r);
	v[SPC_AM] = CStringGetTextDatum(sift_api_am_name(r.am));
	v[SPC_RELATION_BLOCKS] = Int64GetDatum(s.relation_blocks);
	v[SPC_HIGH_WATER] = Int64GetDatum(s.high_water);
	v[SPC_USED_BLOCKS] = Int64GetDatum(s.used_blocks);
	v[SPC_FREE_BLOCKS] = Int64GetDatum(s.free_blocks);
	v[SPC_REUSABLE_BLOCKS] = Int64GetDatum(s.reusable_blocks);
	v[SPC_PENDING_BLOCKS] = Int64GetDatum(s.pending_blocks);
	v[SPC_FREE_EXTENTS] = Int64GetDatum(s.free_extents);
	nulls[SPC_LARGEST_FREE_EXTENT] = !s.has_largest;
	v[SPC_LARGEST_FREE_EXTENT] = Int64GetDatum(s.largest_free_extent);
	v[SPC_PARTS] = Int32GetDatum(s.parts);
	v[SPC_ROWS] = Int64GetDatum(s.rows);
	v[SPC_DEAD_ROWS] = Int64GetDatum(s.dead_rows);
	v[SPC_BYTES] = Int64GetDatum(s.bytes);
	nulls[SPC_MAINTENANCE_BUSY] = !s.busy_known;
	v[SPC_MAINTENANCE_BUSY] = BoolGetDatum(s.busy);
	nulls[SPC_LAST_SHRINK] = s.last_shrink == 0;
	v[SPC_LAST_SHRINK] = TimestampTzGetDatum(s.last_shrink);
	nulls[SPC_SHRINK_BLOCKED_BY] = s.shrink_blocked_by == NULL;
	if (s.shrink_blocked_by != NULL)
		v[SPC_SHRINK_BLOCKED_BY] = CStringGetTextDatum(s.shrink_blocked_by);
	nulls[SPC_VBLOCKS_LEFT] = !s.has_vblocks;
	v[SPC_VBLOCKS_LEFT] = Int64GetDatum(s.vblocks_left);
	v[SPC_TAIL_BLOCKS] = Int64GetDatum(s.tail_blocks);
	tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	sift_api_close(&r, AccessShareLock);
	return (Datum) 0;
}

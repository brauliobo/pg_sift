/*
 * core/sql/status.c - sift.status(rel): everything about one sift index, sift_col index or sift_table (or every one the caller may look at, rel NULL), one row each, from the metapage, the
 * directory or the manifest and the headers of the parts: no data page is read. Format 1 and Format 2.0 alike; NULL is not applicable or not known, 0 is measured zero.
 *
 * The function never fails for a relation: one that is invalid, locked by another session, quarantined, of a newer format or unreadable is a row too, with what can be said of it. Each relation is
 * read in a subtransaction of its own, so a damaged one costs its row and not the scrape; a cancel is not swallowed. state is, in this order, building, invalid, locked, quarantined, failing (a background step
 * failed since the last one that ended well), maintaining (a promotion, a merge or a VACUUM holds it) or ready; Format 1 is ready: upgrading it is optional.
 *
 * maint_due is the first, in the order of the spec, of the reasons that need no threshold of a worker: a slab or a pending deletion waits, a column delta chain is as long as a fold is asked for, a compaction plan is not empty, a part has the dead
 * rows the rewrite wants, a scope summary is stale, a partition is splitting, or the free end of the file is what a tail shrink takes. Where the part headers are read (granules, slack, skip_bytes)
 * the cost is one header page for each part. dirty_rows of Format 2.0 is the rows of the slab of each partition (the headers of its pages) and the deletes its pending chain holds, so a partition
 * with neither costs nothing; granules of a Format 1 sift_col is the units its directory lists, the number the planner prices.
 */
#include "postgres.h"

#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/pg_class.h"
#include "catalog/pg_index.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "commands/progress.h"
#include "datatype/timestamp.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "storage/lmgr.h"
#include "utils/backend_status.h"
#include "utils/builtins.h"
#include "utils/rel.h"
#include "utils/resowner.h"
#include "utils/syscache.h"

#include "col/pg.h"
#include "core/derived.h"
#include "core/inspect.h"
#include "core/memtrack.h"
#include "core/quarantine/quarantine.h"
#include "core/sql/inspect_ops.h"
#include "core/subxact.h"
#include "table/dispatch.h"

PG_FUNCTION_INFO_V1(sift_status);
PG_FUNCTION_INFO_V1(sift_status_health);
PG_FUNCTION_INFO_V1(sift_derived_lag);
PG_FUNCTION_INFO_V1(sift_table_options_unapplied);
PG_FUNCTION_INFO_V1(sift_l0_backlog_due);

/* columns of sift.status, in the order of sql/6.0/15-unified-api.sql (+ derived_lag for sift_internal.status_health) */
static const Oid status_types[ST_NCOLS + 1] = {
	REGCLASSOID, REGCLASSOID, TEXTOID, INT2OID, INT2OID, TEXTOID, TEXTOID, BOOLOID, TEXTOID,
	INT8OID, INT8OID, INT8OID, NUMERICOID,
	INT8OID, INT8OID, NUMERICOID, NUMERICOID, NUMERICOID,
	INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID,
	INT4OID, INT4OID, INT4OID, INT4OID, INT4OID, INT4OID, INT4OID, INT8OID, INT2OID, INT8OID,
	BOOLOID, TEXTOID, INT4OID, TIMESTAMPTZOID, TIMESTAMPTZOID, TEXTOID,
	BOOLOID, INT8OID, NUMERICOID, INT8OID, INT2OID, INT8OID, TEXTOID
};

/* A relation to report: found in pg_class, not yet opened */
typedef struct Candidate
{
	Oid			relid;
	Oid			heap;			/* the table of an index, the relation itself for a sift_table */
	SiftApiAm	am;
	bool		valid;			/* an index that is valid and ready */
	bool		building;
} Candidate;

static List *
active_indexes(void)
{
	List	   *indexes = NIL;
	List	   *reindex_pids = NIL;
	int			nbackends = pgstat_fetch_stat_numbackends();

	for (int i = 1; i <= nbackends; i++)
	{
		const PgBackendStatus *be = &pgstat_get_local_beentry_by_index(i)->backendStatus;
		int64		command = be->st_progress_param[PROGRESS_CREATEIDX_COMMAND];
		Oid			index = (Oid) be->st_progress_param[PROGRESS_CREATEIDX_INDEX_OID];

		if (be->st_databaseid != MyDatabaseId || be->st_progress_command != PROGRESS_COMMAND_CREATE_INDEX)
			continue;
		if (OidIsValid(index))
			indexes = lappend_oid(indexes, index);
		if (command == PROGRESS_CREATEIDX_COMMAND_REINDEX_CONCURRENTLY)
			reindex_pids = lappend_int(reindex_pids, be->st_procpid);
	}
	if (reindex_pids != NIL)
	{
		LockData   *locks = GetLockStatusData();

		/* REINDEX CONCURRENTLY holds both generations across its progress updates. */
		for (int i = 0; i < locks->nelements; i++)
		{
			const LockInstanceData *lock = &locks->locks[i];
			const LOCKTAG *tag = &lock->locktag;

			if (tag->locktag_type == LOCKTAG_RELATION && tag->locktag_field1 == MyDatabaseId &&
				(lock->holdMask & LOCKBIT_ON(ShareUpdateExclusiveLock)) && list_member_int(reindex_pids, lock->pid))
				indexes = lappend_oid(indexes, tag->locktag_field2);
		}
		pfree(locks->locks);
		pfree(locks);
		list_free(reindex_pids);
	}
	return indexes;
}

static void
put_ratio(StatusRow *row, int col, int64 num, int64 den)
{
	if (den > 0)
		put(row, col, sift_api_ratio((uint64) Max(num, 0), (uint64) den));
}

static void
row_begin(StatusRow *row, const Candidate *c)
{
	row->derived_lag = NULL;
	memset(row->v, 0, sizeof(row->v));
	memset(row->nulls, true, sizeof(row->nulls));
	put(row, ST_RELATION, ObjectIdGetDatum(c->relid));
	put(row, ST_TABLE_NAME, ObjectIdGetDatum(c->heap));
	put_text(row, ST_AM, sift_api_am_name(c->am));
}

static bool
inspect_rel_flag(Oid relid, bool (*fn)(Relation rel))
{
	Relation	rel;
	bool		result = false,
				busy;

	if (!sift_may_inspect(relid))
		return false;
	rel = sift_try_open_listed(relid, AccessShareLock, &busy);
	if (rel != NULL)
	{
		result = fn(rel);
		relation_close(rel, AccessShareLock);
	}
	return result;
}

static bool
table_options_unapplied_cb(Relation rel)
{
	if (!sift_tbl_is_table(rel))
		return false;
	{
		SiftMetaPeek peek = sift_meta_peek_format(rel);

		if (peek.status == SIFT_FMT_KNOWN)
		{
			const SiftTableFormatOps *ops = sift_tbl_ops_of_major(peek.major);

			return ops->options_unapplied != NULL && ops->options_unapplied(rel);
		}
	}
	return false;
}

static bool
l0_backlog_due_cb(Relation rel)
{
	SiftMetaPeek peek;
	const SiftInspectOps *ops;

	if (rel->rd_rel->relkind != RELKIND_INDEX)
		return false;
	peek = sift_meta_peek_format(rel);
	ops = sift_meta_inspect_ops(peek, false);
	return ops != NULL && ops->l0_backlog_due != NULL && ops->l0_backlog_due(rel);
}

/* A sift_table whose key_order or declared paths came after parts that are not in them: a restore loads the rows before the options; VACUUM FULL writes the parts again under them */
Datum
sift_table_options_unapplied(PG_FUNCTION_ARGS)
{
	PG_RETURN_BOOL(inspect_rel_flag(PG_GETARG_OID(0), table_options_unapplied_cb));
}

/* Whether a Format 2.0 sift_col index has a partition whose L0 compaction predicate (sift_compact_l0_due) is true */
Datum
sift_l0_backlog_due(PG_FUNCTION_ARGS)
{
	PG_RETURN_BOOL(inspect_rel_flag(PG_GETARG_OID(0), l0_backlog_due_cb));
}

/* heap_bytes of an index: the file of its table, where the table is not locked against a reader */
static void
fill_heap_bytes(StatusRow *row, const Candidate *c, int64 size)
{
	Relation	heap;
	bool		busy;

	if (c->heap == c->relid || (heap = sift_try_open_listed(c->heap, AccessShareLock, &busy)) == NULL)
		return;
	put_i64(row, ST_HEAP_BYTES, (int64) RelationGetNumberOfBlocks(heap) * BLCKSZ);
	put_ratio(row, ST_COMPRESSION_RATIO, (int64) RelationGetNumberOfBlocks(heap) * BLCKSZ, size);
	relation_close(heap, AccessShareLock);
}

static const char *
state_of(const SiftApiSpace *sp, int64 failures)
{
	return failures > 0 ? "failing" : sp->busy ? "maintaining" : "ready";
}

static void
fill_common(StatusRow *row, const Candidate *c, const SiftApiRel *r, const SiftApiSpace *sp)
{
	int64		size = sp->relation_blocks * BLCKSZ;
	int64		live = sp->rows - sp->dead_rows;

	put_i64(row, ST_LIVE_ROWS, live);
	put_i64(row, ST_DEAD_ROWS, sp->dead_rows);
	if (sp->has_buffered)
		put_i64(row, ST_DIRTY_ROWS, sp->buffered_rows);
	put_percent(row, ST_DEAD_PCT, sp->dead_rows, sp->rows);
	put_i64(row, ST_SIZE_BYTES, size);
	fill_heap_bytes(row, c, size);
	put_ratio(row, ST_B_PER_ROW, size, live);
	put_i64(row, ST_FREE_BYTES, sp->free_blocks * BLCKSZ);
	put_i64(row, ST_REUSABLE_BYTES, sp->reusable_blocks * BLCKSZ);
	if (r->am == SIFT_API_TABLE)
		put_i64(row, ST_VBLOCKS_LEFT, sp->vblocks_left);
	if (sp->busy_known)
		put_bool(row, ST_MAINT_RUNNING, sp->busy);
	put_ts(row, ST_LAST_SHRINK_AT, sp->last_shrink);
	if (sp->shrink_blocked_by != NULL)
		put_text(row, ST_SHRINK_BLOCKED_BY, sp->shrink_blocked_by);
}

static void
put_format(StatusRow *row, const SiftApiRel *r, int64 size)
{
	const char *note;

	if (r->inspect != NULL || r->peek.status == SIFT_FMT_OTHER)
	{
		put(row, ST_FORMAT_MAJOR, Int16GetDatum((int16) r->peek.major));
		put(row, ST_FORMAT_MINOR, Int16GetDatum((int16) r->peek.minor));
	}
	if (r->peek.status == SIFT_FMT_OTHER)
		note = psprintf("Format %u.%u, written by a newer release", r->peek.major, r->peek.minor);
	else if (r->peek.status == SIFT_FMT_BAD)
		note = "block 0 is not a metapage of pg_sift";
	else if (size == 0 || r->inspect == NULL)
		note = "empty";
	else if (r->inspect->format_note[r->am] != NULL)
	{
		if (r->am == SIFT_API_COL && r->peek.major == SIFT_FORMAT_MAJOR &&
			sift_col_is_scope_journal(r->rel))
			note = psprintf("Format %u.%u (stays in Format 1)", r->peek.major, r->peek.minor);
		else
			note = r->inspect->format_note[r->am];
	}
	else if (r->am == SIFT_API_BM25 && r->peek.major == SIFT_FORMAT_MAJOR && r->peek.minor >= SIFT_FORMAT_MINOR)
		note = psprintf("Format %u.%u (current)", r->peek.major, r->peek.minor);
	else
		note = psprintf("Format %u.%u", r->peek.major, r->peek.minor);
	if (row->nulls[ST_FORMAT_NOTE])
		put_text(row, ST_FORMAT_NOTE, note);
}

static bool
is_quarantined(const SiftApiRel *r)
{
	return (r->peek.status != SIFT_FMT_BAD && (r->peek.flags & SIFT_META_QUARANTINED) != 0) || (r->rel->rd_rel->relkind == RELKIND_INDEX && sift_index_quarantined(r->rel));
}

static void
put_quarantine(StatusRow *row, const SiftApiRel *r, bool quarantined)
{
	char	   *reason = quarantined && r->rel->rd_rel->relkind == RELKIND_INDEX ? sift_quarantine_reason(r->rel) : NULL;

	put_bool(row, ST_QUARANTINED, quarantined);
	if (reason != NULL)
		put_text(row, ST_QUARANTINE_REASON, reason);
}

/* The row of one relation; false for one the caller may not look at or that is gone */
static bool
status_one(const Candidate *c, StatusRow *row)
{
	SiftApiRel	r = {.am = c->am};
	SiftApiSpace sp;
	int64		size;
	bool		quarantined,
				busy;
	bool		derived = sift_api_am_is_derived(c->am);

	if (!sift_may_inspect(c->heap))
		return false;
	row_begin(row, c);
	if (!c->valid)
	{
		put_text(row, ST_STATE, c->building ? "building" : "invalid");
		return true;
	}
	Relation    heap = derived ? sift_try_open_listed(c->heap, AccessShareLock, &busy) : NULL;
	Relation    base = NULL;

	if (derived && heap == NULL)
	{
		if (busy)
			put_text(row, ST_STATE, "locked");
		return busy;
	}
	if (heap != NULL)
	{
		Oid         oid = sift_derived_base_oid(heap, c->relid);

		base = oid == c->heap ? heap : OidIsValid(oid) ? sift_try_open_listed(oid, AccessShareLock, &busy) : NULL;
		if (base == NULL && busy)
		{
			relation_close(heap, AccessShareLock);
			put_text(row, ST_STATE, "locked");
			return true;
		}
	}
	r.rel = sift_try_open_listed(c->relid, AccessShareLock, &busy);
	if (r.rel == NULL && busy)
		put_text(row, ST_STATE, "locked");
	if (r.rel == NULL)
	{
		if (base != NULL && base != heap)
			relation_close(base, AccessShareLock);
		if (heap != NULL)
			relation_close(heap, AccessShareLock);
		return busy;
	}
	r.peek = sift_meta_peek_format(r.rel);
	r.inspect = sift_meta_inspect_ops(r.peek, r.am == SIFT_API_TABLE);
	size = (int64) RelationGetNumberOfBlocks(r.rel) * BLCKSZ;
	quarantined = is_quarantined(&r);
	put_quarantine(row, &r, quarantined);
	if (r.peek.status == SIFT_FMT_OTHER || r.peek.status == SIFT_FMT_BAD || quarantined ||
		!sift_meta_inspect_compatible(r.peek, r.am))
	{
		put_text(row, ST_STATE, quarantined ? "quarantined" : "invalid");
		put_i64(row, ST_SIZE_BYTES, size);
	}
	else if (derived)
	{
		put_i64(row, ST_SIZE_BYTES, size);
		fill_heap_bytes(row, c, size);
		if (r.peek.status == SIFT_FMT_EMPTY)
			put_text(row, ST_STATE, "building");
		else
			sift_derived_status(row, heap, base, r.rel);
	}
	else
	{
		sp = sift_api_space(&r);
		fill_common(row, c, &r, &sp);
		if (r.inspect != NULL)
			r.inspect->status(row, &r, &sp);
		put_text(row, ST_STATE, state_of(&sp, row->nulls[ST_MAINT_FAILURES] ? 0 : DatumGetInt32(row->v[ST_MAINT_FAILURES])));
	}
	put_format(row, &r, size);
	relation_close(r.rel, AccessShareLock);
	if (base != NULL && base != heap)
		relation_close(base, AccessShareLock);
	if (heap != NULL)
		relation_close(heap, AccessShareLock);
	return true;
}

static void
row_unreadable(StatusRow *row, const Candidate *c, const char *message)
{
	row_begin(row, c);
	put_text(row, ST_STATE, "invalid");
	put_text(row, ST_FORMAT_NOTE, psprintf("unreadable: %s", message));
}

typedef struct StatusSubCtx
{
	const Candidate *c;
	StatusRow  *row;
	bool		emit;
} StatusSubCtx;

static void
status_one_cb(void *arg)
{
	StatusSubCtx *ctx = arg;

	ctx->emit = status_one(ctx->c, ctx->row);
}

/* One relation in a subtransaction of its own: an error rolls back what it took and is the row; a cancel goes on */
static bool
status_guarded(const Candidate *c, StatusRow *row, MemoryContext scratch)
{
	MemoryContext oldcontext = CurrentMemoryContext;
	StatusSubCtx ctx = {.c = c,.row = row};
	ErrorData  *edata = sift_run_in_subxact(status_one_cb, &ctx, scratch, oldcontext,
											  (row->check_derived_lag || sift_api_am_is_derived(c->am)) ? SIFT_SUBXACT_ROLLBACK : 0);

	if (edata != NULL)
	{
		MemoryContextSwitchTo(scratch);
		row_unreadable(row, c, edata->message);
		MemoryContextSwitchTo(oldcontext);
		FreeErrorData(edata);
		return true;
	}
	return ctx.emit;
}

/* The relation as a candidate: an index of sift or sift_col, or a sift_table; NULL for any other */
static Candidate *
candidate_of(const Form_pg_class cls)
{
	Candidate  *c;
	SiftApiAm	am;
	Oid			heap;
	bool		valid;
	bool		index = cls->relkind == RELKIND_INDEX;

	if (!(index || cls->relkind == RELKIND_RELATION || cls->relkind == RELKIND_MATVIEW) || !sift_api_am_by_oid(cls->relam, &am))
		return NULL;
	if (index == (am == SIFT_API_TABLE))
		return NULL;
	heap = cls->oid;
	valid = true;
	if (index)
	{
		HeapTuple	itup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(cls->oid));

		if (!HeapTupleIsValid(itup))
			return NULL;
		heap = ((Form_pg_index) GETSTRUCT(itup))->indrelid;
		valid = ((Form_pg_index) GETSTRUCT(itup))->indisvalid && ((Form_pg_index) GETSTRUCT(itup))->indisready;
		ReleaseSysCache(itup);
	}
	c = palloc0(sizeof(Candidate));
	c->relid = cls->oid;
	c->am = am;
	c->heap = heap;
	c->valid = valid;
	return c;
}

static List *
one_candidate(Oid relid)
{
	HeapTuple	tup = SearchSysCache1(RELOID, ObjectIdGetDatum(relid));
	Candidate  *c;

	if (!HeapTupleIsValid(tup))
		return NIL;
	c = candidate_of((Form_pg_class) GETSTRUCT(tup));
	ReleaseSysCache(tup);
	return c == NULL ? NIL : list_make1(c);
}

static List *
all_candidates(void)
{
	Relation	pg_class = table_open(RelationRelationId, AccessShareLock);
	TableScanDesc scan = table_beginscan_catalog(pg_class, 0, NULL);
	HeapTuple	tup;
	List	   *found = NIL;

	while ((tup = heap_getnext(scan, ForwardScanDirection)) != NULL)
	{
		Candidate  *c;

		CHECK_FOR_INTERRUPTS();
		c = candidate_of((Form_pg_class) GETSTRUCT(tup));
		if (c != NULL)
			found = lappend(found, c);
	}
	table_endscan(scan);
	table_close(pg_class, AccessShareLock);
	return found;
}

static Datum
status_run(PG_FUNCTION_ARGS, bool with_health)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	MemoryContext scratch;
	List	   *found;
	List	   *builds = NIL;
	bool		scanned = false;
	int			expected = with_health ? ST_NCOLS + 1 : ST_NCOLS;

	InitMaterializedSRF(fcinfo, 0);
	sift_api_check_desc(rsi->setDesc, status_types, with_health ? expected : ST_DIRTY_GRANULES, expected);
	found = PG_ARGISNULL(0) ? all_candidates() : one_candidate(PG_GETARG_OID(0));
	scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift status");
	foreach_ptr(Candidate, c, found)
	{
		StatusRow	row = {.check_derived_lag = with_health};

		CHECK_FOR_INTERRUPTS();
		if (!c->valid)
		{
			if (!scanned)
				builds = active_indexes();
			scanned = true;
			c->building = list_member_oid(builds, c->relid);
		}
		if (status_guarded(c, &row, scratch))
		{
			if (with_health)
			{
				Datum		v[ST_NCOLS + 1];
				bool		nulls[ST_NCOLS + 1];

				memcpy(v, row.v, sizeof(row.v));
				memcpy(nulls, row.nulls, sizeof(row.nulls));
				nulls[ST_NCOLS] = row.derived_lag == NULL;
				v[ST_NCOLS] = row.derived_lag != NULL ? CStringGetTextDatum(row.derived_lag) : (Datum) 0;
				tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
			}
			else
				tuplestore_putvalues(rsi->setResult, rsi->setDesc, row.v, row.nulls);
		}
		MemoryContextReset(scratch);
	}
	MemoryContextDelete(scratch);
	list_free(builds);
	return (Datum) 0;
}

Datum
sift_status(PG_FUNCTION_ARGS)
{
	return status_run(fcinfo, false);
}

Datum
sift_status_health(PG_FUNCTION_ARGS)
{
	return status_run(fcinfo, true);
}

Datum
sift_derived_lag(PG_FUNCTION_ARGS)
{
	List	   *found = one_candidate(PG_GETARG_OID(0));
	StatusRow	row = {.check_derived_lag = true};
	MemoryContext scratch;
	text	   *detail = NULL;

	if (found == NIL || !sift_api_am_is_derived(((Candidate *) linitial(found))->am))
		PG_RETURN_NULL();
	scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift derived health");
	if (status_guarded(linitial(found), &row, scratch) && row.derived_lag != NULL)
		detail = cstring_to_text(row.derived_lag);
	MemoryContextDelete(scratch);
	if (detail == NULL)
		PG_RETURN_NULL();
	PG_RETURN_TEXT_P(detail);
}

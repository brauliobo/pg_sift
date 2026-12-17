/*
 * core/meta_peek.c - the format of a relation from its block 0 (core/meta_peek.h).
 */
#include "postgres.h"

#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/pg_class.h"
#include "catalog/pg_index.h"
#include "datatype/timestamp.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"

#include "core/maint/options.h"
#include "col/api/rel.h"
#include "core/shm/dsmreg.h"
#include "col/f2/meta.h"
#include "col/f2/derived/derived.h"
#include "col/f2/vacuum/run.h"
#include "core/f2/inspect.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/meta.h"
#include "core/f2/meta_prefix.h"
#include "core/f1/page.h"
#include "core/f1/store/store.h"
#include "core/maint/int.h"
#include "core/maint/maint.h"
#include "core/maint/sched.h"
#include "core/quarantine/flags.h"
#include "core/quarantine/quarantine.h"
#include "core/sql/inspect_ops.h"
#include "core/meta_peek.h"
#include "core/ops.h"
#include "core/page_io.h"
#include "core/ring.h"
#include "core/sift.h"
#include "core/subxact.h"
#include "table/dispatch.h"

/* The format of the relations a CREATE INDEX makes */
#define SIFT_NEW_FORMAT_MAJOR	SIFT_FORMAT2_MAJOR

#ifdef SIFT_TESTING
bool		sift_test_create_format1;
#endif

static SiftMetaPeek
peek_page(Page page)
{
	const SiftMetaPageData *meta = (const SiftMetaPageData *) SiftPageGetData(page);
	SiftMetaPeek peek = {.status = SIFT_FMT_BAD};

	if (PageIsNew(page) || !sift_page_layout_ok(page) ||
		SiftPageGetOpaque(page)->type != SIFT_PT_META || SiftPageGetUsed(page) < SIFT_META_BASE_SIZE)
		return peek;
	if (meta->magic != SIFT_MAGIC)
	{
		peek.magic = meta->magic;
		peek.used = SiftPageGetUsed(page);
		return peek;
	}
	peek.major = meta->format_major;
	peek.minor = meta->format_minor;
	peek.status = peek.major == SIFT_FORMAT_MAJOR || peek.major == SIFT_FORMAT2_MAJOR ? SIFT_FMT_KNOWN : SIFT_FMT_OTHER;
	if (peek.major == SIFT_FORMAT_MAJOR)
		peek.flags = meta->flags & SIFT_META_QUARANTINED;
	else if (peek.major == SIFT_FORMAT2_MAJOR)
	{
		uint32		state_flags;

		memcpy(&state_flags, (const char *) meta + SIFT_F2_META_STATE_FLAGS_OFFSET, sizeof(state_flags));
		if (state_flags & SIFT_F2_META_PREFIX_QUARANTINED)
			peek.flags = SIFT_META_QUARANTINED;
	}
	return peek;
}

SiftMetaPeek
sift_meta_peek_format(Relation rel)
{
	SiftMetaPeek peek;
	Buffer		buf;

	if (!RELKIND_HAS_STORAGE(rel->rd_rel->relkind))
		return (SiftMetaPeek) {.status = SIFT_FMT_EMPTY};
	if (!sift_struct_read_active() && sift_col_meta_plan_cache_peek(&rel->rd_locator, &peek))
		return peek;
	if (RelationGetNumberOfBlocks(rel) == 0)
		return (SiftMetaPeek) {.status = SIFT_FMT_EMPTY};
	buf = sift_struct_read_meta(rel);
	if (buf != InvalidBuffer)
		return peek_page(BufferGetPage(buf));
	buf = ReadBuffer(rel, SIFT_METAPAGE_BLKNO);
	Assert(!sift_blk_locked_by_me(buf));
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	peek = peek_page(BufferGetPage(buf));
	UnlockReleaseBuffer(buf);
	sift_col_meta_plan_cache_put_peek(&rel->rd_locator, peek);
	return peek;
}

bool
sift_meta_is_f2(Relation rel)
{
	return sift_meta_peek_format(rel).major == SIFT_FORMAT2_MAJOR;
}

static bool
is_f2_storage(Relation rel)
{
	return (rel->rd_rel->relkind == RELKIND_INDEX && sift_meta_is_f2(rel)) ||
		(rel->rd_rel->relkind == RELKIND_RELATION && sift_tbl_is_table(rel) && sift_meta_resolve_major(rel) == SIFT_FORMAT2_MAJOR);
}

void
sift_maint_storage_failed(Relation rel, const ErrorData *err)
{
	if (is_f2_storage(rel))
		sift_col_meta_note_failure(rel, err);
}

SiftMaintStep
sift_maint_storage_step(Relation rel, const SiftMaintClaim *claim)
{
	if (claim->kind == SIFT_MK_TRACK_SEAL && !is_f2_storage(rel))
	{
		if (sift_col_is_index(rel) && sift_meta_peek_format(rel).major == SIFT_FORMAT_MAJOR)
			return sift_col_f1_track_step(rel);
		return SIFT_MSTEP_DONE;
	}
	if (!is_f2_storage(rel))
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not an index of format major 2 or a sift_table of format major 2", RelationGetRelationName(rel))));
	return sift_f2_maint_step(rel, claim);
}

typedef struct RescanRelCtx
{
	Oid			relid;
	bool		is_derived;
} RescanRelCtx;

static void
rescan_rel_cb(void *arg)
{
	RescanRelCtx *ctx = arg;
	Relation	rel;

	if (!ConditionalLockRelationOid(ctx->relid, AccessShareLock))
		return;
	rel = try_relation_open(ctx->relid, NoLock);
	if (rel == NULL)
	{
		UnlockRelationOid(ctx->relid, AccessShareLock);
		return;
	}
	PG_TRY();
	{
		if (sift_quarantine_needs_mark(rel))
			(void) sift_maint_enqueue_here(&(SiftMaintReq) {.db = MyDatabaseId,.rel = ctx->relid,.kind = SIFT_MK_QUARANTINE_MARK,.tier = SIFT_MAINT_TIER_DEFAULT});
		else if (sift_maint_options(rel)->enabled && !sift_index_quarantined(rel))
		{
			SiftMetaPeek peek = sift_meta_peek_format(rel);

			if (sift_am_is_derived(sift_derived_kind(rel->rd_rel->relam)))
			{
				ctx->is_derived = true;
				if (sift_derived_wants_restart(rel))
					(void) sift_maint_enqueue_here(&(SiftMaintReq) {.db = MyDatabaseId,.rel = ctx->relid,.kind = SIFT_MK_DERIVED_REFRESH,.tier = SIFT_MAINT_TIER_DEFAULT});
			}
			else if ((rel->rd_rel->relkind == RELKIND_INDEX && peek.major == SIFT_FORMAT2_MAJOR) ||
				(rel->rd_rel->relkind == RELKIND_RELATION && sift_tbl_is_table(rel) && peek.major == SIFT_FORMAT2_MAJOR))
				sift_f2_rescan_rel(rel);
			else if (peek.major == SIFT_FORMAT_MAJOR && sift_mops_of(rel) != NULL)
			{
				SiftDirSnapshot *snap = sift_dir_read(rel);
				int			sealed = 0;
				uint32		failures = snap->meta.flags & SIFT_META_FAILURES_MASK;

				for (int i = 0; i < snap->nsegs; i++)
					sealed += snap->segs[i].kind == SIFT_SEG_WBUF_SEALED;
				if (sealed > 0 || failures > 0)
				{
					TimestampTz not_before = (failures > 0 && sift_maint_in_kind_backoff(&snap->meta, sealed > 0)) ?
						sift_maint_f1_retry_at(&snap->meta, sealed > 0) : 0;

					(void) sift_maint_enqueue_here(&(SiftMaintReq) {
						.db = MyDatabaseId, .rel = ctx->relid, .kind = SIFT_MK_BM25_MERGE,
						.tier = SIFT_MAINT_TIER_DEFAULT, .not_before = not_before
					});
				}
				sift_dir_free(snap);
			}
		}
	}
	PG_FINALLY();
	{
		relation_close(rel, AccessShareLock);
	}
	PG_END_TRY();
}

void
sift_maint_rescan_db(void)
{
	int			n = 0,
				cap = 64;
	Oid		   *oids;
	Relation	pg_class;
	TableScanDesc scan;
	HeapTuple	tup;

	SetCurrentStatementStartTimestamp();
	StartTransactionCommand();
	oids = palloc((Size) cap * sizeof(Oid));
	PushActiveSnapshot(GetTransactionSnapshot());
	pg_class = table_open(RelationRelationId, AccessShareLock);
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "maint_rescan") != NULL)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the rescan of the database fails (maint_rescan)")));	/* check-errors: allow */
#endif
	scan = table_beginscan_catalog(pg_class, 0, NULL);
	while ((tup = heap_getnext(scan, ForwardScanDirection)) != NULL)
	{
		Form_pg_class cls = (Form_pg_class) GETSTRUCT(tup);
		SiftApiAm	am = SIFT_API_COL;
		bool		valid = true;

		if (cls->relpersistence == RELPERSISTENCE_TEMP ||
			!(cls->relkind == RELKIND_INDEX || cls->relkind == RELKIND_RELATION || cls->relkind == RELKIND_MATVIEW) ||
			!sift_api_am_by_oid(cls->relam, &am))
			continue;
		if ((cls->relkind == RELKIND_INDEX) == (am == SIFT_API_TABLE))
			continue;
		if (cls->relkind == RELKIND_INDEX)
		{
			HeapTuple	itup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(cls->oid));

			valid = HeapTupleIsValid(itup) && ((Form_pg_index) GETSTRUCT(itup))->indisvalid && ((Form_pg_index) GETSTRUCT(itup))->indisready;
			if (HeapTupleIsValid(itup))
				ReleaseSysCache(itup);
		}
		if (valid)
		{
			if (n == cap)
			{
				cap *= 2;
				oids = repalloc_extended(oids, (Size) cap * sizeof(Oid), MCXT_ALLOC_HUGE);
			}
			oids[n++] = cls->oid;
		}
	}
	table_endscan(scan);
	table_close(pg_class, AccessShareLock);
	for (int i = 0; i < n; i++)
	{
		RescanRelCtx ctx = {.relid = oids[i]};
		ErrorData  *e;

		CHECK_FOR_INTERRUPTS();
		e = sift_run_in_subxact(rescan_rel_cb, &ctx, NULL, NULL, 0);
		if (e != NULL)
		{
			sift_subxact_warn_free(e, "sift maintenance rescan skipped %s after read failure", sift_rel_label(ctx.relid));
			if (ctx.is_derived)
				(void) sift_maint_enqueue_here(&(SiftMaintReq) {.db = MyDatabaseId,.rel = ctx.relid,.kind = SIFT_MK_DERIVED_REFRESH,.tier = SIFT_MAINT_TIER_DEFAULT});
		}
	}
	pfree(oids);
	PopActiveSnapshot();
	CommitTransactionCommand();
}

bool
sift_meta_inspect_compatible(SiftMetaPeek peek, SiftApiAm am)
{
	return !sift_api_am_is_derived(am) || peek.status != SIFT_FMT_KNOWN || peek.major == SIFT_FORMAT2_MAJOR;
}

const SiftInspectOps *
sift_meta_inspect_ops(SiftMetaPeek peek, bool table)
{
	if (peek.major == SIFT_FORMAT2_MAJOR)
		return &sift_f2_inspect_ops;
	if (peek.major == SIFT_FORMAT_MAJOR)
		return table ? &sift_f1_table_inspect_ops : &sift_directory_inspect_ops;
	return NULL;
}

bool
sift_quar_meta_info(Relation index, int *sqlerrcode, char *reason, Size reason_len)
{
	SiftMetaPeek peek = sift_meta_peek_format(index);

	return peek.major == SIFT_FORMAT2_MAJOR && (peek.flags & SIFT_META_QUARANTINED) != 0 &&
		sift_f2_quarantine_info(index, sqlerrcode, reason, reason_len);
}

const SiftInspectOps *
sift_meta_quarantine_ops(SiftMetaPeek peek)
{
	return peek.status == SIFT_FMT_KNOWN ? sift_meta_inspect_ops(peek, false) : NULL;
}

bool		sift_new_format_journal;

static uint16 new_format_override[SIFT_NEW_FORMAT_DEPTH];
static int	new_format_depth = 0;

void
sift_tbl_push_new_format(uint16 major)
{
	SIFT_INVARIANT(new_format_depth < SIFT_NEW_FORMAT_DEPTH, "the new relation format is pushed more than SIFT_NEW_FORMAT_DEPTH deep");
	new_format_override[new_format_depth++] = major;
}

void
sift_tbl_pop_new_format(void)
{
	SIFT_INVARIANT(new_format_depth > 0, "the new relation format is popped without a push");
	new_format_depth--;
}

uint16
sift_new_relation_format_major(void)
{
	if (sift_new_format_journal)
		return SIFT_FORMAT_MAJOR;
	if (new_format_depth > 0)
		return new_format_override[new_format_depth - 1];
#ifdef SIFT_TESTING
	if (sift_test_create_format1)
		return SIFT_FORMAT_MAJOR;
#endif
	return SIFT_NEW_FORMAT_MAJOR;
}

uint16
sift_new_relation_format_minor(void)
{
	return (uint16) Min(sift_format_version, sift_format_write_ceiling);
}

/* The format major/minor of a file is kept by file (invalidated on in-place minor upgrade), so planning and part writes avoid re-reading block 0 */
#define MAJOR_MEMO_N 16
static struct MajorMemo
{
	Oid			relid;
	RelFileNumber file;
	uint16		major;
	uint16		minor;
} major_memo[MAJOR_MEMO_N];
static SiftRing major_memo_ring;

void
sift_meta_memo_inval(Relation rel)
{
	for (int i = 0; i < MAJOR_MEMO_N; i++)
		if (major_memo[i].relid == RelationGetRelid(rel) && major_memo[i].file == rel->rd_locator.relNumber)
			major_memo[i].relid = InvalidOid;
}

/*
 * The format of a relation with no block: the file of a table that Format 2 makes holds its metapage from the start (a temporary one gets it at its first open), so an empty table file that
 * is not temporary was made by Format 1, which writes its first block with its first row. Any other relation is what a first write gives it.
 */
static uint16
empty_major(Relation rel)
{
	char		kind = rel->rd_rel->relkind;

	if (kind != RELKIND_INDEX && RELKIND_HAS_STORAGE(kind) && rel->rd_rel->relpersistence != RELPERSISTENCE_TEMP)
		return SIFT_FORMAT_MAJOR;
	return sift_new_relation_format_major();
}

static bool
resolve_meta_version(Relation rel, uint16 *major, uint16 *minor)
{
	SiftMetaPeek peek;

	for (int i = 0; i < MAJOR_MEMO_N; i++)
		if (major_memo[i].relid == RelationGetRelid(rel) && major_memo[i].file == rel->rd_locator.relNumber)
		{
			*major = major_memo[i].major;
			*minor = major_memo[i].minor;
			return true;
		}
	peek = sift_meta_peek_format(rel);
	switch (peek.status)
	{
		case SIFT_FMT_EMPTY:
			*major = empty_major(rel);
			*minor = *major == SIFT_FORMAT2_MAJOR ? sift_new_relation_format_minor() : 0;
			return true;
		case SIFT_FMT_KNOWN:
			major_memo[SIFT_RING_SLOT(major_memo_ring, MAJOR_MEMO_N)] = (struct MajorMemo) {
				RelationGetRelid(rel), rel->rd_locator.relNumber, peek.major, peek.minor
			};
			*major = peek.major;
			*minor = peek.minor;
			return true;
		case SIFT_FMT_OTHER:
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
							errmsg("sift index \"%s\" has format major %u, which this build (pg_sift %s) does not read",
								   RelationGetRelationName(rel), peek.major, SIFT_MODULE_VERSION),
							errhint("Install the pg_sift release that wrote the index, or REINDEX it.")));
		case SIFT_FMT_BAD:
			break;
	}
	if (peek.used != 0)
		SIFT_CORRUPT(rel, "Bad metapage (magic 0x%08x, %u bytes).", peek.magic, peek.used);
	SIFT_CORRUPT(rel, "Block 0 is not a metapage.");
	return false;
}

uint16
sift_meta_resolve_major(Relation rel)
{
	uint16		major = 0,
				minor = 0;

	(void) resolve_meta_version(rel, &major, &minor);
	return major;
}

uint16
sift_meta_resolve_minor(Relation rel)
{
	uint16		major = 0,
				minor = 0;

	(void) resolve_meta_version(rel, &major, &minor);
	return minor;
}

typedef struct DerivedRestartCtx
{
	Relation	index;
	bool		wants;
} DerivedRestartCtx;

static void
derived_restart_cb(void *arg)
{
	DerivedRestartCtx *ctx = arg;

	ctx->wants = sift_derived_wants_restart(ctx->index);
}

void
sift_meta_restart_maintenance(Relation index, bool col)
{
	if (sift_am_oid_is_derived(index->rd_rel->relam))
	{
		DerivedRestartCtx ctx = {.index = index};
		ErrorData  *e = sift_run_in_subxact(derived_restart_cb, &ctx, NULL, NULL, 0);

		if (e != NULL)
		{
			sift_subxact_warn_free(e, "sift maintenance restart check skipped \"%s\" after read failure", RelationGetRelationName(index));
			return;
		}
		if (ctx.wants)
			sift_derived_request(index);
	}
	else if (col && sift_meta_is_f2(index))
		sift_f2_rescan_rel(index);
	else
		sift_maint_request_worker(index, col ? SIFT_WK_COL_MAINT : SIFT_WK_BM25_MAINT);
}

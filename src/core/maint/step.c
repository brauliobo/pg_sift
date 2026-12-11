/*
 * core/maint/step.c - the step the workers of the queue (core/maint/sched.h) run for a claim: the relation is opened under the lock order of VACUUM and the step runs in a transaction of its
 * own. The kind says what the step is: the mark of a quarantine flags the metapage of the index, the merge of a BM25 index promotes and merges one step of it, and the others are the steps of an
 * index of format major 2 or of a sift_table of format major 2 (col/f2/vacuum/run.c). An index that is out of service is left alone, whatever the kind but the mark that says so.
 */
#include "postgres.h"

#include "access/relation.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "storage/lmgr.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/timestamp.h"

#include "core/compat.h"
#include "core/derived.h"
#include "core/maint/maint.h"
#include "core/maint/pacer.h"
#include "core/maint/sched.h"
#include "core/meta_peek.h"
#include "core/quarantine/quarantine.h"

#ifdef SIFT_TESTING
extern void sift_test_maint_snapshot_gate(SiftMaintKind kind);
#endif

static LOCKMODE
step_lock(const SiftMaintClaim *claim)
{
	return claim->kind == SIFT_MK_QUARANTINE_MARK || claim->kind == SIFT_MK_BM25_MERGE ||
		sift_maint_part_parallel(claim->kind, claim->part_id) ? RowExclusiveLock : ShareUpdateExclusiveLock;
}

/* One promotion, else one merge, of the policy of the index: more is asked for while a step did something */
static SiftMaintStep
bm25_step(Relation index)
{
	const SiftMaintOps *ops = sift_mops_of(index);

	if (ops == NULL || !ops->is_index(index))
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not an index that is merged in the background", RelationGetRelationName(index))));
	if (sift_meta_peek_format(index).major != SIFT_FORMAT_MAJOR)
		return SIFT_MSTEP_DONE;
	return sift_mops_promote(ops, index, false, 1) > 0 || sift_mops_merge_step(ops, index, false) ? SIFT_MSTEP_MORE : SIFT_MSTEP_DONE;
}

SiftMaintStep
sift_maint_relation_step(Relation rel, const SiftMaintClaim *claim)
{
	if (claim->kind == SIFT_MK_QUARANTINE_MARK)
	{
		sift_quarantine_mark(rel);
		return SIFT_MSTEP_DONE;
	}
	if (sift_index_quarantined(rel))
	{
		sift_maint_skip(SIFT_SKIP_QUARANTINED);
		return SIFT_MSTEP_DONE;
	}
	if (claim->kind == SIFT_MK_BM25_MERGE)
		return bm25_step(rel);
	return sift_maint_storage_step(rel, claim);
}

/* The locks of the table of the claim and of its index, in that order and without waiting: a step that waited for a VACUUM, an ALTER TABLE or a REINDEX would hold the slot of its database the while */
static bool
lock_claim_relations(const SiftMaintClaim *claim)
{
	Oid			heapoid = IndexGetRelation(claim->rel, true);
	LOCKMODE	mode = step_lock(claim);

	SIFT_POINT("sift-maint-f2-before-table-lock");
	if (OidIsValid(heapoid) && !ConditionalLockRelationOid(heapoid, mode))
		return false;
	SIFT_POINT("sift-maint-f2-after-table-lock");
	if (ConditionalLockRelationOid(claim->rel, mode))
	{
		if (IndexGetRelation(claim->rel, true) == heapoid)
			return true;
		UnlockRelationOid(claim->rel, mode);
	}
	if (OidIsValid(heapoid))
		UnlockRelationOid(heapoid, mode);
	return false;
}

SiftMaintStep
sift_maint_step(const SiftMaintClaim *claim, void *arg pg_attribute_unused())
{
	Relation	rel;
	SiftMaintStep step = SIFT_MSTEP_GONE;
	uint64		lag;

	SiftMaintShmem *m = sift_maint_table();

	if (m != NULL && sift_maint_rel_held_locked(m, claim->db, claim->rel))
		return SIFT_MSTEP_BUSY;
	if (claim->kind == SIFT_MK_TAIL_SHRINK && sift_maint_standby_blocks_tail())
	{
		sift_maint_skip(SIFT_SKIP_STANDBY_STREAM);
		return SIFT_MSTEP_DONE;
	}
	if (claim->tier >= SIFT_TIER_P2 && sift_maint_standby_lag(&lag) && lag >= SIFT_STANDBY_DEFER_LAG)
	{
		sift_maint_skip(SIFT_SKIP_STANDBY_LAG);
		return SIFT_MSTEP_DEFERRED;
	}
	if (claim->tier >= SIFT_TIER_P2 && GetCurrentTimestamp() - claim->enqueued_at < SIFT_MAINT_DEFER_STARVE_US &&
		sift_pacer_defer_db(claim->db, claim->tier, claim->rel))
	{
		sift_maint_skip(SIFT_SKIP_PACER_OLTP);
		return SIFT_MSTEP_DEFERRED;
	}
	StartTransactionCommand();
	if (claim->kind == SIFT_MK_DERIVED_REFRESH)
	{
		PushActiveSnapshot(GetTransactionSnapshot());
		step = sift_derived_step(claim->rel);
		PopActiveSnapshot();
		CommitTransactionCommand();
		return step;
	}
	if (!lock_claim_relations(claim))
	{
		sift_pacer_note_lock_yield(claim->rel);
		CommitTransactionCommand();
		return SIFT_MSTEP_BUSY;
	}
	rel = try_relation_open(claim->rel, NoLock);
	if (rel != NULL)
	{
		bool		pushed = claim->kind != SIFT_MK_QUARANTINE_MARK;

		/* toast is read only under an active snapshot; a quarantine mark touches no heap tuple */
		if (pushed)
			PushActiveSnapshot(GetTransactionSnapshot());
#ifdef SIFT_TESTING
		sift_test_maint_snapshot_gate(claim->kind);
#endif
		step = sift_maint_relation_step(rel, claim);
		if (pushed)
			PopActiveSnapshot();
		relation_close(rel, NoLock);
	}
	CommitTransactionCommand();
	return step;
}

/*
 * A step that failed with err (its transaction aborted): the failure is noted where sift.status and sift.worker_state find it, in a transaction of its own, unless the locks of the claim are
 * not free (the slot keeps the error) or the relation is gone
 */
void
sift_maint_step_failed(const SiftMaintClaim *claim, const ErrorData *err)
{
	Relation	rel;

	if (claim->kind == SIFT_MK_QUARANTINE_MARK || claim->kind == SIFT_MK_BM25_MERGE)
		return;
	StartTransactionCommand();
	if (lock_claim_relations(claim))
	{
		rel = try_relation_open(claim->rel, NoLock);
		if (rel != NULL)
		{
			sift_maint_storage_failed(rel, err);
			relation_close(rel, NoLock);
		}
	}
	CommitTransactionCommand();
}

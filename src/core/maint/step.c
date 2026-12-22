/*
 * core/maint/step.c - the step the workers of the queue (core/maint/sched.h) run for a claim: the relation is opened under the lock order of VACUUM and the step runs in a transaction of its
 * own. The kind says what the step is: the mark of a quarantine flags the metapage of the index, the merge of a BM25 index promotes and merges one step of it, and the others are the steps of an
 * index of format major 2 or of a sift_table of format major 2 (col/f2/vacuum/run.c). An index that is out of service is left alone, whatever the kind but the mark that says so.
 */
#include "postgres.h"
#ifdef SIFT_TESTING
#include <stdlib.h>
#include "executor/instrument.h"
#endif

#include "access/relation.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "miscadmin.h"
#include "postmaster/interrupt.h"
#include "storage/lmgr.h"
#include "storage/lock.h"
#include "storage/lwlock.h"
#include "storage/proc.h"
#include "utils/guc.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/timestamp.h"

#include "core/maint/options.h"
#include "core/compat.h"
#include "core/derived.h"
#include "core/maint/int.h"
#include "core/maint/maint.h"
#include "core/maint/pacer.h"
#include "core/maint/pool.h"
#include "core/maint/sched.h"
#include "core/meta_peek.h"
#include "core/maint/crash.h"
#include "core/quarantine/quarantine.h"
#include "core/worker.h"

#ifdef SIFT_TESTING
extern void sift_test_maint_snapshot_gate(SiftMaintKind kind);
extern char *sift_test_maint_crash;
#endif

static Oid	step_lock_rels[3];
static int	step_lock_nrels;
static bool step_lock_yielded;
static bool step_cap_yielded;
static bool step_cold_admitted;

void
sift_maint_step_lock_reset(void)
{
	step_lock_nrels = 0;
	step_lock_yielded = false;
	step_cap_yielded = false;
	step_cold_admitted = false;
}

bool
sift_maint_step_cold_admitted(void)
{
	return step_cold_admitted;
}

/* A P2 or P3 claim the pacer still holds back: its cycle has not waited SIFT_MAINT_DEFER_STARVE_US */
static bool
cold_paced(const SiftMaintClaim *claim)
{
	return claim->tier >= SIFT_TIER_P2 && !sift_maint_defer_starved(claim->first_due, GetCurrentTimestamp());
}

/* The step takes the cold pass once, when its claim holds what it needs: the storage under it runs on that decision */
static bool
cold_admit(const SiftMaintClaim *claim)
{
	if (sift_pacer_defer_db(claim->db, claim->tier, claim->rel))
	{
		sift_maint_skip(SIFT_SKIP_PACER_OLTP);
		return false;
	}
	return step_cold_admitted = true;
}

bool
sift_maint_step_lock_yielded(void)
{
	return step_lock_yielded;
}

bool
sift_maint_step_cap_yielded(void)
{
	return step_cap_yielded;
}

void
sift_maint_step_watch_rel(Oid relid)
{
	if (!sift_maint_step_active() || !OidIsValid(relid))
		return;
	for (int i = 0; i < step_lock_nrels; i++)
		if (step_lock_rels[i] == relid)
			return;
	if (step_lock_nrels < (int) lengthof(step_lock_rels))
		step_lock_rels[step_lock_nrels++] = relid;
}

/*
 * Fast-path safe check for conflicting waiters on a relation lock we hold.
 * Any waiter for a strong lock (e.g. AccessExclusiveLock from DROP INDEX / ALTER TABLE)
 * first transfers our fast-path lock into MyProc->myProcLocks[], so scanning our own
 * partition list under LW_SHARED detects it without calling LockHasWaiters() on a
 * fast-path LOCALLOCK whose proclock pointer is NULL.
 */
static bool
rel_has_conflicting_waiter(Oid db, Oid relid)
{
	LOCKTAG		tag;
	uint32		hashcode;
	int			partition;
	LWLock	   *partitionLock;
	dlist_iter	iter;
	bool		waiting = false;

	if (!OidIsValid(relid) || MyProc == NULL)
		return false;
	SET_LOCKTAG_RELATION(tag, db, relid);
	hashcode = LockTagHashCode(&tag);
	partition = LockHashPartition(hashcode);
	partitionLock = LockHashPartitionLock(hashcode);
	LWLockAcquire(partitionLock, LW_SHARED);
	dlist_foreach(iter, &MyProc->myProcLocks[partition])
	{
		PROCLOCK   *proclock = dlist_container(PROCLOCK, procLink, iter.cur);
		LOCK	   *lock = proclock->tag.myLock;

		if (lock->tag.locktag_type == LOCKTAG_RELATION &&
			lock->tag.locktag_field1 == tag.locktag_field1 &&
			lock->tag.locktag_field2 == tag.locktag_field2)
		{
			if (lock->waitMask != 0)
			{
				LockMethod	method = GetLocksMethodTable(lock);

				for (LOCKMODE mode = 1; mode <= method->numLockModes; mode++)
					if ((proclock->holdMask & LOCKBIT_ON(mode)) != 0 &&
						(method->conflictTab[mode] & lock->waitMask) != 0)
					{
						waiting = true;
						break;
					}
			}
			break;
		}
	}
	LWLockRelease(partitionLock);
	return waiting;
}

/* Starving P0 work waits on this step after its committed progress */
static bool
p0_waits_on_step(void)
{
	SiftMaintShmem *m = sift_maint_table();
	bool		waits;

	if (m == NULL)
		return false;
	sift_shm_lock_shared(&m->lock);
	waits = sift_maint_step_interrupted(m, (SiftPacerTier) sift_worker_tier(), sift_maint_step_progressed(), GetCurrentTimestamp());
	sift_shm_unlock(&m->lock);
	return waits;
}

bool
sift_maint_step_lock_waiter(void)
{
	if (!sift_maint_step_active())
		return false;
	if (step_lock_yielded)
		return true;
	if (ConfigReloadPending && MyBackendType == B_BG_WORKER)
	{
		if (IsInParallelMode())
		{
			sift_maint_skip(SIFT_SKIP_PAUSED);
			step_lock_yielded = true;
			return true;
		}
		ConfigReloadPending = false;
		ProcessConfigFile(PGC_SIGHUP);
	}
	if (sift_worker_in_queue() && !sift_maint_async_enabled())
	{
		sift_maint_skip(SIFT_SKIP_PAUSED);
		step_lock_yielded = true;
		return true;
	}
	for (int i = 0; i < step_lock_nrels; i++)
	{
		if (rel_has_conflicting_waiter(MyDatabaseId, step_lock_rels[i]))
		{
			sift_maint_skip(SIFT_SKIP_LOCK_BUSY);
			step_lock_yielded = true;
			sift_pacer_note_lock_yield(step_lock_rels[i]);
			return true;
		}
		if (sift_worker_in_queue() && sift_maint_rel_held_locked(sift_maint_table(), MyDatabaseId, step_lock_rels[i]))
		{
			sift_maint_skip(SIFT_SKIP_PAUSED);
			step_lock_yielded = true;
			return true;
		}
	}
	return false;
}

bool
sift_maint_step_cap_yield(void)
{
	if (!sift_maint_step_active())
		return false;
	if (step_cap_yielded)
		return true;
	if (p0_waits_on_step())
	{
		elog(DEBUG1, "sift maint step yields to due P0 work");
		if (!step_lock_yielded)
			sift_maint_skip(SIFT_SKIP_CAP_REACHED);
		step_cap_yielded = true;
		return true;
	}
	return false;
}

LOCKMODE
sift_maint_step_lock(SiftMaintKind kind, uint64 part_id)
{
	return kind == SIFT_MK_QUARANTINE_MARK || kind == SIFT_MK_BM25_MERGE ||
		sift_maint_part_parallel(kind, part_id) ? RowExclusiveLock : ShareUpdateExclusiveLock;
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
	return sift_mops_f1_step(ops, index);
}

SiftMaintStep
sift_maint_relation_step(Relation rel, const SiftMaintClaim *claim)
{
	if (claim->kind == SIFT_MK_QUARANTINE_MARK)
	{
		char		reason[128];

		if (sift_maint_crash_quarantine_reason(claim->db, claim->rel, reason, sizeof(reason)))
		{
			sift_quarantine_for_crash(rel, reason);
			sift_maint_crash_clear_count(claim->db, claim->rel);
		}
		else
			sift_quarantine_mark(rel);
		return SIFT_MSTEP_DONE;
	}
	if (sift_index_quarantined(rel))
	{
		sift_maint_skip(SIFT_SKIP_QUARANTINED);
		return SIFT_MSTEP_DONE;
	}
#ifdef SIFT_TESTING
	if (sift_test_maint_crash != NULL && sift_test_maint_crash[0] != '\0' &&
		strcmp(sift_test_maint_crash, RelationGetRelationName(rel)) == 0)
		abort();
#endif
	if (claim->kind == SIFT_MK_BM25_MERGE)
		return bm25_step(rel);
	if (claim->kind == SIFT_MK_TAIL_SHRINK && sift_am_oid_is_derived(rel->rd_rel->relam))
		return sift_derived_reclaim(rel, claim);
	return sift_maint_storage_step(rel, claim);
}

/* The locks of the table of the claim and of its index, in that order and without waiting: a step that waited for a VACUUM, an ALTER TABLE or a REINDEX would hold the slot of its database the while */
static bool
lock_claim_relations(const SiftMaintClaim *claim)
{
	Oid			heapoid = IndexGetRelation(claim->rel, true);
	LOCKMODE	mode = sift_maint_step_lock(claim->kind, claim->part_id);

	SIFT_POINT("sift-maint-f2-before-table-lock");
	if (OidIsValid(heapoid) && !ConditionalLockRelationOid(heapoid, mode))
		return false;
	SIFT_POINT("sift-maint-f2-after-table-lock");
	if (ConditionalLockRelationOid(claim->rel, mode))
	{
		if (IndexGetRelation(claim->rel, true) == heapoid)
		{
			sift_maint_step_watch_rel(heapoid);
			sift_maint_step_watch_rel(claim->rel);
			return true;
		}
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
	bool		cold;

	SiftMaintShmem *m = sift_maint_table();

	if (m != NULL && sift_maint_rel_held_locked(m, claim->db, claim->rel))
	{
		sift_maint_skip(SIFT_SKIP_PAUSED);
		return SIFT_MSTEP_BUSY;
	}
	if (claim->kind == SIFT_MK_TAIL_SHRINK && sift_maint_standby_blocks_tail())
	{
		sift_maint_note_tail_deferred(claim->db);
		sift_maint_skip(SIFT_SKIP_STANDBY_STREAM);
		return SIFT_MSTEP_DONE;
	}
	cold = cold_paced(claim);
	step_cold_admitted = claim->tier >= SIFT_TIER_P2 && !cold;
	if (cold)
	{
		if (sift_maint_sync_standby_lag(&lag) && lag >= SIFT_STANDBY_DEFER_LAG)
		{
			sift_maint_skip(SIFT_SKIP_STANDBY_LAG);
			return SIFT_MSTEP_DEFERRED;
		}
		if (!sift_pacer_cold_ready(claim->db, claim->tier, claim->rel))
		{
			sift_maint_skip(SIFT_SKIP_PACER_OLTP);
			return SIFT_MSTEP_DEFERRED;
		}
	}
	SetCurrentStatementStartTimestamp();
	StartTransactionCommand();
	if (claim->kind == SIFT_MK_DERIVED_REFRESH)
	{
		if (cold && !cold_admit(claim))
		{
			CommitTransactionCommand();
			return SIFT_MSTEP_DEFERRED;
		}
		PushActiveSnapshot(GetTransactionSnapshot());
#ifdef SIFT_TESTING
		const uint64 wal = pgWalUsage.wal_bytes;
#endif
		step = sift_derived_step(claim->rel);
#ifdef SIFT_TESTING
		elog(DEBUG1, "sift derived claim=%u wal=" UINT64_FORMAT " yielded=%d",
			 claim->rel, pgWalUsage.wal_bytes - wal, sift_maint_step_lock_yielded() || sift_maint_step_cap_yielded());
#endif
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
	if (cold && !cold_admit(claim))
	{
		CommitTransactionCommand();
		return SIFT_MSTEP_DEFERRED;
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
		step = claim->kind == SIFT_MK_QUARANTINE_MARK || sift_maint_worker_options(rel) ?
			sift_maint_relation_step(rel, claim) : SIFT_MSTEP_GONE;
		if (pushed)
			PopActiveSnapshot();
		relation_close(rel, NoLock);
	}
	CommitTransactionCommand();
	return step;
}

/*
 * Classify an ERROR caught from a maintenance step: transient operational outcomes
 * (lock contention, snapshot hold, dependency quarantine, unsupported capability,
 * insufficient relocation space, operator intervention) defer cleanly without
 * incrementing failures or escalating backoff.
 */
bool
sift_maint_classify_error(const ErrorData *err, SiftMaintSkip *skip_out, SiftMaintStep *step_out)
{
	SiftMaintSkip skip = SIFT_SKIP_ERROR;
	SiftMaintStep step = SIFT_MSTEP_FAILED;

	if (err == NULL)
		return false;
	if (err->sqlerrcode == ERRCODE_LOCK_NOT_AVAILABLE ||
		err->sqlerrcode == ERRCODE_T_R_DEADLOCK_DETECTED ||
		ERRCODE_TO_CATEGORY(err->sqlerrcode) == ERRCODE_OPERATOR_INTERVENTION)
	{
		skip = SIFT_SKIP_LOCK_BUSY;
		step = SIFT_MSTEP_BUSY;
	}
#ifdef ERRCODE_SNAPSHOT_TOO_OLD
	else if (err->sqlerrcode == ERRCODE_SNAPSHOT_TOO_OLD)
	{
		skip = SIFT_SKIP_SNAPSHOT_HELD;
		step = SIFT_MSTEP_DEFERRED;
	}
#endif
	else if (err->sqlerrcode == ERRCODE_FEATURE_NOT_SUPPORTED)
	{
		skip = SIFT_SKIP_UNSUPPORTED_CAP;
		step = SIFT_MSTEP_DEFERRED;
	}
	else if (err->sqlerrcode == ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE &&
			 err->message != NULL && strstr(err->message, "quarantined") != NULL)
	{
		skip = SIFT_SKIP_DEP_QUARANTINED;
		step = SIFT_MSTEP_DEFERRED;
	}
	else if (err->sqlerrcode == ERRCODE_INSUFFICIENT_RESOURCES &&
			 err->message != NULL && strstr(err->message, "relocation") != NULL)
	{
		skip = SIFT_SKIP_INSUFFICIENT_RELOC_SPACE;
		step = SIFT_MSTEP_DEFERRED;
	}
	if (skip_out != NULL)
		*skip_out = skip;
	if (step_out != NULL)
		*step_out = step;
	return step != SIFT_MSTEP_FAILED;
}

bool
sift_maint_handle_step_error(SiftMaintShmem *m, const SiftMaintHost *host, const SiftMaintClaim *claim,
							 int pid, bool was_stepping, const ErrorData *err)
{
	SiftMaintSkip skip;
	SiftMaintStep step;

	if (was_stepping && sift_maint_classify_error(err, &skip, &step))
	{
		sift_maint_note_skip(m, claim, pid, skip, 0);
		(void) sift_maint_complete(m, host, claim, step);
		return false;
	}
	if (was_stepping)
	{
		const char *detail = err->detail && err->detail[0] ? err->detail : err->message;

		sift_maint_note_skip(m, claim, pid, SIFT_SKIP_ERROR, (uint32) err->sqlerrcode);
		sift_maint_note_job_err(m, claim->db, claim->rel, claim->kind, (uint32) err->sqlerrcode, detail);
	}
	sift_maint_release_pid(m, host, pid, true);
	return was_stepping && !sift_damage_caught(err);
}

/*
 * A step that failed with err (its transaction aborted): the failure is noted where sift.status and sift.worker_state find it, in a transaction of its own, unless the locks of the claim are
 * not free (the slot keeps the error) or the relation is gone
 */
void
sift_maint_step_failed(const SiftMaintClaim *claim, const ErrorData *err)
{
	Relation	rel;

	if (claim->kind == SIFT_MK_QUARANTINE_MARK || claim->kind == SIFT_MK_BM25_MERGE ||
		sift_maint_classify_error(err, NULL, NULL))
		return;
	SetCurrentStatementStartTimestamp();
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

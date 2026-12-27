#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/f2_root_pg.h"
#include "datatype/timestamp.h"
#include "utils/timestamp.h"

#ifdef SIFT_TESTING
#define F2R_HOLD(g) sift_test_hold(g)
#else
#define F2R_HOLD(g) ((void) 0)
#endif

typedef struct RootHearInfo
{
	bool		  whole;
	bool		  deaf;
	bool		  tracking;
	uint32		  witness;
	TransactionId xmin;
} RootHearInfo;

SiftStatus
f2r_hear_info(Relation rel, Relation idx, RootHearInfo *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Hear h[2];
		sift_col_hear_read(RelationGetRelid(rel), idx, sift_col_hear_find(idx, true), h);
		out->whole = h[0].ok && h[1].ok && h[0].witness == h[1].witness;
		out->deaf = sift_col_track_deaf(rel) != NULL;
		out->tracking = sift_col_track_on(idx);
		out->witness = h[0].witness;
		out->xmin = (h[0].frozen && h[1].frozen) ? FrozenTransactionId : h[0].witness;
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootOriginEvidence
{
	bool   found;
	bool   in_service;
	bool   ok;
	bool   ric;
	uint32 first;
	uint32 second;
	Oid	   trigger;
	bool   whole_address;
} RootOriginEvidence;

SiftStatus
f2r_origin_evidence(Relation rel, Relation idx, bool check, bool concurrent,
					RootOriginEvidence *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		SiftSwapOrigin orig;
		if (check)
		{
			F2R_HOLD(sift_test_col_track_gate);
			sift_col_track_check(rel, idx);
		}
		if ((!check || concurrent) && sift_col_swap_origin_evidence(rel, idx, true, &orig))
		{
			out->found = true;
			out->in_service = orig.in_service;
			out->ok = orig.h[0].ok && orig.h[1].ok;
			out->ric = orig.ric;
			out->first = orig.h[0].witness;
			out->second = orig.h[1].witness;
			out->trigger = orig.first_trigger;
			out->whole_address = orig.whole && orig.tracks_addresses;
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_hear_step(Relation rel, Relation idx, int *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		HearPlan plan = sift_col_hear_plan(rel, idx, sift_col_hear_find(idx, true));
		if (plan.bad || sift_col_hear_plan_empty(&plan))
			*out = SIFT_MSTEP_DONE;
		else if (!ConditionalLockRelationOid(RelationGetRelid(rel), ShareRowExclusiveLock) ||
				 !sift_col_hear_apply(rel, idx, &plan))
			*out = SIFT_MSTEP_BUSY;
		else
		{
			CommandCounterIncrement();
			*out = SIFT_MSTEP_MORE;
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_install_hear(Relation rel, Relation idx, bool concurrent, bool *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		HearPlan plan = sift_col_hear_plan(rel, idx, sift_col_hear_find(idx, true));
		if (plan.bad || !sift_col_hear_plan_empty(&plan))
		{
			bool may = sift_col_hear_may_make(rel, idx, concurrent);
			F2R_HOLD(sift_test_col_track_decided_gate);
			if (!may)
				ereport(NOTICE, (errmsg("sift_col index \"%s\": its track_changes triggers were "
										"not made, so deletes are checked in the heap",
										sift_col_final_name(idx)),
								 errdetail("Another statement holds the table, or a table above "
										   "it, and a REINDEX does not wait for it."),
								 errhint("ALTER INDEX %s SET (track_changes = 'off'), then SET "
										 "(track_changes = %s)",
										 sift_col_index_ref(idx),
										 quote_literal_cstr(sift_col_options_row_key(idx)))));
			else if (plan.bad)
			{
				sift_col_hear_drop_all(idx);
				sift_col_hear_create(rel, idx);
				CommandCounterIncrement();
			}
			else if (!sift_col_hear_apply(rel, idx, &plan))
				*out = true;
			else
				CommandCounterIncrement();
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootHearState
{
	bool init;
	bool track_on;
	bool has_hear;
} RootHearState;

SiftStatus
f2r_hear_state(Relation idx, RootHearState *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->init = RelationGetNumberOfBlocks(idx) != 0;
		out->track_on = sift_col_track_on(idx);
		out->has_hear = sift_col_hear_find(idx, false) != NIL;
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_remove_hear(Relation idx, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Relation heap = sift_col_open_heap_briefly(idx, AccessExclusiveLock,
												   "change its track_changes triggers");
		sift_col_hear_remove(idx);
		table_close(heap, NoLock);
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_open_hear(Relation idx, Relation *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out = sift_col_open_heap_briefly(idx, ShareRowExclusiveLock,
										  "change its track_changes triggers");
	}
	SIFT_HOST_CATCH();

	return status;
}

void
f2r_close_hear(Relation rel)
{
	table_close(rel, NoLock);
}

typedef struct RootSealState
{
	bool		ready;
	bool		unassignable;
	bool		valid;
	bool		busy;
	TimestampTz now;
	Relation	heap;
} RootSealState;

SiftStatus
f2r_seal_state(Relation rel, RootSealState *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->ready = rel->rd_rel->relkind == RELKIND_INDEX && sift_col_track_on(rel) &&
					 rel->rd_index->indisready;
		out->unassignable = out->ready && sift_xid_unassignable();
		out->valid = out->ready && !out->unassignable && rel->rd_index->indisvalid;
		if (out->ready && !out->unassignable && !out->valid)
		{
			Oid ids[2] = { RelationGetRelid(rel), rel->rd_index->indrelid };
			for (int k = 0; k < 2 && !out->busy; k++)
				if (OidIsValid(ids[k]))
				{
					LOCKTAG				  tag;
					int					  nh = 0;
					VirtualTransactionId *v;
					SET_LOCKTAG_RELATION(tag, MyDatabaseId, ids[k]);
					v = GetLockConflicts(&tag, ShareUpdateExclusiveLock, &nh);
					if (v)
						pfree(v);
					out->busy = nh > 0;
				}
		}
		out->now = GetCurrentTimestamp();
		if (out->valid)
			out->heap = try_table_open(rel->rd_index->indrelid, NoLock);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootXidBounds
{
	TransactionId oldest;
	uint64		  next;
} RootXidBounds;

SiftStatus
f2r_xid_bounds(Relation heap, RootXidBounds *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->oldest = GetOldestNonRemovableTransactionId(heap);
		out->next = U64FromFullTransactionId(ReadNextFullTransactionId());
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_snapshot_conflict(Relation rel, uint64 xid, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		(void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, FullTransactionIdFromU64(xid));
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootSnapshotInfo
{
	bool serializable;
	bool mvcc;
	bool inline_seal;
} RootSnapshotInfo;

void
f2r_snapshot_info(Snapshot snap, RootSnapshotInfo *out)
{
	out->serializable = IsolationIsSerializable();
	out->mvcc = snap && snap->snapshot_type == SNAPSHOT_MVCC;
	out->inline_seal = sift_maint_workers_disabled();
}

SiftStatus
f2r_removable(Relation heap, TransactionId xmin, bool *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out = xmin == FrozenTransactionId || GlobalVisCheckRemovableXid(heap, xmin);
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_enqueue_seal(Relation rel, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		SiftMaintReq req = { .db = MyDatabaseId,
							 .rel = RelationGetRelid(rel),
							 .kind = SIFT_MK_TRACK_SEAL,
							 .tier = SIFT_MAINT_TIER_DEFAULT };
		(void) sift_maint_enqueue_here(&req);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootSealEligibility
{
	bool		eligible;
	Oid			oid;
	TimestampTz now;
	int64		nap_us;
} RootSealEligibility;

SiftStatus
f2r_seal_eligibility(Relation rel, Relation heap, RootSealEligibility *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->eligible =
			sift_async_maintenance && IsUnderPostmaster && !IsParallelWorker() &&
			!RecoveryInProgress() && rel->rd_rel->relpersistence != RELPERSISTENCE_TEMP &&
			rel->rd_index->indisvalid && sift_maint_options(rel)->enabled &&
			sift_col_track_on(rel) && sift_maint_here_available() && !sift_col_track_deaf(heap);
		if (out->eligible)
		{
			out->oid = RelationGetRelid(rel);
			out->now = GetCurrentTimestamp();
			out->nap_us = (int64) sift_maintenance_naptime * 1000;
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootOpenHeap
{
	Relation heap;
	bool	 valid;
} RootOpenHeap;

SiftStatus
f2r_open_heap(Relation rel, RootOpenHeap *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->heap = table_open(rel->rd_index->indrelid, AccessShareLock);
		out->valid = rel->rd_index->indisvalid;
	}
	SIFT_HOST_CATCH();

	return status;
}

void
f2r_close_heap(Relation rel)
{
	table_close(rel, AccessShareLock);
}

typedef struct RootReadiness
{
	bool valid;
	bool can_inline;
	bool index_out;
	bool ended;
	bool pending;
} RootReadiness;

SiftStatus
f2r_readiness(Relation rel, Relation heap, Snapshot snap, uint32 flags, TransactionId xid,
			  RootReadiness *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->valid = rel->rd_index->indisvalid;
		out->can_inline = TransactionIdIsNormal(xid) && !XactReadOnly && !RecoveryInProgress() &&
						  !IsParallelWorker() && !IsInParallelMode();
		out->index_out =
			sift_index_out(rel, (flags & SIFT_META_FLAG_QUARANTINED) ? SIFT_META_QUARANTINED : 0);
		out->ended = xid == FrozenTransactionId ||
					 (TransactionIdIsNormal(xid) &&
					  (TransactionIdPrecedes(xid, snap->xmin) ||
					   (!XidInMVCCSnapshot(xid, snap) && TransactionIdDidCommit(xid))));
		out->pending = AfterTriggerPendingOnRel(RelationGetRelid(heap));
	}
	SIFT_HOST_CATCH();

	return status;
}

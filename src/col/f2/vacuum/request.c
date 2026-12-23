/*
 * col/f2/vacuum/request.c - maintenance requests of a sift_col index or Format 2.0 sift_table, coalesced in the transaction and queued at its end.
 */
#include "postgres.h"

#include "access/parallel.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "miscadmin.h"
#include "utils/hsearch.h"
#include "utils/rel.h"
#include "utils/timestamp.h"

#include "agg/stats.h"
#include "col/f2/meta.h"
#include "col/f2/vacuum/int.h"
#include "col/f2/vacuum/run.h"
#include "core/cachebudget.h"
#include "core/derived.h"
#include "core/dispatch.h"
#include "core/maint/maint.h"
#include "core/maint/options.h"
#include "core/maint/sched.h"
#include "core/sift.h"

/* PREPARE publishes its requests with the transaction ID so a worker can wait for the outcome across sessions. */
static List *asked;
static HTAB *asked_set;
static MemoryContext asked_cx;

typedef struct AskedKey
{
	Oid			rel;
	int32		kind;
	uint64		part_id;
} AskedKey;

/* The request of a key, merged with every later ask of it in the transaction; the list keeps the order of first asks */
typedef struct Asked
{
	AskedKey	key;
	SiftMaintReq *req;
} Asked;

static AskedKey
asked_key(const SiftMaintReq *req)
{
	return (AskedKey) {req->rel, req->kind, req->part_id};
}

static void
ask_queue(XactEvent event, void *arg pg_attribute_unused())
{
	if (asked == NIL || (event != XACT_EVENT_COMMIT && event != XACT_EVENT_ABORT && event != XACT_EVENT_PREPARE))
		return;
	if (event != XACT_EVENT_ABORT)
		foreach_ptr(SiftMaintReq, req, asked)
		{
			SiftMaintEnq res;

			if (req->kind == SIFT_MK_TAIL_SHRINK && sift_maint_standby_blocks_tail())
			{
				sift_maint_note_tail_deferred(req->db);
				continue;
			}
			if (event == XACT_EVENT_PREPARE)
				req->prepared_xid = GetTopTransactionIdIfAny();
			res = sift_maint_enqueue_here(req);

			if (res == SIFT_ENQ_QUEUED || res == SIFT_ENQ_UPGRADED || res == SIFT_ENQ_EVICTED)
				sift_stat_add(SIFT_STAT_MAINT_ASKS, 1);
		}
	MemoryContextReset(asked_cx);
	asked = NIL;
	asked_set = NULL;
}

void
sift_f2_vac_clear_asked_rel(Oid relid)
{
	ListCell   *lc;

	if (asked == NIL)
		return;
	foreach(lc, asked)
	{
		SiftMaintReq *req = (SiftMaintReq *) lfirst(lc);

		if (req->rel == relid && req->kind != SIFT_MK_SCOPE_REFRESH)
		{
			AskedKey	key = asked_key(req);

			if (asked_set != NULL)
				(void) hash_search(asked_set, &key, HASH_REMOVE, NULL);
			asked = foreach_delete_current(asked, lc);
		}
	}
}

static bool
maint_request_opts(Relation rel, SiftMaintReq req)
{
	static bool registered;
	SiftMaintKind kind = req.kind;
	AskedKey	key = asked_key(&req);
	MemoryContext old;
	Asked	   *entry;
	bool		found;

	if (!sift_maint_options(rel)->enabled)
		return true;
	if (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP || RecoveryInProgress() || IsParallelWorker() || !sift_maint_here_available())
		return false;
	if (kind == SIFT_MK_TAIL_SHRINK &&
		!(rel->rd_rel->relkind == RELKIND_INDEX && sift_am_oid_is_derived(rel->rd_rel->relam)) &&
		!(sift_col_meta_read(rel).common.compat_flags & SIFT_COMPAT_PACK_OWNERS))
		return true;
	if (kind == SIFT_MK_TAIL_SHRINK && sift_maint_standby_blocks_tail())
	{
		sift_maint_note_tail_deferred(req.db);
		return true;
	}
	sift_xact_touch();
	if (!registered)
	{
		sift_xact_callback(ask_queue, NULL);
		registered = true;
	}
	if (asked_cx == NULL)
		asked_cx = sift_cache_create_context("sift cache maintenance requests");
	if (asked_set == NULL)
		asked_set = hash_create("sift maintenance requests asked", 16, &(HASHCTL) {.keysize = sizeof(AskedKey),.entrysize = sizeof(Asked),.hcxt = asked_cx},
								HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	entry = hash_search(asked_set, &key, HASH_ENTER, &found);
	if (found)
	{
		sift_maint_req_merge(entry->req, &req);
		return true;
	}
	old = MemoryContextSwitchTo(asked_cx);
	entry->req = memcpy(palloc(sizeof(req)), &req, sizeof(req));
	asked = lappend(asked, entry->req);
	MemoryContextSwitchTo(old);
	return true;
}

bool
sift_f2_vac_request_parts(Relation rel, SiftMaintKind kind, int tier, uint32 urgency, uint64 part_id, const uint8 *key_lo, bool wake_backoff, uint64 horizon)
{
	SiftMaintReq req = {.db = MyDatabaseId,.rel = RelationGetRelid(rel),.kind = kind,.tier = tier,.urgency = urgency,.part_id = part_id,.wake_backoff = wake_backoff,.horizon = horizon};

	Assert((part_id == 0) == (key_lo == NULL));
	if (part_id != 0)
		memcpy(req.part_key.lo, key_lo, sizeof(req.part_key.lo));
	return maint_request_opts(rel, req);
}

void
sift_f2_queue_refresh(Relation index, Oid base, SiftRefreshPolicy policy)
{
	policy.base = base;
	(void) maint_request_opts(index, (SiftMaintReq) {.db = MyDatabaseId, .rel = RelationGetRelid(index),
						.kind = SIFT_MK_DERIVED_REFRESH, .tier = SIFT_MAINT_TIER_DEFAULT, .part_key.refresh = policy});
}

void
sift_f2_queue_refresh_wake(Relation index, Oid base, SiftRefreshPolicy policy)
{
	policy.base = base;
	(void) maint_request_opts(index, (SiftMaintReq) {.db = MyDatabaseId, .rel = RelationGetRelid(index),
						.kind = SIFT_MK_DERIVED_REFRESH, .tier = SIFT_MAINT_TIER_DEFAULT, .urgency = 1000,
						.wake_backoff = true, .part_key.refresh = policy});
}

void
sift_f2_maint_request_settle(Relation rel, uint64 part_id, const uint8 *key_lo)
{
	SiftMaintReq req = {.db = MyDatabaseId,.rel = RelationGetRelid(rel),.kind = SIFT_MK_L0_SETTLE,.tier = SIFT_MAINT_TIER_DEFAULT,.part_id = part_id,
		.not_before = GetCurrentTimestamp() + (TimestampTz) sift_maintenance_naptime * 1000};

	memcpy(req.part_key.lo, key_lo, sizeof(req.part_key.lo));
	(void) maint_request_opts(rel, req);
}

bool
sift_f2_maint_request_tier(Relation rel, SiftMaintKind kind, int tier, uint64 part_id, const uint8 *key_lo)
{
	return sift_f2_vac_request_parts(rel, kind, tier, 0, part_id, key_lo, false, 0);
}

bool
sift_f2_maint_request(Relation rel, SiftMaintKind kind, uint64 part_id, const uint8 *key_lo)
{
	return sift_f2_vac_request_parts(rel, kind, SIFT_MAINT_TIER_DEFAULT, 0, part_id, key_lo, false, 0);
}

bool
sift_f2_maint_wake(Relation rel, SiftMaintKind kind, uint64 part_id, const uint8 *key_lo)
{
	return sift_f2_vac_request_parts(rel, kind, SIFT_MAINT_TIER_DEFAULT, 1000, part_id, key_lo, true, 0);
}

#ifdef SIFT_TESTING
int
sift_f2_vac_asked(Oid relid, int kind)
{
	int			n = 0;

	foreach_ptr(SiftMaintReq, req, asked)
		if (req->rel == relid && req->kind == kind)
			n += req->part_id ? 1 : -1;
	return n;
}
#endif

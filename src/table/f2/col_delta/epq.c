#include "postgres.h"
#include "core/cache_slot.h"

#include "executor/executor.h"
#include "lib/ilist.h"
#include "nodes/nodeFuncs.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"

#include "core/catalog.h"
#include "core/dispatch.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/tbl.h"

typedef struct EpqKey
{
	uint64		tid;
	RelFileLocator locator;
	CommandId	cid;
	uint64		scope_id;
} EpqKey;

StaticAssertDecl(sizeof(EpqKey) == 32, "EpqKey must have no padding for HASH_BLOBS");

typedef struct EpqAck
{
	EpqKey		key;
	TransactionId seen_xid;
	CommandId	seen_cid;
	dlist_node	node;
} EpqAck;

typedef struct EpqScope
{
	SiftRegistryLink mt_link, left_link;
	PlanState  *mt_ps;
	ExecProcNodeMtd mt_orig;
	PlanState  *left_ps;
	ExecProcNodeMtd left_orig;
	uint64		scope_id;
	dlist_head	acks;
	MemoryContextCallback cb;
	struct EpqScope *prev_active;
} EpqScope;

static HTAB *epq_acks;
static SiftRegistry mt_scopes, left_scopes;
static EpqScope *current_scope;
static uint64 next_scope_id = 1;
static ExecutorStart_hook_type prev_executor_start;

static void
ack_reset(void *arg pg_attribute_unused())
{
	epq_acks = NULL;
	current_scope = NULL;
}

uint64
sift_epq_ack_scope_id(void)
{
	return current_scope != NULL ? current_scope->scope_id : 0;
}

static void
epq_scope_clear(EpqScope *s)
{
	while (epq_acks && !dlist_is_empty(&s->acks))
	{
		EpqAck	   *ack = dlist_head_element(EpqAck, node, &s->acks);

		dlist_delete(&ack->node);
		hash_search(epq_acks, &ack->key, HASH_REMOVE, NULL);
	}
	dlist_init(&s->acks);
}

void
sift_epq_ack_record(const RelFileLocator *loc, uint64 tid, CommandId cid, const SiftColDeltaLast *seen)
{
	EpqKey		key = {.tid = tid,.locator = *loc,.cid = cid,.scope_id = sift_epq_ack_scope_id()};
	EpqAck	   *ack;
	bool		found;

	if (epq_acks == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(EpqKey),.entrysize = sizeof(EpqAck),.hcxt = TopTransactionContext};
		MemoryContextCallback *cb = MemoryContextAlloc(TopTransactionContext, sizeof(*cb));

		epq_acks = hash_create("sift EPQ acknowledgements", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		*cb = (MemoryContextCallback) {ack_reset, NULL, NULL};
		MemoryContextRegisterResetCallback(TopTransactionContext, cb);
	}
	ack = hash_search(epq_acks, &key, HASH_ENTER, &found);
	ack->seen_xid = seen->xid;
	ack->seen_cid = seen->cid;
	if (current_scope != NULL && !found)
		dlist_push_tail(&current_scope->acks, &ack->node);
}

bool
sift_epq_ack_matches(const RelFileLocator *loc, uint64 tid, CommandId cid, const SiftColDeltaLast *last)
{
	EpqKey		key = {.tid = tid,.locator = *loc,.cid = cid,.scope_id = sift_epq_ack_scope_id()};
	const EpqAck *ack = epq_acks != NULL ? hash_search(epq_acks, &key, HASH_FIND, NULL) : NULL;

	return ack != NULL && ack->seen_xid == last->xid && ack->seen_cid == last->cid;
}

void
sift_epq_ack_drop(const RelFileLocator *loc, uint64 tid, CommandId cid)
{
	EpqKey		key = {.tid = tid,.locator = *loc,.cid = cid,.scope_id = sift_epq_ack_scope_id()};

	EpqAck	   *ack = epq_acks ? hash_search(epq_acks, &key, HASH_FIND, NULL) : NULL;

	if (ack)
	{
		if (current_scope)
			dlist_delete(&ack->node);
		hash_search(epq_acks, &key, HASH_REMOVE, NULL);
	}
}

void
sift_epq_ack_drop_unscoped(const RelFileLocator *loc, uint64 tid, CommandId cid)
{
	EpqKey		key = {.tid = tid,.locator = *loc,.cid = cid,.scope_id = 0};

	if (epq_acks != NULL)
		hash_search(epq_acks, &key, HASH_REMOVE, NULL);
}

void
sift_epq_ack_on_mvcc_fetch(Relation rel, Snapshot snap, uint64 tid)
{
	if (snap != NULL && IsMVCCSnapshot(snap))
		sift_epq_ack_drop_unscoped(&rel->rd_locator, tid, snap->curcid);
}

static void
scope_gone(void *arg)
{
	EpqScope   *s = arg;

	epq_scope_clear(s);
	sift_registry_remove(&mt_scopes, &s->mt_ps, &s->mt_link);
	if (s->left_ps)
		sift_registry_remove(&left_scopes, &s->left_ps, &s->left_link);
	if (current_scope == s)
		current_scope = s->prev_active;
}

static TupleTableSlot *
mt_shim(PlanState *ps)
{
	EpqScope   *s = sift_registry_find(&mt_scopes, &ps);
	EpqScope   *prev = current_scope;
	TupleTableSlot *slot = NULL;

	Assert(s != NULL);
	s->prev_active = prev;
	current_scope = s;
	PG_TRY();
	{
		slot = s->mt_orig(ps);
	}
	PG_FINALLY();
	{
		epq_scope_clear(s);
		current_scope = prev;
	}
	PG_END_TRY();
	return slot;
}

static TupleTableSlot *
left_shim(PlanState *ps)
{
	EpqScope   *s = sift_registry_find(&left_scopes, &ps);

	Assert(s != NULL);
	epq_scope_clear(s);
	return s->left_orig(ps);
}

static ExecProcNodeMtd
swap_exec_node(PlanState *ps, ExecProcNodeMtd shim)
{
	ExecProcNodeMtd orig;

	if (ps->ExecProcNodeReal != NULL)
	{
		orig = ps->ExecProcNodeReal;
		ps->ExecProcNodeReal = shim;
	}
	else
	{
		orig = ps->ExecProcNode;
		ps->ExecProcNode = shim;
	}
	return orig;
}

static bool
mt_targets_sift(const ModifyTableState *mt)
{
	if (mt->rootResultRelInfo != NULL && mt->rootResultRelInfo->ri_RelationDesc->rd_rel->relkind == RELKIND_PARTITIONED_TABLE)
		return true;
	for (int i = 0; i < mt->mt_nrels; i++)
		if (sift_tbl_is_table(mt->resultRelInfo[i].ri_RelationDesc))
			return true;
	return false;
}

static void
wrap_mt(ModifyTableState *mt)
{
	PlanState  *ps = &mt->ps;
	PlanState  *left = ps->lefttree;
	EpqScope   *s;

	if (sift_registry_find(&mt_scopes, &ps) != NULL || !mt_targets_sift(mt))
		return;
	s = palloc0(sizeof(*s));
	sift_registry_add(&mt_scopes, &ps, sizeof(ps), &s->mt_link, s);
	s->cb = (MemoryContextCallback) {.func = scope_gone,.arg = s};
	MemoryContextRegisterResetCallback(CurrentMemoryContext, &s->cb);
	s->mt_ps = ps;
	s->mt_orig = swap_exec_node(ps, mt_shim);
	if (left != NULL && sift_registry_find(&left_scopes, &left) == NULL)
	{
		sift_registry_add(&left_scopes, &left, sizeof(left), &s->left_link, s);
		s->left_ps = left;
		s->left_orig = swap_exec_node(left, left_shim);
	}
	s->scope_id = next_scope_id++;

}

static bool
walk_planstates(PlanState *ps, void *arg pg_attribute_unused())
{
	if (ps == NULL)
		return false;
	if (IsA(ps, ModifyTableState))
		wrap_mt((ModifyTableState *) ps);
	return planstate_tree_walker(ps, walk_planstates, arg);
}

static void
epq_executor_start(QueryDesc *qd, int eflags)
{
	if (prev_executor_start != NULL)
		prev_executor_start(qd, eflags);
	else
		standard_ExecutorStart(qd, eflags);
	if ((eflags & EXEC_FLAG_EXPLAIN_ONLY) == 0 && sift_db_has_extension())
	{
		MemoryContext old = MemoryContextSwitchTo(qd->estate->es_query_cxt);
		ListCell   *lc;

		(void) walk_planstates(qd->planstate, NULL);
		foreach(lc, qd->estate->es_subplanstates)
			(void) walk_planstates((PlanState *) lfirst(lc), NULL);
		MemoryContextSwitchTo(old);
	}
}

void
sift_epq_init(void)
{
	prev_executor_start = ExecutorStart_hook;
	ExecutorStart_hook = epq_executor_start;
}

/*
 * col/track_hear.c - the triggers of an index with track_changes as a set: which tables must be heard (the table of the index, and for a statement trigger every table above it), which triggers the index
 * has, what they lack, and the locks that making and dropping them take. The completeness of the log that they make is decided in col/f1/track/track.c (format major 1).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/skey.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/dependency.h"
#include "catalog/namespace.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_index.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_subscription_rel.h"
#include "catalog/pg_trigger.h"
#include "commands/trigger.h"
#include "common/hashfn.h"
#include "mb/pg_wchar.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "storage/lmgr.h"
#include "storage/lock.h"
#include "tcop/cmdtag.h"
#include "tcop/pquery.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/portal.h"
#include "utils/syscache.h"

#include "col/am.h"
#include "col/am/conn_route.h"
#include "col/track_hear.h"
#include "core/cachebudget.h"
#include "core/depend.h"
#include "core/meta_peek.h"
#include "core/quarantine/quarantine.h"
#include "core/restrict.h"

/* Every table above relid, through partitions and inheritance, appended to *parents */
static void
add_parents(Oid relid, List **parents)
{
	Relation	rel = table_open(InheritsRelationId, AccessShareLock);
	ScanKeyData key;
	SysScanDesc scan;
	HeapTuple	tup;
	List	   *direct = NIL;

	ScanKeyInit(&key, Anum_pg_inherits_inhrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(relid));
	scan = systable_beginscan(rel, InheritsRelidSeqnoIndexId, true, NULL, 1, &key);
	while (HeapTupleIsValid(tup = systable_getnext(scan)))
		direct = lappend_oid(direct, ((Form_pg_inherits) GETSTRUCT(tup))->inhparent);
	systable_endscan(scan);
	table_close(rel, AccessShareLock);
	foreach_oid(parent, direct)
		if (!list_member_oid(*parents, parent))
		{
			*parents = lappend_oid(*parents, parent);
			add_parents(parent, parents);
		}
}

/* The tables whose statements the triggers of an index on heap must hear: the table, and (a statement trigger) the tables above it */
List *
sift_col_hear_tables(Oid heapoid, bool row)
{
	List	   *tables = list_make1_oid(heapoid);

	if (!row)
		add_parents(heapoid, &tables);
	return tables;
}

static void
read_trigger(Oid funcoid, Oid toid, List **trigs, bool row)
{
	Relation	trel = table_open(TriggerRelationId, AccessShareLock);
	ScanKeyData key;
	SysScanDesc scan;
	HeapTuple	tp;

	ScanKeyInit(&key, Anum_pg_trigger_oid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(toid));
	scan = systable_beginscan(trel, TriggerOidIndexId, true, NULL, 1, &key);
	if (HeapTupleIsValid(tp = systable_getnext(scan)))
	{
		Form_pg_trigger tg = (Form_pg_trigger) GETSTRUCT(tp);

		if (tg->tgtype & (TRIGGER_TYPE_DELETE | TRIGGER_TYPE_UPDATE))
		{
			HearTrig   *h = palloc0(sizeof(HearTrig));
			bool		shape = tg->tgfoid == funcoid && !tg->tgdeferrable && (tg->tgtype & (TRIGGER_TYPE_BEFORE | TRIGGER_TYPE_INSTEAD)) == 0 &&
				((tg->tgtype & TRIGGER_TYPE_ROW) != 0) == row && tg->tgattr.dim1 == 0;

			h->oid = toid;
			h->relid = tg->tgrelid;
			h->name = tg->tgname;
			h->events = ((tg->tgtype & TRIGGER_TYPE_DELETE) ? HEAR_EVENT(0) : 0) | ((tg->tgtype & TRIGGER_TYPE_UPDATE) ? HEAR_EVENT(1) : 0);
			h->witness = HeapTupleHeaderGetRawXmin(tp->t_data);
			h->frozen = HeapTupleHeaderXminFrozen(tp->t_data);
			h->shape = shape;
			h->ok = shape && tg->tgenabled == TRIGGER_FIRES_ALWAYS;
			h->origin = shape && tg->tgenabled == TRIGGER_FIRES_ON_ORIGIN;
			*trigs = lappend(*trigs, h);
		}
	}
	systable_endscan(scan);
	table_close(trel, AccessShareLock);
}

/* The triggers of the index, whatever table they are on (NIL while the extension is not updated to the release that has the function) */
List *
sift_col_hear_find(Relation index, bool row)
{
	Relation	drel;
	ScanKeyData key[2];
	SysScanDesc scan;
	HeapTuple	tup;
	List	   *trigs = NIL;
	Oid			funcoid = sift_col_track_function(true);

	/* the extension is not updated to the release that has the function yet (the library is: ALTER INDEX of any option asks): no trigger can be its own */
	if (!OidIsValid(funcoid))
		return NIL;
	drel = table_open(DependRelationId, AccessShareLock);
	/* this release: the index depends on its triggers */
	ScanKeyInit(&key[0], Anum_pg_depend_classid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
	ScanKeyInit(&key[1], Anum_pg_depend_objid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationGetRelid(index)));
	scan = systable_beginscan(drel, DependDependerIndexId, true, NULL, 2, key);
	while (HeapTupleIsValid(tup = systable_getnext(scan)))
	{
		Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);

		if (d->refclassid == TriggerRelationId && d->deptype == DEPENDENCY_NORMAL && d->refobjsubid == 0)
			read_trigger(funcoid, d->refobjid, &trigs, row);
	}
	systable_endscan(scan);
	if (trigs != NIL)
	{
		table_close(drel, AccessShareLock);
		return trigs;
	}
	/* an earlier release (until ALTER EXTENSION UPDATE converts them): the triggers depend on the index */
	ScanKeyInit(&key[0], Anum_pg_depend_refclassid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
	ScanKeyInit(&key[1], Anum_pg_depend_refobjid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationGetRelid(index)));
	scan = systable_beginscan(drel, DependReferenceIndexId, true, NULL, 2, key);
	while (HeapTupleIsValid(tup = systable_getnext(scan)))
	{
		Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);

		if (d->classid == TriggerRelationId && d->deptype == DEPENDENCY_AUTO && d->refobjsubid == 0)
			read_trigger(funcoid, d->objid, &trigs, row);
	}
	systable_endscan(scan);
	table_close(drel, AccessShareLock);
	return trigs;
}

static int
trig_cmp(const ListCell *a, const ListCell *b)
{
	const HearTrig *x = lfirst(a);
	const HearTrig *y = lfirst(b);

	return x->relid != y->relid ? (x->relid < y->relid ? -1 : 1) : (x->oid < y->oid ? -1 : x->oid > y->oid);
}

/* The identity of the triggers of one event: the xmin of the only one, and for several the combination of theirs in the order of their tables */
uint32
sift_col_hear_witness(List *trigs, int event)
{
	uint32		w = 0;
	bool		first = true;
	List	   *sorted = list_copy(trigs);

	list_sort(sorted, trig_cmp);
	foreach_ptr(HearTrig, t, sorted)
		if (t->events & HEAR_EVENT(event))
		{
			w = first ? t->witness : hash_combine(w, t->witness);
			first = false;
		}
	return w;
}

/* Each trigger of the event is as the option made it (or as ENABLE TRIGGER left it), and the identity they have together: what a log that was complete names, whichever tables they are on */
bool
sift_col_hear_all_ok(List *trigs, int event, uint32 *witness)
{
	bool		ok = true;

	foreach_ptr(HearTrig, t, trigs)
		ok &= !(t->events & HEAR_EVENT(event)) || t->ok;
	*witness = sift_col_hear_witness(trigs, event);
	return ok;
}

/* An index of format major 2 has one trigger on its table for both events; any other has one for each */
static int
event_slots(Relation index)
{
	return sift_col_ops(index)->tracks_addresses ? 1 : 2;
}

static int
slot_events(Relation index, int slot)
{
	return sift_col_ops(index)->tracks_addresses ? HEAR_BOTH : HEAR_EVENT(slot);
}

/* What the triggers are for each event, against the tables that must be heard */
void
sift_col_hear_read(Oid heapoid, Relation index, List *trigs, Hear h[2])
{
	List	   *tables = sift_col_hear_tables(heapoid, sift_col_track_ctid(index));

	for (int e = 0; e < 2; e++)
	{
		List	   *mine = NIL;
		bool		whole,
					frozen,
					ok = true,
					enabled = true,
					any_origin = false;

		foreach_ptr(HearTrig, t, trigs)
			if (t->events & HEAR_EVENT(e))
				mine = lappend(mine, t);
		whole = list_length(mine) == list_length(tables);
		frozen = list_length(mine) > 0;
		foreach_ptr(HearTrig, t, mine)
		{
			whole &= list_member_oid(tables, t->relid);
			frozen &= t->frozen;
			ok &= t->ok && t->events == slot_events(index, e);
			enabled &= t->ok || t->origin;
			any_origin |= t->origin;
		}
		/* one for each table: as many as the tables, each on one of them, and none twice */
		foreach_oid(tbl, tables)
		{
			int			on = 0;

			foreach_ptr(HearTrig, t, mine)
				on += t->relid == tbl;
			whole &= on == 1;
		}
		h[e] = (Hear) {
			.n = list_length(mine), .whole = whole, .ok = whole && ok, .origin = whole && enabled && any_origin,
			.witness = sift_col_hear_witness(mine, e), .frozen = frozen
		};
	}
}

/*
 * The lock a trigger of a table takes to be made (ShareRowExclusiveLock) or dropped (AccessExclusiveLock), for a table above that of the index: taken without waiting for long, and never for good. A
 * statement on the parent locks the parent, then its partitions, and the build or the DDL on one of them holds that table first: waiting for the parent then would be a deadlock with a writer that
 * waits for the table, which the lock manager ends by cancelling one of them, the writer as likely as not. The caller leaves what it could not do to the maintenance worker (sift_col_track_rearm).
 */
#define PARENT_LOCK_TRIES	20
#define PARENT_LOCK_NAP_US	10000

bool
sift_col_hear_lock_briefly(Oid relid, LOCKMODE mode)
{
	for (int tries = 0; !ConditionalLockRelationOid(relid, mode); tries++)
	{
		if (tries == PARENT_LOCK_TRIES)
			return false;
		pg_usleep(PARENT_LOCK_NAP_US);
		CHECK_FOR_INTERRUPTS();
	}
	return true;
}

/* The table of an index whose statement holds the index and not the table (ALTER INDEX): locked briefly, never waited for, so that the index is never held while its table is (what, for the error) */
Relation
sift_col_open_heap_briefly(Relation index, LOCKMODE mode, const char *what)
{
	Oid			heapid = index->rd_index->indrelid;

	if (!sift_col_hear_lock_briefly(heapid, mode))
		ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE), errmsg("could not lock the table of index \"%s\" to %s", RelationGetRelationName(index), what),
						errdetail("A statement holds it, and this one holds the index, which that statement may be waiting for."), errhint("Run the statement again.")));
	return table_open(heapid, NoLock);
}

/* The locks that dropping the triggers an index has and making those it needs take, on the tables other than that of the index */
static bool
sift_col_hear_lock_all(Relation heap, Relation index)
{
	foreach_ptr(HearTrig, t, sift_col_hear_find(index, false))
		if (t->relid != RelationGetRelid(heap) && !sift_col_hear_lock_briefly(t->relid, AccessExclusiveLock))
			return false;
	foreach_oid(tbl, sift_col_hear_tables(RelationGetRelid(heap), sift_col_track_ctid(index)))
		if (tbl != RelationGetRelid(heap) && !sift_col_hear_lock_briefly(tbl, ShareRowExclusiveLock))
			return false;
	return true;
}

/* PostgreSQL gives an internal trigger the name "<name>_<oid of the trigger>" in a NAMEDATALEN buffer: a name that leaves no room for the 10 digits of that oid loses the oid that tells two triggers apart */
#define HEAR_NAME_MAX	(NAMEDATALEN - 1 - (1 + 10))

static char *
trigger_name(int events, Relation index)
{
	const char *prefix = events == HEAR_BOTH ? "sift_track_" : (events & HEAR_EVENT(1)) ? "sift_track_update_" : "sift_track_delete_";
	const char *name = RelationGetRelationName(index);

	return psprintf("%s%.*s", prefix, pg_mbcliplen(name, strlen(name), HEAR_NAME_MAX - (int) strlen(prefix)), name);
}

static void
create_trigger(Oid relid, Relation index, int events)
{
	CreateTrigStmt *stmt = makeNode(CreateTrigStmt);
	TriggerTransition *tt = makeNode(TriggerTransition);
	Oid			funcoid = sift_col_track_function(false);
	bool		row = sift_col_track_ctid(index);
	ObjectAddress trig,
				idx;

	tt->name = "old_rows";
	tt->isNew = false;
	tt->isTable = true;
	stmt->trigname = trigger_name(events, index);
	stmt->relation = makeRangeVar(get_namespace_name(get_rel_namespace(relid)), get_rel_name(relid), -1);
	stmt->funcname = list_make2(makeString("sift"), makeString(HEAR_FUNCTION));
	stmt->args = list_make1(makeString(psprintf("%u", RelationGetRelid(index))));
	stmt->row = row;
	stmt->timing = TRIGGER_TYPE_AFTER;
	stmt->events = ((events & HEAR_EVENT(0)) ? TRIGGER_TYPE_DELETE : 0) | ((events & HEAR_EVENT(1)) ? TRIGGER_TYPE_UPDATE : 0);
	stmt->transitionRels = row ? NIL : list_make1(tt);
	trig = sift_create_trigger(stmt, relid, funcoid);
	ObjectAddressSet(idx, RelationRelationId, RelationGetRelid(index));
	sift_depend(&idx, &trig, DEPENDENCY_NORMAL);
}

void
sift_col_hear_create(Relation heap, Relation index)
{
	foreach_oid(tbl, sift_col_hear_tables(RelationGetRelid(heap), sift_col_track_ctid(index)))
		for (int slot = 0; slot < event_slots(index); slot++)
			create_trigger(tbl, index, slot_events(index, slot));
}

static void
drop_trigger(Relation index, const HearTrig *t)
{
	sift_undepend(RelationRelationId, RelationGetRelid(index), DEPENDENCY_NORMAL, TriggerRelationId, t->oid);
	CommandCounterIncrement();
	sift_col_track_delete_trigger(t->oid);
}

/* All the triggers of the index, on whatever tables: the caller holds the locks that dropping them takes */
void
sift_col_hear_drop_all(Relation index)
{
	foreach_ptr(HearTrig, t, sift_col_hear_find(index, false))
		drop_trigger(index, t);
	CommandCounterIncrement();
}

HearPlan
sift_col_hear_plan(Relation heap, Relation index, List *trigs)
{
	HearPlan	plan = {0};
	List	   *tables = sift_col_hear_tables(RelationGetRelid(heap), sift_col_track_ctid(index));

	foreach_oid(tbl, tables)
		for (int slot = 0; slot < event_slots(index); slot++)
		{
			int			on = 0;
			int			want = slot_events(index, slot);

			foreach_ptr(HearTrig, t, trigs)
				if (t->relid == tbl && (t->events & want) && (!t->shape || t->events != want))
					plan.drop = list_append_unique_ptr(plan.drop, t);
				else if (t->relid == tbl && (t->events & want))
				{
					on++;
					plan.bad |= t->events != want;
					if (t->origin)
						plan.enable = lappend(plan.enable, t);
					else
						plan.bad |= !t->ok;
				}
			if (on == 0)
				plan.make = lappend(plan.make, memcpy(palloc(sizeof(HearWant)), &(HearWant) {tbl, want}, sizeof(HearWant)));
			plan.bad |= on > 1;
		}
	foreach_ptr(HearTrig, t, trigs)
		if (!list_member_oid(tables, t->relid))
			plan.drop = lappend(plan.drop, t);
	return plan;
}

bool
sift_col_hear_plan_empty(const HearPlan *plan)
{
	return plan->make == NIL && plan->enable == NIL && plan->drop == NIL;
}

/* Drain the initial writers without queuing, then join the lock queue so
 * overlapping writers cannot indefinitely postpone trigger installation. */
static bool
lock_to_arm(Relation heap, Oid relid)
{
	if (relid != RelationGetRelid(heap))
		return sift_col_hear_lock_briefly(relid, ShareRowExclusiveLock);
	if (!CheckRelationLockedByMe(heap, ShareRowExclusiveLock, true) &&
		!ConditionalLockRelationOid(relid, ShareRowExclusiveLock))
	{
		sift_col_drain_writers(relid, ShareRowExclusiveLock);
		LockRelationOid(relid, ShareRowExclusiveLock);
	}
	return true;
}

/* The plan, under the locks it takes (a table above the heap is waited for briefly): false, and nothing done, when one stays busy */
bool
sift_col_hear_apply(Relation heap, Relation index, const HearPlan *plan)
{
	foreach_ptr(HearWant, w, plan->make)
		if (!lock_to_arm(heap, w->relid))
			return false;
	foreach_ptr(HearTrig, t, plan->enable)
		if (!lock_to_arm(heap, t->relid))
			return false;
	foreach_ptr(HearTrig, t, plan->drop)
		if (!sift_col_hear_lock_briefly(t->relid, AccessExclusiveLock))
			return false;
	foreach_ptr(HearWant, w, plan->make)
		create_trigger(w->relid, index, w->events);
	foreach_ptr(HearTrig, t, plan->enable)
	{
		Relation	rel = t->relid == RelationGetRelid(heap) ? heap : table_open(t->relid, AccessShareLock);

		EnableDisableTrigger(rel, NameStr(t->name), InvalidOid, TRIGGER_FIRES_ALWAYS, false, false, ShareRowExclusiveLock);
		if (rel != heap)
			table_close(rel, NoLock);
	}
	foreach_ptr(HearTrig, t, plan->drop)
		drop_trigger(index, t);
	CommandCounterIncrement();
	return true;
}

/*
 * May the triggers be made now? REINDEX fires no event trigger, and the statement that touches the first sift_col index of a session loads the library (and its hooks) after it holds its locks. So a
 * REINDEX asks only when no other session holds a lock that conflicts with it: one that finds another holder of ShareLock does not wait for it (that one may be waiting for this one) and leaves
 * the triggers to the maintenance worker (sift_col_track_rearmable); both of two that must make them find the other and wait for nothing. CREATE INDEX takes the lock first (the event trigger of sql/5.0/05-index-build-lock.sql) and an index that this transaction made has no other REINDEX; ALTER INDEX
 * holds it; a concurrent build holds ShareUpdateExclusiveLock, which two of them cannot hold. The other tables take the lock briefly (sift_col_hear_lock_all).
 */
bool
sift_col_hear_may_make(Relation heap, Relation index, bool concurrent)
{
	LOCKTAG		tag;
	int			holders;

	if (!sift_col_hear_lock_all(heap, index))
		return false;
	if (concurrent || index->rd_createSubid != InvalidSubTransactionId || CheckRelationLockedByMe(heap, ShareRowExclusiveLock, true))
		return true;
	SET_LOCKTAG_RELATION(tag, MyDatabaseId, RelationGetRelid(heap));
	(void) GetLockConflicts(&tag, ShareRowExclusiveLock, &holders);
	return holders == 0;
}

/* The triggers of the index are dropped, each table held briefly: a statement that holds one, while this one holds the table of the index, may be waiting for it */
void
sift_col_hear_remove(Relation index)
{
	foreach_ptr(HearTrig, t, sift_col_hear_find(index, false))
		if (!sift_col_hear_lock_briefly(t->relid, AccessExclusiveLock))
			ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE), errmsg("could not lock table \"%s\" to remove the track_changes triggers of index \"%s\"", get_rel_name(t->relid), RelationGetRelationName(index)),
							errdetail("A statement holds it, and this one holds the table of the index, which that statement may be waiting for."),
							errhint("Run the statement again.")));
	sift_col_hear_drop_all(index);
}

typedef struct HearSwap
{
	Oid			origin;
	Oid			copy;
	int			ntriggers;
	Oid		   *triggers;
} HearSwap;

static List *hear_swaps;
static MemoryContext hear_swap_cx;

static void
move_trigger_dependency(Oid from, Oid to, Oid trigger)
{
	ObjectAddress idx,
				trg;

	sift_undepend(RelationRelationId, from, DEPENDENCY_NORMAL, TriggerRelationId, trigger);
	sift_undepend(TriggerRelationId, trigger, DEPENDENCY_AUTO, RelationRelationId, from);
	ObjectAddressSet(idx, RelationRelationId, to);
	ObjectAddressSet(trg, TriggerRelationId, trigger);
	sift_depend(&idx, &trg, DEPENDENCY_NORMAL);
}

/* PostgreSQL exchanges the dependencies of both indexes at REINDEX CONCURRENTLY swap. Keep each trigger with the format it served during validation. */
static void
hear_swap_xact(XactEvent event, void *arg)
{
	if (event == XACT_EVENT_PRE_COMMIT && TransactionIdIsValid(GetTopTransactionIdIfAny()))
	{
		CommandCounterIncrement();
		foreach_ptr(HearSwap, swap, hear_swaps)
		{
			if (!get_index_isvalid(swap->copy))
				continue;
			if (!get_index_isvalid(swap->origin))
			{
				Relation	copy = index_open(swap->copy, NoLock);
				List	   *swapped = sift_col_hear_find(copy, false);

				foreach_ptr(HearTrig, t, swapped)
					move_trigger_dependency(swap->copy, swap->origin, t->oid);
				list_free_deep(swapped);
				for (int i = 0; i < swap->ntriggers; i++)
					move_trigger_dependency(swap->origin, swap->copy, swap->triggers[i]);
				index_close(copy, NoLock);
			}
			pfree(swap->triggers);
			pfree(swap);
			hear_swaps = foreach_delete_current(hear_swaps, swap);
		}
	}
	if (event == XACT_EVENT_ABORT || hear_swaps == NIL)
	{
		UnregisterXactCallback(hear_swap_xact, NULL);
		sift_cache_delete_context(hear_swap_cx);
		hear_swap_cx = NULL;
		hear_swaps = NIL;
	}
}

void
sift_col_hear_defer_swap(Oid origin, Relation copy)
{
	List	   *trigs = sift_col_hear_find(copy, false);
	int			n = list_length(trigs);
	MemoryContext old;
	HearSwap   *swap;
	int			i = 0;

	if (n == 0)
		return;
	if (hear_swap_cx == NULL)
	{
		RegisterXactCallback(hear_swap_xact, NULL);
		hear_swap_cx = sift_cache_create_context("sift concurrent track swaps");
	}
	old = MemoryContextSwitchTo(hear_swap_cx);
	swap = palloc(sizeof(*swap));
	swap->origin = origin;
	swap->copy = RelationGetRelid(copy);
	swap->ntriggers = n;
	swap->triggers = palloc(sizeof(Oid) * n);
	foreach_ptr(HearTrig, t, trigs)
		swap->triggers[i++] = t->oid;
	hear_swaps = lappend(hear_swaps, swap);
	MemoryContextSwitchTo(old);
	list_free_deep(trigs);
}

/* By the schema oid, not LookupFuncName: a qualified name asks for USAGE on the schema, which an owner of the table creating the index need not have. */
static Oid
track_lookup_function(const char *name, bool missing_ok)
{
	Oid			nsp = get_namespace_oid("sift", missing_ok);
	Oid			fn = OidIsValid(nsp) ? GetSysCacheOid3(PROCNAMEARGSNSP, Anum_pg_proc_oid, CStringGetDatum(name),
													   PointerGetDatum(buildoidvector(NULL, 0)), ObjectIdGetDatum(nsp)) : InvalidOid;

	SIFT_INVARIANT(OidIsValid(fn) || missing_ok, "sift: function sift.%s() does not exist", name);
	return fn;
}

Oid
sift_col_track_function(bool missing_ok)
{
	return track_lookup_function(HEAR_FUNCTION, missing_ok);
}

/*
 * Is the table the target of a logical replication subscription? The apply worker changes rows without firing statement triggers, so the deletes it applies would
 * not be heard, and nothing in the log would say so.
 */
static bool
subscribed(Oid heapoid)
{
	Relation	rel = table_open(SubscriptionRelRelationId, AccessShareLock);
	ScanKeyData key;
	SysScanDesc scan;
	bool		found;

	ScanKeyInit(&key, Anum_pg_subscription_rel_srrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(heapoid));
	scan = systable_beginscan(rel, InvalidOid, false, NULL, 1, &key);
	found = HeapTupleIsValid(systable_getnext(scan));
	systable_endscan(scan);
	table_close(rel, AccessShareLock);
	return found;
}

/*
 * Why a statement trigger cannot hear what happens to the rows of a table, NULL when it can (the apply worker of a subscription fires none, and a subscription of a parent applies its rows to
 * the partitions; pg_upgrade restores the indexes of an older release into an extension that is not updated yet, which has no function for the trigger).
 */
const char *
sift_col_track_deaf(Relation heap)
{
	if (!OidIsValid(sift_col_track_function(true)))
		return "the extension is not updated to the release that has sift.col_track_old_rows(): run ALTER EXTENSION pg_sift UPDATE";
	foreach_oid(tbl, sift_col_hear_tables(RelationGetRelid(heap), false))
		if (subscribed(tbl))
			return "the table is the target of a logical replication subscription, or its parent is, and the apply worker fires no statement trigger";
	return NULL;
}

/* pg_upgrade restores an index as a placeholder, whose files the old cluster's replace, before ALTER EXTENSION UPDATE: an extension of a release without the trigger function has no trigger to make */
bool
sift_col_track_awaits_update(void)
{
	return IsBinaryUpgrade && !OidIsValid(sift_col_track_function(true));
}

/*
 * The index a trigger serves: the one that depends on it. REINDEX CONCURRENTLY swaps what depends on the old index and on the new one before it drops the old, so the oid in the arguments (the one the trigger was made for)
 * names an index that is gone afterwards.
 */
static Oid
depends_index(Oid trigger)
{
	SiftDependScan scan;
	SiftDependEdge e;
	Oid			index = InvalidOid;

	sift_depend_scan_begin(&scan, TriggerRelationId, trigger, true);
	while (!OidIsValid(index) && sift_depend_scan_next(&scan, &e))
		if (e.deptype == DEPENDENCY_NORMAL && e.subid == 0 && get_rel_relkind(e.rel) == RELKIND_INDEX)
			index = e.rel;
	sift_depend_scan_end(&scan);
	return index;
}

/* The index that an earlier release made the trigger the dependent of: the library that is not yet followed by ALTER EXTENSION UPDATE finds its indexes so (sift.col_track_convert) */
Oid
sift_col_track_legacy_trigger_index(Oid trigger)
{
	SiftDependScan scan;
	SiftDependEdge e;
	Oid			index = InvalidOid;

	sift_depend_scan_begin(&scan, TriggerRelationId, trigger, false);
	while (!OidIsValid(index) && sift_depend_scan_next(&scan, &e))
		if (e.deptype == DEPENDENCY_AUTO && e.rel_subid == 0 && get_rel_relkind(e.rel) == RELKIND_INDEX)
			index = e.rel;
	sift_depend_scan_end(&scan);
	return index;
}

/*
 * The index a trigger serves: the one that depends on it, or the one an earlier release made it the dependent of (until ALTER EXTENSION UPDATE converts it). InvalidOid for a trigger
 * whose index is deleted: the transaction that deletes an index removes its triggers just before it commits, so its own later statements and the ones that run beside it fire a trigger with
 * no index behind it, and have nothing to do.
 */
Oid
sift_col_track_trigger_index(Oid trigger)
{
	Oid			index = depends_index(trigger);

	return OidIsValid(index) ? index : sift_col_track_legacy_trigger_index(trigger);
}

/* The index has the definition of orig, as a concurrent build copies it: table, access method, key and INCLUDE columns, operator families, collations, uniqueness, expressions, predicate */
static bool
copies(Relation heap, Relation index, Relation orig)
{
	Form_pg_index a = index->rd_index,
				b = orig->rd_index;

	return orig->rd_rel->relkind == RELKIND_INDEX && orig->rd_rel->relam == index->rd_rel->relam && b->indrelid == RelationGetRelid(heap) &&
		b->indnatts == a->indnatts && b->indnkeyatts == a->indnkeyatts && b->indisunique == a->indisunique &&
		memcmp(b->indkey.values, a->indkey.values, a->indnatts * sizeof(int16)) == 0 &&
		memcmp(orig->rd_opfamily, index->rd_opfamily, a->indnkeyatts * sizeof(Oid)) == 0 &&
		memcmp(orig->rd_indcollation, index->rd_indcollation, a->indnkeyatts * sizeof(Oid)) == 0 &&
		equal(RelationGetIndexExpressions(orig), RelationGetIndexExpressions(index)) && equal(RelationGetIndexPredicate(orig), RelationGetIndexPredicate(index));
}

typedef struct SiftReindexPair
{
	Oid			copy;
	Oid			origin;
} SiftReindexPair;

static List *reindex_pairs;

static void
clear_reindex_pairs(void *arg)
{
	reindex_pairs = NIL;
}

/* index_concurrently_create_copy holds RowExclusiveLock on its source through
 * the catalog phase. All other source indexes are only held in
 * ShareUpdateExclusiveLock until their own copies are created. */
void
sift_col_ric_record(Oid copy, Oid am)
{
	Relation	indexes;
	SysScanDesc scan;
	ScanKeyData key;
	Oid			heap;
	Oid			origin = InvalidOid;
	SiftReindexPair *pair;
	MemoryContext old;
	HeapTuple	tuple;
	Form_pg_index form;

	if (ActivePortal == NULL || ActivePortal->commandTag != CMDTAG_REINDEX)
		return;
	CommandCounterIncrement();
	if (get_rel_relam(copy) != am || get_rel_relkind(copy) != RELKIND_INDEX)
		return;
	tuple = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(copy));
	SIFT_INVARIANT(HeapTupleIsValid(tuple), "created index has no pg_index row");
	form = (Form_pg_index) GETSTRUCT(tuple);
	heap = form->indisready ? InvalidOid : form->indrelid;
	ReleaseSysCache(tuple);
	if (!OidIsValid(heap))
		return;
	indexes = table_open(IndexRelationId, AccessShareLock);
	ScanKeyInit(&key, Anum_pg_index_indrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(heap));
	scan = systable_beginscan(indexes, IndexIndrelidIndexId, true, NULL, 1, &key);
	while (HeapTupleIsValid(tuple = systable_getnext(scan)))
	{
		Oid			oid = ((Form_pg_index) GETSTRUCT(tuple))->indexrelid;
		bool		seen = false;

		if (oid == copy || !CheckRelationOidLockedByMe(oid, RowExclusiveLock, false) || get_rel_relam(oid) != am)
			continue;
		foreach_ptr(SiftReindexPair, p, reindex_pairs)
			seen |= p->origin == oid;
		if (seen)
			continue;
		SIFT_INVARIANT(!OidIsValid(origin), "concurrent reindex copy has multiple sources");
		origin = oid;
	}
	systable_endscan(scan);
	table_close(indexes, AccessShareLock);
	SIFT_INVARIANT(OidIsValid(origin), "concurrent reindex copy has no source");
	old = MemoryContextSwitchTo(ActivePortal->portalContext);
	if (reindex_pairs == NIL)
	{
		MemoryContextCallback *cleanup = palloc(sizeof(*cleanup));

		*cleanup = (MemoryContextCallback) {.func = clear_reindex_pairs};
		MemoryContextRegisterResetCallback(ActivePortal->portalContext, cleanup);
	}
	pair = palloc(sizeof(*pair));
	*pair = (SiftReindexPair) {copy, origin};
	reindex_pairs = lappend(reindex_pairs, pair);
	MemoryContextSwitchTo(old);
}

Oid
sift_col_ric_origin(Relation index)
{
	foreach_ptr(SiftReindexPair, p, reindex_pairs)
		if (p->copy == RelationGetRelid(index))
			return p->origin;
	return InvalidOid;
}

/* The index is out of service, or its block 0 does not say its format: one that no write has found damaged yet is not read either */
static bool
out_of_service(Relation index)
{
	return sift_index_quarantined(index) || sift_meta_peek_format(index).status != SIFT_FMT_KNOWN;
}

/* The two triggers of orig are on every table that must be heard (it is in service: its block 0 says its format) */
static bool
heard_whole(Relation heap, Relation orig)
{
	List	   *trigs;
	Hear		h[2];

	if (out_of_service(orig))
		return false;
	trigs = sift_col_hear_find(orig, sift_col_track_ctid(orig));
	sift_col_hear_read(RelationGetRelid(heap), orig, trigs, h);
	list_free_deep(trigs);
	return h[0].whole && h[1].whole;
}

/*
 * Discover the swap origin of index (REINDEX CONCURRENTLY or pg_repack) and collect its service/format/trigger evidence from a single open of the origin relation.
 * Returns true when a valid copy origin exists and populates *out.
 */
bool
sift_col_swap_origin_evidence(Relation heap, Relation index, bool row, SiftSwapOrigin *out)
{
	Oid			ric = sift_col_ric_origin(index);
	Oid			origin = OidIsValid(ric) ? ric : sift_col_repack_index_oid(RelationGetRelationName(index));
	Relation	orig;

	memset(out, 0, sizeof(*out));
	if (!OidIsValid(origin) || origin == RelationGetRelid(index) || (orig = try_relation_open(origin, AccessShareLock)) == NULL)
		return false;
	if (!copies(heap, index, orig))
	{
		relation_close(orig, AccessShareLock);
		return false;
	}
	out->origin = origin;
	out->ric = OidIsValid(ric);
	out->in_service = !out_of_service(orig);
	if (out->in_service)
	{
		List	   *trigs;
		Hear		own[2];

		out->tracks_addresses = sift_col_ops(orig)->tracks_addresses;
		out->ctid = sift_col_track_ctid(orig);
		trigs = sift_col_hear_find(orig, row);
		if (trigs != NIL)
			out->first_trigger = ((HearTrig *) linitial(trigs))->oid;
		sift_col_hear_read(RelationGetRelid(heap), index, trigs, out->h);
		out->per_event_shape = out->h[0].whole && out->h[1].whole;
		foreach_ptr(HearTrig, t, trigs)
			out->per_event_shape &= t->shape && (t->events == HEAR_EVENT(0) || t->events == HEAR_EVENT(1));
		if (out->ctid == row)
			sift_col_hear_read(RelationGetRelid(heap), orig, trigs, own);
		else
		{
			List	   *own_trigs = sift_col_hear_find(orig, out->ctid);

			sift_col_hear_read(RelationGetRelid(heap), orig, own_trigs, own);
			list_free_deep(own_trigs);
		}
		out->whole = own[0].whole && own[1].whole;
		list_free_deep(trigs);
	}
	relation_close(orig, AccessShareLock);
	return true;
}

/* The index is a copy of origin (triggered: and origin has its two triggers) */
static bool
copied_from(Relation heap, Relation index, Oid origin, bool triggered)
{
	Relation	orig;
	bool		ok;

	if (!OidIsValid(origin) || origin == RelationGetRelid(index) || (orig = try_relation_open(origin, AccessShareLock)) == NULL)
		return false;
	ok = copies(heap, index, orig) && (!triggered || heard_whole(heap, orig));
	relation_close(orig, AccessShareLock);
	return ok;
}

/* A concurrent reindex records the source when PostgreSQL creates the copy. */
Oid
sift_col_swap_origin(Relation heap, Relation index, bool triggered)
{
	Oid			origin = sift_col_ric_origin(index);

	if (!OidIsValid(origin))
		origin = sift_col_repack_index_oid(RelationGetRelationName(index));
	return copied_from(heap, index, origin, triggered) ? origin : InvalidOid;
}

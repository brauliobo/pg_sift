#pragma GCC diagnostic ignored "-Wmissing-prototypes"
/*
 * src/host_pg/col_track.c - PostgreSQL change-tracking trigger and swap host hooks for col.
 */
#include "host_pg/col_f1_rs.h"
#include "access/sysattr.h"
#include "access/visibilitymap.h"
#include "catalog/dependency.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_index.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_subscription_rel.h"
#include "catalog/pg_trigger.h"
#include "commands/trigger.h"
#include "mb/pg_wchar.h"
#include "nodes/bitmapset.h"
#include "nodes/parsenodes.h"
#include "parser/parse_clause.h"
#include "parser/parse_collate.h"
#include "parser/parse_node.h"
#include "parser/parse_relation.h"
#include "parser/parser.h"
#include "storage/lock.h"
#include "storage/predicate.h"
#include "storage/spin.h"
#include "tcop/cmdtag.h"
#include "tcop/pquery.h"
#include "utils/acl.h"
#include "utils/guc.h"
#include "utils/portal.h"
#include "col/am/conn_route.h"
#include "col/ixscan.h"
#include "col/track_hear.h"
#include "core/depend.h"
#include "core/shm/dsmreg.h"
#include "core/sql/api.h"
extern SiftStatus sift_rs_col_hear_read(Oid heapoid, Relation index, List *trigs, Hear *h_out, SiftErrBuf *err);
extern SiftStatus sift_rs_col_hear_plan(Relation heap, Relation index, List *trigs, HearPlan *out_plan, SiftErrBuf *err);
extern SiftStatus sift_rs_col_hear_apply(Relation heap, Relation index, const HearPlan *plan, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_col_swap_origin_evidence(Relation heap, Relation index, bool row, SiftSwapOrigin *out, bool *ok_out, SiftErrBuf *err);
SiftStatus sift_r3_th_direct_parents(Oid relid, Oid **out_oids, int *out_n, SiftErrBuf *err) {
	SiftStatus st;
	*out_oids = NULL;
	*out_n = 0;
	SIFT_HOST_TRY(err, st) {
		Relation rel = table_open(InheritsRelationId, AccessShareLock);
		ScanKeyData key;
		SysScanDesc scan;
		HeapTuple tup;
		List *direct = NIL;
		ScanKeyInit(&key, Anum_pg_inherits_inhrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(relid));
		scan = systable_beginscan(rel, InheritsRelidSeqnoIndexId, true, NULL, 1, &key);
		while (HeapTupleIsValid(tup = systable_getnext(scan)))
			direct = lappend_oid(direct, ((Form_pg_inherits) GETSTRUCT(tup))->inhparent);
		systable_endscan(scan);
		table_close(rel, AccessShareLock);
		*out_n = list_length(direct);
		if (*out_n > 0) {
			Oid *arr = palloc(*out_n * sizeof(Oid));
			int i = 0;
			foreach_oid(p, direct) arr[i++] = p;
			*out_oids = arr;
		}
		list_free(direct);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_th_oid_list_make(const Oid *oids, int n, List **out_list, SiftErrBuf *err) {
	SiftStatus st;
	*out_list = NIL;
	SIFT_HOST_TRY(err, st) {
		for (int i = 0; i < n; i++)
			*out_list = lappend_oid(*out_list, oids[i]);
	}
	SIFT_HOST_CATCH();
	return st;
}
static SiftStatus
th_list_to_ptr_array(const List *list, void ***out_ptrs, int *out_n, SiftErrBuf *err) {
	SiftStatus st;
	*out_ptrs = NULL;
	*out_n = list_length(list);
	SIFT_HOST_TRY(err, st) {
		if (*out_n > 0) {
			void **arr = palloc(*out_n * sizeof(void *));
			int i = 0;
			foreach_ptr(void, p, list)
				arr[i++] = p;
			*out_ptrs = arr;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_th_list_to_trigs(const List *list, HearTrig ***out_ptrs, int *out_n, SiftErrBuf *err) {
	return th_list_to_ptr_array(list, (void ***) out_ptrs, out_n, err);
}
SiftStatus sift_r3_th_list_to_wants(const List *list, HearWant ***out_ptrs, int *out_n, SiftErrBuf *err) {
	return th_list_to_ptr_array(list, (void ***) out_ptrs, out_n, err);
}
SiftStatus sift_r3_th_list_append_ptr(List *list, void *p, bool unique, List **out_list, SiftErrBuf *err) {
	*out_list = list;
	CF_TRY(err, *out_list = unique ? list_append_unique_ptr(list, p) : lappend(list, p));
}
SiftStatus sift_r3_th_alloc_want(Oid relid, int events, HearWant **out_want, SiftErrBuf *err) {
	SiftStatus st;
	*out_want = NULL;
	SIFT_HOST_TRY(err, st) {
		HearWant *w = palloc(sizeof(HearWant));
		w->relid = relid;
		w->events = events;
		*out_want = w;
	}
	SIFT_HOST_CATCH();
	return st;
}
static Oid th_lookup_func(bool missing_ok) {
	Oid nsp = get_namespace_oid("sift", missing_ok);
	Oid fn = OidIsValid(nsp) ? GetSysCacheOid3(PROCNAMEARGSNSP, Anum_pg_proc_oid, CStringGetDatum(HEAR_FUNCTION), PointerGetDatum(buildoidvector(NULL, 0)), ObjectIdGetDatum(nsp)) : InvalidOid;
	SIFT_INVARIANT(OidIsValid(fn) || missing_ok, "sift: function sift.%s() does not exist", HEAR_FUNCTION);
	return fn;
}
static void th_read_trigger(Oid funcoid, Oid toid, List **trigs, bool row) {
	Relation trel = table_open(TriggerRelationId, AccessShareLock);
	ScanKeyData key;
	SysScanDesc scan;
	HeapTuple tp;
	ScanKeyInit(&key, Anum_pg_trigger_oid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(toid));
	scan = systable_beginscan(trel, TriggerOidIndexId, true, NULL, 1, &key);
	if (HeapTupleIsValid(tp = systable_getnext(scan))) {
		Form_pg_trigger tg = (Form_pg_trigger) GETSTRUCT(tp);
		if (tg->tgtype & (TRIGGER_TYPE_DELETE | TRIGGER_TYPE_UPDATE)) {
			HearTrig *h = palloc0(sizeof(HearTrig));
			bool shape = tg->tgfoid == funcoid && !tg->tgdeferrable && (tg->tgtype & (TRIGGER_TYPE_BEFORE | TRIGGER_TYPE_INSTEAD)) == 0 &&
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
SiftStatus sift_r3_th_find_trigs(Relation index, bool row, List **out_list, SiftErrBuf *err) {
	SiftStatus st;
	*out_list = NIL;
	SIFT_HOST_TRY(err, st) {
		Oid funcoid = th_lookup_func(true);
		if (OidIsValid(funcoid)) {
			Relation drel = table_open(DependRelationId, AccessShareLock);
			List *trigs = NIL;
			for (int pass = 0; pass < 2 && trigs == NIL; pass++) {
				ScanKeyData key[2];
				SysScanDesc scan;
				HeapTuple tup;
				ScanKeyInit(&key[0], pass == 0 ? Anum_pg_depend_classid : Anum_pg_depend_refclassid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
				ScanKeyInit(&key[1], pass == 0 ? Anum_pg_depend_objid : Anum_pg_depend_refobjid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationGetRelid(index)));
				scan = systable_beginscan(drel, pass == 0 ? DependDependerIndexId : DependReferenceIndexId, true, NULL, 2, key);
				while (HeapTupleIsValid(tup = systable_getnext(scan))) {
					Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);
					if (pass == 0 && d->refclassid == TriggerRelationId && d->deptype == DEPENDENCY_NORMAL && d->refobjsubid == 0)
						th_read_trigger(funcoid, d->refobjid, &trigs, row);
					else if (pass == 1 && d->classid == TriggerRelationId && d->deptype == DEPENDENCY_AUTO && d->refobjsubid == 0)
						th_read_trigger(funcoid, d->objid, &trigs, row);
				}
				systable_endscan(scan);
			}
			table_close(drel, AccessShareLock);
			*out_list = trigs;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
void sift_r3_th_list_free_deep(List *list) { list_free_deep(list); }
SiftStatus sift_r3_th_tracks_addresses(Relation index, bool *out, SiftErrBuf *err) {
	*out = false;
	CF_TRY(err, *out = sift_col_ops(index)->tracks_addresses);
}
SiftStatus sift_r3_th_track_ctid(Relation index, bool *out, SiftErrBuf *err) {
	*out = false;
	CF_TRY(err, *out = sift_col_track_ctid(index));
}
SiftStatus sift_r3_th_cond_lock_rel(Oid relid, LOCKMODE mode, bool *got_out, SiftErrBuf *err) {
	*got_out = false;
	CF_TRY(err, *got_out = ConditionalLockRelationOid(relid, mode));
}
void sift_r3_th_usleep(int64 usec) { pg_usleep(usec); }
SiftStatus sift_r3_th_table_open_nolock(Oid relid, Relation *out_rel, SiftErrBuf *err) {
	*out_rel = NULL;
	CF_TRY(err, *out_rel = table_open(relid, NoLock));
}
#define HEAR_NAME_MAX (NAMEDATALEN - 1 - (1 + 10))
SiftStatus sift_r3_th_create_trigger(Oid relid, Relation index, int events, SiftErrBuf *err) {
	CF_TRY(err,
		CreateTrigStmt *stmt = makeNode(CreateTrigStmt);
		TriggerTransition *tt = makeNode(TriggerTransition);
		Oid funcoid = th_lookup_func(false);
		bool row = sift_col_track_ctid(index);
		const char *prefix = events == HEAR_BOTH ? "sift_track_" : (events & HEAR_EVENT(1)) ? "sift_track_update_" : "sift_track_delete_";
		const char *iname = RelationGetRelationName(index);
		ObjectAddress trig, idx;
		tt->name = "old_rows";
		tt->isNew = false;
		tt->isTable = true;
		stmt->trigname = psprintf("%s%.*s", prefix, pg_mbcliplen(iname, strlen(iname), HEAR_NAME_MAX - (int) strlen(prefix)), iname);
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
	);
}
SiftStatus sift_r3_th_drop_trigger(Relation index, Oid trig_oid, SiftErrBuf *err) {
	CF_TRY(err,
		sift_undepend(RelationRelationId, RelationGetRelid(index), DEPENDENCY_NORMAL, TriggerRelationId, trig_oid);
		CommandCounterIncrement();
		sift_col_track_delete_trigger(trig_oid);
	);
}
SiftStatus sift_r3_th_cci(SiftErrBuf *err) {
	CF_TRY(err, CommandCounterIncrement());
}
SiftStatus sift_r3_th_lock_to_arm_heap(Relation heap, Oid relid, SiftErrBuf *err) {
	CF_TRY(err,
		if (!CheckRelationLockedByMe(heap, ShareRowExclusiveLock, true) && !ConditionalLockRelationOid(relid, ShareRowExclusiveLock)) {
			sift_col_drain_writers(relid, ShareRowExclusiveLock);
			LockRelationOid(relid, ShareRowExclusiveLock);
		}
	);
}
SiftStatus sift_r3_th_enable_trigger(Relation heap, Oid relid, const char *name, SiftErrBuf *err) {
	CF_TRY(err,
		Relation rel = relid == RelationGetRelid(heap) ? heap : table_open(relid, AccessShareLock);
		EnableDisableTrigger(rel, name, InvalidOid, TRIGGER_FIRES_ALWAYS, false, false, ShareRowExclusiveLock);
		if (rel != heap)
			table_close(rel, NoLock);
	);
}
SiftStatus sift_r3_th_may_make_heap_check(Relation heap, Relation index, bool concurrent, bool *ok_out, SiftErrBuf *err) {
	SiftStatus st;
	*ok_out = false;
	SIFT_HOST_TRY(err, st) {
		if (concurrent || index->rd_createSubid != InvalidSubTransactionId || CheckRelationLockedByMe(heap, ShareRowExclusiveLock, true))
			*ok_out = true;
		else {
			LOCKTAG tag;
			int holders = 0;
			SET_LOCKTAG_RELATION(tag, MyDatabaseId, RelationGetRelid(heap));
			(void) GetLockConflicts(&tag, ShareRowExclusiveLock, &holders);
			*ok_out = holders == 0;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_th_get_rel_name(Oid relid, char **out, SiftErrBuf *err) {
	*out = NULL;
	CF_TRY(err, *out = get_rel_name(relid));
}
static void r3_hear_swap_xact_cb(XactEvent event, void *arg) { CF_CALL(NULL, sift_rs_col_hear_swap_xact(event == XACT_EVENT_PRE_COMMIT, event == XACT_EVENT_ABORT, TransactionIdIsValid(GetTopTransactionIdIfAny()), &_sift_eb)); }
void sift_r3_th_register_swap_xact(void) { RegisterXactCallback(r3_hear_swap_xact_cb, NULL); }
void sift_r3_th_unregister_swap_xact(void) { UnregisterXactCallback(r3_hear_swap_xact_cb, NULL); }
static void move_trigger_dep(Oid from, Oid to, Oid trigger) {
	ObjectAddress idx, trg;
	sift_undepend(RelationRelationId, from, DEPENDENCY_NORMAL, TriggerRelationId, trigger);
	sift_undepend(TriggerRelationId, trigger, DEPENDENCY_AUTO, RelationRelationId, from);
	ObjectAddressSet(idx, RelationRelationId, to);
	ObjectAddressSet(trg, TriggerRelationId, trigger);
	sift_depend(&idx, &trg, DEPENDENCY_NORMAL);
}
SiftStatus sift_r3_th_swap_pre_commit_one(Oid origin, Oid copy_oid, const Oid *triggers, int ntriggers, bool *done_out, SiftErrBuf *err) {
	SiftStatus st;
	*done_out = false;
	SIFT_HOST_TRY(err, st) {
		if (get_index_isvalid(copy_oid)) {
			if (!get_index_isvalid(origin)) {
				Relation copy = index_open(copy_oid, NoLock);
				List *swapped = sift_col_hear_find(copy, false);
				foreach_ptr(HearTrig, t, swapped) move_trigger_dep(copy_oid, origin, t->oid);
				list_free_deep(swapped);
				for (int i = 0; i < ntriggers; i++)
					move_trigger_dep(origin, copy_oid, triggers[i]);
				index_close(copy, NoLock);
			}
			*done_out = true;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_th_track_function(bool missing_ok, Oid *out, SiftErrBuf *err) {
	*out = InvalidOid;
	CF_TRY(err, *out = th_lookup_func(missing_ok));
}
SiftStatus sift_r3_th_subscribed(Oid relid, bool *out, SiftErrBuf *err) {
	SiftStatus st;
	*out = false;
	SIFT_HOST_TRY(err, st) {
		Relation	volatile rel = NULL;
		SysScanDesc volatile scan = NULL;
		ScanKeyData key;
		PG_TRY();
		{
			rel = table_open(SubscriptionRelRelationId, AccessShareLock);
			ScanKeyInit(&key, Anum_pg_subscription_rel_srrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(relid));
			scan = systable_beginscan(rel, InvalidOid, false, NULL, 1, &key);
			*out = HeapTupleIsValid(systable_getnext(scan));
		}
		PG_FINALLY();
		{
			if (scan != NULL)
				systable_endscan(scan);
			if (rel != NULL)
				table_close(rel, AccessShareLock);
		}
		PG_END_TRY();
	}
	SIFT_HOST_CATCH();
	return st;
}
bool sift_r3_th_is_binary_upgrade(void) { return IsBinaryUpgrade; }
SiftStatus sift_r3_th_depend_index(Oid trigger, bool legacy, Oid *out, SiftErrBuf *err) {
	SiftStatus st;
	*out = InvalidOid;
	SIFT_HOST_TRY(err, st) {
		SiftDependScan scan;
		SiftDependEdge e;
		sift_depend_scan_begin(&scan, TriggerRelationId, trigger, !legacy);
		while (!OidIsValid(*out) && sift_depend_scan_next(&scan, &e)) {
			if (!legacy ? (e.deptype == DEPENDENCY_NORMAL && e.subid == 0) : (e.deptype == DEPENDENCY_AUTO && e.rel_subid == 0))
				if (get_rel_relkind(e.rel) == RELKIND_INDEX)
					*out = e.rel;
		}
		sift_depend_scan_end(&scan);
	}
	SIFT_HOST_CATCH();
	return st;
}
static void r3_clear_ric_cb(void *arg) { sift_rs_col_ric_clear(); }
SiftStatus sift_r3_th_ric_find_origin(Oid copy, Oid am, const Oid *seen, int nseen, Oid *origin_out, bool register_cleanup, SiftErrBuf *err) {
	SiftStatus st;
	*origin_out = InvalidOid;
	SIFT_HOST_TRY(err, st) {
		if (ActivePortal != NULL && ActivePortal->commandTag == CMDTAG_REINDEX) {
			CommandCounterIncrement();
			if (get_rel_relam(copy) == am && get_rel_relkind(copy) == RELKIND_INDEX) {
				HeapTuple tuple = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(copy));
				Form_pg_index form;
				Oid heap;
				SIFT_INVARIANT(HeapTupleIsValid(tuple), "created index has no pg_index row");
				form = (Form_pg_index) GETSTRUCT(tuple);
				heap = form->indisready ? InvalidOid : form->indrelid;
				ReleaseSysCache(tuple);
				if (OidIsValid(heap)) {
					Relation indexes = table_open(IndexRelationId, AccessShareLock);
					ScanKeyData key;
					SysScanDesc scan;
					Oid origin = InvalidOid;
					ScanKeyInit(&key, Anum_pg_index_indrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(heap));
					scan = systable_beginscan(indexes, IndexIndrelidIndexId, true, NULL, 1, &key);
					while (HeapTupleIsValid(tuple = systable_getnext(scan))) {
						Oid oid = ((Form_pg_index) GETSTRUCT(tuple))->indexrelid;
						bool dup = false;
						if (oid == copy || !CheckRelationOidLockedByMe(oid, RowExclusiveLock, false) || get_rel_relam(oid) != am)
							continue;
						for (int i = 0; i < nseen; i++)
							dup |= seen[i] == oid;
						if (dup)
							continue;
						SIFT_INVARIANT(!OidIsValid(origin), "concurrent reindex copy has multiple sources");
						origin = oid;
					}
					systable_endscan(scan);
					table_close(indexes, AccessShareLock);
					SIFT_INVARIANT(OidIsValid(origin), "concurrent reindex copy has no source");
					if (register_cleanup) {
						MemoryContextCallback *cb = MemoryContextAlloc(ActivePortal->portalContext, sizeof(*cb));
						*cb = (MemoryContextCallback) {.func = r3_clear_ric_cb};
						MemoryContextRegisterResetCallback(ActivePortal->portalContext, cb);
					}
					*origin_out = origin;
				}
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_th_repack_origin_oid(Relation index, Oid *out, SiftErrBuf *err) {
	*out = InvalidOid;
	CF_TRY(err, *out = sift_col_repack_index_oid(RelationGetRelationName(index)));
}
static bool th_copies(Relation heap, Relation index, Relation orig) {
	Form_pg_index a = index->rd_index, b = orig->rd_index;
	return orig->rd_rel->relkind == RELKIND_INDEX && orig->rd_rel->relam == index->rd_rel->relam && b->indrelid == RelationGetRelid(heap) &&
		b->indnatts == a->indnatts && b->indnkeyatts == a->indnkeyatts && b->indisunique == a->indisunique &&
		memcmp(b->indkey.values, a->indkey.values, a->indnatts * sizeof(int16)) == 0 &&
		memcmp(orig->rd_opfamily, index->rd_opfamily, a->indnkeyatts * sizeof(Oid)) == 0 &&
		memcmp(orig->rd_indcollation, index->rd_indcollation, a->indnkeyatts * sizeof(Oid)) == 0 &&
		equal(RelationGetIndexExpressions(orig), RelationGetIndexExpressions(index)) &&
		equal(RelationGetIndexPredicate(orig), RelationGetIndexPredicate(index));
}
SiftStatus sift_r3_th_open_copy_origin(Relation heap, Relation index, Oid origin, Relation *orig_out, SiftErrBuf *err) {
	SiftStatus st;
	*orig_out = NULL;
	SIFT_HOST_TRY(err, st) {
		if (OidIsValid(origin) && origin != RelationGetRelid(index)) {
			Relation orig = try_relation_open(origin, AccessShareLock);
			if (orig != NULL) {
				if (th_copies(heap, index, orig))
					*orig_out = orig;
				else
					relation_close(orig, AccessShareLock);
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
void sift_r3_th_close_rel_share(Relation rel) { relation_close(rel, AccessShareLock); }
SiftStatus sift_r3_th_out_of_service(Relation rel, bool *out, SiftErrBuf *err) {
	*out = false;
	CF_TRY(err, *out = sift_index_quarantined(rel) || sift_meta_peek_format(rel).status != SIFT_FMT_KNOWN);
}
SiftStatus sift_r3_th_lock_not_avail(const char *msg, const char *detail, const char *hint, SiftErrBuf *err) {
	CF_TRY(err, ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE), errmsg("%s", msg), errdetail("%s", detail), errhint("%s", hint))));
}
List *sift_col_hear_tables(Oid heapoid, bool row) { CF_RET(NULL, List *, NIL, sift_rs_col_hear_tables(heapoid, row,&_cf_o, &_sift_eb)); }
List *sift_col_hear_find(Relation index, bool row) { CF_RET(index, List *, NIL, sift_rs_col_hear_find(index, row,&_cf_o, &_sift_eb)); }
uint32 sift_col_hear_witness(List *trigs, int event) {
	CF_RET(NULL, uint32, 0, sift_rs_col_hear_witness(trigs, event,&_cf_o, &_sift_eb));
}
bool sift_col_hear_all_ok(List *trigs, int event, uint32 *witness) {
	CF_RET(NULL, bool, false, sift_rs_col_hear_all_ok(trigs, event, witness,&_cf_o, &_sift_eb));
}
void sift_col_hear_read(Oid heapoid, Relation index, List *trigs, Hear h[2]) { SIFT_RS_CALL(index, sift_rs_col_hear_read(heapoid, index, trigs, h, &_sift_eb)); }
bool sift_col_hear_lock_briefly(Oid relid, LOCKMODE mode) {
	CF_RET(NULL, bool, false, sift_rs_col_hear_lock_briefly(relid, mode,&_cf_o, &_sift_eb));
}
Relation sift_col_open_heap_briefly(Relation index, LOCKMODE mode, const char *what) {
	CF_RET(index, Relation, NULL, sift_rs_col_open_heap_briefly(index, mode, what,&_cf_o, &_sift_eb));
}
void sift_col_hear_create(Relation heap, Relation index) { SIFT_RS_CALL(index, sift_rs_col_hear_create(heap, index, &_sift_eb)); }
void sift_col_hear_drop_all(Relation index) { SIFT_RS_CALL(index, sift_rs_col_hear_drop_all(index, &_sift_eb)); }
HearPlan sift_col_hear_plan(Relation heap, Relation index, List *trigs) {
	CF_RET(index, HearPlan, {0}, sift_rs_col_hear_plan(heap, index, trigs,&_cf_o, &_sift_eb));
}
bool sift_col_hear_apply(Relation heap, Relation index, const HearPlan *plan) {
	CF_RET(index, bool, false, sift_rs_col_hear_apply(heap, index, plan,&_cf_o, &_sift_eb));
}
bool sift_col_hear_may_make(Relation heap, Relation index, bool concurrent) {
	CF_RET(index, bool, false, sift_rs_col_hear_may_make(heap, index, concurrent,&_cf_o, &_sift_eb));
}
void sift_col_hear_remove(Relation index) { SIFT_RS_CALL(index, sift_rs_col_hear_remove(index, &_sift_eb)); }
void sift_col_hear_defer_swap(Oid origin, Relation copy) { SIFT_RS_CALL(copy, sift_rs_col_hear_defer_swap(origin, copy, &_sift_eb)); }
Oid sift_col_track_function(bool missing_ok) {
	CF_RET(NULL, Oid, InvalidOid, sift_rs_col_track_function(missing_ok,&_cf_o, &_sift_eb));
}
const char *sift_col_track_deaf(Relation heap) { CF_RET(heap, const char *, NULL, sift_rs_col_track_deaf(heap,&_cf_o, &_sift_eb)); }
Oid sift_col_track_legacy_trigger_index(Oid trigger) {
	CF_RET(NULL, Oid, InvalidOid, sift_rs_col_track_legacy_trigger_index(trigger,&_cf_o, &_sift_eb));
}
Oid sift_col_track_trigger_index(Oid trigger) {
	CF_RET(NULL, Oid, InvalidOid, sift_rs_col_track_trigger_index(trigger,&_cf_o, &_sift_eb));
}
void sift_col_ric_record(Oid copy, Oid am) { SIFT_RS_CALL(NULL, sift_rs_col_ric_record(copy, am, &_sift_eb)); }
bool sift_col_swap_origin_evidence(Relation heap, Relation index, bool row, SiftSwapOrigin *out) {
	CF_RET(index, bool, false, sift_rs_col_swap_origin_evidence(heap, index, row, out,&_cf_o, &_sift_eb));
}
bool sift_col_track_awaits_update(void) { CF_RET(NULL, bool, false, sift_rs_col_track_awaits_update(&_cf_o, &_sift_eb)); }
Oid sift_col_swap_origin(Relation heap, Relation index, bool triggered) {
	CF_RET(index, Oid, InvalidOid, sift_rs_col_swap_origin(heap, index, triggered,&_cf_o, &_sift_eb));
}

/*
 * src/host_pg/f1_pg_hooks_b.c - PostgreSQL Format 1 relcache, tomblog, and vacuum hooks.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/cachebudget.h"
#include "core/bounds.h"
#include "catalog/indexing.h"
#include "catalog/partition.h"
#include "catalog/pg_trigger.h"
#include "nodes/parsenodes.h"
#include "parser/parsetree.h"
#include "storage/lwlock.h"
#include "storage/procarray.h"
#include "tcop/pquery.h"
#include "utils/relcache.h"
#include "agg/stats.h"
#include "bm25/am.h"
#include "col/am/int.h"
#include "col/f1/build.h"
#include "col/f1/maint/int.h"
#include "core/maint/vacuum.h"
#ifdef SIFT_TESTING
bool		sift_test_col_rel_inval = false;
bool		sift_test_col_net = true;
#endif
void sift_col_make_row(SiftColRel *r, ItemPointer tid, const Datum *values, const bool *isnull, SiftColRow *row, MemoryContext mcxt) {
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	const SiftColSchema *schema = r->schema;
	const int *first = r->first, *nleaves = r->nleaves;
	const bool *json = r->json, *name = r->name, *attbyval = r->attbyval;
	const int16 *attlen = r->attlen;
	SiftColShredAdapter *shred = r->shred;
	int natts = r->natts, derived_first = r->derived_first, ncols = schema->ncols;
	row->tid = *tid;
	row->ncols = ncols;
	row->val = palloc0(ncols * sizeof(SiftColValue));
	row->elem = palloc0(ncols * sizeof(SiftColValue *));
	for (int a = 1; a <= natts; a++) {
		const SiftColDef *def = &schema->cols[first[a]];
		if (json[a])
			continue;
		if (isnull[a - 1]) {
			for (int k = 0; k < nleaves[a]; k++)
				row->val[def->id + k].isnull = true;
		} else
			sift_col_datum_values_att(def, attlen[a], attbyval[a], values[a - 1], name[a], &row->val[def->id]);
	}
	if (shred)
		sift_col_shred_row_rc(shred, values, isnull, row, first, mcxt, NULL);
	for (int k = derived_first; k < ncols; k++)
		row->val[k].isnull = true;
	MemoryContextSwitchTo(old);
}
static void r3_batch_xact_cb(XactEvent event, void *arg) {
	(void) arg;
	SIFT_RS_CALL(NULL, (sift_rs_col_batch_xact((int) event, &_sift_eb)));
}
static void r3_batch_subxact_cb(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg) {
	(void) mySubid;
	(void) parentSubid;
	(void) arg;
	SIFT_RS_CALL(NULL, (sift_rs_col_batch_subxact((int) event, &_sift_eb)));
}
static void r3_flush_index(void *arg) { if (sift_cwbuf_flush(arg)) sift_col_maint_after_seal(arg); }
SiftStatus sift_r3_am_register_batch_hooks(SiftErrBuf *eb) {
	CF_TRY(eb,
		sift_xact_callback(r3_batch_xact_cb, NULL);
		sift_subxact_callback(r3_batch_subxact_cb, NULL);
	);
}
SiftStatus sift_r3_am_flush_wbuf_all(SiftErrBuf *eb) {
	CF_TRY(eb,
		Oid oid;
		while (sift_cwbuf_pending(&oid)) {
			Relation index = relation_open(oid, RowExclusiveLock);
			if (!sift_quarantine_run(index, SIFT_SKIP_WRITE, r3_flush_index, index))
				sift_cwbuf_discard(oid);
			relation_close(index, NoLock);
		}
	);
}
SiftStatus sift_r3_am_cur_cid(uint32 *out_cid, SiftErrBuf *eb) {
	CF_TRY(eb, *out_cid = GetCurrentCommandId(true));
}
static void r3_stmt_done_cb(void *arg) { sift_rs_col_stmt_done(*(uint64 *) arg); }
SiftStatus sift_r3_am_register_stmt_cb(void *estate_p, uint64 id, SiftErrBuf *eb) {
	CF_TRY(eb,
		EState *estate = (EState *) estate_p;
		MemoryContextCallback *cb = MemoryContextAlloc(estate->es_query_cxt, sizeof(MemoryContextCallback));
		uint64 *idp = MemoryContextAlloc(estate->es_query_cxt, sizeof(uint64));
		*idp = id;
		cb->func = r3_stmt_done_cb;
		cb->arg = idp;
		MemoryContextRegisterResetCallback(estate->es_query_cxt, cb);
	);
}
SiftStatus sift_r3_am_is_partition_ancestor(Oid heapoid, const Oid *roots, int nroots, bool *out_yes, SiftErrBuf *eb) {
	CF_TRY(eb,
		List *above = lcons_oid(heapoid, get_partition_ancestors(heapoid));
		*out_yes = false;
		for (int i = 0; i < nroots; i++)
			if (list_member_oid(above, roots[i])) {
				*out_yes = true;
				break;
			}
	);
}
SiftStatus sift_r3_am_aminsert_exec(void *index_p, Datum *values, bool *isnull, void *heap_tid_p, void *heap_p, bool batch_seen, int batch_stmts, int batch_updates, bool batch_blind, bool batch_blind_copy, bool *out_did, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p, heap = (Relation) heap_p;
		ItemPointer heap_tid = (ItemPointer) heap_tid_p;
		*out_did = false;
		if (sift_index_known_out(index)) {
			sift_quarantine_stopped(index, SIFT_SKIP_WRITE);
		} else {
			SiftColRel *r = sift_col_rel(index); /* check-memory: allow no lock or catalog read before last use */
			if (r->out) {
				sift_quarantine_stopped(index, SIFT_SKIP_WRITE);
			} else {
				SiftCWbufHint hint = r->f1->hint;
				MemoryContext rowcxt = sift_col_rel_rowcxt(r);
				SiftColRow row;
				bool crossed;
				bool supersede = r->rowkey && batch_updates > 0;
				bool speculative = batch_stmts > 0 || (batch_blind && !batch_blind_copy && heap->rd_rel->relam == HEAP_TABLE_AM_OID && sift_col_is_speculative(heap, heap_tid));
				TransactionId xmin = r->track && !speculative ? GetCurrentTransactionId() : InvalidTransactionId;
				bool ref = sift_col_wbuf_ref && TransactionIdIsValid(xmin) && index->rd_index->indisvalid && heap->rd_rel->relam == HEAP_TABLE_AM_OID;
				sift_col_make_row(r, heap_tid, values, isnull, &row, rowcxt);
				sift_col_batch_hook();
				if (!(batch_seen && !speculative && sift_cwbuf_pend(index, &hint, r->schema, &row, xmin, ref, &crossed)))
					crossed = sift_cwbuf_append(index, &hint, r->schema, &row, xmin, ref);
				*out_did = true;
				MemoryContextReset(rowcxt);
				sift_col_rel(index)->f1->hint = hint;
				if (crossed)
					sift_col_maint_after_seal(index);
				if (sift_cwbuf_arena_gc_wanted())
					sift_cwbuf_arena_gc();
				if (supersede)
					sift_col_supersede(index, heap, values, isnull, heap_tid, batch_stmts > 0);
				else if (sift_col_rel(index)->track && !sift_col_rel(index)->rowkey && !sift_col_journal_validating && sift_conn_journal_on(index))
					sift_conn_added_row(index, heap, values, isnull);
				sift_col_maint_tick(RelationGetRelid(index), 0);
			}
		}
	);
}
static bool r3_plan_updates(Plan *plan) {
	if (plan == NULL || !IsA(plan, ModifyTable))
		return false;
	return ((ModifyTable *) plan)->operation == CMD_UPDATE || ((ModifyTable *) plan)->operation == CMD_MERGE || ((ModifyTable *) plan)->onConflictAction == ONCONFLICT_UPDATE;
}
static Oid r3_conflict_root(Plan *plan, PlannedStmt *ps) {
	ModifyTable *mt = (plan != NULL && IsA(plan, ModifyTable)) ? (ModifyTable *) plan : NULL;
	return mt != NULL && mt->operation == CMD_INSERT && mt->onConflictAction == ONCONFLICT_UPDATE ? rt_fetch(mt->nominalRelation, ps->rtable)->relid : InvalidOid;
}
static void r3_stmt_note_pg(QueryDesc *qd, bool late) {
	PlannedStmt *ps = qd->plannedstmt;
	bool spec = IsA(ps->planTree, ModifyTable) && ((ModifyTable *) ps->planTree)->onConflictAction != ONCONFLICT_NONE;
	bool upd = r3_plan_updates(ps->planTree);
	bool wrt = ps->commandType != CMD_SELECT || ps->hasModifyingCTE;
	bool end = upd || ps->commandType == CMD_DELETE || ps->hasModifyingCTE;
	foreach_ptr (Plan, sub, ps->subplans) {
		spec |= sub != NULL && IsA(sub, ModifyTable) && ((ModifyTable *) sub)->onConflictAction != ONCONFLICT_NONE;
		upd |= r3_plan_updates(sub);
	}
	if (late)
		spec = upd = false;
	if (!(spec || upd || wrt || end))
		return;
	int nrels = end ? sift_result_rel_count(ps) : 0, maxroots = end ? 1 + list_length(ps->subplans) : 0, nroots = 0;
	Oid *rels = nrels > 0 ? palloc(nrels * sizeof(Oid)) : NULL;
	Oid *roots = maxroots > 0 ? palloc(maxroots * sizeof(Oid)) : NULL;
	if (end) {
		int n = 0;
		sift_result_rel_collect(ps, rels, n);
		Oid r = r3_conflict_root(ps->planTree, ps);
		if (OidIsValid(r))
			roots[nroots++] = r;
		foreach_ptr(Plan, sub, ps->subplans) if (OidIsValid(r = r3_conflict_root(sub, ps))) roots[nroots++] = r;
	}
	SIFT_RS_CALL(NULL, (sift_rs_col_stmt_note(qd->estate, spec, upd, wrt, end, rels, nrels, roots, nroots, &_sift_eb)));
	if (rels)
		pfree(rels);
	if (roots)
		pfree(roots);
}
static bool r3_has_bsi_trigger(Oid relid) {
	Relation tr = table_open(TriggerRelationId, AccessShareLock);
	ScanKeyData key;
	SysScanDesc scan;
	HeapTuple tup;
	bool found = false;
	ScanKeyInit(&key, Anum_pg_trigger_tgrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(relid));
	scan = systable_beginscan(tr, TriggerRelidNameIndexId, true, NULL, 1, &key);
	while (!found && HeapTupleIsValid(tup = systable_getnext(scan))) {
		int16 t = ((Form_pg_trigger) GETSTRUCT(tup))->tgtype;
		found = TRIGGER_FOR_BEFORE(t) && !TRIGGER_FOR_ROW(t) && TRIGGER_FOR_INSERT(t);
	}
	systable_endscan(scan);
	table_close(tr, AccessShareLock);
	return found;
}
static bool r3_load_in_copy(void) {
	PlannedStmt *ps;
	CopyStmt *cs;
	Oid relid;
	if (ActivePortal == NULL || list_length(ActivePortal->stmts) != 1 || (error_context_stack != NULL && error_context_stack->previous != NULL))
		return false;
	ps = linitial_node(PlannedStmt, ActivePortal->stmts);
	if (ps->utilityStmt == NULL || !IsA(ps->utilityStmt, CopyStmt) || !(cs = (CopyStmt *) ps->utilityStmt)->is_from)
		return false;
	relid = RangeVarGetRelid(cs->relation, NoLock, true);
	return OidIsValid(relid) && !r3_has_bsi_trigger(relid);
}
static void r3_rc_inval_cb(Datum arg, int cacheid, uint32 hashvalue) {
	(void) arg;
	(void) cacheid;
	(void) hashvalue;
	sift_rs_rc_leaf_inval();
}
static uint64 r3_rc_oldest_cb(void *ctx pg_attribute_unused()) { return sift_rs_rc_leaf_oldest(); }
static bool r3_rc_evict_one_cb(void *ctx pg_attribute_unused()) { return sift_rs_rc_leaf_evict_one(); }
static void r3_rc_evict_all_cb(void *ctx pg_attribute_unused()) { sift_rs_rc_leaf_evict_all(); }
static const SiftCacheKind r3_leaf_kind = {"col_leaf_cache", r3_rc_oldest_cb, r3_rc_evict_one_cb, r3_rc_evict_all_cb};
static SiftColZones *r3_zones_new(const SiftColIndexMeta *d, MemoryContext cx) {
	SiftColZones *zs = MemoryContextAllocZero(cx, sizeof(SiftColZones));
	zs->ncols = d->ncols;
	zs->stride = 1;
	zs->lo = MemoryContextAllocZero(cx, 2 * d->ncols * sizeof(int64 *));
	zs->hi = zs->lo + d->ncols;
	for (int c = 0; c < d->ncols; c++)
		if (d->cols[c].store == SIFT_COLS_INT && d->cols[c].kind != SIFT_COLK_GROUP) {
			zs->lo[c] = MemoryContextAlloc(cx, SIFT_COL_ZONE_SAMPLE * sizeof(int64));
			zs->hi[c] = MemoryContextAlloc(cx, SIFT_COL_ZONE_SAMPLE * sizeof(int64));
		}
	return zs;
}
SiftStatus sift_r3_rc_register_cache(SiftErrBuf *eb) {
	CF_TRY(eb,
		sift_syscache_register(RELOID, r3_rc_inval_cb, (Datum) 0);
		sift_cache_register(&r3_leaf_kind);
	);
}
bool sift_r3_rc_rel_exists(Oid oid) { return SearchSysCacheExists1(RELOID, ObjectIdGetDatum(oid)); }
void sift_r3_rc_phase_evict_all(void) { sift_phase_visit(sift_resource_id(core_cache_eviction, leaf_evict_all_visits, count)); }
void sift_r3_rc_stat_add(int w) { sift_stat_add(w == 0 ? SIFT_STAT_LEAF_BUILT : w == 1 ? SIFT_STAT_LEAF_CHECKED : SIFT_STAT_LEAF_DIR_READ, 1); }
SiftStatus sift_r3_rc_index_info(void *index_p, Oid *out_oid, uint32 *out_rn, int *out_nc, uint32 *out_ph, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		*out_oid = RelationGetRelid(index);
		*out_rn = index->rd_locator.relNumber;
		*out_nc = sift_col_index_defs(index)->ncols;
		*out_ph = sift_col_pagg_hash(index);
	);
}
uint32 sift_r3_rc_snap_version(const void *snap) { return ((const SiftDirSnapshot *) snap)->version; }
SiftStatus sift_r3_rc_dir_version(void *index, uint32 *out_ver, SiftErrBuf *eb) {
	CF_TRY(eb, *out_ver = sift_dir_version((Relation) index));
}
SiftStatus sift_r3_rc_dir_read_pair(void *index_p, const void *snap_p, void **out_own, void **out_sdir, uint32 *out_dv, const SiftSegEntry **s0, int *n0, const SiftSegEntry **s1, int *n1, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		const SiftDirSnapshot *dir = (const SiftDirSnapshot *) snap_p;
		SiftDirSnapshot *own = NULL, *sdir = NULL;
		if (dir == NULL) {
			sift_col_dir_read_families(index, &own, &sdir);
			dir = own;
		} else
			sdir = sift_col_dir_read_segs(index, true);
		*out_own = own;
		*out_sdir = sdir;
		*out_dv = dir->version;
		*s0 = dir->segs;
		*n0 = dir->nsegs;
		*s1 = sdir->segs;
		*n1 = sdir->nsegs;
	);
}
SiftStatus sift_r3_rc_dir_read_one(void *index, bool scope, void **out_snap, const SiftSegEntry **out_segs, int *out_n, SiftErrBuf *eb) {
	CF_TRY(eb,
		SiftDirSnapshot *d = sift_col_dir_read((Relation) index, scope);
		*out_snap = d;
		*out_segs = d->segs;
		*out_n = d->nsegs;
	);
}
SiftStatus sift_r3_rc_create_entry_cx(void *index_p, int ncols, bool has_scope, void **out_cx, SiftColLeafStats **st0, void **z0, SiftColLeafStats **st1, void **z1, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		const SiftColIndexMeta *d = sift_col_index_defs(index);
		MemoryContext cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache leaf statistics");
		*out_cx = cx;
		*st0 = MemoryContextAllocZero(cx, ncols * sizeof(SiftColLeafStats));
		*z0 = r3_zones_new(d, cx);
		if (has_scope) {
			*st1 = MemoryContextAllocZero(cx, ncols * sizeof(SiftColLeafStats));
			*z1 = r3_zones_new(d, cx);
		} else {
			*st1 = NULL;
			*z1 = NULL;
		}
	);
}
SiftStatus sift_r3_rc_adopt_entry(void *cx, int ncols, SiftErrBuf *eb) {
	CF_TRY(eb,
		sift_cache_room((Size) 2 * ncols * (sizeof(SiftColLeafStats) + SIFT_COL_ZONE_SAMPLE * 2 * sizeof(int64)));
		sift_cache_adopt((MemoryContext) cx);
	);
}
SiftStatus sift_r3_rc_fold_begin(void *index_p, void **out_cx, bool *out_stale, int *out_nc, const SiftColSchema **out_sc, const SiftCPaggSpec **out_spec, int *out_lim, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift_col leaf statistics", ALLOCSET_SMALL_SIZES);
		const SiftColRel *rel = sift_col_rel_private(index, cx);
		*out_cx = cx;
		*out_stale = rel->stale;
		*out_nc = rel->schema->ncols;
		*out_sc = rel->schema;
		*out_spec = &rel->f1->pagg;
		*out_lim = (int) sift_limit(pre_census_units, 16);
	);
}
void sift_r3_rc_fold_init_leaf(SiftColLeafStats *st, void *zs_p, int ncols) {
	SiftColZones *zs = (SiftColZones *) zs_p;
	for (int c = 0; c < ncols; c++)
		sift_col_leaf_stats_init(&st[c]);
	zs->n = 0;
	zs->units = 0;
	zs->stride = 1;
}
SiftStatus sift_r3_rc_fold_finish_leaf(const SiftColSchema *sc, const SiftSegEntry *segs, int nsegs, SiftColLeafStats *st, void *zs_p, SiftErrBuf *eb) {
	CF_TRY(eb,
		SiftColZones *zs = (SiftColZones *) zs_p;
		double total = 0, rootless = 0;
		for (int i = 0; i < nsegs; i++)
			if (segs[i].kind != SIFT_SEG_TOMB) {
				total += segs[i].ndocs;
				if (!(segs[i].flags & SIFT_SEG_ROOTS))
					rootless += segs[i].ndocs;
			}
		for (int c = 0; c < sc->ncols; c++)
			st[c].rootless = sift_col_def_has_kinds(&sc->cols[c]) && total > 0 ? rootless / total : 0;
		for (int i = 0; i < nsegs; i++)
			if (segs[i].kind != SIFT_SEG_IMMUTABLE && segs[i].kind != SIFT_SEG_TOMB && segs[i].format < SIFT_COL_FORMAT_KINDS)
				for (int c = 0; c < sc->ncols; c++)
					st[c].nokinds |= sift_col_def_has_kinds(&sc->cols[c]);
		for (int c = 0; c < zs->ncols; c++)
			if (zs->lo[c] != NULL) {
				zs->lo[c] = repalloc(zs->lo[c], Max(zs->n, 1) * sizeof(int64));
				zs->hi[c] = repalloc(zs->hi[c], Max(zs->n, 1) * sizeof(int64));
			}
	);
}
void sift_r3_rc_fold_pre_add(const SiftCPaggSpec *spec, const SiftCPaggCensus *census, uint32 nsb, bool is_scope, uint32 rg, uint32 gu, uint32 sg, uint32 su, void *pre_p) {
	SiftColPreStats *pre = (SiftColPreStats *) pre_p;
	double w = census->units > 0 ? (double) nsb / census->units : 0.0;
	pre->units += census->units * w;
	for (int k = 0; k < spec->ndims; k++) {
		pre->dim[spec->dim[k].leaf] += census->dim[k] * w;
		pre->mm[spec->dim[k].leaf] += census->mm[k] * w;
	}
	for (int k = 0; k < spec->nrollups; k++) {
		if (spec->rollup[k].list >= 0)
			pre->roll[spec->rollup[k].list] += census->roll[k] * w;
		else
			pre->rows += census->roll[k] * w;
	}
	if (is_scope) {
		pre->rgroups += rg;
		pre->gunits += gu;
		pre->rows += gu;
		pre->sgroups += sg;
		pre->sunits += su;
	}
}
size_t sift_r3_rc_pre_size(void) { return sizeof(SiftColPreStats); }
SiftStatus sift_r3_rc_index_meta_read(void *index_p, void **out_meta, void **out_snap, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		SiftColIndexMeta *m = palloc(sizeof(SiftColIndexMeta));
		*m = *sift_col_index_defs(index);
		m->cols = sift_col_rel_private(index, CurrentMemoryContext)->meta.cols;
		SiftDirSnapshot *snap = sift_col_dir_read(index, false);
		for (int i = 0; i < snap->nsegs; i++) {
			const SiftSegEntry *e = &snap->segs[i];
			if (e->kind == SIFT_SEG_IMMUTABLE && !(e->flags & SIFT_SEG_SCOPE)) {
				m->stats.nrows += e->ndocs;
				m->stats.bytes += e->bytes;
				m->stats.nsegments++;
				if (sift_cseg_keyed(e))
					m->stats.keyed_frac += e->ndocs;
			} else if (e->kind != SIFT_SEG_TOMB) {
				m->stats.nwbuf++;
				if (sift_seg_is_wbuf(e) && e->reserved != 0) {
					uint64 rows, pages;
					sift_cwbuf_summary(index, e, &rows, &pages);
					m->stats.wbuf_ovf_rows += rows;
				}
			}
		}
		if (m->stats.nrows > 0)
			m->stats.keyed_frac /= m->stats.nrows;
		m->stats.nunits = sift_cseg_dir_units(snap);
		m->stats.wbuf_ovf = sift_cwbuf_overflow(snap);
		m->stats.wbuf_jnull = sift_cwbuf_jnull(snap);
		Relation heap = table_open(m->heapoid, AccessShareLock);
		BlockNumber relpages = RelationGetNumberOfBlocks(heap), visible, clean;
		m->stats.heap_pages = relpages;
		sift_vis_count(heap, relpages, &visible, &clean);
		m->stats.allvisible_frac = relpages > 0 ? (double) visible / relpages : 0;
		m->stats.clean_frac = relpages > 0 ? (double) clean / ((relpages + SIFT_SB_PAGES - 1) / SIFT_SB_PAGES) : 0;
		table_close(heap, AccessShareLock);
		*out_meta = m;
		*out_snap = snap;
	);
}
SiftStatus sift_r3_rc_leaf_fold_check(void *index_p, int *inc_out, int *full_out, bool *same_out, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		const SiftColLeafStats *ls;
		const SiftColZones *zs;
		SiftDirSnapshot *dir = sift_col_dir_read(index, false);
		int n = 0;
		for (int i = 0; i < dir->nsegs; i++)
			if (dir->segs[i].kind == SIFT_SEG_IMMUTABLE)
				n++;
		sift_dir_free(dir);
		sift_col_leaf_stats_zones(index, false, &ls, &zs);
		(void) sift_col_pre_stats(index, false);
		if (inc_out)
			*inc_out = n;
		if (full_out)
			*full_out = n;
		*same_out = true;
	);
}
typedef struct R3LogPin {
	MemoryContextCallback cb;
	Oid relid;
} R3LogPin;
static void r3_tl_inval_cb(Datum a, int c, uint32 h) {
	(void) a;
	(void) c;
	sift_rs_tl_inval(h);
}
static void r3_tl_xact_cb(XactEvent e, void *a) {
	(void) a;
	sift_rs_tl_xact((int) e);
}
static uint64 r3_tl_oldest_cb(void *ctx pg_attribute_unused()) { return sift_rs_tl_oldest(); }
static bool r3_tl_evict_one_cb(void *ctx pg_attribute_unused()) { return sift_rs_tl_evict_one(); }
static void r3_tl_evict_all_cb(void *ctx pg_attribute_unused()) { sift_rs_tl_evict_all(); }
static const SiftCacheKind r3_log_kind = {"col_tomblog", r3_tl_oldest_cb, r3_tl_evict_one_cb, r3_tl_evict_all_cb};
static void r3_tl_unpin_cb(void *arg) { sift_rs_tl_unpin(((R3LogPin *) arg)->relid); }
SiftStatus sift_r3_tl_register(SiftErrBuf *eb) {
	CF_TRY(eb,
		sift_syscache_register(RELOID, r3_tl_inval_cb, (Datum) 0);
		sift_xact_callback(r3_tl_xact_cb, NULL);
		sift_cache_register(&r3_log_kind);
	);
}
bool sift_r3_tl_rel_exists(Oid oid) { return SearchSysCacheExists1(RELOID, ObjectIdGetDatum(oid)); }
void sift_r3_tl_rel_info(void *index_p, Oid *oid, uint32 *rn, uint32 *h) {
	Relation idx = (Relation) index_p;
	*oid = RelationGetRelid(idx);
	*rn = idx->rd_locator.relNumber;
	*h = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(*oid));
}
SiftStatus sift_r3_tl_create_entry(void **out_cxt, void **out_log, void **out_dir_slot, SiftErrBuf *eb) {
	CF_TRY(eb,
		MemoryContext cxt = sift_cache_create_context("sift cache tombstone log");
		SiftDirSnapshot **dir_slot = MemoryContextAllocZero(cxt, sizeof(SiftDirSnapshot *));
		SiftTombLog *log = MemoryContextAllocZero(cxt, sizeof(SiftTombLog));
		sift_tomb_init(log, cxt, dir_slot);
		log->spill = true;
		*out_cxt = cxt;
		*out_log = log;
		*out_dir_slot = dir_slot;
	);
}
void sift_r3_tl_drop_entry(void *cxt, void *log) {
	if (log)
		sift_tomb_forget((SiftTombLog *) log);
	if (cxt)
		sift_cache_delete_context((MemoryContext) cxt);
}
void sift_r3_tl_xact_end(void *log) { if (log) sift_tomb_xact_end((SiftTombLog *) log); }
SiftStatus sift_r3_tl_register_pin(Oid relid, SiftErrBuf *eb) {
	CF_TRY(eb,
		R3LogPin *p = MemoryContextAlloc(CurrentMemoryContext, sizeof(R3LogPin));
		p->cb = (MemoryContextCallback){r3_tl_unpin_cb, p, NULL};
		p->relid = relid;
		MemoryContextRegisterResetCallback(CurrentMemoryContext, &p->cb);
	);
}
SiftStatus sift_r3_tl_refresh_dir(void *index_p, void *cxt_p, void **dir_slot_p, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		SiftDirSnapshot **slot = (SiftDirSnapshot **) dir_slot_p;
		if (!(*slot && (*slot)->version == sift_dir_version(index))) {
			if (*slot)
				sift_dir_free(*slot);
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) cxt_p);
			*slot = sift_dir_read_segs(index);
			MemoryContextSwitchTo(old);
		}
	);
}
static void r3_tl_check_fmt(Relation index, const SiftSegEntry *seg, int max_read) {
	if (seg->format > max_read)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						errmsg("index \"%s\" has a tombstone log of column format 1.%d, this build reads up to 1.%d", RelationGetRelationName(index), seg->format, max_read),
						errhint("Use a newer pg_sift, or REINDEX.")));
}
SiftStatus sift_r3_tl_sync(void *index_p, void *cxt_p, void *dir_slot_p, void *log_p, bool entries, int max_read, bool *out_has, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		SiftTombLog *log = (SiftTombLog *) log_p;
		SiftDirSnapshot *dir = *(SiftDirSnapshot **) dir_slot_p;
		SiftMemTracker mt;
		sift_mem_init_sub(&mt, "col_tomb_log", (MemoryContext) cxt_p, false, sift_cache_limit_bytes() + SIFT_MEM_MIN_QUERY_BYTES);
		const SiftSegEntry *seg = sift_tomb_find_seg(dir);
		if (seg == NULL) {
			*out_has = false;
		} else {
			r3_tl_check_fmt(index, seg, max_read);
			if (log->gen != 0 && log->gen != seg->gen)
				sift_tomb_forget(log);
			if (entries)
				sift_tomb_sync(index, log);
			else
				sift_tomb_sync_header(index, log);
			sift_mem_assert_within(&mt);
			sift_cache_commit();
			*out_has = true;
		}
	);
}
SiftStatus sift_r3_tl_check_seg_format(void *index_p, void *dir_slot_p, int max_read, bool *out_found, SiftErrBuf *eb) {
	CF_TRY(eb,
		const SiftSegEntry *seg = sift_tomb_find_seg(*(SiftDirSnapshot **) dir_slot_p);
		*out_found = seg != NULL;
		if (seg != NULL)
			r3_tl_check_fmt((Relation) index_p, seg, max_read);
	);
}
static void r3_add_log_seg(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg) {
	(void) meta;
	(void) extra;
	dir->segs[dir->nsegs++] = *(SiftSegEntry *) arg;
}
SiftStatus sift_r3_tl_create_seg(void *index_p, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		SiftSegEntry seg = sift_tomb_new_segment(index, SIFT_SEG_TOMB, SIFT_COL_FORMAT_ROWKEY);
		sift_dir_update(index, &(SiftDirChange) {.fn = r3_add_log_seg, .arg = &seg, .nadd = 1, .extra = InvalidBuffer});
	);
}
int64 sift_r3_tl_cxt_allocated(void *cxt) { return (int64) MemoryContextMemAllocated((MemoryContext) cxt, true); }
bool sift_r3_tl_xid_precedes(uint32 a, uint32 b) { return TransactionIdPrecedes(a, b); }
int sift_r3_tl_xid_state(uint32 xid) { return (int) sift_xid_state(xid); }
typedef struct R3DropArg {
	IndexBulkDeleteCallback cb;
	void *state;
	TransactionId frozen, aged;
	DvSettle *settle;
	uint64 changed;
} R3DropArg;
static bool r3_drop_keep(SiftTomb *t, void *arg) {
	R3DropArg *d = arg;
	ItemPointerData tid;
	bool removed = false;
	if (t->kind != SIFT_TOMB_DVEC && t->kind != SIFT_TOMB_DVEC_BODY && !SIFT_TOMB_IS_JOURNAL(t->kind) && d->cb != NULL) {
		sift_key_to_tid(t->key, &tid);
		removed = d->cb(&tid, d->state);
	}
	return sift_rs_tl_drop_keep_entry(t, d->frozen, d->aged, removed, &d->changed);
}
static bool r3_drop_dv(SiftTomb *slots, uint32 n, void *arg) {
	R3DropArg *d = arg;
	bool s = sift_col_dv_settled(d->settle, slots, n);
	d->changed += s;
	return !s;
}
static TransactionId r3_journal_horizon(Relation index, const SiftTombLog *log, TransactionId frozen) {
	TransactionId fb = ReadNextTransactionId() - (1U << 30), min_xmin = InvalidTransactionId;
	bool found = false;
	Oid idxoid = RelationGetRelid(index);
	List *users;
	if (!log->keys_cover || log->keys.lineage == 0 || (users = sift_scope_users(idxoid)) == NIL)
		return fb;
	List *children = sift_conn_children(idxoid);
	foreach_oid (c, children)
		if (!list_member_oid(users, c)) {
			list_free(children);
			list_free(users);
			return fb;
		}
	list_free(children);
	foreach_oid(uoid, users) {
		Relation u = index_open(uoid, AccessShareLock);
		SiftScopeSpecs *sp = sift_scope_specs(u);
		bool ok = sp != NULL;
		if (ok && u->rd_rel->relam == sift_catalog()->scope_am) {
			SiftConnStamp st[SIFT_SCOPE_JOURNALS] = {0};
			int nj = sift_scope_njournals(sp->s[0]);
			ok = sift_scope_am_stamps(u, st, nj) && sift_rs_tl_fold_stamp_horizon(st, nj, log->keys.lineage, &min_xmin, &found);
		} else if (ok && sift_col_is_index(u) && sift_meta_resolve_major(u) == 1) {
			SiftDirSnapshot *dir = sift_dir_read(u);
			for (int s = 0; ok && s < sp->n; s++) {
				SiftConnStamp fl[SIFT_SCOPE_JOURNALS];
				int nj = sift_scope_njournals(sp->s[s]);
				sift_scope_floor_get(&dir->meta, s, fl);
				ok = sift_rs_tl_fold_stamp_horizon(fl, nj, log->keys.lineage, &min_xmin, &found);
			}
		} else if (ok && sift_col_is_index(u) && sift_meta_resolve_major(u) == SIFT_FORMAT2_MAJOR) {
			for (int s = 0; ok && s < sp->n; s++) {
				SiftConnStamp st[SIFT_SCOPE_JOURNALS] = {0};
				int nj = sift_scope_njournals(sp->s[s]);
				ok = sift_scope_f2_stamps(u, s, st, nj) && sift_rs_tl_fold_stamp_horizon(st, nj, log->keys.lineage, &min_xmin, &found);
			}
		}
		index_close(u, AccessShareLock);
		if (!ok) {
			list_free(users);
			return fb;
		}
	}
	list_free(users);
	return !found ? fb : (TransactionIdPrecedes(frozen, min_xmin) ? frozen : min_xmin);
}
SiftStatus sift_r3_tl_vacuum_exec(void *index_p, void *log_p, const void *cb_p, void *cb_state, void *stats_p, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		SiftTombLog *log = (SiftTombLog *) log_p;
		IndexBulkDeleteResult *stats = (IndexBulkDeleteResult *) stats_p;
		TransactionId frozen = GetOldestNonRemovableTransactionId(NULL);
		R3DropArg d = {.cb = (IndexBulkDeleteCallback) cb_p, .state = cb_state, .frozen = frozen, .aged = r3_journal_horizon(index, log, frozen)};
		if (log->keys_cover && log->keys.lineage != 0) {
			SiftTombKeyWalk w;
			const SiftTomb *rec;
			bool old = false;
			sift_tomb_key_begin(&w, log, SIFT_TOMB_KEYS_KEY, CurrentMemoryContext);
			while (!old && (rec = sift_tomb_key_next(&w)) != NULL)
				old = SIFT_TOMB_IS_JOURNAL(rec->kind) && TransactionIdPrecedes(rec->xid, d.aged);
			sift_tomb_key_end(&w);
			if (old) {
				SiftTombKeys k = log->keys;
				if (!TransactionIdIsNormal(k.trim) || TransactionIdPrecedes(k.trim, d.aged))
					k.trim = d.aged;
				sift_tomb_set_keys(index, log, &k);
			}
		}
		uint64 cleared = sift_col_dv_fold(index, log, d.frozen);
		if (stats != NULL)
			stats->tuples_removed += (double) cleared;
		d.settle = log->dvecs > 0 ? sift_col_dv_settle_begin(index) : NULL;
		SiftTombEach each;
		const SiftTomb *a;
		uint32 n;
		sift_tomb_each_begin(&each, log, CurrentMemoryContext);
		while (d.changed == 0 && (a = sift_tomb_each_next(&each, &n)) != NULL)
			for (uint32 i = 0; i < n && d.changed == 0; i++) {
				SiftTomb t = a[i];
				(void) r3_drop_keep(&t, &d);
			}
		sift_tomb_each_end(&each);
		if (d.changed == 0 && log->dvecs > 0) {
			SiftTombWalk w;
			SiftTomb buf[SIFT_TOMB_CAP], *e;
			uint32 nslots;
			sift_tomb_walk_begin(&w, log);
			while (d.changed == 0 && (e = sift_tomb_walk_next_rec(&w, buf, &nslots)) != NULL)
				if (nslots > 1)
					(void) r3_drop_dv(e, nslots, &d);
			sift_tomb_walk_end(&w);
		}
		if (d.changed != 0)
			(void) sift_tomb_rewrite_dv(index, log, r3_drop_keep, r3_drop_dv, &d);
		if (d.settle != NULL)
			sift_col_dv_settle_end(d.settle);
		SiftTombChan chan = log->chan;
		if (sift_rs_tl_should_freeze_chan(&chan, d.frozen)) {
			chan.base_xid = FrozenTransactionId;
			sift_tomb_set_chan(index, log, &chan);
		}
	);
}
static void r3_vacuum_rebaseline(Relation index, const void *arg pg_attribute_unused(), int lvl pg_attribute_unused()) {
	Relation heap = table_open(index->rd_index->indrelid, AccessShareLock);
	(void) sift_col_track_rebaseline(index, heap);
	table_close(heap, NoLock);
}
SiftStatus sift_r3_tl_maint_vacuum_log(void *info_p, SiftErrBuf *eb) {
	CF_TRY(eb,
		IndexVacuumInfo *info = (IndexVacuumInfo *) info_p;
		if (!sift_vacuum_owes(info, r3_vacuum_rebaseline, NULL))
			r3_vacuum_rebaseline(info->index, NULL, info->message_level);
		maint_bulkdelete_tomb(info->index, NULL, NULL, NULL, NULL);
	);
}
void sift_col_batch_hook(void) { SIFT_RS_CALL(NULL, (sift_rs_col_batch_hook(&_sift_eb))); }
void sift_col_f1_flush_held(void) { SIFT_RS_CALL(NULL, (sift_rs_col_f1_flush_held(&_sift_eb))); }
void sift_col_stmt_loaded(void) { if (IsTransactionState() && ActivePortal != NULL) SIFT_RS_CALL(NULL, (sift_rs_col_stmt_loaded(r3_load_in_copy(), &_sift_eb))); }
void sift_col_stmt_start(QueryDesc *qd) { r3_stmt_note_pg(qd, false); }
void sift_col_stmt_finish(QueryDesc *qd) {
	PlannedStmt *ps = qd->plannedstmt;
	if ((ps->commandType != CMD_SELECT || ps->hasModifyingCTE) && !sift_rs_col_stmt_is_open(qd->estate))
		r3_stmt_note_pg(qd, true);
}
CommandId sift_col_stmt_cid(void) {
	CF_RET(NULL, uint32, 0, sift_rs_col_stmt_cid(&_cf_o, &_sift_eb));
}
bool sift_col_ends_rows(Oid heapoid) {
	CF_RET(NULL, bool, false, sift_rs_col_ends_rows(heapoid,&_cf_o, &_sift_eb));
}
bool sift_col_writing(void) { return sift_rs_col_writing(); }
bool sift_col_updates_supersede(void) { return sift_rs_col_updates_supersede(); }
bool sift_col_aminsert(Relation index, Datum *values, bool *isnull, ItemPointer heap_tid, Relation heap, IndexUniqueCheck checkUnique, bool indexUnchanged, IndexInfo *indexInfo) {
	(void) checkUnique;
	(void) indexUnchanged;
	(void) indexInfo;
	SIFT_RS_CALL(NULL, (sift_rs_col_aminsert(index, values, isnull, heap_tid, heap, &_sift_eb)));
	return false;
}
double sift_col_gorder_chunks(Relation index, int leaf, uint32 flags, bool complete_only) {
	CF_RET(NULL, double, 0, sift_rs_col_gorder_chunks(index, leaf, flags, complete_only,&_cf_o, &_sift_eb));
}
const SiftColPreStats *sift_col_pre_stats(Relation index, bool scope) { CF_RET(NULL, const void *, NULL, sift_rs_col_pre_stats(index, scope,&_cf_o, &_sift_eb)); }
const SiftColLeafStats *sift_col_leaf_stats(Relation index, bool scope) {
	const SiftColLeafStats *ls = NULL;
	SIFT_RS_CALL(NULL, (sift_rs_col_leaf_stats_zones(index, scope, &ls, NULL, &_sift_eb)));
	return ls;
}
const SiftColZones *sift_col_zones(Relation index, bool scope) { CF_RET(NULL, const void *, NULL, sift_rs_col_leaf_stats_zones(index, scope, NULL,&_cf_o, &_sift_eb)); }
void sift_col_leaf_stats_zones(Relation index, bool scope, const SiftColLeafStats **ls, const SiftColZones **z) {
	const void *zp = NULL;
	SIFT_RS_CALL(NULL, (sift_rs_col_leaf_stats_zones(index, scope, ls, &zp, &_sift_eb)));
	*z = (const SiftColZones *) zp;
}
SiftColIndexMeta *sift_col_index_meta(Relation index, SiftColLeafMemo *memo) {
	void *m = NULL;
	const SiftColLeafStats *l0 = NULL, *l1 = NULL;
	SIFT_RS_CALL(NULL, (sift_rs_col_index_meta(index, &m, &l0, &l1, memo != NULL, &_sift_eb)));
	if (memo != NULL) {
		memo->leaves = l0;
		memo->scope_leaves = l1;
	}
	return (SiftColIndexMeta *) m;
}
#ifdef SIFT_TESTING
bool sift_col_leaf_fold_check(Relation index, int *inc, int *full) {
	CF_RET(NULL, bool, false, sift_rs_col_leaf_fold_check(index, inc, full,&_cf_o, &_sift_eb));
}
#endif
SiftTombLog *sift_col_log(Relation index) { CF_RET(NULL, void *, NULL, sift_rs_col_log(index, true,&_cf_o, &_sift_eb)); }
SiftTombLog *sift_col_log_header(Relation index) { CF_RET(NULL, void *, NULL, sift_rs_col_log(index, false,&_cf_o, &_sift_eb)); }
SiftTombLog *sift_col_log_appender(Relation index) { CF_RET(NULL, void *, NULL, sift_rs_col_log_appender(index,&_cf_o, &_sift_eb)); }
void sift_col_log_create(Relation index) { SIFT_RS_CALL(NULL, (sift_rs_col_log_create(index, &_sift_eb))); }
void maint_bulkdelete_tomb(Relation index, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *cb_state, IndexBulkDeleteResult *stats) {
	(void) e;
	SIFT_RS_CALL(NULL, (sift_rs_maint_bulkdelete_tomb(index, (const void *) cb, cb_state, stats, &_sift_eb)));
}
void maint_vacuum_log(IndexVacuumInfo *info) { SIFT_RS_CALL(NULL, (sift_rs_maint_vacuum_log(info, &_sift_eb))); }

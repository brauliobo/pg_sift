/*
 * host_pg/table_f2_pg_vacuum.c - Flat SIFT_HOST_TRY-guarded PostgreSQL C-API leaf
 * primitives for Format 2 tables and thin SIFT_TESTING SQL trampolines.
 */
#include "postgres.h"
#include "access/detoast.h"
#include "access/relation.h"
#include "access/subtrans.h"
#include "access/table.h"
#include "access/tsmapi.h"
#include "access/visibilitymap.h"
#include "access/xlogutils.h"
#include "catalog/namespace.h"
#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#if PG_VERSION_NUM >= 190000
#include "commands/repack.h"
#else
#include "commands/cluster.h"
#endif
#include "commands/progress.h"
#include "executor/instrument.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/plancat.h"
#include "parser/parse_coerce.h"
#include "parser/parse_expr.h"
#include "parser/parse_relation.h"
#include "parser/parse_type.h"
#include "pgstat.h"
#include "storage/lock.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/inval.h"
#include "utils/timestamp.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "col/f2/derived/derived.h"
#include "col/f2/plan_stream.h"
#include "col/f2/scope/int.h"
#include "col/f2/store/schema.h"
#include "col/granule/filter.h"
#include "col/shred/pg.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/crash_point.h"
#include "core/f2/gate.h"
#include "core/f2/progress.h"
#include "core/inspect.h"
#include "core/page_io.h"
#include "core/restrict.h"
#include "core/shm/dsmreg.h"
#include "core/shm/lease.h"
#include "core/sql/sql.h"
#include "table/f2/col_delta/cd_int.h"
#include "table/f2/scan_window.h"
#include "table/f2/slot.h"
#include "table/f2/vacuum_index.h"
#include "table/f2/vm/int.h"
#include "table/options_int.h"
#define F2_LEAF(ret, name, params) extern ret name params; ret name params

typedef struct SiftF2PgIo {
	void *p0, *p1, *p2, *p3, *p4;
	const void *cp0, *cp1;
	uint64 u0, u1, u2;
	int64 i0, i1;
	uint32 a, b, c;
	bool b0, b1, b2;
} SiftF2PgIo;
typedef struct F2ScanShell {
	TableScanDescData base;
	const SiftTableFormatOps *ops;
	void *rs;
} F2ScanShell;
StaticAssertDecl(offsetof(F2ScanShell, ops) == offsetof(SiftTblScanHeader, ops), "scan shell header");

extern void sift_tbl_vm_clear_release_cb(bool is_top);
extern bool sift_tbl_vm_orphan_prep_reaped(ItemPointer ip, const SiftVmOrphanPrep *prep);
extern bool sift_tbl_vacuum_orphan_batch_take(SiftVacOrphanBatch *b, ItemPointer ip);
extern void sift_rs_f2_vac_batch_drain(void *b, int max_off, void (*emit) (void *, BlockNumber, const OffsetNumber *, int), void *ctx);
extern bool sift_rs_f2_vac_relstats_dirty(int32 cp, float4 ct, int32 cv, int32 cf, TransactionId cx, BlockNumber np, double nt, BlockNumber nv, BlockNumber nf, bool h18, TransactionId nx, MultiXactId nm, bool mp);

/* 1. Shared MVCC / VM / Relation Info Leaves */
F2_LEAF(void, sift_f2_pg_misc_op, (SiftF2PgIo *io)) {
	if (io->a == 0)
		SIFT_POINT((const char *) io->cp0);
	else if (io->a == 1)
		SIFT_F2_GATE((int) io->b);
	else if (io->a == 2 && io->b == 0)
		sift_phase_visit(sift_resource_id(table_visibility_pending, pending_dead_visits, count));
	else if (io->a == 3)
		io->b = MyDatabaseId;
	else if (io->a == 4)
		io->p1 = TopTransactionContext;
	else if (io->a == 5)
		io->cp1 = SIFT_MODULE_VERSION;
}
F2_LEAF(bool, sift_f2_pg_xid_nonmvcc_sees, (Snapshot s, TransactionId xid, bool ins)) { return sift_xid_nonmvcc_sees(s, xid, ins); }
F2_LEAF(uint8, sift_f2_pg_xid_flags, (TransactionId xid)) { return (TransactionIdIsCurrentTransactionId(xid) ? 1u : 0u) | (TransactionIdIsInProgress(xid) ? 2u : 0u) | (TransactionIdDidCommit(xid) ? 4u : 0u); }
F2_LEAF(void, sift_f2_pg_rel_info, (Relation rel, RelFileLocator *loc, Oid *relid, uint32 *relhash, uint8 *flags)) {
	if (loc)
		*loc = rel->rd_locator;
	if (relid)
		*relid = RelationGetRelid(rel);
	if (relhash)
		*relhash = sift_f2_rel_hash(rel);
	if (flags)
		*flags = (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP ? 1u : 0u) | (RecoveryInProgress() ? 2u : 0u) | (rel->rd_rel->relhasindex ? 4u : 0u) | (rel->rd_rel->relpersistence == RELPERSISTENCE_UNLOGGED ? 8u : 0u) | (rel->rd_rel->relkind == RELKIND_INDEX ? 16u : 0u) | (sift_vm_rmgr_active() ? 32u : 0u);
}

static bool f2_vm_rel_reg;
static void f2_vmc_rel_cb(ResourceReleasePhase ph, bool isCommit, bool isTopLevel, void *a pg_attribute_unused()) {
	if (ph == RESOURCE_RELEASE_BEFORE_LOCKS && (isTopLevel || !isCommit))
		sift_tbl_vm_clear_release_cb(isTopLevel);
}
typedef struct F2ReapCtx {
	TidStore *ts;
	bool (*check) (const void *, const ItemPointerData *);
	const void *ctx;
	const SiftVmOrphanPrep *prep;
	SiftVacOrphanBatch *batch;
} F2ReapCtx;
static bool f2_reap_cb(ItemPointer ip, void *st) {
	F2ReapCtx *r = (F2ReapCtx *) st;
	if (r->check)
		return r->check(r->ctx, ip) && sift_tbl_vacuum_orphan_batch_take(r->batch, ip);
	return TidStoreIsMember(r->ts, ip) || (sift_tbl_vm_orphan_prep_reaped(ip, r->prep) && sift_tbl_vacuum_orphan_batch_take(r->batch, ip));
}
static void f2_idx_bulk_del(Relation heap, Relation idx, BufferAccessStrategy bs, IndexBulkDeleteResult **slot, F2ReapCtx *rp) {
	IndexVacuumInfo iv = {.index = idx, .heaprel = heap, .estimated_count = true, .message_level = DEBUG2, .strategy = bs};
	*slot = index_bulk_delete(&iv, *slot, f2_reap_cb, rp);
}
static void f2_vc_emit_blk_cb(void *ctx, BlockNumber b, const OffsetNumber *offs, int n) { TidStoreSetBlockOffsets((TidStore *) ctx, b, (OffsetNumber *) offs, n); }

/* 2. AM / DDL / DML / Scan / Slot / Fetch / Vacuum / Col-Delta Flat Leaves */
static void f2_ddl_idx_exprs(Relation i, AttrNumber a, Bitmapset **bs) {
	bool n;
	Datum e = SysCacheGetAttr(INDEXRELID, i->rd_indextuple, a, &n);
	if (!n)
		pull_varattnos(stringToNode(TextDatumGetCString(e)), 1, bs);
}
static bool f2_ddl_tc_rewrites(Relation rel, AttrNumber an, Node *uexpr, Oid tid, int32 tm) {
	Form_pg_attribute at = TupleDescAttr(RelationGetDescr(rel), an - 1);
	ParseState *ps = make_parsestate(NULL);
	Node *e;
	addNSItemToQuery(ps, addRangeTableEntryForRelation(ps, rel, AccessShareLock, NULL, false, true), false, true, true);
	e = uexpr ? transformExpr(ps, copyObject(uexpr), EXPR_KIND_ALTER_COL_TRANSFORM) : (Node *) makeVar(1, an, at->atttypid, at->atttypmod, at->attcollation, 0);
	e = coerce_to_target_type(ps, e, exprType(e), tid, tm, COERCION_ASSIGNMENT, COERCE_IMPLICIT_CAST, -1);
	e = e ? (Node *) expression_planner((Expr *) e) : NULL;
	for (;;) {
		if (e && IsA(e, Var) && ((Var *) e)->varattno == an)
			return false;
		if (e && IsA(e, RelabelType))
			e = (Node *) ((RelabelType *) e)->arg;
		else if (e && IsA(e, CoerceToDomain) && !sift_domain_has_constraints(((CoerceToDomain *) e)->resulttype))
			e = (Node *) ((CoerceToDomain *) e)->arg;
		else
			return true;
	}
}

typedef struct F2CdFbCtx {
	EState *es;
	ResultRelInfo *rri;
	TupleTableSlot *fs, *vs;
} F2CdFbCtx;
F2_LEAF(SiftStatus, sift_f2_pg_c_op_try, (int op, SiftF2PgIo *io, SiftErrBuf *err)) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		Relation rel = (Relation) io->p0;
		if (op == 1) {
			const RelFileLocator *nl = (const RelFileLocator *) io->cp0;
			char pers = (char) io->a;
			SMgrRelation sr = RelationCreateStorage(*nl, pers, true);
			io->a = RecentXmin;
			io->b = GetOldestMultiXactId();
			if (pers == RELPERSISTENCE_UNLOGGED) {
				smgrcreate(sr, INIT_FORKNUM, false);
				log_smgrcreate(nl, INIT_FORKNUM);
			}
			if (pers == RELPERSISTENCE_TEMP)
				sift_col_meta_init_smgr(sr, MAIN_FORKNUM, false, SIFT_AM_TABLE, io->u0, 0, 0);
			smgrclose(sr);
		} else if (op == 2) {
			const RelFileLocator *nl = (const RelFileLocator *) io->cp0;
			Relation target = nl ? CreateFakeRelcacheEntry(*nl) : rel;
			if (nl) {
				target->rd_rel->relpersistence = (char) io->a;
				target->rd_createSubid = GetCurrentSubTransactionId();
			}
			sift_col_meta_init(target, SIFT_AM_TABLE, io->u0, 0, 0);
			if (target->rd_rel->relpersistence == RELPERSISTENCE_UNLOGGED)
				sift_col_meta_init_fork(target, SIFT_AM_TABLE, io->u0, 0, 0);
			sift_fsm_mark_clean_init(target);
			if (nl)
				FreeFakeRelcacheEntry(target);
		} else if (op == 3)
			RelationTruncate(rel, 0);
		else if (op == 4)
			CacheInvalidateRelcache(rel);
		else if (op == 5 && io->a == 0) {
			const RelFileLocator *nl = (const RelFileLocator *) io->cp0;
			char p = rel->rd_rel->relpersistence;
			io->p1 = smgropen(*nl, rel->rd_backend);
			RelationCreateStorage(*nl, p, true);
			FlushRelationBuffers(rel);
			RelationCopyStorage(RelationGetSmgr(rel), (SMgrRelation) io->p1, MAIN_FORKNUM, p);
		} else if (op == 5 && io->a == 99) {
			RelationDropStorage(rel);
			smgrclose((SMgrRelation) io->p1);
		} else if (op == 5 && smgrexists(RelationGetSmgr(rel), (ForkNumber) io->a)) {
			char p = rel->rd_rel->relpersistence;
			smgrcreate((SMgrRelation) io->p1, (ForkNumber) io->a, false);
			if (p == RELPERSISTENCE_PERMANENT || (p == RELPERSISTENCE_UNLOGGED && (ForkNumber) io->a == INIT_FORKNUM))
				log_smgrcreate((const RelFileLocator *) io->cp0, (ForkNumber) io->a);
			RelationCopyStorage(RelationGetSmgr(rel), (SMgrRelation) io->p1, (ForkNumber) io->a, p);
		} else if (op == 6) {
			io->a = RelationGetNumberOfBlocks(rel);
			io->i0 = (int64) rel->rd_rel->reltuples;
			if (io->p1)
				(void) get_rel_data_width(rel, (int32 *) io->p1);
		} else if (op == 8)
			io->a = TransactionIdFollowsOrEquals(io->a, TransactionXmin) ? SubTransGetTopmostTransaction(io->a) : io->a;
		else if (op == 9) {
			io->a = ReadNextTransactionId();
			io->b = GetOldestMultiXactId();
			io->c = (uint32) sift_tbl_ops(rel)->format_major;
		} else if (op == 10)
			io->p1 = table_slot_create(rel, NULL);
		else if (op == 11)
			ExecDropSingleTupleTableSlot((TupleTableSlot *) io->p1);
		else if (op == 12) {
			Snapshot sn = (Snapshot) io->p1;
			if (io->a == 1)
				sn = SnapshotAny;
			else if (io->a == 2) {
				SnapshotData *sd = (SnapshotData *) palloc0(sizeof(SnapshotData));
				InitNonVacuumableSnapshot(*sd, GlobalVisTestFor(rel));
				sn = io->p3 = sd;
			}
			io->p2 = io->b0 ? table_beginscan_strat(rel, sn, 0, NULL, true, io->b1) : sift_table_beginscan(rel, sn, 0, NULL);
		} else if (op == 13)
			io->b0 = table_scan_getnextslot((TableScanDesc) io->p1, ForwardScanDirection, (TupleTableSlot *) io->p2);
		else if (op == 14)
			table_endscan((TableScanDesc) io->p1);
		else if (op == 15) {
			ItemPointerData at;
			sift_tbl_tid_unpack(&at, io->u0);
			io->b0 = table_tuple_fetch_row_version(rel, &at, (Snapshot) io->p2, (TupleTableSlot *) io->p1);
		} else if (op == 16) {
			TupleTableSlot *sl = (TupleTableSlot *) io->p1;
			bool isn = false;
			io->a = DatumGetTransactionId(slot_getsysattr(sl, MinTransactionIdAttributeNumber, &isn));
			io->b = DatumGetCommandId(slot_getsysattr(sl, MinCommandIdAttributeNumber, &isn));
			io->b0 = !table_tuple_satisfies_snapshot(rel, sl, SnapshotSelf);
			if (io->b0) {
				io->c = DatumGetTransactionId(slot_getsysattr(sl, MaxTransactionIdAttributeNumber, &isn));
				io->u0 = DatumGetCommandId(slot_getsysattr(sl, MaxTransactionIdAttributeNumber, &isn));
			}
		} else if (op == 17) {
			struct IndexInfo *ii = (struct IndexInfo *) io->p1;
			EState *es = CreateExecutorState();
			Relation ir = (Relation) io->p2;
			GetPerTupleExprContext(es)->ecxt_scantuple = (TupleTableSlot *) io->p4;
			io->p3 = es;
			io->p2 = ExecPrepareQual(ii->ii_Predicate, es);
			io->b0 = ii->ii_Concurrent;
			io->b1 = ii->ii_Unique || ii->ii_ExclusionOps;
			io->b2 = ir && ir->rd_rel->relam != sift_catalog()->am;
			io->a = ir ? (uint32) sift_am_is_derived(sift_derived_kind(ir->rd_rel->relam)) : 0;
		} else if (op == 18) {
			struct IndexInfo *ii = (struct IndexInfo *) io->p1;
			if (io->b0)
				ii->ii_BrokenHotChain = true;
			FreeExecutorState((EState *) io->p2);
			ii->ii_ExpressionsState = NIL;
			ii->ii_PredicateState = NULL;
		} else if (op == 19) {
			EState *es = (EState *) io->p1;
			ExprContext *ec = GetPerTupleExprContext(es);
			struct IndexInfo *ii = (struct IndexInfo *) io->p3;
			TupleTableSlot *sl = (TupleTableSlot *) io->p4;
			Datum vals[INDEX_MAX_KEYS];
			bool isn[INDEX_MAX_KEYS];
			MemoryContextReset(ec->ecxt_per_tuple_memory);
			if (io->p2 && !ExecQual((ExprState *) io->p2, ec))
				io->b0 = false;
			else {
				FormIndexDatum(ii, sl, es, vals, isn);
				if (io->a == 0)
					((IndexBuildCallback) io->cp0)((Relation) io->cp1, &sl->tts_tid, vals, isn, io->b1, (void *) (uintptr_t) io->u0);
				else {
					SIFT_POINT("sift-tbl-validate-insert");
					index_insert((Relation) io->cp1, vals, isn, &sl->tts_tid, rel, ii->ii_Unique ? UNIQUE_CHECK_YES : UNIQUE_CHECK_NO, false, ii);
				}
				io->b0 = true;
			}
		} else if (op == 20)
			io->p1 = RegisterSnapshot(GetTransactionSnapshot());
		else if (op == 21)
			UnregisterSnapshot((Snapshot) io->p1);
		else if (op == 22)
			pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, io->i0);
		else if (op == 23) {
			struct ValidateIndexState *vs = (struct ValidateIndexState *) io->p1;
			Datum iv = 0;
			bool in = false;
			if (io->a == 0) {
				io->b0 = tuplesort_getdatum(vs->tuplesort, true, false, &iv, &in, NULL);
				io->u0 = io->b0 ? (uint64) DatumGetInt64(iv) : 0;
			} else {
				vs->htups += (double) io->u0;
				vs->tups_inserted += (double) io->u1;
			}
		} else if (op == 28)
			ExecClearTuple((TupleTableSlot *) io->p1);
		else if (op == 29) {
			struct SampleScanState *ss = (struct SampleScanState *) io->p1;
			TsmRoutine *t = ss->tsmroutine;
			if (io->b0) {
				io->b1 = t->NextSampleBlock != NULL;
				io->a = io->b1 ? t->NextSampleBlock(ss, io->a) : InvalidBlockNumber;
			} else
				io->a = t->NextSampleTuple(ss, io->a, (OffsetNumber) io->b);
		} else if (op == 30) {
#if PG_VERSION_NUM >= 180000
			TBMIterateResult r;
			io->b0 = tbm_iterate(&((TableScanDesc) io->p1)->st.rs_tbmiterator, &r);
			if (io->b0) {
				io->a = r.blockno;
				io->b1 = r.lossy;
				io->b2 = r.recheck;
				if (!r.lossy)
					io->b = (uint32) tbm_extract_page_tuple(&r, (OffsetNumber *) io->p2, MaxHeapTuplesPerPage);
			}
#else
			io->b0 = false;
#endif
		} else if (op == 32) {
			Form_pg_attribute at = TupleDescAttr(RelationGetDescr(rel), (int) io->a - 1);
			uint8 sc = 0;
			io->u0 = (sift_f2_attr_has_leaf(at) ? 1u : 0u) | (sift_f2_attr_num64(at, &sc) ? 2u : 0u) | (sift_f2_attr_bare_bytes(at) ? 4u : 0u) | (!at->attbyval && at->attlen == -1 ? 8u : 0u) | (at->attisdropped ? 16u : 0u);
			io->b = (uint32) sift_f2_kind_of_attribute(at);
			io->c = at->atttypid;
			io->u1 = sc;
		} else if (op == 33 && io->a == 0) {
			List *ix = RelationGetIndexList(rel);
			uint32 n = 0;
			foreach_oid(oid_i, ix) {
				if (n < io->b)
					((Oid *) io->p1)[n++] = oid_i;
			}
			io->c = (uint32) list_length(ix);
			list_free(ix);
		} else if (op == 33 && io->a == 1) {
			SiftTblF2Extra *x = sift_tbl_extra((SiftF2Store *) io->p1);
			Bitmapset *hb = (Bitmapset *) io->p2;
			Relation idx = index_open((Oid) io->b, AccessShareLock);
			HeapTuple t2 = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((Oid) io->b));
			if (!idx->rd_indam->amsummarizing && !sift_am_oid_is_derived(idx->rd_rel->relam)) {
				for (int i = 0; i < idx->rd_index->indnatts; i++)
					if (idx->rd_index->indkey.values[i] != 0)
						hb = bms_add_member(hb, idx->rd_index->indkey.values[i] - FirstLowInvalidHeapAttributeNumber);
				f2_ddl_idx_exprs(idx, Anum_pg_index_indexprs, &hb);
				f2_ddl_idx_exprs(idx, Anum_pg_index_indpred, &hb);
			}
			index_close(idx, AccessShareLock);
			if (HeapTupleIsValid(t2)) {
				Form_pg_index fi = (Form_pg_index) GETSTRUCT(t2);
				x->has_unique |= fi->indisunique || fi->indisexclusion;
				x->has_exclusion |= fi->indisexclusion;
				ReleaseSysCache(t2);
			}
			io->p2 = hb;
		} else if (op == 33 && io->a == 2) {
			SiftTblF2Extra *x = sift_tbl_extra((SiftF2Store *) io->p1);
			x->key_attrs = bms_copy(RelationGetIndexAttrBitmap(rel, INDEX_ATTR_BITMAP_KEY));
			x->summarized_attrs = bms_copy(RelationGetIndexAttrBitmap(rel, INDEX_ATTR_BITMAP_SUMMARIZED));
		} else if (op == 33 && io->a == 3) {
			io->b0 = sift_am_oid_is_derived(sift_relid_relam((Oid) io->b));
			if (io->b0) {
				ObjectAddress obj;
				ObjectAddressSet(obj, RelationRelationId, (Oid) io->b);
				sift_drop_object(&obj);
			}
		} else if (op == 33 && io->a == 4)
			CommandCounterIncrement();
		else if (op == 33 && io->a == 5) {
			if (sift_derived_kind(sift_relid_relam((Oid) io->b)) == SIFT_AM_SCOPE) {
				Relation i = try_index_open((Oid) io->b, AccessShareLock);
				if (i) {
					SiftScopeOptions sop;
					SiftF2ScopeCfg cfg;
					sift_scope_am_options(i, &sop);
					if (sift_f2s_cfg_options(rel, (const SiftF2Store *) io->cp0, 0, &sop, &cfg, true))
						io->p1 = bms_join((Bitmapset *) io->p1, sift_f2s_index_attrs(rel, (const SiftF2Store *) io->cp0, &cfg));
					index_close(i, AccessShareLock);
				}
			}
		} else if (op == 33 && io->a == 6) {
			Bitmapset *s = NULL;
			for (uint32 i = 0; i < io->b; i++)
				s = bms_add_member(s, ((const int16 *) io->cp1)[i] - FirstLowInvalidHeapAttributeNumber);
			io->p1 = s;
		} else if (op == 34) {
			Oid oid = io->b0 ? sift_rel_must_exist((Oid) io->a) : (Oid) io->a;
			io->p1 = relation_open(oid, (LOCKMODE) io->b);
			if (io->b1)
				sift_tbl_require((Relation) io->p1);
		} else if (op == 35)
			relation_close((Relation) io->p1, io->b0 ? AccessExclusiveLock : (LOCKMODE) io->b);
		else if (op == 37) {
			List *cmds = ((AlterTableStmt *) io->p1)->cmds;
			io->b0 = (int) io->a < list_length(cmds);
			if (io->b0) {
				AlterTableCmd *c = list_nth_node(AlterTableCmd, cmds, (int) io->a);
				io->b = c->subtype == AT_AddColumn ? 1u : c->subtype == AT_DropNotNull ? 2u : c->subtype == AT_DropColumn ? 3u : c->subtype == AT_DropConstraint ? 4u : c->subtype == AT_AlterColumnType ? 5u : c->subtype == AT_SetTableSpace ? 6u : c->subtype == AT_SetLogged ? 7u : c->subtype == AT_SetUnLogged ? 8u : c->subtype == AT_SetAccessMethod ? 9u : 0u;
				io->cp0 = c->name;
				io->p2 = c->def;
				io->cp1 = default_table_access_method;
			}
		} else if (op == 38) {
#if PG_VERSION_NUM >= 180000
			HeapTuple tp = findNotNullConstraint(RelationGetRelid(rel), (const char *) io->cp0);
			io->cp1 = tp ? pstrdup(NameStr(((Form_pg_constraint) GETSTRUCT(tp))->conname)) : NULL;
#else
			io->cp1 = NULL;
#endif
		} else if (op == 39) {
			ColumnDef *def = castNode(ColumnDef, (Node *) io->p1);
			AttrNumber an = get_attnum(RelationGetRelid(rel), (const char *) io->cp0);
			io->u0 = (uint64) getBaseType(typenameTypeId(NULL, def->typeName));
			io->a = (uint32) an;
			if (an > 0) {
				Form_pg_attribute fr = TupleDescAttr(RelationGetDescr(rel), an - 1);
				FormData_pg_attribute to = *fr;
				uint8 sc = 0;
				typenameTypeIdAndMod(NULL, def->typeName, &to.atttypid, &to.atttypmod);
				get_typlenbyval(to.atttypid, &to.attlen, &to.attbyval);
				io->b = ((uint32) sift_f2_kind_of_attribute(fr)) | (((uint32) sift_f2_kind_of_attribute(&to)) << 8) | (sift_f2_attr_bare_bytes(fr) ? (1u << 16) : 0) | (sift_f2_attr_bare_bytes(&to) ? (1u << 17) : 0) | (sift_f2_attr_num64(fr, &sc) ? (1u << 18) : 0);
				io->b0 = f2_ddl_tc_rewrites(rel, an, def->raw_default, to.atttypid, to.atttypmod);
				io->cp1 = format_type_be(to.atttypid);
				io->p2 = (void *) quote_identifier((const char *) io->cp0);
			}
		} else if (op == 41) {
			Node *pt = (Node *) io->p1;
			io->b0 = sift_tbl_is_table(rel);
			io->b1 = IsA(pt, AlterObjectSchemaStmt) && castNode(AlterObjectSchemaStmt, pt)->objectType == OBJECT_TABLE;
			io->b2 = IsA(pt, AlterTableStmt);
		} else if (op == 42)
			sift_tbl_f2_apply_key_order(rel, (SiftF2Store *) io->p1);
		else if (op == 101)
			slot_getallattrs((TupleTableSlot *) io->p1);
		else if (op == 103 && rel && rel->trigdesc)
			io->b0 = rel->trigdesc->trig_insert_before_row || rel->trigdesc->trig_insert_after_row || rel->trigdesc->trig_insert_instead_row;
		else if (op == 104 && io->a == 0)
			pgstat_count_heap_insert(rel, (int) io->u0);
		else if (op == 104 && io->a == 1)
			pgstat_count_heap_delete(rel);
		else if (op == 104 && io->a == 2)
			pgstat_count_heap_update(rel, io->b0, false);
		else if (op == 104)
			pgstat_count_heap_scan(rel);
		else if (op == 105) {
			uint64 got = 0;
			io->u2 = sift_lease_take(SIFT_LEASE_VBLOCK, &rel->rd_locator, io->u0, io->u1, (SiftLeaseGrow) io->p1, io->p2, &got);
			io->u1 = got;
		} else if (op == 106) {
			bool fn = false;
			MinimalTuple nr = io->p1 ? sift_tbl_detoast_slot_tuple(rel, (TupleTableSlot *) io->p1, &fn) : NULL;
			HeapTuple ot = io->p2 ? sift_tbl_slot_old_key(rel, (TupleTableSlot *) io->p2) : NULL;
			sift_tbl_log_key(rel, (SiftTblOp) io->a, nr, ot);
			if (fn)
				pfree(nr);
			if (ot)
				heap_freetuple(ot);
		} else if (op == 107)
			io->p1 = MakeSingleTupleTableSlot(RelationGetDescr(rel), io->b0 ? sift_f2_slot_ops() : &TTSOpsVirtual);
		else if (op == 109) {
			Form_pg_attribute at = TupleDescAttr(RelationGetDescr(rel), (int) io->a - 1);
			if (io->b1 || io->b2)
				io->b0 = io->b1 == io->b2;
			else if (at->attlen == -1) {
				struct varlena *da = PG_DETOAST_DATUM((Datum) io->u0), *db = PG_DETOAST_DATUM((Datum) io->u1);
				io->b0 = datumIsEqual(PointerGetDatum(da), PointerGetDatum(db), false, -1);
				if ((Datum) da != (Datum) io->u0)
					pfree(da);
				if ((Datum) db != (Datum) io->u1)
					pfree(db);
			} else
				io->b0 = datumIsEqual((Datum) io->u0, (Datum) io->u1, at->attbyval, at->attlen);
		} else if (op == 110)
			sift_f2_cell_of_datum((const SiftF2Store *) io->cp0, TupleDescAttr(io->p1 ? ((TupleTableSlot *) io->p1)->tts_tupleDescriptor : RelationGetDescr(rel), (int) io->a - 1), (Datum) io->u0, CurrentMemoryContext, false, (SiftCell *) io->p2);
		else if (op == 113) {
			RelationIncrementReferenceCount(rel);
			if (io->a & SO_TYPE_SEQSCAN)
				pgstat_count_heap_scan(rel);
			io->p2 = (io->a & SO_TYPE_ANALYZE) ? GetActiveSnapshot() : io->p1;
		} else if (op == 114) {
			F2ScanShell *sh = (F2ScanShell *) io->p1;
			sift_end_bitmap_scan(&sh->base);
			if (io->a == 2) {
				if (sh->base.rs_flags & SO_TEMP_SNAPSHOT)
					UnregisterSnapshot(sh->base.rs_snapshot);
				RelationDecrementReferenceCount(sh->base.rs_rd);
			}
		} else if (op == 115) {
			SiftTblF2Parallel *par = (SiftTblF2Parallel *) io->p1;
			sift_set_phs_rel(&par->base, rel);
			par->base.phs_syncscan = false;
			LWLockInitialize(&par->lock, sift_tranche_shared("sift table scan"));
		} else if (op == 116)
			io->a = sift_read_stream_next_block((ReadStream *) io->p1);
		else if (op == 118) {
			TupleTableSlot *sl = (TupleTableSlot *) io->p1;
			TupleDesc desc = sl->tts_tupleDescriptor;
			if (io->a == 0) {
				io->b0 = desc != RelationGetDescr(rel);
				io->b = (uint32) desc->natts;
			} else if (io->a == 1)
				io->b0 = TupleDescAttr(desc, (int) io->b - 1)->atthasmissing;
			else
				sl->tts_values[io->b - 1] = getmissingattr(desc, (int) io->b, &sl->tts_isnull[io->b - 1]);
		} else if (op == 120)
			io->p2 = io->a == 0 ? sift_f2_gbuf_load(rel, (SiftF2Store *) io->p2, (SiftF2PartPin *) io->p3, io->b) : sift_f2_gbuf_open_sliced(rel, (SiftF2Store *) io->p2, (SiftF2PartPin *) io->p3, io->b, (MemoryContext) io->p4);
		else if (op == 123 && io->a == 0)
			io->b0 = sift_granule_str_codes(&((const SiftF2GranuleBuf *) io->cp0)->view, (int) io->b, (uint32 *) io->p1, (bool *) io->p2, (SiftGranuleDict *) io->p3);
		else if (op == 123 && io->a == 2)
			io->p1 = (void *) sift_part_dict_load(rel, (const SiftPart *) io->cp0, (int) io->b, SIFT_DICT_KIND_STR);
		else if (op == 123 && io->a == 3)
			io->p2 = sift_dict_pred_prepare((const SiftColPred *) io->cp0, ((const SiftPartDict *) io->cp1)->n, ((const SiftPartDict *) io->cp1)->off, ((const SiftPartDict *) io->cp1)->bytes);
		else if (op == 124 && io->a == 0)
			io->b0 = IsolationIsSerializable() && CheckForSerializableConflictOutNeeded(rel, (Snapshot) io->p1);
		else if (op == 124 && io->a == 1)
			CheckForSerializableConflictOut(rel, (TransactionId) io->u0, (Snapshot) io->p1);
		else if (op == 124 && io->a == 2 && IsolationIsSerializable())
			PredicateLockRelation(rel, (Snapshot) io->p1);
		else if (op == 124 && io->a == 3 && IsolationIsSerializable())
			PredicateLockPage(rel, (BlockNumber) (io->u0 >> 16), (Snapshot) io->p1);
		else if (op == 124 && io->a == 4)
			CheckForSerializableConflictIn(rel, NULL, (BlockNumber) (io->u0 >> 16));
		else if (op == 125)
			io->p2 = io->a == 0 ? (void *) sift_f2_gbuf_hold((SiftF2GranuleBuf *) io->p1) : io->a == 1 ? (void *) sift_f2_pin_hold((SiftF2PartPin *) io->p1) : (void *) sift_f2_gbuf_hold_ref((SiftF2GranuleBuf *) io->p1);
		else if (op == 126) {
			HeapTuple tup = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) io->a));
			io->b0 = !HeapTupleIsValid(tup);
			if (!io->b0) {
				io->b0 = ((Form_pg_class) GETSTRUCT(tup))->relfilenode != (RelFileNumber) io->b;
				ReleaseSysCache(tup);
			}
		} else if (op == 127) {
			SiftShmIndexMeta peek = sift_col_meta_shm(rel, (const SiftColMetaPageData *) io->cp0);
			io->u0 = peek.vm_total_vblocks;
			io->a = peek.vm_all_visible_vblocks;
			io->b = peek.vm_all_frozen_vblocks;
		} else if (op == 128)
			io->i0 = (int64) sift_pd_lock_page(rel, io->a, io->b, SIFT_BUF_LOCK_SHARE);
		else if (op == 129)
			io->p3 = io->a == 3 ? (void *) sift_f2_gbuf_load_lazy(rel, (SiftF2Store *) io->p1, (SiftF2PartPin *) io->p2, io->b, CurrentMemoryContext) : (void *) sift_mem_allocset_create((MemoryContext) io->p1, (const char *) io->p2);
		else if (op == 130 && io->a == 1) {
			sift_require_writable("sift.upgrade_table()");
			io->p1 = sift_open_target((Oid) io->b, AccessExclusiveLock, ACL_MAINTAIN);
			sift_tbl_require((Relation) io->p1);
		} else if (op == 130 && io->a == 2) {
			SiftMetaPeek p = sift_meta_peek_format(rel);
			io->u0 = ((uint64) (uint32) p.status << 32) | (uint64) p.major;
		} else if (op == 130 && io->a == 3)
			io->u0 = (uint64) sift_meta_resolve_major(rel);
		else if (op == 130 && io->a == 7) {
			char pers = rel->rd_rel->relpersistence;
			TransactionId oldest = (TransactionId) io->u0;
			double rows = 0;
			sift_tbl_push_new_format(SIFT_FORMAT2_MAJOR);
			PG_TRY();
			{
				Oid nid = make_new_heap((Oid) io->b, rel->rd_rel->reltablespace, rel->rd_rel->relam, pers, AccessExclusiveLock);
				Relation nr = table_open(nid, AccessExclusiveLock);
				rows = sift_tbl_f2_rewrite_rows(rel, nr, oldest);
				table_close(nr, NoLock);
				table_close(rel, NoLock);
				finish_heap_swap((Oid) io->b, nid, false, false, false, true, SIFT_HEAP_SWAP_REINDEX_ARG oldest, GetOldestMultiXactId(), pers);
			}
			PG_FINALLY();
			{
				sift_tbl_pop_new_format();
			}
			PG_END_TRY();
			memcpy(&io->u0, &rows, sizeof(rows));
		} else if (op == 131 && io->a == 1)
			io->u0 = (uint64) RelationGetDescr(rel)->natts;
		else if (op == 131 && io->a == 2) {
			Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), (int) io->b - 1);
			io->u0 = (att->attisdropped ? 1u : 0u) | (att->atthasmissing ? 2u : 0u) | (sift_f2_attr_has_leaf(att) ? 4u : 0u) | ((att->atttypid == JSONBOID || sift_shred_array_elem_ok(get_element_type(att->atttypid))) ? 8u : 0u) | (((uint64) (uint32) sift_f2_kind_of_attribute(att)) << 8);
			if (io->p3)
				*(const char **) io->p3 = NameStr(att->attname);
		} else if (op == 131 && io->a == 3) {
			TupleDesc d = RelationGetDescr(rel);
			Form_pg_attribute at = TupleDescAttr(d, (int) io->b - 1);
			Datum val = getmissingattr(d, (int) io->b, &io->b0);
			if (!io->b0) {
				if (io->c)
					val = datumCopy(val, at->attbyval, at->attlen);
				sift_f2_cell_of_datum((const SiftF2Store *) io->p1, at, val, (MemoryContext) io->p2, false, (SiftCell *) io->p3);
			}
			io->u0 = (uint64) val;
		} else if (op == 131 && io->a == 5) {
			Oid nsp = get_namespace_oid("sift", true), roid = OidIsValid(nsp) ? get_relname_relid("table_paths", nsp) : InvalidOid;
			if (OidIsValid(roid)) {
				Relation pr = table_open(roid, AccessShareLock);
				ScanKeyData key;
				SysScanDesc scan;
				HeapTuple tup;
				ScanKeyInit(&key, 1, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) io->c));
				scan = systable_beginscan(pr, InvalidOid, false, NULL, 1, &key);
				while (HeapTupleIsValid(tup = systable_getnext(scan))) {
					bool isn;
					Name nm = DatumGetName(heap_getattr(tup, 2, RelationGetDescr(pr), &isn));
					((void (*) (void *, const char *, const char *)) io->p1)(io->p2, NameStr(*nm), TextDatumGetCString(heap_getattr(tup, 3, RelationGetDescr(pr), &isn)));
				}
				systable_endscan(scan);
				table_close(pr, AccessShareLock);
			}
		} else if (op == 131 && io->a == 6)
			sift_tbl_read_rows((Oid) io->b, true, (SiftTblOptionVisit) io->p1, io->p2);
		else if (op == 131 && io->a == 7) {
			TupleDesc d = RelationGetDescr(rel);
			SiftColShredAdapter *sh = sift_col_shred_create_for((MemoryContext) io->p1, d, d->natts, (const char *) io->p2);
			if (io->b)
				sift_col_shred_keep_payloads(sh);
			*(SiftColShredAdapter **) io->p3 = sh;
		} else if (op == 202) {
			TupleTableSlot *s = (TupleTableSlot *) io->p1;
			if (io->a == 1)
				TTSOpsVirtual.clear(s);
			else if (io->a == 2)
				TTSOpsVirtual.materialize(s);
			else if (io->a == 5)
				ExecStoreVirtualTuple(s);
			else if (io->a == 6)
				ExecMaterializeSlot(s);
			else if (io->a == 7)
				io->u0 = (uint64) slot_getattr(s, (int) io->b, &io->b0);
			else if (io->a == 8)
				io->u0 = (uint64) TTSOpsVirtual.getsysattr(s, (int) io->b, &io->b0);
		} else if (op == 203) {
			Form_pg_attribute a = io->b == 8 ? TupleDescAttr(RelationGetDescr(rel), (int) io->a - 1) : io->p1 ? (Form_pg_attribute) io->p1 : TupleDescAttr(((TupleTableSlot *) io->p2)->tts_tupleDescriptor, (int) io->a - 1);
			if (io->b >= 8)
				io->p1 = a;
			else if (io->b == 2) {
				io->b0 = sift_f2_attr_bare_bytes(a);
				if (io->b0)
					io->u0 = (uint64) sift_f2_bare_datum(a, (const char *) io->cp1, io->c, (MemoryContext) io->p3);
			} else if (io->b == 4)
				io->u0 = (uint64) datumCopy((Datum) io->u0, a->attbyval, a->attlen);
		} else if (op == 204) {
			int ch = (int) io->a;
			sift_lazy_granule_load(rel, ((SiftF2GranuleBuf *) io->p1)->lazy, &ch, 1);
		} else if (op == 205) {
			io->p1 = GetActiveSnapshot();
			io->a = GetCurrentCommandId(false);
			io->b1 = IsolationIsSerializable();
		} else if (op == 207 && io->a == 1)
			RelationClose((Relation) io->p1);
		else if (op == 207)
			io->p1 = io->a == 0 ? (void *) sift_relation_get(io->b) : io->a == 2 ? (void *) GlobalVisTestFor(rel) : io->a == 3 ? (void *) GetMemoryChunkContext(io->p2) : io->a == 5 ? (void *) SnapshotSelf : (void *) SnapshotAny;
		else if (op == 210 && io->a == 0) {
			TidStore *ts = TidStoreCreateLocal((Size) io->u0, true);
			sift_rs_f2_vac_batch_drain(io->p4, MaxHeapTuplesPerPage, f2_vc_emit_blk_cb, ts);
			io->p1 = ts;
		} else if (op == 210 && io->a == 1) {
			F2ReapCtx rp = {.ts = (TidStore *) io->p4, .prep = (const SiftVmOrphanPrep *) io->cp0, .batch = (SiftVacOrphanBatch *) io->p3};
			f2_idx_bulk_del(rel, (Relation) io->p1, (BufferAccessStrategy) io->cp1, (IndexBulkDeleteResult **) io->p2, &rp);
		} else if (op == 210)
			TidStoreDestroy((TidStore *) io->p1);
		else if (op == 211) {
			const struct VacuumParams *params = (const struct VacuumParams *) io->cp0;
			struct VacuumCutoffs *cut = (struct VacuumCutoffs *) io->p1;
			io->b0 = vacuum_get_cutoffs(rel, params, cut);
			io->a = cut->OldestXmin;
			io->b = cut->FreezeLimit;
			io->c = cut->OldestMxact;
			io->b1 = VacuumFailsafeActive || vacuum_xid_failsafe_check(cut);
			io->b2 = (params->options & VACOPT_VERBOSE) != 0;
			io->u0 = ((uint64) (params->truncate == VACOPTVALUE_ENABLED)) | (((uint64) (params->index_cleanup == VACOPTVALUE_DISABLED)) << 1);
		} else if (op == 212) {
			VacuumFailsafeActive = io->b0;
			if (io->b0)
				VacuumCostActive = false;
			else if (!io->b1)
				VacuumUpdateCosts();
		} else if (op == 213 && io->b0) {
			int ni = 0;
			Relation *idxs = NULL;
			vac_open_indexes(rel, RowExclusiveLock, &ni, &idxs);
			io->a = (uint32) ni;
			io->p1 = idxs;
			io->p2 = palloc0(sizeof(IndexBulkDeleteResult *) * Max(ni, 1));
		} else if (op == 213)
			vac_close_indexes((int) io->a, (Relation *) io->p1, NoLock);
		else if (op == 214) {
			IndexVacuumInfo iv = {.index = (Relation) io->p1, .heaprel = rel, .estimated_count = true, .message_level = DEBUG2, .strategy = (BufferAccessStrategy) io->cp0, .num_heap_tuples = (double) io->u0};
			IndexBulkDeleteResult **slot = (IndexBulkDeleteResult **) io->p2;
			*slot = index_vacuum_cleanup(&iv, *slot);
		} else if (op == 216 && io->b0)
			io->b1 = ConditionalLockRelation(rel, AccessExclusiveLock);
		else if (op == 216)
			UnlockRelation(rel, AccessExclusiveLock);
		else if (op == 217) {
			Form_pg_class fm = rel->rd_rel;
			bool fz = false, mz = false, mp = MultiXactIdIsValid(io->c) && MultiXactIdPrecedes(fm->relminmxid, io->c);
			if (!io->b0 || sift_rs_f2_vac_relstats_dirty(fm->relpages, fm->reltuples, fm->relallvisible, sift_class_relallfrozen(fm), fm->relfrozenxid, io->a, (double) io->u0, (uint32) io->u1, (uint32) (io->u1 >> 32), PG_VERSION_NUM >= 180000, io->b, io->c, mp))
				sift_vac_update_relstats(rel, io->b0 ? io->a : fm->relpages, io->b0 ? (double) io->u0 : fm->reltuples, io->b0 ? (uint32) io->u1 : fm->relallvisible, io->b0 ? (uint32) (io->u1 >> 32) : sift_class_relallfrozen(fm), fm->relhasindex, io->b, io->c, &fz, &mz, false);
			if (io->b0)
				sift_pgstat_report_vacuum(rel, (PgStat_Counter) io->u0, (PgStat_Counter) io->u2, GetCurrentTimestamp());
		} else if (op == 218 && io->a == 1)
			sift_f2_vacuum_progress_total(rel);
		else if (op == 218 && io->a == 5)
			pgstat_progress_update_param(PROGRESS_VACUUM_HEAP_BLKS_VACUUMED, io->i0);
		else if (op == 218 && io->a == 7)
			sift_f2_table_trace_begin((SiftF2TableTrace *) io->p1, rel);
		else if (op == 218 && io->a == 8)
			sift_f2_say_table_vacuum((SiftF2TableTrace *) io->p1, rel, (int) io->b, io->u0, (int) io->c, (double) io->u1, (double) io->u2);
		else if (op == 219)
			io->p1 = sift_manifest_publish_lock(rel, LW_SHARED).lock;
		else if (op == 220)
			io->b0 = io->a == 1 ? XidInMVCCSnapshot(io->b, (Snapshot) io->p1) : TransactionIdDidAbort(io->b);
		else if (op == 221) {
			if (io->a == 1) {
				LOCKTAG tag;
				if (!f2_vm_rel_reg) {
					RegisterResourceReleaseCallback(f2_vmc_rel_cb, NULL);
					f2_vm_rel_reg = true;
				}
				SET_LOCKTAG_PAGE(tag, rel->rd_lockInfo.lockRelId.dbId, rel->rd_lockInfo.lockRelId.relId, SIFT_VM_LOCK_BASE + io->b);
				io->b0 = !LockHeldByMe(&tag, ShareLock, false);
				if (io->b0)
					LockPage(rel, SIFT_VM_LOCK_BASE + io->b, ShareLock);
			} else if (io->a == 3 || io->a == 4) {
				RelationGetSmgr(rel)->smgr_cached_nblocks[VISIBILITYMAP_FORKNUM] = InvalidBlockNumber;
				if (io->a == 3) {
					Buffer vmbuf = InvalidBuffer;
					if (visibilitymap_get_status(rel, (BlockNumber) io->u0, &vmbuf) != 0)
						(void) sift_vm_apply_clear(rel, vmbuf, (BlockNumber) io->u0);
					if (BufferIsValid(vmbuf))
						ReleaseBuffer(vmbuf);
				}
			} else if (io->a == 5) {
				Buffer *vmbuf = (Buffer *) io->p1;
				CHECK_FOR_INTERRUPTS();
				(void) visibilitymap_get_status(rel, (BlockNumber) io->u0, vmbuf);
				io->b0 = BufferIsValid(*vmbuf);
				if (io->b0)
					sift_vm_apply_clear_words(rel, *vmbuf, (const uint64 *) io->cp0);
			} else if (io->a == 6 && BufferIsValid(*(Buffer *) io->p1))
				ReleaseBuffer(*(Buffer *) io->p1);
			else if (io->a == 7) {
				Buffer *vb = (Buffer *) io->p1;
				*vb = InvalidBuffer;
				(void) visibilitymap_get_status(rel, (BlockNumber) io->u0, vb);
				io->b0 = BufferIsValid(*vb);
				if (io->b0)
					*(Page *) io->p2 = BufferGetPage(*vb);
			} else if (io->a == 8)
				io->b0 = ConditionalLockPage(rel, SIFT_VM_LOCK_BASE + io->b, ExclusiveLock);
			else if (io->a == 9)
				UnlockPage(rel, SIFT_VM_LOCK_BASE + io->b, ExclusiveLock);
			else if (io->a == 10) {
				Buffer vb = InvalidBuffer;
				visibilitymap_pin(rel, (BlockNumber) io->u0, &vb);
				(void) sift_vm_apply_set(rel, vb, (uint8) io->u1, io->b, (const uint16 *) io->cp0, (const uint64 *) io->cp1, (int) io->c);
				ReleaseBuffer(vb);
			} else if (io->a == 11) {
				BlockNumber av = 0, af = 0;
				visibilitymap_count(rel, &av, &af);
				io->u2 = ((uint64) af << 32) | (uint64) av;
			} else if (io->a == 12) {
				F2ReapCtx rp = {.check = (bool (*) (const void *, const ItemPointerData *)) io->cp0, .ctx = io->cp1, .batch = (SiftVacOrphanBatch *) io->p2};
				f2_idx_bulk_del(rel, (Relation) io->p1, (BufferAccessStrategy) (uintptr_t) io->u0, (IndexBulkDeleteResult **) (uintptr_t) io->u1, &rp);
			} else if (io->a == 13)
				ereport(WARNING, (errmsg("the visibility map of \"%s\" is left as it was: the parts take more memory than this VACUUM has", RelationGetRelationName(rel)), errhint("Raise maintenance_work_mem.")));
			else if (io->a == 14)
				io->u2 = (uint64) GetOldestNonRemovableTransactionId(rel);
		} else if (op == 231) {
			io->u1 = TransamVariables->xactCompletionCount;
			io->u2 = sift_xlog_pages_written;
			io->a = (uint32) GetCurrentTransactionNestLevel();
			io->c = InterruptHoldoffCount;
			io->b0 = IsolationIsSerializable();
			io->i0 = (int64) TransactionXmin;
		} else if (op == 232) {
#ifdef SIFT_TESTING
			if (io->a == 2)
				io->b0 = sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, (const char *) io->cp0) != NULL;
			else if (io->a == 3)
				sift_shm_manifest_test_postwal_fault();
			else if (io->a == 4) {
				static const SiftResourceId ids[] = {
					sift_resource_id(table_delta_lookup, col_delta_index_pages_visits, count), sift_resource_id(table_delta_lookup, col_delta_point_visits, count), sift_resource_id(table_delta_maintenance, col_delta_fold_gens_visits, count), sift_resource_id(col_granule_refresh, fold_idx_part_digest_visits, count),
					sift_resource_id(col_granule_refresh, fold_idx_state_visits, count), sift_resource_id(col_granule_refresh, fold_state_visits, count), sift_resource_id(col_granule_refresh, fold_part_digest_visits, count), sift_resource_id(table_delta_maintenance, fold_value_visits, count),
					sift_resource_id(table_delta_maintenance, carry_plan_visits, count), sift_resource_id(table_delta_maintenance, fold_page_visits, count), sift_resource_id(col_derived_inputs, directory_format_visits, count), sift_resource_id(col_derived_inputs, directory_add_visits, count),
					sift_resource_id(table_delta_lookup, build_run_visits, count), sift_resource_id(table_delta_lookup, matches_visits, count), sift_resource_id(table_delta_lookup, visit_page_visits, count), sift_resource_id(table_delta_lookup, visit_page_records, count),
					sift_resource_id(table_delta_lookup, visit_page_batches_skipped, count), sift_resource_id(table_delta_lookup, visit_page_granule_records, count), sift_resource_id(col_stage_update, flush_part_visits, count), sift_resource_id(col_preagg_overlay, stage_visits, count),
					sift_resource_id(col_delta_snapshot, subxact_visits, count), sift_resource_id(col_preagg_overlay, flush_visits, count), sift_resource_id(table_delta_maintenance, replace_segment_visits, count),
					sift_resource_id(table_visibility_probe, pd_pages_visits, count), sift_resource_id(table_visibility_probe, pd_next_visits, count), sift_resource_id(table_delta_maintenance, fold_store_new_visits, count), sift_resource_id(table_delta_maintenance, fold_store_free_visits, count), sift_resource_id(table_delta_maintenance, fold_lower_visits, count), sift_resource_id(table_delta_maintenance, fold_split_visits, count), sift_resource_id(col_derived_inputs, directory_widen_visits, count),
				};
				if (io->b < lengthof(ids))
					sift_phase_visit(ids[io->b]);
			}
#endif
			if (io->a == 5 && io->b == 0)
				SIFT_CRASH_POINT(f2_col_delta_post_append_pre_commit);
			else if (io->a == 5)
				SIFT_CRASH_POINT(f2_col_delta_fold_pre_p2);
			else if (io->a == 6 && io->b == 0)
				SIFT_CORRUPT(rel, "%s", (const char *) io->cp0);
			else if (io->a == 6 && io->b == 1)
				SIFT_DAMAGE_OTHER_DATA(errmsg("%s", (const char *) io->cp0));
			else if (io->a == 6 && io->b == 2)
				SIFT_INVARIANT(false, "%s", (const char *) io->cp0);
			else if (io->a == 6 && io->b == 3)
				ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE), errmsg("sift table \"%s\": %s", RelationGetRelationName(rel), (const char *) io->cp0)));
			else if (io->a == 6)
				ereport(ERROR, (errcode(io->b == 4 ? ERRCODE_NO_DATA_FOUND : ERRCODE_DISK_FULL), errmsg(io->b == 4 ? "%s" : "sift test: %s", (const char *) io->cp0)));
		} else if (op == 234 && io->a == 0) {
			Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), (int) io->b - 1);
			Datum d = ((TupleTableSlot *) io->p1)->tts_values[io->b - 1];
			io->b1 = att->attlen <= 0 && (att->attlen == -1 ? toast_raw_datum_size(d) > SIFT_COL_DELTA_MAX_PAYLOAD : strlen(DatumGetCString(d)) + 1 > SIFT_COL_DELTA_MAX_PAYLOAD);
			if (io->b0 && !io->b1)
				sift_f2_cell_of_datum((const SiftF2Store *) io->cp0, att, d, CurrentMemoryContext, false, (SiftCell *) io->p2);
		} else if (op == 234)
			io->b0 = rel->trigdesc && (rel->trigdesc->trig_update_after_row || rel->trigdesc->trig_update_old_table || rel->trigdesc->trig_update_new_table);
		else if (op == 236) {
			F2CdFbCtx *fb = (F2CdFbCtx *) io->p1;
			if (io->a == 0) {
				fb = palloc0(sizeof(*fb));
				fb->es = CreateExecutorState();
				fb->rri = makeNode(ResultRelInfo);
				fb->fs = (TupleTableSlot *) io->p2;
				fb->vs = (TupleTableSlot *) io->p3;
				InitResultRelInfo(fb->rri, rel, 1, NULL, 0);
				ExecOpenIndices(fb->rri, false);
				io->p1 = fb;
			} else if (io->a == 2 && fb->rri->ri_NumIndices > 0)
				list_free(sift_exec_insert_index_tuples(fb->rri, fb->vs, fb->es, false, false, NULL, NIL, false));
			else if (io->a == 4) {
				io->p2 = fb->rri->ri_IndexRelationDescs;
				io->b = (uint32) fb->rri->ri_NumIndices;
			} else if (io->a == 5) {
				ExecCloseIndices(fb->rri);
				FreeExecutorState(fb->es);
				io->p2 = fb->fs;
				io->p3 = fb->vs;
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

/* 3. Thin SIFT_TESTING SQL Trampolines (delegating orchestration to Rust) */
#ifdef SIFT_TESTING
extern SiftStatus sift_rs_test_vm_lease_fill(int n, int *out, SiftErrBuf *err);
extern SiftStatus sift_rs_test_locate_ref(Oid oid, uint64 tid, bool *found, SiftErrBuf *err);
extern SiftStatus sift_rs_test_set_next_vblock(Oid oid, uint64 vb, SiftErrBuf *err);
extern SiftStatus sift_rs_test_delta_maintenance(Oid oid, bool gc, int64 *bytes, SiftErrBuf *err);
extern SiftStatus sift_rs_test_filter_pages_run(Relation rel, Snapshot s, const Size *pages, int np, int n, int64 *growth, SiftErrBuf *err);
extern uint64 sift_rs_test_maint_budgeted_vm_seed(Relation rel, int32 budget, uint64 *oldest_out);
extern SiftStatus sift_rs_test_maint_budgeted_vm_body(Relation rel, uint64 oldest, int64 *removed, bool *incomplete, SiftErrBuf *err);
extern void sift_rs_test_plan_index_run(Relation idx, IndexScanDesc scan, IndexScanDesc probe, Size bytes, Size ref_size, char *out, Size cap);
extern SiftStatus sift_rs_test_plan_table_run(Relation rel, Snapshot s, Size bytes, Size ref_size, char *out, Size cap, SiftErrBuf *err);
extern SiftStatus sift_rs_test_vm_lease_floor(Oid oid, int64 next_vb, int64 *out, SiftErrBuf *err);
extern void sift_rs_test_scan_work_fmt(char *buf, Size cap);
extern SiftStatus sift_rs_test_tbl_par_scan_run(Oid oid, const char *step, int64 pw, int64 *out, SiftErrBuf *err);
extern int64 sift_rs_test_f2_gcache_refs(void);
extern int64 sift_rs_test_chain_cache_pages(void);
extern int64 sift_rs_test_f2_cd_reads(void);
extern int64 sift_rs_test_cd_reencodes(void);
extern int64 sift_rs_test_cd_partlist_reads(void);
extern void sift_tbl_test_rowlock_stats_run(int64 *t, int64 *c, int64 *co);
extern int64 sift_tbl_test_rowlock_flag_count(uint16 flag);
#define F2_TEST_I64(fn, target) PG_FUNCTION_INFO_V1(fn); Datum fn(PG_FUNCTION_ARGS) { PG_RETURN_INT64(target); }
#define F2_TEST_FN(fn) PG_FUNCTION_INFO_V1(fn); Datum fn(PG_FUNCTION_ARGS)
#define F2_TEST_RS_I64(fn, call) F2_TEST_FN(fn) { int64 out = 0; SIFT_RS_CALL(NULL, call); PG_RETURN_INT64(out); }
F2_TEST_I64(sift_test_f2_gcache_refs, sift_rs_test_f2_gcache_refs())
F2_TEST_I64(sift_test_chain_cache_pages, sift_rs_test_chain_cache_pages())
F2_TEST_I64(sift_test_f2_cd_reads, sift_rs_test_f2_cd_reads())
F2_TEST_I64(sift_test_col_delta_reencodes, sift_rs_test_cd_reencodes())
F2_TEST_I64(sift_test_col_delta_partlist_reads, sift_rs_test_cd_partlist_reads())
F2_TEST_I64(sift_test_rowlock_staged, sift_tbl_test_rowlock_flag_count(SIFT_ROWLOCK_STAGED_INSERT))
F2_TEST_I64(sift_test_rowlock_prepared, sift_tbl_test_rowlock_flag_count(SIFT_ROWLOCK_PREPARE_HELD))
F2_TEST_I64(sift_test_vm_horizon_xid, sift_vm_horizon_xid(FullTransactionIdFromU64((uint64) PG_GETARG_INT64(0)), FullTransactionIdFromU64((uint64) PG_GETARG_INT64(1))))
F2_TEST_RS_I64(sift_test_vm_lease_floor, sift_rs_test_vm_lease_floor(PG_GETARG_OID(0), PG_GETARG_INT64(1), &out, &_sift_eb))
F2_TEST_RS_I64(sift_test_tbl_par_scan, sift_rs_test_tbl_par_scan_run(PG_GETARG_OID(0), text_to_cstring(PG_GETARG_TEXT_PP(1)), sift_f2_plan_window(), &out, &_sift_eb))
F2_TEST_RS_I64(sift_test_delta_maintenance, sift_rs_test_delta_maintenance(PG_GETARG_OID(0), PG_GETARG_BOOL(1), &out, &_sift_eb))
F2_TEST_FN(sift_test_tbl_set_next_vblock) {
	SIFT_RS_CALL(NULL, sift_rs_test_set_next_vblock(PG_GETARG_OID(0), (uint64) PG_GETARG_INT64(1), &_sift_eb));
	PG_RETURN_VOID();
}
F2_TEST_FN(sift_test_vm_lease_fill) {
	int out = 0;
	SIFT_RS_CALL(NULL, sift_rs_test_vm_lease_fill(PG_GETARG_INT32(0), &out, &_sift_eb));
	PG_RETURN_INT32(out);
}
F2_TEST_FN(sift_test_f2_locate_ref) {
	bool f = false;
	SIFT_RS_CALL(NULL, sift_rs_test_locate_ref(PG_GETARG_OID(0), sift_tbl_tid_pack((ItemPointer) PG_GETARG_POINTER(1)), &f, &_sift_eb));
	PG_RETURN_BOOL(f);
}
F2_TEST_FN(sift_test_tbl_scan_work) {
	char buf[256];
	sift_rs_test_scan_work_fmt(buf, sizeof(buf));
	PG_RETURN_TEXT_P(cstring_to_text(buf));
}
F2_TEST_FN(sift_test_f2_filter_pages) {
	Relation rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	Datum *pages;
	int npages;
	int64 growth = 0;
	deconstruct_array_builtin(PG_GETARG_ARRAYTYPE_P(1), TIDOID, &pages, NULL, &npages);
	SIFT_RS_CALL(rel, sift_rs_test_filter_pages_run(rel, GetActiveSnapshot(), (const Size *) pages, npages, PG_GETARG_INT32(2), &growth, &_sift_eb));
	relation_close(rel, AccessShareLock);
	PG_RETURN_INT64(growth);
}
F2_TEST_FN(sift_test_vm_redo_set) {
	bytea *data = PG_GETARG_BYTEA_PP(0);
	DecodedXLogRecord rec = {.max_block_id = -1, .main_data = (char *) VARDATA_ANY(data), .main_data_len = VARSIZE_ANY_EXHDR(data)};
	XLogReaderState rdr = {.record = &rec};
	rec.header.xl_info = SIFT_XLOG_VM_SET;
	sift_vm_redo_test(&rdr);
	PG_RETURN_VOID();
}
F2_TEST_FN(sift_test_maint_budgeted_vm) {
	Relation rel = sift_open_target(PG_GETARG_OID(0), ShareUpdateExclusiveLock, ACL_MAINTAIN);
	uint64 oldest = 0, seed = sift_rs_test_maint_budgeted_vm_seed(rel, PG_GETARG_INT32(1), &oldest);
	int64 removed = 0;
	bool inc = false, nulls[2] = {0};
	Datum result[2];
	(void) sift_maint_step_begin();
	pgWalUsage.wal_bytes += seed;
	PG_TRY();
	{
		SIFT_RS_CALL(rel, sift_rs_test_maint_budgeted_vm_body(rel, oldest, &removed, &inc, &_sift_eb));
	}
	PG_FINALLY();
	{
		sift_maint_step_end();
		pgWalUsage.wal_bytes -= seed;
	}
	PG_END_TRY();
	relation_close(rel, NoLock);
	result[0] = BoolGetDatum(inc);
	result[1] = Int64GetDatum(removed);
	return sift_result_row(fcinfo, result, nulls);
}
F2_TEST_FN(sift_test_f2_wait_meta_cleanup) {
	Relation r = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	Buffer b;
	sift_tbl_require(r);
	b = sift_blk_pin(r, SIFT_METAPAGE_BLKNO);
	LockBufferForCleanup(b);
	UnlockReleaseBuffer(b);
	relation_close(r, AccessShareLock);
	PG_RETURN_BOOL(true);
}
F2_TEST_FN(sift_test_plan_pages) {
	Oid oid = sift_rel_must_exist(PG_GETARG_OID(0));
	Size bytes = PG_GETARG_INT32(1);
	Snapshot snap = GetActiveSnapshot();
	char buf[128];
	if (get_rel_relkind(oid) == RELKIND_INDEX) {
		Relation index = index_open(oid, AccessShareLock), heap = table_open(index->rd_index->indrelid, AccessShareLock);
		IndexScanDesc scan = sift_index_beginscan(heap, index, snap, 0), probe = sift_index_beginscan(heap, index, snap, 0);
		index_rescan(scan, NULL, 0, NULL, 0);
		index_rescan(probe, NULL, 0, NULL, 0);
		sift_rs_test_plan_index_run(index, scan, probe, bytes, sizeof(SiftParPartRef), buf, sizeof(buf));
		index_endscan(probe);
		index_endscan(scan);
		table_close(heap, AccessShareLock);
		index_close(index, AccessShareLock);
	} else {
		Relation rel = table_open(oid, AccessShareLock);
		SIFT_RS_CALL(rel, sift_rs_test_plan_table_run(rel, snap, bytes, sizeof(SiftParPartRef), buf, sizeof(buf), &_sift_eb));
		table_close(rel, AccessShareLock);
	}
	PG_RETURN_TEXT_P(cstring_to_text(buf));
}
F2_TEST_FN(sift_test_rowlock_stats) {
	int64 t = 0, c = 0, co = 0;
	Datum v[3];
	bool n[3] = {false};
	sift_tbl_test_rowlock_stats_run(&t, &c, &co);
	v[0] = Int64GetDatum(t);
	v[1] = Int64GetDatum(c);
	v[2] = Int64GetDatum(co);
	return sift_result_row(fcinfo, v, n);
}
#endif

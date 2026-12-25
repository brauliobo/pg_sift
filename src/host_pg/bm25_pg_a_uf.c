/*
 * host_pg/bm25_pg_a_uf.c - Thin PG leaf primitives for BM25 unique checks and
 * SQL/planner functions (Rust `r3_bm25_ffi::pg_a::{unique,funcs}`).
 */
#include "host_pg/bm25_pg_a.h"
#include "access/genam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/tableam.h"
#include "catalog/index.h"
#include "catalog/pg_index.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_type_d.h"
#include "funcapi.h"
#include "mb/pg_wchar.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/supportnodes.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "storage/lmgr.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/rls.h"
#include "utils/selfuncs.h"
#include "utils/typcache.h"
#include "bm25/doc.h"
#include "bm25/estimate.h"
#include "bm25/planner/planner.h"
#include "core/f1/lane.h"
#include "core/ops.h"
#include "core/sql/sql.h"
#ifdef SIFT_HAVE_LZ4
#include <lz4.h>
#endif
#ifdef SIFT_HAVE_ZSTD
#include <zstd.h>
#endif

extern bool sift_index_serves(Oid, Oid);

static bool bm25a_same_key(Relation idx, const Datum *a, const bool *an, const Datum *b, const bool *bn)
{
	for (int k = 0; k < IndexRelationGetNumberOfKeyAttributes(idx); k++)
	{
		TypeCacheEntry *tc;
		if (an[k] || bn[k])
		{
			if (an[k] != bn[k])
				return false;
			continue;
		}
		tc = lookup_type_cache(TupleDescAttr(RelationGetDescr(idx), k)->atttypid, TYPECACHE_EQ_OPR_FINFO);
		if (!OidIsValid(tc->eq_opr))
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("could not identify an equality operator for type %s", format_type_be(tc->type_id))));
		if (!DatumGetBool(FunctionCall2Coll(&tc->eq_opr_finfo, idx->rd_indcollation[k], a[k], b[k])))
			return false;
	}
	return true;
}

SiftStatus bm25a_leaf_uniq(int op, Bm25aCall *a, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 0)
		{
			Relation h = a->p[0], idx = a->p[1];
			IndexInfo *ii = BuildIndexInfo(idx);
			EState *es = CreateExecutorState();
			a->p[2] = ii;
			a->p[3] = es;
			a->p[4] = a->b[0] ? MakeSingleTupleTableSlot(CreateTupleDescCopyConstr(RelationGetDescr(h)), table_slot_callbacks(h)) : table_slot_create(h, NULL);
			a->p[5] = a->b[0] ? NULL : sift_table_index_fetch_begin(h);
			a->p[6] = ii->ii_Predicate ? ExecPrepareQual(ii->ii_Predicate, es) : NULL;
		}
		else if (op == 1)
		{
			if (a->p[0])
				table_index_fetch_end(a->p[0]);
			ExecDropSingleTupleTableSlot(a->p[1]);
			FreeExecutorState(a->p[2]);
		}
		else if (op == 2)
			a->p[1] = sift_table_index_fetch_begin(a->p[0]);
		else if (op == 3)
		{
			ExecClearTuple(a->p[0]);
			table_index_fetch_end(a->p[1]);
		}
		else if (op == 4)
		{
			SnapshotData dirty;
			ItemPointerData tid;
			Datum rv[INDEX_MAX_KEYS];
			bool rn[INDEX_MAX_KEYS], ag = false, ad = false;
			ExprContext *ec = GetPerTupleExprContext((EState *) a->p[2]);
			InitDirtySnapshot(dirty);
			ItemPointerSet(&tid, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			a->i[0] = 0;
			if (table_index_fetch_tuple(a->p[4], &tid, &dirty, a->p[3], &ag, &ad))
			{
				if (!TransactionIdIsValid(dirty.xmin))
				{
					ResetExprContext(ec);
					ec->ecxt_scantuple = a->p[3];
					if (!a->p[5] || ExecQual(a->p[5], ec))
					{
						FormIndexDatum(a->p[1], a->p[3], a->p[2], rv, rn);
						if (bm25a_same_key(a->p[0], a->p[6], a->p[7], rv, rn))
							a->i[0] = !TransactionIdIsValid(dirty.xmax) ? 1 : 2;
					}
				}
				else
					a->i[0] = 2;
				if (a->i[0] == 2)
				{
					a->u[2] = TransactionIdIsValid(dirty.xmin) ? dirty.xmin : dirty.xmax;
					a->u[3] = dirty.speculativeToken;
				}
			}
		}
		else if (op == 5)
		{
			ItemPointerData lk;
			ItemPointerSet(&lk, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			if (a->b[0])
				UnlockTuple(a->p[0], &lk, ExclusiveLock);
			else
				LockTuple(a->p[0], &lk, ExclusiveLock);
		}
		else if (op == 6)
		{
			ItemPointerData at;
			ItemPointerSet(&at, (BlockNumber) a->u[2], (OffsetNumber) a->u[3]);
			if (a->u[1] != 0)
				SpeculativeInsertionWait((TransactionId) a->u[0], (uint32) a->u[1]);
			else
				XactLockTableWait((TransactionId) a->u[0], a->p[0], &at, XLTW_InsertIndex);
		}
		else if (op == 7)
		{
			Relation h = a->p[0], idx = a->p[1];
			const Datum *vs = a->p[2];
			const bool *ns = a->p[3];
			char *d = NULL;
			if (check_enable_rls(RelationGetRelid(h), InvalidOid, true) != RLS_ENABLED && pg_class_aclcheck(RelationGetRelid(h), GetUserId(), ACL_SELECT) == ACLCHECK_OK)
			{
				StringInfoData cols, vals;
				initStringInfo(&cols);
				initStringInfo(&vals);
				for (int k = 0; k < IndexRelationGetNumberOfKeyAttributes(idx); k++)
				{
					Form_pg_attribute att = TupleDescAttr(RelationGetDescr(idx), k);
					Oid of;
					bool iv;
					appendStringInfo(&cols, "%s%s", k ? ", " : "", NameStr(att->attname));
					if (ns[k])
						appendStringInfo(&vals, "%snull", k ? ", " : "");
					else
					{
						getTypeOutputInfo(att->atttypid, &of, &iv);
						appendStringInfo(&vals, "%s%s", k ? ", " : "", OidOutputFunctionCall(of, vs[k]));
					}
				}
				d = psprintf("(%s)=(%s)", cols.data, vals.data);
				if (strlen(d) > 256)
				{
					d[pg_mbcliplen(d, strlen(d), 256)] = '\0';
					d = psprintf("%s...", d);
				}
			}
			ereport(ERROR, (errcode(ERRCODE_UNIQUE_VIOLATION), a->b[0] ? errmsg("could not create unique index \"%s\"", RelationGetRelationName(idx)) : errmsg("duplicate key value violates unique constraint \"%s\"", RelationGetRelationName(idx)), d ? errdetail(a->b[0] ? "Key %s is duplicated." : "Key %s already exists.", d) : 0, errtableconstraint(h, RelationGetRelationName(idx))));
		}
		else if (op == 8)
		{
			SiftDirSnapshot *dir = sift_dir_read_memo(a->p[0]);
			if (sift_dir_layout_differs(dir, (uint32) a->u[0]))
				sift_lane_layout_error(a->p[0], "analyzer options");
			*(Bm25aDirMeta *) a->p[1] = (Bm25aDirMeta) {dir->version, dir->nsegs, dir->meta.flags, false};
			a->p[2] = dir;
		}
		else if (op == 9)
			*(SiftSegEntry *) a->p[1] = ((const SiftDirSnapshot *) a->p[0])->segs[a->i[0]];
		else if (op == 17)
		{
			SnapshotData dirty;
			ItemPointerData tid;
			bool ag = false, ad = false;
			InitDirtySnapshot(dirty);
			ItemPointerSet(&tid, (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
			a->b[0] = table_index_fetch_tuple(a->p[3], &tid, &dirty, a->p[2], &ag, &ad);
			if (a->b[0])
			{
				ExprContext *ec = GetPerTupleExprContext((EState *) a->p[1]);
				ResetExprContext(ec);
				ec->ecxt_scantuple = a->p[2];
				FormIndexDatum(a->p[0], a->p[2], a->p[1], a->p[4], a->p[5]);
			}
		}
		else if (op == 18)
		{
			const uint64 *ks = a->p[0];
			List *out = NIL;
			for (uint64 i = 0; i < a->u[0]; i++)
			{
				ItemPointer t = palloc(sizeof(ItemPointerData));
				sift_key_to_tid(ks[i], t);
				out = lappend(out, t);
			}
			a->p[1] = out;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

static bool bm25a_conjunct_matches(Node *n, Index varno)
{
	const SiftCatalog *cat = sift_catalog();
	Oid fid = InvalidOid;
	List *args = NIL, *vars;
	if (is_andclause(n) || IsA(n, List))
	{
		foreach_ptr(Node, arg, is_andclause(n) ? ((BoolExpr *) n)->args : (List *) n)
			if (bm25a_conjunct_matches(arg, varno))
				return true;
		return false;
	}
	if (IsA(n, OpExpr))
	{
		set_opfuncid((OpExpr *) n);
		fid = ((OpExpr *) n)->opfuncid;
		args = ((OpExpr *) n)->args;
	}
	else if (IsA(n, FuncExpr))
	{
		fid = ((FuncExpr *) n)->funcid;
		args = ((FuncExpr *) n)->args;
	}
	if (fid != cat->match_func && fid != cat->match_idx_func)
		return false;
	vars = pull_vars_of_level(linitial(args), 0);
	foreach_node(Var, v, vars)
		if (v->varno != varno)
			return false;
	return vars != NIL;
}

SiftStatus bm25a_leaf_funcs(int op, Bm25aCall *a, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 0)
		{
			FunctionCallInfo fc = a->p[0];
			Bm25aFuncArgs *o = a->p[1];
			memset(o, 0, sizeof(*o));
			o->nargs = fc->nargs;
			for (int i = 0; i < Min(fc->nargs, 6); i++)
			{
				o->isnull[i] = fc->args[i].isnull;
				o->vals[i] = fc->args[i].value;
			}
			o->arg0_type = get_fn_expr_argtype(fc->flinfo, 0);
			o->collation = fc->fncollation;
			o->fn_mcxt = fc->flinfo->fn_mcxt;
			o->fn_extra = fc->flinfo->fn_extra;
			o->rsinfo = fc->resultinfo;
			o->arg0_is_const = fc->flinfo->fn_expr && IsA(fc->flinfo->fn_expr, FuncExpr) && list_length(((FuncExpr *) fc->flinfo->fn_expr)->args) >= 1 && IsA(linitial(((FuncExpr *) fc->flinfo->fn_expr)->args), Const);
		}
		else if (op == 1)
			((FunctionCallInfo) a->p[0])->flinfo->fn_extra = a->p[1];
		else if (op == 8)
		{
			FmgrInfo *fi = MemoryContextAllocZero(a->p[0], sizeof(FmgrInfo));
			Oid of;
			bool iv;
			getTypeOutputInfo((Oid) a->u[0], &of, &iv);
			fmgr_info_cxt(of, fi, a->p[0]);
			a->p[1] = fi;
		}
		else if (op == 9)
			a->p[1] = OutputFunctionCall(a->p[0], (Datum) a->u[0]);
		else if (op == 10)
		{
			TypeCacheEntry *tc = lookup_type_cache((Oid) a->u[0], TYPECACHE_EQ_OPR_FINFO);
			if (!OidIsValid(tc->eq_opr))
				ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("could not identify an equality operator for type %s", format_type_be((Oid) a->u[0]))));
			a->b[0] = DatumGetBool(FunctionCall2Coll(&tc->eq_opr_finfo, (Oid) a->u[1], (Datum) a->u[2], (Datum) a->u[3]));
		}
		else if (op == 11)
		{
			const SiftCatalog *cat = sift_catalog();
			Oid fid = (Oid) a->u[0];
			List *args = a->p[0];
			const Query *q = a->p[1];
			a->i[0] = 0;
			if (fid == cat->score_func || fid == cat->max_score_func)
			{
				const Var *v = linitial(args);
				if (q && q->jointree && q->jointree->quals && list_length(q->jointree->fromlist) == 1 && IsA(v, Var) && v->varlevelsup == 0 && v->varattno == SelfItemPointerAttributeNumber)
				{
					const RangeTblRef *only = linitial(q->jointree->fromlist);
					if (IsA(only, RangeTblRef) && only->rtindex == (int) v->varno && v->varno >= 1 && v->varno <= (Index) list_length(q->rtable))
					{
						const RangeTblEntry *rte = rt_fetch(v->varno, q->rtable);
						if (rte->rtekind == RTE_RELATION && rte->tablesample == NULL)
						{
							List *rels = rte->inh ? find_all_inheritors(rte->relid, AccessShareLock, NULL) : list_make1_oid(rte->relid);
							bool ok = !(fid == cat->max_score_func && list_length(rels) > 1);
							foreach_oid(rel, rels)
							{
								char k = get_rel_relkind(rel);
								if (k != RELKIND_RELATION && k != RELKIND_MATVIEW && k != RELKIND_PARTITIONED_TABLE)
									ok = false;
							}
							a->i[0] = ok && bm25a_conjunct_matches(q->jointree->quals, v->varno) ? 1 : 0;
						}
					}
				}
			}
			else
			{
				const Const *qc = list_length(args) >= 2 ? lsecond(args) : NULL;
				const Const *ic = fid == cat->match_idx_func && list_length(args) == 3 ? lthird(args) : NULL;
				if ((fid == cat->match_func || ic != NULL) && qc && IsA(qc, Const) && qc->consttype == TEXTOID && (!ic || (IsA(ic, Const) && !ic->constisnull && ic->consttype == OIDOID)) && !IsInParallelMode())
				{
					a->i[0] = qc->constisnull ? 1 : 2;
					if (!qc->constisnull)
					{
						a->p[2] = DatumGetTextPP(qc->constvalue);
						a->u[1] = ic ? DatumGetObjectId(ic->constvalue) : InvalidOid;
					}
				}
			}
		}
		else if (op == 12)
		{
			PlannerInfo *root = a->p[0];
			RelOptInfo *rel = a->p[1];
			text *qt = a->p[3];
			a->f[0] = 0.05;
			if (rel->rtekind == RTE_RELATION && planner_rt_fetch(rel->relid, root)->securityQuals == NIL && !rel_secured(root, rel))
			{
				List *keyed = NIL;
				Oid an = (Oid) a->u[0];
				foreach_node(IndexOptInfo, ii, rel->indexlist)
					if (ii->indpred == NIL && !ii->hypothetical && sift_index_matches_key(ii, a->p[2]))
						keyed = lappend_oid(keyed, ii->indexoid);
				list_sort(keyed, list_oid_cmp);
				if (!a->b[0])
				{
					bool dflt = false;
					foreach_oid(oid, keyed)
						dflt |= sift_index_serves(oid, InvalidOid);
					an = (!dflt && keyed != NIL) ? linitial_oid(keyed) : InvalidOid;
				}
				foreach_oid(oid, keyed)
				{
					SiftEstimate est;
					Relation idx;
					if (!sift_index_serves(oid, an))
						continue;
					idx = index_open(oid, AccessShareLock);
					if (!RELKIND_HAS_STORAGE(idx->rd_rel->relkind))
					{
						index_close(idx, AccessShareLock);
						continue;
					}
					sift_estimate_cached(idx, &qt, 1, &est);
					index_close(idx, AccessShareLock);
					a->f[0] = est.docs / Max(rel->tuples > 0 ? rel->tuples : est.ndocs, 1);
					break;
				}
			}
		}
		else if (op == 13)
		{
			VariableStatData *vd = palloc0(sizeof(VariableStatData));
			Node *other = NULL;
			bool left = false;
			a->b[0] = get_restriction_variable(a->p[0], a->p[1], (int) a->i[0], vd, &other, &left);
			a->p[5] = vd;
			if (a->b[0] && left && vd->rel && IsA(other, Const) && !((Const *) other)->constisnull)
			{
				a->p[2] = vd->rel;
				a->p[3] = vd->var;
				a->p[4] = DatumGetTextPP(((Const *) other)->constvalue);
			}
		}
		else if (op == 14 && a->p[0])
		{
			ReleaseVariableStats(*(VariableStatData *) a->p[0]);
			pfree(a->p[0]);
		}
		else if (op == 15)
		{
			Node *req = a->p[0];
			Bm25aSupportInfo *o = a->p[1];
			const SiftCatalog *cat = sift_catalog();
			memset(o, 0, sizeof(*o));
			if (IsA(req, SupportRequestSimplify))
			{
				SupportRequestSimplify *r = (SupportRequestSimplify *) req;
				*o = (Bm25aSupportInfo) {.kind = 1, .funcid = r->fcall->funcid, .is_match_func = r->fcall->funcid == cat->match_func, .has_root = r->root != NULL, .root = r->root, .arg0 = list_length(r->fcall->args) >= 1 ? linitial(r->fcall->args) : NULL};
			}
			else if (IsA(req, SupportRequestIndexCondition))
			{
				SupportRequestIndexCondition *r = (SupportRequestIndexCondition *) req;
				List *args = ((FuncExpr *) r->node)->args;
				bool c2 = list_length(args) >= 3 && IsA(lthird(args), Const);
				*o = (Bm25aSupportInfo) {.kind = 2, .funcid = r->funcid, .is_match_func = r->funcid == cat->match_func, .is_match_idx_func = r->funcid == cat->match_idx_func, .idx_matches_am_single = r->index->relam == cat->am && r->index->nkeycolumns == 1 && r->indexarg == 0, .idx_oid = r->index->indexoid, .idx_collation = r->indexcollation, .arg2_is_const = c2, .arg2_oid = c2 ? DatumGetObjectId(((Const *) lthird(args))->constvalue) : InvalidOid};
			}
			else if (IsA(req, SupportRequestSelectivity))
			{
				SupportRequestSelectivity *r = (SupportRequestSelectivity *) req;
				Node *q = list_length(r->args) >= 2 ? lsecond(r->args) : NULL;
				Node *i3 = list_length(r->args) >= 3 ? lthird(r->args) : NULL;
				bool c2 = i3 && IsA(i3, Const);
				*o = (Bm25aSupportInfo) {.kind = 3, .funcid = r->funcid, .is_match_idx_func = r->funcid == cat->match_idx_func, .is_join = r->is_join, .root = r->root, .var_relid = r->varRelid, .arg1_is_nonnull_const = q && IsA(q, Const) && !((Const *) q)->constisnull, .arg2_is_const = c2, .arg2_oid = c2 ? DatumGetObjectId(((Const *) i3)->constvalue) : InvalidOid};
			}
		}
		else if (op == 16)
		{
			PlannerInfo *root = a->p[0];
			Node *expr = a->p[1];
			Oid *out = a->p[2];
			int relid, n = 0;
			if (bms_get_singleton_member(pull_varnos(root, expr), &relid) && rt_fetch(relid, root->parse->rtable)->rtekind == RTE_RELATION)
			{
				Relation h = relation_open(rt_fetch(relid, root->parse->rtable)->relid, AccessShareLock);
				foreach_oid(oid, RelationGetIndexList(h))
				{
					Relation idx = try_index_open(oid, AccessShareLock);
					if (!idx)
						continue;
					if (idx->rd_rel->relam == sift_catalog()->am && idx->rd_index->indisvalid && heap_attisnull(idx->rd_indextuple, Anum_pg_index_indpred, NULL))
					{
						int nk = idx->rd_index->indnkeyatts, ks[INDEX_MAX_KEYS];
						List *ex = RelationGetIndexExpressions(idx);
						for (int k = 0; k < nk; k++)
							ks[k] = idx->rd_index->indkey.values[k];
						ChangeVarNodes((Node *) ex, 1, relid, 0);
						if (sift_key_is_whole(nk, ks, ex, relid, expr) && n < (int) a->i[0])
							out[n++] = oid;
					}
					index_close(idx, AccessShareLock);
				}
				relation_close(h, AccessShareLock);
			}
			a->i[1] = n;
		}
		else if (op == 17)
		{
			SupportRequestSimplify *r = a->p[0];
			a->p[1] = makeFuncExpr(sift_catalog()->match_idx_func, BOOLOID, lappend(list_copy(r->fcall->args), makeConst(OIDOID, -1, InvalidOid, sizeof(Oid), ObjectIdGetDatum((Oid) a->u[0]), false, true)), InvalidOid, r->fcall->inputcollid, COERCE_EXPLICIT_CALL);
		}
		else if (op == 18)
		{
			SupportRequestIndexCondition *r = a->p[0];
			List *args = ((FuncExpr *) r->node)->args;
			r->lossy = false;
			a->p[1] = list_make1(make_opclause(sift_catalog()->match_op, BOOLOID, false, linitial(args), lsecond(args), InvalidOid, r->indexcollation));
		}
		else if (op == 19)
		{
			SupportRequestSelectivity *r = a->p[0];
			VariableStatData *vd = palloc0(sizeof(VariableStatData));
			examine_variable(r->root, linitial(r->args), r->varRelid, vd);
			a->p[1] = vd->rel;
			a->p[2] = vd->var;
			a->p[3] = DatumGetTextPP(((Const *) lsecond(r->args))->constvalue);
			a->p[4] = vd;
		}
		else if (op == 20)
			((SupportRequestSelectivity *) a->p[0])->selectivity = a->f[0];
		else if (op == 21)
		{
			ReturnSetInfo *rs = (ReturnSetInfo *) ((FunctionCallInfo) a->p[0])->resultinfo;
			const char *lz4 = "no", *zstd = "no";
			const char *rows[][2] = {{"version", SIFT_MODULE_VERSION}, {"postgres", PG_VERSION}, {"lz4", NULL}, {"zstd", NULL},
#ifdef USE_ASSERT_CHECKING
				{"assertions", "on"}
#else
				{"assertions", "off"}
#endif
			};
#ifdef SIFT_HAVE_LZ4
			lz4 = LZ4_versionString();
#endif
#ifdef SIFT_HAVE_ZSTD
			zstd = ZSTD_versionString();
#endif
			rows[2][1] = lz4;
			rows[3][1] = zstd;
			InitMaterializedSRF(a->p[0], 0);
			for (int i = 0; i < (int) lengthof(rows); i++)
			{
				Datum vs[2] = {CStringGetTextDatum(rows[i][0]), CStringGetTextDatum(rows[i][1])};
				bool ns[2] = {false, false};
				tuplestore_putvalues(rs->setResult, rs->setDesc, vs, ns);
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}


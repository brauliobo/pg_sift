#include "host_pg/bm25_pg_a_scan.h"
#include "core/steps.h"
#include <math.h>
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "funcapi.h"
#include "nodes/nodeFuncs.h"
#include "nodes/supportnodes.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "pgstat.h"
#include "storage/bufmgr.h"
#include "storage/predicate.h"
#include "tsearch/ts_public.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/ruleutils.h"
#include "utils/selfuncs.h"
#include "utils/typcache.h"
#include "agg/ffi.h"
#include "bm25/ffi.h"
#include "core/pg.h"
#include "core/ffi.h"
#include "core/memtrack.h"
#include "core/quarantine/ffi.h"
#include "core/sql/inspect_ops.h"
#include "table/ffi.h"
#include <lz4.h>
#include <zstd.h>

#ifdef SIFT_HAVE_LZ4
#include <lz4.h>
#define SIFT_LZ4_VER LZ4_versionString()
#else
#define SIFT_LZ4_VER "no"
#endif
#ifdef SIFT_HAVE_ZSTD
#include <zstd.h>
#define SIFT_ZSTD_VER ZSTD_versionString()
#else
#define SIFT_ZSTD_VER "no"
#endif
#ifdef USE_ASSERT_CHECKING
#define SIFT_ASSERTS_STR "on"
#else
#define SIFT_ASSERTS_STR "off"
#endif

SiftStatus bm25a_leaf_funcs(int op, Bm25aCall *a, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		if (op == 0) {
			FunctionCallInfo fc = a->p[0];
			Bm25aFuncArgs *o = a->p[1];
			*o = (Bm25aFuncArgs){.nargs = fc->nargs,
								 .arg0_type = get_fn_expr_argtype(fc->flinfo, 0),
								 .collation = fc->fncollation,
								 .fn_mcxt = fc->flinfo->fn_mcxt,
								 .fn_extra = fc->flinfo->fn_extra,
								 .rsinfo = fc->resultinfo,
								 .arg0_is_const = fc->flinfo->fn_expr && IsA(fc->flinfo->fn_expr, FuncExpr) &&
												  list_length(((FuncExpr *) fc->flinfo->fn_expr)->args) >= 1 &&
												  IsA(linitial(((FuncExpr *) fc->flinfo->fn_expr)->args), Const)};
			for (int i = 0; i < Min(fc->nargs, 6); i++) {
				o->isnull[i] = fc->args[i].isnull;
				o->vals[i] = fc->args[i].value;
			}
		} else if (op == 1)
			((FunctionCallInfo) a->p[0])->flinfo->fn_extra = a->p[1];
		else if (op == 10) {
			TypeCacheEntry *tc = lookup_type_cache((Oid) a->u[0], TYPECACHE_EQ_OPR_FINFO);
			if (!OidIsValid(tc->eq_opr))
				ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("could not identify an equality operator for type %s", format_type_be((Oid) a->u[0]))));
			a->b[0] = DatumGetBool(FunctionCall2Coll(&tc->eq_opr_finfo, (Oid) a->u[1], (Datum) a->u[2], (Datum) a->u[3]));
		} else if (op == 11) {
			const SiftCatalog *cat = sift_catalog();
			Oid fid = (Oid) a->u[0];
			List *args = a->p[0];
			const Query *q = a->p[1];
			a->i[0] = 0;
			if (fid == cat->score_func || fid == cat->max_score_func) {
				const Var *v = linitial(args);
				const RangeTblRef *only = (q && q->jointree && q->jointree->quals && list_length(q->jointree->fromlist) == 1 && IsA(v, Var) && v->varlevelsup == 0 && v->varattno == SelfItemPointerAttributeNumber) ? linitial(q->jointree->fromlist) : NULL;
				const RangeTblEntry *rte = (only && IsA(only, RangeTblRef) && only->rtindex == (int) v->varno && v->varno >= 1 && v->varno <= (Index) list_length(q->rtable)) ? rt_fetch(v->varno, q->rtable) : NULL;
				if (rte && rte->rtekind == RTE_RELATION && rte->tablesample == NULL)
					*a = (Bm25aCall) {.p = {0, 0, q->jointree->quals}, .u = {rte->relid, cat->match_func, cat->match_idx_func}, .i = {1, v->varno}, .b = {rte->inh, fid == cat->max_score_func}};
			} else {
				const Const *qc = list_length(args) >= 2 ? lsecond(args) : NULL, *ic = fid == cat->match_idx_func && list_length(args) == 3 ? lthird(args) : NULL;
				if ((fid == cat->match_func || ic != NULL) && qc && IsA(qc, Const) && qc->consttype == TEXTOID && (!ic || (IsA(ic, Const) && !ic->constisnull && ic->consttype == OIDOID)) && !IsInParallelMode())
					*a = (Bm25aCall) {.u = {qc->constisnull ? 0 : (uint64) qc->constvalue, ic ? DatumGetObjectId(ic->constvalue) : InvalidOid}, .i = {2}, .b = {qc->constisnull}};
			}
		} else if (op == 24) {
			Node *n = a->p[0];
			bool is_and = IsA(n, BoolExpr) && ((BoolExpr *) n)->boolop == AND_EXPR;
			*a = (is_and || IsA(n, List))
					 ? (Bm25aCall){.p = {n, is_and ? ((BoolExpr *) n)->args : (List *) n}, .i = {1}}
				 : IsA(n, OpExpr)
					 ? (Bm25aCall){.p = {n, ((OpExpr *) n)->args}, .u = {((OpExpr *) n)->opfuncid}, .i = {2, 1}}
				 : IsA(n, FuncExpr)
					 ? (Bm25aCall){.p = {n, ((FuncExpr *) n)->args}, .u = {((FuncExpr *) n)->funcid}, .i = {2, 0}}
					 : (Bm25aCall){.i = {0}};
		} else if (op == 25)
			a->u[0] = list_nth_oid(a->p[0], (int) a->i[0]);
		else if (op == 12) {
			RelOptInfo *rel = a->p[1];
			int n = 0;
			a->f[0] = rel->tuples;
			if (rel->rtekind == RTE_RELATION && planner_rt_fetch(rel->relid, (PlannerInfo *) a->p[0])->securityQuals == NIL && !rel_secured(a->p[0], rel))
			{
				SIFT_LINEAR_WALK(walk, list_length(rel->indexlist));
				foreach_node(IndexOptInfo, ii, rel->indexlist)
				{
					SIFT_WALK_STEP(walk);
					if (ii->indpred == NIL && !ii->hypothetical && sift_index_matches_key(ii, a->p[2]) && n < (int) a->i[0])
						((Oid *) a->p[3])[n++] = ii->indexoid;
				}
			}
			a->i[1] = n;
		} else if (op == 13) {
			VariableStatData *vd = palloc0(sizeof(VariableStatData));
			Node *other = NULL;
			bool left = false, ok = get_restriction_variable(a->p[0], a->p[1], (int) a->i[0], vd, &other, &left);
			*a = (Bm25aCall){
				.p = {0, 0,
					  (ok && left && vd->rel && IsA(other, Const) && !((Const *) other)->constisnull) ? vd->rel
																									  : NULL,
					  (ok && left && vd->rel && IsA(other, Const) && !((Const *) other)->constisnull) ? vd->var
																									  : NULL,
					  (ok && left && vd->rel && IsA(other, Const) && !((Const *) other)->constisnull)
						  ? DatumGetTextPP(((Const *) other)->constvalue)
						  : NULL,
					  vd},
				.b = {ok}};
		} else if (op == 14 && a->p[0]) {
			ReleaseVariableStats(*(VariableStatData *) a->p[0]);
			pfree(a->p[0]);
		} else if (op == 15) {
			Node *req = a->p[0];
			const SiftCatalog *cat = sift_catalog();
			if (IsA(req, SupportRequestSimplify)) {
				SupportRequestSimplify *r = (SupportRequestSimplify *) req;
				*(Bm25aSupportInfo *) a->p[1] =
					(Bm25aSupportInfo){.kind = 1,
									   .funcid = r->fcall->funcid,
									   .is_match_func = r->fcall->funcid == cat->match_func,
									   .has_root = r->root != NULL,
									   .root = r->root,
									   .arg0 = list_length(r->fcall->args) >= 1 ? linitial(r->fcall->args) : NULL};
			} else if (IsA(req, SupportRequestIndexCondition)) {
				SupportRequestIndexCondition *r = (SupportRequestIndexCondition *) req;
				List *args = ((FuncExpr *) r->node)->args;
				bool c2 = list_length(args) >= 3 && IsA(lthird(args), Const);
				*(Bm25aSupportInfo *) a->p[1] = (Bm25aSupportInfo){
					.kind = 2,
					.funcid = r->funcid,
					.is_match_func = r->funcid == cat->match_func,
					.is_match_idx_func = r->funcid == cat->match_idx_func,
					.idx_matches_am_single =
						r->index->relam == cat->am && r->index->nkeycolumns == 1 && r->indexarg == 0,
					.idx_oid = r->index->indexoid,
					.idx_collation = r->indexcollation,
					.arg2_is_const = c2,
					.arg2_oid = c2 ? DatumGetObjectId(((Const *) lthird(args))->constvalue) : InvalidOid};
			} else if (IsA(req, SupportRequestSelectivity)) {
				SupportRequestSelectivity *r = (SupportRequestSelectivity *) req;
				Node *q = list_length(r->args) >= 2 ? lsecond(r->args) : NULL, *i3 = list_length(r->args) >= 3 ? lthird(r->args) : NULL;
				bool c2 = i3 && IsA(i3, Const);
				*(Bm25aSupportInfo *) a->p[1] =
					(Bm25aSupportInfo){.kind = 3,
									   .funcid = r->funcid,
									   .is_match_idx_func = r->funcid == cat->match_idx_func,
									   .is_join = r->is_join,
									   .root = r->root,
									   .var_relid = r->varRelid,
									   .arg1_is_nonnull_const = q && IsA(q, Const) && !((Const *) q)->constisnull,
									   .arg2_is_const = c2,
									   .arg2_oid = c2 ? DatumGetObjectId(((Const *) i3)->constvalue) : InvalidOid};
			} else
				memset(a->p[1], 0, sizeof(Bm25aSupportInfo));
		} else if (op == 16) {
			PlannerInfo *root = a->p[0];
			int relid;
			a->b[0] = bms_get_singleton_member(pull_varnos(root, a->p[1]), &relid) && rt_fetch(relid, root->parse->rtable)->rtekind == RTE_RELATION;
			if (a->b[0])
				*a = (Bm25aCall) {.u = {rt_fetch(relid, root->parse->rtable)->relid, sift_catalog()->am}, .i = {relid}, .b = {true}};
		} else if (op == 17) {
			SupportRequestSimplify *r = a->p[0];
			*a = (Bm25aCall) {.p = {r, r->fcall->args}, .u = {sift_catalog()->match_idx_func, r->fcall->inputcollid}};
		} else if (op == 18) {
			SupportRequestIndexCondition *r = a->p[0];
			List *args = ((FuncExpr *) r->node)->args;
			r->lossy = false;
			*a = (Bm25aCall) {.p = {r, linitial(args), lsecond(args)}, .u = {sift_catalog()->match_op, r->indexcollation}};
		} else if (op == 19) {
			SupportRequestSelectivity *r = a->p[0];
			VariableStatData *vd = palloc0(sizeof(VariableStatData));
			examine_variable(r->root, linitial(r->args), r->varRelid, vd);
			*a = (Bm25aCall) {.p = {r, vd->rel, vd->var, DatumGetTextPP(((Const *) lsecond(r->args))->constvalue), vd}};
		} else if (op == 20)
			((SupportRequestSelectivity *) a->p[0])->selectivity = a->f[0];
		else if (op == 21) {
			ReturnSetInfo *rs = (ReturnSetInfo *) ((FunctionCallInfo) a->p[0])->resultinfo;
			InitMaterializedSRF(a->p[0], 0);
			*a = (Bm25aCall) {.p = {a->p[0], rs->setResult, rs->setDesc, (void *) SIFT_MODULE_VERSION, (void *) PG_VERSION, (void *) SIFT_LZ4_VER, (void *) SIFT_ZSTD_VER, (void *) SIFT_ASSERTS_STR}};
		} else if (op == 22) {
			int n = 0;
			List *indexes = RelationGetIndexList((Relation) a->p[0]);
			SIFT_LINEAR_WALK(walk, list_length(indexes));
			foreach_oid(oid, indexes)
			{
				SIFT_WALK_STEP(walk);
				if (n < (int) a->i[0])
					((Oid *) a->p[1])[n++] = oid;
			}
			a->i[1] = n;
		} else if (op == 23) {
			Relation idx = a->p[0];
			for (int k = 0; k < idx->rd_index->indnkeyatts; k++)
				((int *) a->p[1])[k] = idx->rd_index->indkey.values[k];
			a->p[2] = RelationGetIndexExpressions(idx);
		}
	} SIFT_HOST_CATCH();
	return st;
}

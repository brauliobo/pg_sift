#include "postgres.h"
#include <sys/mman.h>
#include "access/detoast.h"
#include "access/relation.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_statistic.h"
#include "executor/nodeSubplan.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "storage/latch.h"
#include "tcop/pquery.h"
#include "tcop/tcopprot.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/formatting.h"
#include "utils/ruleutils.h"
#include "utils/timestamp.h"
#include "utils/varlena.h"
#include "agg/ffi.h"
#include "agg/exec/int.h"
#include "agg/filter/ffi.h"
#include "agg/fuse/ffi.h"
#include "agg/gpu/scan.h"
#include "agg/order/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/two/ffi.h"
#include "agg/unnest/cells_two.h"
#include "core/bounds.h"
#include "core/ffi.h"
#include "core/shm/budget.h"
#include "host_pg/ffi_pg.h"

static int
jcol_read_c(const AggPlan *p, const SiftAggCol *c)
{
	return sift_agg_json_check_safe(p, c) ? -1
		   : c->jmember > 0
			   ? SIFT_AGG_JVIRT_SPAN + sift_agg_col_input_attno(c) - SIFT_AGG_JMEMBER_VATT
			   : (c->jleaf > 0 && !c->jtype && (c->jint || c->jsonb_cast || c->typid == FLOAT8OID) ? c->jleaf : -1);
}
static int
jvatt_read_c(const AggPlan *p, int att)
{
	return sift_agg_vatt_is_member(att)
			   ? (sift_agg_json_check_vatt_safe(p, att) ? -1 : SIFT_AGG_JVIRT_SPAN + att - SIFT_AGG_JMEMBER_VATT)
		   : sift_agg_vatt_raises(att) ? (sift_agg_json_check_vatt_safe(p, att) ? -1 : sift_agg_vatt_leaf(att))
									   : -1;
}

extern uint64 sift_json_order_spec(const AggPlan *p);

uint64
sift_json_order_spec(const AggPlan *p)
{
	return SIFT_U64_PTR(&p->spec);
}

extern uint64 sift_json_order_seed(const AggPlan *p);

uint64
sift_json_order_seed(const AggPlan *p)
{
	return SIFT_U64_PTR(p->xseed);
}

extern uint64 sift_json_order_restrictions(const AggPlan *p);

uint64
sift_json_order_restrictions(const AggPlan *p)
{
	return SIFT_U64_PTR(p->rel->baserestrictinfo);
}

extern uint64 sift_json_order_flags(const AggPlan *p);

uint64
sift_json_order_flags(const AggPlan *p)
{
	const SiftJsonbOps *j = p->ops ? p->ops->jsonb : NULL;

	return (p->text ? 1 : 0) |
	    (j ? 2 : 0) |
	    (j && j->raise_after_quals ? 4 : 0) |
	    (j && j->raise_after_filter ? 8 : 0) |
	    (j && j->raise_in_groups ? 16 : 0) |
	    (j && j->tests_raise_in_groups ? 32 : 0) |
	    (j && j->unnest_raise_rows ? 64 : 0);
}

extern SiftStatus sift_json_order_safe(const AggPlan *p, const SiftAggCol *col, bool *out, SiftErrBuf *err);

SiftStatus
sift_json_order_safe(const AggPlan *p, const SiftAggCol *col, bool *out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		*out = sift_agg_json_check_safe(p, col);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_json_order_reads(const AggPlan *p, int att, uint64 *out, SiftErrBuf *err);

SiftStatus
sift_json_order_reads(const AggPlan *p, int att, uint64 *out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		const SiftAggDerive *d = &p->spec.derive[att - 1];
		List	   *l = NIL;
		if (d->kind != SVD_PG_EXPR) {
			l = lappend_int(l, jcol_read_c(p, &d->src));
			for (int i = 0; i < d->ncond; i++)
				l = lappend_int(l, jcol_read_c(p, &d->cond[i]));
		} else {
			SiftAggPgItem it;
			sift_agg_pgexpr_item(&p->spec, d, &it);
			for (int i = 0; i < it.nin; i++) {
				int			rd = jvatt_read_c(p, it.col[i].attno);
				l = lappend_int(l, rd >= 0 ? rd : jcol_read_c(p, &it.col[i]));
			}
		}
		*out = SIFT_U64_PTR(l);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern bool sift_json_order_group(const AggPlan *p, int att);

bool
sift_json_order_group(const AggPlan *p, int att)
{
	return p->leaves.schema && att <= p->leaves.schema->ncols &&
	    p->leaves.schema->cols[att - 1].kind == SIFT_COLK_GROUP;
}

extern SiftStatus sift_json_order_vatt(const AggPlan *p, int att, int *out, SiftErrBuf *err);

SiftStatus
sift_json_order_vatt(const AggPlan *p, int att, int *out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		*out = jvatt_read_c(p, att);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern int sift_json_order_member(const AggPlan *p, int att);

int
sift_json_order_member(const AggPlan *p, int att)
{
	SiftAggCol col = sift_agg_member_col(&p->spec, att);

	return SIFT_AGG_JVIRT_SPAN + (col.jsonb_cast ? (int) col.typid : 0);
}

extern bool sift_json_order_true(const Node *node);

bool
sift_json_order_true(const Node *node)
{
	return node && IsA(node, Const) && DatumGetBool(((const Const *) node)->constvalue);
}

extern uint64 sift_json_order_coalesce(const CoalesceExpr *node);

uint64
sift_json_order_coalesce(const CoalesceExpr *node)
{
	return node->args ? SIFT_U64_PTR(linitial(node->args)) : 0;
}

extern void sift_json_order_row(const RowCompareExpr *node, uint64 *left, uint64 *right);

void
sift_json_order_row(const RowCompareExpr *node, uint64 *left, uint64 *right)
{
	*left = node->largs ? SIFT_U64_PTR(linitial(node->largs)) : 0;
	*right = node->rargs ? SIFT_U64_PTR(linitial(node->rargs)) : 0;
}

extern uint64 sift_json_order_formatted(const JsonExpr *node);

uint64
sift_json_order_formatted(const JsonExpr *node)
{
	return SIFT_U64_PTR(node->formatted_expr);
}

extern SiftStatus sift_json_order_leaked(Node *node, bool *out, SiftErrBuf *err);

SiftStatus
sift_json_order_leaked(Node *node, bool *out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		*out = contain_leaked_vars(node);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_json_order_has_jsonb(Node *node, bool *out, SiftErrBuf *err);

SiftStatus
sift_json_order_has_jsonb(Node *node, bool *out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		*out = sift_agg_expr_has_jsonb(node);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_json_order_cost(const AggPlan *p, const RestrictInfo *ri, double *out, SiftErrBuf *err);

SiftStatus
sift_json_order_cost(const AggPlan *p, const RestrictInfo *ri, double *out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		QualCost qc;

		cost_qual_eval_node(&qc, (Node *) ri->clause, p->root);
		*out = qc.startup + qc.per_tuple;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_json_order_qual(const AggPlan *p, const RestrictInfo *ri, bool *pseudo, uint64 *clause, uint64 *guarded, bool *batch, bool *unnest, SiftErrBuf *err);

SiftStatus
sift_json_order_qual(const AggPlan *p, const RestrictInfo *ri, bool *pseudo, uint64 *clause, uint64 *guarded, bool *batch, bool *unnest, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		*pseudo = ri->pseudoconstant;
		*clause = SIFT_U64_PTR(ri->clause);
		*guarded = SIFT_U64_PTR(sift_agg_guarded_qual(p->root, p->rel, ri));
		*batch = list_member_ptr(p->batch_quals, ri);
		*unnest = sift_agg_unnest_test_ri(p, ri);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_json_order_vars(AggPlan *mp, const Expr *node, uint64 *out, SiftErrBuf *err);

SiftStatus
sift_json_order_vars(AggPlan *mp, const Expr *node, uint64 *out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		*out = SIFT_U64_PTR(sift_agg_plan_json_vars(mp, node, true));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_json_order_rows(AggPlan *mp, bool casts, bool *out, SiftErrBuf *err);

SiftStatus
sift_json_order_rows(AggPlan *mp, bool casts, bool *out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		const Query *q = mp->root->parse;
		bool		ok = true;
		foreach_node(SortGroupClause, sgc, list_copy_head(q->sortClause, mp->spec.ntopk))
			if (agg_planned_expr_may_raise(mp->root, sift_agg_strip_safe_json_casts(mp, (Node *) sift_agg_plan_json_vars(mp, (Expr *) get_sortgroupclause_expr(sgc, q->targetList), true))))
				ok = false;
		foreach_node(TargetEntry, te, q->targetList)
			if (ok && contain_window_function((Node *) te->expr) && agg_planned_expr_may_raise(mp->root, sift_agg_strip_safe_json_casts(mp, (Node *) sift_agg_plan_json_vars(mp, te->expr, true))))
				ok = false;
		if (ok && !casts && mp->spec.vqual && agg_planned_qual_may_raise(mp->root, sift_agg_strip_safe_json_casts(mp, (Node *) mp->spec.vqual)))
			ok = false;
		*out = ok;
	}
	SIFT_HOST_CATCH();
	return st;
}

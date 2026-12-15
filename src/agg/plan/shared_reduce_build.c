/*
 * agg/plan/shared_reduce_build.c - AST rewriting for fact-side shared reduction (agg/plan/shared_reduce_int.h).
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "catalog/namespace.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parse_coerce.h"
#include "parser/parse_func.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"
#include "utils/typcache.h"

#include "agg/plan/ast.h"
#include "agg/plan/shared_reduce_int.h"

static Node *
remap_setop_to_fact(Node *n, const SharedReduce *sr)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup == 0 && v->varno == sr->setop_rti &&
			v->varattno >= 1 && v->varattno <= sr->ncols && sr->is_fact_col[v->varattno - 1])
			return (Node *) makeVar(1, sr->fact_att_of[v->varattno - 1], v->vartype, v->vartypmod, v->varcollid, 0);
	}
	return expression_tree_mutator(n, remap_setop_to_fact, (void *) sr);
}

static Aggref *
make_simple_agg(Oid fnoid, Oid argtype, Expr *arg, Expr *filter, bool star)
{
	Aggref	   *a = makeNode(Aggref);
	HeapTuple	tp = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(fnoid));

	a->aggfnoid = fnoid;
	a->aggtype = get_func_rettype(fnoid);
	a->aggtranstype = HeapTupleIsValid(tp) ? ((Form_pg_aggregate) GETSTRUCT(tp))->aggtranstype : InvalidOid;
	if (HeapTupleIsValid(tp))
		ReleaseSysCache(tp);
	a->aggcollid = InvalidOid;
	a->inputcollid = arg != NULL ? exprCollation((Node *) arg) : InvalidOid;
	a->aggargtypes = star ? NIL : list_make1_oid(argtype);
	a->args = star ? NIL : sift_agg_arg_list(arg);
	a->aggfilter = filter;
	a->aggstar = star;
	a->aggkind = AGGKIND_NORMAL;
	a->agglevelsup = 0;
	a->aggsplit = AGGSPLIT_SIMPLE;
	a->aggno = -1;
	a->aggtransno = -1;
	a->location = -1;
	return a;
}

static SortGroupClause *
make_sgc(Index ref, Oid typid)
{
	Oid			sortop,
				eqop;
	bool		hashable;
	SortGroupClause *sgc;

	get_sort_group_operators(typid, false, true, false, &sortop, &eqop, NULL, &hashable);
	if (!OidIsValid(eqop))
		return NULL;
	sgc = makeNode(SortGroupClause);
	sgc->tleSortGroupRef = ref;
	sgc->eqop = eqop;
	sgc->sortop = sortop;
	sgc->nulls_first = false;
	sgc->hashable = hashable;
	return sgc;
}

static Query *
build_states_query(SharedReduce *sr)
{
	Query	   *sq = makeNode(Query);
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	const Query *fq = castNode(Query, sr->fact_cte->ctequery);
	int			resno = 0;

	sq->commandType = CMD_SELECT;
	sq->hasAggs = false;
	rte->rtekind = RTE_CTE;
	rte->ctename = pstrdup(sr->fact_cte->ctename);
	rte->ctelevelsup = 1;
	rte->alias = makeAlias("_f", NIL);
	rte->eref = makeAlias("_f", NIL);
	foreach_node(TargetEntry, te, fq->targetList)
	{
		if (te->resjunk)
			continue;
		rte->eref->colnames = lappend(rte->eref->colnames, makeString(pstrdup(te->resname ? te->resname : "c")));
		rte->coltypes = lappend_oid(rte->coltypes, exprType((Node *) te->expr));
		rte->coltypmods = lappend_int(rte->coltypmods, exprTypmod((Node *) te->expr));
		rte->colcollations = lappend_oid(rte->colcollations, exprCollation((Node *) te->expr));
	}
	rte->inFromCl = true;
	sq->rtable = list_make1(rte);
	{
		RangeTblRef *rtr = makeNode(RangeTblRef);

		rtr->rtindex = 1;
		sq->jointree = makeFromExpr(list_make1(rtr), NULL);
	}

	foreach_int(fatt, sr->fact_gcols)
	{
		Oid			typid = list_nth_oid(rte->coltypes, fatt - 1);
		int32		typmod = list_nth_int(rte->coltypmods, fatt - 1);
		Oid			collid = list_nth_oid(rte->colcollations, fatt - 1);
		Var		   *v = makeVar(1, fatt, typid, typmod, collid, 0);
		TargetEntry *te;
		SortGroupClause *sgc;

		++resno;
		te = makeTargetEntry((Expr *) v, resno, psprintf("_g%d", resno), false);
		sgc = make_sgc(resno, typid);
		if (sgc == NULL)
			return NULL;
		te->ressortgroupref = resno;
		sq->targetList = lappend(sq->targetList, te);
		sq->groupClause = lappend(sq->groupClause, sgc);
	}

	foreach_ptr(SharedAggItem, it, sr->aggs)
	{
		Aggref	   *a = it->orig;
		Expr	   *filter = (Expr *) remap_setop_to_fact((Node *) copyObject(a->aggfilter), sr);

		if (it->kind == SR_DIST_KEY)
			continue;
		if (it->kind == SR_AVG)
		{
			Expr	   *arg = (Expr *) remap_setop_to_fact((Node *) copyObject(linitial_node(TargetEntry, a->args)->expr), sr);
			Oid			argtype = linitial_oid(a->aggargtypes);
			Oid			sumfn = LookupFuncName(list_make2(makeString("pg_catalog"), makeString("sum")), 1, &argtype, false);
			Aggref	   *sagg = make_simple_agg(sumfn, argtype, arg, filter, false);
			Aggref	   *cagg = make_simple_agg(F_COUNT_ANY, argtype, copyObject(arg), copyObject(filter), false);

			it->state_col = ++resno;
			sq->targetList = lappend(sq->targetList, makeTargetEntry((Expr *) sagg, resno, psprintf("_a%d", resno), false));
			sr->state_aggs = lappend(sr->state_aggs, sagg);
			it->state_col2 = ++resno;
			sq->targetList = lappend(sq->targetList, makeTargetEntry((Expr *) cagg, resno, psprintf("_a%d", resno), false));
			sr->state_aggs = lappend(sr->state_aggs, cagg);
		}
		else
		{
			Aggref	   *sagg = (Aggref *) remap_setop_to_fact((Node *) copyObject(a), sr);

			sagg->aggno = sagg->aggtransno = -1;
			it->state_col = ++resno;
			sq->targetList = lappend(sq->targetList, makeTargetEntry((Expr *) sagg, resno, psprintf("_a%d", resno), false));
			sr->state_aggs = lappend(sr->state_aggs, sagg);
		}
	}
	sq->hasAggs = (sr->state_aggs != NIL);
	return sq;
}

static Query *
build_dim_subquery(const SharedReduce *sr, const SharedArm *sa)
{
	Query	   *dq = makeNode(Query);
	int			resno = 0;
	RangeTblEntry *dummy;
	Aggref	   *cnt;

	dq->commandType = CMD_SELECT;
	dq->hasAggs = true;
	dq->rtable = copyObject(sa->orig->rtable);
	dq->rteperminfos = copyObject(sa->orig->rteperminfos);
	foreach_node(RangeTblEntry, frte, dq->rtable)
		if (frte->rtekind == RTE_FUNCTION && frte->functions != NIL)
			foreach_node(RangeTblFunction, rtf, frte->functions)
				rtf->funcexpr = sift_shared_flatten_join_vars(rtf->funcexpr, sa->orig->rtable);
	dummy = makeNode(RangeTblEntry);
	dummy->rtekind = RTE_RESULT;
	dummy->eref = makeAlias("_unused", NIL);
	list_nth_cell(dq->rtable, sa->fact_rti - 1)->ptr_value = dummy;
	foreach_node(RangeTblEntry, jrte, dq->rtable)
		if (jrte->rtekind == RTE_JOIN)
		{
			jrte->joinaliasvars = NIL;
			jrte->joinleftcols = NIL;
			jrte->joinrightcols = NIL;
			jrte->join_using_alias = NULL;
			if (jrte->eref != NULL)
				jrte->eref->colnames = NIL;
		}
	dq->jointree = makeFromExpr(list_make1(copyObject(sa->dim_from)), copyObject(sa->dim_quals));

	{
		TargetEntry *te;
		SortGroupClause *sgc;

		++resno;
		te = makeTargetEntry(copyObject(sa->dim_key), resno, pstrdup("_k"), false);
		sgc = make_sgc(resno, exprType((Node *) sa->dim_key));
		if (sgc == NULL)
			return NULL;
		te->ressortgroupref = resno;
		dq->targetList = lappend(dq->targetList, te);
		dq->groupClause = lappend(dq->groupClause, sgc);
	}
	foreach_int(dcol, sr->dim_gcols)
	{
		Expr	   *e = copyObject(list_nth(sa->cols, dcol - 1));
		TargetEntry *te;
		SortGroupClause *sgc;

		++resno;
		te = makeTargetEntry(e, resno, psprintf("_d%d", resno), false);
		sgc = make_sgc(resno, exprType((Node *) e));
		if (sgc == NULL)
			return NULL;
		te->ressortgroupref = resno;
		dq->targetList = lappend(dq->targetList, te);
		dq->groupClause = lappend(dq->groupClause, sgc);
	}
	cnt = make_simple_agg(F_COUNT_, InvalidOid, NULL, NULL, true);
	++resno;
	dq->targetList = lappend(dq->targetList, makeTargetEntry((Expr *) cnt, resno, pstrdup("_copies"), false));
	return dq;
}

static Query *
build_rewritten_arm(const SharedReduce *sr, const SharedArm *sa, const Query *states_q,
					const char *states_name)
{
	Query	   *aq = makeNode(Query);
	RangeTblEntry *srte = makeNode(RangeTblEntry);
	int			resno = 0;

	aq->commandType = CMD_SELECT;
	srte->rtekind = RTE_CTE;
	srte->ctename = pstrdup(states_name);
	srte->ctelevelsup = 2;
	srte->alias = makeAlias("_s", NIL);
	srte->eref = makeAlias("_s", NIL);
	foreach_node(TargetEntry, te, states_q->targetList)
	{
		srte->eref->colnames = lappend(srte->eref->colnames, makeString(pstrdup(te->resname)));
		srte->coltypes = lappend_oid(srte->coltypes, exprType((Node *) te->expr));
		srte->coltypmods = lappend_int(srte->coltypmods, exprTypmod((Node *) te->expr));
		srte->colcollations = lappend_oid(srte->colcollations, exprCollation((Node *) te->expr));
	}
	srte->inFromCl = true;
	aq->rtable = list_make1(srte);

	if (sa->has_dim)
	{
		Query	   *dq = build_dim_subquery(sr, sa);
		RangeTblEntry *drte;
		JoinExpr   *j;
		RangeTblRef *lr,
				   *rr;
		OpExpr	   *eq;
		Oid			ktype = list_nth_oid(srte->coltypes, 0);
		int32		kmod = list_nth_int(srte->coltypmods, 0);
		Oid			kcoll = list_nth_oid(srte->colcollations, 0);
		TargetEntry *dkte;

		if (dq == NULL)
			return NULL;
		drte = makeNode(RangeTblEntry);
		drte->rtekind = RTE_SUBQUERY;
		drte->subquery = dq;
		drte->alias = makeAlias("_d", NIL);
		drte->eref = makeAlias("_d", NIL);
		foreach_node(TargetEntry, te, dq->targetList)
			drte->eref->colnames = lappend(drte->eref->colnames, makeString(pstrdup(te->resname)));
		drte->inFromCl = true;
		aq->rtable = lappend(aq->rtable, drte);

		lr = makeNode(RangeTblRef);
		lr->rtindex = 1;
		rr = makeNode(RangeTblRef);
		rr->rtindex = 2;
		dkte = linitial_node(TargetEntry, dq->targetList);
		eq = (OpExpr *) make_opclause(sa->join_eqop, BOOLOID, false,
									  (Expr *) makeVar(1, 1, ktype, kmod, kcoll, 0),
									  (Expr *) makeVar(2, 1, exprType((Node *) dkte->expr),
													   exprTypmod((Node *) dkte->expr),
													   exprCollation((Node *) dkte->expr), 0),
									  InvalidOid, kcoll);
		eq->opfuncid = get_opcode(sa->join_eqop);
		j = makeNode(JoinExpr);
		j->jointype = JOIN_INNER;
		j->larg = (Node *) lr;
		j->rarg = (Node *) rr;
		j->quals = (Node *) eq;
		aq->jointree = makeFromExpr(list_make1(j), NULL);

		for (int d = 0; d < list_length(sr->dim_gcols); d++)
		{
			TargetEntry *dte = list_nth_node(TargetEntry, dq->targetList, d + 1);
			Var		   *v = makeVar(2, d + 2, exprType((Node *) dte->expr),
									exprTypmod((Node *) dte->expr), exprCollation((Node *) dte->expr), 0);

			++resno;
			aq->targetList = lappend(aq->targetList, makeTargetEntry((Expr *) v, resno, psprintf("c%d", resno), false));
		}
	}
	else
	{
		RangeTblRef *lr = makeNode(RangeTblRef);

		lr->rtindex = 1;
		aq->jointree = makeFromExpr(list_make1(lr), NULL);
		foreach_int(dcol, sr->dim_gcols)
		{
			Expr	   *e = copyObject(list_nth(sa->cols, dcol - 1));

			++resno;
			aq->targetList = lappend(aq->targetList, makeTargetEntry(e, resno, psprintf("c%d", resno), false));
		}
	}

	for (int s = 1; s <= list_length(states_q->targetList); s++)
	{
		Var		   *v = makeVar(1, s, list_nth_oid(srte->coltypes, s - 1),
								list_nth_int(srte->coltypmods, s - 1),
								list_nth_oid(srte->colcollations, s - 1), 0);

		++resno;
		aq->targetList = lappend(aq->targetList, makeTargetEntry((Expr *) v, resno, psprintf("c%d", resno), false));
	}
	++resno;
	if (sa->has_dim)
	{
		Var		   *v = makeVar(2, list_length(sr->dim_gcols) + 2, INT8OID, -1, InvalidOid, 0);

		aq->targetList = lappend(aq->targetList, makeTargetEntry((Expr *) v, resno, pstrdup("_copies"), false));
	}
	else
	{
		Const	   *one = makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(1), false, true);

		aq->targetList = lappend(aq->targetList, makeTargetEntry((Expr *) one, resno, pstrdup("_copies"), false));
	}
	return aq;
}

static void
update_setop_cols(Node *n, const List *cols)
{
	if (!IsA(n, SetOperationStmt))
		return;
	{
		SetOperationStmt *op = (SetOperationStmt *) n;

		op->colTypes = op->colTypmods = op->colCollations = NIL;
		foreach_node(TargetEntry, te, cols)
		{
			op->colTypes = lappend_oid(op->colTypes, exprType((Node *) te->expr));
			op->colTypmods = lappend_int(op->colTypmods, exprTypmod((Node *) te->expr));
			op->colCollations = lappend_oid(op->colCollations, exprCollation((Node *) te->expr));
		}
		update_setop_cols(op->larg, cols);
		update_setop_cols(op->rarg, cols);
	}
}

static Expr *
mul_by_copies(Expr *val, Oid val_type, Var *copies_var)
{
	Expr	   *rhs = (Expr *) copyObject(copies_var);
	Oid			opno;
	OpExpr	   *op;

	if (val_type == FLOAT8OID)
		rhs = (Expr *) makeFuncExpr(F_FLOAT8_INT8, FLOAT8OID, list_make1(rhs), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL);
	else if (val_type == FLOAT4OID)
		rhs = (Expr *) makeFuncExpr(F_FLOAT4_INT8, FLOAT4OID, list_make1(rhs), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL);
	else if (val_type == NUMERICOID)
		rhs = (Expr *) makeFuncExpr(F_NUMERIC_INT8, NUMERICOID, list_make1(rhs), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL);
	opno = OpernameGetOprid(list_make1(makeString("*")), val_type, exprType((Node *) rhs));
	op = (OpExpr *) make_opclause(opno, val_type, false, val, rhs, InvalidOid, InvalidOid);
	op->opfuncid = get_opcode(opno);
	return (Expr *) op;
}

static Aggref *
sum_of_expr(Expr *e)
{
	Oid			t = exprType((Node *) e);
	Oid			sumfn = LookupFuncName(list_make2(makeString("pg_catalog"), makeString("sum")), 1, &t, false);

	return make_simple_agg(sumfn, t, e, NULL, false);
}

static Node *
build_outer_agg(const SharedReduce *sr, const SharedAggItem *it)
{
	const int	ndim = list_length(sr->dim_gcols);
	Var		   *copies = makeVar(sr->setop_rti, sr->copies_col, INT8OID, -1, InvalidOid, 0);

	if (it->kind == SR_DIST_KEY)
	{
		Aggref	   *c = copyObject(it->orig);
		Expr	   *a0 = linitial_node(TargetEntry, c->args)->expr;
		Var		   *kv = makeVar(sr->setop_rti, ndim + 1, exprType((Node *) a0),
								 exprTypmod((Node *) a0), exprCollation((Node *) a0), 0);

		linitial_node(TargetEntry, c->args)->expr = (Expr *) kv;
		return (Node *) c;
	}
	if (it->kind == SR_DIST_UNIQUE)
	{
		Var		   *dv = makeVar(sr->setop_rti, ndim + it->state_col, INT8OID, -1, InvalidOid, 0);
		Aggref	   *s = sum_of_expr((Expr *) dv);

		return (Node *) makeFuncExpr(F_INT8_NUMERIC, INT8OID, list_make1(s), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL);
	}
	if (it->kind == SR_MINMAX)
	{
		Aggref	   *c = copyObject(it->orig);
		Var		   *mv = makeVar(sr->setop_rti, ndim + it->state_col, c->aggtype, -1, c->aggcollid, 0);

		c->args = sift_agg_arg_list((Expr *) mv);
		c->aggfilter = NULL;
		return (Node *) c;
	}
	if (it->kind == SR_COUNT)
	{
		Var		   *cv = makeVar(sr->setop_rti, ndim + it->state_col, INT8OID, -1, InvalidOid, 0);
		Aggref	   *s = sum_of_expr(mul_by_copies((Expr *) cv, INT8OID, copies));

		return (Node *) makeFuncExpr(F_INT8_NUMERIC, INT8OID, list_make1(s), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL);
	}
	if (it->kind == SR_SUM)
	{
		Oid			st = it->orig->aggtype;
		Var		   *sv = makeVar(sr->setop_rti, ndim + it->state_col, st, -1, InvalidOid, 0);
		Aggref	   *s = sum_of_expr(mul_by_copies((Expr *) sv, st, copies));

		return coerce_to_target_type(NULL, (Node *) s, s->aggtype, st, -1,
									 COERCION_EXPLICIT, COERCE_IMPLICIT_CAST, -1);
	}
	{
		const Aggref *sagg = list_nth_node(Aggref, sr->state_aggs,
										   it->state_col - list_length(sr->fact_gcols) - 1);
		Oid			st = sagg->aggtype;
		Oid			out_t = it->orig->aggtype;
		Var		   *sv = makeVar(sr->setop_rti, ndim + it->state_col, st, -1, InvalidOid, 0);
		Var		   *cv = makeVar(sr->setop_rti, ndim + it->state_col2, INT8OID, -1, InvalidOid, 0);
		Aggref	   *num_agg = sum_of_expr(mul_by_copies((Expr *) sv, st, copies));
		Aggref	   *den_agg = sum_of_expr(mul_by_copies((Expr *) cv, INT8OID, copies));
		Expr	   *num_e = (Expr *) num_agg;
		Expr	   *den_e = (Expr *) den_agg;
		Oid			eq_op,
					div_op;
		OpExpr	   *eq_zero,
				   *div_e;
		CaseWhen   *w = makeNode(CaseWhen);
		CaseExpr   *ce = makeNode(CaseExpr);

		if (out_t == FLOAT8OID)
		{
			if (num_agg->aggtype != FLOAT8OID)
				num_e = (Expr *) makeFuncExpr(F_FLOAT8_FLOAT4, FLOAT8OID, list_make1(num_e), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL);
			den_e = (Expr *) makeFuncExpr(F_FLOAT8_NUMERIC, FLOAT8OID, list_make1(den_e), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL);
		}
		else if (num_agg->aggtype != NUMERICOID)
			num_e = (Expr *) coerce_to_target_type(NULL, (Node *) num_e, num_agg->aggtype, NUMERICOID, -1,
												   COERCION_EXPLICIT, COERCE_IMPLICIT_CAST, -1);

		eq_op = OpernameGetOprid(list_make1(makeString("=")), exprType((Node *) den_e), exprType((Node *) den_e));
		eq_zero = (OpExpr *) make_opclause(eq_op, BOOLOID, false, copyObject(den_e),
										   out_t == FLOAT8OID
										   ? (Expr *) makeConst(FLOAT8OID, -1, InvalidOid, sizeof(float8), Float8GetDatum(0.0), false, true)
										   : (Expr *) makeFuncExpr(F_NUMERIC_INT4, NUMERICOID,
																   list_make1(makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum(0), false, true)),
																   InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL),
										   InvalidOid, InvalidOid);
		eq_zero->opfuncid = get_opcode(eq_op);
		div_op = OpernameGetOprid(list_make1(makeString("/")), out_t, out_t);
		div_e = (OpExpr *) make_opclause(div_op, out_t, false, num_e, den_e, InvalidOid, InvalidOid);
		div_e->opfuncid = get_opcode(div_op);

		w->expr = (Expr *) eq_zero;
		w->result = (Expr *) makeNullConst(out_t, -1, InvalidOid);
		w->location = -1;
		ce->casetype = out_t;
		ce->casecollid = InvalidOid;
		ce->args = list_make1(w);
		ce->defresult = (Expr *) div_e;
		ce->location = -1;
		return (Node *) ce;
	}
}

static Node *
rewrite_outer_expr(Node *n, const SharedReduce *sr)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Aggref))
	{
		foreach_ptr(SharedAggItem, it, sr->aggs)
			if (equal(it->orig, n))
				return build_outer_agg(sr, it);
	}
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup == 0 && v->varno == sr->setop_rti)
		{
			const int	ndim = list_length(sr->dim_gcols);

			if (sr->is_fact_col[v->varattno - 1])
			{
				const AttrNumber fatt = sr->fact_att_of[v->varattno - 1];
				int			pos = 0;

				foreach_int(g, sr->fact_gcols)
				{
					pos++;
					if (g == fatt)
						return (Node *) makeVar(sr->setop_rti, ndim + pos, v->vartype, v->vartypmod, v->varcollid, 0);
				}
			}
			else
			{
				int			pos = 0;

				foreach_int(d, sr->dim_gcols)
				{
					pos++;
					if (d == v->varattno)
						return (Node *) makeVar(sr->setop_rti, pos, v->vartype, v->vartypmod, v->varcollid, 0);
				}
			}
		}
	}
	return expression_tree_mutator(n, rewrite_outer_expr, (void *) sr);
}

bool
sift_shared_reduce_apply(SharedReduce *sr)
{
	Query	   *states_q = build_states_query(sr);
	CommonTableExpr *states_cte;
	char	   *states_name = pstrdup("_sift_sr");
	Query	  **new_arms;
	List	   *names = NIL;
	Index		leftmost;
	int			resno = 0;

	if (states_q == NULL)
		return false;
	sr->copies_col = list_length(sr->dim_gcols) + list_length(states_q->targetList) + 1;
	new_arms = palloc_array(Query *, sr->narms);
	for (int i = 0; i < sr->narms; i++)
	{
		new_arms[i] = build_rewritten_arm(sr, &sr->arms[i], states_q, states_name);
		if (new_arms[i] == NULL)
			return false;
	}

	states_cte = makeNode(CommonTableExpr);
	states_cte->ctename = states_name;
	states_cte->ctematerialized = CTEMaterializeAlways;
	states_cte->ctequery = (Node *) states_q;
	states_cte->location = -1;
	states_cte->cterefcount = sr->narms;
	sr->fact_cte->cterefcount = 1;
	sr->fact_cte->ctematerialized = CTEMaterializeDefault;
	sr->q->cteList = list_insert_nth(sr->q->cteList, sr->fact_cte_idx + 1, states_cte);

	foreach_node(TargetEntry, te, new_arms[0]->targetList)
		names = lappend(names, makeString(pstrdup(te->resname)));
	for (int i = 0; i < sr->narms; i++)
	{
		RangeTblEntry *arte = rt_fetch(sr->arms[i].ref_rti, sr->setop->rtable);

		arte->subquery = new_arms[i];
		arte->eref->colnames = list_copy(names);
	}
	update_setop_cols(sr->setop->setOperations, new_arms[0]->targetList);
	leftmost = sr->arms[0].ref_rti;
	sr->setop->targetList = NIL;
	foreach_node(TargetEntry, te, new_arms[0]->targetList)
	{
		Var		   *v = makeVar(leftmost, ++resno, exprType((Node *) te->expr),
								exprTypmod((Node *) te->expr), exprCollation((Node *) te->expr), 0);

		sr->setop->targetList = lappend(sr->setop->targetList, makeTargetEntry((Expr *) v, resno, pstrdup(te->resname), false));
	}
	rt_fetch(sr->setop_rti, sr->q->rtable)->eref->colnames = names;

#if PG_VERSION_NUM >= 180000
	foreach_node(RangeTblEntry, rte, sr->q->rtable)
		if (rte->rtekind == RTE_GROUP)
			rte->groupexprs = (List *) rewrite_outer_expr((Node *) rte->groupexprs, sr);
#endif
	foreach_node(TargetEntry, te, sr->q->targetList)
		te->expr = (Expr *) rewrite_outer_expr((Node *) te->expr, sr);
	sr->q->havingQual = rewrite_outer_expr(sr->q->havingQual, sr);
	return true;
}

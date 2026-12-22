/* col/f2/agg/zones.c - the OR quals of the aggregate scan of an index of format major 2 (SiftAggSpec.vqual), and its equalities of a periodic calendar step, as zone tests of its granules */
/* check-memory: allow-allocs the zone tests follow the quals and dimensions of one statement */
#include "postgres.h"

#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "executor/executor.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/ht/ht.h"
#include "agg/pg_exec.h"
#include "agg/qual/bqual.h"
#include "agg/qual/qual.h"
#include "agg/star/run.h"
#include "agg/unnest/jsonb.h"
#include "col/am.h"
#include "col/am/preds.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/pred/pred.h"
#include "col/f2/sink/sink.h"
#include "col/f2/store/store.h"
#include "core/compat.h"

extern const Node *sift_f2_agg_strip_relabel_node(const Node *e);
extern bool sift_f2_agg_eval_const_or_runtime(const SiftAggSpec *spec, const Node *r, Datum *out, bool *isnull);

static bool
dyn_const_text_eq(const Node *n, const char *lit)
{
	const Const *c = (const Const *) sift_f2_agg_strip_relabel_node(n);
	text	   *t;
	size_t		len = strlen(lit);

	if (c == NULL || !IsA(c, Const) || c->constisnull || c->consttype != TEXTOID)
		return false;
	t = DatumGetTextPP(c->constvalue);
	return VARSIZE_ANY_EXHDR(t) == len && memcmp(VARDATA_ANY(t), lit, len) == 0;
}

static bool
dyn_typeof_number_key(const Node *clause, AttrNumber jsonb_att, const char **key_out)
{
	const OpExpr *op = (const OpExpr *) clause;
	const FuncExpr *fn;
	const Node *other;
	const Var  *doc;
	const char *key;

	if (clause == NULL || !IsA(clause, OpExpr) || op->opno != TextEqualOperator || list_length(op->args) != 2)
		return false;
	fn = (const FuncExpr *) sift_f2_agg_strip_relabel_node(linitial(op->args));
	other = lsecond(op->args);
	if (fn == NULL || !IsA(fn, FuncExpr) || fn->funcid != F_JSONB_TYPEOF)
	{
		fn = (const FuncExpr *) sift_f2_agg_strip_relabel_node(other);
		other = linitial(op->args);
		if (fn == NULL || !IsA(fn, FuncExpr) || fn->funcid != F_JSONB_TYPEOF)
			return false;
	}
	if (list_length(fn->args) != 1 || !dyn_const_text_eq(other, "number"))
		return false;
	if (!sift_agg_json_member((const Expr *) linitial(fn->args), false, &doc, &key))
		return false;
	if (doc->varno != SIFT_AGG_BQ_RELID || doc->varlevelsup != 0)
		return false;
	if (jsonb_att > 0 && doc->varattno != jsonb_att)
		return false;
	*key_out = key;
	return true;
}

static AttrNumber
dyn_host_attno(Relation host, TupleDesc td, const Var *doc)
{
	Form_pg_attribute att;

	if (doc->varno != SIFT_AGG_BQ_RELID || doc->varlevelsup != 0 || doc->varattno <= 0)
		return 0;
	if (host->rd_rel->relkind == RELKIND_INDEX)
	{
		for (int i = 0; i < td->natts; i++)
			if (host->rd_index->indkey.values[i] == doc->varattno)
			{
				att = TupleDescAttr(td, i);
				return !att->attisdropped && att->atttypid == JSONBOID ? (AttrNumber) (i + 1) : 0;
			}
		return 0;
	}
	if (doc->varattno > td->natts)
		return 0;
	att = TupleDescAttr(td, doc->varattno - 1);
	return !att->attisdropped && att->atttypid == JSONBOID ? doc->varattno : 0;
}

static bool
dyn_member_var(const SiftAggSpec *spec, TupleDesc td, const Node *n, bool want_str,
			   AttrNumber *attno_out, const char **key_out, Oid *ltype_out)
{
	const Node *e = sift_f2_agg_strip_relabel_node(n);
	const Var  *v;
	SiftAggCol	col;
	List	   *path;
	Form_pg_attribute att;

	if (e == NULL || !IsA(e, Var))
		return false;
	v = (const Var *) e;
	if (v->varno != SIFT_AGG_BQ_RELID || v->varlevelsup != 0 || !sift_agg_vatt_is_member(v->varattno))
		return false;
	col = sift_agg_member_col(spec, v->varattno);
	path = sift_agg_member_path(spec, col.jmember);
	if (list_length(path) != 1 || col.attno <= 0 || col.attno > td->natts)
		return false;
	att = TupleDescAttr(td, col.attno - 1);
	if (att->attisdropped || att->atttypid != JSONBOID)
		return false;
	if (want_str)
	{
		if (col.typid != TEXTOID || col.jsonb_cast)
			return false;
	}
	else if (col.typid != INT8OID && col.typid != INT4OID && col.typid != INT2OID)
		return false;
	*attno_out = col.attno;
	*key_out = strVal(linitial(path));
	if (ltype_out != NULL)
		*ltype_out = col.typid;
	return true;
}

static bool
dyn_extract_int_expr(const SiftAggSpec *spec, Relation host, const Node *n, TupleDesc td,
					 AttrNumber *attno_out, const char **key_out, Oid *ltype_out, bool *case_guarded)
{
	const Node *e = sift_f2_agg_strip_relabel_node(n);
	const char *guard_key = NULL;
	const Var  *doc;
	const char *key;
	Oid			typid;
	AttrNumber	hatt;

	*case_guarded = false;
	if (e != NULL && IsA(e, CaseExpr))
	{
		const CaseExpr *ce = (const CaseExpr *) e;
		const CaseWhen *cw;

		if (ce->arg != NULL || list_length(ce->args) != 1)
			return false;
		if (ce->defresult != NULL && (!IsA(ce->defresult, Const) || !((const Const *) ce->defresult)->constisnull))
			return false;
		cw = linitial_node(CaseWhen, ce->args);
		if (!dyn_typeof_number_key((const Node *) cw->expr, 0, &guard_key))
			return false;
		*case_guarded = true;
		e = sift_f2_agg_strip_relabel_node((const Node *) cw->result);
	}
	if (e == NULL)
		return false;
	if (dyn_member_var(spec, td, e, false, attno_out, key_out, ltype_out))
	{
		if (guard_key != NULL && strcmp(guard_key, *key_out) != 0)
			return false;
		return true;
	}
	if (IsA(e, CoerceViaIO))
	{
		const CoerceViaIO *cio = (const CoerceViaIO *) e;

		typid = cio->resulttype;
		if (typid != INT8OID && typid != INT4OID && typid != INT2OID)
			return false;
		if (!sift_agg_json_member(cio->arg, true, &doc, &key))
			return false;
	}
	else if (IsA(e, FuncExpr))
	{
		const FuncExpr *fn = (const FuncExpr *) e;

		typid = fn->funcresulttype;
		if (list_length(fn->args) != 1 || (typid != INT8OID && typid != INT4OID && typid != INT2OID))
			return false;
		if (!sift_agg_json_member((const Expr *) linitial(fn->args), false, &doc, &key))
			return false;
	}
	else
		return false;
	hatt = dyn_host_attno(host, td, doc);
	if (hatt == 0)
		return false;
	if (guard_key != NULL)
	{
		const CaseExpr *ce = (const CaseExpr *) sift_f2_agg_strip_relabel_node(n);
		const CaseWhen *cw = linitial_node(CaseWhen, ce->args);
		const char *gk2 = NULL;

		if (!dyn_typeof_number_key((const Node *) cw->expr, doc->varattno, &gk2) || strcmp(gk2, key) != 0)
			return false;
	}
	*attno_out = hatt;
	*key_out = key;
	*ltype_out = typid;
	return true;
}

const SiftDynPred *
sift_f2_agg_dyn_preds(const SiftAggSpec *spec, Relation host, int *n)
{
	TupleDesc	tupdesc;
	bool		has_jsonb = false;
	SiftDynPred *out;
	int			nout = 0;

	*n = 0;
	if (spec->vqual == NIL || host == NULL ||
		(host->rd_rel->relkind != RELKIND_RELATION && host->rd_rel->relkind != RELKIND_INDEX))
		return NULL;
	tupdesc = RelationGetDescr(host);
	for (int a = 1; a <= tupdesc->natts; a++)
	{
		Form_pg_attribute att = TupleDescAttr(tupdesc, a - 1);

		if (!att->attisdropped && att->atttypid == JSONBOID)
		{
			has_jsonb = true;
			break;
		}
	}
	if (!has_jsonb)
		return NULL;
	out = palloc(list_length(spec->vqual) * sizeof(SiftDynPred));
	foreach_ptr(Node, clause, spec->vqual)
	{
		const OpExpr *op;
		Oid			opno;
		const Node *lhs,
				   *rhs;
		const Var  *doc;
		AttrNumber	attno = 0;
		const char *key;
		Oid			ltype;
		bool		case_guarded = false;
		Datum		val;
		bool		isnull = false;

		if (!IsA(clause, OpExpr) || list_length(((const OpExpr *) clause)->args) != 2)
			continue;
		op = (const OpExpr *) clause;
		opno = op->opno;
		lhs = linitial(op->args);
		rhs = lsecond(op->args);
		/* 1. (col->>'key') = 'const' */
		if (opno == TextEqualOperator && sift_text_bytes_equal(op->inputcollid))
		{
			const Node *cnode = rhs;
			bool		matched = dyn_member_var(spec, tupdesc, lhs, true, &attno, &key, NULL);

			if (!matched && sift_agg_json_member((const Expr *) lhs, true, &doc, &key))
				matched = (attno = dyn_host_attno(host, tupdesc, doc)) != 0;
			if (!matched)
			{
				cnode = lhs;
				matched = dyn_member_var(spec, tupdesc, rhs, true, &attno, &key, NULL);
				if (!matched && sift_agg_json_member((const Expr *) rhs, true, &doc, &key))
					matched = (attno = dyn_host_attno(host, tupdesc, doc)) != 0;
				if (!matched)
					continue;
			}
			if (exprType(cnode) == TEXTOID && sift_f2_agg_eval_const_or_runtime(spec, cnode, &val, &isnull) && !isnull)
			{
				text	   *t = DatumGetTextPP(val);
				uint32		slen = VARSIZE_ANY_EXHDR(t);
				char	   *copy = palloc(slen + 1);

				memcpy(copy, VARDATA_ANY(t), slen);
				copy[slen] = '\0';
				out[nout++] = (SiftDynPred) {
					.attno = attno, .key = pstrdup(key), .klen = (uint32) strlen(key),
					.kind = SIFT_DYNP_STR_EQ, .str = copy, .slen = slen,
					.unambig_str = sift_agg_json_text_unambiguous(copy)
				};
				continue;
			}
		}
		/* 2. (col->>'key')::int8/int4/int2 <op> const (or CASE WHEN jsonb_typeof(...)='number' THEN ... END <op> const) */
		if (!dyn_extract_int_expr(spec, host, lhs, tupdesc, &attno, &key, &ltype, &case_guarded))
		{
			opno = get_commutator(opno);
			if (!OidIsValid(opno) || !dyn_extract_int_expr(spec, host, rhs, tupdesc, &attno, &key, &ltype, &case_guarded))
				continue;
			rhs = lhs;
		}
		if (sift_int_pair(ltype, exprType(rhs)) && sift_f2_agg_eval_const_or_runtime(spec, rhs, &val, &isnull) && !isnull)
		{
			Oid			rtype = exprType(rhs);
			Oid			family = get_opclass_family(GetDefaultOpClass(ltype, BTREE_AM_OID));
			int			strat = get_op_opfamily_strategy(opno, family);
			int64		v = rtype == INT2OID ? DatumGetInt16(val) : rtype == INT4OID ? DatumGetInt32(val) : DatumGetInt64(val);
			bool		guarded = case_guarded;
			SiftDynPred dp = {.attno = attno, .key = pstrdup(key), .klen = (uint32) strlen(key)};

			if (!guarded)
				foreach_ptr(Node, gclause, spec->vqual)
				{
					const char *gk;

					if (dyn_typeof_number_key(gclause, attno, &gk) && strcmp(gk, key) == 0)
					{
						guarded = true;
						break;
					}
				}
			dp.guarded_num = guarded;
			if (strat == BTEqualStrategyNumber)
			{
				dp.kind = SIFT_DYNP_I64_EQ;
				dp.lo = dp.hi = v;
			}
			else if (strat == BTGreaterStrategyNumber && v < PG_INT64_MAX)
			{
				dp.kind = SIFT_DYNP_I64_RANGE;
				dp.lo = v + 1;
				dp.hi = PG_INT64_MAX;
			}
			else if (strat == BTGreaterEqualStrategyNumber)
			{
				dp.kind = SIFT_DYNP_I64_RANGE;
				dp.lo = v;
				dp.hi = PG_INT64_MAX;
			}
			else if (strat == BTLessStrategyNumber && v > PG_INT64_MIN)
			{
				dp.kind = SIFT_DYNP_I64_RANGE;
				dp.lo = PG_INT64_MIN;
				dp.hi = v - 1;
			}
			else if (strat == BTLessEqualStrategyNumber)
			{
				dp.kind = SIFT_DYNP_I64_RANGE;
				dp.lo = PG_INT64_MIN;
				dp.hi = v;
			}
			else
				continue;
			out[nout++] = dp;
		}
	}
	*n = nout;
	return nout > 0 ? out : NULL;
}

void
sift_f2_agg_scan_set_dyn(IndexScanDesc scan, const SiftAggSpec *spec, Relation index)
{
	int			ndyn = 0;
	const SiftDynPred *dyn = sift_f2_agg_dyn_preds(spec, index, &ndyn);

	if (ndyn > 0)
		sift_f2_scan_set_dyn_preds(scan, dyn, ndyn);
}

/*
 * col/f2/agg/preagg_pred_dpred.c - dictionary predicate mask evaluation for preagg.
 */
#include "postgres.h"

#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/params.h"
#include "utils/builtins.h"
#include "utils/memutils.h"

#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_internal.h"

typedef struct DictPredParamCtx
{
	AttrNumber	attno;
	Oid			vartype;
	int32		typmod;
	Oid			collid;
} DictPredParamCtx;

static Node *
dpred_var_to_param_mutator(Node *node, void *context)
{
	const DictPredParamCtx *ctx = (const DictPredParamCtx *) context;

	if (node == NULL)
		return NULL;
	if (IsA(node, Var))
	{
		const Var  *v = (const Var *) node;

		if (v->varattno == ctx->attno && v->varlevelsup == 0)
		{
			Param	   *p = makeNode(Param);

			p->paramkind = PARAM_EXTERN;
			p->paramid = 1;
			p->paramtype = ctx->vartype;
			p->paramtypmod = ctx->typmod;
			p->paramcollid = ctx->collid;
			p->location = v->location;
			return (Node *) p;
		}
	}
	return expression_tree_mutator(node, dpred_var_to_param_mutator, context);
}

void
sift_agg_preagg_dpred_eval_mask(const SiftPreaggDictPred *dp, const SiftGranuleDict *dict,
								SiftPreaggDictMask *mask, MemoryContext pcx)
{
	MemoryContext old;
	MemoryContext scratch;
	DictPredParamCtx pctx;
	Node	   *expr;
	ExprContext *econtext;
	ExprState  *estate;
	ParamListInfo pli;
	bool		isnull;
	Datum		res;
	uint32		n = dict->n;
	uint32		nwords = (n + 63u) >> 6;

	old = MemoryContextSwitchTo(pcx);
	mask->dict = dict;
	mask->n = n;
	mask->null_pass = false;
	mask->bits = nwords > 0 ? palloc0(nwords * sizeof(uint64)) : NULL;
	MemoryContextSwitchTo(old);

	scratch = AllocSetContextCreate(CurrentMemoryContext, "sift_preagg_dpred", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(scratch);
	pctx = (DictPredParamCtx) {
		.attno = dp->attno,
		.vartype = dp->vartype,
		.typmod = dp->typmod,
		.collid = dp->collid
	};
	expr = dpred_var_to_param_mutator(dp->expr, &pctx);
	econtext = CreateStandaloneExprContext();
	pli = makeParamList(1);
	pli->params[0].ptype = dp->vartype;
	pli->params[0].pflags = PARAM_FLAG_CONST;
	pli->params[0].isnull = true;
	pli->params[0].value = (Datum) 0;
	econtext->ecxt_param_list_info = pli;
	estate = ExecInitExpr((Expr *) expr, NULL);

	res = ExecEvalExpr(estate, econtext, &isnull);
	mask->null_pass = !isnull && DatumGetBool(res);
	for (uint32 code = 0; code < n; code++)
	{
		const char *s = dict->bytes + dict->off[code];
		const uint32 len = dict->off[code + 1] - dict->off[code];
		text	   *t;

		ResetExprContext(econtext);
		t = cstring_to_text_with_len(s, (int) len);
		pli->params[0].isnull = false;
		pli->params[0].value = PointerGetDatum(t);
		res = ExecEvalExpr(estate, econtext, &isnull);
		if (!isnull && DatumGetBool(res))
			mask->bits[code >> 6] |= UINT64CONST(1) << (code & 63);
		pfree(t);
	}
	FreeExprContext(econtext, true);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
}

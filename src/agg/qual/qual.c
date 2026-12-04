/*
 * agg/qual/qual.c - the <> and NOT LIKE quals of the aggregate scan (agg/qual/qual.h).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/stratnum.h"
#include "executor/executor.h"
#include "executor/nodeIndexscan.h"
#include "mb/pg_wchar.h"
#include "nodes/nodeFuncs.h"
#include "utils/lsyscache.h"

#include "agg/qual/qual.h"
#include "col/am/preds.h"
#include "col/like/simd.h"

int
sift_agg_qual_private_strategy(Oid opno, Oid opfamily)
{
	const Oid	neg = get_negator(opno);
	int			strat;

	if (!OidIsValid(neg))
		return 0;
	strat = get_op_opfamily_strategy(neg, opfamily);
	return strat == BTEqualStrategyNumber ? COL_STRAT_NE : strat == COL_STRAT_LIKE ? COL_STRAT_NOT_LIKE : 0;
}

bool
sift_agg_qual_like_exact(const Const *pattern)
{
	const text *t;
	uint8	   *lit;
	uint32		litlen;
	bool		exact;

	if (pattern->constisnull || (GetDatabaseEncoding() != PG_UTF8 && pg_database_encoding_max_length() > 1))
		return false;
	t = DatumGetTextPP(pattern->constvalue);
	lit = palloc(VARSIZE_ANY_EXHDR(t) + 1);
	exact = sift_like_parse((const uint8 *) VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t), lit, &litlen) == SIFT_LIKE_CONTAINS && litlen >= SIFT_LIKE_INFIX_MIN;
	pfree(lit);
	return exact;
}

static bool
is_private(const Node *qual, Relation index)
{
	const OpExpr *op;

	if (!IsA(qual, OpExpr))
		return false;
	op = (const OpExpr *) qual;
	return get_op_opfamily_strategy(op->opno, index->rd_opfamily[((const Var *) linitial(op->args))->varattno - 1]) == 0;
}

void
sift_agg_qual_scankeys(PlanState *ps, List *jsonqual, Relation index, List *quals, int extra, ScanKey *keys, int *nkeys, IndexRuntimeKeyInfo **rtkeys, int *nrt)
{
	List	   *standard = NIL,
			   *own = NIL;
	ScanKey		std_keys;
	IndexRuntimeKeyInfo *std_rt;
	int			nstd = 0,
				nstd_rt = 0,
				at;

	foreach_ptr(Node, qual, quals)
		if (is_private(qual, index))
			own = lappend(own, qual);
		else
			standard = lappend(standard, qual);
	ExecIndexBuildScanKeys(ps, index, standard, false, &std_keys, &nstd, &std_rt, &nstd_rt, NULL, NULL);
	*keys = palloc(Max(nstd + list_length(own) + list_length(jsonqual) + extra, 1) * sizeof(ScanKeyData));
	*rtkeys = palloc(Max(nstd_rt + list_length(own), 1) * sizeof(IndexRuntimeKeyInfo));
	*nrt = nstd_rt;
	memcpy(*keys, std_keys, nstd * sizeof(ScanKeyData));
	for (int i = 0; i < nstd_rt; i++)
	{
		(*rtkeys)[i] = std_rt[i];
		(*rtkeys)[i].scan_key = *keys + (std_rt[i].scan_key - std_keys);
	}
	at = nstd;
	foreach_node(OpExpr, op, own)
	{
		const Var  *v = linitial(op->args);
		Expr	   *arg = lsecond(op->args);
		ScanKey		k = *keys + at++;

		/* Private strategies (<>, NOT LIKE) never invoke sk_func; avoid ScanKeyEntryInitialize(..., InvalidOid) which asserts SK_SEARCHNULL|SK_SEARCHNOTNULL. */
		*k = (ScanKeyData) {
			.sk_attno = v->varattno,
			.sk_strategy = sift_agg_qual_private_strategy(op->opno, index->rd_opfamily[v->varattno - 1]),
			.sk_subtype = exprType((Node *) arg),
			.sk_collation = op->inputcollid
		};
		/* a parameter: ExecIndexEvalRuntimeKeys sets the argument (and SK_ISNULL) before each start of the scan, as for the keys of the operator class */
		if (IsA(arg, Const))
			k->sk_argument = castNode(Const, arg)->constvalue;
		else
			(*rtkeys)[(*nrt)++] = (IndexRuntimeKeyInfo) {.scan_key = k,.key_expr = ExecInitExpr(arg, ps),.key_toastable = TypeIsToastable(exprType((Node *) arg))};
	}
	*nkeys = at;
	sift_agg_json_append_scankeys(jsonqual, RelationGetRelid(index), false, *keys, nkeys);
}

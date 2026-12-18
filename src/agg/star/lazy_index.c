/*
 * agg/star/lazy_index.c - IndexOnlyScan expression rewriting and B-tree index
 * column/const-prefix matching for lazy dimension probing.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/nbtree.h"
#include "access/skey.h"
#include "catalog/pg_type.h"
#include "nodes/nodeFuncs.h"
#include "parser/parsetree.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "agg/star/lazy_int.h"

static const Node *
strip_relabel(const Node *e)
{
	while (e != NULL && IsA(e, RelabelType))
		e = (const Node *) ((const RelabelType *) e)->arg;
	return e;
}

const Var *
sift_star_lazy_resolve_ios_var(PlanState *scan_ps, const Var *v)
{
	if (v != NULL && IsA(scan_ps->plan, IndexOnlyScan) && v->varno == INDEX_VAR)
	{
		const IndexOnlyScan *ios = (const IndexOnlyScan *) scan_ps->plan;
		const TargetEntry *te = get_tle_by_resno(ios->indextlist, v->varattno);
		const Node *e = te != NULL ? strip_relabel((const Node *) te->expr) : NULL;

		return e != NULL && IsA(e, Var) ? (const Var *) e : NULL;
	}
	return v;
}

Node *
sift_star_lazy_rewrite_ios_expr(Node *node, void *ctx)
{
	if (node == NULL)
		return NULL;
	if (IsA(node, Var) && ((const Var *) node)->varno == INDEX_VAR)
	{
		const TargetEntry *te = get_tle_by_resno((List *) ctx, ((const Var *) node)->varattno);

		return te != NULL ? (Node *) copyObject(te->expr) : (Node *) copyObject(node);
	}
	return expression_tree_mutator(node, sift_star_lazy_rewrite_ios_expr, ctx);
}

bool
sift_star_lazy_match_index_keys_at(Relation ix, int offset, int nkeys, const AttrNumber *key_attnum,
								   const Oid *key_typid, const Oid *key_coll,
								   AttrNumber *idx_col, RegProcedure *eq_proc)
{
	uint32		used = 0;

	if (ix->rd_index->indnkeyatts < offset + nkeys)
		return false;
	for (int k = 0; k < nkeys; k++)
	{
		bool		found = false;

		for (int c = 0; c < nkeys; c++)
		{
			const int	ic = offset + c;
			Oid			opcintype;
			Oid			eq_opr;
			RegProcedure proc;

			if ((used & (UINT32_C(1) << c)) || ix->rd_index->indkey.values[ic] != key_attnum[k])
				continue;
			if ((key_typid[k] == TEXTOID || key_typid[k] == VARCHAROID || key_typid[k] == BPCHAROID) &&
				ix->rd_indcollation[ic] != key_coll[k])
				continue;
			opcintype = ix->rd_opcintype[ic];
			eq_opr = get_opfamily_member(ix->rd_opfamily[ic], opcintype, key_typid[k], BTEqualStrategyNumber);
			if (!OidIsValid(eq_opr))
				eq_opr = get_opfamily_member(ix->rd_opfamily[ic], key_typid[k], key_typid[k], BTEqualStrategyNumber);
			if (!OidIsValid(eq_opr))
				continue;
			proc = get_opcode(eq_opr);
			if (!RegProcedureIsValid(proc))
				continue;
			idx_col[k] = (AttrNumber) (ic + 1);
			eq_proc[k] = proc;
			used |= UINT32_C(1) << c;
			found = true;
			break;
		}
		if (!found)
			return false;
	}
	return true;
}

bool
sift_star_lazy_match_const_col(Relation ix, int col, const Node *ix_expr, Index scanrelid,
							   List *static_quals, ScanKeyData *skey_out)
{
	const AttrNumber attno = ix->rd_index->indkey.values[col];

	foreach_ptr(Node, q, static_quals)
	{
		const OpExpr *op = (const OpExpr *) q;

		if (!IsA(op, OpExpr) || list_length(op->args) != 2)
			continue;
		for (int side = 0; side < 2; side++)
		{
			const Node *lhs = strip_relabel(list_nth(op->args, side));
			const Node *rhs = strip_relabel(list_nth(op->args, 1 - side));
			const Const *cst;
			Oid			opno;
			RegProcedure proc;

			if (lhs == NULL || rhs == NULL || !IsA(rhs, Const))
				continue;
			cst = (const Const *) rhs;
			if (cst->constisnull)
				continue;
			if (attno > 0)
			{
				const Var  *v = (const Var *) lhs;

				if (!IsA(v, Var) || v->varno != scanrelid || v->varattno != attno || v->varlevelsup != 0)
					continue;
			}
			else if (ix_expr == NULL || !equal(lhs, strip_relabel(ix_expr)))
				continue;
			opno = side == 0 ? op->opno : get_commutator(op->opno);
			if (!OidIsValid(opno) ||
				get_op_opfamily_strategy(opno, ix->rd_opfamily[col]) != BTEqualStrategyNumber)
				continue;
			if (OidIsValid(ix->rd_indcollation[col]) && ix->rd_indcollation[col] != op->inputcollid)
				continue;
			proc = get_opcode(opno);
			if (!RegProcedureIsValid(proc))
				continue;
			if (skey_out != NULL)
			{
				ScanKeyInit(skey_out, (AttrNumber) (col + 1), BTEqualStrategyNumber, proc,
							datumCopy(cst->constvalue, cst->constbyval, cst->constlen));
				skey_out->sk_collation = ix->rd_indcollation[col];
			}
			return true;
		}
	}
	return false;
}

void
sift_star_lazy_set_index(SiftStarLazy *lz, Relation ix, const AttrNumber *idx_col, const RegProcedure *eq_proc,
						 int nconst, const ScanKeyData *const_skey, ScanDirection dir)
{
	if (lz->close_index && lz->index != NULL)
		index_close(lz->index, AccessShareLock);
	memcpy(lz->idx_col, idx_col, lz->nkeys * sizeof(*lz->idx_col));
	memcpy(lz->key_eq_proc, eq_proc, lz->nkeys * sizeof(*lz->key_eq_proc));
	lz->nconst = nconst;
	if (nconst > 0)
		memcpy(lz->const_skey, const_skey, nconst * sizeof(ScanKeyData));
	lz->index = ix;
	lz->close_index = true;
	lz->dir = dir;
}

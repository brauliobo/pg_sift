/*
 * agg/join/cut_param.c - verifies that a parameterized fact scan and its enclosing NestPaths enforce all star-filter dimensions before running fact base quals.
 */
#include "postgres.h"

#include "optimizer/appendinfo.h"
#include "optimizer/optimizer.h"
#include "utils/lsyscache.h"

#include "agg/join/pairs.h"

typedef struct EqNode
{
	const Node *node;
	const RestrictInfo *seed;
} EqNode;

static Relids
rels_of(const Path *p)
{
	return bms_copy(IS_OTHER_REL(p->parent) ? p->parent->top_parent_relids : p->parent->relids);
}

static const Node *
strip_relabel(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}

static bool
join_eq_rinfo(const RestrictInfo *ri)
{
	return ri->can_join && (OidIsValid(ri->hashjoinoperator) || ri->mergeopfamilies != NIL) &&
		IsA(ri->clause, OpExpr) && list_length(((const OpExpr *) ri->clause)->args) == 2;
}

static bool
opno_matches_ri(Oid opno, const RestrictInfo *ri)
{
	bool		match = ((const OpExpr *) ri->clause)->opno == opno;

	foreach_oid(opf, ri->mergeopfamilies)
		match |= op_in_opfamily(opno, opf);
	return match;
}

static bool
eq_ops_compatible(const RestrictInfo *a, const RestrictInfo *b)
{
	const OpExpr *oa = (const OpExpr *) a->clause;
	const OpExpr *ob = (const OpExpr *) b->clause;
	bool		match = (a->parent_ec != NULL && a->parent_ec == b->parent_ec) || oa->opno == ob->opno;

	foreach_oid(opf, a->mergeopfamilies)
		match |= list_member_oid(b->mergeopfamilies, opf);
	return oa->inputcollid == ob->inputcollid && match;
}

/* RestrictInfos unconditionally enforced by p's index quals before qpqual (Filter) runs. */
static List *
param_scan_enforced_rinfos(const Path *p)
{
	if (IsA(p, IndexPath))
	{
		List	   *rinfos = NIL;

		foreach_node(IndexClause, ic, ((const IndexPath *) p)->indexclauses)
			rinfos = lappend(rinfos, ic->rinfo);
		return rinfos;
	}
	if (IsA(p, BitmapHeapPath))
		return param_scan_enforced_rinfos(((const BitmapHeapPath *) p)->bitmapqual);
	if (IsA(p, BitmapAndPath))
	{
		List	   *rinfos = NIL;

		foreach_ptr(Path, sub, ((const BitmapAndPath *) p)->bitmapquals)
			rinfos = list_concat(rinfos, param_scan_enforced_rinfos(sub));
		return rinfos;
	}
	if (IsA(p, BitmapOrPath))
	{
		const BitmapOrPath *bo = (const BitmapOrPath *) p;
		List	   *common;
		ListCell   *sub;

		if (bo->bitmapquals == NIL)
			return NIL;
		common = param_scan_enforced_rinfos(linitial(bo->bitmapquals));
		for_each_from(sub, bo->bitmapquals, 1)
		{
			List	   *arm = param_scan_enforced_rinfos((const Path *) lfirst(sub));
			List	   *keep = NIL;

			foreach_node(RestrictInfo, ri, common)
				if (list_member_ptr(arm, ri))
					keep = lappend(keep, ri);
			common = keep;
		}
		return common;
	}
	return NIL;
}

static void
outer_join_info(const Path *p, Relids *nonnull, List **eq_rinfos)
{
	Path	   *in = sift_agg_join_whole_input(unconstify(Path *, p));

	if (in != NULL)
	{
		outer_join_info(in, nonnull, eq_rinfos);
		return;
	}
	if (sift_agg_join_scan_path(p) ||
		((IsA(p, AppendPath) || IsA(p, MergeAppendPath)) && p->parent->reloptkind == RELOPT_BASEREL))
	{
		*nonnull = bms_join(*nonnull, rels_of(p));
		return;
	}
	if (IsA(p, NestPath) || IsA(p, HashPath) || IsA(p, MergePath))
	{
		const JoinPath *jp = (const JoinPath *) p;
		const JoinType jt = jp->jointype;

		if (jt == JOIN_INNER || jt == JOIN_SEMI)
		{
			outer_join_info(jp->outerjoinpath, nonnull, eq_rinfos);
			outer_join_info(jp->innerjoinpath, nonnull, eq_rinfos);
			*eq_rinfos = list_concat(*eq_rinfos, list_copy(jp->joinrestrictinfo));
		}
		else if (jt == JOIN_LEFT || jt == JOIN_ANTI)
			outer_join_info(jp->outerjoinpath, nonnull, eq_rinfos);
		else if (jt == JOIN_RIGHT || jt == JOIN_RIGHT_ANTI)
			outer_join_info(jp->innerjoinpath, nonnull, eq_rinfos);
	}
}

static bool
dim_key_enforced(PlannerInfo *root, const Path *scan, const SiftAggJoinDim *jd, int k,
				 const List *enforced, Relids frame_req, const List *join_rinfos)
{
	const Node *fact_probe = scan->parent->reloptkind == RELOPT_OTHER_MEMBER_REL ?
		adjust_appendrel_attrs_multilevel(root, unconstify(Node *, jd->probe[k]), scan->parent, scan->parent->top_parent) :
		unconstify(Node *, jd->probe[k]);
	const Node *target = strip_relabel((const Node *) jd->key[k]);
	List	   *eqs = NIL;
	bool		changed = true;

	if (jd->null_safe[k] || jd->kexpr[k] != NULL)
		return false;
	fact_probe = strip_relabel(fact_probe);
	foreach_node(RestrictInfo, ri, enforced)
	{
		const OpExpr *op;
		const Node *l, *r, *other;

		if (!join_eq_rinfo(ri))
			continue;
		op = (const OpExpr *) ri->clause;
		if ((OidIsValid(jd->kcoll[k]) && op->inputcollid != jd->kcoll[k]) || !opno_matches_ri(jd->kopno[k], ri))
			continue;
		l = strip_relabel(linitial(op->args));
		r = strip_relabel(lsecond(op->args));
		other = equal(l, fact_probe) ? r : equal(r, fact_probe) ? l : NULL;
		if (other == NULL || !bms_is_subset(pull_varnos(root, unconstify(Node *, other)), frame_req))
			continue;
		if (equal(other, target) && (op->opno == jd->kopno[k] || (ri->parent_ec != NULL && bms_is_subset(jd->rels, frame_req))))
			return true;
		{
			EqNode	   *en = palloc(sizeof(EqNode));

			*en = (EqNode) {.node = other,.seed = ri};
			eqs = lappend(eqs, en);
		}
	}
	while (changed && eqs != NIL)
	{
		List	   *added = NIL;

		changed = false;
		foreach_node(RestrictInfo, jri, join_rinfos)
		{
			const OpExpr *jop;
			const Node *jl, *jr;

			if (!join_eq_rinfo(jri))
				continue;
			jop = (const OpExpr *) jri->clause;
			jl = strip_relabel(linitial(jop->args));
			jr = strip_relabel(lsecond(jop->args));
			foreach_ptr(EqNode, en, eqs)
			{
				const Node *next = equal(jl, en->node) ? jr : equal(jr, en->node) ? jl : NULL;
				bool		seen = false;

				if (next == NULL || !eq_ops_compatible(en->seed, jri))
					continue;
				if (equal(next, target))
					return true;
				foreach_ptr(EqNode, prev, eqs)
					seen |= equal(prev->node, next);
				foreach_ptr(EqNode, prev, added)
					seen |= equal(prev->node, next);
				if (!seen)
				{
					EqNode	   *add = palloc(sizeof(EqNode));

					*add = (EqNode) {.node = next,.seed = en->seed};
					added = lappend(added, add);
					changed = true;
				}
			}
		}
		eqs = list_concat(eqs, added);
	}
	return false;
}

bool
sift_agg_param_scan_covers_sf_rels(PlannerInfo *root, const Path *p, const SiftAggJoinShape *sh,
								   Relids sf_rels, const SiftNestOuter *outers)
{
	const Relids req = p->param_info->ppi_req_outer;
	const int	nmain = (sh->semi || sh->test_dims != NIL) ? sh->nmain : sh->nd;
	Relids		active_rels = NULL;
	List	   *enforced;

	for (const SiftNestOuter *f = outers; f != NULL; f = f->next)
	{
		Relids		f_rels = rels_of(f->path);

		if (bms_overlap(f_rels, req))
			active_rels = bms_join(active_rels, f_rels);
		else
			bms_free(f_rels);
	}
	if (!bms_is_subset(req, active_rels) || !bms_is_subset(sf_rels, active_rels))
		return false;
	enforced = param_scan_enforced_rinfos(p);
	if (enforced == NIL)
		return false;
	for (int d = 0; d < nmain; d++)
	{
		const SiftAggJoinDim *jd = &sh->dim[d];
		const SiftNestOuter *frame = NULL;
		Relids		frame_rels = NULL;
		Relids		nonnull = NULL;
		List	   *join_rinfos = NIL;
		Relids		frame_req;

		if (!bms_overlap(jd->rels, sf_rels))
			continue;
		for (const SiftNestOuter *f = outers; f != NULL && frame == NULL; f = f->next)
		{
			Relids		f_rels = rels_of(f->path);

			if (bms_overlap(f_rels, req) && bms_is_subset(jd->rels, f_rels))
				frame = f, frame_rels = f_rels;
			else
				bms_free(f_rels);
		}
		if (frame == NULL)
			return false;
		outer_join_info(frame->path, &nonnull, &join_rinfos);
		if (!bms_is_subset(jd->rels, nonnull))
			return false;
		frame_req = bms_intersect(frame_rels, req);
		for (int k = 0; k < jd->nkeys; k++)
			if (!dim_key_enforced(root, p, jd, k, enforced, frame_req, join_rinfos))
				return false;
	}
	return true;
}

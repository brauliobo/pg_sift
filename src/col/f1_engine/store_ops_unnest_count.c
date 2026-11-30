/*
 * col/f1_engine/store_ops_unnest_count.c - count(*) of the rows whose list owns one value (arr @> ARRAY[v], v = ANY (arr): the one test of the row tests of an unnest of a Format 1 index,
 * store_ops_unnest.c) answered from the point directory of the leaf of the elements: a segment whose units are all exact and hold no list the leaves cannot hold counts the rows its directory
 * lists for the value, once, at the first unit of it the source offers; its other units add nothing. Any other unit goes to the next sink or is read, so an answer is the scan's.
 */
/* check-memory: allow-allocs the segments of one scan */
#include "col/f1_engine/store_ops_unnest.h"

#include "agg/group/int.h"
#include "agg/unnest/test.h"

typedef struct UnCount
{
	SiftF1UnitSink sink;
	SiftF1UnitSink *next;
	const UnRun *u;
	SiftColPred pred;
	SiftColValue val;
	List	   *counted;		/* the segments answered */
	List	   *read;			/* the segments that are read */
} UnCount;

static bool
pass_on(const UnCount *c, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit)
{
	return c->next != NULL && c->next->offer(c->next->arg, rd, src, unit);
}

static bool
offer(void *arg, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit)
{
	UnCount    *c = arg;
	const void *seg = unit->nsu == 0 ? rd->unit_seg(src, unit) : NULL;
	AggAcc		acc = {0};
	uint64		rows;

	if (seg == NULL || list_member_ptr(c->read, seg) || !sift_agg_group_takes_cells(c->u->pipe->group))
		return pass_on(c, rd, src, unit);
	if (!list_member_ptr(c->counted, seg))
	{
		if (!rd->seg_elem_count(src, unit, &c->pred, &rows))
		{
			c->read = lappend(c->read, (void *) seg);
			return pass_on(c, rd, src, unit);
		}
		c->counted = lappend(c->counted, (void *) seg);
		acc.n = (int64) rows;
		sift_agg_group_merge_cells(c->u->pipe->group, NULL, &acc, 1);
	}
	c->u->stats->grans_preagg++;
	return true;
}

/* the statement is count(*) alone of the rows one test keeps, over an index */
static bool
spec_ok(const UnRun *u)
{
	const SiftAggSpec *spec = u->spec;
	const SiftAggExt *x = u->x;

	return spec->nkeys == 0 && spec->naggs == 1 && spec->agg[0].kind == SAGG_COUNT_STAR && spec->agg[0].fclause == 0 && spec->nsets == 0 && spec->nfilters == 0 && spec->nfuncs == 0 &&
		spec->text_queries == NIL && spec->jsonqual == NIL && spec->vqual == NIL && spec->pgexpr == NIL && spec->indexqual == NIL && !spec->rows && !spec->is_table && !spec->tid_range &&
		u->has_elems && x->row_tests && x->ndims == 0 && x->nrcol == 0 && x->resid == NIL && x->nstreams == 0 && x->where == NIL && x->elem_where == NIL && x->ntests == 1 &&
		x->test[0].need == 1 && x->test[0].ncmps == 0;
}

/* the one test is one part of one equality of the element with a constant: its predicate on the leaf of the elements */
static bool
bind_pred(UnCount *c, const UnRun *u)
{
	const List *parts = linitial((const List *) linitial(u->x->test_quals));
	bool		calls;
	const List *eqs = sift_agg_ext_required_elems(u->x, 0, &calls);

	return list_length(parts) == 1 && list_length(linitial(parts)) == 1 && list_length(eqs) == 1 && sift_agg_elem_leaf_pred(&u->x->elem, linitial(eqs), &c->pred, &c->val);
}

SiftF1UnitSink *
sift_f1_unnest_count_begin(const UnRun *u, SiftF1UnitSink *next)
{
	UnCount    *c;

	if (!spec_ok(u))
		return next;
	c = palloc0(sizeof(UnCount));
	if (!bind_pred(c, u))
	{
		pfree(c);
		return next;
	}
	c->u = u;
	c->next = next;
	c->sink = (SiftF1UnitSink) {.offer = offer,.arg = c};
	return &c->sink;
}

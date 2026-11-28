/*
 * agg/group/order.c - the groups of the node in the order of SiftV6Spec.ord (agg/group/order.h). The node's tuple is sorted as it is, with one more column for each item whose NULLs sort as
 * a constant (a COALESCE(key, constant) of the parent): that column is the key with the constant in place of NULL, and the tuple leaves without it.
 */
#include "postgres.h"

#include "access/tupdesc.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/primnodes.h"
#include "utils/memutils.h"
#include "utils/tuplesort.h"

#include "agg/group/order.h"
#include "core/compat.h"
#include "core/memtrack.h"

struct SiftV6Order
{
	Tuplesortstate *sort;
	TupleTableSlot *in;			/* the node's tuple and the substituted keys, as the sort takes it */
	TupleTableSlot *out;		/* ... and as it gives it back */
	int			natts;			/* the columns of the node's tuple */
	uint64		groups;
};

static const Const *
subst_of(const SiftV6Spec *spec, int i)
{
	return spec->ord_subst != NIL ? list_nth(spec->ord_subst, i) : NULL;
}

/* The node's columns, then one for each item whose NULLs sort as a constant */
static TupleDesc
sort_desc(const SiftV6Spec *spec, TupleDesc node)
{
	int			nsubst = 0;
	TupleDesc	d;

	for (int i = 0; i < spec->nord; i++)
		nsubst += subst_of(spec, i) != NULL;
	d = CreateTemplateTupleDesc(node->natts + nsubst);
	for (int a = 0; a < node->natts; a++)
		TupleDescCopyEntry(d, a + 1, node, a + 1);
	for (int i = 0, a = node->natts; i < spec->nord; i++)
	{
		const Const *c = subst_of(spec, i);

		if (c == NULL)
			continue;
		TupleDescCopyEntry(d, ++a, node, spec->ord[i].pos + 1);
	}
	sift_tupdesc_finalize(d);
	return d;
}

static void
sort_begin(SiftV6Order *o, const SiftV6Spec *spec, TupleDesc desc)
{
	AttrNumber	att[SIFT_V6_MAX_TOPK_ITEMS];
	Oid			op[SIFT_V6_MAX_TOPK_ITEMS],
				coll[SIFT_V6_MAX_TOPK_ITEMS];
	bool		nulls_first[SIFT_V6_MAX_TOPK_ITEMS];

	for (int i = 0, extra = o->natts; i < spec->nord; i++)
	{
		att[i] = subst_of(spec, i) != NULL ? ++extra : spec->ord[i].pos + 1;
		op[i] = spec->ord[i].sortop;
		coll[i] = spec->ord[i].collid;
		nulls_first[i] = spec->ord[i].nulls_first;
	}
	o->sort = tuplesort_begin_heap(desc, spec->nord, att, op, coll, nulls_first, work_mem, NULL, TUPLESORT_NONE);
}

/* The node's tuple in slot, and the substituted keys, into the sort */
static void
sort_put(SiftV6Order *o, const SiftV6Spec *spec, const TupleTableSlot *slot)
{
	TupleTableSlot *in = o->in;

	ExecClearTuple(in);
	memcpy(in->tts_values, slot->tts_values, o->natts * sizeof(Datum));
	memcpy(in->tts_isnull, slot->tts_isnull, o->natts * sizeof(bool));
	for (int i = 0, a = o->natts; i < spec->nord; i++)
	{
		const Const *c = subst_of(spec, i);
		const int	pos = spec->ord[i].pos;

		if (c == NULL)
			continue;
		in->tts_values[a] = slot->tts_isnull[pos] ? c->constvalue : slot->tts_values[pos];
		in->tts_isnull[a++] = false;
	}
	ExecStoreVirtualTuple(in);
	tuplesort_puttupleslot(o->sort, in);
	o->groups++;
}

SiftV6Order *
sift_v6_order_run(MemoryContext cx, const SiftV6Spec *spec, TupleTableSlot *slot, SiftV6GroupNext next, void *arg)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	/* MEM[MEM-AGG-25]: agg transient contexts: the group order's per-group scratch (the by-reference values of one group the node makes before the sort copies them; reset after every group) */
	MemoryContext row = sift_mem_allocset_create(cx, "sift agg group order row");
	SiftV6Order *o = palloc0(sizeof(SiftV6Order));
	TupleDesc	desc;

	o->natts = slot->tts_tupleDescriptor->natts;
	desc = sort_desc(spec, slot->tts_tupleDescriptor);
	o->in = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	o->out = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	sort_begin(o, spec, desc);
	MemoryContextSwitchTo(row);
	while (next(arg, slot))
	{
		sort_put(o, spec, slot);
		MemoryContextReset(row);
	}
	MemoryContextSwitchTo(cx);
	MemoryContextDelete(row);
	tuplesort_performsort(o->sort);
	MemoryContextSwitchTo(old);
	return o;
}

bool
sift_v6_order_next(SiftV6Order *o, TupleTableSlot *slot)
{
	if (!tuplesort_gettupleslot(o->sort, true, false, o->out, NULL))
		return false;
	slot_getsomeattrs(o->out, o->natts);
	memcpy(slot->tts_values, o->out->tts_values, o->natts * sizeof(Datum));
	memcpy(slot->tts_isnull, o->out->tts_isnull, o->natts * sizeof(bool));
	return true;
}

void
sift_v6_order_end(SiftV6Order *o)
{
	tuplesort_end(o->sort);
	ExecDropSingleTupleTableSlot(o->in);
	ExecDropSingleTupleTableSlot(o->out);
}

void
sift_v6_explain_groups(const SiftV6Spec *spec, const SiftV6Order *o, uint64 spills, ExplainState *es)
{
	if (o == NULL || !es->analyze)
		return;
	if (es->format != EXPLAIN_FORMAT_TEXT)
	{
		ExplainPropertyUInteger("Groups Sorted", NULL, o->groups, es);
		ExplainPropertyInteger("Group Order Keys", NULL, spec->nord, es);
		ExplainPropertyUInteger("Group Table Spills", NULL, spills, es);
		return;
	}
	ExplainPropertyText("Group Order", spills == 0 ? psprintf(UINT64_FORMAT " groups (%d order keys)", o->groups, spec->nord) :
						psprintf(UINT64_FORMAT " groups (%d order keys), " UINT64_FORMAT " group table spills", o->groups, spec->nord, spills), es);
}

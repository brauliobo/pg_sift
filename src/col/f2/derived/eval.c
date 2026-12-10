#include "postgres.h"

#include "access/sysattr.h"
#include "executor/executor.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "catalog/pg_proc.h"
#include "utils/lsyscache.h"

#include "col/api/schema.h"
#include "col/f2/derived/derived.h"
#include "table/f2/slot.h"

static SiftColValue
cell_value(SiftCell cell, SiftCellKind kind)
{
	SiftColValue value = {.isnull = cell.isnull,.tag = cell.tag,.len = cell.slen};

	if (kind == SIFT_CELL_INT)
		value.v.i = cell.i;
	else if (kind == SIFT_CELL_F8)
		value.v.f = cell.f;
	else
		value.v.s = cell.s;
	return value;
}

Datum
sift_derived_scalar_datum(const SiftF2Store *store, Form_pg_attribute att, int leaf, SiftCell cell, MemoryContext cx)
{
	const SiftColValue value = cell_value(cell, store->kinds[leaf]);

	if (store->host->host_kind == SIFT_F2_HOST_TABLE)
	{
		SiftColDeltaPatch patch = {.vlen = cell.slen};

		memcpy(&patch.val, &value.v, sizeof(patch.val));
		return sift_f2_slot_patch_datum(store, att, store->kinds[leaf], store->scales[leaf], &patch, cx);
	}
	return sift_col_values_datum(&store->schema->cols[leaf], att->atttypid, att->attlen, att->attbyval, &value, cx);
}

static Datum
row_datum(const SiftF2Store *store, MemoryContext cx, const SiftRowBuf *rb, int r, int leaf, Form_pg_attribute att, SiftCell cell)
{
	const SiftColDef *def = &store->schema->cols[leaf];
	const int lanes = sift_col_def_value_lanes(def);
	SiftColValue values[SIFT_COL_MAX_LANES];

	if (store->host->host_kind == SIFT_F2_HOST_TABLE || lanes == 1)
		return sift_derived_scalar_datum(store, att, leaf, cell, cx);
	for (int l = 0; l < lanes; l++)
		values[l] = cell_value(sift_rowbuf_cell(rb, leaf + l, r), store->kinds[leaf + l]);
	return sift_col_values_datum(def, att->atttypid, att->attlen, att->attbyval, values, cx);
}

SiftDerivedPredicate
sift_derived_predicate_begin(Relation heap, List *quals)
{
	SiftDerivedPredicate p = {0};

	if (quals != NIL)
	{
		p.estate = CreateExecutorState();
		p.context = GetPerTupleExprContext(p.estate);
		p.qual = ExecPrepareQual(quals, p.estate);
		p.slot = MakeSingleTupleTableSlot(RelationGetDescr(heap), &TTSOpsVirtual);
		memset(p.slot->tts_isnull, true, RelationGetDescr(heap)->natts * sizeof(bool));
		p.context->ecxt_scantuple = p.slot;
		pull_varattnos((Node *) quals, 1, &p.attrs);
	}
	return p;
}

bool
sift_derived_predicate_pass(const SiftDerivedPredicate *p, const SiftDerivedBase *base, const SiftRowBuf *rows, int r, bool *unknown)
{
	if (p->qual == NULL)
		return true;
	ExecClearTuple(p->slot);
	ResetExprContext(p->context);
	for (int bit = -1; (bit = bms_next_member(p->attrs, bit)) >= 0;)
	{
		int att = bit + FirstLowInvalidHeapAttributeNumber;
		int leaf = base->leaf[att];
		SiftCell cell = sift_rowbuf_cell(rows, leaf, r);

		if (cell.tag != 0)
		{
			*unknown = true;
			return false;
		}
		p->slot->tts_isnull[att - 1] = cell.isnull;
		p->slot->tts_values[att - 1] = cell.isnull ? (Datum) 0 :
			row_datum(base->store, p->context->ecxt_per_tuple_memory, rows, r, leaf, TupleDescAttr(p->slot->tts_tupleDescriptor, att - 1), cell);
	}
	ExecStoreVirtualTuple(p->slot);
	return ExecQual(p->qual, p->context);
}

void
sift_derived_predicate_end(SiftDerivedPredicate *p)
{
	if (p->estate != NULL)
	{
		ExecDropSingleTupleTableSlot(p->slot);
		FreeExecutorState(p->estate);
	}
}

static bool
bad_pred_function(Oid function, void *arg)
{
	return function >= FirstNormalObjectId || (*(const bool *) arg && !get_func_leakproof(function)) || func_volatile(function) != PROVOLATILE_IMMUTABLE;
}

static bool
bad_predicate(Node *node, void *arg)
{
	if (node == NULL)
		return false;
	return check_functions_in_node(node, bad_pred_function, arg) || expression_tree_walker(node, bad_predicate, arg);
}

bool
sift_derived_predicate_ok(List *predicate, bool require_leakproof)
{
	return !bad_predicate((Node *) predicate, &require_leakproof);
}

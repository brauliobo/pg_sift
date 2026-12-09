#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "catalog/pg_proc.h"
#include "utils/lsyscache.h"

#include "col/api/schema.h"
#include "col/f2/derived/derived.h"
#include "table/f2/slot.h"

Datum
sift_derived_cell_datum(const SiftDerivedBase *base, MemoryContext cx, const SiftRowBuf *rb, int r, int leaf, Form_pg_attribute att, bool *unknown)
{
	const SiftF2Store *store = base->store;
	const SiftColDef *def = &store->schema->cols[leaf];
	SiftCell    cell = sift_rowbuf_cell(rb, leaf, r);

	if (cell.tag != 0)
	{
		*unknown = true;
		return (Datum) 0;
	}
	if (cell.isnull)
		return (Datum) 0;
	if (store->host->host_kind == SIFT_F2_HOST_TABLE)
	{
		SiftColDeltaPatch patch = {.vlen = cell.slen};

		if (store->kinds[leaf] == SIFT_CELL_INT)
			patch.val.i = cell.i;
		else if (store->kinds[leaf] == SIFT_CELL_F8)
			patch.val.f = cell.f;
		else
			patch.val.s = cell.s;
		return sift_f2_slot_patch_datum(store, att, store->kinds[leaf], store->scales[leaf], &patch, cx);
	}
	else
	{
		SiftColValue values[SIFT_COL_MAX_LANES] = {0};

		for (int l = 0; l < sift_col_def_value_lanes(def); l++)
		{
			SiftCell    c = sift_rowbuf_cell(rb, leaf + l, r);

			values[l] = (SiftColValue) {.isnull = c.isnull,.tag = c.tag,.len = c.slen};
			if (store->kinds[leaf + l] == SIFT_CELL_INT)
				values[l].v.i = c.i;
			else if (store->kinds[leaf + l] == SIFT_CELL_F8)
				values[l].v.f = c.f;
			else
				values[l].v.s = c.s;
		}
		return sift_col_values_datum(def, att->atttypid, att->attlen, att->attbyval, values, cx);
	}
}

static bool
bad_pred_function(Oid function, void *arg)
{
	return function >= FirstNormalObjectId || !get_func_leakproof(function) || func_volatile(function) != PROVOLATILE_IMMUTABLE;
}

static bool
bad_predicate(Node *node, void *arg)
{
	if (node == NULL)
		return false;
	return check_functions_in_node(node, bad_pred_function, NULL) || expression_tree_walker(node, bad_predicate, NULL);
}

bool
sift_derived_predicate_ok(List *predicate)
{
	return !bad_predicate((Node *) predicate, NULL);
}

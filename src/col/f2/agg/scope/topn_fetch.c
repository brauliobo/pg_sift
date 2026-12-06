/*
 * col/f2/agg/scope/topn_fetch.c - the columns of the newest rows of a ring that no leaf of the index holds (SELECT f.* of a Top-N of a scope key): each row fetched from the heap by the unique
 * btree key a leaf holds, under the snapshot of the statement, at most one fetch a row. The fetched row is the one the ring names when its order values are the ring's; any other answer
 * hands the statement to the join.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/nbtree.h"
#include "access/relation.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "access/tableam.h"
#include "executor/tuptable.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "agg/agg.h"
#include "col/api/rel.h"
#include "col/f2/agg/scope/topn_ext.h"
#include "core/compat.h"

Datum
sift_f2_scope_cell_datum(const SiftColDef *d, Oid typid, const SiftF2ScopeCell *c)
{
	switch (sift_agg_class(typid))
	{
		case SAGG_C_I32:
			return Int32GetDatum((int32) c->i);
		case SAGG_C_I64:
			return typid == NUMERICOID ? sift_agg_scaled_numeric((SiftI128) {.lo = (uint64) c->i,.hi = c->i < 0 ? -1 : 0}, d->scale) : Int64GetDatum(c->i);
		case SAGG_C_F64:
			return typid == FLOAT4OID ? Float4GetDatum((float4) c->f) : Float8GetDatum(c->f);
		case SAGG_C_BOOL:
			return BoolGetDatum(c->i != 0);
		default:
			return PointerGetDatum(cstring_to_text_with_len(c->s, c->len));
	}
}

/* The heap attribute of the row is the value of the cell of leaf at */
static bool
same_value(const SiftScopeFetch *f, TupleTableSlot *slot, int col, const SiftF2ScopeCell *c, int at)
{
	const AttrNumber att = f->rel->rd_index->indkey.values[col - 1];
	const Form_pg_attribute a = TupleDescAttr(slot->tts_tupleDescriptor, att - 1);
	bool		isnull;
	const Datum v = slot_getattr(slot, att, &isnull);

	return !isnull && !c->isnull &&
		datum_image_eq(v, sift_f2_scope_cell_datum(&sift_col_rel(f->rel)->schema->cols[f->leaves[at]], a->atttypid, c), a->attbyval, a->attlen);
}

static void
fill_row(const SiftScopeFetch *f, TupleTableSlot *slot, Datum *vals, bool *nulls)
{
	slot_getallattrs(slot);
	for (int j = 0; j < f->out->nkeys; j++)
		if (f->out->key[j].attno == SCOPE_COL_HEAP)
		{
			const AttrNumber att = castNode(Var, list_nth_node(TargetEntry, f->tlist, j)->expr)->varattno;
			const Form_pg_attribute a = TupleDescAttr(slot->tts_tupleDescriptor, att - 1);

			nulls[j] = slot->tts_isnull[att - 1];
			vals[j] = nulls[j] ? (Datum) 0 : datumCopy(slot->tts_values[att - 1], a->attbyval, a->attlen);
		}
}

bool
sift_f2_scope_topk_fetch(const SiftScopeFetch *f, const SiftF2ScopeCell *cells, int n, Datum **vals, bool **nulls, uint64 *fetches, const char **why)
{
	const int	key_at = f->nleaves - (f->sp->tie_col > 0 ? 3 : 2);
	Relation	heap = table_open(f->rel->rd_index->indrelid, AccessShareLock);
	Relation	uix = index_open(f->sp->fetch_index, AccessShareLock);
	const Oid	ktype = uix->rd_opcintype[0];
	const Oid	eq = get_opcode(get_opfamily_member(uix->rd_opfamily[0], ktype, ktype, BTEqualStrategyNumber));
	TupleTableSlot *slot = table_slot_create(heap, NULL);
	IndexScanDesc scan = sift_index_beginscan(heap, uix, f->snap, 1);
	bool		ok = OidIsValid(eq);

	for (int k = 0; k < n && ok; k++)
	{
		const SiftF2ScopeCell *c = &cells[k * f->nleaves + key_at];
		ScanKeyData key;

		ok = !c->isnull;
		if (!ok)
			break;
		ScanKeyInit(&key, 1, BTEqualStrategyNumber, eq, sift_f2_scope_cell_datum(&sift_col_rel(f->rel)->schema->cols[f->leaves[key_at]], ktype, c));
		index_rescan(scan, &key, 1, NULL, 0);
		ok = index_getnext_slot(scan, ForwardScanDirection, slot) && same_value(f, slot, f->sp->fetch_col, c, key_at) &&
			same_value(f, slot, f->sp->ring_col, c + 1, key_at + 1) && (f->sp->tie_col == 0 || same_value(f, slot, f->sp->tie_col, c + 2, key_at + 2));
		(*fetches)++;
		if (ok)
			fill_row(f, slot, vals[k], nulls[k]);
	}
	index_endscan(scan);
	ExecDropSingleTupleTableSlot(slot);
	index_close(uix, NoLock);
	table_close(heap, NoLock);
	if (!ok)
		*why = "a row of the ring is not the row its unique key fetches";
	return ok;
}

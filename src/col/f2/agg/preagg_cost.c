#include "postgres.h"

#include "access/skey.h"
#include "access/xact.h"
#include "nodes/nodeFuncs.h"

#include "agg/cost/derived_preagg.h"
#include "agg/qual/qual.h"
#include "agg/refuse.h"
#include "col/am/preds.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/preagg/am.h"
#include "col/f2/scan/int.h"
#include "col/f2/store/scan.h"
#include "core/horizon.h"

static bool
constant_scan_quals(const List *quals)
{
	foreach_ptr(Node, qual, quals)
	{
		if (IsA(qual, NullTest))
			continue;
		if (IsA(qual, OpExpr) && IsA(lsecond(castNode(OpExpr, qual)->args), Const))
			continue;
		if (IsA(qual, ScalarArrayOpExpr) && IsA(lsecond(castNode(ScalarArrayOpExpr, qual)->args), Const))
			continue;
		return false;
	}
	return true;
}

static bool
bindable_quals(Relation base, const SiftF2Store *store, const SiftAggSpec *spec,
			   const SiftPreaggIndexSpec *definition)
{
	SiftStoreQuals quals = {.possible = true};

	if (!spec->derived_quals_implied && spec->vqual != NIL && definition->granularity != SIFT_PREAGG_GRANULE)
		return false;
	if (!spec->derived_quals_implied && (spec->indexqual != NIL || spec->jsonqual != NIL))
	{
		if (definition->granularity != SIFT_PREAGG_GRANULE || !constant_scan_quals(spec->indexqual))
			return false;
		if (spec->is_table)
			sift_f2_store_compile_quals(base, store, spec->indexqual, spec->jsonqual, CurrentMemoryContext, &quals);
		else
		{
			ColKeys keys = sift_f2_scan_col_keys(base);
			IndexRuntimeKeyInfo *runtime;

			sift_agg_qual_scankeys(NULL, spec->jsonqual, base, spec->indexqual, 0,
								  &quals.keys, &quals.nkeys, &runtime, &quals.nrt);
			/* check-memory: allow the scan keys of one statement and their shape lanes */
			quals.preds = palloc_array(SiftColPred, (Size) quals.nkeys * (1 + SIFT_COL_SHAPE_PREDS));
			quals.possible = sift_col_key_preds(quals.keys, quals.nkeys, &keys, quals.preds);
			quals.recheck = keys.recheck;
			quals.npreds = quals.possible ? sift_col_preds_keep(quals.preds, quals.nkeys) : 0;
		}
	}
	return quals.possible && !quals.recheck &&
		sift_agg_preagg_matches(spec, base, store, &definition->plan, quals.preds, quals.npreds);
}

double
sift_agg_derived_preagg_cost(Relation heap, Relation index, Relation base, const SiftAggSpec *spec, double groups, double rows)
{
	SiftDerivedBase binding;
	SiftDerivedLedger ledger;
	SiftDerivedLinkHeader identity;
	SiftColMetaPageData meta;
	SiftPreaggIndexSpec *definition;
	const bool  guarded = sift_horizon_read_guard(index);
	double      cost = rows;

	meta = sift_col_meta_read(index);
	sift_derived_ledger_read(index, &meta, &ledger, true);
	sift_horizon_read_unguard(index, guarded);
	binding = sift_derived_bound(heap, index, base);
	identity = sift_derived_identity(&binding, index);
	if (binding.rel == NULL || ledger.header.derived_state != SIFT_DERIVED_READY || ledger.header.total_linked_rows == 0 ||
		!sift_derived_same_base(&ledger.header, &identity))
	{
		sift_derived_note_unusable(index, &binding, &ledger.header, "sift_preagg");
		return cost;
	}
	definition = sift_preagg_index_prepare(heap, index, &binding, false);
	if (definition != NULL && bindable_quals(base, binding.store, spec, definition))
	{
		const double covered = Min(rows, (double) ledger.header.total_linked_rows);
		uint64      bytes = ledger.header.total_derived_bytes;
		/* The granule layout reads its own headers and dictionaries at each probe. Charge
		 * the bytes in common units so a wider cell cannot make that I/O cheaper. */
		const Size unit = ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS ?
			sizeof(SiftPreaggGroupHdr) : sift_pag_cell_size(&definition->plan.cube[0]);

		if (IsolationIsSerializable() && definition->granularity != SIFT_PREAGG_GRANULE)
		{
			sift_agg_arm_refused_by("sift_preagg", AGG_REFUSE_SERIALIZABLE, RelationGetRelationName(index));
			return cost;
		}
		if (definition->granularity == SIFT_PREAGG_GLOBAL)
		{
			const SiftDerivedRecord *global;

			const bool  pinned = sift_horizon_read_guard(index);

			meta = sift_col_meta_read(index);
			sift_derived_ledger_read(index, &meta, &ledger, false);
			global = sift_derived_record(&ledger, SIFT_DERIVED_GLOBAL_GEN);
			if (global != NULL)
				bytes = global->part.nbytes;
			sift_horizon_read_unguard(index, pinned);
		}
		cost = rows - covered + Min(covered, Max(groups, bytes / unit));
		if (cost >= rows)
			sift_agg_arm_refused_by("sift_preagg", AGG_REFUSE_COST, RelationGetRelationName(index));
	}
	else
		sift_agg_arm_refused_by_shape("sift_preagg", AGG_REFUSE_DERIVED_SHAPE, RelationGetRelationName(index));
	return cost;
}

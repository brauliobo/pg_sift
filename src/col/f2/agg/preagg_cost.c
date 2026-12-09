#include "postgres.h"

#include "agg/cost/derived_preagg.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/preagg/am.h"
#include "core/horizon.h"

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
	if (ledger.header.derived_state != SIFT_DERIVED_READY || ledger.header.total_linked_rows == 0)
		return cost;
	binding = sift_derived_bound(heap, index, base);
	if (binding.rel == NULL)
		return cost;
	identity = sift_derived_identity(&binding, index);
	if (!sift_derived_same_base(&ledger.header, &identity))
		return cost;
	definition = sift_preagg_index_prepare(heap, index, &binding, false);
	if (definition != NULL && sift_agg_preagg_matches(spec, binding.store, &definition->plan))
	{
		const double covered = Min(rows, (double) ledger.header.total_linked_rows);
		uint64      bytes = ledger.header.total_derived_bytes;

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
		cost = rows - covered + Min(covered, Max(groups, bytes / Max(sift_pag_cell_size(&definition->plan.cube[0]), 1)));
	}
	return cost;
}

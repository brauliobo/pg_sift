#include "postgres.h"

#include "access/genam.h"
#include "miscadmin.h"
#include "pgstat.h"
#include "utils/memutils.h"

#include "col/f2/agg/preagg_source.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/quantile.h"
#include "core/horizon.h"
#include "core/memtrack.h"

static int
sketch_column(const SiftPreaggPart *part, int leaf)
{
	const SiftPreaggCubeDesc *cube = &part->cube[0];

	if (cube->flags & SIFT_PCUBE_ELEMENTS)
		return -1;
	for (int i = 0; i < cube->nsketches; i++)
		if (part->sketches[0][i].leaf == leaf && part->sketches[0][i].kind >= SIFT_PSK_KLL)
			return i;
	return -1;
}

static bool
fold_part(Relation index, const SiftDerivedRecord *record, int leaf, SiftKll *sketch)
{
	const SiftPart *part = sift_part_open_desc(index, &record->part, SIFT_DERIVED_PART_ID);
	const bool	sliced = sift_derived_is_slice(record);
	const uint16 tag = sliced && (record->link.flags & SIFT_DERIVED_PART_PARTIALS) ? SEC_PREAGG_ROLLUP : SEC_PREAGG;
	SiftPreaggPart *pp = sift_preagg_part_open_section(index, part, tag);
	const int   at = pp != NULL ? sketch_column(pp, leaf) : -1;
	const uint32 g0 = sliced ? sift_derived_slice_offset(record) : 0;
	const uint32 g1 = sliced ? g0 + sift_derived_granule_span(record) : (pp != NULL ? pp->hdr.ngranules : 0);

	if (at < 0 || g1 > pp->hdr.ngranules)
		return false;
	for (uint32 g = g0; g < g1; g++)
	{
		SiftPreaggGran gran;

		CHECK_FOR_INTERRUPTS();
		sift_preagg_gran_read(index, pp, 0, g, &gran);
		for (uint32 c = 0; c < gran.ncells; c++)
		{
			const SiftPreaggGroupHdr *group = sift_pag_group(&pp->cube[0], gran.cells, c);
			const SiftPreaggSketchRef *ref = sift_pag_sketch(&pp->cube[0], group, at);

			if (ref->len != 0)
			{
				uint8      *blob = sift_preagg_dist_span_read(index, pp, ref->off, ref->len);
				bool        ok = sift_kll_merge_wire(sketch, blob, ref->len);

				pfree(blob);
				if (!ok)
					return false;
			}
		}
		pfree(gran.cells);
	}
	return true;
}

static bool
fold_ledger(Relation heap, Relation index, const SiftDerivedBase *base, AttrNumber att, Snapshot snap, SiftKll *sketch)
{
	const SiftPlanSnapshot *plan = sift_plan_cache_get(base->rel, CurrentMemoryContext);
	SiftPreaggVisibleParts visible;
	SiftDerivedLedger ledger;
	SiftDerivedLinkHeader identity = sift_derived_identity(base, index);
	SiftColMetaPageData meta;
	const SiftDerivedRecord *global;
	const int   leaf = base->leaf[att];
	int         members = 0;

	if (leaf < 0 || (heap != base->rel && sift_stage_has_pending(base->rel)))
		return false;
	sift_plan_ensure_hydrated(base->rel, &plan, CurrentMemoryContext);
	if (sift_plan_has_l0(base->rel, &plan, CurrentMemoryContext))
		return false;
	meta = sift_col_meta_read(index);
	sift_derived_ledger_read(index, &meta, &ledger, false);
	if (ledger.header.derived_state != SIFT_DERIVED_READY || !sift_derived_same_base(&ledger.header, &identity))
		return false;
	visible = sift_agg_preagg_visible_parts(heap, base->rel, snap, &plan, UINT64_MAX);
	if (visible.nclean != visible.nparts)
		return false;
	for (int i = 0; i < visible.nclean; i++)
	{
		const SiftPartDesc *part = visible.clean[i];
		const uint32 ng = ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS ? part->ngranules : 1;

		for (uint32 g = 0; g < ng;)
		{
			const SiftDerivedRecord *record = sift_derived_granule_record(&ledger, part->part_gen, g);

			if (record == NULL || record->link.derived_gen == 0 || record->link.src_dv_gen != 0 ||
				record->link.src_ndead != 0 || (record->link.flags & SIFT_DERIVED_HAS_WHERE_EXC))
				return false;
			g += ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS ? sift_derived_granule_span(record) : 1;
			members += (record->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0;
		}
	}
	global = sift_derived_record(&ledger, SIFT_DERIVED_GLOBAL_GEN);
	if (global != NULL && members == visible.nclean && global->part.nrows == ledger.header.total_linked_rows)
		return fold_part(index, global, leaf, sketch);
	for (int i = 0; i < visible.nclean; i++)
	{
		const SiftPartDesc *part = visible.clean[i];
		const uint32 ng = ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS ? part->ngranules : 1;

		for (uint32 g = 0; g < ng;)
		{
			const SiftDerivedRecord *record = sift_derived_granule_record(&ledger, part->part_gen, g);

			if (!fold_part(index, record, leaf, sketch))
				return false;
			g += ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS ? sift_derived_granule_span(record) : 1;
		}
	}
	return true;
}

typedef struct QuantileFoldCtx
{
	Relation	heap;
	Relation	index;
	const SiftDerivedBase *binding;
	AttrNumber	att;
	Snapshot	snap;
	SiftKll	   *sketch;
	bool		ok;
} QuantileFoldCtx;

static void
quantile_fold_cb(void *arg)
{
	QuantileFoldCtx *ctx = arg;
	bool		guarded = sift_horizon_read_guard(ctx->index);

	ctx->ok = fold_ledger(ctx->heap, ctx->index, ctx->binding, ctx->att, ctx->snap, ctx->sketch);
	sift_horizon_read_unguard(ctx->index, guarded);
}

bool
sift_preagg_index_kll(Relation heap, Oid indexoid, AttrNumber att, Snapshot snap, SiftKll *sketch)
{
	const Oid   baseoid = sift_derived_base_oid(heap, indexoid);
	Relation    base;
	Relation    index;
	bool        ok = false;

	if (!OidIsValid(baseoid))
		return false;
	base = heap;
	if (baseoid != RelationGetRelid(heap))
	{
		base = try_index_open(baseoid, AccessShareLock);
		if (base == NULL)
			return false;
	}
	index = try_index_open(indexoid, AccessShareLock);
	if (index != NULL)
	{
		if (index->rd_index->indrelid == RelationGetRelid(heap) && index->rd_index->indisvalid &&
			sift_derived_kind(index->rd_rel->relam) == SIFT_AM_PREAGG && RelationGetIndexPredicate(index) == NIL)
		{
			SiftDerivedBase binding = sift_derived_bound(heap, index, base);

			if (binding.rel != NULL)
			{
				QuantileFoldCtx qctx = {
					.heap = heap, .index = index, .binding = &binding,
					.att = att, .snap = snap, .sketch = sketch, .ok = false
				};

				if (sift_derived_quarantine_guard(index, quantile_fold_cb, &qctx, CurrentMemoryContext,
												  "could not be read for quantile") && qctx.ok)
				{
					ok = true;
					pgstat_count_index_scan(index);
				}
			}
		}
		index_close(index, AccessShareLock);
	}
	if (base != heap)
		index_close(base, AccessShareLock);
	return ok;
}

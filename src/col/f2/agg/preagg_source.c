#include "postgres.h"

#include "access/genam.h"
#include "pgstat.h"
#include "nodes/makefuncs.h"
#include "optimizer/optimizer.h"
#include "utils/lsyscache.h"
#include "core/horizon.h"

#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/proj/host.h"
#include "col/f2/del/delvec_delta.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "col/f2/proj/overlay.h"
#include "col/f2/part/vis.h"

bool
sift_preagg_bind_same_layout(const SiftPreaggBindLayout *layout, const SiftPreaggPart *pp)
{
	if (layout->ncubes != (pp != NULL ? pp->hdr.ncubes : 0))
		return false;
	for (int k = 0; k < layout->ncubes; k++)
		if (!sift_preagg_same_cube(&layout->cube[k], &pp->cube[k]))
			return false;
	return true;
}

void
sift_preagg_bind_save_layout(SiftPreaggBindLayout *layout, const SiftPreaggPart *pp)
{
	layout->ncubes = pp != NULL ? pp->hdr.ncubes : 0;
	if (pp != NULL)
		memcpy(layout->cube, pp->cube, pp->hdr.ncubes * sizeof(pp->cube[0]));
}

static int
by_gen(const void *a, const void *b)
{
	uint64      x = (*(const SiftPartDesc *const *) a)->part_gen;
	uint64      y = (*(const SiftPartDesc *const *) b)->part_gen;

	return (x > y) - (x < y);
}

SiftPreaggVisibleParts
sift_agg_preagg_visible_parts(Relation heap, Relation base, Snapshot snap, const SiftPlanSnapshot **plan_p, uint64 att_bloom)
{
	const SiftAggProjHost host = {.heap = heap != base ? heap : NULL,.rel = base,.snap = snap};
	const SiftAggBaseParts parts = sift_agg_host_base(&host, plan_p, false);
	SiftPreaggVisibleParts result = {.nparts = parts.n,.clean = palloc_array(const SiftPartDesc *, Max(parts.n, 1))};

	for (int i = 0; i < parts.n; i++)
		if (parts.part[i].level > 0 &&
			(parts.vis[i] == SPV_CLEAN || parts.vis[i] == SPV_SETTLED_DV) &&
			(parts.cd_bloom[i] & att_bloom) == 0 &&
			!sift_proj_part_meets_pend(&parts.part[i], parts.seg_pdel[parts.part_seg[i]]))
			result.clean[result.nclean++] = &parts.part[i];
	qsort(result.clean, result.nclean, sizeof(*result.clean), by_gen);
	return result;
}

List *
sift_preagg_stored_indexes(Relation heap, Oid preferred)
{
	List *indexes = RelationGetIndexList(heap);

	if (OidIsValid(preferred) && list_member_oid(indexes, preferred))
		indexes = lcons_oid(preferred, list_delete_oid(indexes, preferred));
	return indexes;
}

bool
sift_preagg_stored_open(SiftPreaggStored *stored, Relation heap, Relation base, Oid indexoid, const List *fact_quals)
{
	Relation    derived;
	SiftDerivedBase binding;
	const SiftPreaggIndexSpec *spec = NULL;
	SiftDerivedLinkHeader identity;
	SiftColMetaPageData meta;
	bool        guarded;

	derived = try_index_open(indexoid, AccessShareLock);
	if (derived == NULL)
		return false;
	if (!derived->rd_index->indisvalid || sift_derived_kind(derived->rd_rel->relam) != SIFT_AM_PREAGG ||
		sift_derived_base_oid(heap, indexoid) != RelationGetRelid(base) ||
		!predicate_implied_by(RelationGetIndexPredicate(derived), (List *) fact_quals, false))
	{
		index_close(derived, AccessShareLock);
		return false;
	}
	binding = sift_derived_bound(heap, derived, base);
	if (binding.rel != NULL && heap == base)
		spec = sift_preagg_index_prepare(heap, derived, &binding, false);
	if (binding.rel == NULL || (heap == base && spec == NULL))
	{
		index_close(derived, AccessShareLock);
		return false;
	}
	stored->att_bloom = spec != NULL ? spec->att_bloom : UINT64_MAX;
	identity = sift_derived_identity(&binding, derived);
	guarded = sift_horizon_read_guard(derived);
	meta = sift_col_meta_read(derived);
	sift_derived_ledger_read(derived, &meta, &stored->ledger, false);
	if (stored->ledger.header.derived_state != SIFT_DERIVED_READY || !sift_derived_same_base(&identity, &stored->ledger.header))
	{
		sift_horizon_read_unguard(derived, guarded);
		index_close(derived, AccessShareLock);
		return false;
	}
	stored->index = derived;
	stored->granularity = sift_preagg_index_granularity(derived);
	stored->guarded = guarded;
	if (stored->granularity == SIFT_PREAGG_GRANULE && stored->ledger.header.link_mode == SIFT_DERIVED_PART_1TO1)
		stored->dv_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift packed preagg delete vector");
	return true;
}

const SiftAggSpec *
sift_preagg_stored_residual(const SiftPreaggStored *stored, const SiftAggSpec *spec)
{
	List *predicate = RelationGetIndexPredicate(stored->index);
	SiftAggSpec *residual;

	if (predicate == NIL || spec->vqual == NIL)
		return spec;
	residual = palloc_object(SiftAggSpec);
	*residual = *spec;
	residual->vqual = NIL;
	residual->vqual_prune_n = 0;
	foreach_ptr(Node, clause, spec->vqual)
		if (!predicate_implied_by(list_make1(clause), predicate, false))
		{
			residual->vqual = lappend(residual->vqual, clause);
			residual->vqual_prune_n += foreach_current_index(clause) < spec->vqual_prune_n;
		}
	return residual;
}

Bitmapset *
sift_preagg_stored_implied_preds(const SiftPreaggStored *stored, Relation base, const SiftColSchema *schema,
								const SiftColPred *pred, int npred)
{
	List *predicate = RelationGetIndexPredicate(stored->index);
	Bitmapset *implied = NULL;

	for (int k = 0; predicate != NIL && k < npred; k++)
	{
		const SiftColDef *d = &schema->cols[pred[k].col];
		AttrNumber att = d->attno;

		if ((pred[k].op != SIFT_COLOP_ISNULL && pred[k].op != SIFT_COLOP_NOTNULL) ||
			d->parent >= 0 || d->lane != 0 || (d->path != NULL && *d->path != '\0') || att <= 0)
			continue;
		if (base->rd_index != NULL)
			att = base->rd_index->indkey.values[att - 1];
		if (att > 0)
		{
			NullTest *test = makeNode(NullTest);
			Oid typ, coll;
			int32 typmod;

			get_atttypetypmodcoll(stored->index->rd_index->indrelid, att, &typ, &typmod, &coll);
			test->arg = (Expr *) makeVar(1, att, typ, typmod, coll, 0);
			test->nulltesttype = pred[k].op == SIFT_COLOP_ISNULL ? IS_NULL : IS_NOT_NULL;
			test->location = -1;
			if (predicate_implied_by(list_make1(test), predicate, false))
				implied = bms_add_member(implied, k);
		}
	}
	return implied;
}

void
sift_preagg_stored_close(SiftPreaggStored *stored)
{
	if (stored->index != NULL)
	{
		if (stored->dv_cx != NULL)
			MemoryContextDelete(stored->dv_cx);
		sift_horizon_read_unguard(stored->index, stored->guarded);
		index_close(stored->index, AccessShareLock);
	}
}

const SiftDerivedRecord *
sift_preagg_stored_part(const SiftPreaggStored *stored, const SiftPartDesc *desc)
{
	const SiftDerivedRecord *record = sift_derived_record(&stored->ledger, desc->part_gen);

	return record != NULL && record->link.derived_gen != 0 &&
		record->link.src_dv_gen == (desc->dv_blk == InvalidBlockNumber ? 0 : desc->dv_gen) &&
		record->link.src_ndead == desc->ndead ? record : NULL;
}

static const SiftDv *
stored_dv(SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftF2GranOffer *o)
{
	MemoryContext old;
	const SiftPart *part;
	const SiftGranuleDesc *dir;
	const SiftDvHeaderData *hdr;
	uint16	   *grows;
	uint64		len;
	SiftDvHorizon hz;
	const char *why;

	if (stored->dv_part_gen == record->link.derived_gen)
		return stored->dv;
	dir = sift_part_granule_dir(o->rel, o->part);
	MemoryContextReset(stored->dv_cx);
	old = MemoryContextSwitchTo(stored->dv_cx);
	part = sift_part_open_desc(stored->index, &record->part, sift_derived_part_id(stored->index));
	hdr = sift_part_read_section(stored->index, part, SEC_DELVEC, &len);
	if (hdr == NULL || len < sizeof(*hdr) || len > PG_UINT32_MAX ||
		hdr->ngranules != o->part->hdr.ngranules || hdr->dv_gen == 0 || hdr->dv_gen > record->link.src_dv_gen)
		SIFT_SEG_CORRUPT(stored->index, part->hdr.part_gen, "The packed pre-aggregate has an invalid deletion vector.");
	grows = palloc_array(uint16, hdr->ngranules);
	for (uint32 g = 0; g < hdr->ngranules; g++)
		grows[g] = dir[g].nrows;
	sift_dvd_horizon_open(&hz);
	stored->dv = sift_dvd_deserialize((const char *) hdr, (uint32) len, o->desc->part_gen, hdr->dv_gen, grows, &hz.ops, &why);
	if (stored->dv == NULL)
		SIFT_SEG_CORRUPT(stored->index, part->hdr.part_gen, "The packed pre-aggregate has an invalid deletion vector: %s.", why);
	stored->dv_part_gen = record->link.derived_gen;
	pfree(grows);
	pfree((void *) hdr);
	MemoryContextSwitchTo(old);
	return stored->dv;
}

static bool
packed_granule_current(SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftF2GranOffer *o,
					   const uint64 *mask, uint32 dead)
{
	const SiftDvGran *dg;
	uint64 baseline[SIFT_DV_MASK_WORDS];

	if (record->link.src_ndead == 0)
		return dead == 0;
	dg = sift_dv_granule(stored_dv(stored, record, o), o->g);
	if (dg == NULL || dg->ndead == 0)
		return dead == 0;
	return sift_dv_mask64(dg, NULL, baseline) == dead && memcmp(baseline, mask, sizeof(baseline)) == 0;
}

const SiftDerivedRecord *
sift_preagg_stored_granule(SiftPreaggStored *stored, const SiftF2GranOffer *o)
{
	const SiftDerivedRecord *record;
	uint64 mask[SIFT_DV_MASK_WORDS];
	const uint32 dead = o->dead != NULL ? sift_dv_mask64(o->dead, o->snap, mask) : 0;

	if (o->pend_hit || o->patch != NULL)
		return NULL;
	if (stored->granularity != SIFT_PREAGG_GRANULE)
		return sift_preagg_stored_part(stored, o->desc);
	if (stored->ledger.header.link_mode == SIFT_DERIVED_PART_1TO1)
	{
		record = sift_derived_record(&stored->ledger, o->desc->part_gen);
		return record != NULL && record->link.derived_gen != 0 &&
			packed_granule_current(stored, record, o, mask, dead) ? record : NULL;
	}
	record = sift_derived_granule_record(&stored->ledger, o->desc->part_gen, o->g);
	if (record == NULL || record->link.derived_gen == 0 || record->link.src_ndead != dead ||
		(dead != 0 && (record->link.src_dv_gen != o->desc->dv_gen ||
					  sift_vis_part_class(o->desc, false, sift_vis_snap_xmin(o->snap)) > SIFT_VIS_PART_SETTLED_DV)))
		return NULL;
	return record;
}

void
sift_preagg_stored_scan(SiftPreaggStored *stored)
{
	if (!stored->scanned)
	{
		pgstat_count_index_scan(stored->index);
		stored->scanned = true;
	}
}

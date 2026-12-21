#include "postgres.h"
#include "core/bounds.h"

#include "access/genam.h"
#include "access/stratnum.h"
#include "catalog/pg_type_d.h"
#include "pgstat.h"
#include "nodes/makefuncs.h"
#include "optimizer/optimizer.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/lsyscache.h"
#include "core/catalog.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/steps.h"
#include "table/f2/col_delta/col_delta.h"
#include "core/maint/sched.h"

#include "agg/refuse.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/scope/route.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/derived/coverage.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/agg/proj/host.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/quarantine/quarantine.h"
#include "col/f2/proj/overlay.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/f2.h"
#include "col/f2/pred/pred.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/vis.h"
#include "col/f2/slab_view.h"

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

typedef struct VisiblePartEntry
{
	const SiftPartDesc *desc;
	uint64		cd_bloom;
} VisiblePartEntry;

static int
by_gen(const void *a, const void *b)
{
	uint64      x = ((const VisiblePartEntry *) a)->desc->part_gen;
	uint64      y = ((const VisiblePartEntry *) b)->desc->part_gen;

	return (x > y) - (x < y);
}

SiftPreaggVisibleParts
sift_agg_preagg_visible_parts(Relation heap, Relation base, Snapshot snap, const SiftPlanSnapshot **plan_p, uint64 att_bloom)
{
	const SiftAggProjHost host = {.heap = heap != base ? heap : NULL,.rel = base,.snap = snap,.preagg_inputs = att_bloom};
	const SiftAggBaseParts parts = sift_agg_host_base(&host, plan_p, false);
	VisiblePartEntry *entries = palloc_array(VisiblePartEntry, Max(parts.n, 1));
	SiftPreaggVisibleParts result = {
		.nparts = parts.n,
		.clean = palloc_array(const SiftPartDesc *, Max(parts.n, 1)),
		.cd_bloom = palloc0_array(uint64, Max(parts.n, 1))
	};

	for (int i = 0; i < parts.n; i++)
		if (parts.part[i].level > 0 &&
			(parts.vis[i] == SPV_CLEAN || parts.vis[i] == SPV_SETTLED_DV) &&
			(att_bloom == 0 || (parts.cd_bloom[i] & att_bloom) == 0) &&
			!sift_proj_part_meets_pend(&parts.part[i], parts.seg_pdel[parts.part_seg[i]]) &&
			!(heap != base && parts.seg_pdel[parts.part_seg[i]] && (*plan_p)->tails[parts.part_seg[i]].has_col_delta))
		{
			entries[result.nclean].desc = &parts.part[i];
			entries[result.nclean].cd_bloom = parts.cd_bloom[i];
			result.nclean++;
		}
	qsort(entries, result.nclean, sizeof(*entries), by_gen);
	for (int i = 0; i < result.nclean; i++)
	{
		result.clean[i] = entries[i].desc;
		result.cd_bloom[i] = entries[i].cd_bloom;
	}
	pfree(entries);
	return result;
}

static List *
sift_preagg_stored_indexes(Relation heap, Oid preferred)
{
	List *indexes = RelationGetIndexList(heap);

	if (OidIsValid(preferred) && list_member_oid(indexes, preferred))
		indexes = lcons_oid(preferred, list_delete_oid(indexes, preferred));
	return indexes;
}

List *
sift_preagg_stored_candidates(Relation heap, Oid preferred, const List *veto)
{
	const Oid	am = sift_catalog()->preagg_am;
	List	   *indexes;
	List	   *out = NIL;

	if (!OidIsValid(am))
		return NIL;
	indexes = sift_preagg_stored_indexes(heap, preferred);
	SIFT_LINEAR_WALK(w, list_length(indexes));
	foreach_oid(oid, indexes)
	{
		SIFT_WALK_STEP(w);
		if (sift_relid_relam(oid) == am && sift_preagg_stored_oid_allowed(oid, veto))
			out = lappend_oid(out, oid);
	}
	list_free(indexes);
	return out;
}

List *
sift_preagg_stored_open_shared(Relation heap, Relation base, const List *fact_quals, int group_leaf,
							   const List *const *vetos, int nvetos)
{
	List	   *oids;
	List	   *volatile out = NIL;

	if (group_leaf < 0)
		return NIL;
	oids = sift_preagg_stored_candidates(heap, InvalidOid, NIL);
	PG_TRY();
	{
		SIFT_LINEAR_WALK(w, list_length(oids));
		foreach_oid(oid, oids)
		{
			bool		allowed = nvetos <= 0;

			SIFT_WALK_STEP(w);
			for (int i = 0; i < nvetos && !allowed; i++)
				allowed = sift_preagg_stored_oid_allowed(oid, vetos[i]);
			if (allowed)
			{
				SiftPreaggStored *stored = palloc0(sizeof(*stored));

				if (sift_preagg_stored_open(stored, heap, base, oid, fact_quals, group_leaf))
					out = lappend(out, stored);
				else
					pfree(stored);
			}
		}
		list_free(oids);
	}
	PG_CATCH();
	{
		sift_preagg_stored_close_list(out);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return out;
}

bool
sift_preagg_stored_can_open(Relation heap, Relation base, Relation derived,
							const List *fact_quals, int group_leaf,
							SiftDerivedBase *binding, const SiftPreaggIndexSpec **spec)
{
	SiftDerivedBase b = {0};
	const SiftPreaggIndexSpec *sp = NULL;

	if (!derived->rd_index->indisvalid || sift_derived_kind(derived->rd_rel->relam) != SIFT_AM_PREAGG ||
		sift_index_quarantined(derived) ||
		!predicate_implied_by(RelationGetIndexPredicate(derived), (List *) fact_quals, false))
	{
		if (sift_index_quarantined(derived))
			sift_quarantine_planned(derived);
		return false;
	}
	if (base == heap || (base->rd_index->indisvalid && base->rd_index->indisready && !sift_col_rel(base)->stale))
		b = sift_derived_base_of(heap, derived, base, sift_f2_store_open(base));
	if (b.rel != NULL)
		sp = sift_preagg_index_prepare(heap, derived, &b, false);
	if (sp == NULL || (group_leaf >= 0 && sp->group_leaf != group_leaf))
		return false;
	if (binding != NULL)
		*binding = b;
	if (spec != NULL)
		*spec = sp;
	return true;
}

bool
sift_preagg_stored_open(SiftPreaggStored *stored, Relation heap, Relation base, Oid indexoid, const List *fact_quals, int group_leaf)
{
	Relation    derived;
	SiftDerivedBase binding = {0};
	const SiftPreaggIndexSpec *spec = NULL;

	derived = sift_try_index_open_nowait(indexoid, AccessShareLock, NULL);
	if (derived == NULL)
		return false;
	if (!sift_preagg_stored_can_open(heap, base, derived, fact_quals, group_leaf, &binding, &spec))
	{
		index_close(derived, AccessShareLock);
		return false;
	}
	stored->index = derived;
	stored->heap = heap;
	stored->att_bloom = spec->att_bloom;
	stored->inputs = spec->input_leaves;
	stored->live = heap != base;
	stored->binding = binding;
	stored->granularity = sift_preagg_index_granularity(derived);
	stored->ndims = spec->plan.cube[0].ndims;
	stored->cell_size = (uint32) sift_pag_cell_size(&spec->plan.cube[0]);
	for (int k = 1; k < spec->plan.ncubes; k++)
	{
		const uint32 cs = (uint32) sift_pag_cell_size(&spec->plan.cube[k]);

		if (spec->plan.cube[k].ndims < stored->ndims)
			stored->ndims = spec->plan.cube[k].ndims;
		if (cs < stored->cell_size)
			stored->cell_size = cs;
	}
	stored->nblocks = RelationGetNumberOfBlocks(derived);
	stored->plan_layout.ncubes = spec->plan.ncubes;
	memcpy(stored->plan_layout.cube, spec->plan.cube, spec->plan.ncubes * sizeof(spec->plan.cube[0]));
	stored->open_cx = CurrentMemoryContext;
	stored->ledger_loaded = false;
	stored->ledger_ready = false;
	return true;
}

static void
ensure_ledger_cb(void *arg)
{
	SiftPreaggStored *stored = arg;
	SiftDerivedLinkHeader identity = sift_derived_identity(&stored->binding, stored->index);
	bool        guarded = sift_horizon_read_guard(stored->index);
	SiftColMetaPageData meta = sift_col_meta_read(stored->index);

	if (stored->granularity != SIFT_PREAGG_GLOBAL && sift_derived_meta_has_dir(&meta))
		stored->cursor = sift_derived_cursor_open(stored->index, &meta, &stored->ledger);
	else
		sift_derived_ledger_read(stored->index, &meta, &stored->ledger, false);
	if (stored->ledger.header.derived_state != SIFT_DERIVED_READY || !sift_derived_same_base(&identity, &stored->ledger.header))
	{
		if (stored->cursor)
			pfree(stored->cursor);
		stored->cursor = NULL;
		sift_horizon_read_unguard(stored->index, guarded);
		stored->rejected = true;
		return;
	}
	stored->derived_bytes = stored->ledger.header.total_derived_bytes;
	stored->guarded = guarded;
	stored->cd_cx = sift_mem_allocset_create(stored->open_cx, "sift preagg cd stamps");
	stored->ledger_ready = true;
	sift_preagg_stored_note_open(stored);
}

void
sift_preagg_stored_note_open(SiftPreaggStored *stored)
{
	if (stored->open_noted)
		return;
	stored->open_noted = true;
	SIFT_PREAGG_RSTAT(stored_opens);
}

bool
sift_preagg_stored_ensure_ledger(SiftPreaggStored *stored)
{
	MemoryContext old;
	SiftDerivedBase full;

	if (stored == NULL || stored->index == NULL || stored->rejected)
		return false;
	if (stored->ledger_loaded)
		return stored->ledger_ready;
	stored->ledger_loaded = true;
	if (sift_derived_plan_base_oid(stored->heap, RelationGetRelid(stored->index)) != RelationGetRelid(stored->binding.rel))
	{
		stored->rejected = true;
		return false;
	}
	old = MemoryContextSwitchTo(stored->open_cx);
	full = sift_derived_bound(stored->heap, stored->index, stored->binding.rel);
	MemoryContextSwitchTo(old);
	if (full.rel == NULL)
	{
		stored->rejected = true;
		return false;
	}
	stored->binding = full;
	if (!sift_derived_quarantine_guard(stored->index, ensure_ledger_cb, stored, stored->open_cx,
									   "could not be opened during execution"))
	{
		stored->cursor = NULL;
		stored->guarded = false;
		stored->rejected = true;
		return false;
	}
	return stored->ledger_ready;
}

typedef struct StoredRankEntry
{
	SiftPreaggStored *stored;
	int			cov_miss;
	uint8		time_grain;
} StoredRankEntry;

static bool
cube_has_req_leaf(const SiftPreaggCubeDesc *cd, const SiftColSchema *schema, int leaf, bool is_str, bool month_inv)
{
	if (leaf < 0 || leaf >= schema->ncols)
		return true;
	for (int d = 0; d < cd->ndims; d++)
	{
		const SiftPreaggDimKind kind = cd->dim_kind[d];

		if (cd->dim_leaf[d] == leaf &&
			(is_str ? kind == SIFT_PDIM_DICT32 :
			 (kind == SIFT_PDIM_INT64 || (schema->cols[leaf].type == SIFT_COLT_DATE && kind == SIFT_PDIM_DATE_DAY) ||
			  (month_inv && sift_agg_preagg_month_dim(kind)))))
			return true;
	}
	return false;
}

bool
sift_preagg_cube_has_cal_leaf(const SiftPreaggCubeDesc *cd, int leaf, int64 target_stride, bool date_source)
{
	for (int d = 0; d < cd->ndims; d++)
	{
		const SiftPreaggDimKind kind = cd->dim_kind[d];
		const int64 stride = sift_preagg_trunc_stride(kind);

		if (cd->dim_leaf[d] == leaf &&
			(kind == SIFT_PDIM_INT64 ||
			 (kind == SIFT_PDIM_MONTH && date_source && sift_preagg_trunc_refines(SIFT_DATEBIN_MONTH, target_stride)) ||
			 (stride != 0 && sift_preagg_trunc_is_date(kind) == date_source && sift_preagg_trunc_refines(stride, target_stride))))
			return true;
	}
	return false;
}

static int
stored_cov_misses(const SiftPreaggStored *s, Relation base, const SiftColSchema *schema,
				  const SiftPreaggCovReq *req, uint8 *grain_out)
{
	Bitmapset  *implied;
	int			best;
	uint8		best_grain = 255;

	*grain_out = 255;
	if (req == NULL || schema == NULL || s->plan_layout.ncubes <= 0)
		return 0;
	best = req->npred + req->nreq + (req->range_leaf >= 0) + (req->month_leaf >= 0);
	implied = req->npred > 0 ? sift_preagg_stored_implied_preds(s, base, schema, req->preds, req->npred) : NULL;
	for (int c = 0; c < s->plan_layout.ncubes; c++)
	{
		const SiftPreaggCubeDesc *cd = &s->plan_layout.cube[c];
		const uint8 g = sift_preagg_cube_time_grain(cd, schema);
		int			miss = 0;

		for (int k = 0; k < req->npred; k++)
		{
			bool		covered = bms_is_member(k, implied);

			for (int d = 0; !covered && d < cd->ndims; d++)
				if (cd->dim_leaf[d] == req->preds[k].col &&
					sift_agg_preagg_pred_on_dim(&schema->cols[req->preds[k].col], &req->preds[k], cd->dim_kind[d]))
					covered = true;
			miss += !covered;
		}
		for (int i = 0; i < req->nreq; i++)
			miss += !cube_has_req_leaf(cd, schema, req->req_leaves[i],
									   req->req_is_str != NULL && req->req_is_str[i],
									   req->req_month_inv != NULL && req->req_month_inv[i]);
		if (req->range_leaf >= 0)
			miss += !sift_preagg_cube_has_cal_leaf(cd, req->range_leaf,
									   req->range_month_aligned ? SIFT_DATEBIN_MONTH : SIFT_DATEBIN_DAY, true);
		if (req->month_leaf >= 0)
			miss += !sift_preagg_cube_has_cal_leaf(cd, req->month_leaf,
									   req->cal_stride != 0 ? req->cal_stride : SIFT_DATEBIN_MONTH,
									   req->cal_stride != 0 ? req->cal_date_source : true);
		if (miss < best || (miss == best && g < best_grain))
		{
			best = miss;
			best_grain = g;
		}
	}
	bms_free(implied);
	*grain_out = best_grain;
	return best;
}

static int
cmp_stored_leanest(const void *a, const void *b, void *arg)
{
	const StoredRankEntry *rx = (const StoredRankEntry *) a;
	const StoredRankEntry *ry = (const StoredRankEntry *) b;
	const SiftPreaggStored *x = rx->stored;
	const SiftPreaggStored *y = ry->stored;
	const Oid	preferred = *(const Oid *) arg;
	const bool	xp = OidIsValid(preferred) && RelationGetRelid(x->index) == preferred;
	const bool	yp = OidIsValid(preferred) && RelationGetRelid(y->index) == preferred;
	const uint64 xb = x->derived_bytes > 0 ? x->derived_bytes : (uint64) x->nblocks * BLCKSZ;
	const uint64 yb = y->derived_bytes > 0 ? y->derived_bytes : (uint64) y->nblocks * BLCKSZ;

	if (rx->cov_miss != ry->cov_miss)
		return (rx->cov_miss > ry->cov_miss) - (rx->cov_miss < ry->cov_miss);
	if (rx->time_grain != ry->time_grain)
		return (rx->time_grain > ry->time_grain) - (rx->time_grain < ry->time_grain);
	if (xb != yb)
		return (xb > yb) - (xb < yb);
	if (x->ndims != y->ndims)
		return (x->ndims > y->ndims) - (x->ndims < y->ndims);
	if (x->cell_size != y->cell_size)
		return (x->cell_size > y->cell_size) - (x->cell_size < y->cell_size);
	if (x->nblocks != y->nblocks)
		return (x->nblocks > y->nblocks) - (x->nblocks < y->nblocks);
	if (xp != yp)
		return yp - xp;
	return (RelationGetRelid(x->index) > RelationGetRelid(y->index)) -
		(RelationGetRelid(x->index) < RelationGetRelid(y->index));
}

void
sift_preagg_stored_sort(List *stored, Oid preferred, Relation heap, Relation base, const SiftPreaggCovReq *req)
{
	const int	n = list_length(stored);
	const SiftColSchema *schema;
	StoredRankEntry *arr;

	if (n < 2)
		return;
	schema = base == NULL ? NULL : (heap == base ? sift_f2_store_open(base)->schema : sift_col_rel(base)->schema);
	arr = palloc_array(StoredRankEntry, n);
	for (int i = 0; i < n; i++)
	{
		SiftPreaggStored *s = list_nth(stored, i);
		uint8		grain;

		arr[i] = (StoredRankEntry) {.stored = s,.cov_miss = stored_cov_misses(s, base, schema, req, &grain),.time_grain = grain};
	}
	qsort_arg(arr, n, sizeof(*arr), cmp_stored_leanest, &preferred);
	for (int i = 0; i < n; i++)
		lfirst(list_nth_cell(stored, i)) = arr[i].stored;
	pfree(arr);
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

void
sift_preagg_stored_close(SiftPreaggStored *stored)
{
	if (stored->index != NULL)
	{
		if (stored->cursor)
			pfree(stored->cursor);
		if (stored->dv_cx != NULL)
			MemoryContextDelete(stored->dv_cx);
		if (stored->cd_cx != NULL)
			MemoryContextDelete(stored->cd_cx);
		sift_horizon_read_unguard(stored->index, stored->guarded);
		index_close(stored->index, AccessShareLock);
	}
}

void
sift_preagg_stored_close_list(List *stored)
{
	foreach_ptr(SiftPreaggStored, s, stored)
		sift_preagg_stored_close(s);
}

static const SiftDerivedRecord *
stored_record(SiftPreaggStored *stored, uint64 gen, uint32 granule, bool baseline)
{
	if (!sift_preagg_stored_ensure_ledger(stored))
		return NULL;
	if (stored->cursor != NULL)
		return sift_derived_cursor_find(stored->cursor, &stored->ledger, gen, granule, baseline);
	return sift_derived_granule_record(&stored->ledger, gen, granule);
}

const SiftDerivedRecord *
sift_preagg_stored_part(SiftPreaggStored *stored, const SiftPartDesc *desc)
{
	const SiftDerivedRecord *record = stored_record(stored, desc->part_gen, 0, false);

	return record != NULL && record->link.derived_gen != 0 &&
		!(record->link.flags & SIFT_DERIVED_BATCH_CD) &&
		sift_preagg_dv_current(record, desc) ? record : NULL;
}

const SiftGranuleStateSec *
sift_preagg_stored_cd(SiftPreaggStored *stored, const SiftDerivedRecord *record)
{
	MemoryContext old;
	const SiftPart *part;

	if (record == NULL || !(record->link.flags & SIFT_DERIVED_BATCH_CD))
		return NULL;
	if (stored->cd_part_gen == record->link.derived_gen)
		return stored->cd;
	MemoryContextReset(stored->cd_cx);
	old = MemoryContextSwitchTo(stored->cd_cx);
	part = sift_part_open_desc(stored->index, &record->part, sift_derived_part_id(stored->index));
	stored->cd = sift_preagg_cd_read(stored->index, record, part);
	stored->cd_part_gen = record->link.derived_gen;
	MemoryContextSwitchTo(old);
	return stored->cd;
}

static const SiftDv *
stored_dv(SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftF2GranOffer *o)
{
	MemoryContext old;
	const SiftPart *part;
	const SiftGranuleDesc *dir;
	const bool	batch_dv = (record->link.flags & SIFT_DERIVED_BATCH_DV) != 0;

	if (stored->dv_part_gen == record->link.derived_gen)
		return stored->dv;
	dir = sift_part_granule_dir(o->rel, o->part);
	if (stored->dv_cx == NULL)
		stored->dv_cx = sift_mem_allocset_create(stored->open_cx, "sift packed preagg delete vector");
	else
		MemoryContextReset(stored->dv_cx);
	old = MemoryContextSwitchTo(stored->dv_cx);
	part = sift_part_open_desc(stored->index, &record->part, sift_derived_part_id(stored->index));
	stored->dv = sift_preagg_packed_dv(stored->index, record, part,
									   batch_dv ? part->hdr.ngranules : o->part->hdr.ngranules,
									   batch_dv ? part->hdr.nrows : o->part->hdr.nrows,
									   batch_dv ? dir + sift_derived_payload_base_granule(record) : dir);
	stored->dv_part_gen = record->link.derived_gen;
	MemoryContextSwitchTo(old);
	return stored->dv;
}

const SiftDv *
sift_preagg_part_baseline(const SiftPreaggStored *stored, const SiftDerivedRecord *record,
						  const SiftGranuleDesc *dir, uint32 ng)
{
	const SiftPart *part = sift_part_open_desc(stored->index, &record->part, sift_derived_part_id(stored->index));
	uint64 len;
	const SiftDvHeaderData *hdr = sift_part_read_section(stored->index, part, SEC_DELVEC, &len);
	SiftDvHorizon hz;
	const char *why = NULL;
	uint16 *rows;

	sift_phase_visit(sift_resource_id(col_preagg_overlay, part_baseline_visits, count));
	if (hdr == NULL || len < sizeof(*hdr) || len > PG_UINT32_MAX || hdr->ngranules != ng ||
		hdr->part_gen != record->link.src_gen || hdr->dv_gen == 0 ||
		hdr->dv_gen > record->link.src_dv_gen || hdr->ndead_total != record->link.src_ndead)
		return NULL;
	rows = palloc_array(uint16, ng);
	for (uint32 g = 0; g < ng; g++)
		rows[g] = dir[g].nrows;
	sift_dvd_horizon_open(&hz);
	return sift_dvd_deserialize((const char *) hdr, len, record->link.src_gen, hdr->dv_gen, rows, &hz.ops, &why);
}

const SiftDvGran *
sift_preagg_gran_baseline(SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftF2GranOffer *o)
{
	const SiftDerivedRecord *dv_rec;
	const SiftDv *dv;
	uint32 g;

	if (record->link.flags & SIFT_DERIVED_BATCH_DV)
	{
		dv_rec = record;
		g = sift_derived_payload_slot(record, o->g);
	}
	else
	{
		dv_rec = stored_record(stored, record->link.src_gen, 0, true);
		g = o->g;
	}
	dv = stored_dv(stored, dv_rec, o);
	return dv != NULL ? sift_dv_granule(dv, g) : NULL;
}

static bool
packed_granule_current(SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftF2GranOffer *o,
					   const uint64 *mask, uint32 dead)
{
	const SiftDvGran *dg;
	uint64 baseline[SIFT_DV_MASK_WORDS];

	if (record->link.src_ndead == 0 || (record->link.flags & SIFT_DERIVED_UNSETTLED_DV))
		return dead == 0;
	dg = sift_preagg_gran_baseline(stored, record, o);
	if (dg == NULL || dg->ndead == 0)
		return dead == 0;
	return sift_dv_mask64(dg, NULL, baseline) == dead && memcmp(baseline, mask, sizeof(baseline)) == 0;
}
const char *
sift_preagg_fallback_slug(SiftPreaggFallbackReason reason)
{
	switch (reason)
	{
		case SIFT_PREAGG_FB_NONE: return NULL;
		case SIFT_PREAGG_FB_PENDING_DELETE: return "pending_delete";
		case SIFT_PREAGG_FB_COL_DELTA_PENDING_DELETE: return "col_delta_pending_delete";
		case SIFT_PREAGG_FB_COL_DELTA_UNAPPLIED: return "col_delta_unapplied";
		case SIFT_PREAGG_FB_PART_NOT_STORED: return "part_not_stored";
		case SIFT_PREAGG_FB_RECORD_UNCOVERED: return "record_uncovered";
		case SIFT_PREAGG_FB_GRANULE_NOT_STORED: return "granule_not_stored";
		case SIFT_PREAGG_FB_COL_DELTA_MISMATCH: return "col_delta_mismatch";
		case SIFT_PREAGG_FB_DV_MISMATCH: return "dv_mismatch";
		case SIFT_PREAGG_FB_DV_UNSETTLED: return "dv_unsettled";
		case SIFT_PREAGG_FB_PART_BIND_FAILED: return "part_bind_failed";
		case SIFT_PREAGG_FB_PREDS_UNANSWERABLE: return "preds_unanswerable";
		case SIFT_PREAGG_FB_EMPTY_CELLS: return "empty_cells";
		case SIFT_PREAGG_FB_LIVE_PREPARE_FAILED: return "live_prepare_failed";
		case SIFT_PREAGG_FB_FOLD_FAILED: return "fold_failed";
		case SIFT_PREAGG_FB_PER_ROW_VIS: return "per_row_visibility";
		case SIFT_PREAGG_FB_GRANULE_NOT_VISIBLE: return "granule_not_visible";
		case SIFT_PREAGG_FB_PART_MULTI_GRANULE: return "part_multi_granule";
		case SIFT_PREAGG_FB_OPEN_FAILED: return "stored_open_failed";
		case SIFT_PREAGG_FB_QUALS_UNUSABLE: return "stored_quals_unusable";
	}
	return "unknown";
}

const SiftDerivedRecord *
sift_preagg_stored_granule_why(SiftPreaggStored *stored, const SiftF2GranOffer *o, SiftPreaggFallbackReason *why)
{
	const SiftDerivedRecord *record;
	uint64 mask[SIFT_DV_MASK_WORDS];
	const uint32 dead = o->dead != NULL ? sift_dv_mask64(o->dead, o->snap, mask) : 0;

	if (why != NULL) *why = SIFT_PREAGG_FB_NONE;
	if (sift_preagg_has_pending_row(o))
	{
		if (why != NULL) *why = SIFT_PREAGG_FB_PENDING_DELETE;
		return NULL;
	}
	if (o->patch != NULL && o->px != NULL && (o->patch->attnum_bloom & stored->att_bloom) != 0)
	{
		if (why != NULL) *why = SIFT_PREAGG_FB_COL_DELTA_PENDING_DELETE;
		return NULL;
	}
	if (!sift_preagg_stored_ensure_ledger(stored))
	{
		if (why != NULL) *why = SIFT_PREAGG_FB_OPEN_FAILED;
		return NULL;
	}
	if (stored->granularity != SIFT_PREAGG_GRANULE &&
		stored->ledger.header.link_mode != SIFT_DERIVED_GRANULE_LINKS)
	{
		record = stored_record(stored, o->desc->part_gen, 0, false);
		if (record == NULL || record->link.derived_gen == 0)
		{
			if (why != NULL) *why = SIFT_PREAGG_FB_PART_NOT_STORED;
			return NULL;
		}
		if (!sift_preagg_record_covers_offer(stored, record, o))
		{
			if (why != NULL) *why = SIFT_PREAGG_FB_RECORD_UNCOVERED;
			return NULL;
		}
		if (o->gd == NULL || !(record->link.flags & SIFT_DERIVED_BATCH_DV || sift_preagg_offer_reads_partials(stored, record, o)))
		{
			if (o->patch != NULL && (o->patch->attnum_bloom & stored->att_bloom) != 0)
			{
				if (why != NULL) *why = SIFT_PREAGG_FB_COL_DELTA_UNAPPLIED;
				return NULL;
			}
			if ((record->link.flags & SIFT_DERIVED_BATCH_CD) || !sift_preagg_dv_current(record, o->desc))
			{
				if (why != NULL) *why = SIFT_PREAGG_FB_PART_NOT_STORED;
				return NULL;
			}
			return record;
		}
	}
	else if ((record = stored_record(stored, o->desc->part_gen, o->g, false)) == NULL || record->link.derived_gen == 0)
	{
		if (why != NULL) *why = SIFT_PREAGG_FB_GRANULE_NOT_STORED;
		return NULL;
	}
	if ((record->link.flags & SIFT_DERIVED_BATCH_CD) ||
		(o->patch != NULL && (o->patch->attnum_bloom & stored->att_bloom) != 0))
	{
		const SiftPreaggCdDigest cur = sift_preagg_cd_granule_digest(o->patch, stored->att_bloom, stored->inputs, stored->binding.store);
		const SiftPreaggCdDigest applied = sift_preagg_cd_slot(sift_preagg_stored_cd(stored, record),
															   sift_derived_payload_slot(record, o->g));

		if (!sift_preagg_cd_equal(cur, applied))
		{
			if (why != NULL)
				*why = SIFT_PREAGG_FB_COL_DELTA_MISMATCH;
			return NULL;
		}
	}
	if (!(record->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD))
	{
		if (!packed_granule_current(stored, record, o, mask, dead))
		{
			if (why != NULL)
				*why = SIFT_PREAGG_FB_DV_MISMATCH;
			return NULL;
		}
		return record;
	}
	if (record->link.src_ndead != dead)
	{
		if (why != NULL)
			*why = SIFT_PREAGG_FB_DV_MISMATCH;
		return NULL;
	}
	if (dead != 0 && (record->link.src_dv_gen != o->desc->dv_gen ||
					  sift_vis_part_class(o->desc, false, sift_vis_snap_xmin(o->snap)) > SIFT_VIS_PART_SETTLED_DV))
	{
		if (why != NULL)
			*why = SIFT_PREAGG_FB_DV_UNSETTLED;
		return NULL;
	}
	return record;
}

uint16
sift_preagg_record_section(const SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftF2GranOffer *o)
{
	return record != NULL && sift_preagg_offer_reads_partials(stored, record, o) ? SEC_PREAGG_ROLLUP : SEC_PREAGG;
}

SiftPreaggPart *
sift_preagg_record_open(const SiftPreaggStored *stored, Relation rel, const SiftPart *part,
						const SiftDerivedRecord *record, const SiftF2GranOffer *o)
{
	return sift_preagg_part_open_section(rel, part, sift_preagg_record_section(stored, record, o));
}

const SiftDerivedRecord *
sift_preagg_stored_granule(SiftPreaggStored *stored, const SiftF2GranOffer *o)
{
	return sift_preagg_stored_granule_why(stored, o, NULL);
}

const SiftDerivedRecord *
sift_preagg_elem_granule(SiftPreaggStored *stored, const SiftF2GranOffer *o)
{
	const bool	rel_patch = o->patch != NULL && (o->patch->attnum_bloom & stored->att_bloom) != 0;
	const SiftDerivedCoverage cov = sift_derived_classify_leaf(&(SiftDerivedLeafInput) {
		.has_derived = true,
		.live_enabled = stored->live && stored->granularity == SIFT_PREAGG_GRANULE &&
			!IsolationIsSerializable() && o->snap != NULL && o->snap->snapshot_type == SNAPSHOT_MVCC,
		.has_col_delta = rel_patch,
		.has_dv_delta = o->dead != NULL || o->pend_hit,
		.baseline_valid = true,
		.delta_bounded = !rel_patch
	});

	if (cov == SIFT_COV_CORRECT)
	{
		SiftDeltaStats dummy = {0};

		return sift_preagg_live_record(stored, o->desc, o->g, &dummy);
	}
	return sift_preagg_stored_granule(stored, o);
}

void
sift_preagg_stored_scan(SiftPreaggStored *stored)
{
	if (!stored->scanned)
	{
		pgstat_count_index_scan(stored->index);
		sift_agg_note_preagg_used(RelationGetRelid(stored->index));
		sift_maint_rel_obs_note_preagg(MyDatabaseId, RelationGetRelid(stored->index), 1, 0, 0);
		stored->scanned = true;
	}
}

const SiftDerivedRecord *
sift_preagg_live_record(SiftPreaggStored *stored, const SiftPartDesc *desc, uint32 granule, SiftDeltaStats *coverage)
{
	const SiftDerivedRecord *r = stored->live ? stored_record(stored, desc->part_gen, granule, false) :
		sift_preagg_stored_part(stored, desc);

	if (r != NULL && r->link.derived_gen != 0)
		return r;
	if (desc->level > 0)
		strlcpy(coverage->reason, "missing_generation", sizeof(coverage->reason));
	return NULL;
}

LivePart *
sift_preagg_live_parts(SiftPreaggStored *stored, Relation heap, Relation base, SiftF2Store *store,
					   const SiftPlanSnapshot **plan, const SiftF2GranOffer *filter, int *total,
					   int *count, SiftDeltaStats *coverage)
{
	Snapshot snap = filter->snap;
	LivePart *units;
	int n = 0;

	if (!sift_preagg_stored_ensure_ledger(stored))
	{
		*total = 0;
		*count = 0;
		return NULL;
	}
	SiftAggBaseParts parts = sift_agg_host_base(&(SiftAggProjHost) {.heap = heap == base ? NULL : heap,.rel = base,.snap = snap,
		.store = store,.preagg_inputs = stored->att_bloom,.filter = filter,.live = stored->live}, plan, false);
	sift_phase_visit(sift_resource_id(col_preagg_overlay, live_parts_visits, count));
	units = palloc_array(LivePart, Max(parts.n, 1));
	for (int i = 0; i < parts.n; i++)
	{
		const SiftPartDesc *d = &parts.part[i];
		const int seg = parts.part_seg[i];
		const SiftPendDelIndex *px = parts.seg_pdel[seg];
		const SiftDerivedRecord *r;

		if (d->level == 0 && !(stored->live && d->nrows >= SIFT_GRANULE_ROWS &&
							   !(d->flags & SIFT_PART_FLAG_UNFROZEN)))
			continue;
		if (parts.vis[i] != SPV_CLEAN && parts.vis[i] != SPV_SETTLED_DV &&
			!(stored->live && parts.vis[i] == SPV_LIVE_DV && sift_f2_deletes_heard(base, heap, snap)))
			continue;
		if (!stored->live && ((parts.cd_bloom[i] & stored->att_bloom) || sift_proj_part_meets_pend(d, px) ||
			(heap != base && px != NULL && (*plan)->tails[seg].has_col_delta)))
			continue;
		r = stored->cursor ? NULL : sift_preagg_live_record(stored, d, 0, coverage);
		if (!stored->cursor && !r)
			continue;
		units[n++] = (LivePart) {d, r, &(*plan)->partitions[seg], stored->live ? &(*plan)->tails[seg] : NULL,
			px, (*plan)->manifest_version};
	}
	*total = parts.n;
	*count = n;
	return units;
}

const SiftPlanSnapshot *
sift_preagg_cover_parts(Relation heap, Relation base, Snapshot snap, const struct SiftScopeRouter *router, List *stored,
						const uint64 **skip_out, int *nskip_out,
						SiftPreaggPartFoldFn fold_fn, void *arg)
{
	bool		has_part_stored = false;
	const SiftPlanSnapshot *plan = NULL;
	SiftPreaggVisibleParts vp;
	const SiftColSchema *schema;
	uint64	   *skipped;
	int			nskip = 0;
	MemoryContext scratch;

	*skip_out = NULL;
	*nskip_out = 0;
	if (stored == NIL || IsolationIsSerializable() || snap->snapshot_type != SNAPSHOT_MVCC)
		return NULL;
	foreach_ptr(SiftPreaggStored, s, stored)
		has_part_stored |= !s->rejected && s->granularity == SIFT_PREAGG_PART;
	if (!has_part_stored)
		return NULL;
	if (!RecoveryInProgress() && sift_stage_has_pending(base))
		sift_stage_flush(base);
	if (sift_stage_has_pending(base))
		return NULL;
	plan = sift_plan_cache_get(base, CurrentMemoryContext);
	if (heap == base)
		plan = sift_f2_slab_view(base, sift_f2_store_open(base), plan, CurrentMemoryContext);
	vp = sift_agg_preagg_visible_parts(heap, base, snap, &plan, 0);
	if (vp.nclean == 0 || plan == NULL)
		return NULL;
	schema = heap == base ? sift_f2_store_open(base)->schema : sift_col_rel(base)->schema;
	skipped = palloc_array(uint64, vp.nclean);
	scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg whole part");
	for (int i = 0; i < vp.nclean; i++)
	{
		const SiftPartDesc *desc = vp.clean[i];
		const uint64 part_cd = vp.cd_bloom[i];
		SiftColDeltaGranMap cd_filter = {.attnum_bloom = part_cd};
		bool		has_rec = false;
		MemoryContext old;
		const SiftPart *part;
		SiftF2GranOffer offer;

		if (router != NULL && !sift_scope_router_wants_part(router, desc->part_gen))
			continue;
		foreach_ptr(SiftPreaggStored, s, stored)
		{
			const SiftDerivedRecord *rec;
			SiftPreaggRecordUnit unit;

			if (s->rejected || s->granularity != SIFT_PREAGG_PART || (part_cd & s->att_bloom) != 0)
				continue;
			rec = sift_preagg_stored_part(s, desc);
			unit = sift_preagg_record_unit(s, rec, desc);
			if (unit == SIFT_PREAGG_UNIT_WHOLE_PART || unit == SIFT_PREAGG_UNIT_SINGLE_GRAN)
			{
				has_rec = true;
				break;
			}
		}
		if (!has_rec)
			continue;
		MemoryContextReset(scratch);
		old = MemoryContextSwitchTo(scratch);
		part = sift_part_open_desc(base, desc, SIFT_PART_ID_ANY);
		MemoryContextSwitchTo(old);
		offer = (SiftF2GranOffer) {.rel = base,.part = part,.desc = desc,.schema = schema,
			.g = 0,.gd = NULL,.dead = NULL,.patch = part_cd != 0 ? &cd_filter : NULL,
			.snap = snap,.vis = SIFT_GVIS_SETTLED};
		if (fold_fn(arg, &offer))
			skipped[nskip++] = desc->part_gen;
	}
	MemoryContextDelete(scratch);
	if (nskip == 0)
		return NULL;
	*skip_out = skipped;
	*nskip_out = nskip;
	return plan;
}

bool
sift_preagg_cube_covers_preds(const SiftPreaggCubeDesc *cd, const SiftF2GranOffer *o,
							  const SiftColSchema *schema, const SiftColPred *preds, int npred,
							  const Bitmapset *implied, struct SiftPredSet *psets,
							  int *uncovered_out, bool *decided_ok_out)
{
	const SiftColSchema *sc = o != NULL ? o->schema : schema;
	int			uncovered = 0;
	bool		decided_ok = true;

	for (int k = 0; k < npred; k++)
	{
		const SiftColPred *p = &preds[k];
		const int	phys = o != NULL ? sift_f2_offer_leaf(o, p->col) : p->col;
		const SiftColDef *d = &sc->cols[p->col];
		bool		in_cube = bms_is_member(k, implied);

		for (int dim = 0; !in_cube && dim < cd->ndims; dim++)
			if (cd->dim_leaf[dim] == phys && sift_agg_preagg_pred_on_dim(d, p, cd->dim_kind[dim]))
				in_cube = true;
		if (in_cube)
			continue;
		uncovered++;
		if (o != NULL && o->preds == preds && k < o->npreds)
		{
			if (o->decided != NULL && o->decided[k])
				continue;
			if (o->gd != NULL)
			{
				if (o->zones != NULL)
				{
					const bool	zexc = o->exceptions != NULL ? o->exceptions[k] : false;
					struct SiftPredSet *pset = psets != NULL ? &psets[k] : (o->psets != NULL ? &o->psets[k] : NULL);

					if (o->zones[k] == NULL ||
						sift_f2_zone_verdict(d, p, o->zones[k], o->gd->nrows, zexc, pset) != Z_ALL)
						decided_ok = false;
				}
				continue;
			}
		}
		else if (o != NULL && o->gd != NULL)
			continue;
		decided_ok = false;
	}
	if (uncovered_out != NULL)
		*uncovered_out = uncovered;
	if (decided_ok_out != NULL)
		*decided_ok_out = decided_ok;
	return uncovered == 0 || (o != NULL && decided_ok);
}

bool
sift_preagg_plan_layout_preds_ok(const SiftPreaggPlanPredQuery *q)
{
	const SiftPreaggBindLayout *layout = q->layout;
	const SiftF2GranOffer *o = q->offer;
	const bool	all_pass = q->npred == 0 || (o != NULL && o->rows_pass);
	const bool	have_decided = o != NULL && o->decided != NULL && o->npreds == q->npred;
	const bool	have_zones = o != NULL && !have_decided && o->zones != NULL &&
		o->preds == q->preds && o->npreds == q->npred && o->gd != NULL;

	if (layout == NULL || layout->ncubes <= 0)
		return false;
	for (int c = 0; c < layout->ncubes; c++)
	{
		const SiftPreaggCubeDesc *cd = &layout->cube[c];
		int			uncovered = 0;
		bool		decided_ok = true;

		if (q->want_kind >= 0 && (cd->flags & SIFT_PCUBE_KIND) != (uint8) q->want_kind)
			continue;
		if (q->cube_ok != NULL && !q->cube_ok(cd, q->cube_arg))
			continue;
		if (all_pass)
			return true;
		if (sift_preagg_cube_covers_preds(cd, o, q->schema, q->preds, q->npred,
										  q->implied, q->psets, &uncovered, &decided_ok))
		{
			if (q->reject_all_uncovered_without_zones && !have_decided && !have_zones &&
				uncovered == q->npred)
				continue;
			return true;
		}
	}
	return false;
}

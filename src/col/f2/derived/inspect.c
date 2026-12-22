#include "postgres.h"
#include "core/bounds.h"
#include "core/u64set.h"

#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "utils/acl.h"

#include "agg/refuse.h"
#include "agg/order/bsort.h"
#include "col/f2/cache.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/derived/dirty_plan.h"
#include "col/f2/derived/proj.h"
#include "col/f2/f2.h"
#include "col/f2/journal.h"
#include "port/pg_bitutils.h"
#include "col/f2/lookup/impact.h"
#include "col/f2/lookup/route.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/proj/proj.h"
#include "col/f2/scope/impact.h"
#include "col/f2/scope/scope.h"
#include "core/catalog.h"
#include "core/f2/inspect.h"
#include "core/granule_rows.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/maint/sched.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/ops.h"
#include "core/page_io.h"
#include "core/quarantine/quarantine.h"
#include "core/sql/inspect_ops.h"
#ifdef SIFT_TESTING
#include "core/sql/sql.h"
#endif
#include "core/subxact.h"
#include "core/visibility/visibility.h"
#include "table/f2/col_delta/col_delta.h"

int
sift_derived_inspect_parts(Relation index, const SiftColMetaPageData *meta, SiftDerivedPartFn visit, void *arg)
{
	SiftDerivedLedger ledger;
	uint32		part_id = sift_derived_part_id(index);
	int			n = 0;
	SiftU64Set	seen;
	MemoryContext scratch = visit != NULL ? sift_mem_allocset_create(CurrentMemoryContext, "sift derived part") : NULL;

	sift_derived_ledger_read(index, meta, &ledger, false);
	sift_u64set_init(&seen, (uint64) Max(ledger.n, 1));
	for (int i = 0; i < ledger.n; i++)
	{
		const SiftDerivedRecord *r = &ledger.records[i];

		CHECK_FOR_INTERRUPTS();
		if (r->link.derived_gen == 0 || sift_lookup_route_gen(r->link.src_gen) ||
			!sift_u64set_add(&seen, r->link.derived_gen))
			continue;
		n++;
		if (visit != NULL)
		{
			MemoryContext old = MemoryContextSwitchTo(scratch);

			visit(index, part_id, &r->part, arg);
			MemoryContextSwitchTo(old);
			MemoryContextReset(scratch);
		}
	}
	sift_u64set_free(&seen);
	if (scratch != NULL)
		MemoryContextDelete(scratch);
	if (ledger.records != NULL)
	{
		pfree(ledger.records);
		pfree(ledger.blocks);
	}
	return n;
}

static SiftDerivedState
derived_state(Relation index, const SiftDerivedBase *base, const SiftDerivedLinkHeader *header)
{
	SiftDerivedLinkHeader identity;

	if (base->rel == NULL || header->derived_state == SIFT_DERIVED_DETACHED)
		return SIFT_DERIVED_DETACHED;
	if (header->derived_state == 0)
		return SIFT_DERIVED_BUILDING;
	identity = sift_derived_identity(base, index);
	if (!sift_derived_same_base(header, &identity))
		return SIFT_DERIVED_STALE;
	return header->derived_state;
}

SiftDerivedSourcePart
sift_derived_source_part(Relation base, const SiftPlanSnapshot *plan, int i, const SiftPartDesc *part, uint64 att_bloom, SiftTblVis *vis)
{
	const SiftPartitionEntry *entry = &plan->partitions[i];
	const SiftPartTailView *tv = &plan->tails[i];
	const bool  patched = att_bloom != 0 && tv->has_col_delta &&
		(sift_col_delta_part_att_bloom(base, entry, tv, part, vis, plan->manifest_version, att_bloom) & att_bloom) != 0;

	return (SiftDerivedSourcePart) {*part, (uint32) entry->part_id, patched, false};
}

bool
sift_derived_track_col_delta(const SiftDerivedOps *ops)
{
	return ops->col_delta_bloom != NULL;
}

int
sift_derived_ledger_gens(const SiftDerivedLedger *ledger)
{
	int			n = 0;

	sift_phase_visit(sift_resource_id(col_derived_inspect, ledger_gens_visits, count));
	if (ledger->gens_valid)
		return ledger->gens;
	uint64 prev = 0;

	for (int i = 0; i < ledger->n; i++)
	{
		SiftDerivedRecord item;
		const uint64 gen = sift_derived_get(ledger, i, &item)->link.src_gen;

		if (!sift_derived_is_synthetic_gen(gen) && gen != prev)
			n++;
		prev = gen;
	}
	((SiftDerivedLedger *) ledger)->gens = n;
	((SiftDerivedLedger *) ledger)->gens_valid = true;
	return n;
}

static const uint32 exact_diag_links = 512U;
static const uint32 exact_diag_parts = 32U;

typedef struct SiftDerivedDirty
{
	int64		dirty_parts;
	int64		dirty_granules;
	int64		dirty_rows;
	int64		est_rewrite_bytes;
	uint64		version_lag;
	bool		exact;
	bool		dirty_known;
	bool		base_behind;
	bool		col_delta_present;
	bool		resume_pending;
	bool		lookup_dirty;
	bool		lookup_unknown;
	bool		metadata_only_handoff;
	bool		full_rebuild;
	bool		pairs_dirty;
	bool		pairs_lock_busy;
	uint32		lookup_kinds;
	int64		lookup_dirty_parts;
	int64		lookup_dirty_granules;
} SiftDerivedDirty;

static void
derived_dirty_exact(Relation heap, Relation index, const SiftDerivedBase *binding,
					const SiftDerivedOps *ops, const SiftDerivedLedger *full,
					SiftDerivedState state, const SiftPreaggIndexSpec *spec,
					SiftLookupPlanner *lplanner, SiftDerivedDirty *dirty)
{
	bool		base_guarded = sift_horizon_read_guard(binding->rel);
	const SiftPlanSnapshot *plan = sift_plan_cache_get(binding->rel, CurrentMemoryContext);

	if (ops->build != NULL)
	{
		SiftScopeImpactPlan splan;

		if (state == SIFT_DERIVED_READY &&
			sift_scope_am_plan_impact(heap, binding->rel, index, full, plan, &splan))
		{
			dirty->dirty_parts = (int64) splan.dirty_parts;
			dirty->dirty_granules = (int64) splan.dirty_granules;
			dirty->dirty_rows = (int64) splan.dirty_rows;
			dirty->est_rewrite_bytes = (int64) splan.est_rewrite_bytes;
			dirty->metadata_only_handoff = splan.metadata_only_handoff;
			dirty->full_rebuild = !splan.can_handoff && splan.total_chunks > 0 &&
				splan.dirty_chunks >= splan.total_chunks;
			dirty->pairs_dirty = splan.pairs_dirty;
			dirty->pairs_lock_busy = splan.pairs_lock_busy;
		}
		else
		{
			uint64		bver = sift_col_meta_read(binding->rel).manifest_version;

			dirty->full_rebuild = true;

			if (state != SIFT_DERIVED_READY || bver > full->header.synced_base_manifest_version)
			{
				sift_plan_ensure_inputs(binding->rel, &plan, CurrentMemoryContext, 0);
				for (int i = 0; i < plan->npartitions; i++)
					for (int j = 0; j < plan->partlists[i].nparts; j++)
					{
						const SiftPartDesc *part = &plan->partlists[i].parts[j];

						dirty->dirty_parts++;
						dirty->dirty_granules += Max(part->ngranules, 1);
						dirty->dirty_rows += (int64) part->nrows;
						dirty->est_rewrite_bytes += (int64) part->nbytes;
					}
				if (dirty->dirty_parts == 0 && bver > full->header.synced_base_manifest_version)
				{
					dirty->dirty_parts = 1;
					dirty->dirty_granules = 1;
				}
			}
		}
	}
	else
	{
		SiftDerivedDirtyPlan dplan;
		const SiftDerivedLedger *prev = (state == SIFT_DERIVED_READY || state == SIFT_DERIVED_BUILDING) ? full : NULL;

		if (spec == NULL && ops->kind == SIFT_AM_PREAGG)
			spec = ops->prepare(heap, index, binding, false);
		if (!lplanner->ready && spec != NULL && spec->lookup.decl != NULL && state == SIFT_DERIVED_READY)
			sift_lookup_planner_open(index, &spec->lookup, true, lplanner);
		sift_derived_dirty_plan_build(heap, index, binding, ops, spec, prev, plan,
									  lplanner->ready ? &lplanner->view : NULL,
									  lplanner->ready ? lplanner->verdict : full->verdict,
									  NULL, 0, state == SIFT_DERIVED_READY, true, false,
									  (SiftDerivedResumeCursor) {0}, 0, &dplan);
		dirty->dirty_parts = (int64) dplan.dirty_parts;
		dirty->dirty_granules = (int64) dplan.candidate_granules;
		dirty->dirty_rows = (int64) dplan.dirty_rows;
		dirty->est_rewrite_bytes = (int64) dplan.est_rewrite_bytes;
		dirty->lookup_kinds = dplan.lookup_kinds;
		dirty->lookup_dirty_parts = (int64) dplan.lookup_dirty_parts;
		dirty->lookup_dirty_granules = (int64) dplan.lookup_dirty_granules;
		{
			bool		incremental = state == SIFT_DERIVED_READY && dplan.nparts > 0 &&
									  dplan.dirty_parts < (uint64) dplan.nparts;

			for (int i = 0; !incremental && state == SIFT_DERIVED_READY && i < dplan.nparts; i++)
			{
				const SiftDerivedPartPlan *pp = &dplan.parts[i];

				if (pp->reuse || pp->has_lineage || (pp->ngranules > 0 && pp->dirty_granules < pp->ngranules))
					incremental = true;
			}
			dirty->full_rebuild = !incremental;
		}
		sift_derived_dirty_plan_free(&dplan);
		if (dirty->base_behind && dirty->dirty_parts == 0 && dirty->dirty_granules == 0)
		{
			sift_plan_ensure_inputs(binding->rel, &plan, CurrentMemoryContext, 0);
			for (int i = 0; i < plan->npartitions; i++)
				for (int j = 0; j < plan->partlists[i].nparts; j++)
				{
					const SiftPartDesc *part = &plan->partlists[i].parts[j];

					if (part->level != 0)
						continue;
					dirty->dirty_parts++;
					dirty->dirty_granules += Max(part->ngranules, 1);
					dirty->dirty_rows += (int64) part->nrows;
					dirty->est_rewrite_bytes += (int64) part->nbytes;
				}
			if (dirty->dirty_parts > 0)
				dirty->full_rebuild = false;
		}
	}
	dirty->exact = true;
	dirty->dirty_known = true;
	sift_horizon_read_unguard(binding->rel, base_guarded);
}

static bool
base_has_col_delta(Relation base)
{
	bool		guarded = sift_horizon_read_guard(base);
	const SiftPlanSnapshot *plan = sift_plan_cache_get(base, CurrentMemoryContext);
	bool		has = false;

	for (int i = 0; i < plan->npartitions; i++)
		if ((plan->partitions[i].flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
		{
			has = true;
			break;
		}
	sift_horizon_read_unguard(base, guarded);
	return has;
}

static SiftDerivedDirty
derived_dirty_summary(Relation heap, Relation index, const SiftColMetaPageData *meta,
					  const SiftDerivedBase *binding, const SiftDerivedLedger *ledger,
					  const SiftDerivedRecord *scope_root, SiftDerivedState state)
{
	SiftDerivedDirty dirty = {0};
	const SiftDerivedOps *ops = sift_derived_ops(index);
	const SiftPreaggIndexSpec *spec = NULL;
	SiftLookupPlanner lplanner = {0};

	if (binding->rel == NULL || ops == NULL || state == SIFT_DERIVED_DETACHED)
	{
		dirty.dirty_known = true;
		return dirty;
	}
	sift_phase_visit(sift_resource_id(col_derived_inspect, derived_dirty_summary_visits, count));
	{
		const SiftColMetaPageData bmeta = sift_col_meta_read(binding->rel);
		const uint64 bver = bmeta.manifest_version;
		uint64		synced = ledger->header.synced_base_manifest_version;
		const uint64 gr = (uint64) Max(sift_f2_granule_rows(), 1);
		const uint64 est_granules = bmeta.total_rows > 0 ? (bmeta.total_rows + gr - 1) / gr : 0;
		const bool exact_budget =
			meta->nderived_links <= exact_diag_links &&
			bmeta.npartitions <= exact_diag_parts &&
			est_granules <= exact_diag_links &&
			(!ledger->v3 || !BlockNumberIsValid(ledger->validated.head) ||
			 sift_derived_epoch_pages(ledger->validated.count) <= 1);

		if (state == SIFT_DERIVED_READY && synced > 0 && ledger->resume.src_gen == 0)
		{
			const uint64 obs_ver = sift_maint_rel_obs_synced_ver(MyDatabaseId, RelationGetRelid(index),
																 index->rd_locator.relNumber,
																 binding->rel->rd_locator.relNumber);

			if (obs_ver > synced && obs_ver <= bver)
				synced = obs_ver;
		}

		dirty.base_behind = bver > synced;
		dirty.version_lag = bver > synced ? bver - synced : 0;
		dirty.resume_pending = ledger->resume.src_gen != 0;
		if (state == SIFT_DERIVED_READY)
		{
			if (ops->kind == SIFT_AM_SCOPE)
			{
				if (scope_root != NULL && scope_root->link.derived_gen != 0)
				{
					SiftDerivedLedger one = {.records = (SiftDerivedRecord *) scope_root,.n = 1};

					dirty.pairs_dirty = sift_scope_am_pairs_changed_nowait(index, &one);
				}
			}
			else if (ops->kind == SIFT_AM_PREAGG)
			{
				const SiftPreaggIndexOptions *opt = (const SiftPreaggIndexOptions *) index->rd_options;

				if (opt != NULL && opt->list_lookup != 0)
				{
					spec = ops->prepare(heap, index, binding, false);
					if (spec != NULL && spec->lookup.decl != NULL)
					{
						sift_lookup_planner_open(index, &spec->lookup, true, &lplanner);
						if (lplanner.ready)
						{
							if (!ledger->lookup_certified)
								dirty.lookup_dirty = true;
							else
							{
								SiftDerivedListPart dlp = sift_derived_list_stamp_part(&lplanner.view.header, index,
																						   lplanner.view.where,
																						   &ledger->certified_lookup[0],
																						   &ledger->certified_lookup[1]);
								if (!IsParallelWorker())
									sift_f2_journal_flush();
								if (sift_derived_list_mvcc_ok(&dlp, lplanner.view.snapshot))
									sift_derived_list_unlock(&dlp);
								else
									dirty.lookup_dirty = true;
							}
						}
						else
							dirty.lookup_unknown = true;
					}
				}
			}
			if (!dirty.base_behind && !dirty.resume_pending && !dirty.lookup_dirty &&
				!dirty.lookup_unknown && !dirty.pairs_dirty)
			{
				dirty.col_delta_present = base_has_col_delta(binding->rel);
				if (!dirty.col_delta_present)
				{
					if (lplanner.ready)
						sift_lookup_planner_close(&lplanner);
					dirty.dirty_known = true;
					dirty.dirty_granules = 0;
					return dirty;
				}
			}
		}
		if (!exact_budget)
		{
			if (lplanner.ready)
				sift_lookup_planner_close(&lplanner);
			if ((state != SIFT_DERIVED_READY && bver == synced) ||
				(state == SIFT_DERIVED_READY && !dirty.base_behind && dirty.resume_pending &&
				 !dirty.lookup_dirty && !dirty.lookup_unknown && !dirty.pairs_dirty))
			{
				if (ledger->has_diag && (ledger->diag_flags & SIFT_DERIVED_DIAG_HAS_DIRTY))
				{
					dirty.dirty_known = true;
					dirty.dirty_granules = (int64) ledger->diag_dirty_granules;
				}
			}
			return dirty;
		}
		{
			SiftDerivedLedger full = {0};

			sift_derived_ledger_read(index, meta, &full, false);
			derived_dirty_exact(heap, index, binding, ops, &full, state, spec, &lplanner, &dirty);
			if (full.records != NULL)
			{
				pfree(full.records);
				pfree(full.blocks);
			}
			if (full.epochs != NULL)
				pfree(full.epochs);
		}
		if (lplanner.ready)
			sift_lookup_planner_close(&lplanner);
	}
	return dirty;
}

static const char *
derived_lag(Relation index, Relation heap, const SiftDerivedRecord *scope_root,
			const SiftDerivedDirty *dirty, bool scope)
{
	if (dirty->exact)
	{
		const bool	has_dirty =
			dirty->dirty_parts > 0 || dirty->dirty_granules > 0 || dirty->metadata_only_handoff;
		const char *mode = dirty->full_rebuild ? "full rebuild" : "incremental refresh";

		if (dirty->base_behind && (has_dirty || (!scope && sift_derived_needs_refresh(heap, index))))
		{
			if (has_dirty)
				return psprintf("Derived index needs %s, " UINT64_FORMAT " manifest version(s) behind its base ("
								INT64_FORMAT " dirty part(s), " INT64_FORMAT " dirty granule(s), ~" INT64_FORMAT " bytes to rewrite)",
								mode, dirty->version_lag, dirty->dirty_parts, dirty->dirty_granules, dirty->est_rewrite_bytes);
			return psprintf("Derived index needs %s, " UINT64_FORMAT " manifest version(s) behind its base",
							mode, dirty->version_lag);
		}
		if (!scope && dirty->lookup_dirty_parts > 0 &&
			dirty->dirty_parts == dirty->lookup_dirty_parts &&
			dirty->dirty_granules == dirty->lookup_dirty_granules)
			return psprintf("Derived index is behind lookup changes (%s: " INT64_FORMAT " dirty part(s), "
							INT64_FORMAT " dirty granule(s), ~" INT64_FORMAT " bytes to rewrite)",
							sift_lookup_impact_label(dirty->lookup_kinds),
							dirty->lookup_dirty_parts, dirty->lookup_dirty_granules, dirty->est_rewrite_bytes);
		if (scope && (dirty->pairs_dirty ||
			(!dirty->pairs_lock_busy && scope_root != NULL && scope_root->link.derived_gen != 0 &&
			 sift_scope_am_pairs_changed_nowait(index, &(SiftDerivedLedger) {.records = (SiftDerivedRecord *) scope_root,.n = 1}))))
		{
			if (dirty->dirty_granules > 0)
				return psprintf("Derived index has " INT64_FORMAT " dirty granule(s) (~" INT64_FORMAT
								" bytes to rewrite) behind changes to its pairs relation",
								dirty->dirty_granules, dirty->est_rewrite_bytes);
			return "Derived index is behind changes to its pairs relation";
		}
		if (has_dirty)
			return psprintf("Derived index needs %s behind its base ("
							INT64_FORMAT " dirty part(s), " INT64_FORMAT " dirty granule(s), ~" INT64_FORMAT " bytes to rewrite)",
							mode, dirty->dirty_parts, dirty->dirty_granules, dirty->est_rewrite_bytes);
		return NULL;
	}
	if (dirty->resume_pending)
		return "Derived index has an incremental partial refresh in progress";
	if (dirty->base_behind)
		return psprintf("Derived index needs incremental refresh, " UINT64_FORMAT " manifest version(s) behind its base",
						dirty->version_lag);
	if (!scope && dirty->lookup_dirty)
		return "Derived index is behind lookup changes";
	if (scope && dirty->pairs_dirty)
		return "Derived index is behind changes to its pairs relation";
	if (!scope && dirty->col_delta_present && !dirty->lookup_unknown &&
		sift_derived_needs_refresh(heap, index))
		return "Derived index needs incremental refresh behind its base";
	return NULL;
}

void
sift_derived_note_unusable(Relation index, const SiftDerivedBase *base, const SiftDerivedLinkHeader *header, const char *arm)
{
	SiftDerivedState state;
	AggRefusal	why;
	SiftRefusalCandidate cand = {.indexoid = RelationGetRelid(index), .amoid = index->rd_rel->relam, .cube_ordinal = -1, .coverage = -1.0, .linked_ratio = -1.0};

	if (!sift_agg_arms_noted())
		return;
	state = derived_state(index, base, header);
	why = state == SIFT_DERIVED_STALE ? AGG_REFUSE_STALE :
		state == SIFT_DERIVED_DETACHED ? AGG_REFUSE_DETACHED : AGG_REFUSE_UNLINKED;
	sift_agg_arm_candidate_refused(arm, &cand, why, RelationGetRelationName(index), false);
}

typedef struct DerivedStatusReadCtx
{
	StatusRow  *row;
	Relation	heap;
	Relation	base;
	Relation	index;
	const SiftColMetaPageData *meta;
	SiftDerivedState state;
	SiftDerivedDirty dirty;
	int64		live_rows;
	int64		data_bytes;
	int64		slack_bytes;
	bool		has_slack;
	bool		lagging;
} DerivedStatusReadCtx;

static void
derived_status_read_cb(void *arg)
{
	DerivedStatusReadCtx *ctx = arg;
	bool		guarded = sift_horizon_read_guard(ctx->index);
	SiftDerivedLedger ledger = {0};
	SiftDerivedRecord scope_root = {0};
	bool		is_scope = ctx->index->rd_rel->relam == sift_catalog()->scope_am;
	bool		has_scope_root = false;
	SiftDerivedBase binding = sift_derived_bound(ctx->heap, ctx->index, ctx->base);

	sift_derived_ledger_read(ctx->index, ctx->meta, &ledger, true);
	if (is_scope)
		has_scope_root = sift_derived_ledger_first(ctx->index, ctx->meta, &ledger.header, &scope_root);
	ctx->state = derived_state(ctx->index, &binding, &ledger.header);
	ctx->dirty = derived_dirty_summary(ctx->heap, ctx->index, ctx->meta, &binding, &ledger,
									   has_scope_root ? &scope_root : NULL, ctx->state);
	if (ctx->state == SIFT_DERIVED_READY)
	{
		const char *lag = derived_lag(ctx->index, ctx->heap,
									  has_scope_root ? &scope_root : NULL,
									  &ctx->dirty, is_scope);

		ctx->lagging = lag != NULL;
		if (ctx->row->check_derived_lag)
			ctx->row->derived_lag = lag;
	}
	if (ledger.has_diag)
	{
		ctx->has_slack = true;
		ctx->slack_bytes = (int64) ledger.total_slack_bytes;
	}
	else if (ctx->meta->nderived_links == 0)
	{
		ctx->has_slack = true;
		ctx->slack_bytes = 0;
	}
	else if (is_scope && ctx->meta->nderived_links == 1 && has_scope_root)
	{
		ctx->has_slack = true;
		ctx->slack_bytes = scope_root.link.derived_gen != 0 && scope_root.part.nbytes > 0 ?
			(int64) (SIFT_PAYLOAD_PAGES(scope_root.part.nbytes) * BLCKSZ - scope_root.part.nbytes) : 0;
	}
	else if (is_scope && !ledger.v3 && ctx->meta->nderived_links <= exact_diag_links)
	{
		SiftDerivedLedger full = {0};

		sift_derived_ledger_read(ctx->index, ctx->meta, &full, false);
		ctx->has_slack = true;
		for (int i = 0; i < full.n; i++)
		{
			const SiftDerivedRecord *r = &full.records[i];

			if (r->link.derived_gen != 0 && r->part.nbytes > 0)
				ctx->slack_bytes += (int64) (SIFT_PAYLOAD_PAGES(r->part.nbytes) * BLCKSZ - r->part.nbytes);
		}
		if (full.records != NULL)
		{
			pfree(full.records);
			pfree(full.blocks);
		}
		if (full.epochs != NULL)
			pfree(full.epochs);
	}
	ctx->live_rows = ledger.header.total_linked_rows;
	ctx->data_bytes = (int64) ledger.header.total_derived_bytes;
	sift_horizon_read_unguard(ctx->index, guarded);
}

static const char *
derived_maint_due(Relation index, const SiftColMetaPageData *meta, const SiftF2Free *st,
				  const DerivedStatusReadCtx *ctx, bool is_scope)
{
	int64		rel_blocks = RelationGetNumberOfBlocks(index);
	int64		high_water = sift_fsm_effective_high_water(index, meta->high_water, (BlockNumber) rel_blocks);
	int64		tail_blocks = (int64) sift_fsm_tail_blocks_fast(index, meta->high_water, (BlockNumber) rel_blocks);
	bool		due_refresh = ctx->lagging || ctx->dirty.base_behind || ctx->dirty.pairs_dirty ||
							  ctx->dirty.lookup_dirty || ctx->dirty.resume_pending ||
							  ctx->dirty.dirty_granules > 0 || ctx->dirty.dirty_parts > 0;

	if (ctx->state == SIFT_DERIVED_STALE)
		return "derived_rebuild";
	if (ctx->state == SIFT_DERIVED_BUILDING)
		return "derived_refresh";
	if (ctx->state == SIFT_DERIVED_READY && due_refresh)
		return is_scope ? "scope_refresh" : "derived_refresh";
	if (ctx->state == SIFT_DERIVED_READY &&
		(int64) st->reusable_blocks >= SIFT_TAIL_SHRINK_MIN_BLOCKS &&
		(int64) st->reusable_blocks * 100 >= (int64) SIFT_TAIL_SHRINK_FREE_PCT * high_water &&
		(tail_blocks > 0 || rel_blocks > high_water))
		return "tail_shrink";
	return NULL;
}

void
sift_derived_status(StatusRow *row, Relation heap, Relation base, Relation index)
{
	SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftF2Free	st = sift_f2_inspect_free(index);
	DerivedStatusReadCtx ctx = {.row = row, .heap = heap, .base = base, .index = index, .meta = &meta};
	ErrorData  *e;
	bool		is_scope = index->rd_rel->relam == sift_catalog()->scope_am;
	int64		size = (int64) RelationGetNumberOfBlocks(index) * BLCKSZ;
	int64		reusable_bytes = (int64) st.reusable_blocks * BLCKSZ;
	int64		free_bytes = (int64) (st.reusable_blocks + st.quarantine_blocks + st.struct_pending_blocks) * BLCKSZ;
	const char *shrink_blocked_by = sift_api_shrink_blocked_by(sift_fsm_shrink_block(index, meta.shrink_blocked));
	bool		busy = sift_f2_maintenance_busy(index);
	static const char *const names[] = {
		[SIFT_DERIVED_BUILDING] = "building", [SIFT_DERIVED_READY] = "ready",
		[SIFT_DERIVED_DETACHED] = "detached", [SIFT_DERIVED_STALE] = "stale"
	};

	sift_phase_visit(sift_resource_id(col_derived_inspect, derived_status_visits, count));
	e = sift_run_in_subxact(derived_status_read_cb, &ctx, CurrentMemoryContext, NULL, 0);
	put(row, ST_FORMAT_MAJOR, Int16GetDatum(meta.common.format_major));
	put(row, ST_FORMAT_MINOR, Int16GetDatum(meta.common.format_minor));
	if (e != NULL)
	{
		(void) sift_damage_caught(e);
		put_text(row, ST_FORMAT_NOTE,
				 psprintf("Format %u.%u derived index (unreadable ledger: %s: %s)",
						  meta.common.format_major, meta.common.format_minor,
						  unpack_sql_state(e->sqlerrcode),
						  e->detail != NULL && e->detail[0] != '\0' ? e->detail : e->message));
		put_text(row, ST_STATE, "failing");
		FreeErrorData(e);
	}
	else
	{
		const char *due = derived_maint_due(index, &meta, &st, &ctx, is_scope);

		put_text(row, ST_STATE, meta.failures_consec > 0 &&
			(ctx.state == SIFT_DERIVED_READY || ctx.state == SIFT_DERIVED_BUILDING) ? "failing" :
			busy && ctx.state == SIFT_DERIVED_READY ? "maintaining" : names[ctx.state]);
		if (due != NULL)
			put_text(row, ST_MAINT_DUE, due);
	}
	put_i64(row, ST_LIVE_ROWS, ctx.live_rows);
	put_ratio(row, ST_B_PER_ROW, size, ctx.live_rows);
	put_percent(row, ST_UTIL_PCT, size - free_bytes - (ctx.has_slack ? ctx.slack_bytes : 0), size);
	put_i64(row, ST_DATA_BYTES, ctx.data_bytes);
	put_i64(row, ST_META_BYTES, Max(0, size - ctx.data_bytes - free_bytes - ctx.slack_bytes));
	put_i64(row, ST_FREE_BYTES, free_bytes);
	put_i64(row, ST_REUSABLE_BYTES, reusable_bytes);
	if (ctx.has_slack)
		put_i64(row, ST_SLACK_BYTES, ctx.slack_bytes);
	put_i64(row, ST_DIRTY_ROWS, ctx.dirty.dirty_known ? ctx.dirty.dirty_rows : 0);
	put_i64(row, ST_DEAD_ROWS, 0);
	if (ctx.dirty.dirty_known)
		put_i64(row, ST_DIRTY_GRANULES, ctx.dirty.dirty_granules);
	if (is_scope)
	{
		int16		scopes = (e == NULL && (ctx.state == SIFT_DERIVED_READY || ctx.state == SIFT_DERIVED_STALE)) ? 1 : 0;
		bool		scope_stale = scopes > 0 && (ctx.state == SIFT_DERIVED_STALE || ctx.lagging);

		put(row, ST_SCOPES, Int16GetDatum(scopes));
		put(row, ST_STALE_SCOPES, Int16GetDatum(scope_stale ? 1 : 0));
	}
	put_i64(row, ST_STRUCT_PENDING_BLOCKS, st.struct_pending_blocks);
	put_bool(row, ST_MAINT_RUNNING, busy);
	put_i32(row, ST_MAINT_FAILURES, meta.failures_consec);
	put_ts(row, ST_LAST_MAINT_AT, meta.maint_ok_at);
	put_ts(row, ST_LAST_SHRINK_AT, meta.last_shrink_at);
	if (shrink_blocked_by != NULL)
		put_text(row, ST_SHRINK_BLOCKED_BY, shrink_blocked_by);
}

SiftBlockSort *
sift_derived_sources(Relation base, const SiftPlanSnapshot *plan, uint64 att_bloom, uint64 budget, const SiftU64Set *unchanged)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, derived_sources_visits, count));
	SiftBlockSort *parts = sift_bsort_begin_raw(CurrentMemoryContext, budget / 4, -1, false, false,
											   sift_bsort_bytes_cmp, NULL);
	SiftTblVis vis;

	if (att_bloom != 0)
	{
		Snapshot	snap = sift_vacuum_maint_snap(true);

		if (snap == NULL)
			att_bloom = 0;
		else
			sift_tbl_f2_vis_begin(&vis, base, snap);
	}
	for (int i = 0; i < plan->npartitions; i++)
		for (int j = 0; j < plan->partlists[i].nparts; j++)
		{
			const SiftPartDesc *part = &plan->partlists[i].parts[j];

			if (part->level > 0)
			{
				SiftDerivedSourcePart source = sift_derived_source_part(base, plan, i, part, att_bloom, &vis);

				source.unchanged = unchanged != NULL && sift_u64set_has(unchanged, part->part_gen);
				sift_bsort_put_raw(parts, part->part_gen, &source, sizeof(source));
			}
		}
	sift_bsort_finish(parts);
	return parts;
}

#ifdef SIFT_TESTING
uint64 sift_merge_width, sift_link_reused, sift_link_streamed, sift_retired_peak;

PG_FUNCTION_INFO_V1(sift_test_refresh_bounds);

Datum
sift_test_refresh_bounds(PG_FUNCTION_ARGS)
{
	Datum v[] = {Int64GetDatum(sift_merge_width), Int64GetDatum(sift_link_reused),
		Int64GetDatum(sift_link_streamed), Int64GetDatum(sift_retired_peak)};
	bool n[lengthof(v)] = {0};

	sift_merge_width = sift_link_reused = sift_link_streamed = sift_retired_peak = 0;
	return sift_result_row(fcinfo, v, n);
}

PG_FUNCTION_INFO_V1(sift_test_derived_diag_work);

Datum
sift_test_derived_diag_work(PG_FUNCTION_ARGS)
{
	Datum		values[] = {
		Int64GetDatum((int64) sift_test_dirty_plan_builds),
		Int64GetDatum((int64) sift_test_full_ledger_walks),
		Int64GetDatum((int64) sift_test_epoch_pages_read)
	};
	bool		nulls[lengthof(values)] = {0};

	sift_test_dirty_plan_builds = 0;
	sift_test_full_ledger_walks = 0;
	sift_test_epoch_pages_read = 0;
	return sift_result_row(fcinfo, values, nulls);
}
#endif

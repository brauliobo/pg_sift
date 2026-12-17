#include "postgres.h"
#include "core/bounds.h"
#include "core/u64set.h"

#include "access/genam.h"
#include "access/table.h"
#include "catalog/index.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "utils/acl.h"
#include "utils/hsearch.h"
#include "utils/lsyscache.h"

#include "agg/refuse.h"
#include "agg/order/bsort.h"
#include "col/f2/cache.h"
#include "col/f2/check_int.h"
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
#include "core/check.h"
#include "core/errctx.h"
#include "core/f2/inspect.h"
#include "core/granule_rows.h"
#include "core/horizon.h"
#include "core/inspect.h"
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
		if (r->link.derived_gen == 0 || r->link.src_gen == SIFT_LOOKUP_ROUTE_SRC_GEN ||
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
sift_derived_track_col_delta(Relation index pg_attribute_unused(), const SiftDerivedOps *ops,
							 const SiftDerivedLinkHeader *header pg_attribute_unused())
{
	return ops->kind == SIFT_AM_PREAGG;
}

int
sift_derived_ledger_gens(const SiftDerivedLedger *ledger)
{
	int			n = 0;

	sift_phase_visit(sift_resource_id(col_derived_inspect, ledger_gens_visits, count));
	uint64 prev = 0;

	for (int i = 0; i < ledger->n; i++)
	{
		SiftDerivedRecord item;
		const uint64 gen = sift_derived_get(ledger, i, &item)->link.src_gen;

		if (!sift_derived_is_synthetic_gen(gen) && gen != prev)
			n++;
		prev = gen;
	}
	return n;
}

static const uint32 exact_diag_links = 512U;
static const uint32 exact_diag_parts = 32U;

typedef struct SiftDerivedDirty
{
	int64		dirty_parts;
	int64		dirty_granules;
	int64		est_rewrite_bytes;
	uint64		version_lag;
	bool		exact;
	bool		dirty_known;
	bool		base_behind;
	bool		resume_pending;
	bool		lookup_dirty;
	bool		lookup_unknown;
	bool		metadata_only_handoff;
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
			dirty->est_rewrite_bytes = (int64) splan.est_rewrite_bytes;
			dirty->metadata_only_handoff = splan.metadata_only_handoff;
			dirty->pairs_dirty = splan.pairs_dirty;
			dirty->pairs_lock_busy = splan.pairs_lock_busy;
		}
		else
		{
			uint64		bver = sift_col_meta_read(binding->rel).manifest_version;

			if (state != SIFT_DERIVED_READY || bver > full->header.synced_base_manifest_version)
			{
				sift_plan_ensure_inputs(binding->rel, &plan, CurrentMemoryContext, 0);
				for (int i = 0; i < plan->npartitions; i++)
					for (int j = 0; j < plan->partlists[i].nparts; j++)
					{
						const SiftPartDesc *part = &plan->partlists[i].parts[j];

						dirty->dirty_parts++;
						dirty->dirty_granules += Max(part->ngranules, 1);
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

		if (spec == NULL && sift_derived_track_col_delta(index, ops, &full->header))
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
		dirty->est_rewrite_bytes = (int64) dplan.est_rewrite_bytes;
		dirty->lookup_kinds = dplan.lookup_kinds;
		dirty->lookup_dirty_parts = (int64) dplan.lookup_dirty_parts;
		dirty->lookup_dirty_granules = (int64) dplan.lookup_dirty_granules;
		sift_derived_dirty_plan_free(&dplan);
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
		const uint64 synced = ledger->header.synced_base_manifest_version;
		const uint64 gr = (uint64) Max(sift_f2_granule_rows(), 1);
		const uint64 est_granules = bmeta.total_rows > 0 ? (bmeta.total_rows + gr - 1) / gr : 0;
		const bool exact_budget =
			meta->nderived_links <= exact_diag_links &&
			bmeta.npartitions <= exact_diag_parts &&
			est_granules <= exact_diag_links &&
			!(ledger->v3 && ledger->validated.count > 0 && BlockNumberIsValid(ledger->validated.head));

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
								SiftDerivedListPart dlp = {.hdr = lplanner.view.header};

								dlp.hdr.entity_stamp = ledger->certified_lookup[0];
								dlp.hdr.lookup_stamp = ledger->certified_lookup[1];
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
				!dirty.lookup_unknown && !dirty.pairs_dirty &&
				!(sift_derived_track_col_delta(index, ops, &ledger->header) &&
				  base_has_col_delta(binding->rel)))
			{
				if (lplanner.ready)
					sift_lookup_planner_close(&lplanner);
				dirty.dirty_known = true;
				dirty.dirty_granules = 0;
				return dirty;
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
		if (dirty->base_behind &&
			(dirty->dirty_parts > 0 || dirty->dirty_granules > 0 || dirty->metadata_only_handoff ||
			 (!scope && sift_derived_needs_refresh(heap, index))))
		{
			if (dirty->dirty_parts > 0 || dirty->dirty_granules > 0 || dirty->metadata_only_handoff)
				return psprintf("Derived index is " UINT64_FORMAT " manifest version(s) behind its base ("
								INT64_FORMAT " dirty part(s), " INT64_FORMAT " dirty granule(s), ~" INT64_FORMAT " bytes to rewrite)",
								dirty->version_lag, dirty->dirty_parts, dirty->dirty_granules, dirty->est_rewrite_bytes);
			return psprintf("Derived index is " UINT64_FORMAT " manifest version(s) behind its base", dirty->version_lag);
		}
		if (!scope && dirty->lookup_dirty_parts > 0)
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
		return NULL;
	}
	if (dirty->base_behind)
		return psprintf("Derived index is " UINT64_FORMAT " manifest version(s) behind its base",
						dirty->version_lag);
	if (dirty->resume_pending)
		return "Derived index has a partial refresh in progress";
	if (!scope && dirty->lookup_dirty)
		return "Derived index is behind lookup changes";
	if (scope && dirty->pairs_dirty)
		return "Derived index is behind changes to its pairs relation";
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
	if (ctx->row->check_derived_lag && ctx->state == SIFT_DERIVED_READY)
		ctx->row->derived_lag = derived_lag(ctx->index, ctx->heap,
											has_scope_root ? &scope_root : NULL,
											&ctx->dirty, is_scope);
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

void
sift_derived_status(StatusRow *row, Relation heap, Relation base, Relation index)
{
	SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftF2Free	st = sift_f2_inspect_free(index);
	DerivedStatusReadCtx ctx = {.row = row, .heap = heap, .base = base, .index = index, .meta = &meta};
	ErrorData  *e;
	int64		size = (int64) RelationGetNumberOfBlocks(index) * BLCKSZ;
	int64		reusable_bytes = (int64) st.reusable_blocks * BLCKSZ;
	int64		free_bytes = (int64) (st.reusable_blocks + st.quarantine_blocks + st.struct_pending_blocks) * BLCKSZ;
	const char *shrink_blocked_by = sift_api_shrink_blocked_by(sift_f2_shrink_block(meta.shrink_blocked, st.quarantine_blocks));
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
		put_text(row, ST_STATE, meta.failures_consec > 0 &&
			(ctx.state == SIFT_DERIVED_READY || ctx.state == SIFT_DERIVED_BUILDING) ? "failing" : names[ctx.state]);
	}
	put_i64(row, ST_LIVE_ROWS, ctx.live_rows);
	put_i64(row, ST_DATA_BYTES, ctx.data_bytes);
	put_i64(row, ST_META_BYTES, Max(0, size - ctx.data_bytes - free_bytes - ctx.slack_bytes));
	put_i64(row, ST_FREE_BYTES, free_bytes);
	put_i64(row, ST_REUSABLE_BYTES, reusable_bytes);
	if (ctx.has_slack)
		put_i64(row, ST_SLACK_BYTES, ctx.slack_bytes);
	put_i64(row, ST_DIRTY_ROWS, 0);
	put_i64(row, ST_DEAD_ROWS, 0);
	if (ctx.dirty.dirty_known)
		put_i64(row, ST_DIRTY_GRANULES, ctx.dirty.dirty_granules);
	put_i32(row, ST_MAINT_FAILURES, meta.failures_consec);
	put_ts(row, ST_LAST_MAINT_AT, meta.maint_ok_at);
	put_ts(row, ST_LAST_SHRINK_AT, meta.last_shrink_at);
	if (shrink_blocked_by != NULL)
		put_text(row, ST_SHRINK_BLOCKED_BY, shrink_blocked_by);
}

typedef struct DerivedCheckCtx
{
	Relation    heap;
	Relation    index;
} DerivedCheckCtx;

#ifdef SIFT_TESTING
int			sift_test_check_base_walks = 0;
int			sift_test_check_base_dirs = 0;
#endif

/* A base part the deletion vector of a packed pre-aggregate is bounded by, as one walk of the base manifest found it */
typedef struct BasePart
{
	uint64		gen;
	bool		found;
	SiftPartDesc desc;
	uint32		part_id;
} BasePart;

static bool
packed_dv_root(const SiftDerivedRecord *r)
{
	return r->link.derived_gen != 0 && r->granule == 0 && !(r->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD);
}

static bool
collect_base_parts(Relation base, const SiftPartitionEntry *entry, void *arg)
{
	HTAB	   *wanted = arg;
	int			np;
	SiftPartDesc *parts = sift_manifest_read_parts(base, entry, &np);

	for (int p = 0; p < np; p++)
	{
		BasePart   *match = hash_search(wanted, &parts[p].part_gen, HASH_FIND, NULL);

		if (match != NULL && !match->found)
		{
			match->found = true;
			match->desc = parts[p];
			match->part_id = (uint32) entry->part_id;
		}
	}
	pfree(parts);
	return false;
}

static HTAB *
read_base_parts(Relation base, const SiftDerivedLedger *ledger, MemoryContext cx)
{
	HASHCTL		ctl = {.keysize = sizeof(uint64),.entrysize = sizeof(BasePart),.hcxt = cx};
	HTAB	   *wanted = hash_create("sift check packed DV base parts", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);

	for (int i = 0; i < ledger->n; i++)
	{
		const SiftDerivedRecord *r = &ledger->records[i];

		if (packed_dv_root(r))
		{
			BasePart   *match = hash_search(wanted, &r->link.src_gen, HASH_ENTER, NULL);

			match->found = false;
		}
	}
	(void) sift_manifest_any_partition(base, collect_base_parts, wanted);
#ifdef SIFT_TESTING
	sift_test_check_base_walks++;
#endif
	return wanted;
}

static const SiftGranuleDesc *
check_base_dir(Relation index, Relation base, const SiftDerivedLedger *ledger, HTAB *parts, uint64 gen, uint32 ngranules)
{
	const BasePart *match = hash_search(parts, &gen, HASH_FIND, NULL);
	SiftPart   *bpart;

	if (!match->found)
	{
		if (sift_col_meta_read(base).manifest_version <= ledger->header.synced_base_manifest_version)
			SIFT_SEG_CORRUPT(index, gen, "The packed pre-aggregate names a base part that is gone.");
		return NULL;
	}
	bpart = sift_part_open_desc(base, &match->desc, match->part_id);
	if (bpart->hdr.ngranules != ngranules &&
		!(!ledger->header.synced_base_manifest_version && ledger->resume.src_gen == gen &&
		  ledger->resume.granule == ngranules && ngranules < bpart->hdr.ngranules))
		SIFT_SEG_CORRUPT(index, gen, "The packed pre-aggregate granule count differs from its base part.");
#ifdef SIFT_TESTING
	sift_test_check_base_dirs++;
#endif
	return sift_part_granule_dir(base, bpart);
}

static void
check_storage(void *arg)
{
	const DerivedCheckCtx *ctx = arg;
	Relation    index = ctx->index;
	SiftAmKind  kind = sift_derived_kind(index->rd_rel->relam);
	bool        guarded;
	SiftColMetaPageData meta;
	SiftDerivedLedger ledger;
	SiftProjPartSpec proj_layout;
	uint64      rows = 0;
	uint64      bytes = 0;
	uint64      slack = 0;
	SiftDerivedBase dv_base = {0};
	bool        check_dv;
	bool        dv_base_matches = false;
	bool        base_guarded = false;
	HTAB       *base_parts = NULL;
	MemoryContext part_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift check derived part");

	if (kind == SIFT_AM_PROJ)
	{
		SiftDerivedBase base = sift_derived_bind(ctx->heap, index);
		SiftProjColumns cols;
		SiftProjSpec proj_spec;

		if (base.rel == NULL)
			SIFT_CORRUPT(index, "The derived projection has no covering base relation.");
		cols = sift_proj_columns_of_store(base.rel, base.store);
		if (!sift_derived_proj_spec(index, &base, &cols, &proj_spec, false))
		{
			sift_derived_base_close(&base, ctx->heap);
			SIFT_CORRUPT(index, "The derived projection definition does not match its base relation.");
		}
		sift_proj_part_spec(base.store, &proj_spec, &cols, &proj_layout);
		sift_derived_base_close(&base, ctx->heap);
	}
	guarded = sift_horizon_read_guard(index);
	meta = sift_col_meta_read(index);
	sift_derived_ledger_read(index, &meta, &ledger, false);
	check_dv = kind == SIFT_AM_PREAGG && sift_preagg_index_granularity(index) == SIFT_PREAGG_GRANULE;
	if (check_dv)
	{
		dv_base = sift_derived_bind(ctx->heap, index);
		dv_base_matches = dv_base.rel != NULL &&
			dv_base.rel->rd_locator.relNumber == ledger.header.base_relnumber &&
			dv_base.rel->rd_locator.spcOid == ledger.header.base_spc_oid;
		if (dv_base_matches)
			base_guarded = sift_horizon_read_guard(dv_base.rel);
	}
	SiftU64Set	seen_gens;

	sift_u64set_init(&seen_gens, (uint64) Max(ledger.n, 1));
	for (int i = 0; i < ledger.n; i++)
	{
		const SiftDerivedRecord *r = &ledger.records[i];
		SiftPart   *part;
		int         n;
		MemoryContext saved;

		CHECK_FOR_INTERRUPTS();
		if (r->link.derived_gen == 0)
			continue;
		if (!sift_u64set_add(&seen_gens, r->link.derived_gen))
		{
			if (!sift_derived_is_synthetic_gen(r->link.src_gen) && !(r->link.flags & SIFT_DERIVED_RETAINED))
				rows += r->part.nrows;
			continue;
		}
		saved = MemoryContextSwitchTo(part_cx);
		part = sift_part_open_desc(index, &r->part, sift_derived_part_id(index));
		if ((r->part.flags & SIFT_PART_FLAG_SCOPE) != 0)
		{
			SiftScopeMeta scope;

			if (!sift_f2_scope_open_part(index, part, &scope, 0))
				SIFT_CORRUPT(index, "The scope summary of the derived index is damaged.");
			sift_scope_meta_close(&scope);
		}
		else if (r->link.src_gen == SIFT_LOOKUP_ROUTE_SRC_GEN)
		{
			const SiftSecDirEntry *rsec = sift_part_section(part, SEC_LOOKUP_ROUTE);
			const char *rerr;

			if (rsec == NULL)
				SIFT_CORRUPT(index, "A lookup routing directory part has no routing section.");
			rerr = sift_lookup_route_validate(sift_part_view_section(index, part, rsec),
											  sift_part_section_length(index, part, rsec));
			if (rerr != NULL)
				SIFT_CORRUPT(index, "The lookup routing directory is damaged: %s.", rerr);
		}
		else if (kind == SIFT_AM_PREAGG)
		{
			SiftPreaggPart *pa = sift_preagg_part_open(index, part);
			SiftDerivedListPart *lookup = sift_derived_list_open(index, part);

			if (lookup != NULL)
				pa = lookup->preagg;

			if (pa == NULL)
				SIFT_CORRUPT(index, "A derived preaggregate part has no aggregate section.");
			for (int c = 0; c < pa->hdr.ncubes; c++)
				for (uint32 g = 0; g < pa->hdr.ngranules; g++)
				{
					SiftPreaggGran gran;

					sift_preagg_gran_read(index, pa, c, g, &gran);
					pfree(gran.cells);
				}
			if (lookup != NULL)
				sift_derived_list_close(lookup);
			sift_part_dicts_verify(index, part);
			if (check_dv && (packed_dv_root(r) || (r->link.flags & SIFT_DERIVED_BATCH_DV)))
			{
				const bool	batch_dv = (r->link.flags & SIFT_DERIVED_BATCH_DV) != 0;
				const SiftGranuleDesc *dir = NULL;
				uint32 ngranules = part->hdr.ngranules;
				uint64 nrows = part->hdr.nrows;
				uint32 base_ng = ngranules;

				if (!batch_dv)
				{
					for (int j = i + 1; j < ledger.n && ledger.records[j].link.src_gen == r->link.src_gen; j++)
					{
						ngranules += sift_derived_granule_span(&ledger.records[j]);
						nrows += ledger.records[j].part.nrows;
					}
					base_ng = ngranules;
				}
				else if (sift_part_section(part, SEC_DELVEC) != NULL && dv_base_matches)
				{
					const SiftDerivedRecord *first = sift_derived_record(&ledger, r->link.src_gen);

					base_ng = 0;
					for (const SiftDerivedRecord *cur = first; cur != NULL &&
						 cur < ledger.records + ledger.n && cur->link.src_gen == r->link.src_gen; cur++)
						base_ng += sift_derived_granule_span(cur);
				}
				if (sift_part_section(part, SEC_DELVEC) != NULL)
				{
					if (dv_base.rel == NULL)
						SIFT_SEG_CORRUPT(index, part->hdr.part_gen, "The packed pre-aggregate deletion vector has no base index.");
					if (dv_base_matches)
					{
						if (base_parts == NULL)
							base_parts = read_base_parts(dv_base.rel, &ledger, saved);
						dir = check_base_dir(index, dv_base.rel, &ledger, base_parts, r->link.src_gen, base_ng);
						if (batch_dv && dir != NULL)
							dir += sift_derived_payload_base_granule(r);
					}
				}
				(void) sift_preagg_packed_dv(index, r, part, ngranules, nrows, dir);
			}
		}
		else if (kind == SIFT_AM_PROJ)
		{
			SiftPartitionEntry e = {.part_id = sift_derived_part_id(index)};
			uint64      granules = 0;
			uint64      part_rows = 0;

			sift_f2_check_part(index, &proj_layout.spec, &e, &r->part, &granules, &part_rows);
		}
		else if (sift_part_section(part, SEC_SCOPE_COW_CHUNK) == NULL && sift_part_section(part, SEC_SCOPE_COW_EM) == NULL &&
				 sift_part_section(part, SEC_SCOPE_COW_MM) == NULL)
			SIFT_CORRUPT(index, "A derived scope part has no scope summary or chunk.");
		(void) sift_part_blocks(part, &n);
		if (!sift_derived_is_synthetic_gen(r->link.src_gen) && !(r->link.flags & SIFT_DERIVED_RETAINED))
			rows += r->part.nrows;
		bytes += r->part.nbytes;
		if (r->part.nbytes > 0)
			slack += (uint64) (SIFT_PAYLOAD_PAGES(r->part.nbytes) * BLCKSZ - r->part.nbytes);
		MemoryContextSwitchTo(saved);
		MemoryContextReset(part_cx);
	}
	sift_u64set_free(&seen_gens);
	MemoryContextDelete(part_cx);
	if (base_parts != NULL)
		hash_destroy(base_parts);
	if (check_dv)
	{
		sift_horizon_read_unguard(dv_base.rel, base_guarded);
		sift_derived_base_close(&dv_base, ctx->heap);
	}
	if (rows != ledger.header.total_linked_rows || rows != meta.total_rows ||
		bytes != ledger.header.total_derived_bytes || bytes != meta.total_bytes ||
		(ledger.has_diag && slack != ledger.total_slack_bytes))
		SIFT_CORRUPT(index, "The derived link ledger totals do not agree with its parts.");
	sift_horizon_read_unguard(index, guarded);
}

static void
check_fsm(void *arg)
{
	(void) sift_fsm_check(arg);
}

static void
check_blocks(void *arg)
{
	sift_f2_check_blocks(arg);
}

void
sift_derived_check(SiftCheck *ck, Oid indexoid)
{
	SiftErrCtx	err;
	Relation    heap = table_open(IndexGetRelation(indexoid, false), AccessShareLock);
	Relation    index;
	DerivedCheckCtx ctx;

	sift_inspect_maintain_table_acl(heap);
	sift_refuse_partitioned_index(get_rel_relkind(indexoid) == RELKIND_PARTITIONED_INDEX, get_rel_name(indexoid));
	index = index_open(indexoid, AccessShareLock);
	sift_inspect_require_ready(index);
	ctx = (DerivedCheckCtx) {heap, index};
	sift_errctx_push_diagnostic(&err, indexoid);
	if (sift_check_step(ck, SIFT_CHECK_WHOLE, check_fsm, index) &&
		sift_check_step(ck, SIFT_CHECK_WHOLE, check_storage, &ctx))
		(void) sift_check_step(ck, SIFT_CHECK_WHOLE, check_blocks, index);
	sift_errctx_pop(&err);
	index_close(index, AccessShareLock);
	table_close(heap, AccessShareLock);
}

bool
sift_derived_source_current(Relation index, const SiftDerivedBase *base, const SiftDerivedOps *ops, const SiftDerivedLedger *ledger,
			   const SiftDerivedSourcePart *source, const SiftDerivedRecord *old,
			   const SiftDerivedBase *cd_base, const SiftPlanSnapshot *plan, const void *spec)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, derived_source_current_visits, count));
	uint32 covered;
	bool validated = false;
	bool has_cd = source->patched;

	if (old && ledger->validated.count && ledger->header.link_mode == SIFT_DERIVED_GRANULE_LINKS &&
		(ledger->resume.src_gen != 0 || ledger->validated.count <= (uint32) ledger->n))
	{
		const SiftDerivedEpoch key = {.src_gen = source->part.part_gen,.part_id = source->part_id};
		const SiftDerivedEpoch *e = bsearch(&key, ledger->epochs, ledger->validated.count,
										 sizeof(key), sift_derived_epoch_cmp);

		validated = e && e->dv_gen == (BlockNumberIsValid(source->part.dv_blk) ? source->part.dv_gen : 0) &&
			e->ndead == source->part.ndead && e->settled == ((source->part.flags & SIFT_PART_FLAG_DV_SETTLED) != 0);
	}
	if ((!validated && !ops->reuse_part(index, source, old)) ||
		(ops->check_source != NULL && !ops->check_source(index, base, old, ledger->verdict)))
		return false;
	has_cd |= (old->link.flags & SIFT_DERIVED_BATCH_CD) != 0;
	if (ledger->header.link_mode != SIFT_DERIVED_GRANULE_LINKS)
		return !has_cd || ops->kind != SIFT_AM_PREAGG ||
			((old->link.flags & SIFT_DERIVED_SRC_PATCHED) != 0 && source->patched &&
			 cd_base != NULL && cd_base->store != NULL &&
			 cd_base->store->host->host_kind == SIFT_F2_HOST_TABLE &&
			 sift_preagg_index_granularity(index) == SIFT_PREAGG_GLOBAL) ||
			sift_preagg_cd_source_current(index, cd_base, spec, plan, ledger, source);
	covered = sift_derived_granule_span(old);
	for (int i = sift_derived_lower(ledger, old->link.src_gen) + 1; i < ledger->n; i++)
	{
		SiftDerivedRecord item;
		const SiftDerivedRecord *r = sift_derived_get(ledger, i, &item);

		if (r->link.src_gen != old->link.src_gen)
			break;
		if ((!validated && !ops->reuse_part(index, source, r)) ||
			(ops->check_source != NULL && !ops->check_source(index, base, r, ledger->verdict)))
			return false;
		has_cd |= (r->link.flags & SIFT_DERIVED_BATCH_CD) != 0;
		covered += sift_derived_granule_span(r);
	}
	if (covered != source->part.ngranules)
		return false;
	return !has_cd || ops->kind != SIFT_AM_PREAGG ||
		sift_preagg_cd_source_current(index, cd_base, spec, plan, ledger, source);
}

SiftBlockSort *
sift_derived_sources(Relation base, const SiftPlanSnapshot *plan, uint64 att_bloom, uint64 budget)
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

				sift_bsort_put_raw(parts, part->part_gen, &source, sizeof(source));
			}
		}
	sift_bsort_finish(parts);
	return parts;
}

#ifdef SIFT_TESTING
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

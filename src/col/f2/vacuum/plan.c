/*
 * col/f2/vacuum/plan.c - the compaction groups of a partition that VACUUM or a maintenance step runs: settled L0 selection, delta folds and the groups a mode leaves out.
 */
#include "postgres.h"

#include "commands/defrem.h"
#include "commands/vacuum.h"
#include "postmaster/autovacuum.h"
#include "tcop/pquery.h"
#include "utils/rel.h"
#include "utils/timestamp.h"

#include "col/f2/cache.h"
#include "col/f2/compact/compact.h"
#include "col/f2/f2.h"
#include "col/f2/store/store.h"
#include "col/f2/vacuum/int.h"
#include "col/f2/vacuum/run.h"
#include "core/limits.h"
#include "core/maint/maint.h"
#include "core/maint/sched.h"
#include "core/worker.h"
#include "table/f2/col_delta/col_delta.h"

typedef enum IndexDeltaFold
{
	INDEX_DELTA_BATCH,
	INDEX_DELTA_FOLD_AGG,
	INDEX_DELTA_FOLD_ALL
} IndexDeltaFold;

/* IndexVacuumInfo omits FREEZE. */
static IndexDeltaFold
index_delta_fold(SiftCompactMode mode)
{
	if (mode != SIFT_COMPACT_FOREGROUND)
		return INDEX_DELTA_BATCH;
	if (ActivePortal == NULL || ActivePortal->commandTag != CMDTAG_VACUUM)
		return INDEX_DELTA_FOLD_AGG;
	VacuumStmt *vac = castNode(VacuumStmt, linitial_node(PlannedStmt, ActivePortal->stmts)->utilityStmt);

	foreach_node(DefElem, opt, vac->options)
		if (strcmp(opt->defname, "freeze") == 0 && defGetBoolean(opt))
			return INDEX_DELTA_FOLD_ALL;
	return INDEX_DELTA_FOLD_AGG;
}

uint64
sift_f2_vac_plan_budget(uint64 budget)
{
	const uint64 mem_budget = sift_maint_worker_budget_bytes(4, 1);
	const uint64 output_budget = sift_f2_vac_output_budget();

	return Min(Min(mem_budget, budget), output_budget);
}

static bool
pressure_target(Relation rel, const SiftPartitionEntry *e, bool selected)
{
	static RelFileLocator locator;
	static uint64 version, target;

	if (e->l0_count < 2 || !sift_f2_l0_crowded(rel))
		return false;
	if (selected)
		return true;
	if (!RelFileLocatorEquals(locator, rel->rd_locator) || version != sift_col_meta_read(rel).manifest_version)
	{
		SiftManifestRead mr = sift_plan_cache_directory(rel);

		target = sift_compact_pressure_target(mr.entries, mr.n);
		version = mr.version;
		locator = rel->rd_locator;
		pfree(mr.entries);
	}
	return target == e->part_id;
}

static bool
part_l0_settled(Relation rel, const SiftPartDesc *part, FullTransactionId horizon)
{
	SiftPartDesc d = *part;

	if (d.dv_blk == InvalidBlockNumber)
		return true;
	(void) sift_dv_refresh_desc(rel, &d);
	return d.dv_blk == InvalidBlockNumber ||
		(FullTransactionIdIsValid(d.dv_max_xid) ? FullTransactionIdPrecedes(d.dv_max_xid, horizon) : (d.flags & SIFT_PART_FLAG_DV_SETTLED) != 0);
}

/*
 * Pick settled L0 candidates across the whole partition before forming groups.
 * When both settled and unsettled L0 parts exist and enough settled L0 parts are available to form a clean batch,
 * hide the unsettled L0 parts from this plan so the settled subset compacts cleanly without DV remapping.
 */
static bool
select_settled_l0(Relation rel, const SiftPartDesc *parts, int np, FullTransactionId horizon,
				  SiftPartDesc **filtered, int *nfiltered, bool *crowded)
{
	int			n_l0 = 0,
				n_settled = 0,
				out_n = 0;
	bool	   *settled_flags;

	for (int i = 0; i < np; i++)
		n_l0 += parts[i].level == 0;
	if (n_l0 < SIFT_COMPACT_L0_FANOUT)
		return false;
	settled_flags = palloc0(Max(np, 1) * sizeof(bool));
	for (int i = 0; i < np; i++)
		if (parts[i].level == 0 && part_l0_settled(rel, &parts[i], horizon))
		{
			settled_flags[i] = true;
			n_settled++;
		}
	if (n_settled == n_l0 || n_settled < SIFT_COMPACT_L0_FANOUT)
	{
		pfree(settled_flags);
		return false;
	}
	*filtered = palloc(Max(np, 1) * sizeof(SiftPartDesc));
	for (int i = 0; i < np; i++)
		if (parts[i].level != 0 || settled_flags[i])
			(*filtered)[out_n++] = parts[i];
	pfree(settled_flags);
	*nfiltered = out_n;
	*crowded = n_l0 >= (int) sift_limit(compact_l0_max, SIFT_COMPACT_L0_MAX);
	return true;
}

SiftCompactGroup *
sift_f2_vac_plan_partition(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, const SiftPartDesc *parts, int np,
						   FullTransactionId horizon, SiftCompactCut cut, bool keep_dead, SiftCompactMode mode,
						   uint8 compact, uint64 budget, int *ngroups, bool *settle_deltas, bool selected)
{
	uint64	   *folds = palloc(Max(np, 1) * sizeof(uint64));
	IndexDeltaFold fold = index_delta_fold(mode);
	SiftCompactChain chain = {.policy = sift_f2_compact_policy(rel),.fold_gens = folds,.l0_crowded = pressure_target(rel, e, selected),.keep_dead = keep_dead,
		.rewrite_dead = (compact & SIFT_COMPACT_REWRITE_DEAD) != 0,.mode = mode};
	SiftCompactGroup *groups;
	SiftPartDesc *settled_parts = NULL;
	int			nsettled_parts = 0;
	bool		settled_crowded = false;
	bool		orig_crowded = chain.l0_crowded;

	if ((compact & SIFT_COMPACT_SETTLE_L0) != 0)
		chain.policy.l0_threshold = 1;
	*settle_deltas = false;
	if (sift_worker_paced() || AmAutoVacuumWorkerProcess())
	{
		double		dead_share = e->total_rows > 0 ? (double) e->total_dead / e->total_rows : 0;
		TimestampTz built = sift_maint_last_run(RelationGetRelid(rel), SIFT_MK_BUILD);

		chain.defer_l2_tiered = e->total_bytes >= 4 * 1024 * 1024 &&
			(dead_share < 0.10 || e->total_bytes * dead_share < 4 * 1024 * 1024 ||
			 GetCurrentTimestamp() - built < 60 * USECS_PER_SEC);
	}

	if ((e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
	{
		SiftColDeltaAnchor anchor = sift_manifest_read_col_delta(rel, e);

		*settle_deltas = fold != INDEX_DELTA_FOLD_ALL && rel->rd_rel->relkind == RELKIND_INDEX &&
			spec->preagg_decl == NULL && spec->kll == NULL && !sift_f2_fold_due(rel, anchor, e->total_bytes);
		if (!*settle_deltas)
			chain.nfold = sift_col_delta_fold_gens(rel, e, parts, np, horizon, fold != INDEX_DELTA_BATCH || (compact & SIFT_COMPACT_FOLD_DELTA) != 0, folds, 0);
		chain.dirty_time = anchor.flags & (SIFT_CDLA_DIRTY_TIME0 | SIFT_CDLA_DIRTY_TIME1);
	}
	if (select_settled_l0(rel, parts, np, horizon, &settled_parts, &nsettled_parts, &settled_crowded))
	{
		chain.l0_crowded |= settled_crowded;
		chain.rel = rel;
		chain.part_id = e->part_id;
		chain.ranges = sift_compact_ranges_begin(rel, (uint32) e->part_id, spec, settled_parts, nsettled_parts);
		groups = sift_compact_plan_chained_cut(settled_parts, nsettled_parts, budget, &cut, &chain, ngroups);
		sift_compact_ranges_end(chain.ranges);
		pfree(settled_parts);
		if (*ngroups == 0)
		{
			pfree(groups);
			chain.l0_crowded = orig_crowded;
			chain.ranges = sift_compact_ranges_begin(rel, (uint32) e->part_id, spec, parts, np);
			groups = sift_compact_plan_chained_cut(parts, np, budget, &cut, &chain, ngroups);
			sift_compact_ranges_end(chain.ranges);
		}
	}
	else
	{
		chain.rel = rel;
		chain.part_id = e->part_id;
		chain.ranges = sift_compact_ranges_begin(rel, (uint32) e->part_id, spec, parts, np);
		groups = sift_compact_plan_chained_cut(parts, np, budget, &cut, &chain, ngroups);
		sift_compact_ranges_end(chain.ranges);
	}
	if (mode == SIFT_COMPACT_LIGHT && (compact & SIFT_COMPACT_REWRITE_DEAD) == 0 && *ngroups > 0)
	{
		int			keep = 0;

		for (int k = 0; k < *ngroups; k++)
		{
			bool		hopeless = false;

			if (!groups[k].join && groups[k].n == 1)
			{
				for (int j = 0; j < np; j++)
					if (parts[j].part_gen == groups[k].gens[0])
					{
						hopeless = !part_l0_settled(rel, &parts[j], horizon);
						break;
					}
			}
			if (hopeless)
				pfree(groups[k].gens);
			else
				groups[keep++] = groups[k];
		}
		*ngroups = keep;
	}
	pfree(folds);
	return groups;
}

bool
sift_f2_vac_mode_runs_group(SiftCompactMode mode, const SiftPartDesc *parts, int np, const SiftCompactGroup *group)
{
	return mode != SIFT_COMPACT_LIGHT || group->drain_l1 || sift_compact_group_l0(parts, np, group, false, 0);
}

int
sift_f2_vac_planned_groups(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e, FullTransactionId horizon,
			   SiftCompactCut cut, bool keep_dead, SiftCompactMode mode, uint8 compact, bool *settle, int *l2_groups)
{
	int			np,
				ngroups,
				runs = 0;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);
	bool		settle_deltas;
	SiftCompactGroup *groups = sift_f2_vac_plan_partition(rel, spec, e, parts, np, horizon, cut, keep_dead, mode, compact,
																	  sift_f2_vac_plan_budget(UINT64_MAX), &ngroups, &settle_deltas, false);

	for (int k = 0; k < ngroups; k++)
	{
		runs += sift_f2_vac_mode_runs_group(mode, parts, np, &groups[k]);
		pfree(groups[k].gens);
	}
	pfree(groups);
	pfree(parts);
	if (settle != NULL)
		*settle = settle_deltas;
	if (l2_groups != NULL)
		*l2_groups = ngroups - runs;
	return runs;
}

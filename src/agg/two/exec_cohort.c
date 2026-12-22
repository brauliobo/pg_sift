/*
 * agg/two/exec_cohort.c - shared cohort preaggregate execution for two-level aggregates.
 */
#include "postgres.h"

#include "executor/executor.h"
#include "utils/memutils.h"

#include "agg/exec/int.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/star/run.h"
#include "agg/two/exec_int.h"
#include "agg/unnest/cells_two.h"
#include "core/memtrack.h"

bool
sift_two_xdim_keys_match(const SiftAggXDim *xd, const SiftAggXDim *yd, bool require_plain_attr)
{
	if (xd->mode != yd->mode || xd->nkeys != yd->nkeys || xd->null_safe != yd->null_safe)
		return false;
	if (sift_star_keeps_fact(xd->mode))
		return true;
	for (int k = 0; k < xd->nkeys; k++)
	{
		if (require_plain_attr &&
			(xd->kx[k] != 0 || yd->kx[k] != 0 ||
			 xd->fsrc[k] != SAGG_SRC_ATTR || yd->fsrc[k] != SAGG_SRC_ATTR))
			return false;
		if (xd->fsrc[k] != yd->fsrc[k] || xd->fatt[k] != yd->fatt[k] || xd->ftype[k] != yd->ftype[k])
			return false;
	}
	return true;
}

void
sift_two_bind_plan_hash(const TwoState *st, int a, TwoHash *hash, SiftTwoExtPlan *plan)
{
	if (hash == NULL)
		return;
	plan->spine_hash = hash;
	plan->arm_desc = ExecGetResultType((PlanState *) list_nth(st->arms, a));
}

static bool
cohort_star_shareable(const SiftAggState *lead, const SiftAggState *cand)
{
	const SiftAggExt *x = lead->spec->ext,
			   *y = cand->spec->ext;

	if (lead->star == NULL || cand->star == NULL || x == NULL || y == NULL || x->ndims != y->ndims)
		return false;
	if ((lead->spec->route != NULL && lead->spec->route->keys == NULL) ||
		(cand->spec->route != NULL && cand->spec->route->keys == NULL))
	{
		if (lead->spec->route == NULL || cand->spec->route == NULL ||
			lead->spec->route->keys != NULL || cand->spec->route->keys != NULL ||
			lead->spec->route->dim != cand->spec->route->dim)
			return false;
	}
	for (int d = 0; d < x->ndims; d++)
		if (!sift_two_xdim_keys_match(&x->dim[d], &y->dim[d], false))
			return false;
	return true;
}

bool
sift_two_arm_star_open(SiftAggState *ist, const SiftTwoExtPlan *plan)
{
	const SiftAggExt *x = ist->spec->ext;
	int			d = plan->dead_left_dim;

	if (ist->star == NULL)
		return true;
	for (int g = 0; d >= 0 && g < x->ndims; g++)
		if ((x->dim[g].guard_dims >> d) & 1)
			d = -1;
	if (d >= 0 && !OidIsValid(plan->dead_lookup.plan.lookup_relid) &&
		agg_lookup_skip_unsafe(list_nth(ist->css.custom_ps, d), x->dim[d].probed, NULL))
		d = -1;
	if (sift_agg_star_open_deferred(ist->star, ist->nsources, d) != SSO_SCAN)
		return false;
	ist->star_preopened = true;
	if (!sift_agg_star_one_pass(ist->star) ||
		!ist->sources[0].ops->jsonb->two_lookup_distinct_ok(ist->star, plan))
		return false;
	sift_agg_scope_route_bind_star(ist->spec, ist->sources, ist->nsources, ist->star,
								   ist->css.ss.ps.state->es_snapshot, ist->css.ss.ps.state->es_query_cxt);
	return true;
}

void
sift_two_arm_star_close(SiftAggState *ist)
{
	if (ist->star != NULL)
	{
		ist->star_preopened = false;
		sift_agg_star_close(ist->star);
	}
}

void
sift_two_run_preagg_cohorts(TwoState *st, EState *estate, const int *order, int nord, int narms,
							const Bitmapset *eligible, SubqueryScanState **subs, CustomScanState **csss,
							SiftAggState **ists, SiftTwoExtPlan *plans, bool has_pair, int pair_a0, int pair_a1,
							TwoHash *hash, TwoFold **fold_io, Bitmapset **shared_done_io, Bitmapset **shared_bailed_io)
{
	TwoFold    *fold = *fold_io;
	Bitmapset  *shared_done = *shared_done_io;
	Bitmapset  *shared_bailed = *shared_bailed_io;
	int		   *cohort_of = palloc_array(int, narms);
	int		   *cohort_sz = palloc0_array(int, narms);
	const int	ncohorts = sift_two_partition_cohorts(order, nord, narms, eligible, csss, ists,
													  has_pair, pair_a0, pair_a1, cohort_of, cohort_sz);

	for (int c = 0; c < ncohorts; c++)
	{
		int		   *cohort;
		int			ncohort = 0;
		const bool	fold_was_null = fold == NULL;
		bool		any_non_disj_ok = false;
		bool		stars_ok = true;
		bool		cohort_stream_ok = false;
		List	   *cohort_arms = NIL,
				   *cohort_ids = NIL;
		SiftTwoCoverage *cov = NULL;
		int			n_opened = 0;

		if (cohort_sz[c] < (narms > 1 ? 2 : 1))
			continue;
		cohort = palloc_array(int, cohort_sz[c]);
		for (int oi = 0; oi < nord; oi++)
			if (cohort_of[order[oi]] == c)
				cohort[ncohort++] = order[oi];
		/* Let the per-arm path try stored scope summary before lone-arm preagg fallback. */
		if (ncohort == 1 && ists[cohort[0]]->spec->route != NULL &&
			ists[cohort[0]]->sources[0].ops->jsonb->two_scope_level != NULL)
			continue;
		{
			SiftAggScanSrc *src0 = &ists[cohort[0]]->sources[0];
			SiftTwoSharedArm *sarms = palloc0_array(SiftTwoSharedArm, ncohort);
			TwoFold   **afolds = palloc0_array(TwoFold *, ncohort);
			MemoryContext *icxs = palloc0_array(MemoryContext, ncohort);
			uint64	   *grans0 = palloc0_array(uint64, ncohort);
			ScanKey		keys = src0->keys;
			int			nkeys = src0->nkeys;
			volatile bool ok_multi = false;
			bool		share_star = ists[cohort[0]]->star != NULL;

			for (int i = 1; i < ncohort && share_star; i++)
				share_star = cohort_star_shareable(ists[cohort[0]], ists[cohort[i]]);
			if (share_star)
			{
				n_opened = 1;
				stars_ok = sift_two_arm_star_open(ists[cohort[0]], &plans[cohort[0]]);
				for (int i = 1; i < ncohort && stars_ok; i++)
				{
					const int	a = cohort[i];

					if (!ists[a]->sources[0].ops->jsonb->two_lookup_distinct_ok(ists[cohort[0]]->star, &plans[a]))
						stars_ok = false;
				}
			}
			else
			{
				for (int i = 0; i < ncohort; i++)
				{
					const int	a = cohort[i];

					n_opened = i + 1;
					if (!sift_two_arm_star_open(ists[a], &plans[a]) ||
						(i > 0 && !sift_agg_scope_routers_equal(&ists[cohort[0]]->sources[0], &ists[a]->sources[0])))
					{
						stars_ok = false;
						break;
					}
				}
			}
			if (!stars_ok)
			{
				if (st->fallback_reason == NULL)
					st->fallback_reason = "cohort star open or scope router mismatch";
				for (int i = n_opened - 1; i >= 0; i--)
				{
					const int	a = cohort[i];

					sift_agg_scope_route_clear_star(ists[a]->spec, ists[a]->sources, ists[a]->nsources);
					if (!ists[a]->star_preopened)
						sift_two_arm_star_close(ists[a]);
					shared_bailed = bms_add_member(shared_bailed, a);
				}
				continue;
			}
			if (fold_was_null)
			{
				bool		can = true;

				for (int i = 0; i < ncohort && can; i++)
				{
					const int	a = cohort[i];
					PlanState  *arm = (PlanState *) list_nth(st->arms, a);
					const int	id_att = sift_two_arm_id_attno(st, a);

					if (id_att <= 0 || sift_two_fold_arm_projection_raises(arm))
						can = false;
					else if (cohort_arms != NIL && !sift_two_stream_can_add(cohort_arms, cohort_ids, arm, id_att, st->gcx))
						can = false;
					else
					{
						cohort_arms = lappend(cohort_arms, arm);
						cohort_ids = lappend_int(cohort_ids, id_att);
					}
				}
				if (can && list_length(cohort_arms) == ncohort)
				{
					cohort_stream_ok = true;
					cov = MemoryContextAllocZero(st->gcx, sizeof(*cov));
					cov->cx = st->gcx;
					cov->date_leaf = -1;
				}
				else
				{
					list_free(cohort_arms);
					list_free(cohort_ids);
					cohort_arms = cohort_ids = NIL;
				}
			}
			for (int i = 0; i < ncohort; i++)
			{
				const int	a = cohort[i];
				const bool	disj = !cohort_stream_ok && bms_is_member(a, st->disjoint_arms);
				SiftAggSpec *ospec = disj ? sift_two_fold_outer_spec(st->spec, &plans[a],
																	 st->ndims == 1 && st->dim_kind[0] == TWO_DIM_SPINE_LEFT, st->gcx)
					: st->spec;

				sift_two_bind_plan_hash(st, a, hash, &plans[a]);
				if (disj)
					afolds[i] = sift_two_fold_new(ospec, st->inputs, st->fold_cx, st->gcx,
												  st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
				else
				{
					if (fold == NULL)
						fold = sift_two_open_fold(st);
					if (cohort_stream_ok && plans[a].base.rewrite_dist_id != 0)
						sift_two_fold_add_dist_pieces(fold, plans[a].base.rewrite_dist_id);
					else if (has_pair && (a == pair_a0 || a == pair_a1))
						sift_two_fold_add_dist_pieces(fold, plans[pair_a0].base.rewrite_dist_id | plans[pair_a1].base.rewrite_dist_id);
					afolds[i] = fold;
				}
				icxs[i] = sift_mem_allocset_create(st->gcx, "sift agg two shared inner");
				grans0[i] = ists[a]->stats.grans_preagg;
				sarms[i] = (SiftTwoSharedArm) {
					.outer_spec = ospec,
					.outer_group = sift_two_fold_group(afolds[i]),
					.plan = &plans[a].base,
					.inner_spec = ists[a]->sources[0].spec,
					.inner_group = sift_agg_group_new(ists[a]->sources[0].spec, icxs[i],
													  csss[a]->ss.ss_ScanTupleSlot->tts_tupleDescriptor),
					.stats = &ists[a]->stats,
					.star = share_star ? ists[cohort[0]]->star : ists[a]->star,
					.cov = cov,
					.allow_bail = fold_was_null,
					.allow_partial = cohort_stream_ok
				};
			}
			{
				bool		any_stored = false;

				for (int i = 0; i < ncohort; i++)
					any_stored |= bms_is_member(cohort[i], st->stored_arms);
				if (!any_stored)
				{
					ok_multi = false;
					if (st->fallback_reason == NULL)
						st->fallback_reason = "no stored preaggregate arm in cohort";
					for (int i = 0; i < ncohort; i++)
						sarms[i].bailed = true;
					for (int i = n_opened - 1; i >= 0; i--)
						sift_two_arm_star_close(ists[cohort[i]]);
				}
				else
				{
					if (ists[cohort[0]]->star != NULL && src0->index != NULL)
						keys = sift_agg_star_scan_keys(ists[cohort[0]]->star, src0->index, src0->keys, 0, src0->ops->zone->in_keys_max, &nkeys);
					PG_TRY();
					{
						ok_multi = src0->ops->jsonb->unnest_two_level_multi(sarms, ncohort, src0->heap, src0->index,
																			keys, nkeys, estate->es_snapshot, src0->router);
					}
					PG_FINALLY();
					{
						for (int i = n_opened - 1; i >= 0; i--)
							sift_two_arm_star_close(ists[cohort[i]]);
					}
					PG_END_TRY();
					if (!ok_multi && ncohort > 1 && st->fallback_reason == NULL)
						st->fallback_reason = "cohort multi-arm execution returned false";
				}
			}
			bool		any_needs_stream = false;

			if (ok_multi && cohort_stream_ok)
				for (int i = 0; i < ncohort; i++)
					if (sarms[i].handled && sarms[i].needs_stream)
						any_needs_stream = true;
			if (any_needs_stream)
			{
				uint64		added_grans = 0;
				int			added_stored_arms = 0;
				List	   *stream_arms = NIL;
				List	   *stream_ids = NIL;
				int			stream_pos[32];
				int			nstream = 0;
				TwoFold    *sf;

				for (int i = 0; i < ncohort; i++)
				{
					const int	a = cohort[i];

					if (i < 32)
						stream_pos[i] = -1;
					if (sarms[i].handled)
					{
						if (sarms[i].used_fallback && st->fallback_reason == NULL)
							st->fallback_reason = "cohort arm used fallback";
						added_grans += ists[a]->stats.grans_preagg - grans0[i];
						added_stored_arms += ists[a]->stats.derived_preagg_used;
						if (sarms[i].needs_stream)
						{
							if (i < 32)
								stream_pos[i] = nstream++;
							stream_arms = lappend(stream_arms, list_nth(cohort_arms, i));
							stream_ids = lappend_int(stream_ids, list_nth_int(cohort_ids, i));
						}
						else
						{
							if (sarms[i].has_l0_overlay)
								sift_two_drain_inner_group(st, subs[a], csss[a], sarms[i].inner_group, hash, afolds[i]);
							sift_agg_fuse_detach(&ists[a]->arm);
						}
					}
					sift_two_note_inner_group(st, sarms[i].inner_group);
					sift_agg_group_free(sarms[i].inner_group);
					MemoryContextDelete(icxs[i]);
				}
				if (cov != NULL && nstream > 0 && nstream <= 32)
				{
					const uint32 all_mask = nstream == 32 ? UINT32_MAX : (UINT32_C(1) << nstream) - 1;

					cov->all_arms_mask = all_mask;
					cov->partial_arms = false;
					for (int k = 0; k < cov->nentries; k++)
					{
						const uint32 old_mask = cov->entries[k].arm_mask;
						uint32		new_mask = 0;

						for (int i = 0; i < ncohort && i < 32; i++)
							if (stream_pos[i] >= 0 && ((old_mask >> i) & 1) != 0)
								new_mask |= UINT32_C(1) << stream_pos[i];
						cov->entries[k].arm_mask = new_mask;
						if (new_mask != 0 && new_mask != all_mask)
							cov->partial_arms = true;
					}
				}
				sf = sift_two_stream_cov(st->spec, st->inputs, stream_arms, stream_ids,
										 hash ? linitial(st->dims) : NIL, NULL,
										 st->fold_cx, st->hash_cx, st->gcx,
										 st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor,
										 hash, fold, cov, &st->streamed);
				if (sf != NULL)
				{
					fold = sf;
					st->preagg_grans += added_grans;
					st->stored_preagg_arms += added_stored_arms;
					for (int i = 0; i < ncohort; i++)
					{
						if (sarms[i].handled)
							shared_done = bms_add_member(shared_done, cohort[i]);
						else if (sarms[i].bailed)
							shared_bailed = bms_add_member(shared_bailed, cohort[i]);
					}
				}
				else
				{
					if (st->fallback_reason == NULL)
						st->fallback_reason = "cohort coverage stream failed";
					fold = sift_two_drop_fold(st);
					for (int i = 0; i < ncohort; i++)
						shared_bailed = bms_add_member(shared_bailed, cohort[i]);
				}
				list_free(stream_arms);
				list_free(stream_ids);
			}
			else
			{
				bool		all_handled_disj = true;
				bool		any_bailed = false;
				int			n_handled = 0;

				for (int i = 0; i < ncohort; i++)
				{
					const int	a = cohort[i];
					const bool	disj = !cohort_stream_ok && bms_is_member(a, st->disjoint_arms);

					if (ok_multi && sarms[i].handled)
					{
						if (sarms[i].used_fallback || sarms[i].has_l0_overlay)
						{
							if (sarms[i].used_fallback && st->fallback_reason == NULL)
								st->fallback_reason = "cohort arm used fallback";
							sift_two_drain_inner_group(st, subs[a], csss[a], sarms[i].inner_group, hash, afolds[i]);
						}
						sift_agg_fuse_detach(&ists[a]->arm);
						st->preagg_grans += ists[a]->stats.grans_preagg - grans0[i];
						st->stored_preagg_arms += ists[a]->stats.derived_preagg_used;
						n_handled++;
						all_handled_disj &= bms_is_member(a, st->disjoint_arms);
						if (disj)
							sift_two_commit_arm_fold(st, afolds[i]);
						else
							any_non_disj_ok = true;
						shared_done = bms_add_member(shared_done, a);
					}
					else
					{
						if (sarms[i].bailed)
						{
							any_bailed = true;
							if (st->fallback_reason == NULL)
								st->fallback_reason = "cohort arm bailed in shared run";
							shared_bailed = bms_add_member(shared_bailed, a);
						}
						if (disj)
							sift_agg_group_free(sift_two_fold_group(afolds[i]));
					}
					sift_two_note_inner_group(st, sarms[i].inner_group);
					sift_agg_group_free(sarms[i].inner_group);
					MemoryContextDelete(icxs[i]);
				}
				if (fold_was_null && fold != NULL && !any_non_disj_ok)
					fold = sift_two_drop_fold(st);
				else if (fold_was_null && fold != NULL && any_non_disj_ok && n_handled > 0 && all_handled_disj && any_bailed)
				{
					sift_two_commit_arm_fold(st, fold);
					st->group = NULL;
					fold = NULL;
				}
			}
			list_free(cohort_arms);
			list_free(cohort_ids);
		}
	}
	*fold_io = fold;
	*shared_done_io = shared_done;
	*shared_bailed_io = shared_bailed;
}

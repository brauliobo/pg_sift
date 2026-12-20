/*
 * col/f2/cube/kept.c - the kept tables of the plans of a refresh: each plan writes the totals of its key that stay (cube, months, days) to a pool
 * charged to the refresh budget, which spills past it, and the key loop reads back one key's tables at a time.
 */
#include "postgres.h"

#include "core/bounds.h"
#include "core/memtrack.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/kept.h"
#include "col/f2/cube/part_contrib.h"

#define KEPT_TIME	1
#define KEPT_EXCL	2

uint64
sift_refresh_pool_inline(const SiftScopeBuildSpec *spec)
{
	return spec->pool_limit != 0 ? spec->pool_limit : sift_scope_inline_pool_cap((uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1));
}

void
sift_refresh_kept_init(SiftRefreshJob *job, const SiftScopeBuildSpec *spec)
{
	sift_scpool_init(&job->kept, CurrentMemoryContext, sift_refresh_pool_inline(spec));
	sift_scpool_attach_budget(&job->kept, spec->pool_budget);
}

void
sift_plan_free_kept(SiftKeyPlan *p)
{
	if (p->kept_cube != NULL) { sift_scube_free(p->kept_cube); pfree(p->kept_cube); }
	if (p->kept_months != NULL) { sift_smonth_free(p->kept_months); pfree(p->kept_months); }
	if (p->kept_days != NULL) { sift_sday_free(p->kept_days); pfree(p->kept_days); }
	if (p->kept_excl != NULL)
	{
		sift_scube_free(&p->kept_excl->all); sift_smonth_free(&p->kept_excl->months); sift_sday_free(&p->kept_excl->days);
		pfree(p->kept_excl);
	}
	p->kept_cube = NULL; p->kept_months = NULL; p->kept_days = NULL; p->kept_excl = NULL;
}

/* The kept tables of p go to the kept pool of the job: a plan holds them for the key loop, which reads them back for that key alone */
void
sift_refresh_kept_spool(SiftRefreshJob *job, SiftKeyPlan *p)
{
	const uint8 flags = (p->kept_months != NULL ? KEPT_TIME : 0) | (p->kept_excl != NULL ? KEPT_EXCL : 0);
	SiftScopeMonthTable no_months;
	SiftScopeDayTable no_days;
	StringInfoData buf;

	if (p->kept_cube == NULL)
		return;
	SIFT_INVARIANT((p->kept_months != NULL) == (p->kept_days != NULL), "scope refresh: kept months without days");
	sift_smonth_init(&no_months);
	sift_sday_init(&no_days);
	initStringInfo(&buf);
	appendBinaryStringInfo(&buf, &flags, sizeof(flags));
	sift_key_tables_put(&buf, p->kept_cube, p->kept_months != NULL ? p->kept_months : &no_months, p->kept_days != NULL ? p->kept_days : &no_days);
	if (p->kept_excl != NULL)
		sift_key_tables_put(&buf, &p->kept_excl->all, &p->kept_excl->months, &p->kept_excl->days);
	p->kept_off = job->kept.len;
	p->kept_len = (uint32) buf.len;
	sift_scpool_append(&job->kept, buf.data, buf.len);
	pfree(buf.data);
	sift_plan_free_kept(p);
}

/* The kept tables of the plan p (a copy the key loop owns) read back from the kept pool, in the current context */
void
sift_refresh_kept_load(const SiftRefreshJob *job, SiftKeyPlan *p)
{
	const SiftScopeShape shape = job->spec.shape;
	SiftScopeMonthTable no_months;
	SiftScopeDayTable no_days;
	char	   *buf;
	const char *at;
	uint8		flags;

	if (p->kept_len == 0)
		return;
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, refresh_kept_load_visits, count));
	buf = palloc(p->kept_len);
	sift_scpool_read((void *) &job->kept, p->kept_off, p->kept_len, buf);
	flags = (uint8) buf[0];
	p->kept_cube = palloc(sizeof(*p->kept_cube));
	sift_scube_init(p->kept_cube, shape);
	if (flags & KEPT_TIME)
	{
		p->kept_months = palloc(sizeof(*p->kept_months));
		p->kept_days = palloc(sizeof(*p->kept_days));
	}
	sift_smonth_init(p->kept_months != NULL ? p->kept_months : &no_months);
	sift_sday_init(p->kept_days != NULL ? p->kept_days : &no_days);
	at = sift_key_tables_fold(buf + 1, buf + p->kept_len, shape, p->kept_cube,
							  p->kept_months != NULL ? p->kept_months : &no_months, p->kept_days != NULL ? p->kept_days : &no_days);
	if (flags & KEPT_EXCL)
	{
		p->kept_excl = palloc0(sizeof(*p->kept_excl));
		sift_scube_init(&p->kept_excl->all, shape);
		sift_smonth_init(&p->kept_excl->months);
		sift_sday_init(&p->kept_excl->days);
		at = sift_key_tables_fold(at, buf + p->kept_len, shape, &p->kept_excl->all, &p->kept_excl->months, &p->kept_excl->days);
	}
	SIFT_INVARIANT(at == buf + p->kept_len, "scope refresh: a damaged kept record");
	pfree(buf);
}

void
sift_refresh_free_plans(SiftRefreshJob *job)
{
	for (uint32 i = 0; job->plans != NULL && i < job->nplans; i++)
	{
		SiftKeyPlan *p = &job->plans[i];
		void *const ptrs[] = {
			p->dirty_refs, p->dirty_node, p->drop, p->dead_slices, p->mask, p->rebuilt_parts
		};

		sift_plan_free_kept(p);
		if (p->patched_nodes != NULL)
		{
			for (uint32 j = 0; p->old != NULL && j < p->old->l1_count; j++)
				if (p->patched_nodes[j].block != NULL)
					pfree((void *) p->patched_nodes[j].block);
			pfree(p->patched_nodes);
		}
		for (size_t j = 0; j < sizeof(ptrs) / sizeof(ptrs[0]); j++)
			if (ptrs[j] != NULL)
				pfree(ptrs[j]);
		sift_scope_free_taken(p);
		if (p->patched_pcontrib != NULL)
		{
			for (uint32 j = 0; j < p->npatched_pcontrib; j++)
				if (p->patched_pcontrib[j].bytes != NULL)
					pfree(p->patched_pcontrib[j].bytes);
			pfree(p->patched_pcontrib);
		}
	}
	if (job->plans != NULL) pfree(job->plans);
	sift_scpool_close(&job->kept);
}

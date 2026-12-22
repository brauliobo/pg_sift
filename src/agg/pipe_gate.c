/*
 * agg/pipe_gate.c - gated runs and pre-aggregate cell dispatch for SiftAggPipe.
 */
#include "postgres.h"

#include "agg/group/int.h"
#include "agg/pipe.h"

bool
sift_agg_gate_reads(const SiftAggPipeGate *g)
{
	bool		reads = g->raise_groups || g->raise_jexpr != NULL || g->filter_col != NULL || g->exists_err != NULL;

	for (int i = 0; i <= SIFT_STAR_MAX_DIMS; i++)
		reads |= g->first[i] != 0;
	for (int d = 0; d < SIFT_STAR_MAX_DIMS; d++)
		reads |= g->key_col[d] != 0;
	return reads;
}

void
sift_agg_pipe_gated(SiftAggPipe *p, const SiftAggPipeGate *g, void (*run) (void *), void *arg)
{
	const SiftAggPipeGate *volatile outer = p->gate;

	p->gate = g;
	PG_TRY();
	{
		run(arg);
	}
	PG_FINALLY();
	{
		p->gate = outer;
	}
	PG_END_TRY();
}

typedef struct PipeRun
{
	SiftAggPipe *p;
	SiftVec    *const *fact;
	SiftBatchSel *bs;
} PipeRun;

static void
pipe_run(void *arg)
{
	const PipeRun *r = arg;

	sift_agg_pipe_run(r->p, r->fact, r->bs);
}

void
sift_agg_pipe_run_gated(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs, const SiftAggPipeGate *g)
{
	PipeRun		r = {p, fact, bs};

	sift_agg_pipe_gated(p, g, pipe_run, &r);
}

void
sift_agg_pipe_run_matched(SiftAggPipe *p, SiftVec *const *fact, SiftBatchSel *bs, uint32 pre_mask, const uint32 *const *pre_match)
{
	p->pre_mask = pre_mask;
	memcpy(p->pre_match, pre_match, p->ndims * sizeof(*pre_match));
	sift_agg_pipe_run(p, fact, bs);
	p->pre_mask = 0;
}

void
sift_agg_pipe_cells(SiftAggPipe *p, SiftVec *const *fact, const SiftBatchSel *bs, const AggAcc *acc)
{
	const SiftAggSpec *spec = p->spec;

	SIFT_INVARIANT(p->njoined == 0 && p->sink == NULL && p->rows == NULL, "the cells of relation %u reached a pipe whose rows go elsewhere than to its groups", spec->relid);
	for (int i = 0; i < spec->nkeys; i++)
		p->keyvec[i] = fact[p->key_slot[i]];
	for (int j = 0; j < sift_agg_spec_nvec(spec); j++)
		p->argvec[j] = p->arg_slot[j] < 0 ? NULL : fact[p->arg_slot[j]];
	sift_agg_group_update_cells(p->group, bs, p->keyvec, p->argvec, acc);
}

void
sift_agg_pipe_dist_cells(SiftAggPipe *p, int agg, SiftVec *const *fact, const SiftBatchSel *bs, SiftVec *dist_arg)
{
	const SiftAggSpec *spec = p->spec;

	SIFT_INVARIANT(p->njoined == 0 && p->sink == NULL && p->rows == NULL, "the distinct cells of relation %u reached a pipe whose rows go elsewhere than to its groups", spec->relid);
	for (int i = 0; i < spec->nkeys; i++)
		p->keyvec[i] = fact[p->key_slot[i]];
	for (int j = 0; j < sift_agg_spec_nvec(spec); j++)
		p->argvec[j] = p->arg_slot[j] < 0 ? NULL : fact[p->arg_slot[j]];
	p->argvec[agg] = dist_arg;
	sift_agg_group_update_dist_cells(p->group, agg, bs, p->keyvec, p->argvec, true);
}

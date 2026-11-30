/*
 * agg/sweep_dist.c - the count(DISTINCT x) of an integer column read in the order of the zones of x (agg/sweep.h). A band holds the values of x below the zone of the next unit, so the distinct
 * values of a band are in no other: its count of each group is a piece of the group's count, and the band's groups fold into the groups of the node (sift_agg_group_absorb) as soon as it is final.
 * The distinct sets then hold the values of the bands in play, not every value of the table. Every other aggregate is one whose states add in any order (counts, integer sums and averages,
 * minimum and maximum), over keys that are integers. When the groups of the node outgrow hash memory, which the sweep does not spill, it is given up and the scan starts over in its plain order;
 * groups the planner expects past hash memory never start it (5,000 groups under work_mem = 64kB held the band of a superblock past the bound of scripts/run/par-sorts-gate.py, then gave it up).
 */
#include "postgres.h"

#include "miscadmin.h"

#include "agg/datum.h"
#include "agg/sweep.h"
#include "core/explain.h"

/* the bytes a value takes in a distinct set: the sweep pays when the values of the scan would not fit the share of hash memory the distinct sets have */
#define SWEEP_PAIR_BYTES	32

static bool
int_class(Oid typid)
{
	const SiftAggClass c = sift_agg_class(typid);

	return c == SAGG_C_I32 || c == SAGG_C_I64;
}

/* The state of the aggregate adds in any order */
static bool
order_exact(const SiftAggCall *a)
{
	switch (a->kind)
	{
		case SAGG_COUNT_STAR:
		case SAGG_COUNT:
			return true;
		case SAGG_SUM:
		case SAGG_AVG:
		case SAGG_MIN:
		case SAGG_MAX:
			return int_class(a->arg.typid) && a->arg.derive == 0;
		default:
			return false;
	}
}

/* The one COUNT(DISTINCT) of an integer column of the statement, whose other aggregates add in any order over integer keys of one set; -1 for none */
static int
dist_agg(const SiftAggSpec *spec)
{
	int			found = -1;

	if (spec->nsets > 0 || spec->ext != NULL || spec->nparts > 0 || spec->topk > 0 || spec->rows || OidIsValid(spec->text_indexoid) || spec->par_strategy != 0)
		return -1;
	for (int i = 0; i < spec->nkeys; i++)
		if (!int_class(spec->key[i].typid) || sift_agg_key_generic(spec, &spec->key[i]))
			return -1;
	for (int j = 0; j < spec->naggs; j++)
		if (spec->agg[j].kind == SAGG_COUNT_DISTINCT && spec->agg[j].nxcols == 0 && found < 0)
			found = j;
		else if (!order_exact(&spec->agg[j]))
			return -1;
	return found;
}

/* The bands of the sweep into g: false when its groups had to spill */
static bool
sweep_into(SiftAggGroup *g, SiftAggSweep *w)
{
	SiftAggGroup *band;

	while ((band = sift_agg_sweep_next(w)) != NULL)
	{
		const bool	kept = sift_agg_group_absorb(g, band);

		sift_agg_sweep_done(w, band);
		if (!kept)
			return false;
	}
	return true;
}

bool
sift_agg_dist_sweep(SiftAggGroup **g, MemoryContext gcx, const SiftAggSpec *spec, const SiftAggScanSrc *src, int nsources, Snapshot snap, SiftAggScanStats *stats, TupleDesc desc)
{
	const int	j = nsources == 1 && src->index != NULL ? dist_agg(spec) : -1;
	SiftAggSweepLead lead;
	SiftAggSweep *w;
	bool		done;

	if (j < 0 || (double) spec->groups_est * SWEEP_GROUP_BYTES > (double) get_hash_memory_limit() || !sift_agg_sweep_lead_col(spec, &spec->agg[j].arg, -1, &lead))
		return false;
	lead.agg = j;
	if ((w = sift_agg_sweep_begin(spec, src, snap, stats, desc, &lead)) == NULL)
		return false;
	if (sift_agg_sweep_rows(w) * SWEEP_PAIR_BYTES <= (double) get_hash_memory_limit() / 2)
	{
		sift_agg_sweep_end(w);
		return false;
	}
	done = sweep_into(*g, w);
	stats->dist_stream_units = sift_agg_sweep_units(w);
	sift_agg_sweep_end(w);
	if (done)
		return true;
	stats->dist_stream_given_up = true;
	sift_agg_group_free(*g);
	*g = sift_agg_group_new(spec, gcx, desc);
	return false;
}

void
sift_agg_explain_dist_sweep(const SiftAggScanStats *stats, ExplainState *es)
{
	SiftExplainLine ln;

	if (stats->dist_stream_units == 0 || !es->analyze)
		return;
	sift_explain_begin(&ln, es, "Ordered Distinct");
	sift_explain_int(&ln, "Superblocks Read In Key Order", NULL, "distinct stream superblocks", stats->dist_stream_units, SIFT_XI_KEEP);
	sift_explain_end(&ln);
	if (stats->dist_stream_given_up)
		ExplainPropertyBool("Ordered Distinct Abandoned", true, es);
}

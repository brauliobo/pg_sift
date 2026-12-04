/*
 * col/f1/store_ops_par.c - SiftStoreParOps of Format 1: the superblocks of a sift_col index, or of a sift_table, are the granules of a parallel scan. The leader lists them once as one unit (plan) and gives the directory
 * view its own source read in the words after the units (SiftParPlan.staged_dead, which the engine carries to every participant without looking at it), so that every participant numbers the
 * superblocks as the leader does however the index is maintained meanwhile; a participant reads the runs of superblocks the morsels give it through one source of col/f1/store_ops.c, opened by its first morsel, which
 * vets each row against the tombstones and its snapshot and reads the write buffers as units, and hands the batches to the emit of the engine.
 */
#include "postgres.h"

#include "access/genam.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "agg/engine.h"
#include "col/am.h"
#include "col/source_fold.h"
#include "col/f1/reader.h"
#include "col/f1/store_ops.h"
#include "core/memtrack.h"
#include "core/store/ops.h"

typedef struct F1ParScan
{
	const struct SiftAggSpec *spec;
	Relation	heap;
	Relation	index;			/* NULL: heap is a sift_table, which quals decide on */
	ScanKey		keys;
	int			nkeys;
	const struct SiftStoreQuals *quals;
	Snapshot	snap;
	struct SiftAggScanStats *stats;
	struct SiftAggStarRun *star;	/* the lookup tables of the joins (NULL: none): no unit is answered from its pre-aggregates */
	void		(*emit) (void *arg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec);
	void	   *emit_arg;
	MemoryContext cx;
	const void *view;
	SiftSrcFold *fold;
	SiftAggSource *src;			/* opened by the first morsel, begun again over the range of each next one */
	SiftF1Scan	key_scan;		/* the JSON type and key tests of the scan keys, which every morsel applies as the serial scan does */
	SiftF1UnitSink *cube;		/* answers the units of the morsels from their pre-aggregates into the participant's group (NULL: every unit is read) */
} F1ParScan;

static struct SiftAggScan *
par_begin(const struct SiftAggSpec *spec, Relation heap, Relation index, ScanKey keys, int nkeys, const struct SiftStoreQuals *quals, Snapshot snap, struct SiftAggScanStats *stats,
		  struct SiftAggStarRun *star, struct SiftAggRows *rows, void (*emit) (void *arg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec), void *emit_arg)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 parallel scan");
	F1ParScan  *s = MemoryContextAllocZero(cx, sizeof(F1ParScan));

	SIFT_INVARIANT((index == NULL) == (quals != NULL), "a parallel scan of Format 1 reads a sift_col index by its scan keys or a sift_table by its quals");
	*s = (F1ParScan) {.spec = spec,.heap = heap,.index = index,.keys = keys,.nkeys = nkeys,.quals = quals,.snap = snap,.stats = stats,.star = star,.emit = emit,.emit_arg = emit_arg,.cx = cx,
	.key_scan = index != NULL ? sift_f1_key_scan(index, keys, nkeys, spec->vqual) : (SiftF1Scan) {0}};
	if (index != NULL)
		sift_f1_star_prunes(index, star, &s->key_scan);
	return (struct SiftAggScan *) s;
}

void
sift_f1_par_plan(Relation heap, Relation index, Snapshot snap, MemoryContext cx, SiftParPlan *out)
{
	const SiftF1ReaderOps *rd = sift_f1_reader_of(index == NULL);
	void	   *src = rd->open(heap, index, snap, cx, NULL);
	const uint32 nsb = rd->nsb(src);
	const Size	bytes = rd->view_size(src);
	SiftParPartHdr *ref = palloc(sizeof(*ref));

	*ref = (SiftParPartHdr) {.ngranules = nsb};
	*out = (SiftParPlan) {.refs = ref,.ref_bytes = sizeof(*ref),.nrefs = nsb != 0};
	if (nsb == 0)
	{
		rd->close(src);
		return;
	}
	out->nstaged = (uint32) ((bytes + sizeof(uint64) - 1) / sizeof(uint64));
	out->staged_dead = palloc0(Max(out->nstaged, 1) * sizeof(uint64));
	if (bytes > 0)
		rd->view_export(src, out->staged_dead);
	rd->close(src);
}

static void
par_plan(struct SiftAggScan *scan, const struct SiftScopeRouter *router, SiftParPlan *out)
{
	F1ParScan  *s = (F1ParScan *) scan;

	sift_f1_par_plan(s->heap, s->index, s->snap, s->cx, out);
}

static void
par_morsel_begin(struct SiftAggScan *scan, const uint64 *view, uint32 nview)
{
	F1ParScan  *s = (F1ParScan *) scan;
	const bool	is_table = s->index == NULL;
	SiftSrcFoldArgs a = {.spec = s->spec,.stats = s->stats,.star = s->star,.emit = s->emit,.emit_arg = s->emit_arg,.host = is_table ? s->heap : s->index,.is_table = is_table,
		.quals = is_table ? s->quals->clauses : sift_srcfold_scankey_quals(s->index, s->keys, s->nkeys),.estate = is_table ? s->quals->estate : NULL};

	const SiftF1Scan ks = sift_f1_spec_scan(&s->key_scan, s->spec);

	s->view = nview > 0 ? view : NULL;
	s->fold = sift_srcfold_new(&a, sift_mem_allocset_create(s->cx, "sift f1 parallel fold"));
	s->cube = s->star != NULL ? NULL : sift_f1_cube_begin(&(SiftSrcFoldArgs) {.spec = a.spec,.stats = a.stats,.host = a.host,.is_table = is_table,.quals = a.quals,.estate = a.estate}, &ks, s->cx);
}

typedef struct F1Morsel
{
	const F1ParScan *s;
	SiftF1Range range;
	const SiftF1UnitSink *cube;	/* NULL: the morsel has no group, every row goes to the emit of the scan */
} F1Morsel;

static SiftAggSource *
open_morsel(void *arg, const SiftAggInput *in, const SiftAggVexpr *quals, const struct SiftAggBq *texts)
{
	const F1Morsel *m = arg;
	SiftF1Scan	scan = m->s->key_scan;

	scan.range = &m->range;
	scan.texts = texts;
	scan.cube = m->cube;
	scan = sift_f1_spec_scan(&scan, m->s->spec);

	return sift_f1_source_open(m->s->cx, m->s->snap, in, quals, &scan);
}

static void
par_morsel(struct SiftAggScan *scan, struct SiftAggGroup *into, const SiftParPartHdr *ref, uint32 first, uint32 n)
{
	F1ParScan  *s = (F1ParScan *) scan;
	F1Morsel	m = {.s = s,.range = {.view = s->view,.sb_lo = first,.sb_hi = first + n},.cube = into != NULL ? s->cube : NULL};

	if (sift_srcfold_joins_none(s->fold))
		return;
	if (m.cube != NULL)
		sift_f1_cube_set_group(s->cube, into);
	sift_srcfold_set_into(s->fold, into);
	if (s->src == NULL)
		s->src = sift_srcfold_open(s->fold, open_morsel, &m);
	else
		sift_f1_source_range(s->src, &m.range, m.cube);
	sift_srcfold_drain(s->fold, s->src);
}

/* The units of one superblock as one zone: its stored units and the rows of its write buffer */
static void
sb_zone(const SiftF1ReaderOps *rd, void *src, uint32 sb, int leaf, SiftUnitZone *out)
{
	SiftSrcUnit unit;
	SiftSrcZone z;

	*out = (SiftUnitZone) {.exact = true};
	rd->begin(src, sb, sb + 1, NULL, 0);
	while (rd->next(src, &unit))
	{
		rd->zone(src, &unit, leaf, &z);
		out->exact &= !z.inexact;
		if (z.nvals > z.nnull)
		{
			out->min = out->rows > out->nnull ? Min(out->min, z.min) : z.min;
			out->max = out->rows > out->nnull ? Max(out->max, z.max) : z.max;
		}
		out->rows += z.nvals;
		out->nnull += z.nnull;
	}
	out->vals = out->rows > out->nnull;
}

static bool
par_zones(struct SiftAggScan *scan, const SiftParPlan *plan, AttrNumber attno, SiftUnitZone *out)
{
	F1ParScan  *s = (F1ParScan *) scan;
	const SiftF1ReaderOps *rd = sift_f1_reader_of(s->index == NULL);
	const int	leaf = s->index != NULL ? sift_col_rel(s->index)->first[attno] : -1;
	void	   *src;

	if (rd->zone == NULL || leaf < 0)
		return false;
	src = rd->open(s->heap, s->index, s->snap, s->cx, plan->nstaged > 0 ? plan->staged_dead : NULL);
	for (uint32 sb = 0; plan->nrefs > 0 && sb < ((const SiftParPartHdr *) plan->refs)->ngranules; sb++)
		sb_zone(rd, src, sb, leaf, &out[sb]);
	rd->close(src);
	return true;
}

static void
par_unmatched(struct SiftAggScan *scan)
{
	F1ParScan  *s = (F1ParScan *) scan;

	sift_srcfold_unmatched(s->fold);
}

static void
par_end(struct SiftAggScan *scan)
{
	F1ParScan  *s = (F1ParScan *) scan;

	if (s->src != NULL)
		s->src->close(s->src);
	MemoryContextDelete(s->cx);
}

const SiftStoreParOps sift_f1_par_ops = {
	.begin = par_begin,
	.plan = par_plan,
	.morsel_begin = par_morsel_begin,
	.morsel = par_morsel,
	.unmatched = par_unmatched,
	.end = par_end,
	.zones = par_zones
};

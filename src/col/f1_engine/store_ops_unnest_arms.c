/*
 * col/f1_engine/store_ops_unnest_arms.c - the arms of a cohort that unnest the same Format 1 index over one source (agg/fuse/fuse.h): each arm sets up its run as it would alone, the source
 * gives the union of the columns and of the element columns they read, and every batch goes to every arm as a batch of its own columns. An arm whose columns do not fit beside the others, or
 * that reads the elements of another array, reads its own source after the shared one.
 */
/* check-memory: allow-allocs every array here follows the arms of one cohort, not the rows of the table */
#include "postgres.h"

#include "agg/fuse/fuse.h"
#include "col/f1_engine/store_ops_unnest.h"

/* Where the columns of an arm are in the shared source */
typedef struct ArmMap
{
	int			col[SIFT_AGG_MAX_COLS];
	int			child[SIFT_F1_MAX_ELEM_COLS];
	SiftVec		vcol[SIFT_AGG_MAX_COLS];
	const uint64 *vraises[SIFT_AGG_MAX_COLS];
	SiftF1ElemBatch eb;
} ArmMap;

static bool
same_col(const SiftAggInCol *a, const SiftAggInCol *b)
{
	return a->attno == b->attno && a->typid == b->typid && a->type == b->type && a->scale == b->scale && a->prec == b->prec && a->jsonb_cast == b->jsonb_cast && equal(a->path, b->path);
}

static int
union_col(SiftAggInput *in, const SiftAggInCol *c)
{
	for (int i = 0; i < in->ncols; i++)
		if (same_col(&in->col[i], c))
			return i;
	if (in->ncols == SIFT_AGG_MAX_COLS)
		return -1;
	in->col[in->ncols] = *c;
	return in->ncols++;
}

static int
union_child(SiftF1ElemSpec *es, const SiftF1ElemSpec *a, int c)
{
	for (int i = 0; i < es->nchild; i++)
		if (es->child_leaf[i] == a->child_leaf[c] && es->child_type[i] == a->child_type[c] && es->child_kind[i] == a->child_kind[c] &&
			es->child_int_bits[i] == a->child_int_bits[c] && es->child_null_raises[i] == a->child_null_raises[c])
			return i;
	if (es->nchild == SIFT_F1_MAX_ELEM_COLS)
		return -1;
	es->child_leaf[es->nchild] = a->child_leaf[c];
	es->child_type[es->nchild] = a->child_type[c];
	es->child_kind[es->nchild] = a->child_kind[c];
	es->child_int_bits[es->nchild] = a->child_int_bits[c];
	es->child_null_raises[es->nchild] = a->child_null_raises[c];
	return es->nchild++;
}

/* the columns of the run u added to the shared input and elements; false (both unchanged) when they do not fit, the elements are of another array, its tests read other arrays or the run
 * reads a ctid range */
static bool
union_arm(SiftAggInput *in, SiftF1ElemSpec *es, bool *elems, const UnRun *u, ArmMap *m)
{
	SiftAggInput next = *in;
	SiftF1ElemSpec enext = *es;

	if (u->spec->tid_range || u->nst > 1)
		return false;
	for (int i = 0; i < u->in.ncols; i++)
		if ((m->col[i] = union_col(&next, &u->in.col[i])) < 0)
			return false;
	if (u->has_elems)
	{
		if (*elems && (enext.group_leaf != u->espec[0].group_leaf || enext.objects != u->espec[0].objects || enext.image != u->espec[0].image
					   || enext.null_arrays != u->espec[0].null_arrays || enext.none_is_null != u->espec[0].none_is_null))
			return false;
		if (!*elems)
			enext = (SiftF1ElemSpec) {.objects = u->espec[0].objects,.image = u->espec[0].image,.null_arrays = u->espec[0].null_arrays,.none_is_null = u->espec[0].none_is_null,
				.group_leaf = u->espec[0].group_leaf};
		for (int c = 0; c < u->espec[0].nchild; c++)
			if ((m->child[c] = union_child(&enext, &u->espec[0], c)) < 0)
				return false;
		*elems = true;
	}
	*in = next;
	*es = enext;
	return true;
}

/* the batch of the shared source as the batch of the arm, its columns and element columns in its own order */
static void
arm_batch(UnRun *u, ArmMap *m, const SiftAggBatch *b, const SiftF1ElemBatch *eb)
{
	SiftAggBatch view = *b;

	for (int i = 0; i < u->in.ncols; i++)
		m->vcol[i] = b->col[m->col[i]];
	view.col = m->vcol;
	if (b->raises != NULL)
	{
		for (int i = 0; i < u->in.ncols; i++)
			m->vraises[i] = b->raises[m->col[i]];
		view.raises = m->vraises;
	}
	if (u->has_elems)
	{
		m->eb = *eb;
		for (int c = 0; c < u->espec[0].nchild; c++)
		{
			m->eb.child_data[c] = eb->child_data[m->child[c]];
			m->eb.child_valid[c] = eb->child_valid[m->child[c]];
		}
	}
	sift_f1_unnest_batch(u, &view, u->has_elems ? (const SiftF1ElemBatch *const[]) {&m->eb} : NULL);
}

static void
run_own_source(UnRun *u, Snapshot snap)
{
	const SiftF1Scan base = un_scan(u, NULL);
	const SiftF1Scan scan = sift_f1_spec_scan(&base, u->spec);
	SiftAggBatch b;

	u->src = sift_f1_source_open(CurrentMemoryContext, snap, &u->in, NULL, &scan);
	while (u->src->next(u->src, &b))
		sift_f1_unnest_batch(u, &b, u->has_elems ? sift_f1_source_elems(u->src) : NULL);
	u->src->close(u->src);
}

void
sift_f1_unnest_run_arms(SiftAggFuseCohort *cohort, const SiftAggScanArm *arms, Relation heap, Relation index, Snapshot snap, bool *alone)
{
	const int	n = cohort->narms;
	UnRun	   *u = sift_palloc0_aligned(UnRun, n);
	ArmMap	   *m = palloc0(n * sizeof(ArmMap));
	SiftAggInput in;
	SiftF1ElemSpec es = {0};
	bool		elems = false;
	SiftF1Scan	scan = {0};
	SiftAggSource *src;
	SiftAggBatch b;

	for (int i = 0; i < n; i++)
	{
		sift_f1_unnest_open(&u[i], arms[i].spec, arms[i].group, heap, index, arms[i].stats, arms[i].star);
		if (i == 0)
		{
			in = u[0].in;
			in.ncols = 0;
		}
		alone[i] = !union_arm(&in, &es, &elems, &u[i], &m[i]);
	}
	scan.elem = elems ? &es : NULL;
	scan.nelem = elems ? 1 : 0;
	src = sift_f1_source_open(CurrentMemoryContext, snap, &in, NULL, &scan);
	for (int i = 0; i < n; i++)
		if (!alone[i])
			u[i].src = src;
	while (src->next(src, &b))
		for (int i = 0; i < n; i++)
			if (!alone[i])
				arm_batch(&u[i], &m[i], &b, elems ? sift_f1_source_elems(src)[0] : NULL);
	src->close(src);
	for (int i = 0; i < n; i++)
	{
		if (alone[i])
			run_own_source(&u[i], snap);
		sift_f1_unnest_close(&u[i]);
	}
}

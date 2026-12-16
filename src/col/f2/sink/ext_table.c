/*
 * col/f2/sink/ext_table.c - the pull of a sift_table (col/f2/sink/ext.h): its granules come from the scan of its store (col/f2/store/scan.h), whose versions, deletes and column deltas decide the
 * rows the snapshot sees, as views of the leaves the spec names. The layout of each array is made from the view of its lengths leaf and the element columns from the views of its element leaves,
 * which hold a value for each element of the granule; a row whose array the leaves cannot hold (a document that is no array there, a list longer than the table keeps, a member of a type its leaf
 * cannot store) is poison, and the consumer reads it again by its address.
 */
/* check-memory: allow-allocs the arrays of a granule live in its context (SIFT_GRANULE_ROWS rows and their elements) */
#include "postgres.h"

#include "utils/memutils.h"

#include "agg/vexpr/str.h"
#include "col/f2/sink/ext_int.h"
#include "col/f2/store/scan.h"
#include "col/f2/store/store.h"

struct PullTable
{
	SiftStoreScanOpts o;
	SiftStoreScan *scan;
	List	   *run;
	int			at;				/* the next part of the run */
	SiftStorePart *part;
	SiftF2Batch b;				/* the granule being sliced, valid until the next granule of its part */
};

/* Row at of the view as a cell, an integer also as the double a vector of floats reads */
static SiftCell
view_cell(const ColView *cv, uint32 at)
{
	switch (cv->kind)
	{
		case SIFT_CELL_INT:
			return (SiftCell) {.i = cv->i[at],.f = (double) cv->i[at]};
		case SIFT_CELL_F8:
			return (SiftCell) {.f = cv->f[at]};
		case SIFT_CELL_STR:
			break;
	}
	return (SiftCell) {.s = cv->s[at],.slen = cv->slen[at]};
}

/* the rows [off, off + cnt) of column i from the view of its leaf */
static void
fill_col(SiftF2Pull *p, int i, uint16 off, uint16 cnt)
{
	const ColView *cv = &p->tbl->b.views[p->spec.col[i].leaf];
	SiftVec    *v = &p->vec[i];
	bool		nulls = false;

	memset(p->valid[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
	sift_f2_pull_nan_reset(p, i);
	for (uint16 j = 0; j < cnt; j++)
	{
		if (p->spec.col[i].jtype)
		{
			bool		ok_tag;

			((SiftStrView *) v->data)[j] = sift_f2_pull_jtype_view(cv->tag != NULL ? cv->tag[off + j] : 0, cv->isnull[off + j], p->spec.col[i].jbase, &ok_tag);
			p->valid[i][j >> 6] |= (uint64) ok_tag << (j & 63);
			nulls |= !ok_tag;
			continue;
		}
		const bool	ok = !cv->isnull[off + j];

		p->valid[i][j >> 6] |= (uint64) ok << (j & 63);
		nulls |= !ok;
		sift_f2_pull_put_nan(p, i, j, !ok, cv->tag != NULL ? cv->tag[off + j] : 0);
		if (ok)
		{
			const SiftCell cell = view_cell(cv, off + j);

			sift_f2_pull_put_cell(p, v->type, v->data, j, &cell, p->bools[i] != NULL);
		}
	}
	v->valid = nulls ? p->valid[i] : NULL;
	v->all_valid = !nulls;
	v->len = cnt;
	v->dense = true;
	v->sel = NULL;
}

SiftStrView
sift_f2_pull_jtype_view(uint8 tag, bool isnull, uint8 jbase, bool *ok)
{
	static const char *const names[] = {NULL, "string", "number", "boolean", "object", "array", NULL, "null"};
	const uint8 type = isnull ? tag : tag == SIFT_COLTAG_NUMBER || tag == SIFT_COLTAG_BOOLEAN ? tag : jbase;
	const char *name = type < lengthof(names) ? names[type] : NULL;

	*ok = name != NULL;
	return name != NULL ? sift_vstr_make(name, strlen(name)) : (SiftStrView) {0};
}

SiftVecType
sift_f2_pull_jtype_raw(const SiftF2Pull *p, int leaf)
{
	return p->kinds[leaf] == SIFT_CELL_F8 ? SVEC_F64 : p->kinds[leaf] == SIFT_CELL_INT ? SVEC_I64 : SVEC_STRVIEW;
}

void
sift_f2_pull_fill_jtype(SiftF2Pull *p, int i, const uint8 *tags, uint16 off, uint16 cnt)
{
	SiftVec    *v = &p->vec[i];
	bool		all = true;
	uint64		valid[SIFT_VEC_WORDS] = {0};

	for (uint16 j = 0; j < cnt; j++)
	{
		const bool	isnull = !(v->all_valid || ((v->valid[j >> 6] >> (j & 63)) & 1));
		bool		ok;

		((SiftStrView *) v->data)[j] = sift_f2_pull_jtype_view(tags[off + j], isnull, p->spec.col[i].jbase, &ok);
		valid[j >> 6] |= (uint64) ok << (j & 63);
		all &= ok;
	}
	memcpy(p->valid[i], valid, SIFT_VEC_WORDS * sizeof(uint64));
	v->type = SVEC_STRVIEW;
	v->dict = NULL;
	v->valid = all ? NULL : p->valid[i];
	v->all_valid = all;
	v->len = cnt;
	v->dense = true;
	v->sel = NULL;
}

static void
table_fill_slice(SiftF2Pull *p, uint16 off, uint16 cnt)
{
	for (int i = 0; i < p->spec.ncols; i++)
		fill_col(p, i, off, cnt);
}

static const char *
table_payload(SiftF2Pull *p, int i, uint32 at, uint32 *len)
{
	const ColView *cv = &p->tbl->b.views[p->spec.col[i].leaf];

	if (cv->xpay == NULL || cv->xpay[at] == NULL)
		return NULL;
	*len = cv->xplen[at];
	return cv->xpay[at];
}

/* the layout of array g from its lengths: a row whose document holds no array there is poison, one with no document has none */
static void
table_layout(SiftF2Pull *p, int g)
{
	PullGroup  *gr = &p->grp[g];
	const int	gl = p->spec.group[g].leaf;
	const ColView *cv = gl >= 0 ? &p->tbl->b.views[gl] : NULL;

	if (cv == NULL)
	{
		sift_f2_pull_no_layout(p, g);
		return;
	}
	gr->doc_valid = palloc0(((p->n + 63) / 64 + 1) * sizeof(uint64));
	gr->has_layout = true;
	for (uint32 r = 0; r < p->n; r++)
	{
		p->poison[r >> 6] |= (uint64) (cv->tag != NULL && sift_f2_pull_array_unheld(cv->tag[r], p->spec.group[g].absent_empty)) << (r & 63);
		gr->doc_valid[r >> 6] |= (uint64) !cv->isnull[r] << (r & 63);
	}
	sift_array_layout_from_lengths(cv->i, cv->isnull, p->n, &gr->lay);
	gr->n_elems = gr->lay.n_elems;
}

/* the cell of element e of a kind column: a value of the leaf, a JSON null or a missing member */
static int64
elem_kind(const ColView *cv, uint32 e)
{
	const uint8 tag = cv->tag != NULL ? cv->tag[e] : 0;

	return !cv->isnull[e] ? SIFT_ELEM_KIND_VALUE : tag == SIFT_COLTAG_JNULL ? SIFT_ELEM_KIND_JNULL : SIFT_ELEM_KIND_ABSENT;
}

/* a member of another JSON type than its leaf's, or of an element that is no object: the leaf holds no value of it */
static bool
elem_unheld(const ColView *cv, uint32 e)
{
	return cv->isnull[e] && cv->tag != NULL && cv->tag[e] != 0 && cv->tag[e] != SIFT_COLTAG_JNULL;
}

/* element column c of array g, a value for each element of the granule: a row one of whose elements the leaf cannot hold is poison */
static void
table_child(SiftF2Pull *p, int g, int c)
{
	PullGroup  *gr = &p->grp[g];
	const SiftF2PullCol *pc = &p->spec.group[g].child[c];
	const ColView *cv = &p->tbl->b.views[pc->leaf];
	const uint32 n = gr->n_elems;
	SiftVec		v = {.type = pc->kind ? SVEC_I64 : pc->type == SVEC_DICT32 ? SVEC_STRVIEW : pc->type};

	gr->child_type[c] = v.type;
	gr->child_dict[c] = NULL;
	gr->child_valid[c] = palloc0(((n + 63) / 64 + 1) * sizeof(uint64));
	gr->child_data[c] = palloc_aligned(Max((Size) n * sift_vec_cell_size(v.type), 1) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	for (uint32 r = 0; r < p->n; r++)
		for (uint32 e = gr->lay.offsets[r]; e < gr->lay.offsets[r + 1]; e++)
		{
			if (pc->kind)
				((int64 *) gr->child_data[c])[e] = elem_kind(cv, e);
			else if (!cv->isnull[e])
			{
				const SiftCell cell = view_cell(cv, e);

				sift_f2_pull_put_cell(p, v.type, gr->child_data[c], e, &cell, false);
			}
			p->poison[r >> 6] |= (uint64) (!pc->kind && elem_unheld(cv, e)) << (r & 63);
			gr->child_valid[c][e >> 6] |= (uint64) (pc->kind || !cv->isnull[e]) << (e & 63);
		}
	sift_f2_pull_child_ints(p, g, c);
}

/* image group g from the images of its head the view of the store holds */
static void
table_image(SiftF2Pull *p, int g)
{
	const ColView *cv = &p->tbl->b.views[p->spec.group[g].leaf];
	SiftStrCell *img = palloc(Max(p->n, 1) * sizeof(SiftStrCell));
	uint8	   *tag = palloc(Max(p->n, 1));

	for (uint32 r = 0; r < p->n; r++)
	{
		img[r] = (SiftStrCell) {.p = cv->isnull[r] ? NULL : cv->s[r],.len = cv->isnull[r] ? 0 : cv->slen[r],.isnull = cv->isnull[r]};
		tag[r] = cv->tag != NULL ? cv->tag[r] : 0;
	}
	sift_f2_pull_image_elems(p, g, img, tag);
}

/* the rows whose leaf of a key of a document the statement reads hold a value of another JSON type than the leaf's: the consumer reads them from the heap */
static void
poison_key_rows(SiftF2Pull *p)
{
	for (int i = 0; i < p->spec.ncols; i++)
	{
		const ColView *cv = &p->tbl->b.views[p->spec.col[i].leaf];

		for (uint32 r = 0; p->key_leaf[p->spec.col[i].leaf] && cv->tag != NULL && r < p->n; r++)
			p->poison[r >> 6] |= (uint64) (cv->tag[r] != 0 && cv->tag[r] != SIFT_COLTAG_JNULL) << (r & 63);
	}
}

static void
table_granule(SiftF2Pull *p)
{
	const SiftF2Batch *b = &p->tbl->b;
	const uint32 words = (b->n + 63) / 64 + 1;
	MemoryContext old;

	sift_f2_pull_reset_granule(p);
	old = MemoryContextSwitchTo(p->gcx);
	p->n = b->n;
	p->off = 0;
	p->tids = b->tid;
	p->live = palloc0(words * sizeof(uint64));
	memcpy(p->live, b->live, ((b->n + 63) / 64) * sizeof(uint64));
	p->poison = palloc0(words * sizeof(uint64));
	for (int g = 0; g < p->spec.ngroups; g++)
	{
		if (p->spec.group[g].image)
		{
			table_image(p, g);
			continue;
		}
		table_layout(p, g);
		for (int c = 0; p->grp[g].has_layout && c < p->spec.group[g].nchild; c++)
			table_child(p, g, c);
	}
	if (p->spec.ngroups > 0)
		poison_key_rows(p);
	p->stats.granules_read++;
	MemoryContextSwitchTo(old);
}

/* the next granule of the parts of the runs of the store; false after the last */
static bool
table_advance(SiftF2Pull *p)
{
	PullTable  *t = p->tbl;

	for (;;)
	{
		if (t->part != NULL && sift_f2_store_part_next(t->part, &t->b))
		{
			table_granule(p);
			return true;
		}
		if (t->at < list_length(t->run))
		{
			t->part = list_nth(t->run, t->at++);
			continue;
		}
		t->part = NULL;
		if ((t->run = sift_f2_store_scan_next_run(t->scan, false)) == NIL)
			return false;
		t->at = 0;
	}
}

static void
table_end(SiftF2Pull *p)
{
	sift_f2_store_scan_close(p->tbl->scan);
}

static const SiftF2PullHost table_host = {.advance = table_advance,.fill_slice = table_fill_slice,.payload = table_payload,.end = table_end,.visible = true};

static int
add_leaf(int *leaves, int n, int leaf)
{
	for (int i = 0; i < n; i++)
		if (leaves[i] == leaf)
			return n;
	leaves[n] = leaf;
	return n + 1;
}

/* the leaves of the spec the scan of the store decodes */
static int
spec_leaves(const SiftF2PullSpec *spec, int *leaves)
{
	int			n = 0;

	for (int i = 0; i < spec->ncols; i++)
		n = add_leaf(leaves, n, spec->col[i].leaf);
	for (int g = 0; g < spec->ngroups; g++)
		for (int c = -1; spec->group[g].leaf >= 0 && c < spec->group[g].nchild; c++)
			n = add_leaf(leaves, n, c < 0 ? spec->group[g].leaf : spec->group[g].child[c].leaf);
	return n;
}

/* the leaves of the numeric columns, whose NaN cells the pull hands to the consumer (SiftF2PullCol.nan) instead of the scan of the store refusing them */
static const bool *
spec_nan_leaves(const SiftF2PullSpec *spec, int nleaves)
{
	bool	   *nan = palloc0(Max(nleaves, 1) * sizeof(bool));

	for (int i = 0; i < spec->ncols; i++)
		nan[spec->col[i].leaf] |= spec->col[i].nan;
	return nan;
}

void
sift_f2_pull_table_begin(SiftF2Pull *p)
{
	SiftF2Store *store = sift_f2_store_open(p->index);
	PullTable  *t = palloc0(sizeof(PullTable));
	int		   *leaves = palloc(Max(p->spec.ncols + p->spec.ngroups * (1 + SIFT_F2_PULL_MAX_CHILD), 1) * sizeof(int));

	SIFT_INVARIANT(p->spec.nmasks == 0, "the pull of a sift_table reads no mask");
	t->o = (SiftStoreScanOpts) {.rel = p->index,.store = store,.snap = p->snap,.leaves = leaves,.nleaves = spec_leaves(&p->spec, leaves),.gran_sink = p->spec.gran_sink,
	.gran_arg = p->spec.gran_arg,.gran_flush = p->spec.gran_flush,.zones = p->spec.zones,.nzones = p->spec.nzones,.nan_leaves = spec_nan_leaves(&p->spec, store->ncols),
	.skip_gens = p->spec.skip_gens,.nskip_gens = p->spec.nskip_gens,.plan = p->spec.plan};
	t->scan = sift_f2_store_scan_open(&t->o);
	p->tbl = t;
	p->host = &table_host;
	p->kinds = store->kinds;
	p->key_leaf = sift_f2_path_key_leaves(store);
}

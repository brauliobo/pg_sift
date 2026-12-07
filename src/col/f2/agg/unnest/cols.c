/*
 * col/f2/agg/unnest/cols.c - the columns of the table the aggregate scan of an unnest reads (col/f2/agg/unnest/int.h): the leaf each is decoded from, and whether every use of a numeric
 * column folds its NaN.
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the table */
#include "postgres.h"

#include "catalog/pg_type_d.h"

#include "agg/scope/scope.h"
#include "col/am/preds.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/store/store.h"

/* the "<doc>#present" leaf of a shredded document, whose NULL slots are the SQL NULL documents an IS [NOT] NULL of the document tests (agg/plan/qual.c checks it exists); -1: a document stored whole */
static int
present_leaf(const UnLeaves *r, int attno)
{
	for (int i = r->first[attno]; i < r->schema->ncols && r->schema->cols[i].attno == attno; i++)
		if (sift_col_def_is_present(&r->schema->cols[i]))
			return i;
	return -1;
}

/* the leaf a column of the scan is: the one of a key of a jsonb document a qual or an expression names, the one jleaf names, the presence of a document read whole, or the first one of the attribute */
static int
leaf_of(const UnLeaves *r, const SiftAggCol *c)
{
	int			present;

	if (sift_agg_vatt_is_json(c->attno))
		return sift_agg_vatt_leaf(c->attno);
	if (c->jleaf > 0)
		return c->jleaf - 1;
	present = c->typid == JSONBOID ? present_leaf(r, c->attno) : -1;
	return present >= 0 ? present : r->first[c->attno];
}

/* the column of the batch that is leaf `leaf`, which the statement may not read itself: the source of the value of a member that is a column of the index, or the presence of a document */
static int
source_col(UnRun *u, const UnLeaves *r, int leaf, Oid typid)
{
	const SiftAggCol c = {.attno = 1,.typid = typid,.jleaf = leaf + 1};
	const int	before = u->ncols;
	const int	i = sift_f2_unnest_col_index(u, r, &c, false);

	if (u->ncols > before)
		u->cols[i].read = false;
	return i;
}

/* the vector a leaf of the given store decodes to */
static SiftAggClass
leaf_class(const SiftColDef *d)
{
	return d->store == SIFT_COLS_STR ? SAGG_C_TEXT : d->store == SIFT_COLS_F8 ? SAGG_C_F64 : SAGG_C_I64;
}

/* the column of the batch that is whether the document has the key of a leaf (jsonb_exists): a key-presence mask of the pull, beside which the pull decodes the leaf as it stores it */
static int
presence_col(UnRun *u, const UnLeaves *r, int leaf)
{
	for (int i = 0; i < u->ncols; i++)
		if (u->cols[i].mask > 0 && u->cols[i].leaf == leaf)
			return i;
	sift_f2_unnest_grow_cols(u);
	u->cols[u->ncols] = (UnCol) {.leaf = leaf,.cls = leaf_class(&r->schema->cols[leaf]),.typid = BOOLOID,.read = true,.mask = ++u->nmasks};
	return u->ncols++;
}

static uint8
jbase_of(const SiftColDef *d)
{
	return d->type == SIFT_COLT_BOOL ? SIFT_COLTAG_BOOLEAN : d->type == SIFT_COLT_TEXT ? SIFT_COLTAG_STRING : SIFT_COLTAG_NUMBER;
}

int
sift_f2_unnest_col_index(UnRun *u, const UnLeaves *r, const SiftAggCol *c, bool month)
{
	const int	leaf = leaf_of(r, c);
	const char *key;
	int			keylen;

	if (c->jmember > 0)
		return sift_f2_unnest_member_col(u, r, c);
	if (sift_agg_vatt_is_member(c->attno))
	{
		const SiftAggCol m = sift_agg_member_col(u->spec, c->attno);

		return sift_f2_unnest_member_col(u, r, &m);
	}
	if (sift_agg_vatt_is_presence(c->attno) || (c->jtype && c->typid == BOOLOID))
		return presence_col(u, r, leaf);
	for (int i = 0; i < u->ncols; i++)
		if (u->cols[i].leaf == leaf && !u->cols[i].member && u->cols[i].mask == 0 && u->cols[i].month == month &&
			u->cols[i].jint == c->jint && u->cols[i].jtype == c->jtype)
			return i;
	sift_f2_unnest_grow_cols(u);
	if (c->jtype)
	{
		u->cols[u->ncols] = (UnCol) {.leaf = leaf,.cls = SAGG_C_TEXT,.jtype = true,.jbase = jbase_of(&r->schema->cols[leaf]),.typid = TEXTOID,.read = true};
		return u->ncols++;
	}
	u->cols[u->ncols] = (UnCol) {.leaf = leaf,.cls = sift_agg_unnest_class(c->typid),.month = month,.json = (c->jleaf > 0 || sift_agg_vatt_is_json(c->attno)) && !sift_col_def_arrlen_lane(&r->schema->cols[leaf]),.typid = c->typid,
		.jint = c->jint || sift_agg_vatt_is_int_cast(c->attno),.read = true};
	if (r->key_leaf[leaf] && sift_f2_def_top_key(&r->schema->cols[leaf], &key, &keylen))
	{
		u->cols[u->ncols].json = true;
		u->cols[u->ncols].key = key;
		u->cols[u->ncols].keylen = keylen;
		u->cols[u->ncols].heap_att = heap_attno(u, r->schema->cols[leaf].attno);
	}
	return u->ncols++;
}

/* Each column of the table the pairs of spec read (a key with month: its month is the key), and whether that use folds a NaN of a numeric column */
typedef void (*UnColFn) (void *arg, const SiftAggCol *c, bool month, bool takes_nan);

static void
attr_cols(const SiftAggSpec *spec, UnColFn fn, void *arg)
{
	const SiftAggExt *x = spec->ext;

	for (int i = 0; i < spec->nkeys; i++)
		if (spec->key[i].src == SAGG_SRC_ATTR && spec->key[i].derive == 0)
			fn(arg, &spec->key[i], sift_agg_key_bin(spec, i) != NULL, sift_agg_key_takes_nan(spec, i));
	for (int v = 0; v < sift_agg_spec_nvec(spec); v++)
		if (sift_agg_vec_col(spec, v) != NULL && sift_agg_vec_col(spec, v)->src == SAGG_SRC_ATTR && sift_agg_vec_col(spec, v)->derive == 0 && !sift_agg_col_is_flag(sift_agg_vec_col(spec, v)))
			fn(arg, sift_agg_vec_col(spec, v), false, sift_agg_vec_takes_nan(spec, v));
	for (int d = 0; d < x->ndims; d++)
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k) && x->dim[d].fsrc[k] == SAGG_SRC_ATTR)
			{
				const SiftAggCol key = sift_agg_xdim_key_col(&x->dim[d], k);

				fn(arg, &key, false, false);
			}
	for (int i = 0; i < x->nrcol; i++)
		if (x->rcol[i].src == SAGG_SRC_ATTR && x->rcol[i].derive == 0 && !sift_agg_col_is_flag(&x->rcol[i]))
			fn(arg, &x->rcol[i], false, false);
	for (int k = 0; k < spec->nderive; k++)
	{
		const SiftAggDerive *d = &spec->derive[k];

		if (d->kind == SVD_PG_EXPR)
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(spec, d, &it);
			for (int c = 0; c < it.nin; c++)
				if (it.col[c].src == SAGG_SRC_ATTR && !sift_agg_col_is_flag(&it.col[c]))
					fn(arg, &it.col[c], false, true);
			continue;
		}
		for (int c = 0; c <= d->ncond; c++)
			if ((c == 0 ? d->src : d->cond[c - 1]).src == SAGG_SRC_ATTR && !sift_agg_col_is_flag(c == 0 ? &d->src : &d->cond[c - 1]))
				fn(arg, c == 0 ? &d->src : &d->cond[c - 1], false, false);
	}
	for (int i = 0; x->where != NIL && i < spec->nfcols; i++)
		if (spec->fcol[i].src == SAGG_SRC_ATTR && spec->fcol[i].derive == 0 && !sift_agg_col_is_flag(&spec->fcol[i]))
			fn(arg, &spec->fcol[i], false, true);
	foreach_ptr(List, tq, x->test_quals)
	{
		const Const *ccols = list_length(tq) > 3 ? lsecond((List *) list_nth(tq, 3)) : NULL;
		const bytea *b = ccols != NULL ? DatumGetByteaPP(ccols->constvalue) : NULL;
		const int	n = b != NULL ? (int) (VARSIZE_ANY_EXHDR(b) / sizeof(SiftAggCol)) : 0;

		for (int i = 0; i < n; i++)
		{
			SiftAggCol	c;

			memcpy(&c, VARDATA_ANY(b) + (Size) i * sizeof(SiftAggCol), sizeof(SiftAggCol));
			if (c.src == SAGG_SRC_ATTR && c.derive == 0 && !sift_agg_col_is_flag(&c))
				fn(arg, &c, false, false);
		}
	}
}

typedef struct ColsOf
{
	UnRun	   *u;
	const UnLeaves *r;
} ColsOf;

static void
add_col(void *arg, const SiftAggCol *c, bool month, bool takes_nan)
{
	const ColsOf *co = arg;
	const int	i = sift_f2_unnest_col_index(co->u, co->r, c, month);

	co->u->cols[i].nan_refused |= !takes_nan;
}

void
sift_f2_unnest_setup_cols(UnRun *u, const UnLeaves *r)
{
	attr_cols(u->spec, add_col, &(ColsOf) {u, r});
	u->scope_col = u->spec->scope_weights != NULL ? sift_f2_unnest_col_index(u, r, &u->spec->scope_weights->col, false) : -1;
	for (int i = 0; i < SIFT_AGG_RESID_COLS; i++)
		u->rcol_slot[i] = i < u->x->nrcol && u->x->rcol[i].src == SAGG_SRC_ATTR && u->x->rcol[i].derive == 0 && !sift_agg_col_is_flag(&u->x->rcol[i])
			? sift_f2_unnest_col_index(u, r, &u->x->rcol[i], false) : -1;
	for (int d = 0; d < SIFT_STAR_MAX_DIMS; d++)
		for (int c = 0; c < SIFT_STAR_MAX_KEYS; c++)
			if (d < u->x->nmain && c < u->x->dim[d].nkeys &&
				sift_agg_xdim_key_is_col(&u->x->dim[d], c) && u->x->dim[d].fsrc[c] == SAGG_SRC_ATTR)
			{
				const SiftAggCol key = sift_agg_xdim_key_col(&u->x->dim[d], c);

				u->main_key_slot[d][c] = sift_f2_unnest_col_index(u, r, &key, false);
			}
			else
				u->main_key_slot[d][c] = -1;
	for (int k = 0; k < u->ntests; k++)
	{
		for (int c = 0; c < u->x->test[k].ncmps; c++)
		{
			const SiftAggXCmp *cmp = &u->x->test[k].cmp[c];
			const SiftAggCol outer = {.attno = cmp->outer,.typid = cmp->outer_type};

			u->outer_slot[k * SIFT_AGG_XCMPS + c] = sift_f2_unnest_col_index(u, r, &outer, false);
		}
		u->doc_slot[k] = u->x->test[k].doc_leaf >= 0 ? source_col(u, r, u->x->test[k].doc_leaf, BOOLOID) : -1;
		if (u->x->test[k].dim >= 0)
		{
			const int	d = u->x->test[k].dim;
			const List *tq = list_nth(u->x->test_quals, k);
			const Const *ccols = list_length(tq) > 3 ? lsecond((List *) list_nth(tq, 3)) : NULL;
			const bytea *b = ccols != NULL ? DatumGetByteaPP(ccols->constvalue) : NULL;
			const int	n = b != NULL ? (int) (VARSIZE_ANY_EXHDR(b) / sizeof(SiftAggCol)) : 0;

			for (int c = 0; c < u->x->dim[d].nkeys; c++)
				if (sift_agg_xdim_key_is_col(&u->x->dim[d], c) && u->x->dim[d].fsrc[c] == SAGG_SRC_ATTR)
				{
					const SiftAggCol key = sift_agg_xdim_key_col(&u->x->dim[d], c);

					u->dim_key_slot[k][c] = sift_f2_unnest_col_index(u, r, &key, false);
				}
				else
					u->dim_key_slot[k][c] = -1;
			for (int i = 0; i < n; i++)
			{
				SiftAggCol	col;

				memcpy(&col, VARDATA_ANY(b) + (Size) i * sizeof(SiftAggCol), sizeof(SiftAggCol));
				u->dim_res_slot[k][i] = col.src == SAGG_SRC_ATTR ? sift_f2_unnest_col_index(u, r, &col, false) : -1;
			}
		}
	}
}

bool
sift_f2_unnest_nan_col(const UnCol *c)
{
	return c->typid == NUMERICOID && !c->json && !c->member && c->mask == 0 && !c->month;
}

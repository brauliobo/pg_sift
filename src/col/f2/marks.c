/*
 * col/f2/marks.c - the key marks, the column statistics and the seeding of the filter of format major 2 (col/f2/marks.h).
 */
#include "postgres.h"
#include "col/f2/pred/prior.h"

#include "lib/stringinfo.h"
#include "utils/memutils.h"

#include "col/f2/daymask.h"
#include "col/f2/marks.h"
#include "col/f2/store/store.h"
#include "col/f2/pred/pred.h"
#include "col/granule/part/int.h"
#include "core/f2/progress.h"
#include "core/page_io.h"

StaticAssertDecl(SIFT_KEYCOL_DESC == SIFT_KEY_DESC && SIFT_KEYCOL_NULLS_FIRST == SIFT_KEY_NULLS_FIRST, "the key column flags are those of core/range.h");
StaticAssertDecl(SIFT_LF_EXT_REMOTE == SIFT_PART_EXT_REMOTE, "the cold part rule of the filter reads the flag of the manifest");
StaticAssertDecl(SIFT_KEY_COLS_MAX == SIFT_KEY_ORDER_MAX, "the marks keep as many columns as key_order has");

/* ---- the key of the marks ---- */

/*
 * The key a column of the rows is: the cells of INT (an integer, a date, a timestamp, a boolean, an exact numeric held as a scaled integer of its column: all ordered as int8), of F8 (a float) and
 * of STR (the 16 bytes of a uuid, or the bytes of a text, ordered as memcmp orders them, which is how the rows of a part are sorted whatever the collation of the column). A column of another kind
 * ends the key, as the rows are sorted by all the columns, so by a prefix of them. What a scan may do with a text column is the business of the predicate (sift_f2_undecided): a range or a prefix
 * is read from the marks only where the bytes are the order of the collation.
 */
static int
key_kind(SiftCellKind kind, uint8 hint)
{
	switch (kind)
	{
		case SIFT_CELL_INT:
			return SIFT_KK_INT8;
		case SIFT_CELL_F8:
			return SIFT_KK_FLOAT8;
		default:
			return (hint & ~SIFT_CHINT_ASTEXT) == SIFT_CHINT_UUID ? SIFT_KK_UUID : SIFT_KK_TEXT;
	}
}

bool
sift_f2_key_spec(const SiftCellKind *kinds, const uint8 *hints, const uint8 *flags, int n, SiftKeySpec *spec)
{
	*spec = (SiftKeySpec) {.key_bytes = SIFT_KEY_BYTES_MAX};
	for (int k = 0; k < n && k < SIFT_KEY_COLS_MAX; k++)
		spec->cols[spec->ncols++] = (SiftKeyCol) {.kind = key_kind(kinds[k], hints[k]),.flags = flags != NULL ? flags[k] : 0};
	return spec->ncols > 0;
}

bool
sift_f2_part_key_spec(const SiftPartSpec *ps, SiftKeySpec *spec)
{
	SiftCellKind kinds[SIFT_KEY_COLS_MAX];
	uint8		hints[SIFT_KEY_COLS_MAX];

	for (int k = 0; k < ps->nsort; k++)
	{
		kinds[k] = ps->kinds[ps->sort_cols[k]];
		hints[k] = ps->hints[ps->sort_cols[k]];
	}
	return sift_f2_key_spec(kinds, hints, ps->sort_flags, ps->nsort, spec);
}

bool
sift_f2_rel_key_spec(const SiftF2Rel *f, SiftKeySpec *spec)
{
	return sift_f2_part_key_spec(&f->spec, spec);
}

SiftF2Rel
sift_f2_store_rel(const SiftF2Store *s)
{
	SiftF2Rel	f = {.ncols = s->ncols,.kinds = s->kinds,.hints = s->hints,.scales = s->scales,.nkey = s->nkey,.parent = s->parent,.key_leaf = s->key_leaf,.spec = s->spec};

	memcpy(f.key_cols, s->key_cols, sizeof(f.key_cols));
	memcpy(f.time_unit, s->time_unit, sizeof(f.time_unit));
	return f;
}

/* ---- the writer ---- */

SiftKeyVal
sift_f2_marks_cell_val(const SiftColIn *c, int row)
{
	SiftKeyVal	v = {0};

	if (c->isnull != NULL && c->isnull[row])
	{
		v.isnull = true;
		return v;
	}
	switch (c->kind)
	{
		case SIFT_CELL_INT:
			v.i = c->i[row];
			break;
		case SIFT_CELL_F8:
			v.f = c->f[row];
			break;
		default:
			if (c->s != NULL)
			{
				v.p = (const uint8 *) c->s[row];
				v.len = c->slen[row];
			}
			else
			{
				v.p = (const uint8 *) c->pdict->p[c->dcode[row]];
				v.len = c->pdict->len[c->dcode[row]];
			}
	}
	return v;
}

static SiftKeyVal
cell_val(const SiftColIn *c, int row)
{
	return sift_f2_marks_cell_val(c, row);
}

/* A NaN has no place in the order of the keys of the rows (its key is below or above the infinities by its sign), and a NULL that carries a tag stands for a value the column could not hold (a number
 * that overflowed its scale): a part with one gets no marks, as the rows it holds there are candidates of every test of the column */
static bool
has_unorderable(const SiftColIn *c, int nrows)
{
	for (int r = 0; r < nrows; r++)
	{
		if (c->tag != NULL && c->tag[r] != 0)
			return true;
		if (c->kind == SIFT_CELL_F8 && (c->isnull == NULL || !c->isnull[r]) && isnan(c->f[r]))
			return true;
	}
	return false;
}

/* Whether the rows of a granule are sorted by the key: the marks hold the first and the last key of a granule, which are its least and greatest only then */
static bool
granule_sorted(const SiftColIn *cols, const uint16 *sort_cols, const SiftKeySpec *spec, int nrows)
{
	SiftKeyVal	buf[2][SIFT_KEY_COLS_MAX];

	if (spec->ncols == 1 && spec->cols[0].kind == SIFT_KK_INT8 &&
		(spec->cols[0].flags & (SIFT_KEYCOL_DESC | SIFT_KEYCOL_NULLS_FIRST)) == 0)
	{
		const SiftColIn *c = &cols[sort_cols[0]];
		bool		seen_null = false;
		int64		prev = 0;
		bool		have = false;

		for (int r = 0; r < nrows; r++)
		{
			if (c->isnull != NULL && c->isnull[r])
				seen_null = true;
			else
			{
				if (seen_null || (have && c->i[r] < prev))
					return false;
				prev = c->i[r];
				have = true;
			}
		}
		return true;
	}
	for (int r = 0; r < nrows; r++)
	{
		SiftKeyVal *cur = buf[r & 1];

		for (int k = 0; k < spec->ncols; k++)
			cur[k] = cell_val(&cols[sort_cols[k]], r);
		if (r > 0 && sift_key_tuple_cmp(spec, buf[(r - 1) & 1], cur) > 0)
			return false;
	}
	return true;
}

struct SiftF2KeyMarksStream
{
	SiftKeySpec spec;
	uint16		sort_cols[SIFT_KEY_COLS_MAX];
	SiftKeyMarksBuilder *b;
	SiftKeyVal	prev[SIFT_KEY_COLS_MAX];
	StringInfoData prev_str[SIFT_KEY_COLS_MAX];
	bool		have_prev;
	bool		ok;
	bool		subgran;
	uint16		sub_time_col;
};

SiftF2KeyMarksStream *
sift_f2_key_marks_begin(const SiftColIn *cols, const uint16 *sort_cols, const uint8 *sort_flags, int nsort)
{
	SiftKeySpec spec;
	SiftCellKind kinds[SIFT_KEY_COLS_MAX];
	uint8		hints[SIFT_KEY_COLS_MAX];
	SiftF2KeyMarksStream *s;

	for (int k = 0; k < nsort && k < SIFT_KEY_COLS_MAX; k++)
	{
		kinds[k] = cols[sort_cols[k]].kind;
		hints[k] = cols[sort_cols[k]].hint;
	}
	if (!sift_f2_key_spec(kinds, hints, sort_flags, Min(nsort, SIFT_KEY_COLS_MAX), &spec))
		return NULL;
	s = palloc0_object(SiftF2KeyMarksStream);
	s->spec = spec;
	memcpy(s->sort_cols, sort_cols, (size_t) spec.ncols * sizeof(uint16));
	s->b = sift_key_marks_begin(&s->spec, true);
	s->ok = true;
	for (int k = 0; k < spec.ncols; k++)
		if (spec.cols[k].kind == SIFT_KK_TEXT || spec.cols[k].kind == SIFT_KK_UUID)
			initStringInfo(&s->prev_str[k]);
	return s;
}

void
sift_f2_key_marks_enable_subgran(SiftF2KeyMarksStream *s, uint16 time_col)
{
	if (s == NULL)
		return;
	s->subgran = true;
	s->sub_time_col = time_col;
	sift_key_marks_enable_subgran(s->b, time_col);
}

void
sift_f2_key_marks_cap_subgran(SiftF2KeyMarksStream *s, uint64 max_sub_bytes)
{
	if (s == NULL)
		return;
	sift_key_marks_cap_subgran(s->b, max_sub_bytes);
}

void
sift_f2_marks_add_granule_sub(SiftKeyMarksBuilder *b, const SiftKeySpec *spec, const uint16 *key_cols,
							  int time_col, const SiftColIn *gcols, int nrows)
{
	for (int f0 = 0; f0 < nrows; f0 += SIFT_KEY_SUBGRAN_ROWS)
	{
		const int	f1 = Min(f0 + SIFT_KEY_SUBGRAN_ROWS, nrows);
		SiftKeyVal	sfirst[SIFT_KEY_COLS_MAX],
					slast[SIFT_KEY_COLS_MAX];
		int64		tmin = PG_INT64_MAX,
					tmax = PG_INT64_MIN;

		for (int k = 0; k < spec->ncols; k++)
		{
			sfirst[k] = sift_f2_marks_cell_val(&gcols[key_cols[k]], f0);
			slast[k] = sift_f2_marks_cell_val(&gcols[key_cols[k]], f1 - 1);
		}
		if (time_col >= 0 && gcols[time_col].i != NULL)
		{
			const SiftColIn *tc = &gcols[time_col];

			for (int r = f0; r < f1; r++)
			{
				if (tc->isnull != NULL && tc->isnull[r])
					continue;
				if (tc->tag != NULL && tc->tag[r] != 0)
				{
					tmin = PG_INT64_MIN;
					tmax = PG_INT64_MAX;
					break;
				}
				if (tc->i[r] < tmin)
					tmin = tc->i[r];
				if (tc->i[r] > tmax)
					tmax = tc->i[r];
			}
		}
		sift_key_marks_add_sub(b, sfirst, slast, tmin, tmax);
	}
}

void
sift_f2_key_marks_add_granule(SiftF2KeyMarksStream *s, const SiftColIn *gcols, int nrows)
{
	SiftKeyVal	first[SIFT_KEY_COLS_MAX],
				last[SIFT_KEY_COLS_MAX];

	if (s == NULL || !s->ok || nrows <= 0)
		return;
	for (int k = 0; k < s->spec.ncols; k++)
		if (has_unorderable(&gcols[s->sort_cols[k]], nrows))
		{
			s->ok = false;
			return;
		}
	if (!granule_sorted(gcols, s->sort_cols, &s->spec, nrows))
	{
		s->ok = false;
		return;
	}
	for (int k = 0; k < s->spec.ncols; k++)
	{
		first[k] = cell_val(&gcols[s->sort_cols[k]], 0);
		last[k] = cell_val(&gcols[s->sort_cols[k]], nrows - 1);
	}
	if (s->have_prev && sift_key_tuple_cmp(&s->spec, s->prev, first) > 0)
	{
		s->ok = false;
		return;
	}
	if (s->subgran)
		sift_f2_marks_add_granule_sub(s->b, &s->spec, s->sort_cols, (int) s->sub_time_col - 1, gcols, nrows);
	sift_key_marks_add(s->b, first, last);
	for (int k = 0; k < s->spec.ncols; k++)
	{
		s->prev[k] = last[k];
		if (!last[k].isnull && (s->spec.cols[k].kind == SIFT_KK_TEXT || s->spec.cols[k].kind == SIFT_KK_UUID))
		{
			resetStringInfo(&s->prev_str[k]);
			if (last[k].len > 0)
				appendBinaryStringInfo(&s->prev_str[k], (const char *) last[k].p, last[k].len);
			s->prev[k].p = (const uint8 *) s->prev_str[k].data;
		}
	}
	s->have_prev = true;
}

void *
sift_f2_key_marks_finish(SiftF2KeyMarksStream *s, int ng, uint64 *len)
{
	void	   *blob;

	if (s == NULL)
		return NULL;
	blob = sift_key_marks_finish(s->b, len);
	if (!s->ok)
	{
		if (blob != NULL)
			pfree(blob);
		*len = 0;
		return NULL;
	}
	return sift_key_marks_sound(blob, *len, &s->spec, ng);
}

/* ---- the reader ---- */

typedef struct KeyMarksCache
{
	void	   *blob;
	SiftKeyMarks km;
} KeyMarksCache;

const SiftKeyMarks *
sift_part_key_marks(Relation rel, const SiftPart *cpart, const SiftF2Rel *f)
{
	SiftPart   *part = (SiftPart *) cpart;
	KeyMarksCache *cache;
	MemoryContext old;
	SiftKeySpec spec;
	uint64		len;
	const char *err;

	if (part->key_marks_read)
		return part->key_marks != NULL ? &((KeyMarksCache *) part->key_marks)->km : NULL;
	part->key_marks_read = true;
	if (sift_part_section(part, SEC_KEY_MARKS) == NULL || !sift_f2_rel_key_spec(f, &spec))
		return NULL;
	old = MemoryContextSwitchTo(GetMemoryChunkContext(part));
	cache = palloc0(sizeof(KeyMarksCache));
	cache->blob = sift_part_read_section(rel, part, SEC_KEY_MARKS, &len);
	MemoryContextSwitchTo(old);
	err = sift_key_marks_open(cache->blob, len, &spec, part->hdr.ngranules, &cache->km);
	if (err != NULL)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "%s.", err);
	part->key_marks = cache;
	return &cache->km;
}

/* ---- the plan of a scan ---- */

/* A constant of the predicate as a value of the key column */
static SiftKeyVal
key_val(int kind, const SiftColValue *v)
{
	SiftKeyVal	out = {.isnull = v->isnull};

	if (kind == SIFT_KK_FLOAT8 || kind == SIFT_KK_FLOAT4)
		out.f = v->v.f;
	else if (kind == SIFT_KK_TEXT || kind == SIFT_KK_UUID)
	{
		out.p = (const uint8 *) v->v.s;
		out.len = v->len;
	}
	else
		out.i = v->v.i;
	return out;
}

static int
key_op(SiftColOp op)
{
	switch (op)
	{
		case SIFT_COLOP_EQ:
			return SIFT_KOP_EQ;
		case SIFT_COLOP_LT:
			return SIFT_KOP_LT;
		case SIFT_COLOP_LE:
			return SIFT_KOP_LE;
		case SIFT_COLOP_GT:
			return SIFT_KOP_GT;
		case SIFT_COLOP_GE:
			return SIFT_KOP_GE;
		case SIFT_COLOP_IN:
			return SIFT_KOP_IN;
		case SIFT_COLOP_PREFIX:
			return SIFT_KOP_PREFIX;
		case SIFT_COLOP_ISNULL:
			return SIFT_KOP_ISNULL;
		case SIFT_COLOP_NOTNULL:
			return SIFT_KOP_NOTNULL;
		default:
			return 0;
	}
}

void
sift_f2_key_plan(const SiftF2Rel *f, const SiftColDef *cols, const SiftColPred *preds, int npreds, SiftF2KeySet *keys, SiftKeyPlan *plan)
{
	SiftKeySpec spec;
	SiftKeyPred *kp;
	SiftKeyVal *vals;
	int			nkp = 0,
				nvals = 0,
				total = 0;

	*plan = (SiftKeyPlan) {.state = SIFT_KEY_PLAN_FULL};
	if (!sift_f2_rel_key_spec(f, &spec))
		return;
	for (int i = 0; i < npreds; i++)
		if (keys->n_in_vals == 0 || preds[i].col != f->key_cols[0])
			total += preds[i].nvals;
	kp = palloc(Max(npreds, 1) * sizeof(SiftKeyPred));
	/* check-memory: allow the values are the constants of the predicates of one query */
	vals = palloc(Max(total, 1) * sizeof(SiftKeyVal));
	for (int i = 0; i < npreds; i++)
	{
		const SiftColPred *p = &preds[i];
		int			col = -1,
					op = key_op(p->op);
		bool		nan = f->hints[p->col] == SIFT_CHINT_NUM64 && sift_f2_nan_passes(p->op);

		for (int k = 0; k < spec.ncols; k++)
			if (f->key_cols[k] == p->col)
				col = k;
		if (col < 0 || (col == 0 && keys->n_in_vals > 0) || op == 0 || sift_f2_undecided(&cols[p->col], p))
			continue;
		for (int j = 0; j < p->nvals; j++)
			vals[nvals + j] = key_val(spec.cols[col].kind, &p->vals[j]);
		kp[nkp++] = (SiftKeyPred) {.col = col,.op = op,.nan = nan,.nvals = p->nvals,.vals = &vals[nvals]};
		nvals += p->nvals;
	}
	if (keys->n_in_vals > 0)
		sift_key_plan_build_in(&spec, kp, nkp, keys->in_vals, keys->n_in_vals, plan);
	else
		sift_key_plan_build(&spec, kp, nkp, plan);
	keys->nbound_keys = Min(sift_spec_int_keys(&f->spec), SIFT_BOUND_COMPS);
	if (keys->nbound_keys > 1 && (plan->prefix_cols > 1 || (plan->prefix_cols == 1 && plan->range_col)))
	{
		keys->bound_plan = plan;
		memcpy(keys->bound_flags, f->spec.sort_flags, keys->nbound_keys);
	}
	pfree(kp);
	pfree(vals);
}

/* ---- the statistics ---- */

static bool
same_val(SiftCellKind kind, const SiftKeyVal *a, const SiftKeyVal *b)
{
	if (kind == SIFT_CELL_STR)
		return a->len == b->len && (a->len == 0 || memcmp(a->p, b->p, a->len) == 0);
	return kind == SIFT_CELL_INT ? a->i == b->i : memcmp(&a->f, &b->f, sizeof(a->f)) == 0;
}

/* A value equal to the one before it adds nothing to the sketch: a run of a sorted or clustered column is hashed once */
void
sift_f2_col_stats_granule(SiftColStatsBuilder *b, int c, const SiftColIn *col, int nrows, uint32 nnull, const SiftChunkRef *ref, const SiftDictEnc *dict)
{
	SiftNdvSketch *ndv = sift_col_stats_ndv(b, c);
	SiftKeyVal	last = {.isnull = true};

	sift_col_stats_granule(b, c, nrows, nnull, ref->len, ref->enc, (uint8) sift_f2_codec_class(ref));
	if (dict != NULL)
		return;
	for (int r = 0; r < nrows; r++)
	{
		SiftKeyVal	v = cell_val(col, r);
		int64		bits;

		if (v.isnull || (!last.isnull && same_val(col->kind, &last, &v)))
			continue;
		last = v;
		memcpy(&bits, &v.f, sizeof(bits));
		if (col->kind == SIFT_CELL_STR)
			sift_ndv_add_bytes(ndv, v.p, v.len);
		else
			sift_ndv_add_i64(ndv, col->kind == SIFT_CELL_INT ? v.i : bits);
	}
}

void
sift_f2_mstats_granule(SiftMStatsBuilder *mb, const SiftColIn *cols, int nc, int nrows)
{
	int			joint_a[SIFT_MSTATS_JOINT_MAX];
	int			joint_b[SIFT_MSTATS_JOINT_MAX];
	int			nj = 0;

	if (mb == NULL || cols == NULL || nc <= 0 || nrows <= 0)
		return;
	for (int c = 0; c < nc; c++)
	{
		const SiftColIn *col = &cols[c];
		SiftKeyVal	run = {.isnull = true};
		uint64		run_len = 0;

		if (col->group1 > 0 || (col->kind != SIFT_CELL_INT && col->kind != SIFT_CELL_STR))
			continue;
		for (int r = 0; r < nrows; r++)
		{
			SiftKeyVal	v = cell_val(col, r);

			if (v.isnull)
				continue;
			if (!run.isnull && same_val(col->kind, &run, &v))
			{
				run_len++;
				continue;
			}
			if (run_len > 0)
			{
				if (col->kind == SIFT_CELL_STR)
					sift_mstats_add_str(mb, c, run.p, run.len, run_len);
				else
					sift_mstats_add_int(mb, c, run.i, run_len);
			}
			run = v;
			run_len = 1;
		}
		if (run_len > 0)
		{
			if (col->kind == SIFT_CELL_STR)
				sift_mstats_add_str(mb, c, run.p, run.len, run_len);
			else
				sift_mstats_add_int(mb, c, run.i, run_len);
		}
	}
	/* Collect up to SIFT_MSTATS_JOINT_MAX adjacent scalar column pairs for joint NDV sketches */
	for (int c = 0; c + 1 < nc && nj < SIFT_MSTATS_JOINT_MAX; c++)
		if (cols[c].group1 == 0 && (cols[c].kind == SIFT_CELL_INT || cols[c].kind == SIFT_CELL_STR))
		{
			for (int d = c + 1; d < nc && nj < SIFT_MSTATS_JOINT_MAX; d++)
				if (cols[d].group1 == 0 && (cols[d].kind == SIFT_CELL_INT || cols[d].kind == SIFT_CELL_STR))
				{
					joint_a[nj] = c;
					joint_b[nj] = d;
					nj++;
					break;
				}
		}
	for (int j = 0; j < nj; j++)
	{
		const SiftColIn *ca = &cols[joint_a[j]];
		const SiftColIn *cb = &cols[joint_b[j]];

		for (int r = 0; r < nrows; r++)
		{
			SiftKeyVal	va = cell_val(ca, r);
			SiftKeyVal	vb = cell_val(cb, r);
			uint64		ha,
						hb;

			if (va.isnull || vb.isnull)
				continue;
			ha = ca->kind == SIFT_CELL_STR ? sift_mstats_hash_bytes(va.p, va.len) : sift_mstats_hash_i64(va.i);
			hb = cb->kind == SIFT_CELL_STR ? sift_mstats_hash_bytes(vb.p, vb.len) : sift_mstats_hash_i64(vb.i);
			sift_mstats_add_joint_hashes(mb, joint_a[j], joint_b[j], ha, hb);
		}
	}
}

/* The values of column c a part holds, as the codes of its dictionary seen set: the same sketch hashing each of them per row would make */
void
sift_f2_col_stats_codes(SiftColStatsBuilder *b, int c, const SiftDictEnc *dict, const uint64 *seen)
{
	SiftNdvSketch *ndv = sift_col_stats_ndv(b, c);

	for (uint32 i = 0; i < dict->n; i++)
		if (seen[i >> 6] & (UINT64CONST(1) << (i & 63)))
			sift_ndv_add_bytes(ndv, dict->p[i], dict->len[i]);
}

void *
sift_f2_col_stats_finish(SiftColStatsBuilder *b, int nc, SiftDictEnc *const *dicts, uint32 ng, uint64 *len)
{
	for (int c = 0; dicts != NULL && c < nc; c++)
		if (dicts[c] != NULL)
		{
			const SiftDictEnc *dict = dicts[c];
			SiftNdvSketch *ndv = sift_col_stats_ndv(b, c);

			for (uint32 i = 0; i < dict->n; i++)
				sift_ndv_add_bytes(ndv, dict->p[i], dict->len[i]);
			sift_col_stats_set_ndv_exact(b, c, dict->n);
		}
	return sift_col_stats_finish(b, ng, len);
}

bool
sift_part_col_stats(Relation rel, const SiftPart *part, SiftColStats *cs)
{
	uint64		len;
	void	   *blob;
	const char *err;

	if (sift_part_section(part, SEC_COL_STATS) == NULL)
		return false;
	blob = sift_part_read_section(rel, part, SEC_COL_STATS, &len);
	err = sift_col_stats_open(blob, len, part->hdr.ncols, part->hdr.ngranules, cs);
	if (err != NULL)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "%s.", err);
	return true;
}

/* ---- the parts of a join ---- */

void
sift_f2_marks_join(Relation rel, SiftPart *const *src, int n, SiftSecInput *secs, int *nsec, uint8 *ext_flags)
{
	const void **mblobs = palloc0(n * sizeof(void *));
	uint64	   *mlens = palloc0(n * sizeof(uint64));
	int			mhave = 0;

	for (int i = 0; i < n; i++)
	{
		mblobs[i] = sift_part_read_section(rel, src[i], SEC_MERGEABLE_STATS, &mlens[i]);
		mhave += mblobs[i] != NULL;
	}
	if (mhave == n)
	{
		uint64		mlen = 0;
		void	   *mjoined = sift_mstats_merge(mblobs, mlens, n, &mlen);

		if (mjoined != NULL)
			sift_part_add_section(secs, nsec, SEC_MERGEABLE_STATS, 0, mjoined, mlen, false);
	}

	{
		static const uint16 tags[3] = {SEC_KEY_MARKS, SEC_COL_STATS, SEC_TIME_DAYMASK};
		static const uint8 flags[3] = {SIFT_PART_EXT_KEY_MARKS, SIFT_PART_EXT_COL_STATS, 0};

		for (int t = 0; t < 3; t++)
		{
			const void **blobs = palloc(n * sizeof(void *));
			uint64	   *lens = palloc(n * sizeof(uint64));
			void	   *joined = NULL;
			uint64		len = 0;
			int			have = 0;

			for (int i = 0; i < n; i++)
			{
				blobs[i] = sift_part_read_section(rel, src[i], tags[t], &lens[i]);
				have += blobs[i] != NULL;
			}
			if (have == n)
				joined = t == 0 ? sift_key_marks_concat(blobs, lens, n, &len) :
					t == 1 ? sift_col_stats_merge_with_mstats(blobs, lens, mhave == n ? mblobs : NULL, mhave == n ? mlens : NULL, n, &len) :
					sift_daymask_concat(blobs, lens, n, &len);
			if (joined != NULL)
			{
				sift_part_add_section(secs, nsec, tags[t], 0, joined, len, false);
				*ext_flags |= flags[t];
			}
			for (int i = 0; i < n; i++)
				if (blobs[i] != NULL)
					pfree((void *) blobs[i]);
			pfree(blobs);
			pfree(lens);
		}
	}

	for (int i = 0; i < n; i++)
		if (mblobs[i] != NULL)
			pfree((void *) mblobs[i]);
	pfree(mblobs);
	pfree(mlens);
}

/* ---- the first order of the predicates ---- */

static SiftCostClass
cost_class(uint16 enc)
{
	switch (enc)
	{
		case SIFT_CENC_ALL_NULL:
		case SIFT_CENC_INT_CONST:
		case SIFT_CENC_KEY_PRESENT:
			return SIFT_CC_CONST;
		case SIFT_CENC_BOOL_BITS:
			return SIFT_CC_BOOL_BITS;
		case SIFT_CENC_RLE:
			return SIFT_CC_RLE;
		case SIFT_CENC_DICT_CODE:
		case SIFT_CENC_INT_FOR:
			return SIFT_CC_DICT_BITSET;
		case SIFT_CENC_INT_DELTA:
			return SIFT_CC_DELTA;
		case SIFT_CENC_STR_FSST:
			return SIFT_CC_FSST;
		case SIFT_CENC_STR_INLINE:
		case SIFT_CENC_STR_BLOCK:
		case SIFT_CENC_STR_VIEW:
		case SIFT_CENC_STR_PROMO:
			return SIFT_CC_STR_BLOCK;
		default:
			return SIFT_CC_NUM64;
	}
}

void
sift_f2_seed_filter(Relation rel, const SiftPart *part, const SiftPartDesc *d, const SiftColPred *preds, int npreds, SiftAdaptiveFilter *af)
{
	SiftColStats cs;
	SiftConjunctInit *init;
	int			n = npreds;

	af->io_cold = sift_lf_part_is_cold(d->level, d->ext_flags);
	if (af->granules_seen > 0 || n == 0 || !sift_part_col_stats(rel, part, &cs))
		return;
	init = palloc(n * sizeof(*init));
	for (int k = 0; k < n; k++)
	{
		SiftPartColStat st = sift_col_stats_get(&cs, preds[k].col);
		uint64		nulls = sift_col_stats_nulls(&cs, preds[k].col);

		init[k] = (SiftConjunctInit) {.col = preds[k].col,.barrier_group = af->st[k].barrier_group,
			.pass_prior = sift_col_stats_pass_prior(&st, part->hdr.nrows, nulls, sift_pred_prior(preds[k].op).shape, preds[k].nvals),
			.cpu_ns_row = Max(af->st[k].cpu, sift_cost_class_ns(cost_class(st.dominant_enc))),.io_bytes_row = sift_col_stats_bytes_per_row(&st, part->hdr.nrows)};
	}
	sift_afilt_reset(af, init, af->io_cold);
	pfree(init);
}

/*
 * col/rowbuf.c - rows in memory, columnar (col/rowbuf.h).
 *
 * A column of the rows has a value for each row. A column of elements (SiftPartSpec.parent) has one for each element of the arrays of the rows, in the order of the rows: the column of the
 * lengths of those arrays keeps where the elements of each row start (estart), so a row is its cells and the elements estart[r] .. estart[r + 1] - 1 of its group.
 */
#include "core/memtrack.h"
#include "core/host.h"

#include "col/f2/store/schema.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/range.h"

/* What one value of a column of this kind holds in the arrays of the buffer: its null flag, tag and the value, or the address and length of the string (its bytes are counted when it is added) */
static uint32
value_slot_bytes(SiftCellKind kind)
{
	return 2 + (kind == SIFT_CELL_INT || kind == SIFT_CELL_F8 ? 8 : 12);
}

/* The columns of elements of each group, in one counting pass: a row is then walked as its groups and the children of each, not as every column for every group */
static void
build_groups(SiftRowBuf *rb)
{
	int16	   *group_of = palloc(rb->ncols * sizeof(int16));
	int16	   *next = palloc((rb->ncols + 1) * sizeof(int16));

	rb->groups = MemoryContextAlloc(rb->cx, rb->ncols * sizeof(int16));
	rb->child_off = MemoryContextAllocZero(rb->cx, (rb->ncols + 1) * sizeof(int16));
	rb->children = MemoryContextAlloc(rb->cx, rb->ncols * sizeof(int16));
	for (int g = 0; g < rb->ncols; g++)
	{
		group_of[g] = -1;
		if (sift_rowbuf_is_group(rb, g))
		{
			group_of[g] = (int16) rb->ngroups;
			rb->groups[rb->ngroups++] = g;
		}
	}
	for (int c = 0; c < rb->ncols; c++)
		if (rb->parent[c] >= 0 && group_of[rb->parent[c]] >= 0)
			rb->child_off[group_of[rb->parent[c]] + 1]++;
	for (int gi = 0; gi < rb->ngroups; gi++)
		rb->child_off[gi + 1] += rb->child_off[gi];
	memcpy(next, rb->child_off, (rb->ngroups + 1) * sizeof(int16));
	for (int c = 0; c < rb->ncols; c++)
		if (rb->parent[c] >= 0 && group_of[rb->parent[c]] >= 0)
			rb->children[next[group_of[rb->parent[c]]]++] = c;
	pfree(group_of);
	pfree(next);
}

SiftRowBuf *
sift_rowbuf_new(const SiftPartSpec *spec)
{
	return sift_rowbuf_new_named(spec, "sift row buffer");
}

SiftRowBuf *
sift_rowbuf_new_named(const SiftPartSpec *spec, const char *name)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, name);
	SiftRowBuf *rb = MemoryContextAllocZero(cx, sizeof(SiftRowBuf));
	int			ncols = spec->ncols;
	rb->cx = cx;
	sift_str_arena_init(&rb->strs, cx);
	rb->ncols = ncols;
	rb->row_slot_bytes = sizeof(uint64) + 3 * sizeof(uint32) + SIFT_BOUND_BYTES;
	if (ncols == 0)
		return rb;
	rb->kinds = MemoryContextAlloc(cx, ncols * sizeof(SiftCellKind));
	memcpy(rb->kinds, spec->kinds, ncols * sizeof(SiftCellKind));
	rb->i = MemoryContextAllocZero(cx, ncols * sizeof(int64 *));
	rb->f = MemoryContextAllocZero(cx, ncols * sizeof(double *));
	rb->s = MemoryContextAllocZero(cx, ncols * sizeof(char **));
	rb->slen = MemoryContextAllocZero(cx, ncols * sizeof(uint32 *));
	rb->isnull = MemoryContextAllocZero(cx, ncols * sizeof(bool *));
	rb->tag = MemoryContextAllocZero(cx, ncols * sizeof(uint8 *));
	rb->xpay = MemoryContextAllocZero(cx, ncols * sizeof(char **));
	rb->xplen = MemoryContextAllocZero(cx, ncols * sizeof(uint32 *));
	if (spec->parent != NULL)
	{
		rb->parent = MemoryContextAlloc(cx, ncols * sizeof(int16));
		memcpy(rb->parent, spec->parent, ncols * sizeof(int16));
		rb->estart = MemoryContextAllocZero(cx, ncols * sizeof(uint32 *));
		rb->nelem = MemoryContextAllocZero(cx, ncols * sizeof(uint32));
		rb->ecap = MemoryContextAllocZero(cx, ncols * sizeof(uint32));
		for (int c = 0; c < ncols; c++)
			if (rb->parent[c] >= 0)
				rb->estart[rb->parent[c]] = MemoryContextAllocZero(cx, 2 * sizeof(uint32));
		build_groups(rb);
	}
	for (int c = 0; c < ncols; c++)
		if (!sift_rowbuf_is_child(rb, c))
			rb->row_slot_bytes += value_slot_bytes(rb->kinds[c]) + (sift_rowbuf_is_group(rb, c) ? sizeof(uint32) : 0);
	return rb;
}

/* Arrays that are allocated when first needed are zero from there on */
static void
grow_zero(SiftRowBuf *rb, void **arr, size_t esz, size_t oldn, size_t newn)
{
	/* check-memory: allow bounded by ROWBUF_MAX_ROWS / ROWBUF_MAX_ELEMS and caller flush budgets */
	*arr = *arr == NULL ? MemoryContextAllocHuge(rb->cx, newn * esz) : repalloc_huge(*arr, newn * esz);
	memset((char *) *arr + oldn * esz, 0, (newn - oldn) * esz);
}

static void *
grow_huge(MemoryContext cx, void *arr, size_t bytes)
{
	/* check-memory: allow bounded by ROWBUF_MAX_ROWS / ROWBUF_MAX_ELEMS and caller flush budgets */
	return arr == NULL ? memset(MemoryContextAllocHuge(cx, bytes), 0, bytes) : repalloc_huge(arr, bytes);
}

#define GROW(arr, oldmax, newmax) \
	((arr) = grow_huge(rb->cx, (arr), (size_t) (newmax) * sizeof(*(arr))))

/* Room for `newn` values in the arrays of column c (they held `oldn`) */
static void
grow_column(SiftRowBuf *rb, int c, size_t oldn, size_t newn)
{
	GROW(rb->isnull[c], oldn, newn);
	GROW(rb->tag[c], oldn, newn);
	if (rb->kinds[c] == SIFT_CELL_INT)
		GROW(rb->i[c], oldn, newn);
	else if (rb->kinds[c] == SIFT_CELL_F8)
		GROW(rb->f[c], oldn, newn);
	else
	{
		GROW(rb->s[c], oldn, newn);
		GROW(rb->slen[c], oldn, newn);
	}
	if (rb->xpay[c] != NULL)
	{
		grow_zero(rb, (void **) &rb->xpay[c], sizeof(char *), oldn, newn);
		grow_zero(rb, (void **) &rb->xplen[c], sizeof(uint32), oldn, newn);
	}
}

static void
over_capacity(const char *what, uint64 max)
{
	ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: a row buffer holds at most %llu %s", (unsigned long long) max, what),
					errhint("Lower maintenance_work_mem or work_mem, so that the rows are written in smaller parts.")));
}

static void
reserve(SiftRowBuf *rb, int extra)
{
	int64		max_rows = sift_rowbuf_row_cap();
	int64		need = (int64) rb->n + extra;
	size_t		newmax;

	if (need <= rb->max)
		return;
	if (need > max_rows)
		over_capacity("rows", (uint64) max_rows);
	newmax = (size_t) Min(Max(Max(64, (int64) rb->max + rb->max / 4), need), max_rows);
	GROW(rb->tid, rb->max, newmax);
	GROW(rb->xmin, rb->max, newmax);
	GROW(rb->cmin, rb->max, newmax);
	GROW(rb->subxid, rb->max, newmax);
	GROW(rb->keys, rb->max, newmax);
	for (int c = 0; c < rb->ncols; c++)
	{
		if (sift_rowbuf_is_child(rb, c))
			continue;
		grow_column(rb, c, rb->max, newmax);
		if (sift_rowbuf_is_group(rb, c))
			/* check-memory: allow bounded by ROWBUF_MAX_ROWS and caller flush budgets */
			rb->estart[c] = repalloc_huge(rb->estart[c], (newmax + 1) * sizeof(uint32));
	}
	rb->mem_bytes += (uint64) (newmax - (size_t) rb->max) * rb->row_slot_bytes;
	rb->max = (int) newmax;
}

static void
reserve_elems(SiftRowBuf *rb, int c, uint64 need)
{
	const uint64 max_elems = sift_rowbuf_elem_cap();
	const uint32 oldcap = rb->ecap[c];
	size_t newcap;

	if (need <= oldcap)
		return;
	if (need > max_elems)
		over_capacity("elements of a group", max_elems);
	newcap = (size_t) Min(Max(Max(64, (uint64) oldcap + oldcap / 4), need), max_elems);
	grow_column(rb, c, oldcap, newcap);
	rb->mem_bytes += (uint64) (newcap - oldcap) * value_slot_bytes(rb->kinds[c]);
	rb->ecap[c] = (uint32) newcap;
}

void
sift_rowbuf_reserve_child(SiftRowBuf *rb, int c, uint32 extra)
{
	reserve_elems(rb, c, (uint64) rb->nelem[rb->parent[c]] + extra);
}

static uint32
column_cap(const SiftRowBuf *rb, int c)
{
	return sift_rowbuf_is_child(rb, c) ? rb->ecap[c] : (uint32) rb->max;
}

static void
set_payload(SiftRowBuf *rb, int idx, int c, const SiftCell *cell)
{
	if (cell->xplen > 0)
	{
		char	   *copy = MemoryContextAlloc(rb->cx, cell->xplen);

		if (rb->xpay[c] == NULL)
		{
			grow_zero(rb, (void **) &rb->xpay[c], sizeof(char *), 0, column_cap(rb, c));
			grow_zero(rb, (void **) &rb->xplen[c], sizeof(uint32), 0, column_cap(rb, c));
		}
		memcpy(copy, cell->xp, cell->xplen);
		rb->xpay[c][idx] = copy;
		rb->xplen[c][idx] = cell->xplen;
		rb->mem_bytes += cell->xplen;
	}
	else if (rb->xpay[c] != NULL)
	{
		rb->xpay[c][idx] = NULL;
		rb->xplen[c][idx] = 0;
	}
}

static inline void
set_int(SiftRowBuf *rb, int idx, int c, const SiftCell *cell)
{
	rb->i[c][idx] = cell->isnull ? 0 : cell->i;
}

static inline void
set_f8(SiftRowBuf *rb, int idx, int c, const SiftCell *cell)
{
	rb->f[c][idx] = cell->isnull ? 0 : cell->f;
}

static inline void
set_str(SiftRowBuf *rb, int idx, int c, const SiftCell *cell)
{
	if (cell->isnull)
	{
		rb->s[c][idx] = NULL;
		rb->slen[c][idx] = 0;
		return;
	}
	rb->s[c][idx] = sift_str_arena_copy(&rb->strs, cell->s, cell->slen);
	rb->slen[c][idx] = cell->slen;
	rb->mem_bytes += cell->slen + 1;
}

/* Value idx of column c: a row, or an element of the arrays of a column of elements */
static void
set_cell(SiftRowBuf *rb, int idx, int c, const SiftCell *cell)
{
	rb->isnull[c][idx] = cell->isnull;
	rb->tag[c][idx] = cell->tag;
	switch (rb->kinds[c])
	{
		case SIFT_CELL_INT:
			set_int(rb, idx, c, cell);
			break;
		case SIFT_CELL_F8:
			set_f8(rb, idx, c, cell);
			break;
		default:
			set_str(rb, idx, c, cell);
	}
	if (cell->xplen > 0 || rb->xpay[c] != NULL)
		set_payload(rb, idx, c, cell);
}

SiftCell
sift_rowbuf_cell(const SiftRowBuf *rb, int c, int idx)
{
	SiftCell	cell = {.isnull = rb->isnull[c][idx],.tag = rb->tag[c][idx]};

	if (rb->kinds[c] == SIFT_CELL_INT)
		cell.i = rb->i[c][idx];
	else if (rb->kinds[c] == SIFT_CELL_F8)
		cell.f = rb->f[c][idx];
	else
	{
		cell.s = rb->s[c][idx];
		cell.slen = rb->slen[c][idx];
	}
	if (rb->xpay[c] != NULL)
	{
		cell.xp = rb->xpay[c][idx];
		cell.xplen = rb->xplen[c][idx];
	}
	return cell;
}

static void
row_begin(SiftRowBuf *rb, uint64 tid, uint32 xmin, uint32 cmin, SubTransactionId subxid, const uint8 *key)
{
	reserve(rb, 1);
	rb->tid[rb->n] = tid;
	rb->xmin[rb->n] = xmin;
	rb->cmin[rb->n] = cmin;
	rb->subxid[rb->n] = subxid;
	if (key != NULL)
		memcpy(rb->keys[rb->n], key, SIFT_BOUND_BYTES);
	else
		memset(rb->keys[rb->n], 0, SIFT_BOUND_BYTES);
}

/* The elements of the row being added to the group groups[gi]: cnt of them start where the elements of the rows before end */
static void
group_begin(SiftRowBuf *rb, int gi, uint32 cnt)
{
	rb->estart[rb->groups[gi]][rb->n] = rb->nelem[rb->groups[gi]];
	for (int k = rb->child_off[gi]; k < rb->child_off[gi + 1]; k++)
		sift_rowbuf_reserve_child(rb, rb->children[k], cnt);
}

static void
group_end(SiftRowBuf *rb, int gi, uint32 cnt)
{
	int			g = rb->groups[gi];

	rb->nelem[g] += cnt;
	rb->estart[g][rb->n + 1] = rb->nelem[g];
}

void
sift_rowbuf_add(SiftRowBuf *rb, uint64 tid, uint32 xmin, uint32 cmin, SubTransactionId subxid, const uint8 *key, const SiftCell *cells, const SiftCell *const *elem)
{
	row_begin(rb, tid, xmin, cmin, subxid, key);
	for (int c = 0; c < rb->ncols; c++)
		if (!sift_rowbuf_is_child(rb, c))
			set_cell(rb, rb->n, c, &cells[c]);
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		int			g = rb->groups[gi];
		uint32		cnt = cells[g].isnull ? 0 : (uint32) cells[g].i;

		group_begin(rb, gi, cnt);
		for (int k = rb->child_off[gi]; k < rb->child_off[gi + 1]; k++)
			for (uint32 j = 0; j < cnt; j++)
				set_cell(rb, rb->nelem[g] + j, rb->children[k], &elem[rb->children[k]][j]);
		group_end(rb, gi, cnt);
	}
	rb->n++;
}

/* MEM[MEM-COL-06]: rowbuf copy_row scratch (zero per-row palloc; direct col-to-col copy) */
void
sift_rowbuf_copy_row(SiftRowBuf *dst, const SiftRowBuf *src, int r, uint32 xmin, uint32 cmin, SubTransactionId subxid)
{
	row_begin(dst, src->tid[r], xmin, cmin, subxid, src->keys[r]);
	for (int c = 0; c < dst->ncols; c++)
		if (!sift_rowbuf_is_child(dst, c))
		{
			SiftCell	cell = sift_rowbuf_cell(src, c, r);

			set_cell(dst, dst->n, c, &cell);
		}
	for (int gi = 0; gi < dst->ngroups; gi++)
	{
		int			g = dst->groups[gi];
		uint32		first = src->estart[g][r],
					cnt = src->estart[g][r + 1] - first;

		group_begin(dst, gi, cnt);
		for (int k = dst->child_off[gi]; k < dst->child_off[gi + 1]; k++)
			for (uint32 j = 0; j < cnt; j++)
			{
				SiftCell	cell = sift_rowbuf_cell(src, dst->children[k], first + j);

				set_cell(dst, dst->nelem[g] + j, dst->children[k], &cell);
			}
		group_end(dst, gi, cnt);
	}
	dst->n++;
}

static void
pack_row_key(const SiftPartSpec *spec, const SiftCell *cells, const uint64 *tid, uint8 *key)
{
	SiftBound	b;
	bool		pushed = true;
	int			ncomp = Min(sift_spec_int_keys(spec), SIFT_BOUND_COMPS);

	if (spec->nsort == 0)
	{
		memset(key, 0, SIFT_BOUND_BYTES);
		return;
	}
	sift_bound_clear(&b);
	for (int k = 0; k < ncomp && pushed; k++)
	{
		const SiftCell *c = &cells[spec->sort_cols[k]];

		pushed = c->isnull ? sift_bound_push_key_null(&b, spec->sort_flags[k]) : sift_bound_push_key_i64(&b, c->i, spec->sort_flags[k]);
	}
	pushed = pushed && (tid == NULL || ncomp < spec->nsort || sift_bound_push_tid(&b, *tid));
	SIFT_INVARIANT(pushed, "the bound of a row holds its leading integer key columns, at most SIFT_BOUND_COMPS, and, with no more, its address");
	sift_bound_pack(&b, key);
}

void
sift_row_key(const SiftPartSpec *spec, const SiftCell *cells, uint64 tid, uint8 *key)
{
	pack_row_key(spec, cells, &tid, key);
}

void
sift_row_key_prefix(const SiftPartSpec *spec, const SiftCell *cells, uint8 *key)
{
	pack_row_key(spec, cells, NULL, key);
}

void
sift_rowbuf_set_tid(SiftRowBuf *rb, int r, uint64 tid)
{
	SiftBound	b;

	rb->tid[r] = tid;
	if (sift_bound_unpack(rb->keys[r], &b) && sift_bound_set_tid(&b, tid))
		sift_bound_pack(&b, rb->keys[r]);
}

void
sift_rowbuf_add_granule(SiftRowBuf *rb, const SiftGranuleView *v, const SiftRowVer *vers, const SiftPartSpec *spec, const SiftCodeMap *code_map)
{
	sift_rowbuf_add_granule_mapped(rb, v, vers, spec, code_map, NULL, 0, v->hdr->nrows);
}

/* The numerics of chunk pc of n rows written as scaled integers, for a column that now keeps numeric values: a NaN keeps its datum in the payload of its exception */
static void
widen_num64(const SiftGranuleView *v, int pc, int scale, int n, int from, int to, bool *nv, uint8 *tv, SiftStrCell *sv)
{
	int64	   *iv = palloc(Max(n, 1) * sizeof(int64));

	sift_granule_ints(v, pc, iv, nv);
	for (int r = from; r < to; r++)
	{
		uint32		len = 0;
		const char *p = tv[r] != 0 ? sift_granule_exc_payload(v, pc, r, &len) : NULL;

		if (p == NULL && !nv[r])
		{
			Datum		d = sift_f2_num64_datum(iv[r], (uint8) scale);

			p = DatumGetPointer(d);
			len = VARSIZE_ANY(p);
		}
		sv[r - from] = (SiftStrCell) {.p = p,.len = len,.isnull = p == NULL};
		tv[r] = 0;
	}
	pfree(iv);
}

/* One column of a granule decoded alone: the flags, tags and the values of its kind (the dictionary codes through code_map, the numerics widened for a remapped column) */
typedef struct DecodedCol
{
	bool	   *nv;
	uint8	   *tv;
	int64	   *iv;
	double	   *fv;
	SiftStrCell *sv;
} DecodedCol;

static DecodedCol
decode_column(const SiftRowBuf *rb, const SiftGranuleView *v, int c, int pc, int from, int to, const SiftCodeMap *code_map, const SiftColRemap *remap)
{
	int			len = sift_granule_chunk_len(v, pc);
	DecodedCol	d = {.nv = palloc(Max(len, 1) * sizeof(bool)),.tv = palloc(Max(len, 1))};

	sift_granule_tags(v, pc, d.tv);
	if (remap != NULL && remap->num64_scale != NULL && remap->num64_scale[c] >= 0)
	{
		d.sv = palloc(Max(to - from, 1) * sizeof(SiftStrCell));
		widen_num64(v, pc, remap->num64_scale[c], len, from, to, d.nv, d.tv, d.sv);
	}
	else if (rb->kinds[c] == SIFT_CELL_INT)
	{
		d.iv = palloc(Max(len, 1) * sizeof(int64));
		if (code_map != NULL && code_map[c].to != NULL)
			sift_granule_dict_codes(v, pc, code_map[c].to, code_map[c].n, d.iv, d.nv);
		else
			sift_granule_ints(v, pc, d.iv, d.nv);
	}
	else if (rb->kinds[c] == SIFT_CELL_F8)
	{
		d.fv = palloc(Max(len, 1) * sizeof(double));
		sift_granule_f8(v, pc, d.fv, d.nv);
	}
	else
	{
		d.sv = palloc(Max(to - from, 1) * sizeof(SiftStrCell));
		sift_granule_strs_range(v, pc, from, to, d.sv);
	}
	return d;
}

/* Values [from, to) of the decoded column as the values dst.. of column c of the buffer */
static void
store_decoded(SiftRowBuf *rb, int c, int dst, int from, int to, const SiftGranuleView *v, int pc, const DecodedCol *d)
{
	for (int at = from; at < to; at++)
	{
		SiftCell	cell = {.tag = d->tv[at]};

		if (rb->kinds[c] == SIFT_CELL_STR)
		{
			cell.isnull = d->sv[at - from].isnull;
			cell.s = d->sv[at - from].p;
			cell.slen = d->sv[at - from].len;
		}
		else
		{
			cell.isnull = d->nv[at];
			cell.i = d->iv ? d->iv[at] : 0;
			cell.f = d->fv ? d->fv[at] : 0;
		}
		if (cell.tag != 0)
			cell.xp = sift_granule_exc_payload(v, pc, at, &cell.xplen);
		set_cell(rb, dst + at - from, c, &cell);
	}
}

/* Where the elements of each row of a column of lengths start among those of the granule */
static uint32 *
element_starts(MemoryContext cx, const DecodedCol *d, int n)
{
	uint32	   *first = MemoryContextAlloc(cx, (n + 1) * sizeof(uint32));

	first[0] = 0;
	for (int r = 0; r < n; r++)
		first[r + 1] = first[r] + (d->nv[r] ? 0 : (uint32) d->iv[r]);
	return first;
}

/* One cell for positions [at, at + cnt) of column c: a column (or an element column) the part lacks, or one want leaves out */
static void
fill_range(SiftRowBuf *rb, int c, uint32 at, uint32 cnt, const SiftCell *cell)
{
	for (uint32 i = 0; i < cnt; i++)
		set_cell(rb, at + i, c, cell);
}

/*
 * Rows [r0, r1) of the granule appended to the buffer, a column at a time: only the values of the column being stored are decoded, so what a granule holds in memory beside the buffer is its
 * widest column and not all of them. A missing column uses its default. The projection omits unrequested groups and element columns.
 */
static void
add_granule_rows(SiftRowBuf *rb, const SiftGranuleView *v, const SiftRowVer *vers, const SiftPartSpec *spec, const SiftCodeMap *code_map, const SiftColRemap *remap, int r0, int r1, const bool *want)
{
	static const SiftCell null_cell = {.isnull = true};
	MemoryContext tmp = sift_mem_allocset_create(CurrentMemoryContext, "sift granule rows");
	MemoryContext old = MemoryContextSwitchTo(tmp);
	MemoryContext col_cx = sift_mem_allocset_create(tmp, "sift granule column");
	int			n = v->hdr->nrows,
				cnt = r1 - r0,
				base = rb->n;
	uint64	   *tids = palloc(n * sizeof(uint64));
	SiftCell   *cells = palloc0(rb->ncols * sizeof(SiftCell));
	uint32	  **first = palloc0(rb->ncols * sizeof(uint32 *));

	SIFT_INVARIANT(remap == NULL || remap->ncols == rb->ncols, "a part is remapped only for a table, whose columns are those of the rows");
	reserve(rb, cnt);
	sift_granule_tids(v, tids);
	for (int r = r0; r < r1; r++)
	{
		rb->tid[base + r - r0] = tids[r];
		rb->xmin[base + r - r0] = vers ? vers[r].xmin : FrozenTransactionId;
		rb->cmin[base + r - r0] = vers ? vers[r].cmin : 0;
		rb->subxid[base + r - r0] = 0;
	}
	pfree(tids);
	for (int c = 0; c < rb->ncols; c++)
	{
		int			pc = remap != NULL ? remap->phys[c] : c;
		bool		constant = pc < 0 || (want != NULL && !want[c]);

		if (sift_rowbuf_is_child(rb, c))
			continue;
		MemoryContextSwitchTo(col_cx);
		if (constant)
			fill_range(rb, c, base, cnt, pc < 0 ? &remap->missing[c] : &null_cell);
		else
		{
			DecodedCol	d = decode_column(rb, v, c, pc, r0, r1, code_map, remap);

			store_decoded(rb, c, base, r0, r1, v, pc, &d);
			if (sift_rowbuf_is_group(rb, c))
				first[c] = element_starts(tmp, &d, n);
		}
		MemoryContextReset(col_cx);
	}
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		int			g = rb->groups[gi];
		uint32		from,
					total;

		if (first[g] == NULL)
		{
			for (int r = r0; r <= r1; r++)
				rb->estart[g][base + r - r0] = rb->nelem[g];
			continue;
		}
		from = first[g][r0];
		total = first[g][r1] - from;
		for (int r = r0; r <= r1; r++)
			rb->estart[g][base + r - r0] = rb->nelem[g] + first[g][r] - from;
		for (int k = rb->child_off[gi]; k < rb->child_off[gi + 1]; k++)
		{
			int			c = rb->children[k],
						pc = remap != NULL ? remap->phys[c] : c;
			DecodedCol	d;

			if (want != NULL && !want[c])
				continue;
			sift_rowbuf_reserve_child(rb, c, total);
			if (pc < 0)
				fill_range(rb, c, rb->nelem[g], total, &remap->missing[c]);
			if (pc < 0 || total == 0)
				continue;
			MemoryContextSwitchTo(col_cx);
			d = decode_column(rb, v, c, pc, from, from + total, code_map, remap);
			store_decoded(rb, c, rb->nelem[g], from, from + total, v, pc, &d);
			MemoryContextReset(col_cx);
		}
		rb->nelem[g] += total;
	}
	MemoryContextSwitchTo(tmp);
	for (int i = 0; i < cnt; i++)
	{
		for (int k = 0; k < spec->nsort; k++)
			cells[spec->sort_cols[k]] = sift_rowbuf_cell(rb, spec->sort_cols[k], base + i);
		sift_row_key(spec, cells, rb->tid[base + i], rb->keys[base + i]);
	}
	rb->n += cnt;
	MemoryContextSwitchTo(old);
	MemoryContextDelete(tmp);
}

void
sift_rowbuf_add_granule_mapped(SiftRowBuf *rb, const SiftGranuleView *v, const SiftRowVer *vers, const SiftPartSpec *spec, const SiftCodeMap *code_map, const SiftColRemap *remap, int r0, int r1)
{ add_granule_rows(rb, v, vers, spec, code_map, remap, r0, r1, NULL); }

void
sift_rowbuf_add_granule_rows(SiftRowBuf *rb, const SiftGranuleView *v, const SiftPartSpec *spec, int r0, int r1, const bool *want)
{ add_granule_rows(rb, v, NULL, spec, NULL, NULL, r0, r1, want); }

void
sift_rowbuf_add_granule_cols(SiftRowBuf *rb, const SiftGranuleView *v, const SiftPartSpec *spec, const SiftColRemap *remap, int r0, int r1, const bool *want)
{ add_granule_rows(rb, v, NULL, spec, NULL, remap, r0, r1, want); }

/* The arrays of a column of elements are made when its group first holds an element */
static void
release(void *p)
{
	if (p != NULL)
		pfree(p);
}

/* The values of column c (a row each, or an element) at positions src_start[k] .. + cnt[k] for k < n, one block after the other */
static void
gather_column(SiftRowBuf *rb, int c, const uint32 *src_start, const uint32 *cnt, int n, uint32 total)
{
	uint32		cap = Max(total, 1);
	bool	   *isnull = MemoryContextAllocZero(rb->cx, cap * sizeof(bool));
	uint8	   *tag = MemoryContextAllocZero(rb->cx, cap);
	void	   *vals = NULL;
	uint32	   *slen = NULL;
	const char **xpay = rb->xpay[c] ? MemoryContextAllocZero(rb->cx, cap * sizeof(char *)) : NULL;
	uint32	   *xplen = rb->xplen[c] ? MemoryContextAllocZero(rb->cx, cap * sizeof(uint32)) : NULL;
	uint32		at = 0;

	if (rb->kinds[c] == SIFT_CELL_INT)
		vals = MemoryContextAllocZero(rb->cx, cap * sizeof(int64));
	else if (rb->kinds[c] == SIFT_CELL_F8)
		vals = MemoryContextAllocZero(rb->cx, cap * sizeof(double));
	else
	{
		vals = MemoryContextAllocZero(rb->cx, cap * sizeof(char *));
		slen = MemoryContextAllocZero(rb->cx, cap * sizeof(uint32));
	}
	for (int k = 0; k < n; k++)
		for (uint32 j = 0; j < cnt[k]; j++, at++)
		{
			uint32		from = src_start[k] + j;

			isnull[at] = rb->isnull[c][from];
			tag[at] = rb->tag[c][from];
			if (rb->kinds[c] == SIFT_CELL_INT)
				((int64 *) vals)[at] = rb->i[c][from];
			else if (rb->kinds[c] == SIFT_CELL_F8)
				((double *) vals)[at] = rb->f[c][from];
			else
			{
				((const char **) vals)[at] = rb->s[c][from];
				slen[at] = rb->slen[c][from];
			}
			if (xpay != NULL)
			{
				xpay[at] = rb->xpay[c][from];
				xplen[at] = rb->xplen[c][from];
			}
		}
	release(rb->isnull[c]);
	release(rb->tag[c]);
	rb->isnull[c] = isnull;
	rb->tag[c] = tag;
	if (rb->kinds[c] == SIFT_CELL_INT)
	{
		release(rb->i[c]);
		rb->i[c] = vals;
	}
	else if (rb->kinds[c] == SIFT_CELL_F8)
	{
		release(rb->f[c]);
		rb->f[c] = vals;
	}
	else
	{
		release(rb->s[c]);
		release(rb->slen[c]);
		rb->s[c] = vals;
		rb->slen[c] = slen;
	}
	if (xpay != NULL)
	{
		release(rb->xpay[c]);
		release(rb->xplen[c]);
		rb->xpay[c] = xpay;
		rb->xplen[c] = xplen;
	}
	rb->ecap[c] = cap;
}

/* The rows are in the order perm[0..n): the elements of each group follow them (before the rows' own arrays are permuted, which the starts are read from) */
static void
reorder_elements(SiftRowBuf *rb, const int *perm)
{
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		int			g = rb->groups[gi];
		uint32	   *src = palloc(Max(rb->n, 1) * sizeof(uint32)),
				   *cnt = palloc(Max(rb->n, 1) * sizeof(uint32)),
				   *start = rb->estart[g];
		uint32		total = 0;

		for (int k = 0; k < rb->n; k++)
		{
			src[k] = start[perm[k]];
			cnt[k] = start[perm[k] + 1] - start[perm[k]];
		}
		for (int k = rb->child_off[gi]; k < rb->child_off[gi + 1]; k++)
			gather_column(rb, rb->children[k], src, cnt, rb->n, rb->nelem[g]);
		for (int k = 0; k < rb->n; k++)
		{
			start[k] = total;
			total += cnt[k];
		}
		start[rb->n] = total;
		pfree(src);
		pfree(cnt);
	}
}

typedef struct SubMove
{
	SubTransactionId sub;
	SubTransactionId to;
} SubMove;

/* An aborted subtransaction's rows go; those of a released one are its parent's from now on */
static bool
sub_drops(SiftRowBuf *rb, int r, void *arg)
{
	const SubMove *m = arg;

	if (rb->subxid[r] != m->sub)
		return false;
	if (m->to == 0)
		return true;
	rb->subxid[r] = m->to;
	return false;
}

int
sift_rowbuf_drop_sub(SiftRowBuf *rb, SubTransactionId sub, SubTransactionId to, bool ordered)
{
	int			first = rb->n;
	SubMove		m = {sub, to};

	if (!ordered)
		return sift_rowbuf_drop_if(rb, sub_drops, &m);
	while (first > 0 && rb->subxid[first - 1] == sub)
		first--;
	if (to != 0)
	{
		for (int r = first; r < rb->n; r++)
			rb->subxid[r] = to;
		return 0;
	}
	int			dropped = rb->n - first;

	if (dropped == 0)
		return 0;
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		int			g = rb->groups[gi];

		rb->nelem[g] = rb->estart[g][first];
	}
	rb->n = first;
	return dropped;
}

/* Row src of the arrays of the rows put in the place of row dst (the values of the elements stay where they are) */
static void
move_row(SiftRowBuf *rb, int dst, int src)
{
	rb->tid[dst] = rb->tid[src];
	rb->xmin[dst] = rb->xmin[src];
	rb->cmin[dst] = rb->cmin[src];
	rb->subxid[dst] = rb->subxid[src];
	memcpy(rb->keys[dst], rb->keys[src], SIFT_BOUND_BYTES);
	for (int c = 0; c < rb->ncols; c++)
	{
		if (sift_rowbuf_is_child(rb, c))
			continue;
		rb->isnull[c][dst] = rb->isnull[c][src];
		rb->tag[c][dst] = rb->tag[c][src];
		if (rb->kinds[c] == SIFT_CELL_INT)
			rb->i[c][dst] = rb->i[c][src];
		else if (rb->kinds[c] == SIFT_CELL_F8)
			rb->f[c][dst] = rb->f[c][src];
		else
		{
			rb->s[c][dst] = rb->s[c][src];
			rb->slen[c][dst] = rb->slen[c][src];
		}
		if (rb->xpay[c] != NULL)
		{
			rb->xpay[c][dst] = rb->xpay[c][src];
			rb->xplen[c][dst] = rb->xplen[c][src];
		}
	}
}

int
sift_rowbuf_drop_if(SiftRowBuf *rb, SiftRowDrop drop, void *arg)
{
	int			keep = 0,
				dropped = 0;
	uint32	   *total = rb->estart ? palloc0(rb->ncols * sizeof(uint32)) : NULL;

	for (int r = 0; r < rb->n; r++)
	{
		if (drop(rb, r, arg))
		{
			dropped++;
			continue;
		}
		for (int gi = 0; gi < rb->ngroups; gi++)
		{
			int			g = rb->groups[gi];
			uint32		from = rb->estart[g][r],
						cnt = rb->estart[g][r + 1] - from;

			for (int k = rb->child_off[gi]; k < rb->child_off[gi + 1] && from != total[g]; k++)
			{
				int			c = rb->children[k];

				memmove(&rb->isnull[c][total[g]], &rb->isnull[c][from], cnt * sizeof(bool));
				memmove(&rb->tag[c][total[g]], &rb->tag[c][from], cnt);
				if (rb->kinds[c] == SIFT_CELL_INT)
					memmove(&rb->i[c][total[g]], &rb->i[c][from], cnt * sizeof(int64));
				else if (rb->kinds[c] == SIFT_CELL_F8)
					memmove(&rb->f[c][total[g]], &rb->f[c][from], cnt * sizeof(double));
				else
				{
					memmove(&rb->s[c][total[g]], &rb->s[c][from], cnt * sizeof(char *));
					memmove(&rb->slen[c][total[g]], &rb->slen[c][from], cnt * sizeof(uint32));
				}
				if (rb->xpay[c] != NULL)
				{
					memmove(&rb->xpay[c][total[g]], &rb->xpay[c][from], cnt * sizeof(char *));
					memmove(&rb->xplen[c][total[g]], &rb->xplen[c][from], cnt * sizeof(uint32));
				}
			}
			rb->estart[g][keep] = total[g];
			total[g] += cnt;
		}
		if (keep != r)
			move_row(rb, keep, r);
		keep++;
	}
	rb->n = keep;
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		int			g = rb->groups[gi];

		rb->estart[g][keep] = total[g];
		rb->nelem[g] = total[g];
	}
	if (total != NULL)
		pfree(total);
	return dropped;
}

void
sift_rowbuf_drop_at(SiftRowBuf *rb, int row)
{
	Assert(sift_rowbuf_drops_move_last(rb));
	if (row != rb->n - 1)
		move_row(rb, row, rb->n - 1);
	rb->n--;
}

/* Column by column, each array gathered once into a new one that replaces it */
#define PERMUTE(arr, T) \
	do { \
		T *to = MemoryContextAlloc(rb->cx, Max(rb->max, 1) * sizeof(T)); \
		for (int r = 0; r < rb->n; r++) to[r] = (arr)[perm[r]]; \
		pfree(arr); \
		(arr) = to; \
	} while (0)

void
sift_rowbuf_permute(SiftRowBuf *rb, const int *perm)
{
	if (rb->estart != NULL)
		reorder_elements(rb, perm);
	PERMUTE(rb->tid, uint64);
	PERMUTE(rb->xmin, uint32);
	PERMUTE(rb->cmin, uint32);
	PERMUTE(rb->subxid, SubTransactionId);
	{
		uint8	  (*to)[SIFT_BOUND_BYTES] = MemoryContextAlloc(rb->cx, Max(rb->max, 1) * (Size) SIFT_BOUND_BYTES);

		for (int r = 0; r < rb->n; r++)
			memcpy(to[r], rb->keys[perm[r]], SIFT_BOUND_BYTES);
		pfree(rb->keys);
		rb->keys = to;
	}
	for (int c = 0; c < rb->ncols; c++)
	{
		if (sift_rowbuf_is_child(rb, c))
			continue;
		PERMUTE(rb->isnull[c], bool);
		PERMUTE(rb->tag[c], uint8);
		if (rb->kinds[c] == SIFT_CELL_INT)
			PERMUTE(rb->i[c], int64);
		else if (rb->kinds[c] == SIFT_CELL_F8)
			PERMUTE(rb->f[c], double);
		else
		{
			PERMUTE(rb->s[c], const char *);
			PERMUTE(rb->slen[c], uint32);
		}
		if (rb->xpay[c] != NULL)
		{
			PERMUTE(rb->xpay[c], const char *);
			PERMUTE(rb->xplen[c], uint32);
		}
	}
}

SiftRows
sift_rowbuf_rows(SiftRowBuf *rb, SiftColIn *cols, const SiftPartSpec *spec)
{
	for (int c = 0; c < rb->ncols; c++)
	{
		cols[c] = (SiftColIn) {.kind = rb->kinds[c],.i = rb->i[c],.f = rb->f[c],.s = (const char *const *) rb->s[c],.slen = rb->slen[c],.isnull = rb->isnull[c],.tag = rb->tag[c],
		.hint = spec->hints ? spec->hints[c] & ~SIFT_CHINT_ASTEXT : SIFT_CHINT_AUTO,.astext = spec->hints && (spec->hints[c] & SIFT_CHINT_ASTEXT),.key_leaf = spec->key_leaf && spec->key_leaf[c],.scale = spec->scales ? spec->scales[c] : 0,.xpay = rb->xpay[c],.xplen = rb->xplen[c]};
		if (sift_rowbuf_is_group(rb, c))
		{
			cols[c].hint = SIFT_CHINT_LIST;
			cols[c].eoff = rb->estart[c];
		}
		if (sift_rowbuf_is_child(rb, c))
			cols[c].group1 = rb->parent[c] + 1;
	}
	SiftRows	rows = {.nrows = rb->n,.ncols = rb->ncols,.tid = rb->tid,.xmin = rb->xmin,.cmin = rb->cmin,.cols = cols,
	.keys = (const uint8 (*)[SIFT_BOUND_BYTES]) rb->keys,.sort_cols = spec->sort_cols,.sort_flags = spec->sort_flags,.nsort = spec->nsort,.key_lo = NULL,.key_hi = NULL,
	.preagg = spec->preagg,.preagg_decl = spec->preagg_decl,.map_key = spec->map_key,.time_col = spec->time_col,.compress_alg = spec->compress_alg,.kll = spec->kll,.skip_decl = spec->skip_decl,
	.col_ids = spec->col_ids,.ncol_ids = spec->ncol_ids,.defaults = spec->defaults,.defaults_len = spec->defaults_len,.defaults_stamp = spec->defaults_stamp};

	memcpy(rows.time_cols, spec->time_cols, sizeof(rows.time_cols));
	return rows;
}

void
sift_rowbuf_free(SiftRowBuf *rb)
{
	MemoryContextDelete(rb->cx);
}

#include "core/host.h"
#include "core/bounds.h"

#include "col/col.h"
#include "col/f2/l0/batch_codec.h"
#include "core/cmp.h"
#include "core/damage.h"

/*
 * A compact batch: after its header, for each row the address (the first raw, then the zigzag difference to the previous), two bits for the state of each column of the row (a value, a null,
 * a null that keeps a tag, a value that keeps the kind of an astext leaf), the cells, and the elements of its arrays, each behind a state byte. A tag goes before the value it is of.
 */
enum
{
	CELL_VALUE,
	CELL_NULL,
	CELL_TAGGED,
	CELL_VALUE_TAGGED
};

static uint64
get_varint(const char **p, const char *end)
{
	uint64		v;
	const uint8 *next = sift_get_varint64_n((const uint8 *) *p, (const uint8 *) end, &v);

	if (next == NULL)
		SIFT_DAMAGE_DATA(NULL, errmsg("sift: a compact slab batch ends inside a number"));
	*p = (const char *) next;
	return v;
}

static int
cell_state(const SiftCell *c)
{
	if (c->isnull)
		return c->tag != 0 ? CELL_TAGGED : CELL_NULL;
	return c->tag != 0 ? CELL_VALUE_TAGGED : CELL_VALUE;
}

static void
put_value(StringInfo s, SiftCellKind kind, const SiftCell *c)
{
	if (kind == SIFT_CELL_INT)
		sift_col_put_varint(s, sift_zigzag(c->i));
	else if (kind == SIFT_CELL_F8)
		appendBinaryStringInfo(s, (const char *) &c->f, sizeof(double));
	else
	{
		sift_col_put_varint(s, c->slen);
		appendBinaryStringInfo(s, c->s, c->slen);
	}
}

static void
put_tag(StringInfo s, const SiftCell *c)
{
	appendStringInfoChar(s, (char) c->tag);
	sift_col_put_varint(s, c->xp != NULL ? (uint64) c->xplen + 1 : 0);
	if (c->xp != NULL)
		appendBinaryStringInfo(s, c->xp, c->xplen);
}

static void
put_cell(StringInfo s, SiftCellKind kind, const SiftCell *c)
{
	if (c->tag != 0)
		put_tag(s, c);
	if (!c->isnull)
		put_value(s, kind, c);
}

/* The next n bytes of the batch */
static const char *
take(const char **p, const char *end, uint64 n)
{
	const char *at = *p;

	if (n > (uint64) (end - at))
		SIFT_DAMAGE_DATA(NULL, errmsg("sift: a compact slab batch ends inside a value"));
	*p += n;
	return at;
}

static void
get_cell(const char **p, const char *end, SiftCellKind kind, int state, SiftCell *c)
{
	uint64		len;

	if (state > CELL_VALUE_TAGGED)
		SIFT_DAMAGE_DATA(NULL, errmsg("sift: a compact slab batch holds a cell of state %d", state));
	*c = (SiftCell) {.isnull = state == CELL_NULL || state == CELL_TAGGED};
	if (state == CELL_TAGGED || state == CELL_VALUE_TAGGED)
	{
		c->tag = (uint8) *take(p, end, 1);
		len = get_varint(p, end);
		if (len > 0)
		{
			c->xp = take(p, end, len - 1);
			c->xplen = (uint32) (len - 1);
		}
	}
	if (c->isnull)
		return;
	if (kind == SIFT_CELL_INT)
		c->i = sift_unzigzag(get_varint(p, end));
	else if (kind == SIFT_CELL_F8)
		memcpy(&c->f, take(p, end, sizeof(double)), sizeof(double));
	else
	{
		len = get_varint(p, end);
		c->s = take(p, end, len);
		c->slen = (uint32) len;
	}
}

static void
skip_cell(const char **p, const char *end, SiftCellKind kind, int state)
{
	uint64		len;

	if (state > CELL_VALUE_TAGGED)
		SIFT_DAMAGE_DATA(NULL, errmsg("sift: a compact slab batch holds a cell of state %d", state));
	if (state == CELL_TAGGED || state == CELL_VALUE_TAGGED)
	{
		(void) take(p, end, 1);
		len = get_varint(p, end);
		if (len > 0)
			(void) take(p, end, len - 1);
	}
	if (state == CELL_NULL || state == CELL_TAGGED)
		return;
	if (kind == SIFT_CELL_INT)
		(void) get_varint(p, end);
	else if (kind == SIFT_CELL_F8)
		(void) take(p, end, sizeof(double));
	else
	{
		len = get_varint(p, end);
		(void) take(p, end, len);
	}
}

static void
put_row_compact(StringInfo s, const SiftRowBuf *rb, int r)
{
	int			ntop = 0;
	char	   *mask;
	int			masklen;

	for (int c = 0; c < rb->ncols; c++)
		ntop += !sift_rowbuf_is_child(rb, c);
	masklen = (2 * ntop + 7) / 8;
	mask = palloc0(masklen);
	for (int c = 0, k = 0; c < rb->ncols; c++)
		if (!sift_rowbuf_is_child(rb, c))
		{
			SiftCell	cell = sift_rowbuf_cell(rb, c, r);

			mask[(2 * k) / 8] |= (char) (cell_state(&cell) << ((2 * k) % 8));
			k++;
		}
	appendBinaryStringInfo(s, mask, masklen);
	for (int c = 0; c < rb->ncols; c++)
		if (!sift_rowbuf_is_child(rb, c))
		{
			SiftCell	cell = sift_rowbuf_cell(rb, c, r);

			put_cell(s, rb->kinds[c], &cell);
		}
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		int			g = rb->groups[gi];

		for (int k = rb->child_off[gi]; k < rb->child_off[gi + 1]; k++)
			for (uint32 j = rb->estart[g][r]; j < rb->estart[g][r + 1]; j++)
			{
				int			c = rb->children[k];
				SiftCell	cell = sift_rowbuf_cell(rb, c, j);

				appendStringInfoChar(s, (char) cell_state(&cell));
				put_cell(s, rb->kinds[c], &cell);
			}
	}
}

/* The most bytes a cell takes in a compact batch past its string and the payload of its tag: its state, its tag and two numbers */
#define CELL_BYTES_MAX	(2 + 2 * 10)

static uint64
cell_bytes(const SiftRowBuf *rb, int c, int idx)
{
	SiftCell	cell = sift_rowbuf_cell(rb, c, idx);

	return (uint64) CELL_BYTES_MAX + (cell.isnull ? 0 : cell.slen) + (cell.xp != NULL ? cell.xplen : 0);
}

/* At most the bytes of the compact batch of rows [from, to), read from the lengths of its strings and payloads alone */
static uint64
compact_bytes(const SiftRowBuf *rb, int from, int to)
{
	uint64		bytes = SIFT_L0_COMPACT_HDR + 7 + (uint64) (to - from) * (10 + (2 * rb->ncols + 7) / 8);

	for (int c = 0; c < rb->ncols; c++)
	{
		uint32		lo = sift_rowbuf_is_child(rb, c) ? rb->estart[rb->parent[c]][from] : (uint32) from,
					hi = sift_rowbuf_is_child(rb, c) ? rb->estart[rb->parent[c]][to] : (uint32) to;

		for (uint32 j = lo; j < hi; j++)
			bytes += cell_bytes(rb, c, (int) j);
	}
	return bytes;
}

/* The record of rows [from, to) as a compact batch */
static StringInfo
encode_compact(const SiftRowBuf *rb, int from, int to)
{
	StringInfo	s = makeStringInfo();
	SiftL0BatchHeader *h;

	enlargeStringInfo(s, SIFT_L0_COMPACT_HDR);
	s->len = SIFT_L0_COMPACT_HDR;
	memset(s->data, 0, SIFT_L0_COMPACT_HDR);
	for (int r = from; r < to; r++)
	{
		if (r == from)
			appendBinaryStringInfo(s, (const char *) &rb->tid[r], sizeof(uint64));
		else
			sift_col_put_varint(s, sift_zigzag((int64) (rb->tid[r] - rb->tid[r - 1])));
		put_row_compact(s, rb, r);
	}
	while (s->len % 8 != 0)
		appendStringInfoChar(s, '\0');
	h = (SiftL0BatchHeader *) s->data;
	h->nrows = to - from;
	h->flags = SIFT_L0_BATCH_ROW_COMPACT;
	h->bytes = s->len;
	h->xmin = rb->xmin[from];
	h->cmin = rb->cmin[from];
	return s;
}

static const char *
compact_tid(const char *p, const char *end, uint64 *tid, bool first)
{
	if (first)
	{
		if (end - p < (ptrdiff_t) sizeof(uint64))
			SIFT_DAMAGE_DATA(NULL, errmsg("sift: a compact slab batch ends inside an address"));
		memcpy(tid, p, sizeof(uint64));
		p += sizeof(uint64);
	}
	else
		*tid += (uint64) sift_unzigzag(get_varint(&p, end));
	return p;
}

static const char *
get_row_compact(const char *p, const char *end, SiftRowBuf *rb, const SiftPartSpec *spec, const SiftL0BatchHeader *b, uint64 *tid, bool first, uint64 want, const bool *want_cols)
{
	SiftCell   *cells = palloc0(Max(rb->ncols, 1) * sizeof(SiftCell));
	SiftCell  **elem = palloc0(Max(rb->ncols, 1) * sizeof(SiftCell *));
	const uint8 *mask;
	uint8		key[SIFT_BOUND_BYTES] = {0};
	int			ntop = 0;

	p = compact_tid(p, end, tid, first);
	for (int c = 0; c < rb->ncols; c++)
		ntop += !sift_rowbuf_is_child(rb, c);
	if (end - p < (2 * ntop + 7) / 8)
		SIFT_DAMAGE_DATA(NULL, errmsg("sift: a compact slab batch ends inside its null bits"));
	mask = (const uint8 *) p;
	p += (2 * ntop + 7) / 8;
	for (int c = 0, k = 0; c < rb->ncols; c++)
		if (!sift_rowbuf_is_child(rb, c))
		{
			const int	st = (mask[(2 * k) / 8] >> ((2 * k) % 8)) & 3;
			const bool	need = want_cols == NULL || want_cols[c] || (rb->ngroups > 0 && rb->estart[c] != NULL);

			if (need)
				get_cell(&p, end, rb->kinds[c], st, &cells[c]);
			else
			{
				skip_cell(&p, end, rb->kinds[c], st);
				cells[c].isnull = true;
			}
			k++;
		}
	for (int gi = 0; gi < rb->ngroups; gi++)
	{
		const int	g = rb->groups[gi];
		const bool	need_grp = want_cols == NULL || want_cols[g];
		uint32		cnt = cells[g].isnull ? 0 : (uint32) cells[g].i;

		for (int k = rb->child_off[gi]; k < rb->child_off[gi + 1]; k++)
		{
			int			c = rb->children[k];

			if (cnt > (uint64) (end - p))
				SIFT_DAMAGE_DATA(NULL, errmsg("sift: a compact slab batch holds %u elements in %ld bytes", cnt, (long) (end - p)));
			if (!need_grp)
			{
				for (uint32 j = 0; j < cnt; j++)
				{
					int			state = (uint8) *take(&p, end, 1);

					skip_cell(&p, end, rb->kinds[c], state);
				}
				continue;
			}
			elem[c] = palloc(Max(cnt, 1) * sizeof(SiftCell));
			for (uint32 j = 0; j < cnt; j++)
			{
				int			state = (uint8) *take(&p, end, 1);

				get_cell(&p, end, rb->kinds[c], state, &elem[c][j]);
			}
		}
		if (!need_grp)
			cells[g] = (SiftCell) {.isnull = true};
	}
	if (want == 0 || *tid == want)
	{
		if (want_cols == NULL)
			sift_row_key(spec, cells, *tid, key);
		sift_rowbuf_add(rb, *tid, b->xmin, b->cmin, 0, key, cells, (const SiftCell *const *) elem);
	}
	for (int c = 0; c < rb->ncols; c++)
		if (elem[c] != NULL)
			pfree(elem[c]);
	pfree(elem);
	pfree(cells);
	return p;
}

static void
read_compact(SiftRowBuf *rb, const SiftPartSpec *spec, const SiftL0BatchHeader *b, uint64 want, const bool *want_cols)
{
	const char *p = (const char *) b + SIFT_L0_COMPACT_HDR,
			   *end = (const char *) b + b->bytes;
	uint64		tid = 0;

	if (want != 0 && b->nrows == 1 && end - p >= (ptrdiff_t) sizeof(uint64))
	{
		memcpy(&tid, p, sizeof(tid));
		if (tid != want)
			return;
	}
	for (int r = 0; r < b->nrows; r++)
	{
		p = get_row_compact(p, end, rb, spec, b, &tid, r == 0, want, want_cols);
		if (want != 0 && tid == want)
			break;
	}
}

/* The batches of rows [0, n) of rb, one or more for each run of the same (xmin, cmin), each <= SIFT_L0_MICRO_MIN rows and <= SIFT_L0_SLAB_ROOM bytes; false when a batch holds strings too wide to be one */
bool
sift_l0_encode_batches(const SiftRowBuf *rb, StringInfo *recs, int *nrecs)
{
	SiftColIn  *cols = palloc(Max(rb->ncols, 1) * sizeof(SiftColIn));
	SiftColIn  *gcols = palloc(Max(rb->ncols, 1) * sizeof(SiftColIn));
	SiftRows	all = {0};
	bool		have_all = false;

	*nrecs = 0;
	for (int from = 0; from < rb->n;)
	{
		int			run_end = from + 1,
					to,
					room;
		StringInfo	s = NULL;
		SiftL0BatchHeader *h;
		SiftGranuleIn gi;
		uint8		lo[SIFT_BOUND_BYTES],
					hi[SIFT_BOUND_BYTES];

		while (run_end < rb->n && rb->xmin[run_end] == rb->xmin[from] && rb->cmin[run_end] == rb->cmin[from])
			run_end++;
		to = Min(run_end, from + SIFT_L0_MICRO_MIN);
		for (;;)
		{
			if (to - from < SIFT_L0_COMPACT_ROWS)
			{
				if (compact_bytes(rb, from, to) >= MaxAllocSize)
				{
					if (to - from > 1)
					{
						to = from + (to - from) / 2;
						continue;
					}
					return false;
				}
				s = encode_compact(rb, from, to);
			}
			else
			{
				if (!have_all)
				{
					all = sift_rowbuf_rows((SiftRowBuf *) rb, cols, &(SiftPartSpec) {.ncols = rb->ncols});
					have_all = true;
				}
				room = sift_rows_granule_len(&all, from);
				to = Min(to, from + room);
				for (int c = 0; c < rb->ncols; c++)
					gcols[c] = sift_colin_slice(&all.cols[c], all.cols[c].group1 > 0 ? (int) all.cols[all.cols[c].group1 - 1].eoff[from] : from);
				gi = (SiftGranuleIn) {.nrows = to - from,.ncols = rb->ncols,.tid = rb->tid + from,.cols = gcols,.min_xid = InvalidFullTransactionId,
				.max_xid = InvalidFullTransactionId};
				if (sift_granule_has_wide_str(&gi))
					return false;
				s = makeStringInfo();
				enlargeStringInfo(s, sizeof(SiftL0BatchHeader));
				s->len = sizeof(SiftL0BatchHeader);
				memset(s->data, 0, sizeof(SiftL0BatchHeader));
				(void) sift_granule_encode(s, &gi);
				memcpy(lo, rb->keys[from], SIFT_BOUND_BYTES);
				memcpy(hi, rb->keys[from], SIFT_BOUND_BYTES);
				for (int r = from + 1; r < to; r++)
				{
					if (memcmp(rb->keys[r], lo, SIFT_BOUND_BYTES) < 0)
						memcpy(lo, rb->keys[r], SIFT_BOUND_BYTES);
					if (memcmp(rb->keys[r], hi, SIFT_BOUND_BYTES) > 0)
						memcpy(hi, rb->keys[r], SIFT_BOUND_BYTES);
				}
				h = (SiftL0BatchHeader *) s->data;
				h->nrows = to - from;
				h->bytes = s->len;
				h->xmin = rb->xmin[from];
				h->cmin = rb->cmin[from];
				memcpy(h->key_lo, lo, SIFT_BOUND_BYTES);
				memcpy(h->key_hi, hi, SIFT_BOUND_BYTES);
			}
			if (s->len <= (int) SIFT_L0_SLAB_ROOM || to - from <= 1)
				break;
			destroyStringInfo(s);
			to = from + (to - from) / 2;
		}
		recs[(*nrecs)++] = s;
		from = to;
	}
	return true;
}

/* The batch is longer than its header, and a batch of a granule holds the rows its header says */
static bool
batch_compact(Relation rel, const SiftL0BatchHeader *b)
{
	bool		compact = (b->flags & SIFT_L0_BATCH_ROW_COMPACT) != 0;

	if (b->bytes <= (compact ? SIFT_L0_COMPACT_HDR : sizeof(SiftL0BatchHeader)))
		SIFT_DAMAGE_DATA(rel, errmsg("sift: a slab batch of %u bytes is shorter than its header", b->bytes));
	return compact;
}

static SiftGranuleView
batch_granule(Relation rel, const SiftL0BatchHeader *b)
{
	SiftGranuleView v = sift_granule_open(rel, (const char *) b + sizeof(SiftL0BatchHeader), b->bytes - sizeof(SiftL0BatchHeader), NULL);

	if (v.hdr->nrows != b->nrows)
		SIFT_DAMAGE_DATA(rel, errmsg("sift: a slab batch of %u rows holds a granule of %u", b->nrows, (uint32) v.hdr->nrows));
	return v;
}

void
sift_l0_decode_batch_cols(Relation rel, SiftRowBuf *rb, const SiftPartSpec *spec, const SiftL0BatchHeader *b, uint64 tid, const bool *want_cols)
{
	SiftGranuleView v;
	SiftRowVer *vers;

	if (batch_compact(rel, b))
	{
		read_compact(rb, spec, b, tid, want_cols);
		return;
	}
	v = batch_granule(rel, b);
	if (tid != 0)
	{
		uint64		tids[SIFT_GRANULE_ROWS];
		int			r = 0;

		sift_granule_tids(&v, tids);
		while (r < v.hdr->nrows && tids[r] != tid)
			r++;
		if (r == v.hdr->nrows)
			return;
		vers = palloc((r + 1) * sizeof(SiftRowVer));
		vers[r] = (SiftRowVer) {b->xmin, b->cmin};
		sift_rowbuf_add_granule_mapped(rb, &v, vers, spec, NULL, NULL, r, r + 1);
		pfree(vers);
		return;
	}
	if (want_cols != NULL)
	{
		sift_rowbuf_add_granule_rows(rb, &v, spec, 0, v.hdr->nrows, want_cols);
		return;
	}
	/* check-memory: allow the rows of one granule, at most SIFT_GRANULE_ROWS */
	vers = palloc(b->nrows * sizeof(SiftRowVer));
	for (int r = 0; r < b->nrows; r++)
		vers[r] = (SiftRowVer) {b->xmin, b->cmin};
	sift_rowbuf_add_granule(rb, &v, vers, spec, NULL);
}

void
sift_l0_decode_batch(Relation rel, SiftRowBuf *rb, const SiftPartSpec *spec, const SiftL0BatchHeader *b, uint64 tid)
{
	sift_l0_decode_batch_cols(rel, rb, spec, b, tid, NULL);
}

/* Each child of a nonempty array takes at least one state byte. Keep only those children, in the order put_row_compact wrote them. */
static int
compact_children(SiftL0TidScratch *scratch, const SiftPartSpec *spec)
{
	sift_phase_visit(sift_resource_id(col_stage_decode, compact_children_visits, count));
	int			n = 0;

	for (int c = 0; c < spec->ncols; c++)
	{
		int			g = spec->parent[c];

		if (g < 0 || !(scratch->nonempty[g / 8] & (1U << (g % 8))))
			continue;
		if (n == lengthof(scratch->children))
			SIFT_DAMAGE_DATA(NULL, errmsg("sift: a compact slab row has more element columns than fit on a page"));
		scratch->children[n++] = (uint32) g << 16 | c;
	}
	qsort(scratch->children, n, sizeof(uint32), sift_cmp_u32);
	return n;
}

/* A second cursor over the top-level cells supplies array lengths without an allocation per schema column. */
static const char *
skip_compact_row(const char *p, const char *end, const SiftPartSpec *spec, int ntop)
{
	sift_phase_visit(sift_resource_id(col_stage_decode, skip_compact_row_visits, count));
	const uint8 *mask = (const uint8 *) take(&p, end, (2 * ntop + 7) / 8);
	const char *lengths = p;
	SiftL0TidScratch scratch;
	int			n;
	int			child = 0;

	memset(scratch.nonempty, 0, sizeof(scratch.nonempty));
	for (int c = 0, k = 0; c < spec->ncols; c++)
	{
		SiftCell	cell;

		if (spec->parent != NULL && spec->parent[c] >= 0)
			continue;
		get_cell(&p, end, spec->kinds[c], (mask[k / 4] >> (2 * (k % 4))) & 3, &cell);
		if (c <= PG_INT16_MAX && cell.i != 0)
			scratch.nonempty[c / 8] |= 1U << (c % 8);
		k++;
	}
	if (spec->parent == NULL)
		return p;
	n = compact_children(&scratch, spec);
	for (int c = 0, k = 0; child < n; c++)
	{
		SiftCell	cell;

		if (spec->parent[c] >= 0)
			continue;
		get_cell(&lengths, end, spec->kinds[c], (mask[k / 4] >> (2 * (k % 4))) & 3, &cell);
		k++;
		while (child < n && (scratch.children[child] >> 16) == (uint32) c)
		{
			uint16		col = (uint16) scratch.children[child++];

			for (uint32 j = 0; j < (uint32) cell.i; j++)
			{
				int			state = (uint8) *take(&p, end, 1);
				SiftCell	elem;

				get_cell(&p, end, spec->kinds[col], state, &elem);
			}
		}
	}
	return p;
}

void
sift_l0_batch_tids(Relation rel, const SiftL0BatchHeader *b, const SiftPartSpec *spec, uint64 *tids)
{
	sift_phase_visit(sift_resource_id(col_stage_decode, l0_batch_tids_visits, count));
	if (b->nrows > SIFT_GRANULE_ROWS)
		SIFT_DAMAGE_DATA(rel, errmsg("sift: invalid slab batch of %u rows", b->nrows));
	if (batch_compact(rel, b))
	{
		const char *p = (const char *) b + SIFT_L0_COMPACT_HDR;
		const char *end = (const char *) b + b->bytes;
		uint64		tid = 0;
		int			ntop = 0;

		if (b->nrows > 1)
			for (int c = 0; c < spec->ncols; c++)
				ntop += spec->parent == NULL || spec->parent[c] < 0;
		for (int r = 0; r < b->nrows; r++)
		{
			p = compact_tid(p, end, &tid, r == 0);
			tids[r] = tid;
			if (r + 1 < b->nrows)
				p = skip_compact_row(p, end, spec, ntop);
		}
	}
	else
	{
		SiftGranuleView v = batch_granule(rel, b);

		sift_granule_tids(&v, tids);
	}
}

void
sift_l0_batch_tid_bounds(Relation rel, const SiftL0BatchHeader *b, const SiftPartSpec *spec, uint64 *tid_min, uint64 *tid_max)
{
	sift_phase_visit(sift_resource_id(col_stage_decode, l0_batch_tid_bounds_visits, count));
	uint64		tids[SIFT_GRANULE_ROWS];

	sift_l0_batch_tids(rel, b, spec, tids);
	for (int r = 0; r < b->nrows; r++)
	{
		*tid_min = Min(*tid_min, tids[r]);
		*tid_max = Max(*tid_max, tids[r]);
	}
}

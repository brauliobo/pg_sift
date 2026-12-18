/*
 * col/f1_engine/store_ops_heap.c - what the unified scan of Format 1 reads from the heap row of the rows a batch keeps because the leaves cannot hold it: a jsonb document, the value of a key
 * of a document, the float8 of a member of a map, the JSON type of each row of a key, and the ctid of a row the range of the statement bounds (col/f1/store_ops.c gives the batches).
 */
/* check-memory: allow-allocs every array here follows the columns of one scan or the rows of one batch, not the rows of the relation */
#include "postgres.h"

#include "access/tableam.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/tidbitmap.h"
#include "port/pg_bitutils.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"

#include "agg/batch_source.h"
#include "agg/engine.h"
#include "col/f1/store_ops.h"
#include "col/f1/store_src.h"
#include "col/col.h"
#include "col/shred/pg.h"
#include "core/compat.h"
#include "core/filter.h"
#include "core/float4.h"

#define JT_NONE		5			/* the index of sift_f1_json_types of a path with no value */

bool
sift_f1_src_fetch_doc(SiftF1Src *s, uint64 tag, int att, Datum *doc, bool *isnull)
{
	const AttrNumber heapatt = sift_f1_att_heap_column(s->lay, att);
	ExprContext *ctx;

	if (heapatt != 0)
		return sift_f1_src_fetch(&s->base, tag, &heapatt, 1, doc, isnull);
	if (!sift_f1_src_fetch_row(s, tag))
		return false;
	if (s->doc_estate == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(s->cx);

		s->doc_estate = CreateExecutorState();
		s->doc_expr = palloc0(s->lay->natts * sizeof(ExprState *));
		MemoryContextSwitchTo(old);
	}
	if (s->doc_expr[att - 1] == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(s->doc_estate->es_query_cxt);

		s->doc_expr[att - 1] = ExecPrepareExpr(sift_f1_att_expr(s->lay, att), s->doc_estate);
		MemoryContextSwitchTo(old);
	}
	ctx = GetPerTupleExprContext(s->doc_estate);
	ResetExprContext(ctx);
	ctx->ecxt_scantuple = s->fslot;
	*doc = ExecEvalExprSwitchContext(s->doc_expr[att - 1], ctx, isnull);
	return true;
}

/* the index of sift_f1_json_types of the type of the value the path of keys leads to in a document */
static uint8
doc_type(Datum doc, const List *path)
{
	JsonbContainer *c = &DatumGetJsonbP(doc)->root;
	JsonbValue	v = {0};

	foreach_node(String, key, path)
	{
		if (c == NULL || !JsonContainerIsObject(c) || getKeyJsonValueFromContainer(c, strVal(key), strlen(strVal(key)), &v) == NULL)
			return JT_NONE;
		c = v.type == jbvBinary ? v.val.binary.data : NULL;
	}
	switch (v.type)
	{
		case jbvString:
			return 0;
		case jbvNumeric:
			return 1;
		case jbvBool:
			return 2;
		case jbvBinary:
			return JsonContainerIsObject(c) ? 3 : 4;
		default:
			return 6;
	}
}

/* the type of the key of leaf l of the rows of the unit, from the document of each heap row; a row the snapshot does not see is cleared from bits */
static void
fetch_types(SiftF1Src *s, const SiftSrcLeaf *l, const uint32 *rows, int n, uint64 *bits, uint8 *tags)
{
	ItemPointerData tids[SIFT_VEC_LEN];

	s->rd->tids(s->src, &s->unit, rows, n, tids);
	for (int j = 0; j < n; j++)
	{
		const uint64 tag = (uint64) ItemPointerGetBlockNumber(&tids[j]) << 16 | ItemPointerGetOffsetNumber(&tids[j]);
		Datum		doc;
		bool		isnull;

		if (sift_f1_src_fetch_doc(s, tag, l->attno, &doc, &isnull))
			tags[rows[j]] = isnull ? JT_NONE : doc_type(doc, l->path);
		else
			bits[rows[j] >> 6] &= ~(UINT64CONST(1) << (rows[j] & 63));
	}
}

/* the types of the rows of bits, for a unit whose segment does not tell them apart */
static void
heap_types(SiftF1Src *s, const SiftSrcLeaf *l, uint64 *bits, uint8 *tags)
{
	uint32		rows[SIFT_VEC_LEN];
	int			k = 0;

	for (uint32 r = 0; r < s->unit.nrow; r++)
	{
		if (!sift_src_bit(bits, r))
			continue;
		if (k == SIFT_VEC_LEN)
		{
			fetch_types(s, l, rows, k, bits, tags);
			k = 0;
		}
		rows[k++] = r;
	}
	fetch_types(s, l, rows, k, bits, tags);
}

bool
sift_f1_src_filter_types(SiftF1Src *s, const SiftSrcLeaf *l, uint32 types, uint64 *bits)
{
	const int	nw = SIFT_COL_NWORDS(s->unit.nrow);
	uint64	   *given = MemoryContextAlloc(s->unit_cx, nw * sizeof(uint64));
	uint8	   *tags;
	bool		known,
				left;

	memcpy(given, bits, nw * sizeof(uint64));
	left = s->rd->filter_types(s->src, &s->unit, l->id, types, bits, &known);
	if (known)
		return left;
	memcpy(bits, given, nw * sizeof(uint64));
	tags = MemoryContextAlloc(s->unit_cx, Max(s->unit.nrow, 1));
	heap_types(s, l, bits, tags);
	left = false;
	for (uint32 r = 0; r < s->unit.nrow; r++)
		if (sift_src_bit(bits, r) && !(sift_f1_json_types[tags[r]].test & types))
			bits[r >> 6] &= ~(UINT64CONST(1) << (r & 63));
		else
			left |= sift_src_bit(bits, r);
	return left;
}

/* the JSON type of each row of the unit the column i reads: the rows of one type at a time, which the reader answers for the stored rows and the values the leaf cannot hold, or the heap rows */
void
sift_f1_src_read_types(SiftF1Src *s, int i)
{
	const int	nw = SIFT_COL_NWORDS(s->unit.nrow);
	uint64	   *bits = MemoryContextAlloc(s->unit_cx, nw * sizeof(uint64));
	bool		known;

	s->jtag[i] = MemoryContextAllocZero(s->unit_cx, Max(s->unit.nrow, 1));
	for (int t = 0; t < SIFT_F1_NJSON_TYPES; t++)
	{
		memcpy(bits, s->bits, nw * sizeof(uint64));
		if (!s->rd->filter_types(s->src, &s->unit, s->jleaf[i]->id, sift_f1_json_types[t].test, bits, &known) && known)
			continue;
		if (!known)
		{
			heap_types(s, s->jleaf[i], s->bits, s->jtag[i]);
			return;
		}
		for (int w = 0; w < nw; w++)
			for (uint64 b = bits[w]; b != 0; b &= b - 1)
				s->jtag[i][w * 64 + pg_rightmost_one_pos64(b)] = (uint8) t;
	}
}

void
sift_f1_src_put_type(SiftF1Src *s, int i, uint32 r, int n)
{
	const char *name = sift_f1_json_types[s->jtag[i][r]].name;

	s->valid[i][n >> 6] |= (uint64) (name != NULL) << (n & 63);
	((SiftStrView *) s->data[i])[n] = name != NULL ? sift_vstr_make(name, strlen(name)) : (SiftStrView) {0};
}

/* the jsonb documents of the rows the batch keeps: each one as PostgreSQL reads it from the heap row the snapshot sees (a NULL one is not valid) */
static void
fill_docs(SiftF1Src *s, const SiftAggBatch *b)
{
	for (uint32 r = 0; s->ndocs > 0 && r < b->n; r++)
	{
		Datum		vals[SIFT_AGG_MAX_COLS];
		bool		nulls[SIFT_AGG_MAX_COLS];
		bool		found;

		if (b->mask != NULL && !sift_src_bit(b->mask, r))
			continue;
		found = sift_f1_src_fetch(&s->base, b->tag[r], s->doc_att, s->ndocs, vals, nulls);
		SIFT_INVARIANT(found, "a row the aggregate scan keeps is there when its document is read");
		for (int d = 0; d < s->ndocs; d++)
		{
			const int	i = s->doc_col[d];
			MemoryContext old = MemoryContextSwitchTo(s->batch_cx);

			if (!nulls[d])
			{
				s->valid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
				((Datum *) s->data[i])[r] = PointerGetDatum(PG_DETOAST_DATUM_COPY(vals[d]));
			}
			MemoryContextSwitchTo(old);
		}
	}
}

/* the key of the document of column i of the heap row of the tag (NULL: the row has no such key) */
static const Jsonb *
exception_member(SiftF1Src *s, int i, uint64 tag)
{
	Datum		doc;
	bool		isnull;
	const bool	found = sift_f1_src_fetch_doc(s, tag, s->col_leaf[i]->attno, &doc, &isnull);
	const char *pay;
	uint32		plen;

	SIFT_INVARIANT(found, "a row the aggregate scan keeps is there when its document is read");
	if (isnull)
		return NULL;
	if (list_length(s->col_leaf[i]->path) == 1)
		return sift_f1_json_member(doc, strVal(linitial(s->col_leaf[i]->path)));
	return sift_agg_json_payload_member((const char *) DatumGetJsonbP(doc), VARSIZE(DatumGetJsonbP(doc)), s->col_leaf[i]->path, s->batch_cx, &pay, &plen) ?
		(const Jsonb *) pay : NULL;
}

void
sift_f1_src_put_strview(SiftF1Src *s, SiftStrView *sv, const SiftSrcVec *v, uint32 r, bool valid)
{
	if (!valid)
		memset(sv, 0, sizeof(*sv));
	else if (v->dict != NULL)
		sift_f1_strview(s->batch_cx, sv, v->dict, ((const uint32 *) v->data)[r]);
	else
		*sv = sift_src_int(v->data, SCV_I32, r) != 0 ? sift_vstr_make("true", 4) : sift_vstr_make("false", 5);
}

const SiftSrcLeaf *
sift_f1_src_json_leaf(const SiftF1Src *s, const SiftAggInCol *c, int att)
{
	if (c->numeric_match != NULL)
		return &s->lay->leaf[c->attno - SIFT_AGG_JLEAF_VATT];
	if (att >= SIFT_AGG_JLEAF_VATT && c->type == SVEC_STRVIEW && s->lay->leaf[att - SIFT_AGG_JLEAF_VATT].typid == BOOLOID)
		return &s->lay->leaf[att - SIFT_AGG_JLEAF_VATT];
	return NULL;
}

void
sift_f1_src_put_num_match(SiftF1Src *s, int i, uint32 r, int n)
{
	const SiftSrcVec *v = &s->read_vec[s->col_read[i]];
	const bool	ovf = v->ovf != NULL && sift_src_bit(v->ovf, r);

	if (!ovf && v->isnull != NULL && v->isnull[r])
		return;
	if (ovf || !sift_f1_num_match(((const double *) v->data)[r], DatumGetInt64(s->in.col[i].numeric_match->constvalue), &((int64 *) s->data[i])[n]))
	{
		s->unheld[i][n >> 6] |= UINT64CONST(1) << (n & 63);
		s->has_unheld[i] = true;
		return;
	}
	s->valid[i][n >> 6] |= UINT64CONST(1) << (n & 63);
}

static void
put_num_match_exception(SiftF1Src *s, int i, uint32 r, const Jsonb *m)
{
	((int64 *) s->data[i])[r] = sift_f1_num_match_payload(s->in.col[i].numeric_match, (const char *) m, VARSIZE(m));
	s->valid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
}

/* the type the exception of column i is read as: the `->>` text of a string vector, else the type of the column (float8, an integer or bool) */
static Oid
exception_type(const SiftF1Src *s, int i)
{
	return s->in.col[i].type == SVEC_STRVIEW ? TEXTOID : s->in.col[i].typid;
}

/* its value as `->>` reads it (and its float8 cast), or as the cast of the jsonb of a jsonb_cast column; a value whose cast raises is one of the raises of the batch, the operator's to raise. The integer a containment reads (an int8 column that is no cast) is NULL for any value that is no integer */
static void
put_exception(SiftF1Src *s, int i, uint32 r, const Jsonb *m)
{
	SiftAggJsonValue v;
	const Oid	typid = exception_type(s, i);
	SiftAggJsonExc x;

	if (s->in.col[i].type == SVEC_I64 && !s->in.col[i].jint && !s->in.col[i].jsonb_cast && typid == INT8OID)
	{
		if (sift_shred_held_int((const char *) m, VARSIZE(m), &((int64 *) s->data[i])[r]))
			s->valid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
		return;
	}
	x = sift_agg_json_exception_read(typid, s->in.col[i].jsonb_cast, (const char *) m, VARSIZE(m), s->batch_cx, &v);

	s->raises[i][r >> 6] |= (uint64) (x == SAGG_JX_RAISES) << (r & 63);
	s->has_raises |= x == SAGG_JX_RAISES;
	if (x != SAGG_JX_VALUE)
		return;
	if (s->in.col[i].type == SVEC_F64)
		((double *) s->data[i])[r] = DatumGetFloat8(v.value);
	else if (s->in.col[i].type == SVEC_I64)
		((int64 *) s->data[i])[r] = sift_f1_datum_int(typid, v.value);
	else
		((SiftStrView *) s->data[i])[r] = sift_vstr_make(v.text, v.tlen);
	s->valid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
}

void
sift_f1_src_put_f8_int(SiftF1Src *s, int i, int n, double f)
{
	((int64 *) s->data[i])[n] = 0;
	if (s->in.col[i].jsonb_cast)
		sift_f1_put_f8_int(s->in.col[i].typid, f, n, s->data[i], s->valid[i], s->unheld[i], &s->has_unheld[i], s->raises[i], &s->has_raises);
	else
	{
		s->unheld[i][n >> 6] |= UINT64CONST(1) << (n & 63);
		s->has_unheld[i] = true;
	}
}

/* the NaN of a float column of a sift_table as row r of the batch holds it: its leaf holds a NaN of one sign and payload */
static void
put_float(SiftF1Src *s, int i, uint32 r)
{
	Datum		d;
	bool		isnull;
	const AttrNumber att = s->col_leaf[i]->attno;
	const bool	found = sift_f1_src_fetch(&s->base, s->tag[r], &att, 1, &d, &isnull);

	SIFT_INVARIANT(found && !isnull, "row " UINT64_FORMAT " of relation %u has the NaN its leaf holds", s->tag[r], s->in.indexoid);
	if (s->in.col[i].type == SVEC_F64)
		((double *) s->data[i])[r] = s->col_leaf[i]->typid == FLOAT4OID ? sift_f4_datum_wide(d) : DatumGetFloat8(d);
	else
		((Datum *) s->data[i])[r] = d;
}

/* the rows the batch keeps whose leaf could not hold its value, read from the heap row of each */
static void
fill_exceptions(SiftF1Src *s, SiftAggBatch *b)
{
	MemoryContext old = MemoryContextSwitchTo(s->batch_cx);

	for (int i = 0; i < s->in.ncols; i++)
		for (uint32 r = 0; s->has_unheld[i] && r < b->n; r++)
		{
			const Jsonb *m;

			if (!sift_src_bit(s->unheld[i], r) || (b->mask != NULL && !sift_src_bit(b->mask, r)))
				continue;
			s->reread[r >> 6] |= UINT64CONST(1) << (r & 63);
			if (s->jkind[i] == SIFT_F1_JSON_NUM_MATCH)
			{
				if ((m = exception_member(s, i, s->tag[r])) != NULL)
					put_num_match_exception(s, i, r, m);
			}
			else if (s->jkind[i] != SIFT_F1_JSON_VALUE)
				put_float(s, i, r);
			else if ((m = exception_member(s, i, s->tag[r])) != NULL)
				put_exception(s, i, r, m);
		}
	MemoryContextSwitchTo(old);
}

void
sift_f1_src_raise(SiftAggSource *base, int col, uint64 tag)
{
	SiftF1Src	   *s = (SiftF1Src *) base;

	if (s->col_mem[col] != NULL)
	{
		Datum		doc;
		bool		isnull;

		if (sift_f1_src_fetch_doc(s, tag, s->mem_att[col], &doc, &isnull) && !isnull)
			sift_f1_member_raise(s->col_mem[col], doc, s->batch_cx);
	}
	else if (s->jkind[col] == SIFT_F1_JSON_VALUE)
	{
		const Jsonb *m = exception_member(s, col, tag);

		if (m != NULL)
			sift_agg_json_exception_raise(exception_type(s, col), s->in.col[col].jsonb_cast, (const char *) m, VARSIZE(m), s->batch_cx);
	}
	SIFT_INVARIANT(false, "row " UINT64_FORMAT " of relation %u has a value whose cast raises", tag, s->in.indexoid);
}

/* the members of the rows the batch keeps whose leaves cannot hold them: as PostgreSQL reads them from the document of the heap row the snapshot sees */
static void
fill_members(SiftF1Src *s, const SiftAggBatch *b)
{
	for (int i = 0; i < s->in.ncols; i++)
		for (uint32 r = 0; s->col_mem[i] != NULL && r < b->n; r++)
		{
			Datum		doc;
			bool		isnull,
						found;

			if (!sift_src_bit(sift_f1_member_poison(s->col_mem[i]), r) || (b->mask != NULL && !sift_src_bit(b->mask, r)))
				continue;
			s->reread[r >> 6] |= UINT64CONST(1) << (r & 63);
			found = sift_f1_src_fetch_doc(s, b->tag[r], s->mem_att[i], &doc, &isnull);
			SIFT_INVARIANT(found, "a row the aggregate scan keeps is there when its document is read");
			if (!isnull && sift_f1_member_doc(s->col_mem[i], doc, s->batch_cx, s->data[i], r, s->raises[i], &s->has_raises))
				s->valid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
			else
				s->valid[i][r >> 6] &= ~(UINT64CONST(1) << (r & 63));
		}
}

void
sift_f1_src_fill_docs(SiftF1Src *s, const SiftAggBatch *b)
{
	fill_docs(s, b);
}

void
sift_f1_src_fill_heap(SiftF1Src *s, SiftAggBatch *b, bool docs)
{
	memset(s->reread, 0, sizeof(s->reread));
	if (docs)
		fill_docs(s, b);
	fill_exceptions(s, b);
	fill_members(s, b);
	b->raises = s->has_raises ? (const uint64 *const *) s->raises : NULL;
	for (int w = 0; w < (b->n + 63) / 64; w++)
		s->rows_reread += pg_popcount64(s->reread[w]);
}

/* The heap row of tag into fslot: the version the snapshot sees of the chain an index entry names, or the row of a sift_table; false when it sees none */
bool
sift_f1_src_fetch_row(SiftF1Src *s, uint64 tag)
{
	ItemPointerData tid;
	bool		again = false,
				dead = false;

	ItemPointerSet(&tid, (BlockNumber) (tag >> 16), (OffsetNumber) (tag & 0xFFFF));
	return s->index_fetch != NULL ? table_index_fetch_tuple(s->index_fetch, &tid, s->snap, s->fslot, &again, &dead) :
		table_tuple_fetch_row_version(s->rels.heap, &tid, s->snap, s->fslot);
}

/*
 * Whether the heap row of tag has its ctid in [tid_lo, tid_hi). An index entry names the root of a HOT chain and the visible version is on the same page: the rows of the blocks between those
 * of tid_lo and tid_hi are in it, those of the two blocks are fetched
 */
static bool
tid_keeps(SiftF1Src *s, uint64 tag)
{
	const uint64 blk = tag >> 16;
	uint64		key;

	if (blk < s->tid_lo >> 16 || blk > s->tid_hi >> 16)
		return false;
	if ((blk > s->tid_lo >> 16 && blk < s->tid_hi >> 16) || s->index_fetch == NULL)
		return tag >= s->tid_lo && tag < s->tid_hi;
	if (!sift_f1_src_fetch_row(s, tag))
		return false;
	key = (uint64) ItemPointerGetBlockNumber(&s->fslot->tts_tid) << 16 | ItemPointerGetOffsetNumber(&s->fslot->tts_tid);
	return key >= s->tid_lo && key < s->tid_hi;
}

const SiftFilter *
sift_f1_src_tid_pages(SiftF1Src *s)
{
	const uint64 nblocks = (uint64) s->rd->nsb(s->src) * SIFT_SB_PAGES;
	TIDBitmap  *tbm = tbm_create(work_mem * (Size) 1024, NULL);
	const SiftFilter *f;

	for (uint64 b = s->tid_lo >> 16; s->tid_lo < s->tid_hi && b <= s->tid_hi >> 16 && b < nblocks; b++)
		tbm_add_page(tbm, (BlockNumber) b);
	f = sift_filter_build(tbm, work_mem * (Size) 1024, s->cx);
	tbm_free(tbm);
	return f;
}

/* only the rows of the batch whose heap row's ctid is in the range of the scan */
bool
sift_f1_src_tid_narrow(SiftF1Src *s, SiftAggBatch *b)
{
	const int	words = (b->n + 63) / 64;
	uint64		left = 0;

	if (b->mask != s->mask)
	{
		memset(s->mask, 0xFF, words * sizeof(uint64));
		if (b->n & 63)
			s->mask[words - 1] = (UINT64CONST(1) << (b->n & 63)) - 1;
		if (b->mask != NULL)
			for (int w = 0; w < words; w++)
				s->mask[w] &= b->mask[w];
	}
	for (int r = 0; r < b->n; r++)
		if ((s->mask[r / 64] >> (r % 64) & 1) && !tid_keeps(s, b->tag[r]))
			s->mask[r / 64] &= ~(UINT64CONST(1) << (r % 64));
	for (int w = 0; w < words; w++)
		left |= s->mask[w];
	b->mask = s->mask;
	return left != 0;
}

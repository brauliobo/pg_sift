/*
 * src/host_pg/f1_pg_eng_misc_a.c - PostgreSQL Format 1 engine misc hooks (part A).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "catalog/pg_class_d.h"
#include "nodes/tidbitmap.h"
#include "port/pg_bitutils.h"
#include "utils/fmgrprotos.h"
#include "agg/batch_source.h"
#include "agg/engine.h"
#include "agg/qual/bqual.h"
#include "agg/text_qual.h"
#include "col/col.h"
#include "col/f1/src_sel.h"
#include "col/f1/store_ops.h"
#include "col/f1/store_src.h"
#include "core/filter.h"
#include "table/f1/rel.h"
#include "core/bounds.h"
#include "agg/cost/model.h"
#include "agg/ext.h"
#include "agg/hybrid/hybrid.h"
#include "agg/scope/scope.h"
#include "agg/topn/rows.h"
#include "agg/vexpr.h"
#include "agg/vexpr/str.h"
#include "col/source_fold.h"
#include "col/f1/conn/conn.h"
#include "col/f1/reader.h"
#include "core/store/ops.h"
#include "core/tidbridge.h"
#include "table/f1/table.h"
extern bool sift_rs_eng_filter_json_types(uint64 *bits, uint32 nw, const uint8 *tags, uint32 nrow,
										  const uint32 *test_masks, uint32 nmasks, uint32 types);
#define JT_NONE 5
bool sift_f1_src_fetch_doc(SiftF1Src *s, uint64 tag, int att, Datum *doc, bool *isnull) {
	const AttrNumber heapatt = sift_f1_att_heap_column(s->lay, att);
	ExprContext *ctx;
	if (heapatt != 0)
		return sift_f1_src_fetch(&s->base, tag, &heapatt, 1, doc, isnull);
	if (!sift_f1_src_fetch_row(s, tag))
		return false;
	if (s->doc_estate == NULL) {
		MemoryContext old = MemoryContextSwitchTo(s->cx);
		s->doc_estate = CreateExecutorState();
		s->doc_expr = palloc0(s->lay->natts * sizeof(ExprState *));
		MemoryContextSwitchTo(old);
	}
	if (s->doc_expr[att - 1] == NULL) {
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
static uint8 doc_type(Datum doc, const List *path) {
	JsonbContainer *c = &DatumGetJsonbP(doc)->root;
	JsonbValue v = {0};
	foreach_node(String, key, path) {
		if (c == NULL || !JsonContainerIsObject(c) || getKeyJsonValueFromContainer(c, strVal(key), strlen(strVal(key)), &v) == NULL)
			return JT_NONE;
		c = v.type == jbvBinary ? v.val.binary.data : NULL;
	}
	switch (v.type) {
		case jbvString: return 0;
		case jbvNumeric: return 1;
		case jbvBool: return 2;
		case jbvBinary: return JsonContainerIsObject(c) ? 3 : 4;
		default: return 6;
	}
}
static void fetch_types(SiftF1Src *s, const SiftSrcLeaf *l, const uint32 *rows, int n, uint64 *bits, uint8 *tags) {
	ItemPointerData tids[SIFT_VEC_LEN];
	s->rd->tids(s->src, &s->unit, rows, n, tids);
	for (int j = 0; j < n; j++) {
		const uint64 tag = (uint64) ItemPointerGetBlockNumber(&tids[j]) << 16 | ItemPointerGetOffsetNumber(&tids[j]);
		Datum doc;
		bool isnull;
		if (sift_f1_src_fetch_doc(s, tag, l->attno, &doc, &isnull))
			tags[rows[j]] = isnull ? JT_NONE : doc_type(doc, l->path);
		else
			bits[rows[j] >> 6] &= ~(UINT64CONST(1) << (rows[j] & 63));
	}
}
static void heap_types(SiftF1Src *s, const SiftSrcLeaf *l, uint64 *bits, uint8 *tags) {
	uint32 rows[SIFT_VEC_LEN];
	int k = 0;
	for (uint32 r = 0; r < s->unit.nrow; r++) {
		if (!sift_src_bit(bits, r))
			continue;
		if (k == SIFT_VEC_LEN) {
			fetch_types(s, l, rows, k, bits, tags);
			k = 0;
		}
		rows[k++] = r;
	}
	fetch_types(s, l, rows, k, bits, tags);
}
bool sift_f1_src_filter_types(SiftF1Src *s, const SiftSrcLeaf *l, uint32 types, uint64 *bits) {
	const int nw = SIFT_COL_NWORDS(s->unit.nrow);
	uint64 *given = MemoryContextAlloc(s->unit_cx, nw * sizeof(uint64));
	uint8 *tags;
	uint32 masks[SIFT_F1_NJSON_TYPES];
	bool known, left;
	memcpy(given, bits, nw * sizeof(uint64));
	left = s->rd->filter_types(s->src, &s->unit, l->id, types, bits, &known);
	if (known)
		return left;
	memcpy(bits, given, nw * sizeof(uint64));
	tags = MemoryContextAlloc(s->unit_cx, Max(s->unit.nrow, 1));
	heap_types(s, l, bits, tags);
	for (int t = 0; t < SIFT_F1_NJSON_TYPES; t++)
		masks[t] = sift_f1_json_types[t].test;
	return sift_rs_eng_filter_json_types(bits, nw, tags, s->unit.nrow, masks, SIFT_F1_NJSON_TYPES, types);
}
void sift_f1_src_read_types(SiftF1Src *s, int i) {
	const int nw = SIFT_COL_NWORDS(s->unit.nrow);
	uint64 *bits = MemoryContextAlloc(s->unit_cx, nw * sizeof(uint64));
	bool known;
	s->jtag[i] = MemoryContextAllocZero(s->unit_cx, Max(s->unit.nrow, 1));
	for (int t = 0; t < SIFT_F1_NJSON_TYPES; t++) {
		memcpy(bits, s->bits, nw * sizeof(uint64));
		if (!s->rd->filter_types(s->src, &s->unit, s->jleaf[i]->id, sift_f1_json_types[t].test, bits, &known) && known)
			continue;
		if (!known) {
			heap_types(s, s->jleaf[i], s->bits, s->jtag[i]);
			return;
		}
		sift_rs_eng_scatter_json_tag(bits, nw, s->jtag[i], s->unit.nrow, (uint8) t);
	}
}
static void fill_docs(SiftF1Src *s, const SiftAggBatch *b) {
	for (uint32 r = 0; s->ndocs > 0 && r < b->n; r++) {
		Datum vals[SIFT_AGG_MAX_COLS];
		bool nulls[SIFT_AGG_MAX_COLS], found;
		if (b->mask != NULL && !sift_src_bit(b->mask, r))
			continue;
		found = sift_f1_src_fetch(&s->base, b->tag[r], s->doc_att, s->ndocs, vals, nulls);
		SIFT_INVARIANT(found, "a row the aggregate scan keeps is there when its document is read");
		for (int d = 0; d < s->ndocs; d++) {
			const int i = s->doc_col[d];
			MemoryContext old = MemoryContextSwitchTo(s->batch_cx);
			if (!nulls[d]) {
				s->valid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
				((Datum *) s->data[i])[r] = PointerGetDatum(PG_DETOAST_DATUM_COPY(vals[d]));
			}
			MemoryContextSwitchTo(old);
		}
	}
}
static const Jsonb *exception_member(SiftF1Src *s, int i, uint64 tag) {
	Datum doc;
	bool isnull;
	const bool found = sift_f1_src_fetch_doc(s, tag, s->col_leaf[i]->attno, &doc, &isnull);
	const char *pay;
	uint32 plen;
	SIFT_INVARIANT(found, "a row the aggregate scan keeps is there when its document is read");
	if (isnull)
		return NULL;
	if (list_length(s->col_leaf[i]->path) == 1)
		return sift_f1_json_member(doc, strVal(linitial(s->col_leaf[i]->path)));
	return sift_agg_json_payload_member((const char *) DatumGetJsonbP(doc), VARSIZE(DatumGetJsonbP(doc)), s->col_leaf[i]->path, s->batch_cx, &pay, &plen) ? (const Jsonb *) pay : NULL;
}
void sift_f1_src_put_num_match(SiftF1Src *s, int i, uint32 r, int n) {
	const SiftSrcVec *v = &s->read_vec[s->col_read[i]];
	const bool ovf = v->ovf != NULL && sift_src_bit(v->ovf, r);
	if (!ovf && v->isnull != NULL && v->isnull[r])
		return;
	if (ovf || !sift_f1_num_match(((const double *) v->data)[r], DatumGetInt64(s->in.col[i].numeric_match->constvalue), &((int64 *) s->data[i])[n])) {
		s->unheld[i][n >> 6] |= UINT64CONST(1) << (n & 63);
		s->has_unheld[i] = true;
		return;
	}
	s->valid[i][n >> 6] |= UINT64CONST(1) << (n & 63);
}
static Oid exception_type(const SiftF1Src *s, int i) { return s->in.col[i].type == SVEC_STRVIEW ? TEXTOID : s->in.col[i].typid; }
static void put_exception(SiftF1Src *s, int i, uint32 r, const Jsonb *m) {
	SiftAggJsonValue v;
	const Oid typid = exception_type(s, i);
	SiftAggJsonExc x;
	if (s->in.col[i].type == SVEC_I64 && !s->in.col[i].jint && !s->in.col[i].jsonb_cast && typid == INT8OID) {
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
void sift_f1_src_put_f8_int(SiftF1Src *s, int i, int n, double f) {
	((int64 *) s->data[i])[n] = 0;
	if (s->in.col[i].jsonb_cast)
		sift_f1_put_f8_int(s->in.col[i].typid, f, n, s->data[i], s->valid[i], s->unheld[i], &s->has_unheld[i], s->raises[i], &s->has_raises);
	else {
		s->unheld[i][n >> 6] |= UINT64CONST(1) << (n & 63);
		s->has_unheld[i] = true;
	}
}
void sift_f1_src_raise(SiftAggSource *base, int col, uint64 tag) {
	SiftF1Src *s = (SiftF1Src *) base;
	if (s->col_mem[col] != NULL) {
		Datum doc;
		bool isnull;
		if (sift_f1_src_fetch_doc(s, tag, s->mem_att[col], &doc, &isnull) && !isnull)
			sift_f1_member_raise(s->col_mem[col], doc, s->batch_cx);
	} else if (s->jkind[col] == SIFT_F1_JSON_VALUE) {
		const Jsonb *m = exception_member(s, col, tag);
		if (m != NULL)
			sift_agg_json_exception_raise(exception_type(s, col), s->in.col[col].jsonb_cast, (const char *) m, VARSIZE(m), s->batch_cx);
	}
	SIFT_INVARIANT(false, "row " UINT64_FORMAT " of relation %u has a value whose cast raises", tag, s->in.indexoid);
}
void sift_f1_src_fill_docs(SiftF1Src *s, const SiftAggBatch *b) { fill_docs(s, b); }
SiftStatus sift_cpg_src_fill_heap_rows(void *vs, void *vb, bool docs, SiftErrBuf *eb) {
	CF_TRY(eb,
		SiftF1Src *s = (SiftF1Src *) vs;
		SiftAggBatch *b = (SiftAggBatch *) vb;
		MemoryContext old;
		memset(s->reread, 0, sizeof(s->reread));
		if (docs)
			fill_docs(s, b);
		old = MemoryContextSwitchTo(s->batch_cx);
		for (int i = 0; i < s->in.ncols; i++)
			for (uint32 r = 0; s->has_unheld[i] && r < b->n; r++) {
				const Jsonb *m;
				if (!sift_src_bit(s->unheld[i], r) || (b->mask != NULL && !sift_src_bit(b->mask, r)))
					continue;
				s->reread[r >> 6] |= UINT64CONST(1) << (r & 63);
				if (s->jkind[i] == SIFT_F1_JSON_NUM_MATCH) {
					if ((m = exception_member(s, i, s->tag[r])) != NULL) {
						((int64 *) s->data[i])[r] = sift_f1_num_match_payload(s->in.col[i].numeric_match, (const char *) m, VARSIZE(m));
						s->valid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
					}
				} else if (s->jkind[i] != SIFT_F1_JSON_VALUE) {
					Datum d;
					bool isnull;
					const AttrNumber att = s->col_leaf[i]->attno;
					const bool found = sift_f1_src_fetch(&s->base, s->tag[r], &att, 1, &d, &isnull);
					SIFT_INVARIANT(found && !isnull, "row " UINT64_FORMAT " of relation %u has the NaN its leaf holds", s->tag[r], s->in.indexoid);
					if (s->in.col[i].type == SVEC_F64)
						((double *) s->data[i])[r] = s->col_leaf[i]->typid == FLOAT4OID ? sift_f4_datum_wide(d) : DatumGetFloat8(d);
					else
						((Datum *) s->data[i])[r] = d;
				} else if ((m = exception_member(s, i, s->tag[r])) != NULL) put_exception(s, i, r, m);
			}
		MemoryContextSwitchTo(old);
		for (int i = 0; i < s->in.ncols; i++)
			for (uint32 r = 0; s->col_mem[i] != NULL && r < b->n; r++) {
				Datum doc;
				bool isnull, found;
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
		b->raises = s->has_raises ? (const uint64 *const *) s->raises : NULL;
		for (int w = 0; w < (b->n + 63) / 64; w++)
			s->rows_reread += pg_popcount64(s->reread[w]);
	);
}
bool sift_f1_src_fetch_row(SiftF1Src *s, uint64 tag) {
	ItemPointerData tid;
	bool again = false, dead = false;
	ItemPointerSet(&tid, (BlockNumber) (tag >> 16), (OffsetNumber) (tag & 0xFFFF));
	return s->index_fetch != NULL ? table_index_fetch_tuple(s->index_fetch, &tid, s->snap, s->fslot, &again, &dead) : table_tuple_fetch_row_version(s->rels.heap, &tid, s->snap, s->fslot);
}
static bool tid_keeps(SiftF1Src *s, uint64 tag) {
	const uint64 blk = tag >> 16;
	uint64 key;
	if (blk < s->tid_lo >> 16 || blk > s->tid_hi >> 16)
		return false;
	if ((blk > s->tid_lo >> 16 && blk < s->tid_hi >> 16) || s->index_fetch == NULL)
		return tag >= s->tid_lo && tag < s->tid_hi;
	if (!sift_f1_src_fetch_row(s, tag))
		return false;
	key = (uint64) ItemPointerGetBlockNumber(&s->fslot->tts_tid) << 16 | ItemPointerGetOffsetNumber(&s->fslot->tts_tid);
	return key >= s->tid_lo && key < s->tid_hi;
}
const SiftFilter *sift_f1_src_tid_pages(SiftF1Src *s) {
	const uint64 nblocks = (uint64) s->rd->nsb(s->src) * SIFT_SB_PAGES;
	TIDBitmap *tbm = tbm_create(work_mem * (Size) 1024, NULL);
	const SiftFilter *f;
	for (uint64 b = s->tid_lo >> 16; s->tid_lo < s->tid_hi && b <= s->tid_hi >> 16 && b < nblocks; b++)
		tbm_add_page(tbm, (BlockNumber) b);
	f = sift_filter_build(tbm, work_mem * (Size) 1024, s->cx);
	tbm_free(tbm);
	return f;
}
static bool
tid_keeps_cb(void *arg, uint64 tag) {
	return tid_keeps((SiftF1Src *) arg, tag);
}
bool sift_f1_src_tid_narrow(SiftF1Src *s, SiftAggBatch *b) {
	if (b->mask != s->mask)
		sift_rs_eng_init_batch_mask(s->mask, b->n, b->mask);
	b->mask = s->mask;
	return sift_rs_eng_tid_narrow_loop(b->n, s->mask, b->tag, tid_keeps_cb, s);
}
static bool typed_leaf(Oid t) { return t == BOOLOID || t == INT2OID || t == INT4OID || t == INT8OID || t == FLOAT4OID || t == FLOAT8OID || t == NUMERICOID || t == TEXTOID; }
static int jsonb_key_leaf(Oid relid, bool is_table, int att, const List *path) {
	SiftF1Rel r;
	const SiftSrcLayout *lay;
	int found = -1;
	if (!is_table && get_rel_relkind(relid) != RELKIND_INDEX)
		return -1;
	r = sift_f1_rel_open(relid, is_table);
	lay = sift_f1_reader_of(is_table)->layout(r.rel);
	for (int i = 0; i < lay->nleaves && found < 0; i++) {
		const SiftSrcLeaf *l = &lay->leaf[i];
		if (l->attno == att && l->parent < 0 && l->kind == SCL_SCALAR && !l->lossy && l->name[0] != '#' && typed_leaf(l->typid) && list_length(path) == 1 && equal(l->path, path))
			found = i;
	}
	sift_f1_rel_close(&r);
	return found;
}
static int jsonb_member_leaf(Oid relid, int att, const List *path) {
	const char rk = get_rel_relkind(relid);
	const bool is_table = rk == RELKIND_RELATION || rk == RELKIND_MATVIEW;
	SiftF1Rel r;
	int leaf;
	if (!is_table && rk != RELKIND_INDEX)
		return -1;
	r = sift_f1_rel_open(relid, is_table);
	leaf = sift_f1_member_value_leaf(sift_f1_reader_of(is_table)->layout(r.rel), att, path);
	sift_f1_rel_close(&r);
	return leaf >= 0 ? leaf : jsonb_key_leaf(relid, is_table, att, path);
}
static bool jsonb_path_declared(Oid relid, bool is_table, int att, const List *path) {
	const SiftF1Rel r = sift_f1_rel_open(relid, is_table);
	const SiftSrcLayout *lay = sift_f1_reader_of(is_table)->layout(r.rel);
	bool found = false;
	for (int i = 0; i < lay->nleaves && !found; i++) {
		const SiftSrcLeaf *l = &lay->leaf[i];
		if (l->attno != att || l->parent >= 0)
			continue;
		found = l->kind == SCL_OBJECT ? (list_length(path) == list_length(l->path) + 1 && equal(list_copy_head(path, list_length(l->path)), l->path)) : equal(l->path, path);
	}
	sift_f1_rel_close(&r);
	return found;
}
static void heap_exists(SiftF1Src *s, int att, Datum key, const uint32 *rows, int n, uint64 *bits) {
	ItemPointerData tids[SIFT_VEC_LEN];
	s->rd->tids(s->src, &s->unit, rows, n, tids);
	for (int j = 0; j < n; j++) {
		const uint64 tag = (uint64) ItemPointerGetBlockNumber(&tids[j]) << 16 | ItemPointerGetOffsetNumber(&tids[j]);
		Datum doc;
		bool isnull;
		if (sift_f1_src_fetch_doc(s, tag, att, &doc, &isnull) && !isnull && DatumGetBool(DirectFunctionCall2(jsonb_exists, doc, key)))
			bits[rows[j] >> 6] |= UINT64CONST(1) << (rows[j] & 63);
	}
}
typedef struct FilterKeyCtx {
	SiftF1Src *s;
	int attno;
	Datum key;
	uint64 *bits;
} FilterKeyCtx;
static void
filter_key_flush_cb(void *arg, const uint32 *rows, int n) {
	FilterKeyCtx *c = arg;
	heap_exists(c->s, c->attno, c->key, rows, n, c->bits);
}
bool sift_f1_src_filter_key(SiftF1Src *s, const SiftF1TypeTest *t, uint64 *bits) {
	const SiftSrcLeaf *l = &s->lay->leaf[t->leaf];
	const int nw = SIFT_COL_NWORDS(s->unit.nrow);
	MemoryContext old = MemoryContextSwitchTo(s->unit_cx);
	uint64 *given = palloc(nw * sizeof(uint64));
	const Datum key = CStringGetTextDatum(strVal(linitial(l->path)));
	SiftSrcVec v = {0};
	FilterKeyCtx fctx = {s, l->attno, key, bits};
	bool known, left;
	memcpy(given, bits, nw * sizeof(uint64));
	s->rd->filter_types(s->src, &s->unit, l->id, t->types, bits, &known);
	if (!known)
		memset(bits, 0, nw * sizeof(uint64));
	else if (!t->rootless)
		s->rd->read(s->src, &s->unit, l->id, &v);
	left = sift_rs_eng_filter_key_loop((uint32) s->unit.nrow, given, bits, v.ovf, known, t->rootless, SIFT_VEC_LEN, filter_key_flush_cb, &fctx);
	MemoryContextSwitchTo(old);
	return left;
}
void sift_f1_src_read_presence(SiftF1Src *s, int i) {
	const int nw = SIFT_COL_NWORDS(s->unit.nrow);
	const SiftF1TypeTest t = {.leaf = s->jleaf[i] - s->lay->leaf, .types = SIFT_SRC_JT_ALL & ~SIFT_SRC_JT_NONE, .key = true, .rootless = s->jrootless[i]};
	uint64 *has = MemoryContextAlloc(s->unit_cx, nw * sizeof(uint64));
	memcpy(has, s->bits, nw * sizeof(uint64));
	sift_f1_src_filter_key(s, &t, has);
	s->jtag[i] = MemoryContextAlloc(s->unit_cx, Max(s->unit.nrow, 1));
	for (uint32 r = 0; r < (uint32) s->unit.nrow; r++)
		s->jtag[i][r] = sift_src_bit(has, r);
}
const SiftJsonbOps f1_jsonb_ops = {
	.key_leaf = jsonb_key_leaf, .member_leaf = jsonb_member_leaf, .key_exists = true, .key_presence = true, .unnest_keys = true, .streams = true,
	.int_casts = true, .doc_presence = true, .path_declared = jsonb_path_declared, .row_quals = true, .where_flags = true, .path_casts = true,
	.raise_after_quals = true, .raise_after_filter = true, .table_elems = true,
	.unnest_run = sift_f1_unnest_run, .unnest_arms = sift_f1_unnest_run_arms, .unnest_par = &sift_f1_unnest_par_ops
};
void sift_f1_src_bind_tests(SiftF1Src *s, const SiftF1Scan *scan) {
	SiftSrcStats st;
	const SiftTextQual *q;
	AttrNumber attno;
	memcpy(s->types, scan->types, scan->ntypes * sizeof(SiftF1TypeTest));
	s->ntypes = scan->ntypes;
	for (int t = 0; t < s->ntypes; t++)
		if (s->types[t].key) {
			s->rd->stats(s->rels.rel, &st);
			s->types[t].rootless = st.rootless[s->types[t].leaf] > 0;
		}
	for (int i = 0; s->ntexts < SIFT_F1_MAX_TEXT_TESTS && (q = sift_agg_bq_text(scan->texts, &i, &attno)) != NULL;) {
		for (int c = 0; c < s->in.ncols; c++) {
			const SiftSrcLeaf *l = s->col_leaf[c];
			if (s->in.col[c].attno == attno && s->in.col[c].type == SVEC_STRVIEW && s->in.col[c].path == NIL && l != NULL && l->vtype == SCV_CODE && l->parent < 0 && l->path == NIL && !l->wide && !l->lossy) {
				s->texts[s->ntexts++] = (SiftF1TextTest){.leaf = l->id, .q = q};
				break;
			}
		}
	}
}
static SiftColOp text_op(const SiftTextQual *q) {
	if (!q->like || q->shape == SIFT_LIKE_EQUAL)
		return SIFT_COLOP_EQ;
	return q->shape == SIFT_LIKE_CONTAINS ? SIFT_COLOP_CONTAINS : q->shape == SIFT_LIKE_PREFIX ? SIFT_COLOP_PREFIX : SIFT_COLOP_SUFFIX;
}
bool sift_f1_src_text_pass(SiftF1Src *s) {
	for (int ti = 0; ti < s->ntexts; ti++) {
		SiftF1TextTest *t = &s->texts[ti];
		SiftSrcVec v;
		const bool *pass;
		const uint32 *code;
		bool left = false;
		if (s->rd->filter_text != NULL && s->rd->filter_text(s->src, &s->unit, t->leaf, text_op(t->q), &(SiftColValue) {.v.s = (const char *) t->q->bytes, .len = t->q->len}, t->q->negate, s->bits, &left)) {
			if (!left)
				return false;
			else
				continue;
		}
		s->rd->read(s->src, &s->unit, t->leaf, &v);
		if (v.dict == NULL)
			continue;
		if (t->dict != v.dict->id) {
			const SiftSrcDict *d = v.dict;
			char buf[SIFT_SRC_DICT_ENTRY];
			uint32 len;
			uint64 *lut;
			if (t->pass != NULL) {
				pfree(t->pass);
				t->pass = NULL;
			}
			t->pass = MemoryContextAlloc(s->cx, Max(d->n, 1) * sizeof(bool));
			t->dict = d->id;
			lut = palloc0(SIFT_COL_NWORDS(Max(d->n, 1)) * sizeof(uint64));
			if (s->rd->dict_match(s->src, &s->unit, t->leaf, text_op(t->q), &(SiftColValue) {.v.s = (const char *) t->q->bytes, .len = t->q->len}, lut))
				sift_rs_eng_lut_to_pass(d->n, lut, t->q->negate, t->pass);
			else if (t->q->like && t->q->shape == SIFT_LIKE_CONTAINS && d->off != NULL && d->bytes != NULL) {
				sift_like_dict(&t->q->needle, d->n, d->off, (const uint8 *) d->bytes, lut, NULL);
				sift_rs_eng_lut_to_pass(d->n, lut, t->q->negate, t->pass);
			} else
				for (uint32 c = 0; c < d->n; c++) {
					const char *str = sift_srcdict_str(d, c, &len, buf);
					t->pass[c] = sift_text_qual_holds(t->q, (const uint8 *) str, len);
				}
			pfree(lut);
		}
		pass = t->pass;
		code = v.data;
		if (!sift_rs_eng_text_pass_rows((uint32) s->unit.nrow, s->bits, v.ovf, (const uint8 *) v.isnull, code, pass))
			return false;
	}
	return true;
}
typedef struct HybScanSetupC {
	void *src;
	void *rel_handle;
	const void *bridge;
	const void *hot;
	bool heap_decides;
	int ncols;
	int nviews;
	int col_leaf[SIFT_AGG_MAX_COLS];
	int col_slot[SIFT_AGG_MAX_COLS];
} HybScanSetupC;
typedef struct HybFoldSetupC {
	void *fold;
	int ncols;
	int npub;
	int attno[SIFT_AGG_MAX_COLS];
	int leaf[SIFT_AGG_MAX_COLS];
	int scale[SIFT_AGG_MAX_COLS];
	int vtype[SIFT_AGG_MAX_COLS];
	Oid typid[SIFT_AGG_MAX_COLS];
	SiftAggFoldCol pub_cols[SIFT_AGG_MAX_COLS];
} HybFoldSetupC;
typedef struct TestF1OpsInfoC {
	bool has_ops;
	bool sorted_by;
	bool has_unnest;
	bool has_cube;
	int lead_att;
	int key_leaf;
	int cube_dim;
	int cube_meas;
} TestF1OpsInfoC;
extern const SiftAggFoldCol *sift_rs_f1_hyb_fold_cols(const void *state, int *n_out);
extern SiftStatus sift_rs_f1_hyb_fold_batch(void *state, const uint64 *tid, const uint64 *live, const uint64 *maybe, const ColView *views, const float4 *score, int total, SiftErrBuf *eb);
extern SiftStatus sift_rs_f1_scope_key_members(void *heap, void *rel, int ord, void *snap, Oid key_type, const Datum *keys, int nkeys, Oid member_type, bool by_key, SiftScopeMembers *out, const struct SiftScopeRouter **router, SiftErrBuf *eb);
static const SiftF1ReaderOps *hyb_reader(const SiftHybridScan *s) { return sift_f1_reader_of(s->index == NULL); }
static Relation hyb_host(const SiftHybridScan *s) { return s->index != NULL ? s->index : s->heap; }
static SiftVecType hyb_vtype(SiftAggClass cls) { return cls == SAGG_C_F64 ? SVEC_F64 : cls == SAGG_C_TEXT ? SVEC_STRVIEW : SVEC_I64; }
SiftStatus sift_cpg_hyb_setup(const SiftHybridScan *s, MemoryContext cx, HybScanSetupC *out, SiftErrBuf *eb) {
	CF_TRY(eb,
		SiftF1Rel *rp = palloc(sizeof(SiftF1Rel));
		*rp = sift_f1_rel_open(RelationGetRelid(hyb_host(s)), s->index == NULL);
		const SiftSrcLayout *lay = hyb_reader(s)->layout(rp->rel);
		SiftAggInput *in = palloc0(sizeof(SiftAggInput));
		SiftAggVexpr *quals = palloc0(sizeof(SiftAggVexpr));
		bool source_quals = false;
		if (s->index == NULL)
			sift_agg_input_init_table(in, s->heap);
		else
			sift_agg_input_init_rel(in, s->index);
		out->rel_handle = rp;
		out->bridge = s->bridge;
		out->hot = s->index == NULL ? sift_tbl_chains(rp->rel) : NULL;
		out->heap_decides = s->n_ext_preds > 0;
		for (int i = 0; i < s->nleaves; i++) {
			const int leaf = s->leaves[i];
			const int att = lay->leaf[leaf].attno;
			const Oid typid = sift_f1_att_typid(lay, att);
			const SiftAggClass cls = sift_agg_class(typid);
			const SiftStoreOps *ops = sift_store_ops_for_oid(RelationGetRelid(hyb_host(s)), s->index == NULL);
			int slot = -1;
			out->col_leaf[out->ncols] = leaf;
			out->nviews = Max(out->nviews, leaf + 1);
			if (cls != SAGG_C_NONE && ops->leaf_holds(RelationGetRelid(hyb_host(s)), s->index == NULL, att, cls)) {
				for (int k = 0; k < in->ncols && slot < 0; k++) {
					if (in->col[k].attno == att)
						slot = k;
				}
				if (slot < 0) {
					slot = in->ncols;
					in->col[in->ncols++] = (SiftAggInCol) {.attno = att, .typid = typid, .type = hyb_vtype(cls)};
				}
			}
			out->col_slot[out->ncols++] = slot;
		}
		List *clauses = s->index != NULL ? sift_srcfold_scankey_quals(s->index, s->keys, s->nkeys) : s->quals != NULL ? s->quals->clauses : NIL;
		EState *estate = s->quals != NULL ? s->quals->estate : NULL;
		if (estate != NULL)
			sift_agg_input_bind(in, estate);
		if (clauses != NIL) {
			source_quals = sift_agg_vexpr_quals(cx, clauses, 1, estate != NULL ? estate->es_param_list_info : NULL, in, quals);
			out->heap_decides |= !source_quals;
		}
		out->src = sift_f1_source_open(cx, s->snap, in, source_quals ? quals : NULL, NULL);
	);
}
SiftStatus sift_cpg_hyb_teardown(SiftAggSource *src, void *rel_handle, SiftErrBuf *eb) {
	CF_TRY(eb,
		if (src != NULL)
			src->close(src);
		if (rel_handle != NULL)
			sift_f1_rel_close((SiftF1Rel *) rel_handle);
	);
}
SiftStatus sift_cpg_hyb_next(SiftAggSource *src, int *n_out, const uint64 **mask_out, const uint64 **tag_out, const SiftVec **cols_out, bool *has_next, SiftErrBuf *eb) {
	CF_TRY(eb,
		SiftAggBatch b;
		*has_next = src->next(src, &b);
		if (*has_next) {
			*n_out = b.n;
			*mask_out = b.mask;
			*tag_out = b.tag;
			*cols_out = b.col;
		}
	);
}
const uint64 *sift_cpg_hyb_hot_roots(const SiftTombLog *hot, const uint64 *tag, int n, uint64 *root) { return sift_tomb_hot_roots(hot, tag, n, root); }
SiftStatus sift_cpg_hyb_bridge_probe(const SiftTidBridge *bridge, const uint64 *tid, const uint64 *live, int n, uint64 *kept, float4 *score, int *out_kept, SiftErrBuf *eb) {
	CF_TRY(eb, *out_kept = sift_tidbridge_probe_vec(bridge, tid, live, n, kept, score));
}
SiftStatus sift_cpg_hyb_call_sink(const void *vsink, void *arg, const SiftHybridBatch *hb, SiftErrBuf *eb) {
	CF_TRY(eb,
		void (*sink)(void *, const SiftHybridBatch *) = (void (*)(void *, const SiftHybridBatch *)) vsink;
		sink(arg, hb);
	);
}
SiftStatus sift_cpg_hyb_fold_setup(const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, SiftAggScanStats *stats, MemoryContext cx, HybFoldSetupC *out, SiftErrBuf *eb) {
	CF_TRY(eb,
		const SiftF1Rel r = sift_f1_rel_open(RelationGetRelid(index != NULL ? index : heap), index == NULL);
		const SiftSrcLayout *lay = sift_f1_reader_of(index == NULL)->layout(r.rel);
		SiftSrcFold *f = sift_srcfold_new(&(SiftSrcFoldArgs) {.spec = spec, .group = g, .stats = stats, .host = index != NULL ? index : heap, .is_table = index == NULL}, sift_mem_allocset_create(cx, "sift f1 fold"));
		const SiftAggInput *in = sift_srcfold_input(f);
		out->fold = f;
		out->ncols = in->ncols;
		out->npub = 0;
		for (int i = 0; i < in->ncols; i++) {
			const SiftAggInCol *c = &in->col[i];
			const SiftSrcLeaf *l = c->attno == SIFT_AGG_SCORE_ATTNO ? NULL : sift_f1_att_leaf(lay, c->attno);
			out->attno[i] = c->attno;
			out->leaf[i] = l != NULL ? l->id : -1;
			out->scale[i] = l != NULL ? l->scale : 0;
			out->vtype[i] = (int) c->type;
			out->typid[i] = c->typid;
			if (c->attno != SIFT_AGG_SCORE_ATTNO) {
				SIFT_INVARIANT(l != NULL, "the aggregate over the rows of relation %u reads attribute %d, which no leaf of its layout holds", RelationGetRelid(r.rel), c->attno);
				out->pub_cols[out->npub++] = (SiftAggFoldCol) {.attno = c->attno, .leaf = l->id, .cls = sift_agg_class(c->typid), .scale = c->scale};
			}
		}
		sift_f1_rel_close(&r);
	);
}
SiftStatus sift_cpg_hyb_scaled_numeric(int64 x, int scale, Datum *out, SiftErrBuf *eb) {
	CF_TRY(eb, *out = sift_agg_scaled_numeric((SiftI128) {.lo = (uint64) x, .hi = x < 0 ? -1 : 0}, scale));
}
SiftStatus sift_cpg_hyb_fold_batch(SiftSrcFold *fold, SiftAggScanStats *stats, int n, SiftVec *vecs, const uint64 *mask, const uint64 *tags, SiftErrBuf *eb) {
	CF_TRY(eb,
		SiftAggBatch b = {.n = n, .col = vecs, .mask = mask, .tag = tags};
		stats->rows += n;
		sift_srcfold_batch(fold, &b);
	);
}
static void hybrid_scan(const SiftHybridScan *s, void (*sink)(void *arg, const SiftHybridBatch *batch), void *arg) { CF_CALL(NULL, sift_rs_f1_hybrid_scan(s, (const void *) sink, arg, &_sift_eb)); }
static uint64 hybrid_survey(const SiftHybridScan *s) {
	const SiftF1Rel r = sift_f1_rel_open(RelationGetRelid(hyb_host(s)), s->index == NULL);
	SiftSrcStats st;
	hyb_reader(s)->stats(r.rel, &st);
	sift_f1_rel_close(&r);
	return Max(1, (uint64) st.nrows / SIFT_GRANULE_ROWS);
}
static bool hybrid_table_has_preds(const struct SiftStoreQuals *q) { return q != NULL && q->clauses != NIL; }
static struct SiftAggScan *hybrid_fold_begin(const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation heap, Relation index, Snapshot snap, struct SiftAggScanStats *stats, bool (*recheck)(void *, uint64), void *recheck_arg) {
	CF_RET(NULL, void *, NULL, sift_rs_f1_hyb_fold_begin(spec, g, heap, index, stats, recheck, recheck_arg, &_cf_o, &_sift_eb));
}
static const struct SiftAggFoldCol *hybrid_fold_cols(const struct SiftAggScan *f, int *n) { return sift_rs_f1_hyb_fold_cols(f, n); }
static void hybrid_fold_batch_scored(struct SiftAggScan *f, const uint64 *tid, const uint64 *live, const uint64 *maybe, const void *views, const float4 *score, int total, bool (*vm_trusted)(void *), void *vm_arg) {
	CF_CALL(NULL, sift_rs_f1_hyb_fold_batch(f, tid, live, maybe, (const ColView *) views, score, total, &_sift_eb));
}
static void hybrid_fold_end(struct SiftAggScan *f) { CF_CALL(NULL, sift_rs_f1_hyb_fold_end(f, &_sift_eb)); }
const SiftHybridOps f1_hybrid_ops = {
	.scan = hybrid_scan, .survey = hybrid_survey, .table_has_preds = hybrid_table_has_preds,
	.fold_begin = hybrid_fold_begin, .fold_cols = hybrid_fold_cols, .fold_batch_scored = hybrid_fold_batch_scored, .fold_end = hybrid_fold_end
};
SiftStatus sift_cpg_scope_key_code(Oid typid, Datum d, int64 *out, SiftErrBuf *eb) { CF_TRY(eb, *out = sift_scope_key_code(typid, NULL, d)); }
SiftStatus sift_cpg_scope_key_datum(Oid typid, int64 code, Datum *out, SiftErrBuf *eb) { CF_TRY(eb, *out = sift_scope_key_datum(typid, NULL, code)); }
SiftStatus sift_cpg_scope_key_pairs(Relation heap, Relation rel, int ord, Snapshot snap, const int64 *codes, int ncodes, const SiftScopePair **pairs_out, uint32 *n_out, SiftErrBuf *eb) {
	CF_TRY(eb, *pairs_out = sift_scope_key_pairs(heap, rel, sift_scope_specs(rel)->s[ord]->key_name, NULL, snap, codes, ncodes, n_out));
}
SiftStatus sift_cpg_scope_alloc_members(uint32 n, Datum **mem_out, uint32 **nk_out, SiftErrBuf *eb) {
	CF_TRY(eb,
		*mem_out = palloc(Max(n, 1) * sizeof(Datum));
		*nk_out = palloc(Max(n, 1) * sizeof(uint32));
	);
}
static bool scope_readable(Relation rel) { return rel->rd_rel->relkind == RELKIND_INDEX && sift_scope_specs(rel) != NULL; }
static int scope_count(Relation rel) { return sift_scope_specs(rel)->n; }
static bool scope_key_codes(Oid kt, Oid t) { return sift_conn_integer_type(kt) && sift_conn_integer_type(t); }
static bool scope_layout(Relation rel, int ord, SiftScopeLayout *out) {
	const AttrNumber fk = get_attnum(rel->rd_index->indrelid, sift_scope_specs(rel)->s[ord]->fk);
	int col = 0;
	for (int i = 0; i < rel->rd_index->indnatts; i++) {
		if (rel->rd_index->indkey.values[i] == fk) {
			col = sift_conn_integer_type(TupleDescAttr(RelationGetDescr(rel), i)->atttypid) ? i + 1 : 0;
			break;
		}
	}
	*out = (SiftScopeLayout) {.member_col = col};
	return col > 0;
}
static void scope_key_members(Relation heap, Relation rel, int ord, Snapshot snap, Oid key_type, const Datum *keys, int nkeys, Oid member_type, const ScanKeyData *quals, int nquals, MemoryContext cx, bool by_key, SiftScopeMembers *out, const struct SiftScopeRouter **router) {
	sift_phase_visit(sift_resource_id(scope_members_lookup, f1_scope_key_members_visits, count));
	CF_CALL(rel, sift_rs_f1_scope_key_members(heap, rel, ord, snap, key_type, keys, nkeys, member_type, by_key, out, router, &_sift_eb));
}
static void scope_upper_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra) { sift_agg_scope_upper_paths(&sift_f1_scope_ops, root, input_rel, output_rel, extra); }
const SiftScopeOps sift_f1_scope_ops = {
	.readable = scope_readable, .nscopes = scope_count, .layout = scope_layout,
	.key_codes = scope_key_codes, .key_members = scope_key_members, .upper_paths = scope_upper_paths
};
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_f1_ops);
PG_FUNCTION_INFO_V1(sift_test_f1_topn);
PG_FUNCTION_INFO_V1(sift_test_f1_unnest);
PG_FUNCTION_INFO_V1(sift_test_f1_match);
static const SiftStoreOps *test_ops_of(Oid relid, bool is_table) {
	LockRelationOid(relid, AccessShareLock);
	const SiftStoreOps *ops = sift_store_ops_for_oid(relid, is_table);
	if (ops == NULL || strcmp(ops->name, "f1") != 0)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("Format 1 does not own relation %s", sift_rel_label(relid))));
	return ops;
}
SiftStatus sift_cpg_test_f1_ops_info(Oid relid, bool is_table, int att, TestF1OpsInfoC *out, SiftErrBuf *eb) {
	CF_TRY(eb,
		const SiftStoreOps *ops = test_ops_of(relid, is_table);
		out->has_ops = ops->order != NULL && ops->jsonb != NULL && ops->preagg != NULL;
		out->sorted_by = ops->order->sorted_by(relid, is_table, &att, 1);
		out->lead_att = is_table ? -1 : ops->order->lead_att(relid, false);
		out->key_leaf = ops->jsonb->key_leaf(relid, is_table, att, list_make1(makeString("k")));
		out->has_unnest = ops->jsonb->unnest_run != NULL;
		out->has_cube = ops->preagg != NULL && ops->preagg->keeps_cubes(relid, is_table);
		if (out->has_cube) {
			const SiftF1Rel r = sift_f1_rel_open(relid, is_table);
			SiftSrcPreagg pa = {0};
			bool found = false;
			int dim = -1, meas = -1;
			sift_f1_reader_of(is_table)->preagg(r.rel, &pa);
			for (int d = 0; pa.aggs && !found && d < pa.ndims; d++) {
				if (!pa.dim[d].ktab && pa.dim[d].nmeas > 0) {
					dim = pa.dim[d].leaf;
					meas = pa.dim[d].meas[0];
					found = true;
				}
			}
			if (found) {
				const SiftSrcLayout *lay = sift_f1_reader_of(is_table)->layout(r.rel);
				out->cube_dim = lay->leaf[dim].attno;
				out->cube_meas = lay->leaf[meas].attno;
			}
			sift_f1_rel_close(&r);
			out->has_cube = found;
		}
	);
}
SiftStatus sift_cpg_test_f1_topn_exec(FunctionCallInfo fcinfo, Oid relid, bool is_table, int att, bool desc, bool nulls_first, int k, bool has_gt, int64 gt_val, SiftErrBuf *eb) {
	CF_TRY(eb,
		ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
		const SiftStoreOps *ops = test_ops_of(relid, is_table);
		Relation rel = is_table ? table_open(sift_rel_must_exist(relid), AccessShareLock) : index_open(sift_rel_must_exist(relid), AccessShareLock);
		Relation heap = is_table ? rel : table_open(rel->rd_index->indrelid, AccessShareLock);
		AttrNumber heap_att = is_table ? att : rel->rd_index->indkey.values[att - 1];
		Oid typid = TupleDescAttr(RelationGetDescr(heap), heap_att - 1)->atttypid;
		SiftAggSpec *spec = palloc0(sizeof(SiftAggSpec));
		SiftAggScanStats stats = {0};
		ScanKeyData key = {0};
		Oid outfn;
		bool varlena;
		uint64 addr;
		uint32 source;
		int rank = 0;
		InitMaterializedSRF(fcinfo, 0);
		*spec = (SiftAggSpec) {.relid = relid, .is_table = is_table, .nkeys = 1, .key = palloc0(sizeof(SiftAggCol)), .rows = true, .topk = k, .ntopk = 1};
		spec->key[0] = (SiftAggCol) {.attno = att, .typid = typid};
		spec->topk_item[0] = (SiftAggTopKItem) {.pos = 0, .sortop = OpernameGetOprid(list_make1(makeString(desc ? ">" : "<")), typid, typid), .collid = typid == TEXTOID ? DEFAULT_COLLATION_OID : InvalidOid, .nulls_first = nulls_first};
		if (has_gt && is_table) {
			Var *var = makeVar(INDEX_VAR, att, typid, -1, InvalidOid, 0);
			Const *c = makeConst(typid, -1, InvalidOid, typid == INT4OID ? 4 : 8, typid == INT4OID ? Int32GetDatum((int32) gt_val) : Int64GetDatum(gt_val), false, true);
			OpExpr *op = (OpExpr *) make_opclause(OpernameGetOprid(list_make1(makeString(">")), typid, typid), BOOLOID, false, (Expr *) var, (Expr *) c, InvalidOid, InvalidOid);
			set_opfuncid(op);
			spec->indexqual = list_make1(op);
		} else if (has_gt) {
			ScanKeyEntryInitialize(&key, 0, att, BTGreaterStrategyNumber, typid, InvalidOid, get_opcode(OpernameGetOprid(list_make1(makeString(">")), typid, typid)), typid == INT4OID ? Int32GetDatum((int32) gt_val) : Int64GetDatum(gt_val));
		}
		SiftAggRows *rows = sift_agg_rows_new(CurrentMemoryContext, spec);
		ops->order->scan_rows(spec, rows, NULL, NULL, heap, is_table ? NULL : rel, &key, has_gt && !is_table ? 1 : 0, is_table ? ops->zone->compile_quals(heap, spec->indexqual, spec->jsonqual, CurrentMemoryContext) : NULL, GetActiveSnapshot(), NULL, &stats, NULL, NULL, NULL);
		sift_agg_rows_finish(rows);
		getTypeOutputInfo(typid, &outfn, &varlena);
		IndexFetchTableData *fetch = sift_table_index_fetch_begin(heap);
		TupleTableSlot *slot = table_slot_create(heap, NULL);
		while (sift_agg_rows_next(rows, &source, &addr)) {
			ItemPointerData tid;
			bool again = false, dead = false, isnull;
			Datum values[2], kv;
			bool nulls[2] = {false, false};
			sift_key_to_tid(addr, &tid);
			if (!table_index_fetch_tuple(fetch, &tid, GetActiveSnapshot(), slot, &again, &dead))
				elog(ERROR, "a row the scan kept is not in the heap"); /* check-errors: allow */
			kv = slot_getattr(slot, heap_att, &isnull);
			values[0] = Int32GetDatum(++rank);
			values[1] = isnull ? (Datum) 0 : CStringGetTextDatum(OidOutputFunctionCall(outfn, kv));
			nulls[1] = isnull;
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, values, nulls);
		}
		ExecDropSingleTupleTableSlot(slot);
		table_index_fetch_end(fetch);
		if (!is_table)
			table_close(heap, NoLock);
		relation_close(rel, NoLock);
		fcinfo->isnull = true;
	);
}
SiftStatus sift_cpg_test_f1_unnest_exec(FunctionCallInfo fcinfo, Oid relid, bool is_table, int att, int group_att, bool left, bool recordset, SiftErrBuf *eb) {
	CF_TRY(eb,
		ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
		const SiftStoreOps *ops = test_ops_of(relid, is_table);
		Relation rel = is_table ? table_open(sift_rel_must_exist(relid), AccessShareLock) : index_open(sift_rel_must_exist(relid), AccessShareLock);
		Relation heap = is_table ? rel : table_open(rel->rd_index->indrelid, AccessShareLock);
		AttrNumber heap_att = is_table ? att : rel->rd_index->indkey.values[att - 1];
		Oid etype = recordset ? INT4OID : get_element_type(TupleDescAttr(RelationGetDescr(heap), heap_att - 1)->atttypid);
		Oid gtype = group_att > 0 ? TupleDescAttr(RelationGetDescr(heap), (is_table ? group_att : rel->rd_index->indkey.values[group_att - 1]) - 1)->atttypid : InvalidOid;
		SiftAggSpec *spec = palloc0(sizeof(SiftAggSpec));
		SiftAggExt *x = palloc0(sizeof(SiftAggExt));
		PlanState *node = (PlanState *) makeNode(CustomScanState);
		SiftAggScanStats stats = {0};
		int nelem = recordset ? 2 : 1;
		int nkeys = nelem + (group_att > 0 ? 1 : 0);
		TupleDesc desc = CreateTemplateTupleDesc(nkeys + 1);
		Datum values[4];
		bool nulls[4];
		int at = 0;
		InitMaterializedSRF(fcinfo, 0);
		x->unnest = true;
		x->elem = (SiftAggXElem) {.fn = recordset ? SAGG_E_RECORDSET : SAGG_E_UNNEST, .attno = att, .type = etype, .left = left, .ncols = nelem};
		x->elem.col_type[0] = etype;
		x->elem.col_type[1] = TEXTOID;
		if (recordset)
			x->elem_names = list_make2(makeString("a"), makeString("b"));
		*spec = (SiftAggSpec) {.relid = relid, .is_table = is_table, .nkeys = nkeys, .key = palloc0(nkeys * sizeof(SiftAggCol)), .naggs = 1, .agg = palloc0(sizeof(SiftAggCall)), .ext = x};
		spec->agg[0] = (SiftAggCall) {.kind = SAGG_COUNT_STAR, .restype = INT8OID};
		if (group_att > 0)
			spec->key[at++] = (SiftAggCol) {.attno = group_att, .typid = gtype};
		for (int c = 0; c < nelem; c++)
			spec->key[at++] = (SiftAggCol) {.src = SAGG_SRC_ELEM, .slot = c, .typid = x->elem.col_type[c]};
		for (int i = 0; i < nkeys; i++)
			TupleDescInitEntry(desc, i + 1, NULL, spec->key[i].typid, -1, 0);
		TupleDescInitEntry(desc, nkeys + 1, NULL, INT8OID, -1, 0);
		sift_tupdesc_finalize(desc);
		BlessTupleDesc(desc);
		SiftAggGroup *g = sift_agg_group_new(spec, CurrentMemoryContext, desc);
		node->state = CreateExecutorState();
		sift_agg_exec_begin(spec, node);
		ops->jsonb->unnest_run(spec, g, heap, is_table ? NULL : rel, NULL, 0, GetActiveSnapshot(), NULL, &stats, NULL);
		FreeExecutorState(node->state);
		sift_agg_group_finish(g);
		while (sift_agg_group_next(g, values, nulls)) {
			Datum out[4] = {0};
			bool onull[4] = {true, true, true, false};
			int slot = group_att > 0 ? 0 : 1;
			for (int i = 0; i < nkeys; i++, slot++) {
				Oid fn;
				bool varlena;
				getTypeOutputInfo(spec->key[i].typid, &fn, &varlena);
				onull[slot] = nulls[i];
				out[slot] = nulls[i] ? (Datum) 0 : CStringGetTextDatum(OidOutputFunctionCall(fn, values[i]));
			}
			out[3] = values[nkeys];
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, out, onull);
		}
		if (!is_table)
			table_close(heap, NoLock);
		relation_close(rel, NoLock);
		fcinfo->isnull = true;
	);
}
SiftStatus sift_cpg_test_f1_match_extract_tids(FunctionCallInfo fcinfo, Oid relid, bool is_table, uint32 **blks_out, uint16 **offs_out, int *nt_out, void **filter_out, SiftErrBuf *eb) {
	CF_TRY(eb,
		test_ops_of(relid, is_table);
		ArrayType *tids = PG_GETARG_ARRAYTYPE_P(3);
		int nt = ArrayGetNItems(ARR_NDIM(tids), ARR_DIMS(tids));
		const ItemPointerData *t = (const ItemPointerData *) ARR_DATA_PTR(tids);
		uint32 *blks = palloc(Max(nt, 1) * sizeof(uint32));
		uint16 *offs = palloc(Max(nt, 1) * sizeof(uint16));
		for (int i = 0; i < nt; i++) {
			blks[i] = ItemPointerGetBlockNumber(&t[i]);
			offs[i] = ItemPointerGetOffsetNumber(&t[i]);
		}
		*blks_out = blks;
		*offs_out = offs;
		*nt_out = nt;
		*filter_out = sift_filter_create(CurrentMemoryContext);
		fcinfo->isnull = true;
	);
}
SiftStatus sift_cpg_test_f1_filter_add_page(SiftFilter *f, BlockNumber blk, const uint64 *offmask, SiftErrBuf *eb) { CF_TRY(eb, sift_filter_add_page(f, blk, offmask)); }
SiftStatus sift_cpg_test_f1_match_scan(ReturnSetInfo *rsi, Oid relid, bool is_table, int att, SiftFilter *f, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation rel = is_table ? table_open(sift_rel_must_exist(relid), AccessShareLock) : index_open(sift_rel_must_exist(relid), AccessShareLock);
		AttrNumber heap_att = is_table ? att : rel->rd_index->indkey.values[att - 1];
		SiftAggInput in;
		SiftAggBatch b;
		if (is_table)
			sift_agg_input_init_table(&in, rel);
		else
			sift_agg_input_init_rel(&in, rel);
		in.col[0] = (SiftAggInCol) {.attno = att, .typid = INT4OID, .type = SVEC_I32};
		in.ncols = 1;
		SiftAggSource *src = sift_f1_source_open(CurrentMemoryContext, GetActiveSnapshot(), &in, NULL, &(SiftF1Scan) {.keep = f});
		while (src->next(src, &b)) {
			for (int r = 0; r < b.n; r++) {
				Datum value;
				bool isnull;
				if (b.mask != NULL && !((b.mask[r >> 6] >> (r & 63)) & 1))
					continue;
				if (!src->fetch(src, b.tag[r], &heap_att, 1, &value, &isnull))
					continue;
				tuplestore_putvalues(rsi->setResult, rsi->setDesc, (Datum[]) {Int32GetDatum(((const int32 *) b.col[0].data)[r]), value}, (bool[]) {false, isnull});
			}
		}
		src->close(src);
		relation_close(rel, NoLock);
	);
}
Datum sift_test_f1_ops(PG_FUNCTION_ARGS) { CF_RET(NULL, size_t, 0, sift_rs_f1_ext_test_sql(0, fcinfo, &_cf_o, &_sift_eb)); }
Datum sift_test_f1_topn(PG_FUNCTION_ARGS) { CF_RET(NULL, size_t, 0, sift_rs_f1_ext_test_sql(1, fcinfo, &_cf_o, &_sift_eb)); }
Datum sift_test_f1_unnest(PG_FUNCTION_ARGS) { CF_RET(NULL, size_t, 0, sift_rs_f1_ext_test_sql(2, fcinfo, &_cf_o, &_sift_eb)); }
Datum sift_test_f1_match(PG_FUNCTION_ARGS) { CF_RET(NULL, size_t, 0, sift_rs_f1_ext_test_sql(3, fcinfo, &_cf_o, &_sift_eb)); }
#endif

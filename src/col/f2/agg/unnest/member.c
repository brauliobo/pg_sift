/*
 * col/f2/agg/unnest/member.c - a member of a document read by a path (SiftAggCol.jmember) as a column of the rows of an unnest. The pull reads a map as one more array of the row (its lengths, keys
 * and values), in which the member of each row is found by its key, and a path the index declares as the column of its leaf. The rows whose member the pull cannot hold (the slab, an exception of a
 * chunk, a key the index could not keep, a value no number) are read from the heap, the member from their document. A row whose cast
 * raises is read from the heap as well, where the quals of the statement decide it in PostgreSQL's order: the cast raises for a row they keep, as PostgreSQL's does.
 */
/* check-memory: allow-allocs the maps follow the columns of one statement, the values of a batch live in its batch context */
#include "postgres.h"

#include "access/htup_details.h"
#include "nodes/nodeFuncs.h"
#include "utils/jsonb.h"

#include "agg/vexpr/str.h"
#include "col/f2/agg/late_stats.h"
#include "col/f2/agg/unnest/int.h"
#include "col/shred/pg.h"

void
sift_f2_unnest_grow_cols(UnRun *u)
{
	int			cap;

	if (u->ncols < u->cols_cap)
		return;
	cap = u->cols_cap == 0 ? 16 : u->cols_cap * 2;
	u->cols = u->cols == NULL ? palloc0(cap * sizeof(UnCol)) : repalloc0(u->cols, u->cols_cap * sizeof(UnCol), cap * sizeof(UnCol));
	u->cols_cap = cap;
}

static void
sift_f2_unnest_grow_maps(UnRun *u)
{
	int			cap;

	if (u->nmaps < u->maps_cap)
		return;
	cap = u->maps_cap == 0 ? 4 : u->maps_cap * 2;
	u->map = u->map == NULL ? palloc0(cap * sizeof(UnMap)) : repalloc0(u->map, u->maps_cap * sizeof(UnMap), cap * sizeof(UnMap));
	u->maps_cap = cap;
}

/* the map whose values are leaf value, among those the pull reads */
static int
map_of(UnRun *u, const UnLeaves *r, int value)
{
	const int	group = r->schema->cols[value].parent;
	UnMap		m = {.group = group,.key = -1,.value = value};

	for (int i = 0; i < u->nmaps; i++)
		if (u->map[i].group == group)
			return i;
	for (int l = 0; l < r->schema->ncols; l++)
		if (r->schema->cols[l].parent == group && strstr(r->schema->cols[l].path, "#key") != NULL)
			m.key = l;
	SIFT_INVARIANT(m.key >= 0, "the map of a member the scan reads has a leaf of its keys");
	sift_f2_unnest_grow_maps(u);
	u->map[u->nmaps] = m;
	return u->nmaps++;
}

int
sift_f2_unnest_member_col(UnRun *u, const UnLeaves *r, const SiftAggCol *c)
{
	const bool	length = r->schema->cols[c->jleaf - 1].kind == SIFT_COLK_GROUP;
	const int	map = !length && r->schema->cols[c->jleaf - 1].parent >= 0 ? 1 + map_of(u, r, c->jleaf - 1) : 0;
	const int	leaf = map > 0 ? u->map[map - 1].group : c->jleaf - 1;
	List	   *path = sift_agg_member_path(u->spec, c->jmember);
	const Const *numeric_match = sift_agg_member_numeric_match(u->spec, c->jmember);
	const char *key = length ? "" : strVal(llast(path));

	SIFT_INVARIANT(c->typid == FLOAT8OID || c->typid == FLOAT4OID || c->typid == INT8OID ||
				   c->typid == INT4OID || c->typid == INT2OID ||
				   (c->typid == BOOLOID && (c->jsonb_cast || numeric_match != NULL)),
				   "an unnest member column is a float, integer, or boolean");
	for (int i = 0; i < u->ncols; i++)
		if (u->cols[i].member && u->cols[i].leaf == leaf && u->cols[i].jsonb_cast == c->jsonb_cast && u->cols[i].typid == c->typid &&
			equal(u->cols[i].numeric_match, numeric_match) && strcmp(u->cols[i].key, key) == 0)
			return i;
	sift_f2_unnest_grow_cols(u);
	u->cols[u->ncols] = (UnCol) {.leaf = leaf,.cls = sift_agg_class(c->typid),.json = true,.typid = c->typid,.read = true,.jsonb_cast = c->jsonb_cast,
		.heap_att = heap_attno(u, c->attno),.key = key,.keylen = strlen(key),.member = true,.map = map,.path = path,.length = length,
		.ileaf = !length && map == 0 && r->schema->cols[leaf].store == SIFT_COLS_INT,.numeric_match = numeric_match};
	return u->ncols++;
}

static void
put_match(UnRun *u, int i, uint32 r, bool match)
{
	((int64 *) u->jdata[i])[r] = match;
	u->jvalid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
}

/* the cast of the member the leaves hold (a number) or the heap gives (a jsonb), at row r of the column; false when the cast raises, which it does not */
static bool
put(UnRun *u, int i, uint32 r, bool number, double f, const char *pay, uint32 len)
{
	const UnCol *c = &u->cols[i];
	SiftAggJsonValue val = {.value = Float8GetDatum(f)};
	SiftAggJsonExc res = SAGG_JX_VALUE;

	if (!number && c->numeric_match != NULL)
	{
		const int64 wanted = DatumGetInt64(c->numeric_match->constvalue);
		int64		num;

		put_match(u, i, r, sift_shred_held_int(pay, len, &num) && num == wanted);
		return true;
	}
	if (number && c->cls != SAGG_C_F64 && sift_agg_json_float_int(c->typid, f, &val.value) != SAGG_JX_VALUE)
		return false;
	if (!number)
		res = sift_agg_json_exception_read(c->typid, c->jsonb_cast, pay, len, u->bcx, &val);
	if (res == SAGG_JX_RAISES)
		return false;
	if (res != SAGG_JX_VALUE)
		return true;
	if (c->cls == SAGG_C_F64)
		((double *) u->jdata[i])[r] = number ? f : sift_agg_json_float(c->typid, val.value);
	else
		((int64 *) u->jdata[i])[r] = sift_agg_json_int(c->typid, val.value);
	u->jvalid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
	return true;
}

/* the number of elements of the list of a row of the heap; false for a value that is no array, for which jsonb_array_length raises */
static bool
put_length(UnRun *u, int i, uint32 r, const char *pay, uint32 len)
{
	int64		n;

	if (!sift_agg_json_array_length(pay, len, u->bcx, &n))
		return false;
	((int64 *) u->jdata[i])[r] = n;
	u->jvalid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
	return true;
}

/* row r of the batch has a member whose cast raises: the row is read from the heap, where the quals of the statement decide whether PostgreSQL reaches the cast */
static void
raised(UnRun *u, uint32 r)
{
	u->raised[r >> 6] |= UINT64CONST(1) << (r & 63);
}

/* the member of row r from the document jb (NULL if SQL NULL); false when its cast raises, which raise makes it do */
static bool
doc_member(UnRun *u, int i, uint32 r, const Jsonb *jb, bool raise)
{
	const UnCol *c = &u->cols[i];
	MemoryContext old = MemoryContextSwitchTo(u->bcx);
	const char *pay;
	uint32		len;
	bool		ok = true;

	if (jb != NULL && sift_agg_json_payload_member((const char *) jb, VARSIZE(jb), c->path, u->bcx, &pay, &len))
		ok = c->length ? put_length(u, i, r, pay, len) : put(u, i, r, false, 0, pay, len);
	if (!ok && raise && c->length)
		sift_agg_json_array_length_raise(pay, len, u->bcx);
	if (!ok && raise)
		sift_agg_json_exception_raise(c->typid, c->jsonb_cast, pay, len, u->bcx);
	MemoryContextSwitchTo(old);
	return ok;
}

/* the member of row r from the document of the heap row in the slot of the vet; false when its cast raises, which raise makes it do (a row the quals of the statement keep) */
static bool
slot_member(UnRun *u, int i, uint32 r, bool raise)
{
	const UnCol *c = &u->cols[i];
	MemoryContext old = MemoryContextSwitchTo(u->bcx);
	bool		isnull;
	const Datum doc = slot_getattr(u->vet.slot, c->heap_att, &isnull);
	const Jsonb *jb = isnull ? NULL : DatumGetJsonbP(doc);

	MemoryContextSwitchTo(old);
	return doc_member(u, i, r, jb, raise);
}

/* shared 1 doc reread per surviving (tid, heap_att) in the current batch */
static const Jsonb *
unnest_row_doc(UnRun *u, AttrNumber att, uint64 tid)
{
	MemoryContext old;
	bool		isnull;
	Datum		doc;
	Jsonb	   *jb = NULL;

	for (int k = 0; k < u->doc_cache_n; k++)
		if (u->doc_cache[k].tid == tid && u->doc_cache[k].att == att)
		{
			SIFT_EL_ADD(SIFT_EL_DOC_REREAD_CACHE_HITS, 1);
			return u->doc_cache[k].isnull ? NULL : u->doc_cache[k].jb;
		}
	if (!u->doc_cache_has_tid || u->doc_cache_last_tid != tid)
	{
		const bool	found = sift_agg_vet_fetch(&u->vet, tid);

		SIFT_INVARIANT(found, "a row the aggregate scan keeps is there when its map is read");
		u->doc_cache_last_tid = tid;
		u->doc_cache_has_tid = true;
		u->stats->heap_reread_rows++;
	}
	SIFT_EL_ADD(SIFT_EL_DOC_REREADS, 1);
	doc = slot_getattr(u->vet.slot, att, &isnull);
	if (!isnull)
	{
		old = MemoryContextSwitchTo(u->bcx);
		jb = DatumGetJsonbP(doc);
		SIFT_EL_ADD(SIFT_EL_PARENT_DETOASTS, 1);
		MemoryContextSwitchTo(old);
	}
	if (u->doc_cache_n == u->doc_cache_cap)
	{
		const int	ncap = u->doc_cache_cap == 0 ? 16 : u->doc_cache_cap * 2;

		old = MemoryContextSwitchTo(u->bcx);
		u->doc_cache = u->doc_cache == NULL ? palloc(ncap * sizeof(UnDocCacheEntry)) : repalloc(u->doc_cache, ncap * sizeof(UnDocCacheEntry));
		u->doc_cache_cap = ncap;
		MemoryContextSwitchTo(old);
	}
	u->doc_cache[u->doc_cache_n++] = (UnDocCacheEntry) {.tid = tid,.att = att,.isnull = isnull,.jb = jb};
	return jb;
}

/* the member of a row the pull cannot hold, from the document of its row of the heap */
static void
heap_member(UnRun *u, int i, uint64 tid, uint32 r)
{
	const Jsonb *jb = unnest_row_doc(u, u->cols[i].heap_att, tid);

	if (!doc_member(u, i, r, jb, false))
		raised(u, r);
}

/* the number a leaf holds of the member at row r: the document's when the integer of its cast is not known from the leaf */
static void
number_member(UnRun *u, int i, uint64 tid, uint32 r, double f)
{
	Datum		ignored;

	if (u->cols[i].numeric_match != NULL)
	{
		const int64 wanted = DatumGetInt64(u->cols[i].numeric_match->constvalue);

		if (f == (double) wanted && !sift_f8_exact_int(f))
			heap_member(u, i, tid, r);
		else
			put_match(u, i, r, f == (double) wanted);
		return;
	}
	if (u->cols[i].cls != SAGG_C_F64 &&
		(!u->cols[i].jsonb_cast || sift_agg_json_float_int(u->cols[i].typid, f, &ignored) == SAGG_JX_INEXACT))
		heap_member(u, i, tid, r);
	else if (!put(u, i, r, true, f, NULL, 0))
		raised(u, r);
}

static uint32
resolve_un_dict_code(UnCol *c, const SiftGranuleDict *dict)
{
	if (c->key_dict == dict && c->key_dict_gen == dict->gcx_gen)
		return c->key_code;
	c->key_dict = dict;
	c->key_dict_gen = dict->gcx_gen;
	c->key_code = UINT32_MAX;
	SIFT_EL_ADD(SIFT_EL_MAP_DICT_RESOLUTIONS, 1);
	for (uint32 code = 0; code < dict->n; code++)
	{
		const uint32 clen = dict->off[code + 1] - dict->off[code];

		if (clen == (uint32) c->keylen && memcmp(dict->bytes + dict->off[code], c->key, clen) == 0)
		{
			c->key_code = code;
			break;
		}
	}
	return c->key_code;
}

/* the element of the member in the elements [lo, hi) of a row, SIFT_GATHER_NONE for none; false when a key is one the index could not keep */
static bool
find(UnCol *c, const SiftF2ElemStream *es, uint32 lo, uint32 hi, uint32 *at)
{
	*at = SIFT_GATHER_NONE;
	if (es->child_type[0] == SVEC_DICT32 && es->child_dict[0] != NULL)
	{
		const uint32 *codes = (const uint32 *) es->child_data[0];
		const uint32 target = resolve_un_dict_code(c, es->child_dict[0]);

		for (uint32 e = lo; e < hi; e++)
		{
			if (!((es->child_valid[0][e >> 6] >> (e & 63)) & 1))
				return false;
			if (codes[e] == target)
				*at = e;
		}
		return true;
	}
	{
		const SiftStrView *keys = es->child_data[0];

		for (uint32 e = lo; e < hi; e++)
		{
			if (!((es->child_valid[0][e >> 6] >> (e & 63)) & 1))
				return false;
			if (keys[e].len == (uint32) c->keylen && memcmp(sift_vstr_bytes(&keys[e]), c->key, c->keylen) == 0)
				*at = e;
		}
	}
	return true;
}

/* the member of a map at row r: the number its element of the key holds, none, or the heap's when the pull cannot hold the map of the row */
static void
map_member(UnRun *u, int i, const SiftF2ExtBatch *b, uint32 r)
{
	UnCol	   *c = &u->cols[i];
	const SiftF2ElemStream *es = &b->elem[u->nst + c->map - 1];
	uint32		at;

	if (((es->poison[r >> 6] >> (r & 63)) & 1) || !find(c, es, es->layout.offsets[r], es->layout.offsets[r + 1], &at))
		heap_member(u, i, b->tid[r], r);
	else if (at != SIFT_GATHER_NONE)
	{
		if ((es->child_valid[1][at >> 6] >> (at & 63)) & 1)
			number_member(u, i, b->tid[r], r, ((const double *) es->child_data[1])[at]);
		else if (c->numeric_match != NULL)
			put_match(u, i, r, false);
	}
}

void
sift_f2_unnest_member_column(UnRun *u, int i, const SiftF2ExtBatch *b, const SiftBatchSel *bs)
{
	const SiftVec *leaf = &b->col[i];

	memset(u->jvalid[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (int w = 0; w < (b->n + 63) / 64; w++)
		for (uint64 bits = bs->mask[w] & ~b->elem->poison[w]; bits != 0; bits &= bits - 1)
		{
			const uint32 r = w * 64 + (uint32) __builtin_ctzll(bits);

			if (u->cols[i].map > 0)
				map_member(u, i, b, r);
			else if ((u->cols[i].length || u->cols[i].ileaf) && (leaf->all_valid || ((leaf->valid[r >> 6] >> (r & 63)) & 1)))
			{
				((int64 *) u->jdata[i])[r] = ((const int64 *) leaf->data)[r];
				u->jvalid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
			}
			else if (leaf->all_valid || ((leaf->valid[r >> 6] >> (r & 63)) & 1))
				number_member(u, i, b->tid[r], r, ((const double *) leaf->data)[r]);
			else
				heap_member(u, i, b->tid[r], r);
		}
	u->fv[i] = (SiftVec) {.data = u->jdata[i],.valid = u->jvalid[i],.len = b->n,.all_valid = false,.dense = true,.type = u->cols[i].cls == SAGG_C_F64 ? SVEC_F64 : SVEC_I64};
}

void
sift_f2_unnest_member_heap_col(UnRun *u, int i, uint32 r)
{
	if (u->cols[i].member)
		(void) slot_member(u, i, r, true);
}

/*
 * col/f2/agg/member.c - a member of a document that a column of the scan reads by a path (SiftAggCol.jmember) and converts as the statement does: of a map (`doc.* float8`, `doc.a.* text`), found
 * by its key, where the group leaf of the map gives each row the number of its members, which follow those of the rows before it in the leaves of the keys and of the values; of a path the index
 * declares, its leaf. A value the leaf could not hold is the payload of its exception, and so is a map the leaves could not hold (more members than the index keeps, or no object, which has none);
 * a row whose leaves cannot answer (a key the index could not keep) is read again by its address, and its member is the one of its document.
 */
/* check-memory: allow-allocs the member of a column follows the columns of one statement, the payloads of a batch live in its batch context */
#include "postgres.h"

#include "access/htup_details.h"
#include "executor/tuptable.h"
#include "nodes/makefuncs.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/jsonb.h"
#include "utils/builtins.h"
#include "utils/numeric.h"

#include "agg/vexpr/str.h"
#include "col/f2/agg/late_stats.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/store/store.h"
#include "col/shred/pg.h"
#include "core/memtrack.h"

typedef enum CellKind
{
	MC_NULL,
	MC_JNULL,					/* a JSON null the leaf holds: NULL as a value, a value no number equals */
	MC_FLOAT,					/* f: the number a float8 leaf holds */
	MC_INT,						/* i: the integer an integer leaf holds */
	MC_TEXT,					/* str: the string a text leaf holds */
	MC_JSONB					/* pay: the jsonb of the member */
} CellKind;

typedef struct Cell
{
	CellKind	kind;
	double		f;
	int64		i;
	SiftStrView str;
	const char *pay;
	uint32		plen;
} Cell;

AggMember *
sift_f2_agg_member_new(const AggScan *s, const SiftAggCol *c)
{
	const SiftColSchema *sch = sift_f2_store_open(s->host)->schema;
	List	   *path = sift_agg_member_path(s->spec, c->jmember);
	const AttrNumber doc_att = s->is_table ? c->attno : s->host->rd_index->indkey.values[c->attno - 1];
	const Const *numeric_match = sift_agg_member_numeric_match(s->spec, c->jmember);
	const char *name;
	AggMember   *m = palloc(sizeof(AggMember));

	if (sch->cols[c->jleaf - 1].kind == SIFT_COLK_GROUP)
	{
		*m = (AggMember) {.group = c->jleaf - 1,.key = -1,.path = path,.doc_att = doc_att,.length = true};
		return m;
	}
	name = strVal(llast(path));
	*m = (AggMember) {.group = sch->cols[c->jleaf - 1].parent,.key = -1,.name = name,.len = strlen(name),.path = path,.doc_att = doc_att,.numeric_match = numeric_match};
	for (int l = 0; m->group >= 0 && l < sch->ncols; l++)
		if (sch->cols[l].parent == m->group && strstr(sch->cols[l].path, "#key") != NULL)
			m->key = l;
	if (c->typid == BOOLOID && !c->jsonb_cast && numeric_match == NULL)
		m->key_datum = cstring_to_text(name);
	SIFT_INVARIANT(m->group < 0 || m->key >= 0, "the map of a member the scan reads has a leaf of its keys");
	return m;
}

void
sift_f2_agg_member_end(AggScan *s)
{
	if (s->reread.heap != NULL)
		sift_agg_vet_end(&s->reread);
}

static uint32
row_members(const AggCol *c, const ColView *views, int r)
{
	return c->member->group < 0 || views[c->member->group].isnull[r] ? 0 : (uint32) views[c->member->group].i[r];
}

static Cell
jsonb_cell(AggScan *s, const char *payload, uint32 len, const char *name)
{
	Cell		c = {.kind = MC_JSONB};

	return sift_agg_json_payload_member(payload, len, list_make1(makeString((char *) name)), s->batch_cx, &c.pay, &c.plen) ? c : (Cell) {.kind = MC_NULL};
}

static bool
numeric_text_int(Jsonb *jb, const AggCol *c, int64 *out)
{
	const char *key = c->member->name;
	JsonbValue	val;
	bool		err = false;

	if (c->jsonb_cast || (c->typid != INT2OID && c->typid != INT4OID && c->typid != INT8OID) || list_length(c->member->path) != 1 || !JB_ROOT_IS_OBJECT(jb) ||
		getKeyJsonValueFromContainer(&jb->root, key, c->member->len, &val) == NULL || val.type != jbvNumeric ||
		DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum(val.val.numeric))) != 0)
		return false;
	*out = sift_numeric_int8(val.val.numeric, &err);
	return !err && (c->typid == INT8OID || (c->typid == INT4OID ? *out >= PG_INT32_MIN && *out <= PG_INT32_MAX : *out >= PG_INT16_MIN && *out <= PG_INT16_MAX));
}

Jsonb *
sift_f2_agg_doc_cache_get(SiftAggVet *vet, SiftAggScanStats *stats, MemoryContext batch_cx,
						  SiftAggDocCacheEntry **cache, int *cache_n, int *cache_cap,
						  bool *has_tid, uint64 *last_tid, AttrNumber att, uint64 tid)
{
	MemoryContext old;
	bool		isnull;
	Datum		doc;
	Jsonb	   *jb = NULL;

	for (int i = 0; i < *cache_n; i++)
		if ((*cache)[i].tid == tid && (*cache)[i].att == att)
		{
			SIFT_EL_ADD(SIFT_EL_DOC_REREAD_CACHE_HITS, 1);
			return (*cache)[i].isnull ? NULL : (*cache)[i].jb;
		}
	if (!*has_tid || *last_tid != tid)
	{
		SIFT_INVARIANT(sift_agg_vet_fetch(vet, tid), "a row the aggregate scan keeps is there when its member is read");
		*last_tid = tid;
		*has_tid = true;
		stats->heap_reread_rows++;
	}
	SIFT_EL_ADD(SIFT_EL_DOC_REREADS, 1);
	doc = slot_getattr(vet->slot, att, &isnull);
	if (!isnull)
	{
		old = MemoryContextSwitchTo(batch_cx);
		jb = DatumGetJsonbP(doc);
		SIFT_EL_ADD(SIFT_EL_PARENT_DETOASTS, 1);
		MemoryContextSwitchTo(old);
	}
	if (*cache_n == *cache_cap)
	{
		const int	ncap = *cache_cap == 0 ? 16 : *cache_cap * 2;

		old = MemoryContextSwitchTo(batch_cx);
		*cache = *cache == NULL ? palloc(ncap * sizeof(SiftAggDocCacheEntry)) : repalloc(*cache, ncap * sizeof(SiftAggDocCacheEntry));
		*cache_cap = ncap;
		MemoryContextSwitchTo(old);
	}
	(*cache)[(*cache_n)++] = (SiftAggDocCacheEntry) {.tid = tid,.att = att,.isnull = isnull,.jb = jb};
	return jb;
}

static Jsonb *
row_doc(AggScan *s, const AggCol *c, uint64 tid)
{
	if (s->reread.heap == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(s->cx);

		sift_agg_vet_begin(&s->reread, s->rows_rel, s->rows_snap, s->stats);
		MemoryContextSwitchTo(old);
	}
	return sift_f2_agg_doc_cache_get(&s->reread, s->stats, s->batch_cx,
									 &s->doc_cache, &s->doc_cache_n, &s->doc_cache_cap,
									 &s->doc_cache_has_tid, &s->doc_cache_last_tid,
									 c->member->doc_att, tid);
}

/* the column is whether the map has the member (`doc -> 'a' ? 'k'`), not the equality of its number with an integer */
static bool
tests_key(const AggCol *c)
{
	return c->member->group >= 0 && c->member->key_datum != NULL;
}

static Cell
row_cell(AggScan *s, const AggCol *c, uint64 tid)
{
	Jsonb	   *jb = row_doc(s, c, tid);
	Cell		m = {.kind = MC_JSONB};

	if (jb == NULL)
		return (Cell) {.kind = MC_NULL};
	if (tests_key(c))
		return (Cell) {.kind = MC_INT,.i = DatumGetBool(DirectFunctionCall2(jsonb_exists, JsonbPGetDatum(jb), PointerGetDatum(c->member->key_datum)))};
	if (c->member->numeric_match == NULL && !c->member->length && numeric_text_int(jb, c, &m.i))
	{
		m.kind = MC_INT;
		return m;
	}
	return sift_agg_json_payload_member((const char *) jb, VARSIZE(jb), c->member->path, s->batch_cx, &m.pay, &m.plen) ? m : (Cell) {.kind = MC_NULL};
}

/* a row whose leaves hold no map: no document or no value at the map (no member), a value that is no object (no member either), or a map the index cut, whose payload holds it whole */
static Cell
cut_cell(AggScan *s, const AggCol *c, const ColView *g, int r, uint64 tid)
{
	if (g->tag == NULL || g->tag[r] != SIFT_COLTAG_OBJECT)
		return tests_key(c) ? row_cell(s, c, tid) : (Cell) {.kind = MC_NULL};
	if (g->xpay == NULL || g->xpay[r] == NULL)
		return row_cell(s, c, tid);
	const Cell	m = jsonb_cell(s, g->xpay[r], g->xplen[r], c->member->name);

	return tests_key(c) ? (Cell) {.kind = MC_INT,.i = m.kind != MC_NULL} : m;
}

/* the value at i of a leaf of numbers or strings: the value it holds, the payload of the exception of a value it could not hold, or none */
static Cell
leaf_cell(const AggScan *s, const ColView *v, uint32 i)
{
	if (!v->isnull[i] && v->kind == SIFT_CELL_STR)
		return (Cell) {.kind = MC_TEXT,.str = sift_f2_agg_text_view(v, (int) i, s->is_table)};
	if (!v->isnull[i])
		return v->kind == SIFT_CELL_F8 ? (Cell) {.kind = MC_FLOAT,.f = v->f[i]} : (Cell) {.kind = MC_INT,.i = v->i[i]};
	if (v->xpay != NULL && v->xpay[i] != NULL)
		return (Cell) {.kind = MC_JSONB,.pay = v->xpay[i],.plen = v->xplen[i]};
	return (Cell) {.kind = v->tag != NULL && v->tag[i] == SIFT_COLTAG_JNULL ? MC_JNULL : MC_NULL};
}

/* a JSON value of the type of the tag that is no array: jsonb_array_length of it raises PostgreSQL's error for an object or for a scalar */
static Cell
not_array_cell(AggScan *s, uint8 tag)
{
	MemoryContext old = MemoryContextSwitchTo(s->batch_cx);
	Jsonb	   *jb = DatumGetJsonbP(DirectFunctionCall1(jsonb_in, CStringGetDatum(tag == SIFT_COLTAG_OBJECT ? "{}" : "null")));

	MemoryContextSwitchTo(old);
	return (Cell) {.kind = MC_JSONB,.pay = (const char *) jb,.plen = VARSIZE(jb)};
}

/* the list of row r: the number of its elements the group holds, the whole list of one the index cut (its payload, or the row read again), a value that is no array, or none (no value, a SQL NULL) */
static Cell
length_cell(AggScan *s, const AggCol *c, const ColView *g, int r, uint64 tid)
{
	const uint8 tag = g->tag != NULL ? g->tag[r] : SIFT_COLTAG_UNKNOWN;

	if (!g->isnull[r])
		return (Cell) {.kind = MC_INT,.i = g->i[r]};
	if (tag == SIFT_COLTAG_ARRAY)
		return g->xpay != NULL && g->xpay[r] != NULL ? (Cell) {.kind = MC_JSONB,.pay = g->xpay[r],.plen = g->xplen[r]} : row_cell(s, c, tid);
	return (tag >= SIFT_COLTAG_STRING && tag <= SIFT_COLTAG_OBJECT) || tag == SIFT_COLTAG_JNULL ? not_array_cell(s, tag) : (Cell) {.kind = MC_NULL};
}

/* the member of row r, whose elements are [first, first + n) of the leaves of the keys and the values of its map; of a path the index declares, its leaf */
static Cell
leaves_cell(AggScan *s, const AggCol *c, const ColView *views, int r, uint32 first, uint32 n, uint64 tid)
{
	const ColView *g,
			   *k,
			   *v = &views[c->leaf];
	bool		lost = false;

	if (c->member->length)
		return length_cell(s, c, v, r, tid);
	if (c->member->group < 0)
		return leaf_cell(s, v, (uint32) r);
	g = &views[c->member->group];
	k = &views[c->member->key];
	if (g->isnull[r])
		return cut_cell(s, c, g, r, tid);
	for (uint32 e = first; e < first + n; e++)
	{
		SiftStrView key = sift_f2_agg_text_view(k, (int) e, false);

		lost |= k->isnull[e];
		if (!k->isnull[e] && key.len == c->member->len && memcmp(sift_vstr_bytes(&key), c->member->name, key.len) == 0)
		{
			if (tests_key(c))
				return (Cell) {.kind = MC_INT,.i = 1};
			const Cell	m = leaf_cell(s, v, e);

			return c->typid == JSONBOID && m.kind != MC_JSONB ? row_cell(s, c, tid) : m;
		}
	}
	return lost ? row_cell(s, c, tid) : tests_key(c) ? (Cell) {.kind = MC_INT} : (Cell) {.kind = MC_NULL};
}

/*
 * the member of row r: the one of its document when the integer the cast gives of the number its leaf holds is not known from the leaf; of an equality with an integer, a float8 value
 * below SIFT_F8_EXACT_INT that is the integer is exactly its number (col/shred/dec.c), and only one past it is read from the document
 */
/* Convert a resolved leaf cell (value or exception) into the statement's member cell. */
static Cell
finish_member_cell(AggScan *s, const AggCol *c, Cell m, uint64 tid)
{
	Datum		ignored;

	if (c->member->numeric_match != NULL)
	{
		const int64 wanted = DatumGetInt64(c->member->numeric_match->constvalue);
		const Cell value = m.kind == MC_FLOAT && m.f == (double) wanted && !sift_f8_exact_int(m.f) ? row_cell(s, c, tid) : m;
		int64		number;
		bool		equal = value.kind == MC_FLOAT && value.f == (double) wanted;

		if (value.kind == MC_NULL)
			return value;
		if (value.kind == MC_JSONB)
		{
			MemoryContext old = MemoryContextSwitchTo(s->batch_cx);

			equal = sift_shred_held_int(value.pay, value.plen, &number) && number == wanted;
			MemoryContextSwitchTo(old);
		}
		return (Cell) {.kind = MC_INT,.i = equal};
	}
	if (m.kind == MC_INT && c->typid == TEXTOID)
		return row_cell(s, c, tid);
	if (m.kind == MC_FLOAT && c->cls != SAGG_C_F64 &&
		(!c->jsonb_cast || sift_agg_json_float_int(c->typid, m.f, &ignored) == SAGG_JX_INEXACT))
		return row_cell(s, c, tid);
	return m;
}

static Cell
member_cell(AggScan *s, const AggCol *c, const ColView *views, int r, uint32 first, uint32 n, uint64 tid)
{
	return finish_member_cell(s, c, leaves_cell(s, c, views, r, first, n, tid), tid);
}

/* the cell as the value of the column at i: false when its cast raises, or the list is no array */
static bool
put_cell(AggScan *s, AggCol *c, int i, const Cell *m)
{
	SiftAggJsonValue val = {0};
	SiftAggJsonExc res = SAGG_JX_NULL;
	int64		n = m->i;

	if (c->member->length && m->kind != MC_NULL)
	{
		if (m->kind == MC_JSONB && !sift_agg_json_array_length(m->pay, m->plen, s->batch_cx, &n))
			return false;
		((int64 *) c->vec.data)[i] = n;
		c->valid[i >> 6] |= UINT64CONST(1) << (i & 63);
		return true;
	}

	if (c->typid == JSONBOID && m->kind == MC_JSONB)
	{
		Datum	   *data = c->vec.data;

		data[i] = PointerGetDatum(m->pay);
		c->valid[i >> 6] |= UINT64CONST(1) << (i & 63);
		return true;
	}
	if (m->kind == MC_FLOAT && c->cls == SAGG_C_F64)
	{
		((double *) c->vec.data)[i] = m->f;
		c->valid[i >> 6] |= UINT64CONST(1) << (i & 63);
		return true;
	}
	else if (m->kind == MC_FLOAT)
		res = sift_agg_json_float_int(c->typid, m->f, &val.value);
	else if (m->kind == MC_JSONB)
		res = sift_agg_json_exception_read(c->typid, c->jsonb_cast, m->pay, m->plen, s->batch_cx, &val);
	if (m->kind == MC_TEXT)
		((SiftStrView *) c->vec.data)[i] = m->str;
	SIFT_INVARIANT(m->kind != MC_INT || c->cls != SAGG_C_TEXT, "an integer member of the aggregate scan is no text column");
	if (m->kind == MC_INT)
		((int64 *) c->vec.data)[i] = m->i;
	if (m->kind == MC_TEXT || m->kind == MC_INT)
	{
		c->valid[i >> 6] |= UINT64CONST(1) << (i & 63);
		return true;
	}
	if (res != SAGG_JX_VALUE)
		return res != SAGG_JX_RAISES;
	if (c->typid == TEXTOID)
		((SiftStrView *) c->vec.data)[i] = sift_vstr_make(val.text, val.tlen);
	else if (c->cls == SAGG_C_F64)
		((double *) c->vec.data)[i] = sift_agg_json_float(c->typid, val.value);
	else
		((int64 *) c->vec.data)[i] = sift_agg_json_int(c->typid, val.value);
	c->valid[i >> 6] |= UINT64CONST(1) << (i & 63);
	return true;
}

/* Resolves a map key once per dictionary generation, caching the code in caller-owned slots. */
uint32
sift_f2_agg_dict_resolve_cached(const SiftGranuleDict **cache_dict, uint64 *cache_gen, uint32 *cache_code,
								const SiftGranuleDict *dict, uint64 gen, const char *name, uint32 len)
{
	if (*cache_dict == dict && *cache_gen == gen)
		return *cache_code;
	*cache_dict = dict;
	*cache_gen = gen;
	*cache_code = UINT32_MAX;
	SIFT_EL_ADD(SIFT_EL_MAP_DICT_RESOLUTIONS, 1);
	for (uint32 code = 0; code < dict->n; code++)
	{
		const uint32 clen = dict->off[code + 1] - dict->off[code];

		if (clen == len && memcmp(dict->bytes + dict->off[code], name, clen) == 0)
		{
			*cache_code = code;
			break;
		}
	}
	return *cache_code;
}

/* Cached SiftArrayLayout per map group leaf for the current granule (via granule/vec.c). */
static const SiftArrayLayout *
map_layout_for(AggScan *s, const ColView *views, int group_leaf, int gran_n)
{
	const ColView *g = &views[group_leaf];
	MemoryContext old;
	SiftArrayLayout *lay;

	if (s->map_lay_views != views)
	{
		if (s->map_lay_cx != NULL)
			MemoryContextReset(s->map_lay_cx);
		s->map_lay_views = views;
		s->map_lay_n = 0;
	}
	for (int i = 0; i < s->map_lay_n; i++)
		if (s->map_lay[i].group_leaf == group_leaf && s->map_lay[i].len_ptr == g->i &&
			s->map_lay[i].lay.n_parents >= (uint32) gran_n)
			return &s->map_lay[i].lay;
	if (s->map_lay_cx == NULL)
		s->map_lay_cx = sift_mem_allocset_create(s->cx, "sift agg map layouts");
	old = MemoryContextSwitchTo(s->map_lay_cx);
	if (s->map_lay_n < SIFT_AGG_MAX_MAP_LAYOUTS)
	{
		AggMapLayout *slot = &s->map_lay[s->map_lay_n++];

		slot->group_leaf = group_leaf;
		slot->len_ptr = g->i;
		sift_array_layout_from_lengths(g->i, g->isnull, (uint32) gran_n, &slot->lay);
		lay = &slot->lay;
	}
	else
	{
		lay = palloc(sizeof(SiftArrayLayout));
		sift_array_layout_from_lengths(g->i, g->isnull, (uint32) gran_n, lay);
	}
	MemoryContextSwitchTo(old);
	return lay;
}

static uint64 *
fill_map_member(AggScan *s, AggCol *c, const ColView *views, const uint64 *tid, int off, int n, const uint64 *mask)
{
	const SiftF2Batch *b = s->cur_batch;
	const int	gran_n = b != NULL ? b->n : off + n;
	const ColView *g = &views[c->member->group];
	const ColView *k;
	const SiftArrayLayout *lay = map_layout_for(s, views, c->member->group, gran_n);
	uint32		runs[64][2];
	const int	nruns = sift_array_layout_runs(lay, mask, off, n, runs, lengthof(runs));
	uint32		match_elem[SIFT_VEC_LEN];
	bool		lost_row[SIFT_VEC_LEN];
	uint16		match_u16[SIFT_VEC_LEN];
	int			nmatched = 0;
	bool		any_found = false;
	bool		use_dict = false;
	uint32		target_code = UINT32_MAX;
	uint64	   *raises = NULL;

	if (nruns > 0)
	{
		if (views[c->member->key].isnull == NULL && b != NULL && b->load_leaves != NULL)
			b->load_leaves(b->load_ctx, &c->member->key, 1, NULL, b->n);
		k = &views[c->member->key];
		if (k->dcode != NULL && k->dict != NULL)
		{
			use_dict = true;
			target_code = sift_f2_agg_dict_resolve_cached(&c->member_dict, &c->member_dict_gen, &c->member_code,
														  k->dict, s->batch_gen, c->member->name, c->member->len);
		}
		for (int w = 0; w < (n + 63) / 64; w++)
			for (uint64 bits = mask[w]; bits != 0; bits &= bits - 1)
			{
				const int	i = w * 64 + __builtin_ctzll(bits);
				const int	r = off + i;
				uint32		found = UINT32_MAX;
				bool		lost = false;

				if (i >= n || g->isnull[r])
					continue;
				for (uint32 e = lay->offsets[r]; e < lay->offsets[r + 1]; e++)
				{
					if (k->isnull[e])
					{
						lost = true;
						continue;
					}
					if (use_dict)
					{
						if (k->dcode[e] == target_code)
						{
							found = e;
							break;
						}
					}
					else
					{
						SiftStrView key = sift_f2_agg_text_view(k, (int) e, false);

						if (key.len == c->member->len && memcmp(sift_vstr_bytes(&key), c->member->name, key.len) == 0)
						{
							found = e;
							break;
						}
					}
				}
				match_elem[i] = found;
				lost_row[i] = lost;
				if (found != UINT32_MAX && !tests_key(c))
				{
					any_found = true;
					if (found <= UINT16_MAX)
						match_u16[nmatched++] = (uint16) found;
				}
			}
		if (any_found && !tests_key(c))
		{
			if (b != NULL && b->load_elems != NULL && lay->n_elems <= UINT16_MAX && nmatched > 0)
			{
				b->load_elems(b->load_ctx, c->leaf, match_u16, nmatched);
				SIFT_EL_ADD(SIFT_EL_MAP_ELEM_VALUE_DECODES, nmatched);
			}
			else if (views[c->leaf].isnull == NULL && b != NULL && b->load_leaves != NULL)
				b->load_leaves(b->load_ctx, &c->leaf, 1, NULL, b->n);
		}
	}
	for (int w = 0; w < (n + 63) / 64; w++)
		for (uint64 bits = mask[w]; bits != 0; bits &= bits - 1)
		{
			const int	i = w * 64 + __builtin_ctzll(bits);
			const int	r = off + i;
			const uint64 row_tid = tid != NULL ? tid[r] : 0;
			Cell		m;

			if (i >= n)
				break;
			if (g->isnull[r])
				m = cut_cell(s, c, g, r, row_tid);
			else if (nruns == 0 || lay->lengths[r] == 0)
				m = tests_key(c) ? (Cell) {.kind = MC_INT} : (Cell) {.kind = MC_NULL};
			else if (match_elem[i] != UINT32_MAX)
			{
				if (tests_key(c))
					m = (Cell) {.kind = MC_INT,.i = 1};
				else
				{
					m = leaf_cell(s, &views[c->leaf], match_elem[i]);
					if (c->typid == JSONBOID && m.kind != MC_JSONB)
						m = row_cell(s, c, row_tid);
				}
			}
			else
				m = lost_row[i] ? row_cell(s, c, row_tid) : tests_key(c) ? (Cell) {.kind = MC_INT} : (Cell) {.kind = MC_NULL};
			m = finish_member_cell(s, c, m, row_tid);
			if (put_cell(s, c, i, &m))
				continue;
			raises = raises != NULL ? raises : MemoryContextAllocZero(s->batch_cx, SIFT_VEC_WORDS * sizeof(uint64));
			raises[i >> 6] |= UINT64CONST(1) << (i & 63);
		}
	return raises;
}

static uint32
members_before(const AggCol *c, const ColView *views, int r)
{
	uint32		e = 0;

	for (int i = 0; i < r; i++)
		e += row_members(c, views, i);
	return e;
}

uint64 *
sift_f2_agg_fill_member(AggScan *s, AggCol *c, const ColView *views, const uint64 *tid, int off, int n, const uint64 *mask)
{
	SiftVec    *v = &c->vec;
	uint64	   *raises = NULL;

	memset(c->valid, 0, sizeof(c->valid));
	if (c->member->group >= 0 && !c->member->length)
		raises = fill_map_member(s, c, views, tid, off, n, mask);
	else
		for (int w = 0; w < (n + 63) / 64; w++)
			for (uint64 bits = mask[w]; bits != 0; bits &= bits - 1)
			{
				const int	i = w * 64 + __builtin_ctzll(bits);
				Cell		m;

				if (i >= n)
					break;
				m = member_cell(s, c, views, off + i, 0, 0, tid != NULL ? tid[off + i] : 0);
				if (put_cell(s, c, i, &m))
					continue;
				raises = raises != NULL ? raises : MemoryContextAllocZero(s->batch_cx, SIFT_VEC_WORDS * sizeof(uint64));
				raises[i >> 6] |= UINT64CONST(1) << (i & 63);
			}
	*v = (SiftVec) {.data = v->data,.valid = c->valid,.len = n,.all_valid = false,.dense = true,
		.type = c->typid == TEXTOID ? SVEC_STRVIEW : c->cls == SAGG_C_F64 ? SVEC_F64 : c->typid == JSONBOID ? SVEC_DATUM : SVEC_I64,
		.typid = c->typid == JSONBOID ? JSONBOID : InvalidOid,.typlen = c->typid == JSONBOID ? -1 : 0,.typbyval = false};
	return raises;
}

void
sift_f2_agg_member_raise(AggScan *s, const AggCol *c, const ColView *views, const uint64 *tid, int r)
{
	const Cell	m = member_cell(s, c, views, r, members_before(c, views, r), row_members(c, views, r), tid != NULL ? tid[r] : 0);

	if (c->member->length)
		sift_agg_json_array_length_raise(m.pay, m.plen, s->batch_cx);
	if (m.kind == MC_FLOAT)
		sift_agg_json_float_int_raise(c->typid, m.f);
	sift_agg_json_exception_raise(c->typid, c->jsonb_cast, m.pay, m.plen, s->batch_cx);
}

Expr *
sift_f2_agg_member_raise_expr(AggScan *s, const AggCol *c, const ColView *views, const uint64 *tid, int r)
{
	const Cell	m = member_cell(s, c, views, r, members_before(c, views, r), row_members(c, views, r), tid != NULL ? tid[r] : 0);

	if (c->member->length && m.kind == MC_JSONB)
	{
		Datum		d = PointerGetDatum(memcpy(MemoryContextAlloc(s->batch_cx, m.plen), m.pay, m.plen));
		Const	   *arg = makeConst(JSONBOID, -1, InvalidOid, -1, d, false, false);

		return (Expr *) makeFuncExpr(F_JSONB_ARRAY_LENGTH, INT4OID, list_make1(arg), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL);
	}
	return NULL;
}

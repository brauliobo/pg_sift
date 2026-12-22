/*
 * col/shred/dyn.c - Format 2.1 automatic per-part dynamic JSONB shredding builder & finalizer.
 *
 * check-memory: allow-allocs bounded to one part's rows and promoted dynamic subcolumns
 */
#include "core/host.h"

#include <math.h>

#include "utils/builtins.h"
#include "utils/jsonb.h"
#include "utils/numeric.h"

#include "col/shred/dyn_int.h"

typedef struct DynCell
{
	uint32		key_id;
	uint8		tag;
	uint8		b;
	uint16		pad;
	union
	{
		int64		i;
		double		f;
		struct
		{
			uint64		off;
			uint32		len;
		}			s;
	}			v;
} DynCell;

typedef struct DynKeyStat
{
	uint32		name_off;
	uint32		name_len;
	uint32		count;
	uint32		count_by_tag[9];
	uint64		total_bytes;
	uint16		type_mask;
	int32		subcol_id;
} DynKeyStat;

typedef struct DynKeyHashSlot
{
	uint32		hash;
	int32		key_id;
} DynKeyHashSlot;

#define DYN_STR_DEDUP_SLOTS	4096U
#define DYN_STR_DEDUP_MASK	(DYN_STR_DEDUP_SLOTS - 1U)
#define DYN_STR_DEDUP_MAX	256U

typedef struct DynStrDedupSlot
{
	uint64		off;
	uint32		len;
	uint32		hash;
} DynStrDedupSlot;

struct SiftDynBuilder
{
	SiftDynConfig cfg;
	MemoryContext cx;
	char	   *key_names;
	uint64		key_names_len;
	uint64		key_names_cap;
	DynKeyStat *keys;
	uint32		nkeys;
	uint32		keys_cap;
	DynKeyHashSlot *ht;
	uint32		ht_mask;
	char	   *arena;
	uint64		arena_len;
	uint64		arena_cap;
	DynStrDedupSlot *arena_dedup;
	DynCell    *cells;
	uint64		ncells;
	uint64		cells_cap;
	uint64	   *row_off;
	uint32		nrows;
	uint32		rows_cap;
	uint64		raw_input_bytes;
};

static uint32
key_hash(const char *s, uint32 len)
{
	uint64		h = UINT64CONST(14695981039346656037);

	for (uint32 i = 0; i < len; i++)
	{
		h ^= (uint8) s[i];
		h *= UINT64CONST(1099511628211);
	}
	return (uint32) sift_fmix64(h);
}

static void
builder_ht_grow(SiftDynBuilder *b)
{
	uint32		new_cap = b->ht_mask ? (b->ht_mask + 1) * 2 : 128;
	DynKeyHashSlot *nht = palloc(new_cap * sizeof(DynKeyHashSlot));

	for (uint32 i = 0; i < new_cap; i++)
		nht[i] = (DynKeyHashSlot) {0, -1};
	if (b->ht != NULL)
	{
		for (uint32 i = 0; i <= b->ht_mask; i++)
		{
			if (b->ht[i].key_id < 0)
				continue;
			uint32		h = b->ht[i].hash & (new_cap - 1);

			while (nht[h].key_id >= 0)
				h = (h + 1) & (new_cap - 1);
			nht[h] = b->ht[i];
		}
		pfree(b->ht);
	}
	b->ht = nht;
	b->ht_mask = new_cap - 1;
}

static uint32
builder_intern_key(SiftDynBuilder *b, const char *key, uint32 klen)
{
	uint32		h = key_hash(key, klen);
	uint32		slot;

	if ((uint64) (b->nkeys + 1) * 4 >= (uint64) (b->ht_mask + 1) * 3)
		builder_ht_grow(b);
	slot = h & b->ht_mask;
	while (b->ht[slot].key_id >= 0)
	{
		int32		kid = b->ht[slot].key_id;

		if (b->ht[slot].hash == h && b->keys[kid].name_len == klen &&
			memcmp(b->key_names + b->keys[kid].name_off, key, klen) == 0)
			return (uint32) kid;
		slot = (slot + 1) & b->ht_mask;
	}
	if (b->nkeys == b->keys_cap)
	{
		const uint32 cap = Max(Min(MaxAllocSize / sizeof(DynKeyStat), Max(b->keys_cap * 2, 128)), b->nkeys + 1);

		b->keys = b->keys ? repalloc(b->keys, (Size) cap * sizeof(DynKeyStat)) : palloc((Size) cap * sizeof(DynKeyStat));
		b->keys_cap = cap;
	}
	if (b->key_names_len + klen + 1 > b->key_names_cap)
	{
		const Size cap = Max(Min((Size) MaxAllocSize, Max(b->key_names_cap * 2, 4096)), b->key_names_len + klen + 1);

		b->key_names = b->key_names ? repalloc(b->key_names, cap) : MemoryContextAlloc(b->cx, cap);
		b->key_names_cap = cap;
	}
	{
		uint32		kid = b->nkeys++;
		uint32		off = (uint32) b->key_names_len;

		memcpy(b->key_names + off, key, klen);
		b->key_names[off + klen] = '\0';
		b->key_names_len += klen + 1;
		b->keys[kid] = (DynKeyStat) {.name_off = off, .name_len = klen, .subcol_id = -1};
		b->ht[slot] = (DynKeyHashSlot) {.hash = h, .key_id = (int32) kid};
		return kid;
	}
}

static uint64
builder_append_arena(SiftDynBuilder *b, const char *s, uint32 len)
{
	uint64		off;
	uint32		h = 0,
				slot = 0;

	if (len == 0)
		return 0;
	if (len <= DYN_STR_DEDUP_MAX && b->arena_dedup != NULL)
	{
		h = key_hash(s, len);
		for (uint32 p = 0; p < 4; p++)
		{
			uint32		idx = (h + p) & DYN_STR_DEDUP_MASK;
			const DynStrDedupSlot *ds = &b->arena_dedup[idx];

			if (ds->len == 0)
			{
				slot = idx;
				break;
			}
			if (ds->hash == h && ds->len == len && memcmp(b->arena + ds->off, s, len) == 0)
				return ds->off;
			if (p == 0)
				slot = idx;
		}
	}
	off = b->arena_len;
	if (b->arena_len + len > b->arena_cap)
	{
		const Size cap = Max(Min((Size) MaxAllocSize, Max(b->arena_cap * 2, 16384)), b->arena_len + len);

		b->arena = b->arena ? repalloc(b->arena, cap) : MemoryContextAlloc(b->cx, cap);
		b->arena_cap = cap;
	}
	memcpy(b->arena + off, s, len);
	b->arena_len += len;
	if (len <= DYN_STR_DEDUP_MAX && b->arena_dedup != NULL)
		b->arena_dedup[slot] = (DynStrDedupSlot) {.off = off, .len = len, .hash = h};
	return off;
}

static void
builder_push_cell(SiftDynBuilder *b, const char *key, uint32 klen, DynCell cell, uint32 raw_bytes)
{
	MemoryContext old = CurrentMemoryContext != b->cx ? MemoryContextSwitchTo(b->cx) : NULL;
	uint32		kid = builder_intern_key(b, key, klen);
	DynKeyStat *ks = &b->keys[kid];

	cell.key_id = kid;
	ks->count++;
	ks->count_by_tag[cell.tag]++;
	ks->type_mask |= SIFT_DYN_TAG_BIT(cell.tag);
	ks->total_bytes += klen + raw_bytes;
	b->raw_input_bytes += klen + raw_bytes + 4;
	if (b->ncells == b->cells_cap)
	{
		const Size cap = Max(Min(MaxAllocSize / sizeof(DynCell), Max(b->cells_cap * 2, 512)), b->ncells + 1);

		b->cells = b->cells ? repalloc(b->cells, cap * sizeof(DynCell)) : MemoryContextAlloc(b->cx, cap * sizeof(DynCell));
		b->cells_cap = cap;
	}
	b->cells[b->ncells++] = cell;
	if (old != NULL)
		MemoryContextSwitchTo(old);
}

SiftDynBuilder *
sift_dyn_builder_create(const SiftDynConfig *cfg)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift dyn jsonb builder", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftDynBuilder *b = palloc0(sizeof(SiftDynBuilder));

	b->cx = cx;
	b->cfg.max_subcols = cfg && cfg->max_subcols > 0 ? cfg->max_subcols : SIFT_DYN_SUBCOL_DEFAULT;
	b->cfg.min_rows_promote = cfg && cfg->min_rows_promote > 0 ? cfg->min_rows_promote : 2;
	b->cfg.granule_rows = cfg && cfg->granule_rows > 0 ? cfg->granule_rows : SIFT_DYN_DEFAULT_GRAN_ROWS;
	b->cfg.blob_threshold = cfg && cfg->blob_threshold > 0 ? cfg->blob_threshold : SIFT_DYN_BLOB_THRESHOLD;
	b->cfg.granule_ends = cfg ? cfg->granule_ends : NULL;
	b->cfg.ngranule_ends = cfg ? cfg->ngranule_ends : 0;
	b->rows_cap = 256;
	b->row_off = palloc0((b->rows_cap + 1) * sizeof(uint64));
	b->arena_dedup = palloc0((Size) DYN_STR_DEDUP_SLOTS * sizeof(DynStrDedupSlot));
	MemoryContextSwitchTo(old);
	return b;
}

void
sift_dyn_builder_free(SiftDynBuilder *b)
{
	if (b != NULL)
		MemoryContextDelete(b->cx);
}

void
sift_dyn_builder_begin_row(SiftDynBuilder *b)
{
	MemoryContext old = CurrentMemoryContext != b->cx ? MemoryContextSwitchTo(b->cx) : NULL;

	if (b->nrows + 1 >= b->rows_cap)
	{
		const uint32 cap = Max(Min((uint32) (MaxAllocSize / sizeof(uint64)) - 1, b->rows_cap * 2), b->nrows + 2);

		b->row_off = repalloc(b->row_off, ((Size) cap + 1) * sizeof(uint64));
		b->rows_cap = cap;
	}
	b->row_off[b->nrows] = b->ncells;
	if (old != NULL)
		MemoryContextSwitchTo(old);
}

void
sift_dyn_builder_end_row(SiftDynBuilder *b)
{
	b->nrows++;
	b->row_off[b->nrows] = b->ncells;
}

void
sift_dyn_builder_put_null(SiftDynBuilder *b, const char *key, uint32 klen)
{
	builder_push_cell(b, key, klen, (DynCell) {.tag = SIFT_DYN_NULL}, 4);
}

void
sift_dyn_builder_put_bool(SiftDynBuilder *b, const char *key, uint32 klen, bool v)
{
	builder_push_cell(b, key, klen, (DynCell) {.tag = SIFT_DYN_BOOL, .b = v ? 1 : 0}, 4);
}

void
sift_dyn_builder_put_i64(SiftDynBuilder *b, const char *key, uint32 klen, int64 v)
{
	builder_push_cell(b, key, klen, (DynCell) {.tag = SIFT_DYN_INT64, .v.i = v}, 8);
}

void
sift_dyn_builder_put_f64(SiftDynBuilder *b, const char *key, uint32 klen, double v)
{
	builder_push_cell(b, key, klen, (DynCell) {.tag = SIFT_DYN_FLOAT64, .v.f = v}, 8);
}

void
sift_dyn_builder_put_str(SiftDynBuilder *b, const char *key, uint32 klen, const char *s, uint32 slen)
{
	MemoryContext old = CurrentMemoryContext != b->cx ? MemoryContextSwitchTo(b->cx) : NULL;
	uint64		off = builder_append_arena(b, s, slen);
	uint8		tag = slen > b->cfg.blob_threshold ? SIFT_DYN_BLOB : SIFT_DYN_STRING;

	builder_push_cell(b, key, klen, (DynCell) {.tag = tag, .v.s = {.off = off, .len = slen}}, slen);
	if (old != NULL)
		MemoryContextSwitchTo(old);
}

void
sift_dyn_builder_put_raw_json(SiftDynBuilder *b, const char *key, uint32 klen, SiftDynTypeTag tag, const char *raw, uint32 rlen)
{
	MemoryContext old = CurrentMemoryContext != b->cx ? MemoryContextSwitchTo(b->cx) : NULL;
	uint64		off = builder_append_arena(b, raw, rlen);

	builder_push_cell(b, key, klen, (DynCell) {.tag = (uint8) tag, .v.s = {.off = off, .len = rlen}}, rlen);
	if (old != NULL)
		MemoryContextSwitchTo(old);
}

void
sift_dyn_builder_put_jbv(SiftDynBuilder *b, const char *ks, uint32 kl, const JsonbValue *v)
{
	switch (v->type)
	{
		case jbvNull:
			sift_dyn_builder_put_null(b, ks, kl);
			break;
		case jbvBool:
			sift_dyn_builder_put_bool(b, ks, kl, v->val.boolean);
			break;
		case jbvString:
			sift_dyn_builder_put_str(b, ks, kl, v->val.string.val, (uint32) v->val.string.len);
			break;
		case jbvNumeric:
			{
				bool		have_err = false;
				int64		iv = sift_numeric_int8(v->val.numeric, &have_err);

				if (!have_err && DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum(v->val.numeric))) == 0)
					sift_dyn_builder_put_i64(b, ks, kl, iv);
				else
				{
					double		fv = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, NumericGetDatum(v->val.numeric)));

					sift_dyn_builder_put_f64(b, ks, kl, fv);
				}
				break;
			}
		case jbvBinary:
			sift_dyn_builder_put_raw_json(b, ks, kl, JsonContainerIsArray(v->val.binary.data) ? SIFT_DYN_ARRAY : SIFT_DYN_OBJECT,
										  (const char *) v->val.binary.data, (uint32) v->val.binary.len);
			break;
		default:
			break;
	}
}

void
sift_dyn_builder_add_jsonb(SiftDynBuilder *b, Jsonb *jb)
{
	MemoryContext old = CurrentMemoryContext != b->cx ? MemoryContextSwitchTo(b->cx) : NULL;
	JsonbIterator *it;
	JsonbValue	k,
				v;

	sift_dyn_builder_begin_row(b);
	if (jb == NULL || !JsonContainerIsObject(&jb->root))
	{
		if (jb != NULL)
			sift_dyn_builder_put_raw_json(b, "$root", 5, SIFT_DYN_BLOB, VARDATA_ANY(jb), VARSIZE_ANY_EXHDR(jb));
		sift_dyn_builder_end_row(b);
		if (old != NULL)
			MemoryContextSwitchTo(old);
		return;
	}
	it = JsonbIteratorInit(&jb->root);
	if (JsonbIteratorNext(&it, &v, true) == WJB_BEGIN_OBJECT)
	{
		JsonbIteratorToken tok;

		while ((tok = JsonbIteratorNext(&it, &k, true)) == WJB_KEY)
		{
			const char *ks = k.val.string.val;
			uint32		kl = (uint32) k.val.string.len;

			CHECK_FOR_INTERRUPTS();
			if (JsonbIteratorNext(&it, &v, true) != WJB_VALUE)
				break;
			sift_dyn_builder_put_jbv(b, ks, kl, &v);
		}
		if (tok == WJB_END_OBJECT && it != NULL)
			(void) JsonbIteratorNext(&it, &v, true);
	}
	if (it != NULL)
		pfree(it);
	sift_dyn_builder_end_row(b);
	if (old != NULL)
		MemoryContextSwitchTo(old);
}

typedef struct PromoteCand
{
	uint32		key_id;
	uint32		count;
	uint64		bytes;
} PromoteCand;

static int
cand_rank_cmp(const void *a, const void *b)
{
	const PromoteCand *x = a,
			   *y = b;

	if (x->count != y->count)
		return x->count > y->count ? -1 : 1;
	if (x->bytes != y->bytes)
		return x->bytes > y->bytes ? -1 : 1;
	return x->key_id < y->key_id ? -1 : 1;
}

static const char *sort_names_base = NULL;

static int
subcol_name_cmp(const void *a, const void *b)
{
	const DynSubcol *x = a,
			   *y = b;
	uint32		m = Min(x->name_len, y->name_len);
	int			c = memcmp(sort_names_base + x->name_off, sort_names_base + y->name_off, m);

	return c != 0 ? c : (x->name_len < y->name_len ? -1 : x->name_len > y->name_len);
}

static uint8
pick_dominant_tag(const DynKeyStat *ks)
{
	static const uint8 order[] = {SIFT_DYN_INT64, SIFT_DYN_FLOAT64, SIFT_DYN_STRING, SIFT_DYN_BOOL, SIFT_DYN_ARRAY, SIFT_DYN_OBJECT};
	uint8		best = SIFT_DYN_STRING;
	uint32		best_c = 0;

	for (size_t i = 0; i < lengthof(order); i++)
		if (ks->count_by_tag[order[i]] > best_c)
		{
			best_c = ks->count_by_tag[order[i]];
			best = order[i];
		}
	return best;
}

static uint64
append_part_arena(MemoryContext cx, char **buf, uint64 *len, uint64 *cap, const char *src, uint32 n, DynStrDedupSlot *dedup)
{
	uint64		off;
	uint32		h = 0,
				slot = 0;

	if (n == 0)
		return 0;
	if (n <= DYN_STR_DEDUP_MAX && dedup != NULL)
	{
		h = key_hash(src, n);
		for (uint32 p = 0; p < 4; p++)
		{
			uint32		idx = (h + p) & DYN_STR_DEDUP_MASK;
			const DynStrDedupSlot *ds = &dedup[idx];

			if (ds->len == 0)
			{
				slot = idx;
				break;
			}
			if (ds->hash == h && ds->len == n && memcmp(*buf + ds->off, src, n) == 0)
				return ds->off;
			if (p == 0)
				slot = idx;
		}
	}
	off = *len;
	if (*len + n > *cap)
	{
		*cap = Min((uint64) MaxAllocSize, Max(*cap ? *cap * 2 : 4096, *len + n));
		*buf = *buf ? repalloc(*buf, (Size) *cap) : MemoryContextAlloc(cx, (Size) *cap);
	}
	memcpy(*buf + off, src, n);
	*len += n;
	if (n <= DYN_STR_DEDUP_MAX && dedup != NULL)
		dedup[slot] = (DynStrDedupSlot) {.off = off, .len = n, .hash = h};
	return off;
}

static void
subcol_push_variant(DynSubcol *sc, uint32 *cap, const DynVariantSlot *vs)
{
	if (sc->nvariants == *cap)
	{
		*cap = *cap ? Min((uint32) (MaxAllocSize / sizeof(DynVariantSlot)), *cap * 2) : 16;
		sc->variants = sc->variants ? repalloc(sc->variants, (Size) (*cap) * sizeof(DynVariantSlot))
			: palloc((Size) (*cap) * sizeof(DynVariantSlot));
	}
	sc->variants[sc->nvariants++] = *vs;
}

static void
part_push_res(MemoryContext cx, SiftDynPart *p, uint64 *cap, const DynResEntry *re)
{
	if (p->n_res_entries == *cap)
	{
		*cap = *cap ? Min((uint64) (MaxAllocSize / sizeof(DynResEntry)), *cap * 2) : 256;
		p->res_entries = p->res_entries ? repalloc(p->res_entries, (Size) (*cap) * sizeof(DynResEntry))
			: MemoryContextAlloc(cx, (Size) (*cap) * sizeof(DynResEntry));
	}
	p->res_entries[p->n_res_entries++] = *re;
}

SiftDynPart *
sift_dyn_builder_finish(SiftDynBuilder *b)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift dyn jsonb part", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftDynPart *p = palloc0(sizeof(SiftDynPart));
	uint32		nrows = b->nrows,
				grows = b->cfg.granule_rows,
				ngran = (b->cfg.granule_ends != NULL && b->cfg.ngranule_ends > 0) ? b->cfg.ngranule_ends :
					(nrows > 0 ? (nrows + grows - 1) / grows : 0),
				cur_g = 0;
	PromoteCand *cands = NULL;
	uint32		ncands = 0,
				npromo = 0;
	uint64		str_cap = 0,
				blob_cap = 0,
				res_cap = 0;
	uint32	   *var_cap = NULL;
	DynStrDedupSlot *str_dedup = palloc0((Size) DYN_STR_DEDUP_SLOTS * sizeof(DynStrDedupSlot));

	p->cx = cx;
	p->granule_rows = grows;
	p->blob_threshold = b->cfg.blob_threshold;
	p->jsonb_att = b->cfg.jsonb_att;
	p->stats.nrows = nrows;
	p->stats.ngranules = ngran;
	p->stats.n_distinct_keys = b->nkeys;
	p->stats.raw_input_bytes = b->raw_input_bytes;
	if (b->key_names_len > 0)
	{
		p->key_names = MemoryContextAlloc(cx, (Size) b->key_names_len);
		memcpy(p->key_names, b->key_names, b->key_names_len);
		p->key_names_len = b->key_names_len;
	}
	if (b->nkeys > 0)
	{
		cands = palloc((Size) b->nkeys * sizeof(PromoteCand));
		for (uint32 k = 0; k < b->nkeys; k++)
		{
			b->keys[k].subcol_id = -1;
			if (b->keys[k].count >= b->cfg.min_rows_promote)
				cands[ncands++] = (PromoteCand) {k, b->keys[k].count, b->keys[k].total_bytes};
		}
		if (ncands > 1)
			qsort(cands, ncands, sizeof(PromoteCand), cand_rank_cmp);
		npromo = Min(ncands, b->cfg.max_subcols);
	}
	p->nsubcols = npromo;
	p->stats.n_subcols = npromo;
	if (npromo > 0)
	{
		p->subcols = palloc0((Size) npromo * sizeof(DynSubcol));
		var_cap = palloc0((Size) npromo * sizeof(uint32));
		for (uint32 i = 0; i < npromo; i++)
		{
			const DynKeyStat *ks = &b->keys[cands[i].key_id];

			p->subcols[i].name_off = ks->name_off;
			p->subcols[i].name_len = ks->name_len;
			p->subcols[i].dominant_tag = pick_dominant_tag(ks);
			p->subcols[i].type_mask = ks->type_mask;
		}
		sort_names_base = p->key_names;
		qsort(p->subcols, npromo, sizeof(DynSubcol), subcol_name_cmp);
		for (uint32 s = 0; s < npromo; s++)
		{
			const char *nm = p->key_names + p->subcols[s].name_off;
			uint32		nl = p->subcols[s].name_len;
			uint32		h = key_hash(nm, nl);
			uint32		slot = h & b->ht_mask;
			uint16		vt;

			while (b->ht[slot].key_id >= 0)
			{
				int32		kid = b->ht[slot].key_id;

				if (b->ht[slot].hash == h && b->keys[kid].name_len == nl &&
					memcmp(b->key_names + b->keys[kid].name_off, nm, nl) == 0)
				{
					b->keys[kid].subcol_id = (int32) s;
					break;
				}
				slot = (slot + 1) & b->ht_mask;
			}
			p->subcols[s].tags = palloc0(Max(nrows, 1));
			if (p->subcols[s].dominant_tag == SIFT_DYN_INT64 || p->subcols[s].dominant_tag == SIFT_DYN_BOOL)
				p->subcols[s].iv = palloc0((Size) Max(nrows, 1) * sizeof(int64));
			else if (p->subcols[s].dominant_tag == SIFT_DYN_FLOAT64)
				p->subcols[s].fv = palloc0((Size) Max(nrows, 1) * sizeof(double));
			else
			{
				p->subcols[s].soff = palloc0((Size) Max(nrows, 1) * sizeof(uint64));
				p->subcols[s].slen = palloc0((Size) Max(nrows, 1) * sizeof(uint32));
			}
			p->subcols[s].zones = palloc0((Size) Max(ngran, 1) * sizeof(SiftDynZone));
			for (uint32 g = 0; g < ngran; g++)
			{
				p->subcols[s].zones[g].imin = PG_INT64_MAX;
				p->subcols[s].zones[g].imax = PG_INT64_MIN;
				p->subcols[s].zones[g].fmin = INFINITY;
				p->subcols[s].zones[g].fmax = -INFINITY;
				p->subcols[s].zones[g].str_min_len = PG_UINT32_MAX;
			}
			vt = p->subcols[s].type_mask & ~(SIFT_DYN_TAG_BIT(SIFT_DYN_ABSENT) | SIFT_DYN_TAG_BIT(SIFT_DYN_NULL));
			if (vt != 0 && (vt & (vt - 1)) != 0)
				p->stats.mixed_type_subcols++;
		}
	}
	if (cands != NULL)
		pfree(cands);

	p->res_row_off = palloc0((Size) (nrows + 1) * sizeof(uint64));
	for (uint32 r = 0; r < nrows; r++)
	{
		uint32		g;

		if (b->cfg.granule_ends != NULL && b->cfg.ngranule_ends > 0)
		{
			while (cur_g + 1 < ngran && r >= b->cfg.granule_ends[cur_g])
				cur_g++;
			g = cur_g;
		}
		else
			g = r / grows;

		p->res_row_off[r] = p->n_res_entries;
		for (uint64 ci = b->row_off[r]; ci < b->row_off[r + 1]; ci++)
		{
			const DynCell *c = &b->cells[ci];
			const DynKeyStat *ks = &b->keys[c->key_id];

			if (ks->subcol_id >= 0)
			{
				uint32		s = (uint32) ks->subcol_id;
				DynSubcol  *sc = &p->subcols[s];
				SiftDynZone *z = &sc->zones[g];

				sc->tags[r] = c->tag;
				z->n_present++;
				z->type_mask |= SIFT_DYN_TAG_BIT(c->tag);
				if (c->tag == SIFT_DYN_NULL)
				{
					z->n_null++;
					continue;
				}
				if (c->tag == SIFT_DYN_INT64)
				{
					z->n_int++;
					z->flags |= SIFT_DYN_Z_HAS_INT;
					if (c->v.i < z->imin)
						z->imin = c->v.i;
					if (c->v.i > z->imax)
						z->imax = c->v.i;
					z->bloom |= dyn_bloom_i64(c->v.i);
				}
				else if (c->tag == SIFT_DYN_FLOAT64)
				{
					z->n_float++;
					if (!isnan(c->v.f))
					{
						z->flags |= SIFT_DYN_Z_HAS_FLOAT;
						if (c->v.f < z->fmin)
							z->fmin = c->v.f;
						if (c->v.f > z->fmax)
							z->fmax = c->v.f;
					}
				}
				else if (c->tag == SIFT_DYN_STRING)
				{
					z->n_str++;
					z->flags |= SIFT_DYN_Z_HAS_STR;
					if (c->v.s.len < z->str_min_len)
						z->str_min_len = c->v.s.len;
					if (c->v.s.len > z->str_max_len)
						z->str_max_len = c->v.s.len;
					z->bloom |= dyn_bloom_str(b->arena + c->v.s.off, c->v.s.len);
				}
				else if (c->tag == SIFT_DYN_BLOB)
				{
					z->n_blob++;
					z->flags |= SIFT_DYN_Z_HAS_BLOB;
					p->stats.blob_values++;
					p->stats.blob_bytes += c->v.s.len;
				}
				if (c->tag != sc->dominant_tag)
					z->flags |= SIFT_DYN_Z_HAS_MIXED;
				if (c->tag == sc->dominant_tag)
				{
					if (c->tag == SIFT_DYN_INT64)
						sc->iv[r] = c->v.i;
					else if (c->tag == SIFT_DYN_BOOL)
						sc->iv[r] = c->b;
					else if (c->tag == SIFT_DYN_FLOAT64)
						sc->fv[r] = c->v.f;
					else if (c->tag == SIFT_DYN_STRING || c->tag == SIFT_DYN_ARRAY || c->tag == SIFT_DYN_OBJECT)
					{
						sc->soff[r] = append_part_arena(cx, &p->str_arena, &p->str_arena_len, &str_cap, b->arena + c->v.s.off, c->v.s.len, str_dedup);
						sc->slen[r] = c->v.s.len;
					}
				}
				else
				{
					DynVariantSlot vs = {.row = r, .tag = c->tag, .b = c->b};

					if (c->tag == SIFT_DYN_INT64)
						vs.v.i = c->v.i;
					else if (c->tag == SIFT_DYN_FLOAT64)
						vs.v.f = c->v.f;
					else if (c->tag == SIFT_DYN_BLOB)
					{
						vs.v.s.off = append_part_arena(cx, &p->blob_arena, &p->blob_arena_len, &blob_cap, b->arena + c->v.s.off, c->v.s.len, NULL);
						vs.v.s.len = c->v.s.len;
					}
					else if (c->tag >= SIFT_DYN_STRING)
					{
						vs.v.s.off = append_part_arena(cx, &p->str_arena, &p->str_arena_len, &str_cap, b->arena + c->v.s.off, c->v.s.len, str_dedup);
						vs.v.s.len = c->v.s.len;
					}
					subcol_push_variant(sc, &var_cap[s], &vs);
				}
			}
			else
			{
				DynResEntry re = {.key_off = ks->name_off, .key_len = ks->name_len, .tag = c->tag, .b = c->b};

				if (c->tag == SIFT_DYN_INT64)
					re.v.i = c->v.i;
				else if (c->tag == SIFT_DYN_FLOAT64)
					re.v.f = c->v.f;
				else if (c->tag == SIFT_DYN_BLOB)
				{
					re.v.s.off = append_part_arena(cx, &p->blob_arena, &p->blob_arena_len, &blob_cap, b->arena + c->v.s.off, c->v.s.len, NULL);
					re.v.s.len = c->v.s.len;
					p->stats.blob_values++;
					p->stats.blob_bytes += c->v.s.len;
				}
				else if (c->tag >= SIFT_DYN_STRING)
				{
					re.v.s.off = append_part_arena(cx, &p->str_arena, &p->str_arena_len, &str_cap, b->arena + c->v.s.off, c->v.s.len, str_dedup);
					re.v.s.len = c->v.s.len;
				}
				part_push_res(cx, p, &res_cap, &re);
				p->stats.residual_bytes += ks->name_len + (c->tag >= SIFT_DYN_STRING ? c->v.s.len : 8);
			}
		}
	}
	p->res_row_off[nrows] = p->n_res_entries;
	if (str_dedup != NULL)
		pfree(str_dedup);
	if (var_cap != NULL)
		pfree(var_cap);
	p->stats.subcol_bytes = p->str_arena_len + p->blob_arena_len;
	for (uint32 s = 0; s < npromo; s++)
		p->stats.subcol_bytes += (uint64) nrows + (uint64) p->subcols[s].nvariants * sizeof(DynVariantSlot) +
			(uint64) ngran * sizeof(SiftDynZone);
	MemoryContextSwitchTo(old);
	return p;
}

void
sift_dyn_part_free(SiftDynPart *p)
{
	if (p != NULL)
		MemoryContextDelete(p->cx);
}

/*
 * agg/star/probe.c - probes, partitioning, payload gathers, and range searches over the tables of agg/star/star.h.
 */
/* check-memory: allow-allocs range cursor buffers follow the periods of one small relation */
#include "core/host.h"
#include "core/limits.h"

#include "agg/datum.h"
#include "agg/distinct/pg.h"
#include "agg/star/int.h"
#include "agg/star/lazy.h"
#include "agg/vexpr/str.h"

#define DICT_CACHE_MAX		8192
#define DICT_HASH_SLOTS		2

typedef struct DictHashSlot
{
	uint64		gen;
	const char *bytes;
	uint32		n;
	uint64		done[DICT_CACHE_MAX / 64];
	uint64		hashes[DICT_CACHE_MAX];
} DictHashSlot;

typedef struct DictRowSlot
{
	const SiftStarDim *dim;
	const uint32 *head;
	uint32		nrows;
	uint32		ht_cap;
	uint64		gen;
	const char *bytes;
	uint32		n;
	uint32		null_row;
	uint32		row_ids[DICT_CACHE_MAX];
} DictRowSlot;

static _Thread_local DictHashSlot dict_hash_cache[DICT_HASH_SLOTS];
static _Thread_local uint32 dict_hash_rr;
static _Thread_local DictRowSlot dict_row_cache;

#ifdef SIFT_TESTING
static uint64 star_dict_hash_bytes;

PG_FUNCTION_INFO_V1(sift_test_star_dict_hash_bytes);
Datum
sift_test_star_dict_hash_bytes(PG_FUNCTION_ARGS)
{
	const bool	reset = PG_GETARG_BOOL(0);
	const uint64 val = __atomic_load_n(&star_dict_hash_bytes, __ATOMIC_RELAXED);

	if (reset)
		__atomic_store_n(&star_dict_hash_bytes, 0, __ATOMIC_RELAXED);
	PG_RETURN_INT64((int64) val);
}
#endif

uint64
sift_star_dict_hash(const SiftGranuleDict *gd, uint32 code)
{
	const uint32 off = gd->off[code];
	const uint32 len = gd->off[code + 1] - off;
	DictHashSlot *slot = NULL;

	if (gd->gcx_gen == 0 || gd->n > DICT_CACHE_MAX)
	{
#ifdef SIFT_TESTING
		__atomic_fetch_add(&star_dict_hash_bytes, len, __ATOMIC_RELAXED);
#endif
		return sift_star_hash_bytes64(gd->bytes + off, len);
	}
	for (int i = 0; i < DICT_HASH_SLOTS; i++)
		if (sift_dict_cache_valid(gd, dict_hash_cache[i].gen) &&
			dict_hash_cache[i].bytes == gd->bytes && dict_hash_cache[i].n == gd->n)
		{
			slot = &dict_hash_cache[i];
			break;
		}
	if (slot == NULL)
	{
		slot = &dict_hash_cache[dict_hash_rr++ & (DICT_HASH_SLOTS - 1)];
		slot->gen = gd->gcx_gen;
		slot->bytes = gd->bytes;
		slot->n = gd->n;
		memset(slot->done, 0, ((gd->n + 63) / 64) * sizeof(uint64));
	}
	if (((slot->done[code >> 6] >> (code & 63)) & 1) == 0)
	{
#ifdef SIFT_TESTING
		__atomic_fetch_add(&star_dict_hash_bytes, len, __ATOMIC_RELAXED);
#endif
		slot->hashes[code] = sift_star_hash_bytes64(gd->bytes + off, len);
		slot->done[code >> 6] |= UINT64CONST(1) << (code & 63);
	}
	return slot->hashes[code];
}

typedef struct Cell
{
	int64		i;
	const char *p;
	uint32		len;
	bool		isnull;
	uint8		uuid[16];		/* the bytes of a uuid of a SVEC_UUID vector, as a dimension holds them (p points here) */
	bytea	   *wire;			/* canonical numeric wire bytes owned for the probe step */
} Cell;

static inline void
free_cells(Cell *k, int n)
{
	for (int c = 0; c < n; c++)
		if (k[c].wire != NULL)
		{
			pfree(k[c].wire);
			k[c].wire = NULL;
		}
}

/* the key of row r of the vector into c: an integer, canonical float8, normalized numeric wire, or the bytes of a string/fixed-len type */
static void
probe_cell(const SiftVec *v, uint32 r, bool date_to_ts, Cell *c)
{
	const bool	nan = v->nan != NULL && ((v->nan[r >> 6] >> (r & 63)) & 1);

	c->wire = NULL;
	if (nan)
	{
		c->isnull = false;
		c->wire = sift_distinct_numeric_wire(sift_agg_numeric_nan());
		c->p = VARDATA(c->wire);
		c->len = VARSIZE(c->wire) - VARHDRSZ;
		return;
	}
	c->isnull = !(v->all_valid || ((v->valid[r >> 6] >> (r & 63)) & 1));
	if (c->isnull)
		return;
	switch (v->type)
	{
		case SVEC_DICT32:
			{
				const SiftGranuleDict *d = v->dict;
				const uint32 code = ((const uint32 *) v->data)[r];

				c->p = d->bytes + d->off[code];
				c->len = d->off[code + 1] - d->off[code];
				break;
			}
		case SVEC_STRVIEW:
			c->p = sift_vstr_bytes(&((const SiftStrView *) v->data)[r]);
			c->len = ((const SiftStrView *) v->data)[r].len;
			break;
		case SVEC_UUID:
			sift_uuid16_bytes(&((const SiftUuid16 *) v->data)[r], c->uuid);
			c->p = (const char *) c->uuid;
			c->len = sizeof(c->uuid);
			break;
		case SVEC_NUM64:
		case SVEC_NUM128:
			c->wire = sift_distinct_numeric_wire(sift_agg_native_datum(v, (uint16) r, NUMERICOID, v->scale));
			c->p = VARDATA(c->wire);
			c->len = VARSIZE(c->wire) - VARHDRSZ;
			break;
		case SVEC_DATUM:
			if (v->typid == NUMERICOID)
			{
				c->wire = sift_distinct_numeric_wire(((const Datum *) v->data)[r]);
				c->p = VARDATA(c->wire);
				c->len = VARSIZE(c->wire) - VARHDRSZ;
			}
			else
			{
				c->p = DatumGetPointer(((const Datum *) v->data)[r]);
				c->len = (uint32) v->typlen;
			}
			break;
		case SVEC_F64:
			c->i = (int64) sift_distinct_f64_bits(((const double *) v->data)[r]);
			break;
		case SVEC_I32:
			c->i = ((const int32 *) v->data)[r];
			if (date_to_ts)
				c->i = sift_star_date_to_ts_key((int32) c->i);
			break;
		case SVEC_BOOL:
			c->i = ((const uint8 *) v->data)[r];
			break;
		default:
			c->i = ((const int64 *) v->data)[r];
			if (date_to_ts)
				c->i = sift_star_date_to_ts_key((int32) c->i);
			break;
	}
}

static bool
key_matches(const SiftStarDim *d, uint32 row0, const Cell *k)
{
	for (int c = 0; c < d->shape.nkeys; c++)
	{
		const bool	da = d->null[c][row0],
					db = k[c].isnull;

		if (da || db)
		{
			if (da != db)
				return false;
			continue;
		}
		if (d->shape.kcls[c] == SSC_STR)
		{
			if (d->len[c][row0] != k[c].len || memcmp(d->arena + d->col[c][row0], k[c].p, k[c].len) != 0)
				return false;
		}
		else if (d->col[c][row0] != (uint64) k[c].i)
			return false;
	}
	return true;
}

/* The key of fact row r of a hashed table in k, and its first slot; false when a non-null-safe key has a NULL */
static bool
key_slot(const SiftStarDim *d, const SiftStarProbe *p, uint32 r, Cell *k, uint32 *slot)
{
	uint64		h = 0;

	for (int c = 0; c < d->shape.nkeys; c++)
	{
		uint64		kh;

		probe_cell(p->key[c], r, ((d->shape.date_to_ts_mask >> c) & 1) != 0, &k[c]);
		if (k[c].isnull)
		{
			if (!((d->shape.null_safe >> c) & 1))
			{
				free_cells(k, c);
				return false;
			}
			kh = SIFT_STAR_NULL_KEY_HASH;
		}
		else if (d->shape.kcls[c] == SSC_STR)
			kh = p->key[c]->type == SVEC_DICT32 ?
				sift_star_dict_hash(p->key[c]->dict, ((const uint32 *) p->key[c]->data)[r]) :
				sift_star_hash_bytes64(k[c].p, k[c].len);
		else
			kh = sift_star_mix64((uint64) k[c].i);
		h = sift_star_mix64(h * 31 + kh);
	}
	*slot = (uint32) h & (d->ht_cap - 1);
	return true;
}

static uint32
slot_first(const SiftStarDim *d, uint32 slot, const Cell *k)
{
	for (; d->head[slot] != 0; slot = (slot + 1) & (d->ht_cap - 1))
		if (key_matches(d, d->head[slot] - 1, k))
			return d->head[slot];
	return 0;
}

uint32
sift_star_probe_i64(const SiftStarDim *d, int64 key, bool valid)
{
	Cell		cells[SIFT_STAR_MAX_KEYS];
	uint64		hash = 0;

	if (d->dense)
		return valid ? sift_star_dense_row(d, key) : 0;
	for (int k = 0; k < d->shape.nkeys; k++)
	{
		const int64 value = valid && ((d->shape.date_to_ts_mask >> k) & 1) ? sift_star_date_to_ts_key((int32) key) : key;

		if (!valid && !((d->shape.null_safe >> k) & 1))
			return 0;
		Assert(d->shape.kcls[k] == SSC_INT);
		cells[k] = (Cell) {.i = value,.isnull = !valid};
		hash = sift_star_mix64(hash * 31 + (valid ? sift_star_mix64(value) : SIFT_STAR_NULL_KEY_HASH));
	}
	return slot_first(d, (uint32) hash & (d->ht_cap - 1), cells);
}

uint32
sift_star_probe_key(const SiftStarDim *d, const SiftStarDim *src, uint32 row)
{
	Assert(d->shape.nkeys == 1 && src->shape.nkeys == 1 && d->shape.kcls[0] == src->shape.kcls[0]);
	if (sift_star_row_null_key(src, row))
		return 0;
	const int64 bits = src->dense ? src->dbase + (int64) row : (int64) src->col[0][row];

	if (d->dense)
		return src->dense || !src->null[0][row] ? sift_star_dense_row(d, bits) : 0;
	Cell key = {.i = bits,.isnull = !src->dense && src->null[0][row]};

	if (!key.isnull && src->shape.kcls[0] == SSC_STR)
	{
		key.p = src->arena + bits;
		key.len = src->len[0][row];
	}
	return slot_first(d, (uint32) sift_star_row_hash(src, row) & (d->ht_cap - 1), &key);
}

/* the first row of the key of fact row r (1-based), 0 when there is none or a non-null-safe key has a NULL */
static uint32
hash_first(const SiftStarDim *d, const SiftStarProbe *p, uint32 r)
{
	Cell		k[SIFT_STAR_MAX_KEYS];
	uint32		slot,
				res;

	if (d->dense)
	{
		probe_cell(p->key[0], r, false, &k[0]);
		return k[0].isnull ? 0 : sift_star_dense_row(d, k[0].i);
	}
	if (!key_slot(d, p, r, k, &slot))
		return 0;
	res = slot_first(d, slot, k);
	free_cells(k, d->shape.nkeys);
	return res;
}

static uint32
part_of_hash(uint64 h, uint32 nparts)
{
	return (uint32) (h >> 32) % nparts;
}

uint32
sift_star_row_part(const SiftStarShape *sh, const SiftStarRow *row, uint32 nparts)
{
	uint64		h = 0;

	if (sift_star_is_range(sh))
		return 0;
	for (int k = 0; k < sh->nkeys; k++)
	{
		uint64		kh;

		if (row->key_null[k])
		{
			if (!((sh->null_safe >> k) & 1))
				return 0;
			kh = SIFT_STAR_NULL_KEY_HASH;
		}
		else if (sh->kcls[k] == SSC_STR)
			kh = sift_star_hash_bytes64(row->key_p[k], row->key_len[k]);
		else if (sh->kcls[k] == SSC_F64)
		{
			double		f;

			memcpy(&f, &row->key_i[k], sizeof(f));
			kh = sift_star_mix64(sift_distinct_f64_bits(f));
		}
		else
			kh = sift_star_mix64((uint64) row->key_i[k]);
		h = sift_star_mix64(h * 31 + kh);
	}
	return part_of_hash(h, nparts);
}

/* the part of row i of the table: that sift_star_row_part gave it */
static uint32
row_part(const SiftStarDim *d, uint32 i, uint32 nparts)
{
	return sift_star_row_null_key(d, i) ? 0 : part_of_hash(sift_star_row_hash(d, i), nparts);
}

bool
sift_star_dim_splits(const SiftStarDim *d, uint32 nparts)
{
	const uint32 n = d->dense ? d->dcap : d->nrows;
	int64		first = -1;

	for (uint32 i = 0; i < n; i++)
	{
		if (d->dense && !sift_star_dense_has(d, i))
			continue;
		if (first < 0)
			first = row_part(d, i, nparts);
		else if (row_part(d, i, nparts) != (uint32) first)
			return true;
	}
	return false;
}

uint32
sift_star_probe_part(const SiftStarShape *sh, const SiftStarProbe *p, uint32 r, uint32 nparts)
{
	uint64		h = 0;

	if (sift_star_is_range(sh))
		return 0;
	for (int k = 0; k < sh->nkeys; k++)
	{
		Cell		c;
		uint64		kh;

		probe_cell(p->key[k], r, ((sh->date_to_ts_mask >> k) & 1) != 0, &c);
		if (c.isnull)
		{
			if (!((sh->null_safe >> k) & 1))
				return 0;
			kh = SIFT_STAR_NULL_KEY_HASH;
		}
		else if (sh->kcls[k] == SSC_STR)
			kh = p->key[k]->type == SVEC_DICT32 ?
				sift_star_dict_hash(p->key[k]->dict, ((const uint32 *) p->key[k]->data)[r]) :
				sift_star_hash_bytes64(c.p, c.len);
		else
			kh = sift_star_mix64((uint64) c.i);
		if (c.wire != NULL)
			pfree(c.wire);
		h = sift_star_mix64(h * 31 + kh);
	}
	return part_of_hash(h, nparts);
}

uint16
sift_star_apply(const SiftStarDim *d, const uint32 *match, const uint64 *gate, uint16 n, uint64 *mask)
{
	const SiftAggJoinMode mode = d->shape.mode;
	uint16		left = 0;

	for (uint16 r = 0; r < n; r++)
	{
		if (!((mask[r >> 6] >> (r & 63)) & 1))
			continue;
		if (!sift_star_keeps_fact(mode))
		{
			const bool	matched = match[r] != 0 && sift_star_bit_at(gate, r);

			if (matched == sift_star_anti(mode))
				mask[r >> 6] &= ~(UINT64CONST(1) << (r & 63));
		}
		left += (mask[r >> 6] >> (r & 63)) & 1;
	}
	return left;
}

void
sift_star_gather_bits(const SiftStarDim *d, int pay, const uint32 *dim_row, uint16 n, uint64 *out, uint64 *valid_out)
{
	memset(valid_out, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (uint16 i = 0; i < n; i++)
	{
		const uint32 row = dim_row[i];
		const bool	ok = row != 0 && !sift_star_pay_null(d, pay, row - 1);

		out[i] = ok ? sift_star_pay_bits(d, pay, row - 1) : 0;
		valid_out[i >> 6] |= (uint64) ok << (i & 63);
	}
}

void
sift_star_gather_str(const SiftStarDim *d, int pay, const uint32 *dim_row, uint16 n, SiftStrView *out, uint64 *valid_out)
{
	memset(valid_out, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (uint16 i = 0; i < n; i++)
	{
		const uint32 row = dim_row[i];
		const bool	ok = row != 0 && !sift_star_pay_null(d, pay, row - 1);

		out[i] = ok ? sift_vstr_make(d->arena + sift_star_pay_bits(d, pay, row - 1), sift_star_pay_len(d, pay, row - 1)) : (SiftStrView) {0};
		valid_out[i >> 6] |= (uint64) ok << (i & 63);
	}
}

void
sift_star_gather_datum(const SiftStarDim *d, int pay, const uint32 *dim_row, uint16 n, uint64 *out, uint64 *valid_out)
{
	memset(valid_out, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (uint16 i = 0; i < n; i++)
	{
		const uint32 row = dim_row[i];
		const bool	ok = row != 0 && !sift_star_pay_null(d, pay, row - 1);

		out[i] = ok ? (uint64) (uintptr_t) (d->arena + sift_star_pay_bits(d, pay, row - 1)) : 0;
		valid_out[i >> 6] |= (uint64) ok << (i & 63);
	}
}

/* ---- the pairs ---- */

static inline bool
lo_holds(const SiftStarDim *d, int64 lo, int64 x)
{
	return x > lo || (d->shape.lo_inc && x == lo);
}

static inline bool
hi_holds(const SiftStarDim *d, int64 hi, int64 x)
{
	return x < hi || (d->shape.hi_inc && x == hi);
}

/* the periods below position p (inclusive) of the tree's span [nl, nr] of the sorted order whose hi holds x, in that order: the descent skips a span whose largest hi does not */
static uint32
stab(const SiftStarDim *d, uint32 node, uint32 nl, uint32 nr, uint32 p, int64 x, uint32 *out, uint32 cap, uint32 n)
{
	uint32		mid;

	if ((cap == 1 && n > 0) || nl > p || !hi_holds(d, d->rng_max[node], x))
		return n;
	if (nl == nr)
	{
		if (n < cap)
			out[n] = d->rng_ord[nl];
		return n + 1;
	}
	mid = nl + (nr - nl) / 2;
	n = stab(d, 2 * node, nl, mid, p, x, out, cap, n);
	return stab(d, 2 * node + 1, mid + 1, nr, p, x, out, cap, n);
}

static uint32
sift_star_range_hits(const SiftStarDim *d, int64 x, uint32 *out, uint32 cap)
{
	uint32		lo = 0,
				hi = d->nrng;

	/* the periods whose lo holds x are a prefix of the sorted order */
	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (lo_holds(d, d->rng_lo[mid], x))
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo == 0)
		return 0;
	if (d->rng_disjoint)
	{
		if (!hi_holds(d, d->rng_hi[lo - 1], x))
			return 0;
		if (cap > 0)
			out[0] = d->rng_ord[lo - 1];
		return 1;
	}
	return stab(d, 1, 0, d->nrng - 1 + (d->rng_size - d->nrng), lo - 1, x, out, cap, 0);
}

/* the first period that holds the point of the row (the rows that hold it are kept in the cursor), 1-based; 0 when none */
static uint32
range_first(const SiftStarDim *d, const SiftStarProbe *p, uint32 r, SiftStarCursor *cur)
{
	Cell		c;

	probe_cell(p->key[0], r, false, &c);
	cur->hit_at = 0;
	cur->nhit = c.isnull ? 0 : sift_star_range_hits(d, c.i, cur->hit, cur->hit_cap);
	return cur->nhit > 0 ? cur->hit[0] + 1 : 0;
}

static uint32
first_match(const SiftStarDim *d, const SiftStarProbe *p, const uint64 *gate, uint32 r, SiftStarCursor *cur)
{
	if (!sift_star_bit_at(gate, r))
		return 0;
	return sift_star_is_range(&d->shape) ? range_first(d, p, r, cur) : hash_first(d, p, r);
}

static uint32
next_match(const SiftStarDim *d, uint32 chain, SiftStarCursor *cur)
{
	if (sift_star_is_range(&d->shape))
		return ++cur->hit_at < cur->nhit ? cur->hit[cur->hit_at] + 1 : 0;
	return d->dense || d->unique_keys ? 0 : d->next[chain - 1];
}

void
sift_star_cursor_init(const SiftStarDim *d, SiftStarCursor *cur)
{
	*cur = (SiftStarCursor) {0};
	if (d->nrng > 0)
	{
		cur->hit_cap = d->rng_disjoint ? 1 : d->nrng;
		cur->hit = palloc(cur->hit_cap * sizeof(uint32));
	}
}

void
sift_star_cursor_free(SiftStarCursor *cur)
{
	if (cur->hit != NULL)
		pfree(cur->hit);
}

#define PROBE_AHEAD	16

/* The rows of a hashed table, PROBE_AHEAD at a time: their slots are hashed and fetched before the first is looked at, so that the misses of a table past the cache overlap */
static uint32
probe_hashed(const SiftStarDim *d, const SiftStarProbe *p, uint32 *match)
{
	Cell		k[PROBE_AHEAD][SIFT_STAR_MAX_KEYS];
	uint32		slot[PROBE_AHEAD];
	bool		keyed[PROBE_AHEAD];
	uint32		hits = 0;

	for (uint32 r0 = 0; r0 < p->n; r0 += PROBE_AHEAD)
	{
		const uint32 m = Min(PROBE_AHEAD, p->n - r0);

		for (uint32 i = 0; i < m; i++)
		{
			keyed[i] = sift_star_bit_at(p->active, r0 + i) && key_slot(d, p, r0 + i, k[i], &slot[i]);
			if (keyed[i])
				__builtin_prefetch(&d->head[slot[i]]);
		}
		for (uint32 i = 0; i < m; i++)
		{
			if (keyed[i])
			{
				match[r0 + i] = slot_first(d, slot[i], k[i]);
				free_cells(k[i], d->shape.nkeys);
			}
			else
				match[r0 + i] = 0;
			hits += match[r0 + i] != 0;
		}
	}
	return hits;
}

#define PROBE_MEMO_SLOTS 256

typedef struct ProbeMemoKey
{
	uint64 word[SIFT_STAR_MAX_KEYS][2];
	uint32 nulls;
} ProbeMemoKey;

typedef struct ProbeMemoEntry
{
	ProbeMemoKey key;
	uint32 match;
} ProbeMemoEntry;

static bool
probe_memo_eligible(const SiftStarDim *d, const SiftStarProbe *p)
{
	int codes = 0;

	for (int k = 0; k < d->shape.nkeys; k++)
	{
		const SiftVec *v = p->key[k];

		if (v->nan != NULL || (v->type != SVEC_DICT32 && v->type != SVEC_STRVIEW &&
							  v->type != SVEC_I32 && v->type != SVEC_I64 && v->type != SVEC_BOOL))
			return false;
		codes += v->type == SVEC_DICT32;
	}
	return codes > 0 && d->shape.nkeys > 1;
}

static inline bool
probe_memo_key(const SiftStarDim *d, const SiftStarProbe *p, uint32 row, ProbeMemoKey *key)
{
	for (int k = 0; k < d->shape.nkeys; k++)
	{
		const SiftVec *v = p->key[k];

		if (!v->all_valid && !sift_star_bit_at(v->valid, row))
		{
			if (!((d->shape.null_safe >> k) & 1))
				return false;
			key->nulls |= UINT32_C(1) << k;
		}
		else if (v->type == SVEC_STRVIEW)
			memcpy(key->word[k], &((const SiftStrView *) v->data)[row], sizeof(key->word[k]));
		else if (v->type == SVEC_DICT32 || v->type == SVEC_I32)
			key->word[k][0] = ((const uint32 *) v->data)[row];
		else if (v->type == SVEC_I64)
			key->word[k][0] = ((const uint64 *) v->data)[row];
		else
			key->word[k][0] = ((const uint8 *) v->data)[row];
	}
	return true;
}

/* Codes are local to the input vectors. Long string views keep their pointer identity within this probe. */
static uint32
probe_memo(const SiftStarDim *d, const SiftStarProbe *p, uint32 *match)
{
	ProbeMemoEntry memo[PROBE_MEMO_SLOTS];
	bool occupied[PROBE_MEMO_SLOTS] = {0};
	uint32 hits = 0;

	for (uint32 r = 0; r < p->n; r++)
	{
		ProbeMemoKey key = {0};

		match[r] = 0;
		if (!sift_star_bit_at(p->active, r) || !probe_memo_key(d, p, r, &key))
			continue;
		uint64 hash = key.nulls;

		for (int k = 0; k < d->shape.nkeys; k++)
			hash = (hash * 31 + key.word[k][0]) * UINT64CONST(0x9e3779b97f4a7c15) + key.word[k][1];
		const uint32 slot = sift_star_mix64(hash) & (PROBE_MEMO_SLOTS - 1);
		ProbeMemoEntry *e = &memo[slot];

		if (!occupied[slot] || key.nulls != e->key.nulls || memcmp(key.word, e->key.word, sizeof(key.word)) != 0)
		{
			*e = (ProbeMemoEntry) {.key = key,.match = hash_first(d, p, r)};
			occupied[slot] = true;
		}
		match[r] = e->match;
		hits += e->match != 0;
	}
	return hits;
}

static uint32
probe_dict_single(const SiftStarDim *d, const SiftStarProbe *p, uint32 *match)
{
	const SiftVec *v = p->key[0];
	const SiftGranuleDict *gd = v->dict;
	const uint32 *codes = (const uint32 *) v->data;
	const bool	null_safe = (d->shape.null_safe & 1) != 0;
	DictRowSlot *rc = &dict_row_cache;
	uint32		hits = 0;

	if (rc->dim != d || rc->head != d->head || rc->nrows != d->nrows || rc->ht_cap != d->ht_cap ||
		!sift_dict_cache_valid(gd, rc->gen) || rc->bytes != gd->bytes || rc->n != gd->n)
	{
		rc->dim = d;
		rc->head = d->head;
		rc->nrows = d->nrows;
		rc->ht_cap = d->ht_cap;
		rc->gen = gd->gcx_gen;
		rc->bytes = gd->bytes;
		rc->n = gd->n;
		rc->null_row = UINT32_MAX;
		memset(rc->row_ids, 0xff, (Size) gd->n * sizeof(uint32));
	}
	for (uint32 r = 0; r < p->n; r++)
	{
		uint32		row = 0;

		if (!sift_star_bit_at(p->active, r))
		{
			match[r] = 0;
			continue;
		}
		if (!v->all_valid && !sift_star_bit_at(v->valid, r))
		{
			if (null_safe)
			{
				if (rc->null_row == UINT32_MAX)
				{
					Cell		c = {.isnull = true};
					const uint32 sl = (uint32) sift_star_mix64(SIFT_STAR_NULL_KEY_HASH) & (d->ht_cap - 1);

					rc->null_row = slot_first(d, sl, &c);
				}
				row = rc->null_row;
			}
		}
		else
		{
			const uint32 code = codes[r];

			if (rc->row_ids[code] == UINT32_MAX)
			{
				const uint32 off = gd->off[code];
				Cell		c = {.p = gd->bytes + off, .len = gd->off[code + 1] - off};
				const uint32 sl = (uint32) sift_star_mix64(sift_star_dict_hash(gd, code)) & (d->ht_cap - 1);

				rc->row_ids[code] = slot_first(d, sl, &c);
			}
			row = rc->row_ids[code];
		}
		match[r] = row;
		hits += row != 0;
	}
	return hits;
}

uint32
sift_star_probe(const SiftStarDim *d, const SiftStarProbe *p, uint32 *match)
{
	uint32		hits = 0;
	uint32		first;
	SiftStarCursor cur = {.hit_cap = 1,.hit = &first};

	if (d->lazy != NULL)
		return sift_star_lazy_probe((SiftStarDim *) d, p, match);
	if (!sift_star_is_range(&d->shape) && !d->dense)
	{
		if (d->shape.nkeys == 1 && d->shape.kcls[0] == SSC_STR && p->key[0]->type == SVEC_DICT32 &&
			p->key[0]->nan == NULL && p->key[0]->dict != NULL)
		{
			const SiftGranuleDict *gd = (const SiftGranuleDict *) p->key[0]->dict;

			if (gd->gcx_gen != 0 && gd->n <= DICT_CACHE_MAX)
				return probe_dict_single(d, p, match);
		}
		return probe_memo_eligible(d, p) ? probe_memo(d, p, match) : probe_hashed(d, p, match);
	}
	for (uint32 r = 0; r < p->n; r++)
	{
		match[r] = first_match(d, p, p->active, r, &cur);
		hits += match[r] != 0;
	}
	return hits;
}

uint32
sift_star_expand(const SiftStarDim *d, const SiftStarProbe *p, const uint64 *gate, SiftStarCursor *cur, uint16 *fact_idx, uint32 *dim_row, uint32 cap)
{
	uint32		out = 0;

	while (cur->row < p->n && out < cap)
	{
		const uint32 r = cur->row;

		if (!sift_star_bit_at(p->active, r))
		{
			cur->row++;
			continue;
		}
		if (!cur->in_row)
		{
			cur->chain = first_match(d, p, gate, r, cur);
			cur->in_row = true;
			if (cur->chain == 0)
			{
				if (sift_star_is_left(&d->shape))
				{
					fact_idx[out] = (uint16) r;
					dim_row[out++] = 0;
				}
				cur->row++;
				cur->in_row = false;
				continue;
			}
		}
		fact_idx[out] = (uint16) r;
		dim_row[out++] = cur->chain;
		cur->chain = next_match(d, cur->chain, cur);
		if (cur->chain == 0)
		{
			cur->row++;
			cur->in_row = false;
		}
	}
	return out;
}

bool
sift_star_cursor_done(const SiftStarCursor *cur, uint16 n)
{
	return cur->row >= n;
}

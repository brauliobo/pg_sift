/*
 * agg/win/par.c - the partition regroup of agg/win/par.h.
 */
/* check-memory: allow-allocs the rows are held up to max_bytes, which the planner takes from work_mem; the arrays follow its rows and partitions */
#include "postgres.h"

#include <math.h>
#include <stdalign.h>

#include "catalog/pg_type_d.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/typcache.h"
#include "utils/varlena.h"

#include "agg/batch.h"
#include "agg/datum.h"
#include "agg/ht/generic.h"
#include "agg/scalar.h"
#include "agg/win/par.h"
#include "agg/win/spill.h"
#include "agg/win/x_glue.h"
#include "core/limits.h"
#include "core/memtrack.h"

#define RG_FIRST_ROWS		SIFT_VEC_LEN
#define RG_FIRST_SLOTS		1024
#define RG_MAX_ROWS			(MaxAllocSize / sizeof(SiftI128))
#define RG_MAX_GROUPS		33554431
#define RG_NO_GROUP			UINT32_MAX
#define RG_CHUNK			65536

typedef struct RgChunk
{
	struct RgChunk *next;
	size_t		used;
	char		bytes[RG_CHUNK];
} RgChunk;

typedef struct SiftWinRegroupSpec
{
	int			ncols;
	SiftVecType type[SIFT_AGG_MAX_COLS];
	int16		scale[SIFT_AGG_MAX_COLS];
	Oid			typid[SIFT_AGG_MAX_COLS];
	Oid			collid[SIFT_AGG_MAX_COLS];
	int			n_part;
	int			*part_slot;
	Oid			*part_collid;
	int			n_ord;
	SiftWinPsKey *ord;
	uint64		keep;
	uint64		max_bytes;
} SiftWinRegroupSpec;

typedef struct Regroup
{
	SiftAggSource src;			/* first: the source handed out */
	SiftAggSource *in;
	MemoryContext cx;
	MemoryContext data_cx;		/* SVEC_DATUM copies & generic key interners */
	MemoryContext tmp_cx;		/* transient Datum conversions per batch */
	MemoryContext spill_cx;		/* decoded varlena strings/datums per spill output batch */
	SiftWinRegroupSpec spec;
	size_t		esz[SIFT_AGG_MAX_COLS];
	int16		typlen[SIFT_AGG_MAX_COLS];
	bool		typbyval[SIFT_AGG_MAX_COLS];
	FmgrInfo	*ord_cmp;
	bool		*ord_has_cmp;
	SiftGenKey **gen;
	uint32		*nan_code;
	uint64		row_bytes;
	uint64		extra_bytes;
	RgChunk    *chunks;
	uint32		n;
	uint32		cap;
	char	   *data[SIFT_AGG_MAX_COLS];
	uint8	   *valid[SIFT_AGG_MAX_COLS];	/* of each row: SIFT_CELL_STATE_* */
	uint64	   *tag;
	uint32	   *gid;			/* of each row: its partition */
	uint32		ngroups;
	uint32		gcap;
	int64	   *gkey;			/* of each partition: its key values (0 for a NULL one) */
	bool	   *gnull;			/* and whether each key is NULL */
	int64	   *key;
	bool	   *nulls;
	uint32	   *slot;			/* the hash table over the keys: partition number + 1, 0 empty */
	uint32		nslot;
	uint32	   *order;			/* the rows by partition */
	uint32		pos;
	SiftWinSpill *sp;			/* the rows are more than max_bytes: they are here, sorted by the partition keys */
	uint8	   *ostate[SIFT_AGG_MAX_COLS];
	int64		opart[SIFT_VEC_LEN];
	int64	  (*opeer)[SIFT_VEC_LEN];
	int64	  **spill_peer;
	int64		spill_part_id;
	int64		*spill_prev_part;
	bool		spill_have_prev;
	char	   *obuf[SIFT_AGG_MAX_COLS];
	uint64		ovalid[SIFT_AGG_MAX_COLS][SIFT_VEC_WORDS];
	uint64		onan[SIFT_AGG_MAX_COLS][SIFT_VEC_WORDS];
	SiftVec		*ovec;
	uint64	   *otag;
} Regroup;

static bool
sift_win_regroup_type_ok(SiftVecType t)
{
	return t == SVEC_I32 || t == SVEC_I64 || t == SVEC_F64 || t == SVEC_NUM64 || t == SVEC_NUM128 ||
		t == SVEC_STRVIEW || t == SVEC_BOOL || t == SVEC_DATUM;
}

static size_t
elem_size(SiftVecType t)
{
	switch (t)
	{
		case SVEC_BOOL:
			return sizeof(uint8);
		case SVEC_I32:
			return sizeof(int32);
		case SVEC_NUM128:
			return sizeof(SiftI128);
		case SVEC_STRVIEW:
			return sizeof(SiftStrView);
		default:
			return sizeof(int64);
	}
}

static inline void
copy_elem(char *dst, uint32 di, const char *src, uint32 si, size_t esz)
{
	if (esz == sizeof(uint8))
		((uint8 *) dst)[di] = ((const uint8 *) src)[si];
	else if (esz == sizeof(int32))
		((int32 *) dst)[di] = ((const int32 *) src)[si];
	else if (esz == sizeof(int64))
		((int64 *) dst)[di] = ((const int64 *) src)[si];
	else
		memcpy(dst + (size_t) di * esz, src + (size_t) si * esz, esz);
}

static uint64
row_bytes_of(const SiftVecType *type, int ncols)
{
	uint64		b = sizeof(uint64) + 2 * sizeof(uint32);

	for (int c = 0; c < ncols; c++)
		b += elem_size(type[c]) + 1 + (type[c] == SVEC_STRVIEW || type[c] == SVEC_DATUM ? 32 : 0);
	return b;
}

static uint64
regroup_group_bytes(int n_part)
{
	return n_part * (sizeof(int64) + sizeof(bool)) + 2 * sizeof(uint32);
}

bool
sift_win_regroup_fits(const SiftAggInput *input, const List *vars, int n_part, double rows, double groups, uint64 keep, uint64 max_bytes)
{
	SiftAggInput in = *input;
	SiftVecType type[SIFT_AGG_MAX_COLS];

	foreach_ptr(Var, v, (List *) vars)
		sift_agg_input_add_var(&in, v);
	if (in.ncols >= SIFT_AGG_MAX_COLS)
		return false;
	for (int i = 0; i < in.ncols; i++)
	{
		if (!sift_win_regroup_type_ok(in.col[i].type))
			return false;
		type[i] = in.col[i].type;
	}
	/* keep_best leaves the first keep rows of each partition whenever the rows fill the memory: twice that is what the plan counts on */
	if (keep > 0)
		rows = Min(rows, 2.0 * keep * groups);
	return rows * row_bytes_of(type, in.ncols) + groups * regroup_group_bytes(n_part) <= max_bytes * 0.9;
}

static bool
grow_rows(Regroup *g)
{
	const uint64 used = g->gcap * regroup_group_bytes(g->spec.n_part) + g->extra_bytes;
	const uint64 rsz = sizeof(uint64) + 2 * sizeof(uint32);
	uint64		per_row = rsz;

	for (int c = 0; c < g->spec.ncols; c++)
		per_row += g->esz[c] + 1;
	{
		const uint64 room = g->spec.max_bytes > used ? (g->spec.max_bytes - used) / per_row : 0;
		const uint32 cap = (uint32) Min(Min(room, (uint64) sift_limit(win_regroup_rows, RG_MAX_ROWS)), g->cap == 0 ? RG_FIRST_ROWS : (uint64) g->cap * 2);

		if (cap <= g->cap)
			return false;
		for (int c = 0; c < g->spec.ncols; c++)
		{
			g->data[c] = g->cap == 0 ? MemoryContextAllocAligned(g->cx, (Size) cap * g->esz[c], alignof(SiftI128), 0) : repalloc(g->data[c], (Size) cap * g->esz[c]);
			g->valid[c] = g->cap == 0 ? MemoryContextAlloc(g->cx, cap) : repalloc(g->valid[c], cap);
		}
		g->tag = g->cap == 0 ? MemoryContextAlloc(g->cx, (Size) cap * sizeof(uint64)) : repalloc(g->tag, (Size) cap * sizeof(uint64));
		g->gid = g->cap == 0 ? MemoryContextAlloc(g->cx, (Size) cap * sizeof(uint32)) : repalloc(g->gid, (Size) cap * sizeof(uint32));
		g->cap = cap;
		return true;
	}
}

static inline uint64
mix(uint64 h, uint64 v)
{
	h ^= v + UINT64CONST(0x9E3779B97F4A7C15) + (h << 6) + (h >> 2);
	h *= UINT64CONST(0xFF51AFD7ED558CCD);
	return h ^ (h >> 32);
}

static inline uint64
key_hash(const int64 *key, const bool *nulls, int n)
{
	uint64		h = 0;

	for (int k = 0; k < n; k++)
		h = mix(h, nulls[k] ? UINT64CONST(0x9E3779B97F4A7C15) : (uint64) key[k]);
	return h;
}

static void
rehash(Regroup *g, uint32 nslot)
{
	if (g->slot != NULL)
		pfree(g->slot);
	g->slot = MemoryContextAllocZero(g->cx, (Size) nslot * sizeof(uint32));
	g->nslot = nslot;
	for (uint32 id = 0; id < g->ngroups; id++)
	{
		uint32		i = key_hash(&g->gkey[(Size) id * g->spec.n_part], &g->gnull[(Size) id * g->spec.n_part], g->spec.n_part) & (nslot - 1);

		while (g->slot[i] != 0)
			i = (i + 1) & (nslot - 1);
		g->slot[i] = id + 1;
	}
}

static bool
grow_groups(Regroup *g)
{
	uint64		used = g->extra_bytes;

	for (int c = 0; c < g->spec.ncols; c++)
		used += (uint64) g->cap * (g->esz[c] + 1);
	used += (uint64) g->cap * (sizeof(uint64) + sizeof(uint32));
	{
		const uint64 room = g->spec.max_bytes > used ? (g->spec.max_bytes - used) / regroup_group_bytes(g->spec.n_part) : 0;
		const uint64 max_groups = Min((uint64) sift_limit(win_regroup_groups, RG_MAX_GROUPS), MaxAllocSize / (g->spec.n_part * sizeof(int64)));
		const uint32 gcap = (uint32) Min(Min(room, max_groups), g->gcap == 0 ? RG_FIRST_SLOTS : (uint64) g->gcap * 2);

		if (gcap <= g->gcap)
			return false;
		g->gkey = g->gcap == 0 ? MemoryContextAlloc(g->cx, (Size) gcap * g->spec.n_part * sizeof(int64)) : repalloc(g->gkey, (Size) gcap * g->spec.n_part * sizeof(int64));
		const Size null_bytes = (Size) gcap * g->spec.n_part * sizeof(bool);

		g->gnull = g->gcap == 0 ? MemoryContextAlloc(g->cx, null_bytes) : repalloc(g->gnull, null_bytes);
		g->gcap = gcap;
		return true;
	}
}

/* the partition of the key (the number of a new one when the key has not been seen), RG_NO_GROUP when a new one does not fit */
static uint32
group_of(Regroup *g, const int64 *key, const bool *nulls)
{
	const int	np = g->spec.n_part;
	uint32		i = key_hash(key, nulls, np) & (g->nslot - 1);

	for (uint32 id; (id = g->slot[i]) != 0; i = (i + 1) & (g->nslot - 1))
		if (memcmp(&g->gnull[(Size) (id - 1) * np], nulls, np * sizeof(bool)) == 0 && memcmp(&g->gkey[(Size) (id - 1) * np], key, np * sizeof(int64)) == 0)
			return id - 1;
	if (g->ngroups == g->gcap && !grow_groups(g))
		return RG_NO_GROUP;
	memcpy(&g->gkey[(Size) g->ngroups * np], key, np * sizeof(int64));
	memcpy(&g->gnull[(Size) g->ngroups * np], nulls, np * sizeof(bool));
	g->slot[i] = ++g->ngroups;
	if ((uint64) g->ngroups * 2 > g->nslot)
		rehash(g, g->nslot * 2);
	return g->ngroups - 1;
}

static inline int64
int_at(const SiftVec *v, uint32 r)
{
	if (v->type == SVEC_BOOL)
		return ((const uint8 *) v->data)[r];
	return v->type == SVEC_I32 ? ((const int32 *) v->data)[r] : ((const int64 *) v->data)[r];
}

static void
free_chunks(RgChunk *ch)
{
	while (ch != NULL)
	{
		RgChunk    *next = ch->next;

		pfree(ch);
		ch = next;
	}
}

static char *
arena_copy(Regroup *g, const char *p, uint32 len)
{
	RgChunk    *ch = g->chunks;

	if (ch == NULL || ch->used + len > RG_CHUNK)
	{
		ch = MemoryContextAlloc(g->cx, sift_alloc_grow(0, Max(sizeof(RgChunk), offsetof(RgChunk, bytes) + (Size) len), "a string of a window partition"));
		ch->next = g->chunks;
		ch->used = 0;
		g->chunks = ch;
	}
	memcpy(ch->bytes + ch->used, p, len);
	ch->used += len;
	g->extra_bytes += len;
	return ch->bytes + ch->used - len;
}

static void
free_rows(Regroup *g, bool drop_gid)
{
	if (g->cap > 0)
	{
		for (int c = 0; c < g->spec.ncols; c++)
		{
			pfree(g->data[c]);
			pfree(g->valid[c]);
		}
		pfree(g->tag);
	}
	if (drop_gid && g->gid != NULL)
	{
		pfree(g->gid);
		g->gid = NULL;
	}
	if (g->gkey != NULL)
	{
		pfree(g->gkey);
		pfree(g->gnull);
	}
	if (g->slot != NULL)
		pfree(g->slot);
	free_chunks(g->chunks);
	g->chunks = NULL;
	g->extra_bytes = 0;
	for (int k = 0; k < g->spec.n_part; k++)
	{
		if (g->gen[k] != NULL)
		{
			sift_genkey_free(g->gen[k]);
			g->gen[k] = NULL;
		}
	}
	if (g->data_cx != NULL && drop_gid)
		MemoryContextReset(g->data_cx);
	g->cap = 0;
	g->n = 0;
	g->gkey = NULL;
	g->gnull = NULL;
	g->slot = NULL;
}

/* The spill gives each partition in its window order. */
static void
start_spill(Regroup *g)
{
	SiftWinPsSpec ps = {.ncols = g->spec.ncols,.n_ord = g->spec.n_part + g->spec.n_ord};

	ps.ord = MemoryContextAlloc(g->cx, ps.n_ord * sizeof(SiftWinPsKey));

	memcpy(ps.type, g->spec.type, sizeof(ps.type));
	memcpy(ps.scale, g->spec.scale, sizeof(ps.scale));
	memcpy(ps.typid, g->spec.typid, sizeof(ps.typid));
	memcpy(ps.collid, g->spec.collid, sizeof(ps.collid));
	for (int k = 0; k < g->spec.n_part; k++)
	{
		const int	slot = g->spec.part_slot[k];

		ps.ord[k] = (SiftWinPsKey) {.slot = slot,.typid = g->spec.typid[slot],.collid = g->spec.part_collid[k]};
	}
	for (int k = 0; k < g->spec.n_ord; k++)
	{
		ps.ord[g->spec.n_part + k] = g->spec.ord[k];
		ps.ord[g->spec.n_part + k].typid = g->spec.typid[g->spec.ord[k].slot];
	}
	g->sp = sift_win_spill_begin(g->cx, &ps, g->spec.max_bytes);
	for (uint32 i = 0; i < g->n; i++)
	{
		uint8		state[SIFT_AGG_MAX_COLS];
		const char *cell[SIFT_AGG_MAX_COLS];

		for (int c = 0; c < g->spec.ncols; c++)
		{
			state[c] = g->valid[c][i];
			cell[c] = g->data[c] + (size_t) i * g->esz[c];
		}
		sift_win_spill_put(g->sp, g->tag[i], state, cell);
	}
	free_rows(g, true);
}

static void
spill_row(Regroup *g, const SiftAggBatch *b, uint32 r)
{
	uint8		state[SIFT_AGG_MAX_COLS];
	const char *cell[SIFT_AGG_MAX_COLS];

	for (int c = 0; c < g->spec.ncols; c++)
	{
		state[c] = sift_vec_state_at(&b->col[c], r);
		cell[c] = (const char *) b->col[c].data + (size_t) r * g->esz[c];
	}
	sift_win_spill_put(g->sp, b->tag[r], state, cell);
}

static const char *
sv_bytes(const SiftStrView *v)
{
	return v->len > 12 ? v->u.ptr : (const char *) v->prefix;
}

static int
cell_cmp(const Regroup *g, int c, int ord_k, uint32 i, uint32 j, Oid collid)
{
	switch (g->spec.type[c])
	{
		case SVEC_BOOL:
			{
				const uint8 *p = (const uint8 *) g->data[c];

				return (p[i] != 0) - (p[j] != 0);
			}
		case SVEC_I32:
			return sift_i32_cmp(((const int32 *) g->data[c])[i], ((const int32 *) g->data[c])[j]);
		case SVEC_F64:
			return sift_f8_cmp(((const double *) g->data[c])[i], ((const double *) g->data[c])[j]);
		case SVEC_NUM128:
			return sift_i128_cmp(((const SiftI128 *) g->data[c])[i], ((const SiftI128 *) g->data[c])[j]);
		case SVEC_STRVIEW:
			{
				const SiftStrView *a = &((const SiftStrView *) g->data[c])[i],
								  *b = &((const SiftStrView *) g->data[c])[j];

				if (OidIsValid(collid) && !sift_collate_is_c(collid))
				{
					const int	r = varstr_cmp(sv_bytes(a), (int) a->len, sv_bytes(b), (int) b->len, collid);

					return r < 0 ? -1 : r > 0;
				}
				{
					const uint32 m = Min(a->len, b->len);
					const int	r = m == 0 ? 0 : memcmp(sv_bytes(a), sv_bytes(b), m);

					return r != 0 ? r : (a->len < b->len ? -1 : a->len > b->len);
				}
			}
		case SVEC_DATUM:
			{
				const Datum *p = (const Datum *) g->data[c];
				const int32 r = DatumGetInt32(FunctionCall2Coll((FmgrInfo *) &g->ord_cmp[ord_k], collid, p[i], p[j]));

				return r < 0 ? -1 : r > 0;
			}
		default:
			return sift_i64_cmp(((const int64 *) g->data[c])[i], ((const int64 *) g->data[c])[j]);
	}
}

/* the rows by partition, then in the window order as the partition sort orders them (NULLs where the key puts them, NaN after the values), then in the order they came */
static int
row_cmp(const void *a, const void *b, void *arg)
{
	const Regroup *g = arg;
	const uint32 i = *(const uint32 *) a,
				j = *(const uint32 *) b;

	if (g->gid[i] != g->gid[j])
		return g->gid[i] < g->gid[j] ? -1 : 1;
	for (int k = 0; k < g->spec.n_ord; k++)
	{
		const SiftWinPsKey *o = &g->spec.ord[k];
		const uint8 si = g->valid[o->slot][i],
					sj = g->valid[o->slot][j];
		int			r;

		if (si == SIFT_CELL_STATE_NULL || sj == SIFT_CELL_STATE_NULL)
			r = si == sj ? 0 : ((si == SIFT_CELL_STATE_NULL) == o->nulls_first ? -1 : 1);
		else
		{
			r = si != sj ? (si == SIFT_CELL_STATE_NAN ? 1 : -1) : si == SIFT_CELL_STATE_NAN ? 0 : cell_cmp(g, o->slot, k, i, j, o->collid);
			r = o->desc ? -r : r;
		}
		if (r != 0)
			return r;
	}
	return i < j ? -1 : i > j;
}

/* the rows fill the memory: each partition keeps its best keep rows, in the order they came; whether a fourth of the rows is free after */
static bool
keep_best(Regroup *g)
{
	uint32	   *perm;
	uint8	   *take;
	RgChunk    *old;
	uint32		before;
	uint32		n = 0;

	if (g->spec.keep == 0 || g->n == 0)
		return false;
	perm = MemoryContextAlloc(g->cx, (Size) g->n * sizeof(uint32));
	take = MemoryContextAllocZero(g->cx, g->n);
	for (uint32 i = 0; i < g->n; i++)
		perm[i] = i;
	qsort_arg(perm, g->n, sizeof(uint32), row_cmp, g);
	for (uint32 i = 0, run = 0; i < g->n; i++)
	{
		run = i > 0 && g->gid[perm[i]] == g->gid[perm[i - 1]] ? run + 1 : 0;
		take[perm[i]] = run < g->spec.keep;
	}
	old = g->chunks;
	g->chunks = NULL;
	g->extra_bytes = 0;
	before = g->n;
	for (uint32 i = 0; i < before; i++)
	{
		if (!take[i])
			continue;
		for (int c = 0; c < g->spec.ncols; c++)
		{
			if (n != i)
			{
				copy_elem(g->data[c], n, g->data[c], i, g->esz[c]);
				g->valid[c][n] = g->valid[c][i];
			}
			if (g->spec.type[c] == SVEC_STRVIEW && g->valid[c][n] == SIFT_CELL_STATE_VALUE)
			{
				SiftStrView *sv = &((SiftStrView *) g->data[c])[n];

				if (sv->len > 12)
					sv->u.ptr = arena_copy(g, sv->u.ptr, sv->len);
			}
			else if (g->spec.type[c] == SVEC_DATUM && !g->typbyval[c] && g->valid[c][n] == SIFT_CELL_STATE_VALUE)
				g->extra_bytes += datumGetSize(((const Datum *) g->data[c])[n], g->typbyval[c], g->typlen[c]);
		}
		if (n != i)
		{
			g->tag[n] = g->tag[i];
			g->gid[n] = g->gid[i];
		}
		n++;
	}
	free_chunks(old);
	pfree(perm);
	pfree(take);
	g->n = n;
	for (int k = 0; k < g->spec.n_part; k++)
		if (g->gen[k] != NULL)
			g->extra_bytes += sift_genkey_bytes(g->gen[k]);
	return (uint64) n * 4 <= (uint64) g->cap * 3;
}

static Oid
genkey_type(SiftVecType vt, Oid typid)
{
	if (vt == SVEC_F64)
		return FLOAT8OID;
	if (vt == SVEC_NUM64 || vt == SVEC_NUM128)
		return NUMERICOID;
	if (vt == SVEC_STRVIEW)
		return TEXTOID;
	return getBaseType(typid);
}

static int64
part_key_value(Regroup *g, int k, const SiftVec *v, uint32 r, bool *is_null)
{
	if (g->gen[k] == NULL)
	{
		*is_null = !sift_vec_valid_at(v, r);
		return *is_null ? 0 : int_at(v, r);
	}
	if (sift_vec_nan_at(v, r))
	{
		*is_null = false;
		if (g->nan_code[k] == 0)
		{
			MemoryContext old = MemoryContextSwitchTo(g->tmp_cx);
			const Datum nan_d = v->type == SVEC_F64 ? Float8GetDatum(((const double *) v->data)[r]) : sift_agg_numeric_nan();

			g->nan_code[k] = sift_genkey_intern(g->gen[k], nan_d);
			MemoryContextSwitchTo(old);
		}
		return (int64) g->nan_code[k];
	}
	if (!sift_vec_valid_at(v, r))
	{
		*is_null = true;
		return 0;
	}
	*is_null = false;
	{
		MemoryContext old = MemoryContextSwitchTo(g->tmp_cx);
		const Datum d = sift_agg_native_datum(v, (uint16) r, genkey_type(v->type, g->spec.typid[g->spec.part_slot[k]]), v->scale);
		const int64 code = (int64) sift_genkey_intern(g->gen[k], d);

		MemoryContextSwitchTo(old);
		return code;
	}
}

static uint64
genkey_total_bytes(const Regroup *g)
{
	uint64		b = 0;

	for (int k = 0; k < g->spec.n_part; k++)
		if (g->gen[k] != NULL)
			b += sift_genkey_bytes(g->gen[k]);
	return b;
}

static void
append_row(Regroup *g, const SiftAggBatch *b, uint32 r)
{
	int64	   *key = g->key;
	bool	   *nulls = g->nulls;
	uint32		gid;

	if (g->sp == NULL && (g->n == g->cap || genkey_total_bytes(g) + g->extra_bytes > g->spec.max_bytes) &&
		!grow_rows(g) && !keep_best(g))
		start_spill(g);
	if (g->sp != NULL)
	{
		spill_row(g, b, r);
		return;
	}
	for (int k = 0; k < g->spec.n_part; k++)
	{
		const SiftVec *v = &b->col[g->spec.part_slot[k]];
		key[k] = part_key_value(g, k, v, r, &nulls[k]);
	}
	gid = group_of(g, key, nulls);
	if (gid == RG_NO_GROUP)
	{
		start_spill(g);
		spill_row(g, b, r);
		return;
	}
	for (int c = 0; c < g->spec.ncols; c++)
	{
		const SiftVec *v = &b->col[c];
		const uint8 state = sift_vec_state_at(v, r);

		g->valid[c][g->n] = state;
		memset(g->data[c] + (size_t) g->n * g->esz[c], 0, g->esz[c]);
		if (state != SIFT_CELL_STATE_VALUE)
			continue;
		if (g->spec.type[c] == SVEC_DATUM && !g->typbyval[c])
		{
			MemoryContext old = MemoryContextSwitchTo(g->data_cx);
			const Datum d = datumCopy(((const Datum *) v->data)[r], g->typbyval[c], g->typlen[c]);

			MemoryContextSwitchTo(old);
			memcpy(g->data[c] + (size_t) g->n * g->esz[c], &d, sizeof(d));
			g->extra_bytes += datumGetSize(d, g->typbyval[c], g->typlen[c]);
		}
		else
		{
			copy_elem(g->data[c], g->n, v->data, r, g->esz[c]);
			if (g->spec.type[c] == SVEC_STRVIEW)
			{
				SiftStrView *sv = &((SiftStrView *) g->data[c])[g->n];

				if (sv->len > 12)
					sv->u.ptr = arena_copy(g, sv->u.ptr, sv->len);
			}
		}
	}
	g->tag[g->n] = b->tag[r];
	g->gid[g->n] = gid;
	g->n++;
}

/* the rows by partition number, the rows of a partition in the order they came */
static void
sort_rows(Regroup *g)
{
	uint32	   *next = MemoryContextAllocZero(g->cx, ((Size) g->ngroups + 1) * sizeof(uint32));

	for (uint32 i = 0; i < g->n; i++)
		next[g->gid[i] + 1]++;
	for (uint32 p = 0; p < g->ngroups; p++)
		next[p + 1] += next[p];
	g->order = MemoryContextAlloc(g->cx, (Size) Max(g->n, 1) * sizeof(uint32));
	for (uint32 i = 0; i < g->n; i++)
		g->order[next[g->gid[i]]++] = i;
	pfree(next);
	pfree(g->slot);
	g->slot = NULL;
	if (g->gkey != NULL)
	{
		pfree(g->gkey);
		pfree(g->gnull);
	}
	g->gkey = NULL;
	g->gnull = NULL;
}

static void
drain(Regroup *g)
{
	SiftAggBatch b;

	while (g->in->next(g->in, &b))
	{
		CHECK_FOR_INTERRUPTS();
		SIFT_INVARIANT(b.tag != NULL, "the rows of a window have no tag");
		for (uint32 r = 0; r < b.n; r++)
			if (b.mask == NULL || ((b.mask[r >> 6] >> (r & 63)) & 1))
				append_row(g, &b, r);
		MemoryContextReset(g->tmp_cx);
	}
	if (g->sp != NULL)
		sift_win_spill_sort(g->sp);
	else
		sort_rows(g);
}

static uint32
memory_batch(Regroup *g)
{
	const uint32 m = Min(SIFT_VEC_LEN, g->n - g->pos);

	for (int c = 0; c < g->spec.ncols; c++)
		for (uint32 i = 0; i < m; i++)
		{
			const uint32 row = g->order[g->pos + i];

			copy_elem(g->obuf[c], i, g->data[c], row, g->esz[c]);
			g->ostate[c][i] = g->valid[c][row];
		}
	for (uint32 i = 0; i < m; i++)
	{
		const uint32 row = g->order[g->pos + i];

		g->opart[i] = (int64) g->gid[row];
		g->otag[i] = g->tag[row];
	}
	g->pos += m;
	return m;
}

static uint32
spill_batch(Regroup *g)
{
	SiftWinSpillOut o = {.cx = g->spill_cx,.tag = g->otag,.peer = g->spill_peer};
	uint32		m;

	MemoryContextReset(g->spill_cx);
	for (int c = 0; c < g->spec.ncols; c++)
	{
		o.col[c] = g->obuf[c];
		o.state[c] = g->ostate[c];
	}
	for (int k = 0; k < g->spec.n_part + g->spec.n_ord; k++)
		o.peer[k] = g->opeer[k];
	m = sift_win_spill_read(g->sp, SIFT_VEC_LEN, &o);
	for (uint32 i = 0; i < m; i++)
	{
		bool		chg = !g->spill_have_prev;

		for (int k = 0; k < g->spec.n_part; k++)
		{
			if (g->spill_have_prev && o.peer[k][i] != g->spill_prev_part[k])
				chg = true;
			g->spill_prev_part[k] = o.peer[k][i];
		}
		if (g->spill_have_prev && chg)
			g->spill_part_id++;
		g->spill_have_prev = true;
		g->opart[i] = g->spill_part_id;
	}
	return m;
}

static bool
rg_next(SiftAggSource *s, SiftAggBatch *out)
{
	Regroup    *g = (Regroup *) s;
	uint32		m;

	m = g->sp != NULL ? spill_batch(g) : g->pos < g->n ? memory_batch(g) : 0;
	if (m == 0)
		return false;
	for (int c = 0; c < g->spec.ncols; c++)
	{
		uint64	   *words = g->ovalid[c];
		bool		all_valid = true,
					has_nan = false;

		memset(words, 0, sizeof(g->ovalid[c]));
		memset(g->onan[c], 0, sizeof(g->onan[c]));
		for (uint32 i = 0; i < m; i++)
		{
			sift_vec_state_put(words, g->onan[c], i, g->ostate[c][i]);
			all_valid &= g->ostate[c][i] == SIFT_CELL_STATE_VALUE;
			has_nan |= g->ostate[c][i] == SIFT_CELL_STATE_NAN;
		}
		g->ovec[c] = (SiftVec) {.data = g->obuf[c],.valid = all_valid ? NULL : words,.nan = has_nan ? g->onan[c] : NULL,.len = (uint16) m,.all_valid = all_valid,.dense = true,
								.type = g->spec.type[c],.scale = g->spec.scale[c]};
	}
	g->ovec[g->spec.ncols] = (SiftVec) {.data = g->opart,.len = m,.all_valid = true,.dense = true,.type = SVEC_I64};
	if (g->sp != NULL)
		for (int k = 0; k < g->spec.n_ord; k++)
			g->ovec[g->spec.ncols + 1 + k] = (SiftVec) {.data = g->opeer[g->spec.n_part + k],.len = m,.all_valid = true,.dense = true,.type = SVEC_I64};
	*out = (SiftAggBatch) {.n = (uint16) m,.col = g->ovec,.tag = g->otag};
	return true;
}

static bool
rg_fetch(SiftAggSource *s, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	Regroup    *g = (Regroup *) s;

	return g->in->fetch(g->in, tag, attnos, n, values, isnull);
}

static void
rg_close(SiftAggSource *s)
{
	Regroup    *g = (Regroup *) s;

	g->in->close(g->in);
	if (g->sp != NULL)
		sift_win_spill_end(g->sp);
	free_rows(g, true);
	MemoryContextDelete(g->spill_cx);
	MemoryContextDelete(g->tmp_cx);
	MemoryContextDelete(g->data_cx);
	if (g->order != NULL)
		pfree(g->order);
	g->order = NULL;
}

static Regroup *
regroup_open(MemoryContext cx, SiftAggSource *in, const SiftWinRegroupSpec *spec)
{
	Regroup    *g = MemoryContextAllocZero(cx, sizeof(Regroup));

	SIFT_INVARIANT(spec->ncols < SIFT_AGG_MAX_COLS && spec->n_part >= 1, "window: too many columns or keys to put together");
	g->in = in;
	g->cx = cx;
	g->data_cx = sift_mem_allocset_create(cx, "sift win regroup data");
	g->tmp_cx = AllocSetContextCreate(cx, "sift win regroup tmp", ALLOCSET_SMALL_SIZES);
	g->spill_cx = AllocSetContextCreate(cx, "sift win regroup spill", ALLOCSET_SMALL_SIZES);
	g->spec = *spec;
	g->key = MemoryContextAlloc(cx, spec->n_part * sizeof(int64));
	g->nulls = MemoryContextAlloc(cx, spec->n_part * sizeof(bool));
	g->gen = MemoryContextAllocZero(cx, spec->n_part * sizeof(SiftGenKey *));
	g->nan_code = MemoryContextAllocZero(cx, spec->n_part * sizeof(uint32));
	g->ord_cmp = MemoryContextAllocZero(cx, spec->n_ord * sizeof(FmgrInfo));
	g->ord_has_cmp = MemoryContextAllocZero(cx, spec->n_ord * sizeof(bool));
	g->spill_peer = MemoryContextAlloc(cx, (spec->n_part + spec->n_ord) * sizeof(int64 *));
	g->opeer = MemoryContextAlloc(cx, (spec->n_part + spec->n_ord) * sizeof(*g->opeer));
	g->spill_prev_part = MemoryContextAlloc(cx, spec->n_part * sizeof(int64));
	g->ovec = MemoryContextAlloc(cx, (spec->ncols + 1 + spec->n_ord) * sizeof(SiftVec));
	g->row_bytes = row_bytes_of(spec->type, spec->ncols);
	for (int c = 0; c < spec->ncols; c++)
	{
		SIFT_INVARIANT(sift_win_regroup_type_ok(spec->type[c]), "window: a column of a type the partition regroup does not hold");
		g->esz[c] = elem_size(spec->type[c]);
		if (spec->type[c] == SVEC_DATUM && OidIsValid(spec->typid[c]))
			get_typlenbyval(getBaseType(spec->typid[c]), &g->typlen[c], &g->typbyval[c]);
		g->obuf[c] = MemoryContextAllocAligned(cx, g->esz[c] * SIFT_VEC_LEN + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		g->ostate[c] = MemoryContextAllocZero(cx, SIFT_VEC_LEN);
	}
	for (int k = 0; k < spec->n_part; k++)
	{
		const int	slot = spec->part_slot[k];
		const SiftVecType vt = spec->type[slot];

		if (vt != SVEC_I32 && vt != SVEC_I64 && vt != SVEC_BOOL)
			g->gen[k] = sift_genkey_new(g->data_cx, genkey_type(vt, spec->typid[slot]), spec->part_collid[k]);
	}
	for (int k = 0; k < spec->n_ord; k++)
	{
		const int	slot = spec->ord[k].slot;

		if (spec->type[slot] == SVEC_DATUM && OidIsValid(spec->typid[slot]))
		{
			TypeCacheEntry *te = lookup_type_cache(getBaseType(spec->typid[slot]), TYPECACHE_CMP_PROC_FINFO);

			if (OidIsValid(te->cmp_proc))
			{
				fmgr_info_copy(&g->ord_cmp[k], &te->cmp_proc_finfo, cx);
				g->ord_has_cmp[k] = true;
			}
		}
	}
	g->otag = MemoryContextAlloc(cx, SIFT_VEC_LEN * sizeof(uint64));
	rehash(g, RG_FIRST_SLOTS);
	g->src = (SiftAggSource) {.next = rg_next,.skip = NULL,.fetch = rg_fetch,.close = rg_close};
	return g;
}

SiftAggSource *
sift_win_regroup_over(MemoryContext cx, SiftAggSource *src, SiftAggInput *in, SiftAggWindowSpec *spec, uint64 max_bytes)
{
	SiftWinRegroupSpec rg = {.ncols = in->ncols,.n_part = spec->win.n_part,.n_ord = spec->win.n_ord,.keep = sift_agg_window_keep(spec),.max_bytes = max_bytes};
	Regroup    *g;

	rg.part_slot = MemoryContextAlloc(cx, rg.n_part * sizeof(int));
	memcpy(rg.part_slot, spec->part_slot, rg.n_part * sizeof(int));
	rg.part_collid = spec->part_collid;
	rg.ord = MemoryContextAlloc(cx, rg.n_ord * sizeof(SiftWinPsKey));
	memcpy(rg.ord, spec->ps.ord, rg.n_ord * sizeof(SiftWinPsKey));
	for (int i = 0; i < in->ncols; i++)
	{
		rg.type[i] = in->col[i].type;
		rg.scale[i] = in->col[i].scale;
		rg.typid[i] = in->col[i].typid;
	}
	for (int k = 0; k < rg.n_part; k++)
		rg.collid[rg.part_slot[k]] = spec->part_collid[k];
	for (int k = 0; k < rg.n_ord; k++)
	{
		rg.ord[k].typid = in->col[rg.ord[k].slot].typid;
		rg.ord[k].collid = spec->ord_collid[k];
		rg.collid[rg.ord[k].slot] = spec->ord_collid[k];
	}
	g = regroup_open(cx, src, &rg);
	drain(g);
	spec->part_slot[0] = rg.ncols;
	spec->win.n_part = 1;
	if (spec->winx != NULL)
		spec->winx->spec.n_part = 1;
	if (g->sp != NULL)
	{
		spec->partsort = false;
		for (int k = 0; k < rg.n_ord; k++)
			spec->ord_slot[k] = rg.ncols + 1 + k;
	}
	else
		in->col[in->ncols++] = (SiftAggInCol) {.typid = INT8OID,.type = SVEC_I64};
	return &g->src;
}

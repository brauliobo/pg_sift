/*
 * col/f2/scope/mem.c - the text, varchar and uuid members of a scope of format major 2 (f2_scope_mem.h): the codes of the scope key store of the member column, read for the rows of a granule or a slab.
 */
#include "postgres.h"

#include "access/table.h"

#include "col/f2/scope/mem.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/granule/granule.h"
#include "col/keystore/keystore.h"
#include "col/f2/cube/overlay.h"
#include "core/cmp.h"

struct SiftF2Mem
{
	SiftKeyMap *map;			/* the codes of the pairs: a writer's interns the members the store lacks, a reader's gives a pair that gained one a negative code of its own */
	Oid			store_oid;
	SiftKeyStore *store;		/* the same store, open while a loop asks for the codes of rows (sift_f2s_mem_hold): a value it lacks has no code unless the map has given it one */
	int			holds;
};

bool
sift_f2s_mem_leaf(const SiftColDef *d)
{
	return sift_f2s_plain_leaf(d) && d->store == SIFT_COLS_STR && !(d->flags & SIFT_COLD_CODED) && (d->type == SIFT_COLT_TEXT || d->type == SIFT_COLT_UUID);
}

SiftF2Mem *
sift_f2s_mem_open(Relation heap, Relation index, const SiftF2Store *store, const SiftF2ScopeCfg *sc, bool write)
{
	Relation	rel;
	AttrNumber	member,
				key;
	SiftF2Mem  *mem;

	if (store != NULL && !sift_f2s_mem_leaf(&store->schema->cols[sc->member_leaf]))
		return NULL;
	sift_scope_relation(heap, index, sc->spec, &rel, &member, &key);
	mem = palloc(sizeof(SiftF2Mem));
	mem->map = sift_keymap_open(rel, member, write);
	mem->store_oid = sift_keystore_find(rel, member);
	mem->store = NULL;
	mem->holds = 0;
	table_close(rel, NoLock);
	return mem;
}

void
sift_f2s_mem_hold(SiftF2Mem *mem)
{
	if (mem->holds++ == 0)
	{
		mem->store = sift_keystore_open(mem->store_oid, AccessShareLock);
		sift_keystore_refresh(mem->store);
	}
}

void
sift_f2s_mem_release(SiftF2Mem *mem)
{
	if (--mem->holds == 0)
	{
		sift_keystore_close(mem->store);
		mem->store = NULL;
	}
}

SiftKeyMap *
sift_f2s_mem_map(const SiftF2Mem *mem)
{
	return mem != NULL ? mem->map : NULL;
}

bool
sift_f2s_mem_transient(const SiftF2Mem *mem)
{
	return mem != NULL && sift_keymap_transient_n(mem->map) > 0;
}

const char *
sift_f2s_mem_bytes(SiftF2Mem *mem, int64 code, uint32 *len)
{
	return code < 0 ? sift_keymap_bytes(mem->map, code, len) : sift_keystore_string(mem->store, (uint32) code, len);
}

static bool
sift_f2s_mem_code(const SiftF2Mem *mem, const char *s, uint32 len, int64 *code)
{
	Assert(mem->store != NULL);
	return (*code = sift_keystore_find_code(mem->store, s, len)) >= 0 || sift_keymap_find_bytes(mem->map, s, len, code);
}

enum { MEM_STR_CACHE_SIZE = 256, MEM_STR_CACHE_MASK = MEM_STR_CACHE_SIZE - 1 };

typedef struct MemStrCache
{
	const char *p;
	uint32		len;
	uint64		hash;
	int64		code;
	bool		has;
} MemStrCache;

const int64 *
sift_f2s_mem_ints(SiftF2Mem *mem, const SiftGranuleView *v, int leaf, const uint16 *at, uint32 n, const uint8 **nulls)
{
	int64	   *code = palloc0(Max(n, 1) * sizeof(int64));
	bool	   *none = palloc0(Max(n, 1));
	SiftStrCell *cell = palloc(Max(n, 1) * sizeof(SiftStrCell));
	MemStrCache cache[MEM_STR_CACHE_SIZE];
	const bool	use_cache = n > 2;
	const SiftStrCell *last = NULL;
	int64		last_code = 0;
	bool		last_has = false;
#ifdef SIFT_TESTING
	uint32		lookups = 0,
				hits = 0;
#endif

	if (use_cache)
		memset(cache, 0, sizeof(cache));
	if (at != NULL)
		sift_granule_point_strs(v, leaf, at, (uint16) n, cell);
	else
		sift_granule_strs(v, leaf, cell);
	sift_f2s_mem_hold(mem);
	for (uint32 i = 0; i < n; i++)
	{
		if (cell[i].isnull)
		{
			none[i] = true;
			continue;
		}
		if (last != NULL && last->len == cell[i].len && memcmp(last->p, cell[i].p, cell[i].len) == 0)
		{
#ifdef SIFT_TESTING
			hits++;
#endif
		}
		else if (use_cache)
		{
			const uint64 h = sift_member_hash_bytes(cell[i].p, cell[i].len);
			MemStrCache *slot = &cache[h & MEM_STR_CACHE_MASK];

			if (slot->p != NULL && slot->hash == h && slot->len == cell[i].len &&
				memcmp(slot->p, cell[i].p, cell[i].len) == 0)
			{
				last_code = slot->code;
				last_has = slot->has;
#ifdef SIFT_TESTING
				hits++;
#endif
			}
			else
			{
				last_has = sift_f2s_mem_code(mem, cell[i].p, cell[i].len, &last_code);
				*slot = (MemStrCache) {cell[i].p, cell[i].len, h, last_code, last_has};
#ifdef SIFT_TESTING
				lookups++;
#endif
			}
			last = &cell[i];
		}
		else
		{
			last_has = sift_f2s_mem_code(mem, cell[i].p, cell[i].len, &last_code);
			last = &cell[i];
#ifdef SIFT_TESTING
			lookups++;
#endif
		}
		code[i] = last_code;
		none[i] = !last_has;
	}
#ifdef SIFT_TESTING
	if (client_min_messages <= DEBUG2)
		elog(DEBUG2, "scope mem str cache: n=%u lookups=%u hits=%u", n, lookups, hits);
#endif
	sift_f2s_mem_release(mem);
	pfree(cell);
	*nulls = (const uint8 *) none;
	return code;
}

static bool
named_by(const int64 *words, uint32 nwords, const char *s, uint32 len)
{
	const int64 word = (int64) sift_member_hash_bytes(s, len);

	return bsearch(&word, words, nwords, sizeof(int64), sift_cmp_i64) != NULL;
}

static void
members_add(int64 **m, uint32 *n, uint32 *cap, int64 code)
{
	if (*n == *cap)
		*m = repalloc(*m, (*cap *= 2) * sizeof(int64));
	(*m)[(*n)++] = code;
}

static uint32
sort_unique_i64(int64 *m, uint32 n)
{
	uint32		u = 0;

	if (n <= 1)
		return n;
	qsort(m, n, sizeof(int64), sift_cmp_i64);
	for (uint32 i = 0; i < n; i++)
		if (u == 0 || m[u - 1] != m[i])
			m[u++] = m[i];
	return u;
}

bool
sift_f2s_mem_translate_stored(const SiftF2ScopeCfg *sc, const int64 *words, uint32 nwords, int64 **changed, uint32 *nchanged, uint32 limit, bool *all_stored)
{
	SiftF2Mem  *mem = sc->mem;
	uint32		n = 0,
				cap = 64;
	int64	   *m;
	bool		matched = true;

	if (mem == NULL || nwords == 0)
	{
		*all_stored = true;
		return true;
	}
	m = palloc(cap * sizeof(int64));
	sift_f2s_mem_hold(mem);
	if (!sift_keystore_word_codes(mem->store, words, nwords, &m, &n, &cap, &matched, limit))
	{
		sift_f2s_mem_release(mem);
		pfree(m);
		return false;
	}
	sift_f2s_mem_release(mem);
	n = sort_unique_i64(m, n);
#ifdef SIFT_TESTING
	if (sift_test_member_hash_bits > 0)
		matched = false;
#endif
	*changed = m;
	*nchanged = n;
	*all_stored = matched;
	return true;
}

bool
sift_f2s_mem_translate_transient(const SiftF2ScopeCfg *sc, const int64 *words, uint32 nwords, int64 **changed, uint32 *nchanged, uint32 limit)
{
	SiftF2Mem  *mem = sc->mem;
	uint32		nt,
				n = *nchanged,
				cap,
				len;
	int64	   *m = *changed;

	if (mem == NULL || nwords == 0)
		return true;
	nt = sift_keymap_transient_n(mem->map);
	if (nt == 0)
		return true;
	cap = Max(n, 64);
	m = m == NULL ? palloc(cap * sizeof(int64)) : repalloc(m, cap * sizeof(int64));
	for (uint32 t = 0; t < nt; t++)
	{
		const char *s = sift_keymap_bytes(mem->map, -1 - (int64) t, &len);

		if (named_by(words, nwords, s, len))
		{
			if (n >= limit)
			{
				pfree(m);
				return false;
			}
			members_add(&m, &n, &cap, -1 - (int64) t);
		}
	}
	n = sort_unique_i64(m, n);
	*changed = m;
	*nchanged = n;
	return true;
}

bool
sift_f2s_mem_translate(const SiftF2ScopeCfg *sc, int64 **changed, uint32 *nchanged, uint32 limit)
{
	const int64 *words = *changed;
	const uint32 nwords = *nchanged;
	int64	   *m = NULL;
	uint32		n = 0;
	bool		all_stored;

	if (sc->mem == NULL || nwords == 0)
		return true;
	if (!sift_f2s_mem_translate_stored(sc, words, nwords, &m, &n, limit, &all_stored) ||
		!sift_f2s_mem_translate_transient(sc, words, nwords, &m, &n, limit))
		return false;
	*changed = m;
	*nchanged = n;
	return true;
}

bool
sift_f2s_mem_slab(const SiftF2ScopeCfg *sc, const SiftRowBuf *rb, int r, int64 *member)
{
	if (rb->isnull[sc->member_leaf][r])
		return false;
	if (sc->mem == NULL)
	{
		*member = rb->i[sc->member_leaf][r];
		return true;
	}
	return sift_f2s_mem_code(sc->mem, rb->s[sc->member_leaf][r], rb->slen[sc->member_leaf][r], member);
}

bool
sift_f2_scope_owns_cell(SiftF2Scope *sc, const SiftF2ScopeCell *member, int64 key)
{
	const SiftF2ScopeParts *p = sc->entity.arg;
	int64		code = member->i;
	bool		known = !member->isnull;

	if (known && p->sc->mem != NULL)
	{
		sift_f2s_mem_hold(p->sc->mem);
		known = sift_f2s_mem_code(p->sc->mem, member->s, member->len, &code);
		sift_f2s_mem_release(p->sc->mem);
	}
	return known && sc->entity.owns(sc->entity.arg, code, key);
}

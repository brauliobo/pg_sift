/*
 * bm25/analyze/ts.c - a PostgreSQL text search configuration as the stemmer of the analyzer (reloption stemmer = 'german').
 *
 * Our tokenizer and folding find the words; the dictionaries the configuration maps to word tokens (asciiword, word, numword of the
 * default parser) decide what is indexed, once per word as to_tsvector does (no stemming to a fixpoint): the first dictionary that knows the word answers; an empty answer is a stop word
 * (the token is dropped); a filtering dictionary (unaccent) hands its output to the next one; a word no dictionary knows is dropped, as
 * to_tsvector drops it. A dictionary that answers several lexemes (ispell variants, synonyms) contributes the first.
 */
#include "postgres.h"

#include "fmgr.h"
#include "lib/ilist.h"
#include "tsearch/ts_cache.h"
#include "tsearch/ts_public.h"
#include "nodes/miscnodes.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "utils/syscache.h"

#include "core/cachebudget.h"
#include "bm25/analyze/analyze.h"
#include "bm25/analyze/memo.h"

/* Token types of the default parser (wparser_def.c) */
#define TS_ASCIIWORD	1
#define TS_WORD			2
#define TS_NUMWORD		3

typedef struct MemoSlot
{
	dlist_node	lru;
	Oid			cfg;
	uint64		gen;			/* of the catalog changes the answers are from */
	uint64		tick;			/* of the last use */
	StemMemo	memo;
} MemoSlot;

struct SiftTsStem
{
	Oid			cfg;
	MemoSlot   *slot;
	uint64		epoch;
};

static dlist_head memo_slots = DLIST_STATIC_INIT(memo_slots);
static MemoryContext memo_cx;
static uint64 memo_gen = 1;
static uint64 memo_epoch = 1;

static MemoSlot *
slot_victim(void)
{
	return dlist_is_empty(&memo_slots) ? NULL : dlist_tail_element(MemoSlot, lru, &memo_slots);
}

static uint64
slots_oldest(void)
{
	MemoSlot   *s = slot_victim();

	return s ? s->tick : UINT64_MAX;
}

static bool
slots_evict_one(void)
{
	MemoSlot   *s = slot_victim();

	if (s == NULL)
		return false;
	dlist_delete(&s->lru);
	sift_cache_delete_context(GetMemoryChunkContext(s));
	memo_epoch++;
	return true;
}

static void
slots_evict_all(void)
{
	while (slots_evict_one())
		;
}

static const SiftCacheKind slots_kind = {"bm25_analyze_ts", slots_oldest, slots_evict_one, slots_evict_all};

static void
memo_invalidate(Datum arg, int cacheid, uint32 hashvalue)
{
	memo_gen++;
	memo_epoch++;
}

static void
memo_init(void)
{
	if (memo_cx != NULL)
		return;
	memo_cx = sift_cache_create_context("sift cache stem memos");
	sift_cache_register(&slots_kind);
	CacheRegisterSyscacheCallback(TSCONFIGOID, memo_invalidate, (Datum) 0);
	CacheRegisterSyscacheCallback(TSCONFIGMAP, memo_invalidate, (Datum) 0);
	CacheRegisterSyscacheCallback(TSDICTOID, memo_invalidate, (Datum) 0);
	CacheRegisterSyscacheCallback(TSPARSEROID, memo_invalidate, (Datum) 0);
	CacheRegisterSyscacheCallback(NAMESPACEOID, memo_invalidate, (Datum) 0);
}

static MemoSlot *
slot_memo(Oid cfg)
{
	MemoSlot   *s = NULL;
	dlist_iter	it;

	memo_init();
	dlist_foreach(it, &memo_slots)
	{
		MemoSlot   *m = dlist_container(MemoSlot, lru, it.cur);

		if (m->cfg == cfg)
		{
			s = m;
			break;
		}
	}
	if (s == NULL)
	{
		MemoryContext cx;

		if (!sift_cache_room(96 * 1024))
			return NULL;
		cx = AllocSetContextCreate(memo_cx, "sift cache stem memo", 8 * 1024, 8 * 1024, 64 * 1024);
		s = MemoryContextAllocZero(cx, sizeof(*s));
		s->cfg = cfg;
		s->memo.mcxt = AllocSetContextCreate(cx, "sift cached stems", ALLOCSET_SMALL_SIZES);
		dlist_push_head(&memo_slots, &s->lru);
	}
	if (s->gen != memo_gen)
	{
		memo_clear(&s->memo);
		s->gen = memo_gen;
	}
	dlist_move_head(&memo_slots, &s->lru);
	s->tick = sift_cache_tick();
	return s;
}

/*
 * A name without a schema is a pg_catalog configuration: CREATE INDEX runs with a restricted search_path and queries with the session's,
 * so no other schema may decide what the name means.
 */
static Oid
ts_config_oid(const char *name)
{
	static char cached[SIFT_TSCONFIG_BYTES];
	static Oid	cached_oid;
	static uint64 cached_gen;
	ErrorSaveContext escontext = {T_ErrorSaveContext};
	Datum		oid;
	const char *qualified;

	memo_init();
	/* a statement of one row names its configuration again: the lookup of the name costs more than its few words */
	if (cached_gen == memo_gen && strcmp(cached, name) == 0)
		return cached_oid;
	qualified = strchr(name, '.') == NULL && name[0] != '"' ? psprintf("pg_catalog.%s", name) : name;
	if (!DirectInputFunctionCallSafe(regconfigin, (char *) qualified, InvalidOid, -1, (Node *) &escontext, &oid))
	{
		ereport(ERROR,
				(errcode(ERRCODE_INVALID_PARAMETER_VALUE),
				 errmsg("unknown sift stemmer \"%s\"", name),
				 errhint("Valid stemmers are \"en\", \"none\" and the names of text search configurations (with their schema unless they are in pg_catalog).")));
	}
	cached_oid = DatumGetObjectId(oid);
	cached_gen = memo_gen;
	strlcpy(cached, name, sizeof(cached));
	return cached_oid;
}

SiftTsStem *
sift_ts_open(const char *config, MemoryContext mcxt)
{
	SiftTsStem *ts = MemoryContextAlloc(mcxt, sizeof(SiftTsStem));

	*ts = (SiftTsStem) {.cfg = ts_config_oid(config)};
	return ts;
}

void
sift_analyze_validate_stemmer(const char *name)
{
	if (sift_analyze_stemmer(name) == SIFT_STEM_TS)
	{
		TSConfigCacheEntry *c = lookup_ts_config_cache(ts_config_oid(name));

		if (c->lenmap <= TS_NUMWORD)
			ereport(ERROR,
					(errcode(ERRCODE_INVALID_PARAMETER_VALUE),
					 errmsg("text search configuration \"%s\" maps no word tokens", name)));
	}
}

#define LEX_OK		1
#define LEX_STOP	(-1)		/* a stop word */
#define LEX_UNKNOWN	0			/* no dictionary knows the word */

/*
 * The word through the dictionaries of its token type: LEX_OK with the lexeme in *out (palloc'd, *outlen bytes), or LEX_STOP, or LEX_UNKNOWN.
 */
static int
lexize(const TSConfigCacheEntry *c, int type, const char *w, int n, char **out, int *outlen)
{
	const ListDictionary *map = &c->map[type];
	char	   *cur = NULL;

	for (int d = 0; d < map->len; d++)
	{
		TSDictionaryCacheEntry *dict = lookup_ts_dictionary_cache(map->dictIds[d]);
		DictSubState state = {false, false, NULL};
		TSLexeme   *res = (TSLexeme *) DatumGetPointer(FunctionCall4(&dict->lexize,
																	 PointerGetDatum(dict->dictData),
																	 PointerGetDatum(w),
																	 Int32GetDatum(n),
																	 PointerGetDatum(&state)));
		char	   *lex;
		uint16		flags;

		if (res == NULL)
			continue;
		lex = res->lexeme ? pstrdup(res->lexeme) : NULL;
		flags = res->flags;
		for (TSLexeme *r = res; r->lexeme; r++)
			pfree(r->lexeme);
		pfree(res);
		if (cur)
			pfree(cur);
		cur = lex;
		if (!cur)
			return LEX_STOP;
		if (flags & TSL_FILTER)
		{
			w = cur;
			n = strlen(cur);
			continue;
		}
		*out = cur;
		*outlen = strlen(cur);
		return LEX_OK;
	}
	if (cur)
		pfree(cur);
	return LEX_UNKNOWN;
}

static int
ts_stem(SiftTsStem *ts, char *w, int n)
{
	TSConfigCacheEntry *c = lookup_ts_config_cache(ts->cfg);
	bool		digit = false,
				alpha = false,
				ascii = true;
	char	   *r = NULL;
	int			m = 0,
				type,
				res = LEX_UNKNOWN;

	for (int i = 0; i < n; i++)
	{
		unsigned char b = w[i];

		if (b >= '0' && b <= '9')
			digit = true;
		else
			alpha = true;
		ascii &= b < 0x80;
	}
	if (!alpha)
		return n;
	type = digit ? TS_NUMWORD : ascii ? TS_ASCIIWORD : TS_WORD;
	if (c->lenmap <= type || (res = lexize(c, type, w, n, &r, &m)) != LEX_OK)
		return c->lenmap <= type ? LEX_UNKNOWN : res;
	if (m > SIFT_MAX_TERM_BYTES)
		m = n;
	else
		memcpy(w, r, m);
	pfree(r);
	return m;
}

static int
ts_memo_fn(void *ts, char *w, int n)
{
	return ts_stem((SiftTsStem *) ts, w, n);
}

void
sift_ts_begin(SiftTsStem *ts)
{
	ts->slot = slot_memo(ts->cfg);
	ts->epoch = memo_epoch;
}

int
sift_ts_stem(SiftTsStem *ts, char *w, int n)
{
	MemoSlot   *s;
	uint32		cap,
				mask;
	int			result;

	if (ts->epoch != memo_epoch)
		sift_ts_begin(ts);
	s = ts->slot;
	if (s == NULL)
		return ts_stem(ts, w, n);
	cap = s->memo.cap;
	mask = s->memo.tabmask;
	result = memo_stem(&s->memo, ts_memo_fn, ts, w, n);
	if ((cap != s->memo.cap || mask != s->memo.tabmask) && !sift_cache_commit())
	{
		MemoryContext cx = s->memo.mcxt;

		MemoryContextReset(cx);
		s->memo = (StemMemo) {.mcxt = cx};
		ts->slot = NULL;
	}
	return result;
}

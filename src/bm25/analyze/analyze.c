/*
 * bm25/analyze/analyze.c - tokenizer, case and accent folding, stemming, term hashing.
 * Rules are documented in bm25/analyze/analyze.h. One scanner (scan_token) serves the
 * token stream, the streaming cursor and the document bag, so index and query
 * analysis cannot diverge (the scanner is bm25/analyze/scan.h, included where it stood).
 */
#include "core/hash.h"

#if defined(__x86_64__)
#include <immintrin.h>
#endif

#include "bm25/analyze/analyze.h"
#include "bm25/analyze/memo.h"
#include "bm25/analyze/tables.h"
#include "core/cpu.h"
#include "core/fmv.h"
#include "core/limits.h"
#include "core/neon.h"
#include "core/varint.h"
#include "core/cmp.h"

/* Code point classes (bm25/analyze/tables.h entries >> 13) */
enum
{
	C_SEP, C_WORD, C_IDEO, C_EMOJI, C_RI, C_IGN, C_MARK
};

#define REC_MASK		0x1FFF
#define TERM_CAP		SIFT_MAX_TERM_BYTES
#define DST_CAP			(TERM_CAP + 32)	/* token buffer: cap plus one 32-byte vector store */
#define KEEP_BYTES		(1024 * 1024)	/* buffers above this are freed on reset */
#define STEM_MEMO_AFTER	1024		/* stems before the memo pays for its setup */
#define STEM_MEMO_MAXW	64			/* longer words are stemmed without it */

typedef int (*StemFn) (char *w, int len);

static const StemFn stem_fns[SIFT_STEM_COUNT] = {
	[SIFT_STEM_EN] = sift_analyze_stem_en,
};

/* Distinct term of the document being bagged */
typedef struct BagTerm
{
	uint64		h;
	uint32		off;			/* into buf */
	uint32		tf;
	uint16		len;
} BagTerm;

typedef struct BagPosition
{
	Size		start;
	Size		bytes;
	Size		cursor;
	uint32		prev;
} BagPosition;

struct SiftAnalyzer
{
	SiftAnalyzerConfig cfg;
	MemoryContext mcxt;
	Size build_budget;
	bool		utf8;
	uint8		mode;			/* 0 none, 1 case, 2 accent, 3 both */
	StemFn		stem;
	SiftTsStem *ts;				/* stemmer SIFT_STEM_TS */
	bool		stems;			/* stem or ts */
	uint32		gap;			/* stop words dropped since the last token: each takes a position */
	uint32	   *tokpos;			/* token -> position, with stop words (ts only) */
	size_t		tokposcap;
	StemMemo	memo;			/* of the stems, after STEM_MEMO_AFTER of them */
	uint32		nstems;
	uint8		ascii[128];		/* folded byte, 0 = separator */

	char	   *buf;			/* folded token bytes */
	size_t		bufcap;
	SiftToken  *toks;
	size_t		tokcap;

	int32	   *slots;			/* open addressing over bag, -1 = empty */
	size_t		slotcap;
	uint32		nslots;			/* in use, a power of two */
	int			shift;			/* slot = hash32 >> shift */
	BagTerm    *bag;
	size_t		bagcap;
	SiftTermFreq *terms;
	size_t		termcap;
	SiftTermFreq *spare;		/* the terms of a doc and one more: sift_analyzer_spare_terms */
	size_t		sparecap;

	bool		positions;		/* the bag also carries the occurrences of the word terms */
	uint8	   *tokidx;			/* token -> bag index, encoded as varints */
	size_t		tokidxcap;
	BagPosition *posgroup;
	size_t		posgroupcap;
	uint8	   *pbuf;			/* encoded position records */
	size_t		pbufcap;

	char		scratch[DST_CAP];
};

/* Hashing */

#define K1	UINT64CONST(0x9E3779B185EBCA87)
#define K2	SIFT_XXP64_2
#define K3	SIFT_XXP64_5

static inline uint64
load_le(const char *p, int n)
{
	uint64		w = 0;

	memcpy(&w, p, n);
#ifdef WORDS_BIGENDIAN
	w = n == 8 ? pg_bswap64(w) : n == 4 ? pg_bswap32((uint32) w) : w;
#endif
	return w;
}

/* The zero-padded little-endian word of 1..7 bytes, without reading past p + n */
static inline uint64
load_tail(const char *p, int n)
{
	const uint8 *u = (const uint8 *) p;

	if (n >= 4)
		return load_le(p, 4) | load_le(p + n - 4, 4) << (8 * (n - 4));
	return u[0] | (uint64) u[n / 2] << (8 * (n / 2)) | (uint64) u[n - 1] << (8 * (n - 1));
}

static inline bool
same_bytes(const char *x, const char *y, int n)
{
	for (; n >= 8; x += 8, y += 8, n -= 8)
		if (load_le(x, 8) != load_le(y, 8))
			return false;
	return n == 0 || load_tail(x, n) == load_tail(y, n);
}

static inline uint64
mix(uint64 h, uint64 w)
{
	h += w * K2;
	return ((h << 31) | (h >> 33)) * K1;
}

static inline uint64
hash64(const char *term, int len)
{
	uint64		h = K3 ^ (uint64) len * K1;

	for (; len >= 8; term += 8, len -= 8)
		h = mix(h, load_le(term, 8));
	if (len > 0)
		h = mix(h, load_tail(term, len));
	return sift_fmix64(h);
}

uint64
sift_term_hash64(const char *term, int len)
{
	return hash64(term, len);
}

uint32
sift_term_hash(const char *term, int len)
{
	return (uint32) (hash64(term, len) >> 32);
}

/* Analyzer and buffers */

SiftAnalyzer *
sift_analyzer_create(const SiftAnalyzerConfig *cfg, MemoryContext mcxt)
{
	int			enc = GetDatabaseEncoding();
	SiftAnalyzer *a;

	if (enc != PG_UTF8 && enc != PG_SQL_ASCII)
		ereport(ERROR,
				(errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
				 errmsg("sift requires a UTF8 or SQL_ASCII database, not %s",
						GetDatabaseEncodingName()),
				 errhint("Create a database with ENCODING 'UTF8' and restore the data into it.")));
	a = MemoryContextAllocZero(mcxt, sizeof(SiftAnalyzer));
	a->cfg = *cfg;
	a->mcxt = mcxt;
	a->utf8 = enc == PG_UTF8;
	a->mode = (cfg->case_fold ? 1 : 0) | (cfg->accent_fold ? 2 : 0);
	Assert(cfg->stemmer < SIFT_STEM_COUNT);
	a->stem = stem_fns[cfg->stemmer];
	if (cfg->stemmer == SIFT_STEM_TS)
		a->ts = sift_ts_open(cfg->tsconfig, mcxt);
	a->stems = a->stem || a->ts;
	for (int c = 0; c < 128; c++)
		if ((c >= '0' && c <= '9') || (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z'))
			a->ascii[c] = cfg->case_fold ? pg_ascii_tolower(c) : c;
	return a;
}

int
sift_analyzer_prefix_len(const SiftAnalyzer *a)
{
	return a->cfg.prefix_len;
}

int
sift_analyzer_nfields(const SiftAnalyzer *a)
{
	return a->cfg.nfields;
}

void
sift_field_dl(const SiftTermFreq *terms, int nterms, int nfields, uint16 *dl)
{
	memset(dl, 0, nfields * sizeof(uint16));
	for (int i = 0; i < nterms; i++)
	{
		const SiftTermFreq *t = &terms[i];

		if (SIFT_FIELD_TERM(t->term[0], nfields) && t->len > 1 && t->term[1] != SIFT_PREFIX_SEP)
		{
			uint16	   *f = &dl[(unsigned char) t->term[0] - SIFT_FIELD_BASE];

			*f = Min(*f + t->tf, (uint32) sift_limit(doc_length, SIFT_MAX_DL));
		}
	}
}

const char *
sift_analyzer_field_names(const SiftAnalyzer *a)
{
	return a->cfg.field_names;
}

int
sift_analyzer_field(const SiftAnalyzer *a, const char *name, int len)
{
	const char *s = *a->cfg.field_names ? a->cfg.field_names : NULL,
			   *field;
	int			flen;

	for (int k = 1; sift_fields_next(&s, &field, &flen); k++)
		if (flen == len && pg_strncasecmp(field, name, len) == 0)
			return k;
	return 0;
}

void
sift_analyzer_set_build_budget(SiftAnalyzer *a, Size budget)
{
	a->build_budget = budget;
}

void
sift_analyzer_reset(SiftAnalyzer *a)
{
#define DROP_BIG(p, cap, sz) \
	if ((cap) * (sz) > KEEP_BYTES) { pfree(p); (p) = NULL; (cap) = 0; }
	DROP_BIG(a->buf, a->bufcap, 1);
	DROP_BIG(a->toks, a->tokcap, sizeof(SiftToken));
	DROP_BIG(a->bag, a->bagcap, sizeof(BagTerm));
	DROP_BIG(a->terms, a->termcap, sizeof(SiftTermFreq));
	DROP_BIG(a->spare, a->sparecap, sizeof(SiftTermFreq));
	DROP_BIG(a->slots, a->slotcap, sizeof(int32));
	DROP_BIG(a->tokidx, a->tokidxcap, 1);
	DROP_BIG(a->tokpos, a->tokposcap, sizeof(uint32));
	DROP_BIG(a->posgroup, a->posgroupcap, sizeof(BagPosition));
	DROP_BIG(a->pbuf, a->pbufcap, 1);
#undef DROP_BIG
}

#include "bm25/analyze/scan.h"

/* Document bag */

static inline int
term_cmp(const SiftTermFreq *x, const SiftTermFreq *y)
{
	int			c;

	if (x->hash != y->hash)
		return SIFT_CMP3(x->hash, y->hash);
	c = memcmp(x->term, y->term, Min(x->len, y->len));
	return c ? c : (int) x->len - (int) y->len;
}

static int
qsort_term_cmp(const void *a, const void *b)
{
	return term_cmp((const SiftTermFreq *) a, (const SiftTermFreq *) b);
}

/* Empties slots[0..nslots) and reinserts the first nterms terms */
static bool
bag_table(SiftAnalyzer *a, uint32 nslots, int nterms)
{
	REQUIRE_ROOM(a, slots, slotcap, nslots, false);
	memset(a->slots, 0xFF, nslots * sizeof(int32));
	a->nslots = nslots;
	a->shift = 32 - pg_leftmost_one_pos32(nslots);
	for (int t = 0; t < nterms; t++)
	{
		uint32		s = (uint32) (a->bag[t].h >> 32) >> a->shift;

		while (a->slots[s] >= 0)
			s = (s + 1) & (nslots - 1);
		a->slots[s] = t;
	}
	return true;
}

/*
 * Counts tf occurrences of the n-byte term at a->buf + *used and returns its
 * bag index; a new term keeps its bytes (*used moves past them).
 */
static inline int
bag_add(SiftAnalyzer *a, size_t *used, int *nterms, int n, int tf, int max_terms)
{
	const char *dst = a->buf + *used;
	uint64		h = hash64(dst, n);
	uint32		slot,
				mask = a->nslots - 1;
	int32		t;

	for (slot = (uint32) (h >> 32) >> a->shift; (t = a->slots[slot]) >= 0; slot = (slot + 1) & mask)
		if (a->bag[t].h == h && a->bag[t].len == n && same_bytes(a->buf + a->bag[t].off, dst, n))
		{
			a->bag[t].tf += tf;
			return t;
		}
	if (*nterms >= max_terms)
		ereport(ERROR,
				(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
				 errmsg("sift: document has more than %d distinct terms", max_terms),
				 errhint("Index smaller documents.")));
	if (*used > PG_UINT32_MAX - (size_t) n)
		ereport(ERROR,
				(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
				 errmsg("sift: distinct term bytes of document exceed 4 GB"),
				 errhint("Index smaller documents.")));
	REQUIRE_ROOM(a, bag, bagcap, *nterms + 1, -1);
	a->bag[*nterms] = (BagTerm) {.h = h, .off = (uint32) *used, .tf = tf, .len = n};
	a->slots[slot] = *nterms;
	*used += n;
	if ((uint32) ++*nterms * 2 > a->nslots && !bag_table(a, a->nslots * 2, *nterms))
		return -1;
	return *nterms - 1;
}

static int
prefix_end(const SiftAnalyzer *a, const char *word, int len, int prev)
{
	int end = prev + 1;

	while (a->utf8 && end < len && ((uint8) word[end] & 0xC0) == 0x80)
		end++;
	return end;
}

/*
 * Counts the prefix terms "SEP prefix" (or "field SEP prefix") of the words
 * and field words bag[0..nwords) (their lengths 1..prefix_len in characters,
 * or the whole word if shorter), each once per occurrence of the word.
 */
/* STOR[STOR-BM25-11]: prefix_index 1..prefix_len synthetic expansion (3x-5x postings; cost-based LIST/PACKED helps) */
static bool
bag_add_prefixes(SiftAnalyzer *a, size_t *used, int *nterms, int nwords, int max_terms)
{
	for (int t = 0; t < nwords; t++)
	{
		const char *b = a->buf + a->bag[t].off;
		int			tf = a->bag[t].tf,
					skip = 0,
					wlen,
					prev = 0;
		char		field = 0;

		if (SIFT_FIELD_TERM(b[0], a->cfg.nfields))
			field = b[0], skip = 1;
		else if (SIFT_SYNTHETIC_TERM(b))
			continue;
		wlen = a->bag[t].len - skip;
		for (int l = 1; l <= a->cfg.prefix_len && prev < wlen; l++)
		{
			const char *w = a->buf + a->bag[t].off + skip;
			int			n = prefix_end(a, w, wlen, prev);
			char	   *dst;

			REQUIRE_ROOM(a, buf, bufcap, *used + 2 + n + DST_CAP, false);
			dst = a->buf + *used;
			if (field)
				*dst++ = field;
			*dst++ = SIFT_PREFIX_SEP;
			memcpy(dst, a->buf + a->bag[t].off + skip, n);
			if (bag_add(a, used, nterms, (dst - (a->buf + *used)) + n, tf, max_terms) < 0)
				return false;
			prev = n;
		}
	}
	return true;
}

int
sift_term_encode_field(char *dst, int field, const char *word, int n)
{
	const int	max_term = (int) sift_limit(term_bytes, SIFT_MAX_TERM_BYTES);

	dst[0] = SIFT_FIELD_BYTE(field);
	if (1 + n <= max_term)
	{
		memcpy(dst + 1, word, n);
		return 1 + n;
	}
	return 1 + term_hashed((const uint8 *) word, n, Max(1, max_term - SIFT_TERM_TAIL - 1), GetDatabaseEncoding() == PG_UTF8, dst + 1);
}

/* Counts the field term of the word the bag holds at index t; its bag index */
static int
bag_add_field_word(SiftAnalyzer *a, size_t *used, int *nterms, int t, int field, int max_terms)
{
	REQUIRE_ROOM(a, buf, bufcap, *used + SIFT_MAX_TERM_BYTES + DST_CAP, -1);
	return bag_add(a, used, nterms, sift_term_encode_field(a->buf + *used, field, a->buf + a->bag[t].off, a->bag[t].len), 1, max_terms);
}

void
sift_analyzer_set_positions(SiftAnalyzer *a, bool on)
{
	a->positions = on;
}

/* Records that the bag term idx occurs at position pos */
static inline bool
occ_add(SiftAnalyzer *a, size_t *nocc, size_t *used, int idx, uint32 pos, bool explicit)
{
	REQUIRE_ROOM(a, tokidx, tokidxcap, *used + sift_varint_len(idx), false);
	if (explicit)
	{
		REQUIRE_ROOM(a, tokpos, tokposcap, *nocc + 1, false);
		a->tokpos[*nocc] = pos;
	}
	*used = sift_put_varint(a->tokidx + *used, idx) - a->tokidx;
	++*nocc;
	return true;
}

/* Positions are packed directly into one contiguous record per term. */
static bool
group_positions(SiftAnalyzer *a, size_t nocc, size_t bytes, int nbag, bool explicit)
{
	Size total = 0;
	const uint8 *end = a->tokidx + bytes;
	const uint8 *event = a->tokidx;

	REQUIRE_ROOM(a, posgroup, posgroupcap, nbag, false);
	memset(a->posgroup, 0, (Size) nbag * sizeof(BagPosition));
	for (size_t t = 0; t < nocc; t++)
	{
		uint64		idx;

		event = sift_get_varint_n(event, end, &idx);
		BagPosition *g = &a->posgroup[idx];
		uint32		pos = explicit ? a->tokpos[t] : t;
		uint32		tf = a->bag[idx].tf;

		if (g->bytes == 0)
			g->bytes = sift_varint_len((uint64) pos << 1 | (tf > 1)) + (tf > 1 ? sift_varint_len(tf - 2) : 0);
		else
			g->bytes += sift_varint_len(pos - g->prev - 1);
		g->prev = pos;
	}
	for (int b = 0; b < nbag; b++)
	{
		a->posgroup[b].start = a->posgroup[b].cursor = total;
		total += a->posgroup[b].bytes;
	}
	REQUIRE_ROOM(a, pbuf, pbufcap, total, false);
	event = a->tokidx;
	for (size_t t = 0; t < nocc; t++)
	{
		uint64		idx;

		event = sift_get_varint_n(event, end, &idx);
		BagPosition *g = &a->posgroup[idx];
		uint32		pos = explicit ? a->tokpos[t] : t;
		uint8	   *p = a->pbuf + g->cursor;

		if (g->cursor == g->start)
		{
			uint32 tf = a->bag[idx].tf;

			p = sift_put_varint(p, (uint64) pos << 1 | (tf > 1));
			if (tf > 1)
				p = sift_put_varint(p, tf - 2);
		}
		else
			p = sift_put_varint(p, pos - g->prev - 1);
		g->cursor = p - a->pbuf;
		g->prev = pos;
	}
	return true;
}

/*
 * Terms live in a linear-probing table indexed by the top bits of their
 * 32-bit hash, so walking it yields them almost sorted; an insertion pass
 * fixes probe displacement, wrap-around and equal hashes.
 */
static pg_attribute_always_inline int
analyze_doc(SiftAnalyzer *a, const char *text, int len, SiftTermFreq **out, uint32 *dl, const bool ts)
{
	const uint8 *s = (const uint8 *) text;
	size_t		used = 0;
	uint64		ntok = 0,
				gaps = 0;
	size_t		nocc = 0,
				occ_bytes = 0;
	int			nterms = 0,
				nbag = 0,
				off = 0,
				start,
				n,
				k = 0,
				cur,
				section = 0;
	const uint8 *sep = a->cfg.nfields ? memchr(s, SIFT_FIELD_SEP, len) : NULL;
	const int	max_terms = (int) sift_limit(doc_terms, SIFT_MAX_DOC_TERMS);

	a->gap = 0;
	if (!bag_table(a, 64, 0))
		return -1;
	for (;;)
	{
		uint32		pos;

		CHECK_FOR_INTERRUPTS();
		REQUIRE_ROOM(a, buf, bufcap, used + DST_CAP, -1);
		if ((n = scan_token(a, s, NULL, len, &off, &start, a->buf + used)) < 0)
			break;
		if (sep && sep < s + start)
		{
			a->gap += SIFT_FIELD_GAP;
			for (; sep && sep < s + start && section < a->cfg.nfields; section++)
				sep = memchr(sep + 1, SIFT_FIELD_SEP, s + len - (sep + 1));
			if (section >= a->cfg.nfields)
				sep = NULL;
		}
		cur = bag_add(a, &used, &nterms, n, 1, max_terms);
		pos = ts ? ntok + (gaps += a->gap) : ntok;
		a->gap = 0;
		if (cur < 0 || (a->positions && !occ_add(a, &nocc, &occ_bytes, cur, pos, ts)))
			return -1;
		ntok++;
		if (section < a->cfg.nfields)
		{
			cur = bag_add_field_word(a, &used, &nterms, cur, section + 1, max_terms);
			if (cur < 0 || (a->positions && !occ_add(a, &nocc, &occ_bytes, cur, pos, ts)))
				return -1;
		}
	}
	if (a->positions && nocc > 0 && !group_positions(a, nocc, occ_bytes, nbag = nterms, ts))
		return -1;
	if (a->cfg.prefix_len && !bag_add_prefixes(a, &used, &nterms, nterms, max_terms))
		return -1;

	/* compact the occupied slots in place, without branches */
	for (uint32 slot = 0; slot < a->nslots; slot++)
	{
		a->slots[k] = a->slots[slot];
		k += a->slots[slot] >= 0;
	}
	REQUIRE_ROOM(a, terms, termcap, nterms, -1);
	for (k = 0; k < nterms; k++)
	{
		BagTerm    *b = &a->bag[a->slots[k]];
		int			t = a->slots[k];
		bool		word = t < nbag && a->posgroup[t].bytes > 0;

		a->terms[k] = (SiftTermFreq)
		{
			.term = a->buf + b->off, .len = b->len, .tf = Min(b->tf, (uint32) sift_limit(term_tf, SIFT_MAX_TF)),
				.hash = (uint32) (b->h >> 32)
		};
		if (word)
		{
			a->terms[k].pos = a->pbuf + a->posgroup[t].start;
			a->terms[k].poslen = a->posgroup[t].bytes;
		}
	}
	if (nterms > 1)
		qsort(a->terms, nterms, sizeof(SiftTermFreq), qsort_term_cmp);
	*dl = (uint32) Min(ntok, (uint64) sift_limit(doc_length, SIFT_MAX_DL));
	*out = a->terms;
	return nterms;
}

/* room for n terms that the analyzer keeps for its caller: valid until the next call with a larger n */
SiftTermFreq *
sift_analyzer_spare_terms(SiftAnalyzer *a, size_t n)
{
	REQUIRE_ROOM(a, spare, sparecap, n, NULL);
	return a->spare;
}

/*
 * Expands synthetic prefix terms from already-analyzed base terms (preserving
 * positions on the input terms and regenerating any legacy prefix terms).
 */
int
sift_analyzer_expand_prefixes(SiftAnalyzer *a, const SiftTermFreq *in, int nterms, SiftTermFreq **out)
{
	const int	max_terms = (int) sift_limit(doc_terms, SIFT_MAX_DOC_TERMS);
	size_t		used = 0;
	int			npfx = 0,
				nbase = 0,
				total;
	uint32		k = 0;

	if (a->cfg.prefix_len == 0 || nterms == 0)
	{
		*out = (SiftTermFreq *) in;
		return nterms;
	}
	if (!bag_table(a, 64, 0))
		return -1;
	for (int i = 0; i < nterms; i++)
	{
		const char *b = in[i].term;
		int			len = in[i].len;
		int			skip = 0,
					wlen,
					prev = 0;
		char		field = 0;

		if (len == 0)
			continue;
		if (SIFT_FIELD_TERM(b[0], a->cfg.nfields))
		{
			if (len > 1 && b[1] == SIFT_PREFIX_SEP)
				continue;
			field = b[0];
			skip = 1;
		}
		else if (b[0] == SIFT_PREFIX_SEP)
			continue;
		else if (SIFT_SYNTHETIC_TERM(b))
		{
			nbase++;
			continue;
		}
		nbase++;
		wlen = len - skip;
		for (int l = 1; l <= a->cfg.prefix_len && prev < wlen; l++)
		{
			const char *w = b + skip;
			int			n = prefix_end(a, w, wlen, prev);
			char	   *dst;

			REQUIRE_ROOM(a, buf, bufcap, used + 2 + n + DST_CAP, -1);
			dst = a->buf + used;
			if (field)
				*dst++ = field;
			*dst++ = SIFT_PREFIX_SEP;
			memcpy(dst, w, n);
			if (bag_add(a, &used, &npfx, (dst - (a->buf + used)) + n, in[i].tf, max_terms) < 0)
				return -1;
			prev = n;
		}
	}
	total = nbase + npfx;
	if (total > max_terms)
		ereport(ERROR,
				(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
				 errmsg("sift: document has more than %d distinct terms", max_terms),
				 errhint("Index smaller documents.")));
	REQUIRE_ROOM(a, terms, termcap, total, -1);
	for (int i = 0; i < nterms; i++)
	{
		const char *b = in[i].term;
		int			len = in[i].len;

		if (len == 0)
			continue;
		if (b[0] == SIFT_PREFIX_SEP || (SIFT_FIELD_TERM(b[0], a->cfg.nfields) && len > 1 && b[1] == SIFT_PREFIX_SEP))
			continue;
		a->terms[k++] = in[i];
	}
	for (int t = 0; t < npfx; t++)
	{
		BagTerm    *b = &a->bag[t];

		a->terms[k++] = (SiftTermFreq)
		{
			.term = a->buf + b->off, .len = b->len,
			.tf = Min(b->tf, (uint32) sift_limit(term_tf, SIFT_MAX_TF)),
			.hash = (uint32) (b->h >> 32)
		};
	}
	*out = a->terms;
	return (int) k;
}

/* ts: the analyzer's stop words keep a position, so each token has its own; the loop is compiled for both so the others pay nothing */
int
sift_analyze_doc(SiftAnalyzer *a, const char *text, int len, SiftTermFreq **out, uint32 *dl)
{
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
	if (a->ts)
		sift_ts_begin(a->ts);
#endif
	return a->ts || a->cfg.nfields ? analyze_doc(a, text, len, out, dl, true) : analyze_doc(a, text, len, out, dl, false);
}

static void
emit_word(const SiftAnalyzer *a, const char *word, int len, uint32 pos, SiftTermEmit emit, void *arg)
{
	char prefix[SIFT_MAX_TERM_BYTES + 2];
	int skip = SIFT_FIELD_TERM(word[0], a->cfg.nfields);
	int prev = 0;

	emit(arg, word, len, pos, a->positions);
	if (!skip && SIFT_SYNTHETIC_TERM(word))
		return;
	if (skip)
		prefix[0] = word[0];
	prefix[skip] = SIFT_PREFIX_SEP;
	for (int i = 0; i < a->cfg.prefix_len && prev < len - skip; i++)
	{
		int end = prefix_end(a, word + skip, len - skip, prev);

		memcpy(prefix + skip + 1 + prev, word + skip + prev, end - prev);
		emit(arg, prefix, skip + 1 + end, pos, false);
		prev = end;
	}
}

uint32
sift_analyze_source(SiftAnalyzer *a, int len, SiftTextRead read, void *arg, uint8 *buf, int cap,
					SiftTermEmit emit, void *out)
{
	ScanSource source = {.read = read, .arg = arg, .buf = buf, .cap = cap};
	uint32 ntok = 0, pos = 0;
	int off = 0, start, section = 0;

#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
	if (a->ts)
		sift_ts_begin(a->ts);
#endif
	for (;;)
	{
		int prev = off;
		int n;

		CHECK_FOR_INTERRUPTS();
		a->gap = 0;
		n = scan_token(a, NULL, &source, len, &off, &start, a->scratch);
		if (n < 0)
			break;
		int before = section;

		while (section < a->cfg.nfields && prev < start)
		{
			const uint8 *chunk = scan_at(NULL, &source, len, prev, 1);
			int take = Min(source.end, start) - prev;
			const uint8 *sep = memchr(chunk, SIFT_FIELD_SEP, take);

			section += sep != NULL;
			prev += sep ? sep - chunk + 1 : take;
		}
		pos += a->gap + (section > before ? SIFT_FIELD_GAP : 0);
		emit_word(a, a->scratch, n, pos, emit, out);
		if (section < a->cfg.nfields)
		{
			char field[SIFT_MAX_TERM_BYTES];
			int flen = sift_term_encode_field(field, section + 1, a->scratch, n);

			emit_word(a, field, flen, pos, emit, out);
		}
		pos++;
		ntok++;
	}
	return Min(ntok, (uint32) sift_limit(doc_length, SIFT_MAX_DL));
}

/* Literal folding */

/* Folds s[0..len) into dst (room for len * SIFT_FOLD_MAX_EXPAND bytes); returns the length */
static int
fold_chars(const SiftAnalyzer *a, const uint8 *s, int len, char *dst)
{
	int n = 0;

	for (int i = 0; i < len;)
	{
		int count;

		i += fold_char(a, s + i, len - i, dst + n, &count);
		n += count;
	}
	return n;
}

int
sift_analyze_fold(SiftAnalyzer *a, const char *str, int len, char **out)
{
	int			n;

	fold_len_check(len);
	(void) ENSURE(a, buf, bufcap, (size_t) len * SIFT_FOLD_MAX_EXPAND + 1);
	n = fold_chars(a, (const uint8 *) str, len, a->buf);
	a->buf[n] = '\0';
	*out = a->buf;
	return n;
}

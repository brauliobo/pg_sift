/*
 * bm25/analyze/scan.h - the scanner of bm25/analyze/analyze.c: allocation of its buffers, stemming with its memo, UTF-8 and case/accent folding, scan_token and the token stream.
 * Included once, by analyze.c, where the text stood: the functions are static so that the token stream, the streaming cursor and the document bag share one scanner,
 * and it needs the analyzer struct and the hash of analyze.c.
 */
#ifndef SIFT_BM25_ANALYZE_SCAN_H
#define SIFT_BM25_ANALYZE_SCAN_H

#include "core/limits.h"

/* Grows *p to hold at least need elements of size sz (contents preserved) */
static void
grow(SiftAnalyzer *a, void **p, size_t *cap, size_t need, size_t sz)
{
	size_t		n = Max(*cap * 2, Max(need, 64));

	*p = *p ? repalloc_huge(*p, n * sz)
		: MemoryContextAllocExtended(a->mcxt, n * sz, MCXT_ALLOC_HUGE);
	*cap = n;
}

#define ENSURE(a, field, capfield, need) \
	do { if ((need) > (a)->capfield) \
		grow(a, (void **) &(a)->field, &(a)->capfield, need, sizeof(*(a)->field)); } while (0)

/* Scanner */

/*
 * Stems until the word no longer changes, so an emitted term analyzes to
 * itself (Porter2 alone is not idempotent: agreed -> agre -> agr). This ends:
 * stemmers never lengthen a word, and the only same-length rewrites turn a
 * final y into i or i into e.
 */
static int
stem_fixpoint(StemFn fn, char *w, int n)
{
	char		prev[DST_CAP];

	for (;;)
	{
		int			m;

		memcpy(prev, w, n);
		if ((m = fn(w, n)) == n && memcmp(prev, w, n) == 0)
			return n;
		n = m;
	}
}

static int
stem_memo_fn(void *a, char *w, int n)
{
	return stem_fixpoint(((SiftAnalyzer *) a)->stem, w, n);
}

static inline int
stem(SiftAnalyzer *a, char *w, int n)
{
	if (a->ts)					/* has a memo of its own; a stop word (-1) is dropped but keeps its position */
	{
		int			m = sift_ts_stem(a->ts, w, n);

		a->gap += m < 0;
		return Max(m, 0);
	}
	if (a->memo.tab == NULL && ++a->nstems < STEM_MEMO_AFTER)
		return stem_fixpoint(a->stem, w, n);
	if (n > STEM_MEMO_MAXW)
		return stem_fixpoint(a->stem, w, n);
	a->memo.mcxt = a->mcxt;
	return memo_stem(&a->memo, stem_memo_fn, a, w, n);
}

static inline uint16
cp_info(uint32 cp)
{
	return sift_cp_stage2[(sift_cp_stage1[cp >> SIFT_CP_SHIFT] << SIFT_CP_SHIFT) |
						  (cp & ((1 << SIFT_CP_SHIFT) - 1))];
}

/* Decodes one UTF-8 character under PostgreSQL's rules; returns 0 if invalid */
static inline int
utf8_decode(const uint8 *s, int avail, uint32 *cp)
{
	uint8		c = s[0];
	int			n;
	uint8		lo = 0x80,
				hi = 0xBF;

	if (c < 0xC2 || c > 0xF4)
		return 0;
	n = c < 0xE0 ? 2 : c < 0xF0 ? 3 : 4;
	if (avail < n)
		return 0;
	if (c == 0xE0)
		lo = 0xA0;
	else if (c == 0xED)
		hi = 0x9F;
	else if (c == 0xF0)
		lo = 0x90;
	else if (c == 0xF4)
		hi = 0x8F;
	if (s[1] < lo || s[1] > hi)
		return 0;
	*cp = c & (0x7F >> n);
	*cp = (*cp << 6) | (s[1] & 0x3F);
	for (int i = 2; i < n; i++)
	{
		if ((s[i] & 0xC0) != 0x80)
			return 0;
		*cp = (*cp << 6) | (s[i] & 0x3F);
	}
	return n;
}

/*
 * Appends the folding of one source character to dst[*n..cap); once a
 * character does not fit, cap shrinks to *n so the token is cut at a
 * character boundary.
 */
static inline void
append_fold(const SiftAnalyzer *a, uint16 info, const uint8 *src, int clen,
			char *dst, int *n, int *cap)
{
	const uint8 *f = src;
	int			flen = clen;
	uint16		rec = info & REC_MASK;

	if (rec && a->mode)
	{
		f = &sift_fold_pool[sift_fold_recs[rec * 3 + a->mode - 1]];
		flen = *f++;
	}
	if (flen > *cap - *n)
		*cap = *n;
	else
	{
		memcpy(dst + *n, f, flen);
		*n += flen;
	}
}

#if defined(__SSE2__)
typedef __m128i AsciiVec;

static inline AsciiVec
ascii_load(const uint8 *p)
{
	return _mm_loadu_si128((const __m128i *) p);
}

/* letter: 0xFF in the bytes that are ASCII letters; bit k of word: byte k is a letter or a digit, of high: its high bit is set */
static inline void
ascii_classify(AsciiVec v, AsciiVec *letter, uint32 *word, uint32 *high)
{
	__m128i		l = _mm_cmplt_epi8(_mm_add_epi8(_mm_or_si128(v, _mm_set1_epi8(0x20)), _mm_set1_epi8((char) (128 - 'a'))),
								   _mm_set1_epi8(-128 + 26));
	__m128i		digit = _mm_cmplt_epi8(_mm_add_epi8(v, _mm_set1_epi8((char) (128 - '0'))), _mm_set1_epi8(-128 + 10));

	*letter = l;
	*high = _mm_movemask_epi8(v);
	*word = _mm_movemask_epi8(_mm_or_si128(l, digit));
}

static inline void
ascii_store_fold(char *dst, AsciiVec v, AsciiVec letter, uint8 lower)
{
	_mm_storeu_si128((__m128i *) dst, _mm_or_si128(v, _mm_and_si128(letter, _mm_set1_epi8((char) lower))));
}
#elif defined(SIFT_HAVE_NEON)
typedef uint8x16_t AsciiVec;

static inline AsciiVec
ascii_load(const uint8 *p)
{
	return vld1q_u8(p);
}

static inline uint32
ascii_movemask(uint8x16_t m)
{
	uint8x16_t	t = vandq_u8(m, vld1q_u8(sift_neon_bit_weight));

	return vaddv_u8(vget_low_u8(t)) | (uint32) vaddv_u8(vget_high_u8(t)) << 8;
}

static inline void
ascii_classify(AsciiVec v, AsciiVec *letter, uint32 *word, uint32 *high)
{
	uint8x16_t	l = vcltq_u8(vsubq_u8(vorrq_u8(v, vdupq_n_u8(0x20)), vdupq_n_u8('a')), vdupq_n_u8(26));
	uint8x16_t	digit = vcltq_u8(vsubq_u8(v, vdupq_n_u8('0')), vdupq_n_u8(10));

	*letter = l;
	*high = ascii_movemask(vcgeq_u8(v, vdupq_n_u8(0x80)));
	*word = ascii_movemask(vorrq_u8(l, digit));
}

static inline void
ascii_store_fold(char *dst, AsciiVec v, AsciiVec letter, uint8 lower)
{
	vst1q_u8((uint8 *) dst, vorrq_u8(v, vandq_u8(letter, vdupq_n_u8(lower))));
}
#endif

#if defined(__SSE2__) || defined(SIFT_HAVE_NEON)
#define SIFT_ASCII_FAST 1

/*
 * The offset of the first block of 64 bytes of s[0..len) that holds a byte that may be part of a word (an ASCII letter or digit, or a byte
 * from 0x80), or of the end of the whole blocks: the clones that have wide vectors skip a long run of separators (indentation, rulers, padding)
 * at the width of the vector.
 */
SIFT_FMV_DEFINE(static, int, skip_separators, (const uint8 * SIFT_RESTRICT s, int len), (s, len),
{
	int			p = 0;

	for (; p + 64 <= len; p += 64)
	{
		const uint8 *block = s + p;
		uint8		any = 0;

		for (int j = 0; j < 64; j++)
			any |= (uint8) (((uint8) ((block[j] | 0x20) - 'a') < 26) | ((uint8) (block[j] - '0') < 10) | (block[j] >> 7));
		if (any)
			break;
	}
	return p;
})

/*
 * Fast path: skips ASCII separators 16 bytes at a time (64 where a run of them is long) and scans a token made
 * only of ASCII letters and digits (any byte >= 0x80 in SQL_ASCII) into dst,
 * returning its length. Returns -1 with *i at the first byte the scalar
 * scanner must handle.
 */
static inline int
scan_ascii(const SiftAnalyzer *a, const uint8 *s, int len, int *i, int *start, char *dst)
{
	const uint8 lower = a->cfg.case_fold ? 0x20 : 0;
	int			p = *i,
				st = -1;

	for (; p + 16 <= len; p += 16)
	{
		AsciiVec	v = ascii_load(s + p),
					letter;
		uint32		high,
					word,
					stop;

		ascii_classify(v, &letter, &word, &high);
		word |= a->utf8 ? 0 : high;
		if (!a->utf8)
			high = 0;
		if (st < 0)
		{
			if (!(word | high))
			{
				p += skip_separators(s + p + 16, len - p - 16);
				continue;
			}
			st = p + pg_rightmost_one_pos32(word | high);
			if (high & (1 << (st - p)))
				break;
			/* restart at the token so dst gets whole vectors from its start */
			p = st - 16;
			continue;
		}
		if (p - st < TERM_CAP)
			ascii_store_fold(dst + p - st, v, letter, lower);
		if ((stop = ~word & 0xFFFF))
		{
			int			e = p + pg_rightmost_one_pos32(stop);

			if (high & stop & -stop)
				break;
			*start = st;
			*i = e;
			return Min(e - st, TERM_CAP);
		}
	}
	*i = st >= 0 ? st : p;
	return -1;
}
#endif

static int	fold_chars(const SiftAnalyzer *a, const uint8 *s, int len, char *dst);

/* The longest text whose folding (SIFT_FOLD_MAX_EXPAND bytes a byte, and a terminator) has an int length */
#define FOLD_MAX_LEN	((PG_INT32_MAX - 1) / SIFT_FOLD_MAX_EXPAND)

/* Before the buffer of a folding is made: a longer text has a folding no int counts */
static inline void
fold_len_check(int len)
{
	const int	max_len = (int) sift_limit(fold_bytes, FOLD_MAX_LEN);

	if (len > max_len)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("sift: a text of %d bytes is longer than the %d bytes a word or a keyword can be folded from", len, max_len),
						errhint("Store the text in smaller values, or index it without case and accent folding.")));
}

/*
 * A keyword value, or a word of the text analyzer, over TERM_CAP bytes (folded) is a term of its first bytes, cut at a
 * character boundary, then U+FFFF and the 16 hex digits of the 64-bit FNV-1a hash of all of it: values that share their
 * start stay apart (an error would stop an INSERT or the end of a long CREATE INDEX, a cut would merge them), whatever
 * the path that builds the term, an index build, an insert or a query. Writes the term to dst; returns its length.
 */
static int
term_hashed(const uint8 *s, int len, int head, bool utf8, char *dst)
{
	static const char hex[] = "0123456789abcdef";
	uint64		h = UINT64CONST(0xcbf29ce484222325);
	int			cut = head;

	for (int i = 0; i < len; i++)
		h = (h ^ s[i]) * UINT64CONST(0x100000001b3);
	while (utf8 && cut > 0 && (s[cut] & 0xC0) == 0x80)
		cut--;
	memcpy(dst, s, cut);
	memcpy(dst + cut, "\xEF\xBF\xBF", 3);
	for (int i = 0; i < 16; i++)
		dst[cut + 3 + i] = hex[(h >> (60 - 4 * i)) & 15];
	return cut + SIFT_TERM_TAIL;
}

static int
keyword_long(const SiftAnalyzer *a, const uint8 *s, int len, char *dst)
{
	return term_hashed(s, len, SIFT_TERM_HEAD, a->utf8, dst);
}

/*
 * A word whose folded form is over TERM_CAP bytes was clipped by the scanners: it becomes the term keyword_long makes of
 * s[from..to), its source, so words that share their start stay apart. Returns the length of the term, 0 if the word fits.
 */
static int
long_word(SiftAnalyzer *a, const uint8 *s, int from, int to, char *dst)
{
	int			n;

	fold_len_check(to - from);
	ENSURE(a, kw, kwcap, (size_t) (to - from) * SIFT_FOLD_MAX_EXPAND + 1);
	n = fold_chars(a, s + from, to - from, a->kw);
	return n > TERM_CAP ? keyword_long(a, (const uint8 *) a->kw, n, dst) : 0;
}

/* Keyword analyzer: the whole text is one token, none if it is empty or folds to nothing */
static int
scan_keyword(SiftAnalyzer *a, const uint8 *s, int len, int *off, int *start, char *dst)
{
	int			n = len;

	if (*off >= len)
		return -1;
	*start = *off;
	*off = len;
	if (a->cfg.case_fold || a->cfg.accent_fold)
	{
		fold_len_check(len);
		ENSURE(a, kw, kwcap, (size_t) len * SIFT_FOLD_MAX_EXPAND + 1);
		n = fold_chars(a, s, len, a->kw);
		s = (const uint8 *) a->kw;
	}
	if (n > TERM_CAP)
		n = keyword_long(a, s, n, dst);
	else
		memcpy(dst, s, n);
	return n > 0 ? n : -1;
}

/*
 * Scans the next token of s[*off..len) into dst (capacity DST_CAP) and
 * returns its length, or -1 at the end. Sets *start and advances *off past
 * the token. Tokens that fold to nothing are skipped.
 */
static pg_attribute_always_inline int
scan_token(SiftAnalyzer *a, const uint8 *s, int len, int *off, int *start, char *dst)
{
	int			i = *off;

	if (unlikely(a->cfg.keyword))
		return scan_keyword(a, s, len, off, start, dst);
	for (;;)
	{
		int			n = 0,
					cap = TERM_CAP,
					clen = 1,
					cls = C_WORD,
					hashed;
		uint32		cp = 0;
		uint16		info = 0;

#ifdef SIFT_ASCII_FAST
		if ((n = scan_ascii(a, s, len, &i, start, dst)) >= 0)
		{
			if (n >= TERM_CAP && (hashed = long_word(a, s, *start, i, dst)) > 0)
			{
				*off = i;
				return hashed;
			}
			if (a->stems)
				n = stem(a, dst, n);
			if (n > 0)
			{
				*off = i;
				return n;
			}
			continue;
		}
		n = 0;
#endif
		while (i < len && s[i] < 0x80 && !a->ascii[s[i]])
			i++;
		if (i >= len)
		{
			*off = i;
			return -1;
		}
		*start = i;
		if (s[i] >= 0x80 && a->utf8)
		{
			if (!(clen = utf8_decode(s + i, len - i, &cp)))
			{
				i++;
				continue;
			}
			info = cp_info(cp);
			cls = info >> 13;
		}
		if (cls == C_WORD || cls == C_MARK)
		{
			while (i < len)
			{
				uint8		c = s[i];

				if (likely(c < 0x80))
				{
					uint8		f = a->ascii[c];

					if (!f)
						break;
					if (n < cap)
						dst[n++] = f;
					i++;
					continue;
				}
				if (!a->utf8)
				{
					if (n < cap)
						dst[n++] = c;
					i++;
					continue;
				}
				if (!(clen = utf8_decode(s + i, len - i, &cp)))
					break;
				info = cp_info(cp);
				cls = info >> 13;
				if (cls == C_WORD || cls == C_MARK)
					append_fold(a, info, s + i, clen, dst, &n, &cap);
				else if (cls != C_IGN)
					break;
				i += clen;
			}
		}
		else if (cls >= C_IDEO && cls <= C_RI)
		{
			append_fold(a, info, s + i, clen, dst, &n, &cap);
			i += clen;
			if (cls == C_RI && i < len && utf8_decode(s + i, len - i, &cp) == 4 &&
				cp_info(cp) >> 13 == C_RI)
			{
				append_fold(a, cp_info(cp), s + i, 4, dst, &n, &cap);
				i += 4;
			}
			/* attached marks fold with the character; emoji drop them */
			while (i < len && s[i] >= 0x80 && (clen = utf8_decode(s + i, len - i, &cp)) &&
				   ((info = cp_info(cp)) >> 13 == C_MARK || info >> 13 == C_IGN))
			{
				if (cls == C_IDEO && info >> 13 == C_MARK)
					append_fold(a, info, s + i, clen, dst, &n, &cap);
				i += clen;
			}
		}
		else
		{
			i += clen;
			continue;
		}
		if (n == cap && (hashed = long_word(a, s, *start, i, dst)) > 0)
		{
			*off = i;
			return hashed;
		}
		if (n > 0 && a->stems)
			n = stem(a, dst, n);
		if (n > 0)
		{
			*off = i;
			return n;
		}
	}
}

/* Token stream */

/* The positions the n bytes between two tokens skip: SIFT_FIELD_GAP when they hold the boundary of two sections of an index with fields */
static inline uint32
section_gap(const SiftAnalyzer *a, const uint8 *between, int n)
{
	return a->cfg.nfields && n > 0 && memchr(between, SIFT_FIELD_SEP, n) ? SIFT_FIELD_GAP : 0;
}

int
sift_analyze_tokens(SiftAnalyzer *a, const char *text, int len, SiftToken **out)
{
	const uint8 *s = (const uint8 *) text;
	size_t		used = 0;
	int			ntok = 0,
				off = 0,
				start,
				n;
	uint32		pos = 0;

#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
	if (a->ts)
		sift_ts_begin(a->ts);
#endif
	a->gap = 0;
	for (;;)
	{
		int			prev = off;

		ENSURE(a, buf, bufcap, used + DST_CAP);
		if ((n = scan_token(a, s, len, &off, &start, a->buf + used)) < 0)
			break;
		ENSURE(a, toks, tokcap, ntok + 1);
		a->gap += section_gap(a, s + prev, start - prev);
		pos += a->gap;
		a->gap = 0;
		a->toks[ntok] = (SiftToken)
		{
			.str = (const char *) used, .len = n, .pos = pos++, .start = start, .end = off
		};
		ntok++;
		used += n;
	}
	for (int t = 0; t < ntok; t++)
		a->toks[t].str = a->buf + (size_t) a->toks[t].str;
	*out = a->toks;
	return ntok;
}

void
sift_analyze_begin(SiftTokenStream *ts, const char *text, int len)
{
	*ts = (SiftTokenStream) {.text = text, .len = len};
}

bool
sift_analyze_next(SiftAnalyzer *a, SiftTokenStream *ts, SiftToken *tok)
{
	int			start,
				n;

	int			prev = ts->off;

#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
	if (a->ts && prev == 0)
		sift_ts_begin(a->ts);
#endif
	a->gap = 0;
	n = scan_token(a, (const uint8 *) ts->text, ts->len, &ts->off, &start, a->scratch);
	if (n < 0)
		return false;
	a->gap += section_gap(a, (const uint8 *) ts->text + prev, start - prev);
	ts->pos += a->gap;
	*tok = (SiftToken)
	{
		.str = a->scratch, .len = n, .pos = ts->pos++, .start = start, .end = ts->off
	};
	return true;
}

#endif

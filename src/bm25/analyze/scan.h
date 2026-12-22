/*
 * bm25/analyze/scan.h - the scanner of bm25/analyze/analyze.c: allocation of its buffers, stemming with its memo, UTF-8 and case/accent folding, scan_token and the token stream.
 * Included once, by analyze.c, where the text stood: the functions are static so that the token stream, the streaming cursor and the document bag share one scanner,
 * and it needs the analyzer struct and the hash of analyze.c.
 */
#ifndef SIFT_BM25_ANALYZE_SCAN_H
#define SIFT_BM25_ANALYZE_SCAN_H

#include "core/limits.h"

/* Grows *p to hold at least need elements of size sz (contents preserved) */
static bool
grow(SiftAnalyzer *a, void **p, size_t *cap, size_t need, size_t sz)
{
	size_t		n = Max(*cap * 2, Max(need, 64));

#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
	if (a->build_budget)
	{
		Size live = MemoryContextMemAllocated(a->mcxt, false);
		Size charge = add_size(mul_size(n, sz), ALLOCSET_SMALL_MAXSIZE);

		if (charge > a->build_budget - Min(live, a->build_budget))
			return false;
	}
#endif
	*p = *p ? repalloc_huge(*p, n * sz)
		: MemoryContextAllocExtended(a->mcxt, n * sz, MCXT_ALLOC_HUGE);
	*cap = n;
	return true;
}

#define ENSURE(a, field, capfield, need) \
	((need) <= (a)->capfield || grow(a, (void **) &(a)->field, &(a)->capfield, need, sizeof(*(a)->field)))
#define REQUIRE_ROOM(a, field, capfield, need, result) \
	do { if (!ENSURE(a, field, capfield, need)) return (result); } while (0)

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
	if (a->build_budget || (a->memo.tab == NULL && ++a->nstems < STEM_MEMO_AFTER))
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

typedef int (*ScanAsciiFn) (const SiftAnalyzer *a, const uint8 *s, int len, int *i, int *start, char *dst);

static ScanAsciiFn scan_ascii_fn = NULL;

#if defined(__x86_64__) || defined(SIFT_HAVE_NEON)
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

static inline void
scan_ascii_utf8_masks(bool utf8, uint32 *word, uint32 *high)
{
	if (!utf8)
	{
		*word |= *high;
		*high = 0;
	}
}

static inline int
scan_ascii_find_start(const uint8 *s, int len, int stride, bool can_skip, uint32 word, uint32 high, int *p, int *st)
{
	if (!(word | high))
	{
		if (can_skip)
			*p += skip_separators(s + *p + stride, len - *p - stride);
		return 0;
	}
	*st = *p + pg_rightmost_one_pos32(word | high);
	if (high & (1U << (*st - *p)))
		return -1;
	*p = *st - stride;
	return 0;
}

static inline int
scan_ascii_finish(int p, int st, uint32 stop, uint32 high, int *i, int *start)
{
	int			e = p + pg_rightmost_one_pos32(stop);

	if (high & stop & -stop)
	{
		*i = st;
		return -1;
	}
	*start = st;
	*i = e;
	return Min(e - st, TERM_CAP);
}
#endif

#if defined(__x86_64__)
SIFT_TARGET_AVX2 static int
scan_ascii_avx2(const SiftAnalyzer *a, const uint8 *s, int len, int *i, int *start, char *dst)
{
	const uint8 lower = a->cfg.case_fold ? 0x20 : 0;
	const __m256i v20 = _mm256_set1_epi8(0x20),
				vlo_a = _mm256_set1_epi8((char) (128 - 'a')),
				vhi_a = _mm256_set1_epi8(-128 + 26),
				vlo_0 = _mm256_set1_epi8((char) (128 - '0')),
				vhi_0 = _mm256_set1_epi8(-128 + 10),
				vlow = _mm256_set1_epi8((char) lower);
	int			p = *i,
				st = -1;

	for (; p + 32 <= len; p += 32)
	{
		const __m256i v = _mm256_loadu_si256((const __m256i *) (s + p));
		const __m256i l = _mm256_cmpgt_epi8(vhi_a, _mm256_add_epi8(_mm256_or_si256(v, v20), vlo_a));
		const __m256i digit = _mm256_cmpgt_epi8(vhi_0, _mm256_add_epi8(v, vlo_0));
		uint32		high = (uint32) _mm256_movemask_epi8(v),
					word = (uint32) _mm256_movemask_epi8(_mm256_or_si256(l, digit)),
					stop;

		scan_ascii_utf8_masks(a->utf8, &word, &high);
		if (st < 0)
		{
			if (scan_ascii_find_start(s, len, 32, true, word, high, &p, &st) < 0)
			{
				*i = st;
				return -1;
			}
			continue;
		}
		if (p - st < TERM_CAP)
			_mm256_storeu_si256((__m256i *) (dst + p - st), _mm256_or_si256(v, _mm256_and_si256(l, vlow)));
		if ((stop = ~word))
			return scan_ascii_finish(p, st, stop, high, i, start);
	}
	for (; p + 16 <= len; p += 16)
	{
		const __m128i v = _mm_loadu_si128((const __m128i *) (s + p));
		const __m128i l = _mm_cmplt_epi8(_mm_add_epi8(_mm_or_si128(v, _mm_set1_epi8(0x20)), _mm_set1_epi8((char) (128 - 'a'))),
										 _mm_set1_epi8(-128 + 26));
		const __m128i digit = _mm_cmplt_epi8(_mm_add_epi8(v, _mm_set1_epi8((char) (128 - '0'))), _mm_set1_epi8(-128 + 10));
		uint32		high = (uint32) _mm_movemask_epi8(v),
					word = (uint32) _mm_movemask_epi8(_mm_or_si128(l, digit)),
					stop;

		scan_ascii_utf8_masks(a->utf8, &word, &high);
		if (st < 0)
		{
			if (scan_ascii_find_start(s, len, 16, false, word, high, &p, &st) < 0)
				break;
			continue;
		}
		if (p - st < TERM_CAP)
			_mm_storeu_si128((__m128i *) (dst + p - st), _mm_or_si128(v, _mm_and_si128(l, _mm_set1_epi8((char) lower))));
		if ((stop = ~word & 0xFFFF))
			return scan_ascii_finish(p, st, stop, high, i, start);
	}
	*i = st >= 0 ? st : p;
	return -1;
}
#elif defined(SIFT_HAVE_NEON)
static inline uint32
ascii_movemask(uint8x16_t m)
{
	uint8x16_t	t = vandq_u8(m, vld1q_u8(sift_neon_bit_weight));

	return vaddv_u8(vget_low_u8(t)) | (uint32) vaddv_u8(vget_high_u8(t)) << 8;
}

static int
scan_ascii_neon(const SiftAnalyzer *a, const uint8 *s, int len, int *i, int *start, char *dst)
{
	const uint8 lower = a->cfg.case_fold ? 0x20 : 0;
	int			p = *i,
				st = -1;

	for (; p + 16 <= len; p += 16)
	{
		const uint8x16_t v = vld1q_u8(s + p);
		const uint8x16_t l = vcltq_u8(vsubq_u8(vorrq_u8(v, vdupq_n_u8(0x20)), vdupq_n_u8('a')), vdupq_n_u8(26));
		const uint8x16_t digit = vcltq_u8(vsubq_u8(v, vdupq_n_u8('0')), vdupq_n_u8(10));
		uint32		high = ascii_movemask(vcgeq_u8(v, vdupq_n_u8(0x80))),
					word = ascii_movemask(vorrq_u8(l, digit)),
					stop;

		scan_ascii_utf8_masks(a->utf8, &word, &high);
		if (st < 0)
		{
			if (scan_ascii_find_start(s, len, 16, true, word, high, &p, &st) < 0)
				break;
			continue;
		}
		if (p - st < TERM_CAP)
			vst1q_u8((uint8 *) (dst + p - st), vorrq_u8(v, vandq_u8(l, vdupq_n_u8(lower))));
		if ((stop = ~word & 0xFFFF))
			return scan_ascii_finish(p, st, stop, high, i, start);
	}
	*i = st >= 0 ? st : p;
	return -1;
}
#endif

static void
analyze_rebind(const SiftCpu *cpu)
{
#if defined(__x86_64__)
	scan_ascii_fn = cpu->active >= SIFT_SIMD_AVX2 ? scan_ascii_avx2 : NULL;
#elif defined(SIFT_HAVE_NEON)
	scan_ascii_fn = cpu->active >= SIFT_SIMD_NEON ? scan_ascii_neon : NULL;
#else
	(void) cpu;
	scan_ascii_fn = NULL;
#endif
}

void
sift_analyze_init(void)
{
	sift_cpu_register(analyze_rebind);
}

typedef struct ScanSource
{
	SiftTextRead read;
	void	   *arg;
	uint8	   *buf;
	int			cap;
	int			first;
	int			end;
} ScanSource;

static inline const uint8 *
scan_at(const uint8 *s, ScanSource *source, int len, int offset, int need)
{
	if (!source)
		return s + offset;
	if (offset < source->first || offset + need > source->end)
	{
		int first = offset - offset % source->cap;
		int end = Min(len, first + source->cap);

		if (end < offset + need)
			first = offset, end = Min(len, first + source->cap);
		source->read(source->arg, first, source->buf, end - first);
		source->first = first;
		source->end = end;
	}
	return source->buf + offset - source->first;
}

static inline const uint8 *
scan_char(const uint8 *s, ScanSource *source, int len, int offset)
{
	return scan_at(s, source, len, offset, Min(4, len - offset));
}

static inline uint8
scan_byte(const uint8 *s, ScanSource *source, int len, int offset)
{
	return *scan_at(s, source, len, offset, 1);
}

static inline int
fold_char(const SiftAnalyzer *a, const uint8 *s, int len, char *dst, int *nout)
{
	int n = 0;
	int cap = SIFT_FOLD_MAX_EXPAND * 4;
	int clen;
	uint32 cp;
	uint16 info;

	if (s[0] < 0x80)
		dst[n++] = a->ascii[s[0]] ? a->ascii[s[0]] : s[0], clen = 1;
	else if (!a->utf8 || !(clen = utf8_decode(s, len, &cp)))
		dst[n++] = s[0], clen = 1;
	else if ((info = cp_info(cp)) >> 13 == C_WORD || info >> 13 == C_MARK || info >> 13 == C_IDEO)
		append_fold(a, info, s, clen, dst, &n, &cap);
	else if (info >> 13 != C_IGN)
		memcpy(dst, s, clen), n = clen;
	*nout = n;
	return clen;
}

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
#define TERM_HASH_INIT UINT64CONST(0xcbf29ce484222325)

static inline uint64
term_hash_update(uint64 h, const uint8 *s, int len)
{
	for (int i = 0; i < len; i++)
		h = (h ^ s[i]) * UINT64CONST(0x100000001b3);
	return h;
}

static int
term_hash_tail(uint64 h, const uint8 *s, int head, bool utf8, char *dst)
{
	static const char hex[] = "0123456789abcdef";
	int cut = head;

	while (utf8 && cut > 0 && (s[cut] & 0xC0) == 0x80)
		cut--;
	memmove(dst, s, cut);
	memcpy(dst + cut, "\xEF\xBF\xBF", 3);
	for (int i = 0; i < 16; i++)
		dst[cut + 3 + i] = hex[(h >> (60 - 4 * i)) & 15];
	return cut + SIFT_TERM_TAIL;
}

static int
term_hashed(const uint8 *s, int len, int head, bool utf8, char *dst)
{
	return term_hash_tail(term_hash_update(TERM_HASH_INIT, s, len), s, head, utf8, dst);
}

static int
fold_term(SiftAnalyzer *a, const uint8 *s, ScanSource *source, int from, int to, bool fold, char *dst, bool *hashed)
{
	uint8 head[TERM_CAP];
	uint64 hash = TERM_HASH_INIT;
	int used = 0;

	if (fold)
		fold_len_check(to - from);
	for (int i = from; i < to;)
	{
		int n;
		char folded[SIFT_FOLD_MAX_EXPAND * 4];
		const uint8 *raw = scan_char(s, source, to, i);

		if (fold)
		{
			i += fold_char(a, raw, to - i, folded, &n);
			raw = (const uint8 *) folded;
		}
		else
		{
			n = source ? Min(to, source->end) - i : to - i;
			i += n;
		}
		if (used < TERM_CAP)
			memcpy(head + used, raw, Min(n, TERM_CAP - used));
		used += n;
		hash = term_hash_update(hash, raw, n);
		CHECK_FOR_INTERRUPTS();
	}
	*hashed = used > TERM_CAP;
	if (*hashed)
		return term_hash_tail(hash, head, SIFT_TERM_HEAD, a->utf8, dst);
	memcpy(dst, head, used);
	return used;
}

static int
long_word(SiftAnalyzer *a, const uint8 *s, ScanSource *source, int from, int to, char *dst)
{
	char folded[DST_CAP];
	bool hashed;
	int n = fold_term(a, s, source, from, to, true, folded, &hashed);

	if (hashed)
		memcpy(dst, folded, n);
	return hashed ? n : 0;
}

static int
scan_keyword(SiftAnalyzer *a, const uint8 *s, ScanSource *source, int len, int *off, int *start, char *dst)
{
	bool hashed;

	if (*off >= len)
		return -1;
	*start = *off;
	*off = len;
	int n = fold_term(a, s, source, 0, len, a->cfg.case_fold || a->cfg.accent_fold, dst, &hashed);

	return n > 0 ? n : -1;
}

/*
 * Scans the next token of s[*off..len) into dst (capacity DST_CAP) and
 * returns its length, or -1 at the end. Sets *start and advances *off past
 * the token. Tokens that fold to nothing are skipped.
 */
static pg_attribute_always_inline int
scan_token(SiftAnalyzer *a, const uint8 *s, ScanSource *source, int len, int *off, int *start, char *dst)
{
	int			i = *off;

	if (unlikely(a->cfg.keyword))
		return scan_keyword(a, s, source, len, off, start, dst);
	for (;;)
	{
		int			n = 0,
					cap = TERM_CAP,
					clen = 1,
					cls = C_WORD,
					hashed;
		uint32		cp = 0;
		uint16		info = 0;

		if (!source && scan_ascii_fn && (n = scan_ascii_fn(a, s, len, &i, start, dst)) >= 0)
		{
			if (n >= TERM_CAP && (hashed = long_word(a, s, source, *start, i, dst)) > 0)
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
		while (i < len && scan_byte(s, source, len, i) < 0x80 && !a->ascii[scan_byte(s, source, len, i)])
			i++;
		if (i >= len)
		{
			*off = i;
			return -1;
		}
		*start = i;
		if (scan_byte(s, source, len, i) >= 0x80 && a->utf8)
		{
			if (!(clen = utf8_decode(scan_char(s, source, len, i), len - i, &cp)))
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
				uint8		c = scan_byte(s, source, len, i);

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
				if (!(clen = utf8_decode(scan_char(s, source, len, i), len - i, &cp)))
					break;
				info = cp_info(cp);
				cls = info >> 13;
				if (cls == C_WORD || cls == C_MARK)
					append_fold(a, info, scan_char(s, source, len, i), clen, dst, &n, &cap);
				else if (cls != C_IGN)
					break;
				i += clen;
			}
		}
		else if (cls >= C_IDEO && cls <= C_RI)
		{
			append_fold(a, info, scan_char(s, source, len, i), clen, dst, &n, &cap);
			i += clen;
			if (cls == C_RI && i < len && utf8_decode(scan_char(s, source, len, i), len - i, &cp) == 4 &&
				cp_info(cp) >> 13 == C_RI)
			{
				append_fold(a, cp_info(cp), scan_char(s, source, len, i), 4, dst, &n, &cap);
				i += 4;
			}
			/* attached marks fold with the character; emoji drop them */
			while (i < len && scan_byte(s, source, len, i) >= 0x80 && (clen = utf8_decode(scan_char(s, source, len, i), len - i, &cp)) &&
				   ((info = cp_info(cp)) >> 13 == C_MARK || info >> 13 == C_IGN))
			{
				if (cls == C_IDEO && info >> 13 == C_MARK)
					append_fold(a, info, scan_char(s, source, len, i), clen, dst, &n, &cap);
				i += clen;
			}
		}
		else
		{
			i += clen;
			continue;
		}
		if (n == cap && (hashed = long_word(a, s, source, *start, i, dst)) > 0)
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

		(void) ENSURE(a, buf, bufcap, used + DST_CAP);
		if ((n = scan_token(a, s, NULL, len, &off, &start, a->buf + used)) < 0)
			break;
		(void) ENSURE(a, toks, tokcap, ntok + 1);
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
	n = scan_token(a, (const uint8 *) ts->text, NULL, ts->len, &ts->off, &start, a->scratch);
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

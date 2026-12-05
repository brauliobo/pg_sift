/*
 * col/granule/str_corrupt.c - the string predicates of col/granule/cfilt/str_simd.c and the decode of col/granule/dec.c on STR_INLINE and STR_VIEW chunks whose
 * bodies are damaged: offsets that do not start at 0, go down or end past the bytes, a table longer than the body, views longer than the body and long views
 * past the heap are corrupt data, raised before a byte past the chunk is read. Every body is an allocation of exactly its length (AddressSanitizer sees a
 * read past it). The same chunks undamaged answer as the strings say.
 * An FSST chunk tested under a selective live mask decodes its live strings into what the chunk says they decode to: a valid chunk whose live codes are
 * more than MaxAllocSize / 8 bytes answers, and one whose codes decode past the raw bytes it states is corrupt data, raised before a byte past them is written.
 */
#include "postgres.h"

#include "col/fsst.h"
#include "col/granule/cfilt/str_simd.h"
#include "col/granule/filter.h"
#include "col/granule/int.h"
#include "test/common/pgshim.h"
#include "test/common/check.h"

static const char *const strs[] = {"alpha", "", "a needle in a long haystack", "needle", "x"};
#define NSTR	lengthof(strs)

typedef struct Case
{
	SiftChunk	c;
	SiftColPred pred;
	SiftColValue val;
	SiftCfiltPred cp;
	uint64		dense[1];
} Case;

static char *
inline_body(uint32 *len)
{
	uint32		off[NSTR + 1] = {0};
	char	   *b;

	for (size_t i = 0; i < NSTR; i++)
		off[i + 1] = off[i] + (uint32) strlen(strs[i]);
	*len = sizeof(off) + off[NSTR];
	b = malloc(*len);
	memcpy(b, off, sizeof(off));
	for (size_t i = 0; i < NSTR; i++)
		memcpy(b + sizeof(off) + off[i], strs[i], strlen(strs[i]));
	return b;
}

static char *
view_body(uint32 *len)
{
	SiftStrView v[NSTR];
	uint32		heap = 0;
	char	   *b;

	memset(v, 0, sizeof(v));
	for (size_t i = 0; i < NSTR; i++)
	{
		const uint32 l = (uint32) strlen(strs[i]);

		v[i].len = l;
		memcpy(v[i].prefix, strs[i], Min(l, 4));
		if (l <= 12 && l > 4)
			memcpy(v[i].u.tail, strs[i] + 4, l - 4);
		else if (l > 12)
		{
			v[i].u.offset = heap;
			heap += l;
		}
	}
	*len = sizeof(v) + heap;
	b = malloc(*len);
	memcpy(b, v, sizeof(v));
	for (size_t i = 0, at = sizeof(v); i < NSTR; i++)
		if (strlen(strs[i]) > 12)
		{
			memcpy(b + at, strs[i], strlen(strs[i]));
			at += strlen(strs[i]);
		}
	return b;
}

static void
set_case(Case *k, uint16 enc, const char *body, uint32 len)
{
	memset(k, 0, sizeof(*k));
	k->c = (SiftChunk) {.enc = enc,.body = body,.body_len = len,.nrows = NSTR,.nnonnull = NSTR};
	k->val = (SiftColValue) {.v.s = "needle",.len = 6};
	k->pred = (SiftColPred) {.op = SIFT_COLOP_CONTAINS,.nvals = 1,.vals = &k->val};
	k->cp = (SiftCfiltPred) {.pred = &k->pred,.str = true};
}

static void
bits(void *arg)
{
	Case	   *k = arg;

	(void) sift_cfstr_bits_live_in(NULL, &k->cp, &k->c, NULL, 0, k->dense);
}

static void
decode(void *arg)
{
	Case	   *k = arg;
	const char *p[NSTR];
	uint32		len[NSTR];

	sift_chunk_strs(&k->c, 0, NSTR, p, len);
}

static void
check_good(uint16 enc, char *body, uint32 len)
{
	Case		k;

	set_case(&k, enc, body, len);
	SIFT_CHECKF(pgshim_try(bits, &k), "enc %u: %s", enc, pgshim_errmsg);
	SIFT_CHECKF(k.dense[0] == ((1 << 2) | (1 << 3)), "enc %u: bits %llx", enc, (unsigned long long) k.dense[0]);
	SIFT_CHECKF(pgshim_try(decode, &k), "enc %u decode: %s", enc, pgshim_errmsg);
	free(body);
}

/* decoded: whether a decode of the strings meets the damage too (a decode by ranges reads the offsets of each string only) */
static void
check_corrupt(const char *what, uint16 enc, char *body, uint32 len, bool decoded)
{
	Case		k;

	set_case(&k, enc, body, len);
	SIFT_CHECKF(!pgshim_try(bits, &k) && pgshim_sqlstate == ERRCODE_DATA_CORRUPTED, "%s: bits %s", what, pgshim_errmsg);
	SIFT_CHECKF(!decoded || (!pgshim_try(decode, &k) && pgshim_sqlstate == ERRCODE_DATA_CORRUPTED), "%s: decode %s", what, pgshim_errmsg);
	free(body);
}

static void
put_u32(char *b, size_t at, uint32 v)
{
	memcpy(b + at, &v, sizeof(v));
}

enum { FSST_ROWS = 9, FSST_RUN = 1, FSST_A = 0 };

/*
 * An FSST chunk of FSST_ROWS strings, the first codes long (each of them code) and the others empty: code FSST_A is "a" and FSST_RUN eight of it, raw the
 * bytes the header says the strings decode to. The body is an allocation of exactly its length.
 */
static char *
fsst_body(uint8 code, uint32 codes, uint32 raw, uint32 *len)
{
	SiftFsst	t = {.nsym = 2,.len = {[FSST_A] = 1,[FSST_RUN] = 8}};
	int64		lens[FSST_ROWS] = {codes};
	uint32		hdr[2] = {raw, codes};
	StringInfoData s;
	char	   *b;

	memcpy(t.sym[FSST_A], "a", 1);
	memset(t.sym[FSST_RUN], 'a', 8);
	initStringInfo(&s);
	sift_fsst_put_table(&s, &t);
	appendBinaryStringInfo(&s, (const char *) hdr, 8);
	(void) sift_put_cc_ints(&s, lens, FSST_ROWS, &(SiftChunkOpts) {0});
	enlargeStringInfo(&s, codes + 8);
	memset(s.data + s.len, code, codes);
	s.len += codes;
	appendStringInfoChar(&s, '\0');
	while (s.len % 8 != 0)
		appendStringInfoChar(&s, '\0');
	*len = s.len;
	b = memcpy(malloc(s.len), s.data, s.len);
	pfree(s.data);
	return b;
}

typedef struct FsstCase
{
	Case		k;
	SiftChunkRef ref;
	uint64		live[1];
} FsstCase;

static void
fsst_live_bits(void *arg)
{
	FsstCase   *f = arg;

	(void) sift_cfstr_bits_live_in(NULL, &f->k.cp, &f->k.c, f->live, 1, f->k.dense);
}

static bool
fsst_try(char *body, uint32 len)
{
	FsstCase	f = {.live = {1}};
	bool		ok;

	set_case(&f.k, SIFT_CENC_STR_FSST, body, len);
	f.k.c.nrows = f.k.c.nnonnull = FSST_ROWS;
	f.k.c.ref = &f.ref;
	f.k.val = (SiftColValue) {.v.s = "aaaa",.len = 4};
	ok = pgshim_try(fsst_live_bits, &f);
	SIFT_CHECKF(!ok || f.k.dense[0] == 1, "fsst: bits %llx", (unsigned long long) f.k.dense[0]);
	free(body);
	return ok;
}

static void
check_fsst_live(void)
{
	const uint32 big = (uint32) (MaxAllocSize / 8) + 1;
	uint32		len;
	char	   *b;

	b = fsst_body(FSST_RUN, 4, 32, &len);
	SIFT_CHECKF(fsst_try(b, len), "fsst live: %s", pgshim_errmsg);
	b = fsst_body(FSST_A, big, big, &len);
	SIFT_CHECKF(fsst_try(b, len), "fsst live codes past MaxAllocSize / 8: %s", pgshim_errmsg);
	b = fsst_body(FSST_RUN, 4, 8, &len);
	SIFT_CHECKF(!fsst_try(b, len) && pgshim_sqlstate == ERRCODE_DATA_CORRUPTED, "fsst decodes past its raw bytes: %s", pgshim_errmsg);
}

int
main(void)
{
	uint32		len;
	char	   *b;

	b = inline_body(&len);
	check_good(SIFT_CENC_STR_INLINE, b, len);
	b = view_body(&len);
	check_good(SIFT_CENC_STR_VIEW, b, len);

	b = inline_body(&len);
	put_u32(b, 0, 2);
	check_corrupt("inline first offset", SIFT_CENC_STR_INLINE, b, len, false);
	b = inline_body(&len);
	put_u32(b, 4 * 2, 1);
	check_corrupt("inline offsets go down", SIFT_CENC_STR_INLINE, b, len, true);
	b = inline_body(&len);
	put_u32(b, 4 * NSTR, 1u << 30);
	check_corrupt("inline last offset past the bytes", SIFT_CENC_STR_INLINE, b, len, true);
	b = inline_body(&len);
	check_corrupt("inline table past the body", SIFT_CENC_STR_INLINE, b, 4 * NSTR, true);

	b = view_body(&len);
	check_corrupt("views past the body", SIFT_CENC_STR_VIEW, b, sizeof(SiftStrView) * NSTR - 1, true);
	b = view_body(&len);
	put_u32(b, sizeof(SiftStrView) * 2 + offsetof(SiftStrView, u), UINT32_MAX - 4);
	check_corrupt("long view offset wraps", SIFT_CENC_STR_VIEW, b, len, true);
	b = view_body(&len);
	put_u32(b, sizeof(SiftStrView) * 2, 1000);
	check_corrupt("long view length past the heap", SIFT_CENC_STR_VIEW, b, len, true);
	check_fsst_live();
	return sift_check_summary();
}

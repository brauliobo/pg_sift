/*
 * test/unit/bm25/field_terms.c - the names of fields (one list reader: an empty name, a trailing comma's, is refused, and no more than
 * SIFT_MAX_FIELDS sections are counted), the term of a word of a field over a term (hashed, not dropped), and a word whose folding grows
 * near the cap (hashed, not cut).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/analyze/analyze.h"
#include "core/cpu.h"

SiftCpu		sift_cpu;

static void
validate(void *names)
{
	sift_analyze_validate_fields(names);
}

static void
synthetic(void *names)
{
	SiftAnalyzerConfig cfg;

	sift_analyzer_config_default(&cfg);
	sift_analyzer_config_set_synthetic(&cfg, 0, names);
}

static void
check_names(void)
{
	static const struct
	{
		const char *names;
		bool		valid;
	}			cases[] = {
		{"a,b", true}, {"a", true}, {"a,b,", false}, {",a", false}, {"a,,b", false}, {"a,a", false},
		{"f1,f2,f3,f4,f5,f6,f7,f8,f9,f10,f11,f12,f13,f14", true},
		{"f1,f2,f3,f4,f5,f6,f7,f8,f9,f10,f11,f12,f13,f14,", false},
	};

	for (int i = 0; i < lengthof(cases); i++)
	{
		SIFT_CHECKF(pgshim_try(validate, (void *) cases[i].names) == cases[i].valid, "fields \"%s\": valid %d", cases[i].names, cases[i].valid);
		pgshim_reset();
	}
	SIFT_CHECKF(!pgshim_try(synthetic, "f1,f2,f3,f4,f5,f6,f7,f8,f9,f10,f11,f12,f13,f14,"), "15 sections are refused");
	pgshim_reset();
}

static bool
has_term(const SiftTermFreq *t, int n, const char *term, int len)
{
	for (int i = 0; i < n; i++)
		if (t[i].len == len && memcmp(t[i].term, term, len) == 0)
			return true;
	return false;
}

/* a doc "word<SEP>other" of an index with fields a,b holds the field term of a word of 300 bytes, as the query side makes it */
static void
check_long_field_word(void *arg)
{
	SiftAnalyzerConfig cfg;
	SiftAnalyzer *a;
	char		doc[700],
				enc[SIFT_MAX_TERM_BYTES],
				enc2[SIFT_MAX_TERM_BYTES];
	SiftTermFreq *terms;
	SiftToken  *tok;
	uint32		dl;
	uint16		fdl[2];
	int			n,
				len;

	memset(doc, 'x', 300);
	doc[300] = SIFT_FIELD_SEP;
	memset(doc + 301, 'y', 300);
	sift_analyzer_config_default(&cfg);
	sift_analyzer_config_set_synthetic(&cfg, 0, "a,b");
	a = sift_analyzer_create(&cfg, CurrentMemoryContext);
	SIFT_CHECKF(sift_analyze_tokens(a, doc, 300, &tok) == 1 && tok[0].len == SIFT_MAX_TERM_BYTES, "a word over a term is hashed");
	len = sift_term_encode_field(enc, 1, tok[0].str, tok[0].len);
	n = sift_analyze_doc(a, doc, 601, &terms, &dl);
	SIFT_CHECKF(len <= SIFT_MAX_TERM_BYTES && enc[0] == SIFT_FIELD_BYTE(1), "field term of %d bytes", len);
	SIFT_CHECKF(has_term(terms, n, enc, len), "the doc holds the field term of its long word");
	sift_field_dl(terms, n, 2, fdl);
	SIFT_CHECKF(fdl[0] == 1 && fdl[1] == 1, "field lengths %d %d", fdl[0], fdl[1]);
	doc[299] = 'z';
	SIFT_CHECKF(sift_term_encode_field(enc2, 1, doc, 300) == SIFT_MAX_TERM_BYTES && memcmp(enc, enc2, len) != 0,
				"long words that differ at the end stay apart");
	SIFT_CHECKF(sift_term_encode_field(enc2, 2, "ab", 2) == 3 && memcmp(enc2, "\x11" "ab", 3) == 0, "a short word follows its field byte");
}

/* a word whose last character folds to more bytes than are left under the cap is hashed: two such words that differ past it stay apart */
static void
check_fold_near_cap(void *arg)
{
	SiftAnalyzerConfig cfg;
	SiftAnalyzer *a;
	char		ch[8],
			   *fold;
	int			clen = 0,
				flen = 0;

	sift_analyzer_config_default(&cfg);
	a = sift_analyzer_create(&cfg, CurrentMemoryContext);
	for (uint32 cp = 0x80; cp < 0x30000 && (flen < 5 || flen > 9); cp++)
	{
		SiftToken  *tok;

		clen = cp < 0x800 ? 2 : cp < 0x10000 ? 3 : 4;
		ch[0] = clen == 2 ? 0xC0 | cp >> 6 : clen == 3 ? 0xE0 | cp >> 12 : 0xF0 | cp >> 18;
		for (int i = 1; i < clen; i++)
			ch[i] = 0x80 | ((cp >> (6 * (clen - 1 - i))) & 0x3F);
		if ((cp >= 0xD800 && cp < 0xE000) || sift_analyze_tokens(a, ch, clen, &tok) != 1)
			continue;
		flen = sift_analyze_fold(a, ch, clen, &fold) - clen >= 3 ? tok[0].len : 0;
	}
	SIFT_CHECKF(flen >= 5 && flen <= 9, "a character that folds to 5 to 9 bytes");
	if (flen >= 5 && flen <= 9)
	{
		char		w[2][300];
		SiftToken  *tok;
		char		t0[SIFT_MAX_TERM_BYTES];
		int			n0,
					pre = 256 - flen;

		for (int k = 0; k < 2; k++)
		{
			memset(w[k], 'a', pre);
			memcpy(w[k] + pre, ch, clen);
			memset(w[k] + pre + clen, 'b' + k, 10);
		}
		SIFT_CHECKF(sift_analyze_tokens(a, w[0], pre + clen + 10, &tok) == 1, "one token");
		n0 = tok[0].len;
		memcpy(t0, tok[0].str, n0);
		SIFT_CHECKF(n0 > SIFT_TERM_TAIL && memcmp(t0 + n0 - SIFT_TERM_TAIL, "\xEF\xBF\xBF", 3) == 0, "the word is hashed (%d bytes)", n0);
		SIFT_CHECKF(sift_analyze_tokens(a, w[1], pre + clen + 10, &tok) == 1 && (tok[0].len != n0 || memcmp(tok[0].str, t0, n0) != 0),
					"words that differ past the cap stay apart");
	}
}

int
main(void)
{
	check_names();
	SIFT_CHECKF(pgshim_try(check_long_field_word, NULL), "long field word: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(check_fold_near_cap, NULL), "fold near cap: %s", pgshim_errmsg);
	return sift_check_summary();
}

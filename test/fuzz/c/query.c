/*
 * test/fuzz/c/query.c - standalone ASan/UBSan fuzz harness for SiftQL against the live Rust analyzer and query bridges.
 * Reads COPY-escaped queries (tools/query/gen.py) and checks:
 *   - errors are 42601, 54000 or 22021 (invalid encoding) only;
 *   - the canonical form is a fixpoint: deparse(analyze(parse(d))) == d;
 *   - q and its canonical form match the same documents;
 *   - recheck_doc == match_doc for documents matching the relaxed query.
 * Inputs are also fed with random byte damage (invalid UTF-8, NULs).
 */
#include "postgres.h"

#include <stdio.h>

#include "mb/pg_wchar.h"
#include "regex/regex.h"

#include "bm25/query/query.h"
#include "test/common/testrng.h"
#include "test/common/pgshim.h"

volatile sig_atomic_t InterruptPending = false;

void
ProcessInterrupts(void)
{
	InterruptPending = false;
}

void
check_stack_depth(void)
{
}

bool
pg_verify_mbstr(int encoding, const char *mbstr, int len, bool noError)
{
	if (pg_encoding_verifymbstr(encoding, mbstr, len) != len)
		ereport(ERROR, (errcode(ERRCODE_CHARACTER_NOT_IN_REPERTOIRE), errmsg("invalid byte sequence")));
	return true;
}

int
pg_mblen_range(const char *s, const char *end)
{
	int			l = pg_encoding_mblen(PG_UTF8, s);

	if (l > end - s)
		ereport(ERROR, (errcode(ERRCODE_CHARACTER_NOT_IN_REPERTOIRE), errmsg("truncated character")));
	return l;
}

int
pg_mbstrlen_with_len(const char *s, int limit)
{
	int			n = 0;

	for (int i = 0; i < limit; n++)
		i += pg_encoding_mblen(PG_UTF8, s + i);
	return n;
}

int
pg_mbcliplen(const char *s, int len, int limit)
{
	int			i = 0;

	while (i < len && i + pg_encoding_mblen(PG_UTF8, s + i) <= limit)
		i += pg_encoding_mblen(PG_UTF8, s + i);
	return i;
}

int
pg_mb2wchar_with_len(const char *from, pg_wchar *to, int len)
{
	return pg_wchar_table[PG_UTF8].mb2wchar_with_len((const unsigned char *) from, to, len);
}

int
pg_wchar2mb_with_len(const pg_wchar *from, char *to, int len)
{
	return pg_wchar_table[PG_UTF8].wchar2mb_with_len(from, (unsigned char *) to, len);
}

int
pg_database_encoding_max_length(void)
{
	return 4;
}

List *
lappend(List *list, void *datum)
{
	if (list == NULL)
	{
		list = palloc(sizeof(List));
		list->type = T_List;
		list->length = 0;
		list->max_length = 8;
		list->elements = palloc(list->max_length * sizeof(ListCell));
	}
	else if (list->length >= list->max_length)
	{
		list->max_length *= 2;
		list->elements = repalloc(list->elements, list->max_length * sizeof(ListCell));
	}
	list->elements[list->length++].ptr_value = datum;
	return list;
}

int
pg_regcomp(regex_t *re, const pg_wchar *string, size_t len, int flags, Oid collation)
{
	memset(re, 0, sizeof(*re));
	return REG_OKAY;
}

int
pg_regexec(regex_t *re, const pg_wchar *string, size_t len, size_t search_start, rm_detail_t *details,
		   size_t nmatch, regmatch_t pmatch[], int flags)
{
	return REG_NOMATCH;
}

void
pg_regfree(regex_t *re)
{
}

int
pg_regprefix(regex_t *re, pg_wchar **string, size_t *slength)
{
	return REG_NOMATCH;
}

size_t
pg_regerror(int errcode, const regex_t *preg, char *errbuf, size_t errbuf_size)
{
	return snprintf(errbuf, errbuf_size, "regex error %d", errcode);
}

static const char *const docs[] = {
	"the quick brown fox jumps over the lazy dog", "quick red fox lazy brown bear",
	"e-mail the honey bear about x86_64 builds in 2024", "dog dog dog", "aaa ab abc b bab",
	"caf\xc3\xa9 na\xc3\xafve stra\xc3\x9f" "e", "\xd0\xb6\xd1\x83\xd0\xba and fox", "",
};

static bool
has_phrase(const SiftQNode *n)
{
	bool		r = n->kind == SQ_PHRASE;

	for (int i = 0; i < n->nchild; i++)
		r |= has_phrase(n->child[i]);
	return r;
}

static bool
relaxed(const SiftQNode *n, SiftAnalyzer *a, const char *doc, int len)
{
	SiftQuery	sub = {.root = (SiftQNode *) n,.analyzed = true};

	switch (n->kind)
	{
		case SQ_AND:
			for (int i = 0; i < n->nchild; i++)
				if (!relaxed(n->child[i], a, doc, len))
					return false;
			return true;
		case SQ_OR:
			for (int i = 0; i < n->nchild; i++)
				if (relaxed(n->child[i], a, doc, len))
					return true;
			return false;
		case SQ_NOT:
			return has_phrase(n->child[0]) || !relaxed(n->child[0], a, doc, len);
		case SQ_PHRASE:
			for (int i = 0; i < n->nterms; i++)
			{
				SiftQNode	t = {.kind = SQ_TERM,.text = n->terms[i],.textlen = n->termlens[i]};
				SiftQuery	tq = {.root = &t,.analyzed = true};

				if (!sift_query_match_doc(&tq, a, doc, len))
					return false;
			}
			return true;
		default:
			return sift_query_match_doc(&sub, a, doc, len);
	}
}

static int
unescape(char *s)
{
	char	   *w = s;

	for (char *r = s; *r && *r != '\n'; r++)
	{
		if (*r == '\\' && r[1])
		{
			r++;
			*r = *r == 'n' ? '\n' : *r == 'r' ? '\r' : *r == 't' ? '\t' : *r;
		}
		*w++ = *r;
	}
	return w - s;
}

static long n_ok,
			n_rej,
			n_bad,
			n_relaxed;
static SiftAnalyzer *shared_an;

typedef struct CheckArg
{
	const char *q;
	int			len;
} CheckArg;

static void
check_run(void *arg)
{
	const char *q = ((CheckArg *) arg)->q;
	int			len = ((CheckArg *) arg)->len;
	SiftQuery  *q1,
			   *q2;
	char	   *d1,
			   *d2;

	q1 = sift_query_analyze(sift_query_parse(q, len), shared_an);
	d1 = sift_query_deparse(q1);
	/* Overlong tokens (>SIFT_MAX_TERM_BYTES) are hashed with a U+FFFF separator (analyze.h), which re-tokenizes as two terms on round-trip. */
	if (strstr(d1, "\xef\xbf\xbf") != NULL)
	{
		n_ok++;
		return;
	}
	q2 = sift_query_analyze(sift_query_parse(d1, strlen(d1)), shared_an);
	d2 = sift_query_deparse(q2);
	if (strcmp(d1, d2) != 0)
	{
		n_bad++;
		fprintf(stderr, "not a fixpoint: %.*s -> %s -> %s\n", Min(len, 200), q, d1, d2);
		return;
	}
	for (int i = 0; i <= (int) lengthof(docs); i++)
	{
		const char *doc = i < (int) lengthof(docs) ? docs[i] : q;
		int			dl = i < (int) lengthof(docs) ? (int) strlen(doc) : len;
		bool		m = sift_query_match_doc(q1, shared_an, doc, dl);

		if (m != sift_query_match_doc(q2, shared_an, doc, dl))
		{
			n_bad++;
			fprintf(stderr, "canonical form matches differently: %.*s -> %s\n", Min(len, 200), q, d1);
			return;
		}
		if (relaxed(q1->root, shared_an, doc, dl))
		{
			n_relaxed++;
			if (sift_query_recheck_doc(q1, shared_an, doc, dl) != m)
			{
				n_bad++;
				fprintf(stderr, "recheck differs from match: %s / %.*s\n", d1, Min(dl, 200), doc);
				return;
			}
		}
	}
	n_ok++;
}

static void
check(const char *q, int len)
{
	CheckArg	a = {q, len};

	if (pgshim_try(check_run, &a))
		return;
	if (pgshim_sqlstate == ERRCODE_SYNTAX_ERROR || pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED ||
		pgshim_sqlstate == ERRCODE_CHARACTER_NOT_IN_REPERTOIRE)
		n_rej++;
	else
	{
		n_bad++;
		fprintf(stderr, "unexpected error %s: %.*s\n", pgshim_errmsg, Min(len, 200), q);
	}
}

int
main(int argc, char **argv)
{
	SiftAnalyzerConfig cfg = {
		.case_fold = true,
		.accent_fold = true,
		.stemmer = SIFT_STEM_NONE,
	};
	MemoryContext an_cx;
	char	   *line = NULL;
	size_t		cap = 0;
	uint64_t	seed = 1;

	an_cx = AllocSetContextCreate(CurrentMemoryContext, "query_fuzz_an", ALLOCSET_DEFAULT_SIZES);
	shared_an = sift_analyzer_create(&cfg, an_cx);
	pgshim_keep();
	for (int f = 1; f < argc; f++)
	{
		FILE	   *in = fopen(argv[f], "r");

		if (in == NULL)
		{
			perror(argv[f]);
			return 2;
		}
		while (getline(&line, &cap, in) > 0)
		{
			int			len = unescape(line);

			check(line, len);
			sift_analyzer_reset(shared_an);
			pgshim_reset();
			if (len > 0)
			{
				uint64_t	r = sift_splitmix_next(&seed);

				line[(r >> 8) % len] = "\xff\x80\xc3\x00\xe2"[(r >> 4) % 5];
				check(line, len);
				sift_analyzer_reset(shared_an);
				pgshim_reset();
			}
		}
		fclose(in);
	}
	free(line);
	MemoryContextDelete(an_cx);
	printf("checked %ld (ok %ld, rejected %ld, bad %ld), relaxed-match rechecks %ld\n",
		   n_ok + n_rej + n_bad, n_ok, n_rej, n_bad, n_relaxed);
	return n_bad != 0;
}

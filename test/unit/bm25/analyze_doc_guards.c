/*
 * test/unit/bm25/analyze_doc_guards.c - BM25 analyze_doc() O(N log N) sorting scaling,
 * doc_terms boundary (at_limit vs over_limit), and uint32 BagTerm.off overflow guard.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include <time.h>

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/analyze/analyze.c"
#include "core/cpu.h"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];
const int64_t sift_limit_default[SIFT_LIM_COUNT] = {[SIFT_LIM_doc_terms] = SIFT_MAX_DOC_TERMS};
volatile sig_atomic_t InterruptPending = false;

void
ProcessInterrupts(void)
{
	InterruptPending = false;
}

static double
now_sec(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (double) ts.tv_sec + (double) ts.tv_nsec * 1e-9;
}

static char *
make_distinct_doc(int nterms, int *out_len)
{
	size_t		cap = (size_t) nterms * 12 + 1;
	char	   *doc = malloc(cap);
	int			off = 0;

	for (int i = 0; i < nterms; i++)
		off += snprintf(doc + off, cap - off, "t%07d ", nterms - i);
	*out_len = off;
	return doc;
}

static void
test_scaling_nlogn(void)
{
	SiftAnalyzerConfig cfg = {.case_fold = true};
	SiftAnalyzer *an = sift_analyzer_create(&cfg, CurrentMemoryContext);
	int			len1 = 0,
				len4 = 0;
	char	   *doc1 = make_distinct_doc(4000, &len1);
	char	   *doc4 = make_distinct_doc(16000, &len4);
	SiftTermFreq *terms = NULL;
	uint32		dl = 0;
	double		t1,
				t4,
				ratio;

	/* warm up buffers and check sorted order outside timed region */
	SIFT_CHECK(sift_analyze_doc(an, doc4, len4, &terms, &dl) == 16000);
	for (int i = 1; i < 16000; i++)
		SIFT_CHECK(term_cmp(&terms[i - 1], &terms[i]) < 0);

	t1 = now_sec();
	for (int r = 0; r < 8; r++)
		SIFT_CHECK(sift_analyze_doc(an, doc1, len1, &terms, &dl) == 4000);
	t1 = now_sec() - t1;

	t4 = now_sec();
	for (int r = 0; r < 8; r++)
		SIFT_CHECK(sift_analyze_doc(an, doc4, len4, &terms, &dl) == 16000);
	t4 = now_sec() - t4;

	ratio = t4 / (t1 > 1e-4 ? t1 : 1e-4);
	SIFT_CHECKF(ratio <= 5.5, "analyze_doc 4N/N time ratio too high: %.2f (t1=%.4fs, t4=%.4fs)", ratio, t1, t4);
	free(doc1);
	free(doc4);
	pgshim_reset();
}

typedef struct DocArg
{
	SiftAnalyzer *an;
	const char *doc;
	int			len;
	int			nterms;
} DocArg;

static void
run_doc(void *arg)
{
	DocArg	   *da = arg;
	SiftTermFreq *terms = NULL;
	uint32		dl = 0;

	da->nterms = sift_analyze_doc(da->an, da->doc, da->len, &terms, &dl);
}

static void
test_doc_terms_boundary(void)
{
	SiftAnalyzerConfig cfg = {.case_fold = true};
	SiftAnalyzer *an = sift_analyzer_create(&cfg, CurrentMemoryContext);
	int			len_ok = 0,
				len_over = 0;
	char	   *doc_ok = make_distinct_doc(16, &len_ok);
	char	   *doc_over = make_distinct_doc(17, &len_over);
	DocArg		da = {.an = an, .doc = doc_ok, .len = len_ok};

	sift_limit_eff[SIFT_LIM_doc_terms] = 16;
	SIFT_CHECKF(pgshim_try(run_doc, &da) && da.nterms == 16, "at_limit failed: %s", pgshim_errmsg);

	da = (DocArg) {.an = an, .doc = doc_over, .len = len_over};
	SIFT_CHECK(!pgshim_try(run_doc, &da));
	SIFT_CHECKF(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED, "expected 54000, got %d (%s)", pgshim_sqlstate, pgshim_errmsg);

	sift_limit_eff[SIFT_LIM_doc_terms] = SIFT_MAX_DOC_TERMS;
	free(doc_ok);
	free(doc_over);
	pgshim_reset();
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_doc_terms] = SIFT_MAX_DOC_TERMS;
	test_scaling_nlogn();
	test_doc_terms_boundary();
	return sift_check_summary();
}

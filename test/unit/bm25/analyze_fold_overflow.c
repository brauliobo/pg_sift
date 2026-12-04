/*
 * test/unit/bm25/analyze_fold_overflow.c - a text whose folding has more bytes than an int counts (bm25/analyze/scan.h, fold_len_check) is refused before its
 * buffer is made or a byte of it is read: the int length of the folding wrapped to a negative index of the buffer. A text at the limit and a short one fold.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/analyze/analyze.h"
#include "bm25/analyze/tables.h"
#include "core/cpu.h"

SiftCpu		sift_cpu;

static SiftAnalyzer *an;
static int	fold_len;
static char *folded;
static int	folded_len;

static void
fold(void *arg)
{
	folded_len = sift_analyze_fold(an, arg, fold_len, &folded);
}

int
main(void)
{
	static const char word[] = "ÀBÇ Déf";
	SiftAnalyzerConfig cfg = {.case_fold = true,.accent_fold = true};
	const int	limit = (PG_INT32_MAX - 1) / SIFT_FOLD_MAX_EXPAND;

	an = sift_analyzer_create(&cfg, CurrentMemoryContext);
	fold_len = sizeof(word) - 1;
	SIFT_CHECK(pgshim_try(fold, (void *) word));
	SIFT_CHECKF(folded_len == 7 && memcmp(folded, "abc def", 7) == 0, "folded to %.*s", folded_len, folded);
	for (int over = 1; over <= 3; over++)
	{
		fold_len = limit + over;
		SIFT_CHECK(!pgshim_try(fold, (void *) word));
		SIFT_CHECKF(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED, "sqlstate %d: %s", pgshim_sqlstate, pgshim_errmsg);
	}
	fold_len = PG_INT32_MAX;
	SIFT_CHECK(!pgshim_try(fold, (void *) word));
	SIFT_CHECK(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED);
	return sift_check_summary();
}

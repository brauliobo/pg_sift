/*
 * test/unit/col/skip/explicit_budget.c - explicit skip_index and sketches='kll(...)' survive auto-budget starvation, while auto-only columns stay bounded.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/point_dir.h"
#include "col/skip/build.c"

volatile sig_atomic_t InterruptPending = 0;

void
ProcessInterrupts(void)
{
}

void
appendStringInfoSpaces(StringInfo s, int n)
{
	while (n-- > 0)
		appendStringInfoChar(s, ' ');
}

SiftColIn
sift_colin_slice(const SiftColIn *c, int from)
{
	SiftColIn	s = *c;

	s.i = c->i ? c->i + from : NULL;
	s.s = c->s ? c->s + from : NULL;
	s.slen = c->slen ? c->slen + from : NULL;
	s.isnull = c->isnull ? c->isnull + from : NULL;
	return s;
}

static void
test_explicit_skip_survives_zero_auto_budget(void)
{
	enum { N = 4096 };
	const char **s = palloc(N * sizeof(char *));
	uint32	   *slen = palloc(N * sizeof(uint32));
	char	  (*buf)[32] = palloc(N * 32);
	int64	   *ids = palloc(N * sizeof(int64));
	bool	   *none = palloc0(N);
	SiftColIn	cols[2] = {{0}};
	uint8		decl[2] = {SIFT_SKIP_DECL_BLOOM, SIFT_SKIP_DECL_TRIGRAM};
	SiftRows	rows = {.nrows = N,.ncols = 2,.cols = cols};
	int			gstart[3] = {0, N / 2, N};
	SiftAuxBudget starved = {.cap = 0,.rem = 0,.d_total = 4000,.d_comp = 4000,.nrows = N,.ng = 2,.level = 1};
	SiftPartBuf out = {0};

	for (int r = 0; r < N; r++)
	{
		ids[r] = r * 17 + 3;
		snprintf(buf[r], 32, "metric_label_%06d", r);
		s[r] = buf[r];
		slen[r] = (uint32) strlen(buf[r]);
	}
	cols[0] = (SiftColIn) {.kind = SIFT_CELL_INT,.i = ids,.isnull = none,.hint = SIFT_CHINT_AUTO};
	cols[1] = (SiftColIn) {.kind = SIFT_CELL_STR,.s = s,.slen = slen,.isnull = none,.hint = SIFT_CHINT_AUTO};

	/* Auto-only under starved budget (cap=0, nrows < 16384) must skip building. */
	rows.skip_decl = NULL;
	SIFT_CHECKF(!sift_skip_build(&rows, gstart, 2, NULL, NULL, &starved, &out),
				"auto-only skip_build must respect starved auto-budget");
	sift_part_buf_free(&out);

	/* User-declared bloom + trigram must build even under cap=0 and nrows=4096. */
	out = (SiftPartBuf) {0};
	rows.skip_decl = decl;
	SIFT_CHECKF(sift_skip_build(&rows, gstart, 2, NULL, NULL, &starved, &out),
				"explicit skip_index must survive auto-budget starvation");
	if (out.len >= sizeof(SiftSkipIndexHeader))
	{
		const SiftSkipIndexHeader *h = (const SiftSkipIndexHeader *) out.data;
		const SiftSkipColDesc *d = (const SiftSkipColDesc *) (out.data + sizeof(*h));
		bool		has_bloom = false,
					has_trigram = false;

		for (uint32 i = 0; i < h->nentries; i++)
		{
			has_bloom |= d[i].col == 0 && d[i].kind == SIFT_SKIP_BLOOM_SB;
			has_trigram |= d[i].col == 1 && d[i].kind == SIFT_SKIP_TRIGRAM_SB;
		}
		SIFT_CHECKF(has_bloom, "explicit bloom entry must be written for col 0");
		SIFT_CHECKF(has_trigram, "explicit trigram entry must be written for col 1");
	}
	sift_part_buf_free(&out);

	/* Explicit KLL on level >= 1 survives auto-budget starvation; level 0 still returns 0. */
	SIFT_CHECKF(sift_aux_kll_explicit_k(&starved, 200) == 200, "explicit KLL must survive level=1 small-part auto budget");
	starved.level = 0;
	SIFT_CHECKF(sift_aux_kll_explicit_k(&starved, 200) == 0, "KLL on level=0 micro-part stays 0");

	pfree(s);
	pfree(slen);
	pfree(buf);
	pfree(ids);
	pfree(none);
}

static void
test_point_dir_enabled_for_sift_table(void)
{
	enum { N = SIFT_POINT_MIN_ROWS };
	int64	   *ids = palloc(N * sizeof(int64));
	int64	   *vals = palloc(N * sizeof(int64));
	bool	   *none = palloc0(N);
	SiftColIn	cols[2] = {{0}};
	SiftRows	rows = {.nrows = N,.ncols = 2,.cols = cols,.ncol_ids = 2};
	int			gstart[3] = {0, N / 2, N};
	StringInfoData out;

	for (int r = 0; r < N; r++)
	{
		ids[r] = r * 7919 + 1;
		vals[r] = r % 5;
	}
	cols[0] = (SiftColIn) {.kind = SIFT_CELL_INT,.i = ids,.isnull = none,.hint = SIFT_CHINT_AUTO};
	cols[1] = (SiftColIn) {.kind = SIFT_CELL_INT,.i = vals,.isnull = none,.hint = SIFT_CHINT_AUTO};
	initStringInfo(&out);
	SIFT_CHECKF(sift_point_dir_build(&rows, gstart, 2, (uint64) N * 200, &out),
				"SEC_POINT must build for sift_table (ncol_ids > 0)");
	pfree(out.data);
	pfree(ids);
	pfree(vals);
	pfree(none);
}

int
main(void)
{
	test_explicit_skip_survives_zero_auto_budget();
	test_point_dir_enabled_for_sift_table();
	return sift_check_summary();
}

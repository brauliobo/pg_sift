/*
 * test/unit/col/granule/dict_guard.c - col/granule/codes.c and vec.c on real granules: a code past the dictionary of the part (the dictionary is cut to one string) is the corruption error of
 * sift_granule_str_codes, sift_granule_point_str_codes and the SVEC_DICT32 vector, not a read past the strings; a column with no dictionary answers false and leaves nothing allocated.
 * sift_granule_dict_code, the check of the codes the readers of pre-aggregates take from cells and sets of distinct values, refuses a negative code and one at or past the dictionary.
 */
#include "postgres.h"

#include "col/compress.h"
#include "fixture.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

typedef struct Target
{
	const FxGranule *g;
	SiftGranuleView view;
	int			col;
} Target;

static uint32 codes[FX_ROWS];
static bool isnull[FX_ROWS];
static uint64 valid[SIFT_VEC_WORDS];
static _Alignas(SIFT_VEC_ALIGN) uint32 vec_data[FX_ROWS + SIFT_VEC_PAD / sizeof(uint32)];

static void
str_codes(void *arg)
{
	Target	   *t = arg;
	SiftGranuleDict d;

	SIFT_CHECK(sift_granule_str_codes(&t->view, t->col, codes, isnull, &d));
}

static void
point_str_codes(void *arg)
{
	Target	   *t = arg;
	SiftGranuleDict d;

	SIFT_CHECK(sift_granule_point_str_codes(&t->view, t->col, t->g->sel, t->g->nsel, codes, isnull, &d));
}

static void
vec_dict32(void *arg)
{
	Target	   *t = arg;
	SiftVec		dst = {.data = vec_data,.valid = valid,.type = SVEC_DICT32};
	const SiftVariantExcStream *exc;

	sift_granule_decode_vec(&t->view, t->col, 0, FX_ROWS, &dst, &exc);
}

/* A granule of the fixture whose column is coded by the dictionary of the part, with some code past the first string */
static Target
part_coded(const GranuleFixture *fx, const char *name)
{
	Target		t = {.col = granule_fixture_col(fx, name)};

	for (int g = 0; g < fx->ngranules && t.g == NULL; g++)
	{
		const FxRef *ref = &fx->g[g].ref[t.col];

		for (int r = 0; fx->g[g].cfg->part_codecs && ref->has_codes && r < ref->n && t.g == NULL; r++)
			if (!ref->isnull[r] && ref->codes[r] > 0)
				t.g = &fx->g[g];
	}
	SIFT_CHECK(t.g != NULL);
	t.view = t.g->view;
	return t;
}

static void
test_code_past_dict(const GranuleFixture *fx)
{
	static void (*const reads[]) (void *) = {str_codes, point_str_codes, vec_dict32};
	Target		t = part_coded(fx, "lang");
	SiftPartDicts cut = fx->dicts;

	cut.d = palloc(cut.n * sizeof(SiftPartDict));
	memcpy(cut.d, fx->dicts.d, cut.n * sizeof(SiftPartDict));
	for (int i = 0; i < cut.n; i++)
		if (cut.d[i].col == t.col && cut.d[i].kind == SIFT_DICT_KIND_STR)
			cut.d[i].n = 1;
	pgshim_keep();
	for (size_t i = 0; i < lengthof(reads); i++)
	{
		SIFT_CHECKF(pgshim_try(reads[i], &t), "read %zu of the whole dictionary: %s", i, pgshim_errmsg);
		pgshim_reset();
	}
	t.view.dicts = &cut;
	for (size_t i = 0; i < lengthof(reads); i++)
	{
		SIFT_CHECKF(!pgshim_try(reads[i], &t), "read %zu took a code past the dictionary", i);
		SIFT_CHECKF(strstr(pgshim_errmsg, "past its dictionary") != NULL, "read %zu: %s", i, pgshim_errmsg);
		pgshim_reset();
	}
	pfree(cut.d);
}

typedef struct Code
{
	int64		v;
	SiftGranuleDict d;
} Code;

static void
dict_code(void *arg)
{
	Code	   *c = arg;

	(void) sift_granule_dict_code(c->v, &c->d);
}

static void
test_dict_code(void)
{
	static const int64 bad[] = {-1, INT64_MIN, (int64) UINT32_MAX + 1, 5, 6, INT64_MAX};
	Code		c = {.v = 4,.d = {.n = 5}};

	SIFT_CHECKF(pgshim_try(dict_code, &c), "the last code: %s", pgshim_errmsg);
	for (size_t i = 0; i < lengthof(bad); i++)
	{
		bool		ok;

		c.v = bad[i];
		ok = pgshim_try(dict_code, &c);
		SIFT_CHECKF(!ok && pgshim_sqlstate == ERRCODE_DATA_CORRUPTED && strstr(pgshim_errmsg, "past its dictionary") != NULL, "code " INT64_FORMAT ": %s", c.v, ok ? "taken" : pgshim_errmsg);
		pgshim_reset();
	}
}

static void
test_no_dict_closes(const GranuleFixture *fx)
{
	int			col = granule_fixture_col(fx, "url");
	SiftGranuleDict d;
	size_t		live;

	pgshim_keep();
	live = pgshim_live_bytes();
	for (int g = 0; g < fx->ngranules; g++)
	{
		SIFT_CHECK(!fx->g[g].ref[col].has_codes);
		SIFT_CHECK(!sift_granule_str_codes(&fx->g[g].view, col, codes, isnull, &d));
		SIFT_CHECK(!sift_granule_point_str_codes(&fx->g[g].view, col, fx->g[g].sel, fx->g[g].nsel, codes, isnull, &d));
		SIFT_CHECKF(pgshim_live_bytes() == live, "granule %d: %zu bytes left of %zu", g, pgshim_live_bytes(), live);
	}
}

int
main(void)
{
	GranuleFixture *fx;

	granule_fixture_init();
	fx = granule_fixture_build(FX_CFGS, 1);
	pgshim_keep();
	test_code_past_dict(fx);
	test_dict_code();
	test_no_dict_closes(fx);
	granule_fixture_free(fx);
	sift_colz_thread_fini();
	return sift_check_summary();
}

/*
 * test/unit/col/granule/fsst_range.c - col/granule/dec_fsst.c decodes a run of the strings of a chunk coded by FSST in one call (sift_fsst_chunk_range): on real granules the run across a
 * checkpoint equals the strings the backend path decodes, and a checkpoint that does not follow the coded lengths (behind the first string of the run, past the end of the string before
 * it, or inside it) or a run past the strings of the chunk is the corruption error, not a decode of other bytes or a read past the codes.
 */
#include "postgres.h"

#include "col/compress.h"
#include "col/granule/filter.h"
#include "col/granule/int.h"
#include "fixture.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

enum { K0 = SIFT_FSST_CHECKPOINT_ROWS - 56, K1 = SIFT_FSST_CHECKPOINT_ROWS + 44, N = K1 - K0 };

typedef struct Run
{
	const SiftChunk *c;
	int			k0;
	int			k1;
} Run;

static GranuleFixture *fx;
static const char *out[N];
static uint32 len[N];

static void
decode_run(void *arg)
{
	const Run  *r = arg;

	sift_fsst_chunk_range(r->c, r->k0, r->k1, out, len, NULL);
}

/* The string of the k-th value of the column (its k-th nonnull row) as the backend path decodes it */
static const SiftStrCell *
nonnull_ref(const FxRef *ref, int k)
{
	for (int r = 0; r < ref->n; r++)
		if (!ref->isnull[r] && k-- == 0)
			return &ref->s[r];
	return NULL;
}

static void
check_run(const SiftChunk *c, const FxRef *ref)
{
	Run			r = {.c = c,.k0 = K0,.k1 = K1};

	SIFT_CHECKF(pgshim_try(decode_run, &r), "an intact run does not decode: %s", pgshim_errmsg);
	for (int k = 0; k < N; k++)
	{
		const SiftStrCell *s = nonnull_ref(ref, K0 + k);

		SIFT_CHECKF(len[k] == s->len && memcmp(out[k], s->p, s->len) == 0, "string %d of the run differs", K0 + k);
	}
}

static void
check_refused(const SiftChunk *c, int k0, int k1, const char *what, const char *msg)
{
	Run			r = {.c = c,.k0 = k0,.k1 = k1};

	SIFT_CHECKF(!pgshim_try(decode_run, &r), "%s decoded", what);
	SIFT_CHECKF(strstr(pgshim_errmsg, msg) != NULL, "%s: %s", what, pgshim_errmsg);
}

/* The chunk with its body copied, so that its checkpoint of the second frame can be damaged: false when it has no checkpoints */
static bool
test_chunk(SiftChunk *c, const FxRef *ref)
{
	char	   *body = palloc(c->body_len);
	SiftFsstChunk f;
	uint32	   *cp,
				good;
	const uint32 damaged[] = {0, 1, UINT32_MAX};

	memcpy(body, c->body, c->body_len);
	c->body = body;
	SIFT_CHECK(sift_fsst_chunk_open(c, &f));
	if (f.checkpoint == NULL)
	{
		sift_fsst_chunk_close(&f);
		pfree(body);
		return false;
	}
	cp = (uint32 *) (body + ((const char *) &f.checkpoint[1] - body));
	good = *cp;
	sift_fsst_chunk_close(&f);
	check_run(c, ref);
	for (size_t i = 0; i < lengthof(damaged); i++)
	{
		*cp = damaged[i] == 0 ? 0 : good + damaged[i];
		check_refused(c, K0, K1, "a run over a damaged checkpoint", "do not follow its coded lengths");
	}
	*cp = good;
	check_run(c, ref);
	check_refused(c, -1, K1, "a run before the first string", "are read of a chunk that holds");
	check_refused(c, K0, c->nnonnull + 1, "a run past the last string", "are read of a chunk that holds");
	pfree(body);
	return true;
}

int
main(void)
{
	static const char *const cols[] = {"title", "referer"};
	int			tested = 0;

	granule_fixture_init();
	fx = granule_fixture_build(FX_CFGS, 1);
	pgshim_keep();
	for (int g = 0; g < fx->ngranules; g++)
		for (size_t i = 0; i < lengthof(cols); i++)
		{
			const int	col = granule_fixture_col(fx, cols[i]);
			SiftChunk	c;

			sift_chunk_open(&fx->g[g].view, col + 1, &c);
			if (c.enc == SIFT_CENC_STR_FSST && c.nnonnull > K1)
				tested += test_chunk(&c, &fx->g[g].ref[col]);
			sift_chunk_close(&c);
		}
	SIFT_CHECKF(tested > 0, "the fixture has no chunk coded by FSST with checkpoints");
	granule_fixture_free(fx);
	sift_colz_thread_fini();
	return sift_check_summary();
}

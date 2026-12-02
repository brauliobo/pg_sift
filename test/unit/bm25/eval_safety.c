/*
 * test/unit/bm25/eval_safety.c - C6 (sift_seek_eq must not leak seek_limit on ereport(ERROR))
 * and T4-7 (phrase_prepare must sum term df across all segments, not stop after the first).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/eval/eval.c"

void
sift_codec_corrupt(const char *what)
{
	ereport(ERROR, (errcode(ERRCODE_DATA_CORRUPTED), errmsg("corrupt codec: %s", what)));
}

static bool fail_on_read;

static const uint8_t *
throwing_group_read(sift_cur *c, uint32_t off, uint32_t len)
{
	if (fail_on_read)
		ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("simulated cancel inside sift_seek_eq")));
	return c->gr.payload + off;
}

typedef struct SeekCtx
{
	sift_cur   *root;
	uint32_t	gid;
} SeekCtx;

static void
do_seek_eq(void *arg)
{
	SeekCtx    *ctx = arg;

	(void) sift_seek_eq(ctx->root, ctx->gid);
}

static void
check_seek_eq_error_no_leak(void *arg)
{
	sift_tid	tids[8];
	uint8_t    *blob;
	size_t		blen;
	sift_enc_opts opts = {.kind = SIFT_GROUPED, .ctype = SIFT_CT_BITMAP};
	sift_cur	ka, kb, cand, ka2, kb2, cand2;
	sift_cur   *kids[2] = {&ka, &kb},
			   *kids2[2] = {&ka2, &kb2};
	uint8_t    *bufa = palloc0(SIFT_CUR_BUF),
			   *bufb = palloc0(SIFT_CUR_BUF),
			   *bufc = palloc0(SIFT_CUR_BUF);
	SeekCtx		sctx = {.root = &cand, .gid = 0};
	int			found = 0;

	/* Postings in superblocks 0..7 */
	for (int i = 0; i < 8; i++)
		tids[i] = SIFT_TID((uint32_t) i * SIFT_GROUP_PAGES, 1);
	blen = sift_encode(tids, NULL, NULL, 8, &opts, NULL);
	blob = palloc0(blen + SIFT_KERN_PAD);
	sift_encode(tids, NULL, NULL, 8, &opts, blob);

	/* First AND cursor triggers ERROR inside sift_seek_eq at gid = 0 */
	sift_cur_grouped(&ka, blob, blen, bufa, throwing_group_read);
	ka.gr.payload = blob + SIFT_GROUPED_TABLE_BYTES(ka.gr.ng);
	sift_cur_blob(&kb, blob, blen, bufb);
	sift_cur_and(&cand, kids, 2, bufc);
	fail_on_read = true;
	SIFT_CHECKF(!pgshim_try(do_seek_eq, &sctx), "expected simulated error inside sift_seek_eq");
	fail_on_read = false;

	/* Subsequent normal AND cursor must still yield all 8 superblocks (0..7), not truncate at gid 0 */
	sift_cur_blob(&ka2, blob, blen, bufa);
	sift_cur_blob(&kb2, blob, blen, bufb);
	sift_cur_and(&cand2, kids2, 2, bufc);
	for (const sift_grp *g = sift_next(&cand2); g; g = sift_next(&cand2))
		found++;
	SIFT_CHECKF(found == 8, "leaked seek_limit truncated subsequent AND scan: got %d groups, expected 8", found);
}

static void
check_phrase_prepare_multiseg_df(void *arg)
{
	/*
	 * Two segments:
	 *   seg 0: leaf 0 df=1,   leaf 1 df=2
	 *   seg 1: leaf 0 df=500, leaf 1 df=1
	 * Total df: leaf 0 = 501, leaf 1 = 3 -> rarest term first must order [1, 0].
	 * Bug T4-7 stopped summing after seg 0, ordering [0, 1] instead.
	 */
	SiftPlan	p = {0};
	EvalLeaf	leaves[2] = {0};
	int			nt0[2] = {1, 1},
				nt1[2] = {1, 1};
	LeafTerm	t00 = {.info = {.df = 1, .flags = SIFT_TERM_POS}},
				t01 = {.info = {.df = 500, .flags = SIFT_TERM_POS}},
				t10 = {.info = {.df = 2, .flags = SIFT_TERM_POS}},
				t11 = {.info = {.df = 1, .flags = SIFT_TERM_POS}};
	LeafTerm   *ts0[2] = {&t00, &t01},
			   *ts1[2] = {&t10, &t11};
	int			ph_leaves[2] = {0, 1};
	PhraseCheck phr = {.nterms = 2, .leaf = ph_leaves, .required = true};

	leaves[0].nterms = nt0;
	leaves[0].terms = ts0;
	leaves[1].nterms = nt1;
	leaves[1].terms = ts1;

	p.mcxt = CurrentMemoryContext;
	p.nsegs = 2;
	p.nleaves = 2;
	p.leaves = leaves;
	p.nphr = 1;
	p.phr = &phr;

	phrase_prepare(&p);
	SIFT_CHECKF(phr.order[0] == 1 && phr.order[1] == 0,
				"expected phrase order [1, 0] (df 3 < 501), got [%d, %d]", phr.order[0], phr.order[1]);
}

int
main(void)
{
	sift_init();
	SIFT_CHECKF(pgshim_try(check_seek_eq_error_no_leak, NULL), "C6 test failed: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(check_phrase_prepare_multiseg_df, NULL), "T4-7 test failed: %s", pgshim_errmsg);
	pgshim_reset();
	return sift_check_summary();
}

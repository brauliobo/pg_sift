/*
 * test/unit/bm25/livestream_huge.c - the position records of the live postings a segment streams (bm25/livestream.c): the records a term holds until its
 * df is known grow with the huge allocation past 1 GB (a plain one failed with "invalid memory alloc request size", and the merge failed for good), and
 * those of a term whose df went first go to the sink once they pass a bound, not once a group of postings ends.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/livestream.c"

#define NPOST		64
#define REC_LEN		4096

static uint8 rec[REC_LEN];
static int	nsent;

uint64_t
sift_grp_count(const sift_grp *g)
{
	return NPOST;
}

uint64_t
sift_grp_count_mask(const sift_grp *g, const uint64_t mask[4])
{
	return NPOST;
}

uint32_t
sift_grp_tids(const sift_grp *g, const uint64_t *mask, sift_tid *out)
{
	for (int i = 0; i < NPOST; i++)
		out[i] = i + 1;
	return NPOST;
}

void
sift_post_group_tf(SiftPostingCursor *c, uint8 *tf)
{
	memset(tf, 1, NPOST);
}

const uint8 *
sift_post_pos_next(SiftPosReader *r, uint32 *len)
{
	*len = REC_LEN;
	return rec;
}

static void
postings(void *arg, const SiftKey *keys, const uint8 *tf, const uint16 *dl, const uint8 *pos, const uint32 *poslen, int n)
{
	nsent += n;
}

static const SiftSegSink sink = {.postings = postings};
static Stream s;
static StreamWork work;
static SBDocs docs = {.bits = 8,.slots = {.start = {0, NPOST}}};
static sift_grp g = {.pages = {1}};

static void
group(void *arg)
{
	stream_group_tf(&s, NULL, &g);
	stream_slice_add(&s, &g, &docs, 0, 0, 0, (SiftPosReader *) rec);
}

/* A stream whose one SB has NPOST docs on its first page, each of dl 1 */
static void
stream_init(void)
{
	static uint8 dl[NPOST];

	for (int i = 0; i < NPOST; i++)
		dl[i] = 1;
	docs.dl = dl;
	work = (StreamWork) {.cxt = CurrentMemoryContext};
	s = (Stream) {.sink = &sink, .field = -1, .w = &work};
	nsent = 0;
}

static void
check_grow(void)
{
	stream_init();
	s.poslen = work.poscap = MaxAllocSize / 2 + 1;
	work.pos = palloc(work.poscap);
	SIFT_CHECKF(pgshim_try(group, NULL), "the records of a term grown past %zu bytes failed: %s", work.poscap, pgshim_errmsg);
	SIFT_CHECKF(s.n == NPOST && s.poslen == MaxAllocSize / 2 + 1 + NPOST * REC_LEN, "%u postings in %zu bytes", s.n, s.poslen);
}

static void
check_flush(void)
{
	stream_init();
	s.streaming = true;
	SIFT_CHECKF(pgshim_try(group, NULL), "the group failed: %s", pgshim_errmsg);
	SIFT_CHECKF(nsent > 0 && nsent + s.n == NPOST, "%d postings of %d went before the group ended", nsent, NPOST);
	SIFT_CHECKF(work.poscap <= 2 * STREAM_POS_KEEP, "%zu bytes held for postings of %d bytes of records", work.poscap, REC_LEN);
}

int
main(void)
{
	check_grow();
	check_flush();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
const char * sift_chunk_check(const uint8_t *chunk, uint32_t len) { pgshim_unreached("sift_chunk_check"); }
uint32_t sift_chunk_count(const uint8_t *chunk) { pgshim_unreached("sift_chunk_count"); }
uint32_t sift_chunk_offsets(const uint8_t *chunk, const uint64_t pagesel[4], uint64_t *offmasks) { pgshim_unreached("sift_chunk_offsets"); }
void sift_chunk_pagemask(const uint8_t *chunk, uint64_t pagemask[4]) { pgshim_unreached("sift_chunk_pagemask"); }
uint32_t sift_chunk_width(const uint8_t *chunk) { pgshim_unreached("sift_chunk_width"); }
bool sift_segcache_get(const SiftStreamReader *sr, int kind, uint64 id, Size size, MemoryContext mcxt, void **obj, void **handle) { pgshim_unreached("sift_segcache_get"); }
void sift_segcache_ready(void *handle) { pgshim_unreached("sift_segcache_ready"); }
void sift_store_check_page(Relation index, Buffer buf, SiftPageType type, uint64 gen) { pgshim_unreached("sift_store_check_page"); }

/*
 * test/unit/col/f2/gbuf_dv_pin.c - the deletion vector of a part pin that holders share (col/f2/gbuf/dv.c): a granule of the vector one holder reads stays readable when another
 * holder reloads it (AddressSanitizer finds a read of a vector that was freed), a holder that opens the pin with an older descriptor leaves the newer vector in place, and a pin
 * with one holder frees the vector a reload replaces at once.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/del/delvec.h"

/* A context of a vector: the vector read into it and the contexts adopted under it, freed with it */
typedef struct TestCx
{
	SiftDv	   *dv;
	struct TestCx *child;
} TestCx;

#define sift_cache_create_context_in(parent, name)	test_cx_create()
#define sift_cache_delete_context(cx)				test_cx_delete(cx)
#define sift_cache_adopt_in(cx, parent)				test_cx_adopt(cx, parent)

static MemoryContext test_cx_create(void);
static void test_cx_delete(MemoryContext cx);
static void test_cx_adopt(MemoryContext cx, MemoryContext parent);

#include "col/f2/gbuf/dv.c"

static int	live_cxs;
static uint32 stream_len = 64;

static MemoryContext
test_cx_create(void)
{
	live_cxs++;
	return (MemoryContext) calloc(1, sizeof(TestCx));
}

/* The part pin context stands for the cache: what it adopts is the pin's, not a test context */
#define PIN_CX ((MemoryContext) 1)

static void
test_cx_delete(MemoryContext cx)
{
	TestCx	   *t = (TestCx *) cx;

	if (t == NULL)
		return;
	test_cx_delete((MemoryContext) t->child);
	if (t->dv != NULL)
		free(t->dv->gran);
	free(t->dv);
	free(t);
	live_cxs--;
}

static void
test_cx_adopt(MemoryContext cx, MemoryContext parent)
{
	TestCx	   *p = (TestCx *) parent;

	if (parent == PIN_CX)
		return;
	while (p->child != NULL)
		p = p->child;
	p->child = (TestCx *) cx;
}

SiftDv *
sift_dv_read_stream(Relation rel, const SiftPartDesc *desc, uint32 part_id, const uint16 *granule_rows, uint32 *len)
{
	TestCx	   *cx = (TestCx *) CurrentMemoryContext;
	SiftDv	   *dv = calloc(1, sizeof(SiftDv));

	dv->dv_gen = desc->dv_gen;
	dv->ngranules = 1;
	dv->gran = calloc(1, sizeof(SiftDvGran));
	dv->gran[0].granule_rows = granule_rows[0];
	dv->gran[0].ndead = (int) desc->ndead;
	cx->dv = dv;
	*len = stream_len;
	return dv;
}

uint32
sift_dv_stream_len(Relation rel, BlockNumber dv_blk)
{
	return stream_len;
}

bool
sift_dv_read_coverage(Relation rel, const SiftPartDesc *d, uint64 **bits_out, uint32 *nwords_out, uint32 *stream_len_out)
{
	return false;
}

const SiftDvGran *
sift_dv_granule(const SiftDv *dv, uint32 g)
{
	return g < dv->ngranules ? &dv->gran[g] : NULL;
}

static SiftPart part = {.hdr = {.ngranules = 1}};
static SiftGranuleDesc gdir = {.nrows = 100};

static SiftPartDesc
desc_of(uint64 dv_gen, BlockNumber dv_blk, uint64 ndead)
{
	return (SiftPartDesc) {.dv_gen = dv_gen,.dv_blk = dv_blk,.dv_nblocks = dv_blk == InvalidBlockNumber ? 0 : 1,.ndead = ndead};
}

static SiftF2PartPin
pin_new(void)
{
	return (SiftF2PartPin) {.cx = PIN_CX,.part = &part,.gdir = &gdir,.uncached = true,.dv_blk = InvalidBlockNumber,.desc = desc_of(0, InvalidBlockNumber, 0)};
}

/* What sift_f2_pin_open does for a pin the cache holds, and sift_f2_pin_release for its vectors */
static void
pin_open(SiftF2PartPin *pin, SiftPartDesc d)
{
	pin->refcnt++;
	sift_f2_pin_take_desc(pin, &d);
}

static void
pin_release(SiftF2PartPin *pin)
{
	if (--pin->refcnt > 0)
		return;
	sift_cache_delete_context(pin->dv_old);
	sift_cache_delete_context(pin->dv_cx);
	pin->dv_old = pin->dv_cx = NULL;
}

/* A holder reads a granule of the vector, another one reloads it: the first still reads the granule it holds */
static void
test_reload_keeps_held_granule(void)
{
	SiftF2PartPin pin = pin_new();
	const SiftDvGran *held;

	pin_open(&pin, desc_of(1, 10, 3));
	held = sift_f2_pin_dv_granule(NULL, &pin, 0);
	SIFT_CHECK(held != NULL && held->ndead == 3);
	pin_open(&pin, desc_of(2, 11, 5));
	SIFT_CHECK(sift_f2_pin_dv_granule(NULL, &pin, 0)->ndead == 5);
	SIFT_CHECKF(held->ndead == 3 && held->granule_rows == 100, "the granule a holder reads changed under a reload");
	pin_release(&pin);
	SIFT_CHECKF(held->ndead == 3, "the replaced vector went before its last holder let go");
	pin_release(&pin);
	SIFT_CHECKF(live_cxs == 0, "%d vector contexts outlive the pin", live_cxs);
}

/* A holder of an older snapshot opens the shared pin with the descriptor before the delete: the newer vector stays, as its entries are judged by each snapshot */
static void
test_older_desc_keeps_newer_vector(void)
{
	SiftF2PartPin pin = pin_new();
	const SiftDv *dv;

	pin_open(&pin, desc_of(2, 11, 4));
	dv = sift_f2_pin_dv(NULL, &pin);
	SIFT_CHECK(dv != NULL);
	pin_open(&pin, desc_of(0, InvalidBlockNumber, 0));
	SIFT_CHECKF(pin.desc.dv_gen == 2 && pin.desc.dv_blk == 11, "the shared pin went back to vector %llu at block %u",
				(unsigned long long) pin.desc.dv_gen, pin.desc.dv_blk);
	SIFT_CHECKF(sift_f2_pin_dv(NULL, &pin) == dv, "the newer holder reads no deletion vector: its deleted rows are live");
	pin_open(&pin, desc_of(2, 11, 6));
	pin.dv_blk = 11;
	SIFT_CHECKF(pin.desc.ndead == 6, "a descriptor with more dead rows of the same vector is not taken");
	pin_release(&pin);
	pin_release(&pin);
	pin_release(&pin);
	SIFT_CHECKF(live_cxs == 0, "%d vector contexts outlive the pin", live_cxs);
}

/* The only holder reloads: the vector it replaces goes at once, none waits under dv_old */
static void
test_single_holder_frees_replaced(void)
{
	SiftF2PartPin pin = pin_new();

	pin_open(&pin, desc_of(1, 10, 1));
	(void) sift_f2_pin_dv(NULL, &pin);
	sift_f2_pin_take_desc(&pin, &(SiftPartDesc) {.dv_gen = 2,.dv_blk = 12,.dv_nblocks = 1,.ndead = 2});
	(void) sift_f2_pin_dv(NULL, &pin);
	SIFT_CHECKF(pin.dv_old == NULL && live_cxs == 1, "a pin with one holder keeps %d vector contexts", live_cxs);
	pin_release(&pin);
	SIFT_CHECK(live_cxs == 0);
}

int
main(void)
{
	test_reload_keeps_held_granule();
	test_older_desc_keeps_newer_vector();
	test_single_holder_frees_replaced();
	return sift_check_summary();
}

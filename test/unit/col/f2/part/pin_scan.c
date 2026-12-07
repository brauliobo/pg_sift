/*
 * test/unit/col/f2/part/pin_scan.c - a section read that a cancel cuts leaves no cache of the part pointing at bytes it did not read: the zones of a leaf of a pin
 * (col/f2/part/pin_scan.c), the _tid ends and the time stride offsets of a part (col/granule/part/read.c) are kept once read, so the read after the cancel reads them.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "col/f2/part/pin_scan.c"
#include "col/granule/tstride.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#define NG			4
#define NCOLS		2
#define TID_OFF		0
#define STRIDE_OFF	64
#define ZONES_OFF	256

static char stream[1024];
static int	reads_to_cancel;

void
sift_tier_host_read(Relation rel, struct SiftTierRemote *remote, uint64 off, uint64 len, void *dst)
{
	if (reads_to_cancel > 0 && --reads_to_cancel == 0)
		ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("canceling statement due to statement timeout")));
	memcpy(dst, stream + off, len);
}

MemoryContext
GetMemoryChunkContext(void *pointer)
{
	return CurrentMemoryContext;
}

void
sift_cache_resync_context(MemoryContext cx)
{
	(void) cx;
}

bool
sift_cache_commit(void)
{
	return true;
}

void
sift_f2_pin_uncache(SiftF2PartPin *pin)
{
	pin->uncached = true;
}

static SiftPart *
part_new(void)
{
	SiftPart   *part = palloc0(sizeof(SiftPart));
	const Size	stride_len = MAXALIGN(sizeof(SiftTStrideHeader) + (NG + 1) * sizeof(uint32)) + NG * sizeof(SiftTimeStride);
	SiftTStrideHeader h = {.ngranules = NG,.total_strides = NG};
	uint32	   *tid_end = (uint32 *) (stream + TID_OFF);
	uint32	   *stride_at = (uint32 *) (stream + STRIDE_OFF + sizeof(h));
	SiftTimeStride *strides = (SiftTimeStride *) (stream + STRIDE_OFF + MAXALIGN(sizeof(h) + (NG + 1) * sizeof(uint32)));

	for (size_t i = 0; i < sizeof(stream); i++)
		stream[i] = (char) (i * 7 + 1);
	memcpy(stream + STRIDE_OFF, &h, sizeof(h));
	for (uint32 g = 0; g < NG; g++)
	{
		tid_end[g] = 100 * (g + 1);
		stride_at[g] = g;
		strides[g] = (SiftTimeStride) {.time_min = 10 * g,.time_max = 10 * g + 9};
	}
	stride_at[NG] = NG;
	part->hdr.ngranules = NG;
	part->hdr.ncols = NCOLS;
	part->hdr.nsec = 3;
	part->hdr.stream_bytes = sizeof(stream);
	part->remote = (struct SiftTierRemote *) part;
	part->secdir = palloc(3 * sizeof(SiftSecDirEntry));
	part->secdir[0] = (SiftSecDirEntry) {.tag = SEC_TID_OFFSETS,.off = TID_OFF,.len = NG * sizeof(uint32)};
	part->secdir[1] = (SiftSecDirEntry) {.tag = SEC_GRANULE_TSTRIDE,.off = STRIDE_OFF,.len = stride_len};
	part->secdir[2] = (SiftSecDirEntry) {.tag = SEC_ZONES,.off = ZONES_OFF,.len = NCOLS * NG * sizeof(SiftZone)};
	return part;
}

static SiftF2PartPin pin;
static const void *got;
static int	nstrides;

static void
read_zones(void *arg)
{
	got = sift_f2_pin_zones(NULL, &pin, 1);
}

static void
read_tid_ends(void *arg)
{
	got = sift_part_tid_ends(NULL, pin.part);
}

static void
read_strides(void *arg)
{
	got = sift_part_read_tstride(NULL, pin.part, 2, &nstrides);
}

/* fn fails when its first read (or its second) is cancelled; then the same read answers the bytes of the section */
static void
check_after_cancel(void (*fn) (void *), int cancel_at, const char *what)
{
	reads_to_cancel = cancel_at;
	SIFT_CHECKF(!pgshim_try(fn, NULL), "%s: the cancelled read fails", what);
	reads_to_cancel = 0;
	got = NULL;
	SIFT_CHECKF(pgshim_try(fn, NULL) && got != NULL, "%s: the read after the cancel answers: %s", what, pgshim_errmsg);
}

int
main(void)
{
	pin = (SiftF2PartPin) {.cx = CurrentMemoryContext,.part = part_new()};

	check_after_cancel(read_zones, 1, "zones of a leaf");
	SIFT_CHECKF(memcmp(got, stream + ZONES_OFF + NG * sizeof(SiftZone), NG * sizeof(SiftZone)) == 0, "the zones of the leaf are those of the section");

	check_after_cancel(read_tid_ends, 1, "_tid ends");
	SIFT_CHECKF(memcmp(got, stream + TID_OFF, NG * sizeof(uint32)) == 0, "the _tid ends are those of the section");

	check_after_cancel(read_strides, 2, "time stride offsets");
	SIFT_CHECKF(nstrides == 1 && ((const SiftTimeStride *) got)->time_min == 20 && ((const SiftTimeStride *) got)->time_max == 29,
				"granule 2 has its one stride (%d)", nstrides);
	return sift_check_summary();
}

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
static int	resyncs;
static int	commits;
static bool cache_fits = true;
static SiftF2PartPin pin;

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
	SIFT_CHECK(cx == pin.cx);
	resyncs++;
}

bool
sift_cache_commit(void)
{
	commits++;
	return cache_fits;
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

static int dyn_part;

SiftDynPart *
sift_dyn_deserialize(const void *buf, uint64 len)
{
	SIFT_CHECK(CurrentMemoryContext == pin.cx);
	return (SiftDynPart *) &dyn_part;
}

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

static void
check_pin_growth(void)
{
	SiftVariantExcSummary exc = {.granule = 0,.col = 0};

	pin.part->hdr.version = SIFT_PARTHDR_VERSION_2_1;
	pin.exc = &exc;
	pin.nexc = 1;
	resyncs = commits = 0;
	cache_fits = false;
	SIFT_CHECK(sift_f2_exc_blocks_pred(NULL, &pin, pin.part, NULL, NULL, &exc, 1, 0, 0));
	SIFT_CHECKF(pin.exc_class != NULL && resyncs == 1 && commits == 1 && pin.uncached, "exception classification growth is refused when the cache is full");
	SIFT_CHECK(sift_f2_exc_blocks_pred(NULL, &pin, pin.part, NULL, NULL, &exc, 1, 0, 0));
	SIFT_CHECKF(resyncs == 1 && commits == 1, "a cached lookup does not charge growth again");
	pfree(pin.exc_class);

	pin.uncached = false;
	pin.cx = (MemoryContext) 2;
	pin.part->hdr.nsec = 1;
	pin.part->inline_payload = stream;
	pin.part->secdir[0] = (SiftSecDirEntry) {.tag = SEC_DYN_JSONB,.flags = SIFT_SEC_FLAG_INLINE | SIFT_SEC_FLAG_NO_CRC,.len = 1};
	resyncs = commits = 0;
	SIFT_CHECK(sift_f2_pin_dyn(NULL, &pin) == (SiftDynPart *) &dyn_part);
	SIFT_CHECK(CurrentMemoryContext != pin.cx);
	SIFT_CHECKF(resyncs == 1 && commits == 1 && pin.uncached, "dynamic JSONB growth is refused when the cache is full");
	SIFT_CHECK(sift_f2_pin_dyn(NULL, &pin) == (SiftDynPart *) &dyn_part);
	SIFT_CHECKF(resyncs == 1 && commits == 1, "a cached lookup does not charge growth again");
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
	check_pin_growth();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
Buffer sift_blk_read(Relation rel, BlockNumber blk, int lockmode) { pgshim_unreached("sift_blk_read"); }
uint32 sift_crc32c(const void *data, Size len) { pgshim_unreached("sift_crc32c"); }
void sift_exc_reader_close(SiftExcReader *er) { pgshim_unreached("sift_exc_reader_close"); }
void sift_exc_reader_open(const SiftGranuleView *v, int col, SiftExcReader *er) { pgshim_unreached("sift_exc_reader_open"); }
SiftGranuleView sift_granule_open_part(Relation rel, const SiftPart *part, const char *rec, uint32 len, const SiftGranuleDesc *desc) { pgshim_unreached("sift_granule_open_part"); }
void sift_index_ident(void) { pgshim_unreached("sift_index_ident"); }
void sift_ios_begin_range(SiftExtentReadStream *ios, Relation rel, const SiftExtent *extents, const uint64 *pagestart, uint32 nextents, uint64 first_lpage, uint64 end_lpage, SiftPageType expect_type, uint64 expect_gen, uint32 expect_part_id, SiftIoMode mode) { pgshim_unreached("sift_ios_begin_range"); }
void sift_ios_end(SiftExtentReadStream *ios) { pgshim_unreached("sift_ios_end"); }
void sift_ios_exec_slices(Relation rel, const SiftBlockReq *reqs, uint32 nreqs, const SiftCopySlice *slices, char *dst_base, SiftPageType expect_type, uint64 expect_gen, uint32 expect_part_id, SiftIoMode mode) { pgshim_unreached("sift_ios_exec_slices"); }
Buffer sift_ios_next(SiftExtentReadStream *ios, SiftIoBufMeta *meta) { pgshim_unreached("sift_ios_next"); }
void sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id) { pgshim_unreached("sift_page_expect"); }
char * sift_part_blocked_decompress_all(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, SiftSecBlockDir *dir, MemoryContext cx, uint64 *len) { pgshim_unreached("sift_part_blocked_decompress_all"); }
SiftSecBlockDir * sift_part_blocked_dir_open(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, MemoryContext cx) { pgshim_unreached("sift_part_blocked_dir_open"); }
void sift_part_blocked_read_slice(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, SiftSecBlockDir *dir, uint64 off, uint64 len, void *dst) { pgshim_unreached("sift_part_blocked_read_slice"); }
char * sift_part_decompress_section(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, const char *stored, MemoryContext cx, uint64 *len) { pgshim_unreached("sift_part_decompress_section"); }
void sift_tier_host_read_ranges(Relation rel, struct SiftTierRemote *remote, const struct SiftByteRange *ranges, int n, char *dst_base) { pgshim_unreached("sift_tier_host_read_ranges"); }
void sift_wide_read_bytes(void) { pgshim_unreached("sift_wide_read_bytes"); }
void sift_wide_read_ranges(void) { pgshim_unreached("sift_wide_read_ranges"); }

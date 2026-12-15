/*
 * test/unit/col/f2/tier_guard.c - which parts the tiering moves to the object store (col/f2/tier/tier.c): a settled part whose newest value of the time column of the slot is older than the cutoff.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "col/f2/tier/hash.c"
#include "col/f2/tier/obj.c"
#include "col/f2/tier/tier.c"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];

SiftTierStatus
sift_tier_fail(SiftTierErr *err, SiftTierStatus code, const char *fmt, ...)
{
	va_list		ap;

	err->code = code;
	va_start(ap, fmt);
	vsnprintf(err->msg, sizeof(err->msg), fmt, ap);
	va_end(ap);
	return code;
}

bool
sift_tier_key_ok(const char *key)
{
	return key != NULL && key[0] != '\0';
}

SiftTierStatus
sift_tier_cache_read(SiftTierCache *c, SiftTierBackend *be, const char *key, const SiftTierPartRef *ref, uint64 off, uint64 len, void *dst, SiftTierErr *err)
{
	return be->ops->get(be, key, off, len, dst, err);
}

SiftTierStatus
sift_tier_cache_read_staged(SiftTierCache *c, SiftTierBackend *be, const char *key, const SiftTierPartRef *ref, uint64 off, uint64 len, void *dst, SiftTierReadStage *stage, SiftTierErr *err)
{
	if (stage != NULL)
		memset(stage, 0, sizeof(*stage));
	return be->ops->get(be, key, off, len, dst, err);
}

SiftTierStatus
sift_tier_cache_read_batch_staged(SiftTierCache *c, SiftTierBackend *be, const char *key, const SiftTierPartRef *ref, const SiftTierReadReq *reqs, int nreqs, SiftTierReadStage *stage, SiftTierErr *err)
{
	if (stage != NULL)
		memset(stage, 0, sizeof(*stage));
	for (int i = 0; i < nreqs; i++)
	{
		SiftTierStatus st = be->ops->get(be, key, reqs[i].off, reqs[i].len, reqs[i].dst, err);

		if (st != SIFT_TIER_OK)
			return st;
	}
	return SIFT_TIER_OK;
}

void
sift_tier_cache_stage_commit(SiftTierCache *c, const SiftTierPartRef *ref, SiftTierReadStage *stage)
{
}

void
sift_tier_cache_stage_abort(SiftTierCache *c, const SiftTierPartRef *ref, SiftTierReadStage *stage, uint64 off, uint64 len)
{
}

uint64
sift_tier_cache_slot_gen(SiftTierCache *c, const SiftTierPartRef *ref, uint64 off, uint64 len)
{
	return 0;
}

void
sift_tier_cache_forget(SiftTierCache *c, const SiftTierPartRef *ref, uint64 off, uint64 len)
{
}

typedef struct MemStore
{
	SiftTierBackend base;
	uint8	   *data;
	uint64		len;
	int			put_calls;
	int			multipart_calls;
} MemStore;

static SiftTierStatus
mem_put(SiftTierBackend *be, const char *key, const SiftTierSrc *src, const char *sha256_hex, SiftTierObjInfo *info, SiftTierErr *err)
{
	MemStore   *m = (MemStore *) be;

	m->put_calls++;
	m->len = src->len;
	m->data = palloc(m->len);
	src->read(src->arg, 0, m->len, m->data);
	info->len = m->len;
	snprintf(info->etag, sizeof(info->etag), "put1");
	return SIFT_TIER_OK;
}

static SiftTierStatus
mem_multipart(SiftTierBackend *be, const char *key, const SiftTierSrc *src, uint32 *crc, uint8 sha[SIFT_SHA256_LEN], SiftTierObjInfo *info, SiftTierErr *err)
{
	MemStore   *m = (MemStore *) be;
	SiftSha256	c;

	m->multipart_calls++;
	m->len = src->len;
	m->data = palloc(m->len);
	src->read(src->arg, 0, m->len, m->data);
	*crc = sift_tier_crc32c_extend(0, m->data, m->len);
	sift_sha256_init(&c);
	sift_sha256_update(&c, m->data, m->len);
	sift_sha256_final(&c, sha);
	info->len = m->len;
	snprintf(info->etag, sizeof(info->etag), "mp1");
	return SIFT_TIER_OK;
}

static SiftTierStatus
mem_head(SiftTierBackend *be, const char *key, SiftTierObjInfo *info, SiftTierErr *err)
{
	MemStore   *m = (MemStore *) be;

	info->len = m->len;
	snprintf(info->etag, sizeof(info->etag), m->multipart_calls ? "mp1" : "put1");
	return SIFT_TIER_OK;
}

static SiftTierStatus
mem_get(SiftTierBackend *be, const char *key, uint64 off, uint64 len, void *dst, SiftTierErr *err)
{
	MemStore   *m = (MemStore *) be;

	if (off + len > m->len)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "short object");
	memcpy(dst, m->data + off, len);
	return SIFT_TIER_OK;
}

static const SiftTierBackendOps mem_ops = {.put = mem_put,.head = mem_head,.get = mem_get,.multipart = mem_multipart};

static void
read_pattern(void *arg, uint64 off, uint64 n, void *dst)
{
	uint8	   *out = dst;

	for (uint64 i = 0; i < n; i++)
		out[i] = (uint8) (((off + i) * 131 + 17) & 0xff);
}

enum { CUTOFF = 1000 };

static SiftPartDesc
cold_part(int slot)
{
	SiftPartDesc d = {.level = 2,.flags = SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_HAS_TIME(slot),
	.dv_blk = InvalidBlockNumber,.header_blk = 7};

	d.time_min[slot] = 10;
	d.time_max[slot] = CUTOFF - 1;
	return d;
}

static void
test_only_cold_settled_parts_are_eligible(void)
{
	for (int slot = 0; slot < 2; slot++)
	{
		SiftPartDesc d = cold_part(slot);

		SIFT_CHECKF(sift_tier_part_eligible(&d, slot, CUTOFF), "a settled part older than the cutoff of slot %d is eligible", slot);
		d.time_max[slot] = CUTOFF;
		SIFT_CHECKF(!sift_tier_part_eligible(&d, slot, CUTOFF), "a part with a row at the cutoff is not eligible on slot %d", slot);
		d = cold_part(slot);
		d.dv_blk = 3;
		SIFT_CHECKF(!sift_tier_part_eligible(&d, slot, CUTOFF), "a part with a deletion vector is not eligible on slot %d", slot);
		d = cold_part(slot);
		d.time_min[slot] = PG_INT64_MAX;
		d.time_max[slot] = PG_INT64_MIN;
		SIFT_CHECKF(!sift_tier_part_eligible(&d, slot, CUTOFF), "a part whose time column is all null is not eligible on slot %d", slot);
	}
}

static void
test_multipart_computes_range_and_table_crcs(void)
{
	MemStore	store = {.base = {.ops = &mem_ops,.is_local = false}};
	uint8		image[64];
	SiftRemoteRange ranges[2] = {{.col = 0,.granule = 0,.off = 0,.len = 128}, {.col = 1,.granule = 0,.off = 128,.len = 128}};
	SiftTierPartSrc part = {.part_gen = 7,.part_id = 1,.image = image,.image_len = sizeof(image),.stream_len = 256,
	.read_stream = read_pattern,.ranges = ranges,.nranges = 2};
	SiftTierPartRef ref;
	SiftTierErr err = {0};
	SiftRemotePartHeader hdr;
	SiftRemoteRange *got_ranges = NULL;
	SiftTierVia via = {.be = &store.base};
	SiftTierRemote *remote = NULL;
	uint8		got[256];

	memset(image, 0x5a, sizeof(image));
	sift_limit_eff[SIFT_LIM_tier_single_put_max] = 64;
	SIFT_CHECKF(sift_tier_upload(&store.base, "r0000000000000001/n1-p1-g7.siftpart", &part, 1, 1000, &ref, &err) == SIFT_TIER_OK,
				"multipart upload succeeds: %s", err.msg);
	SIFT_CHECKF(store.multipart_calls == 1 && store.put_calls == 0, "multipart path used");
	SIFT_CHECKF(sift_tier_obj_parse_header(store.data, &hdr, &err) == SIFT_TIER_OK, "header parses: %s", err.msg);
	SIFT_CHECKF(sift_tier_obj_parse_tail(&hdr, store.data + hdr.footer_off, &got_ranges, &err) == SIFT_TIER_OK,
				"tail table_crc32c valid: %s", err.msg);
	SIFT_CHECKF(got_ranges[0].crc32c != 0 && got_ranges[1].crc32c != 0, "range CRCs populated");
	SIFT_CHECKF(sift_tier_remote_open(&via, "r0000000000000001/n1-p1-g7.siftpart", &ref, &remote, &err) == SIFT_TIER_OK,
				"remote open succeeds: %s", err.msg);
	SIFT_CHECKF(sift_tier_remote_read(&via, remote, 0, sizeof(got), got, &err) == SIFT_TIER_OK,
				"remote read verifies range CRCs: %s", err.msg);
	sift_tier_remote_close(remote);
	pfree(got_ranges);
	pfree(store.data);
}

static void
test_check_stored_rejects_zero_crc_tail(void)
{
	MemStore	store = {.base = {.ops = &mem_ops,.is_local = false}};
	uint8		image[64];
	SiftRemoteRange ranges[1] = {{.col = 0,.granule = 0,.off = 0,.len = 128}};
	SiftTierPartSrc part = {.part_gen = 8,.part_id = 1,.image = image,.image_len = sizeof(image),.stream_len = 128,
	.read_stream = read_pattern,.ranges = ranges,.nranges = 1};
	SiftTierObj obj;
	SiftTierObjInfo info = {0};
	SiftTierErr err = {0};
	uint8		sha[SIFT_SHA256_LEN] = {0};

	memset(image, 0x3c, sizeof(image));
	SIFT_CHECK(sift_tier_obj_build(&obj, &part, &err) == SIFT_TIER_OK);
	store.len = obj.src.len;
	store.data = palloc(store.len);
	obj.src.read(obj.src.arg, 0, store.len, store.data);
	memset(obj.tail, 0, obj.tail_len);
	memset(store.data + obj.hdr.footer_off, 0, obj.tail_len);
	store.multipart_calls = 1;
	snprintf(info.etag, sizeof(info.etag), "mp1");
	SIFT_CHECKF(check_stored(&store.base, "k", &obj, &info, 0, sha, &err) == SIFT_TIER_E_CORRUPT,
				"check_stored rejects zero-CRC tail (got %d: %s)", err.code, err.msg);
	sift_tier_obj_free(&obj);
	pfree(store.data);
}

/* A tail of one range: the table and a footer whose checksum holds, so that only the range decides */
static SiftTierStatus
parse_one_range(uint64 off, uint32 len, uint64 stream_len)
{
	SiftRemotePartHeader hdr = {.nranges = 1,.stream_len = stream_len};
	struct
	{
		SiftRemoteRange r;
		SiftRemoteFooter f;
	}			tail = {.r = {.off = off,.len = len}};
	SiftRemoteRange *ranges = NULL;
	SiftTierErr err = {0};
	SiftTierStatus st;

	tail.f = (SiftRemoteFooter) {.magic = SIFT_REMOTE_FOOTER_MAGIC,.nranges = 1,.table_crc32c = sift_tier_crc32c_extend(0, &tail.r, sizeof(tail.r))};
	st = sift_tier_obj_parse_tail(&hdr, &tail, &ranges, &err);
	if (ranges != NULL)
		pfree(ranges);
	return st;
}

static void
test_tail_ranges_stay_in_the_stream(void)
{
	SIFT_CHECK(sift_range_within(0, 0, 0) && sift_range_within(10, 90, 100) && !sift_range_within(10, 91, 100));
	SIFT_CHECK(!sift_range_within(PG_UINT64_MAX - 10, 100, 1000) && !sift_range_within(1001, 0, 1000));
	SIFT_CHECKF(parse_one_range(0, 1000, 1000) == SIFT_TIER_OK, "a range that ends at the end of the stream parses");
	SIFT_CHECKF(parse_one_range(PG_UINT64_MAX - 10, 100, 1000) == SIFT_TIER_E_CORRUPT, "a range whose end wraps past 2^64 is damage");
	SIFT_CHECKF(parse_one_range(0, SIFT_TIER_MAX_RUN_BYTES + 1, UINT64CONST(1) << 32) == SIFT_TIER_E_CORRUPT, "a range longer than a read run is damage");
}

/* A header whose checksum holds, so that only its lengths decide */
static SiftTierStatus
parse_lengths(uint32 header_len, uint64 stream_len, uint64 footer_off, uint64 total_len)
{
	SiftRemotePartHeader hdr = {.magic = SIFT_REMOTE_PART_MAGIC,.version = SIFT_REMOTE_PART_VERSION,.hdr_size = sizeof(SiftRemotePartHeader),
	.header_len = header_len,.part_gen = 1,.stream_len = stream_len,.footer_off = footer_off,.total_len = total_len};
	SiftRemotePartHeader got;
	SiftTierErr err = {0};

	hdr.hdr_crc32c = header_crc(&hdr);
	return sift_tier_obj_parse_header(&hdr, &got, &err);
}

static void
test_header_lengths_cannot_wrap_or_ask_for_a_huge_image(void)
{
	const uint64 foot = sizeof(SiftRemoteFooter),
				hsz = sizeof(SiftRemotePartHeader);
	const uint64 wrap = PG_UINT64_MAX - hsz - 64 + 1 + 100;

	SIFT_CHECKF(parse_lengths(64, 1000, hsz + 64 + 1000, hsz + 64 + 1000 + foot) == SIFT_TIER_OK, "a header whose lengths add up parses");
	SIFT_CHECKF(parse_lengths(BLCKSZ + 1, 0, hsz + BLCKSZ + 1, hsz + BLCKSZ + 1 + foot) == SIFT_TIER_E_CORRUPT,
				"an image longer than a page is damage, never a large allocation");
	SIFT_CHECKF(parse_lengths(64, wrap, 100, 100 + foot) == SIFT_TIER_E_CORRUPT, "a stream length whose sum wraps past 2^64 is damage");
}

static SiftTierStatus
build_with(uint32 image_len, uint32 range_len)
{
	static uint8 image[BLCKSZ + 1];
	SiftRemoteRange r = {.off = 0,.len = range_len};
	SiftTierPartSrc part = {.part_gen = 1,.part_id = 1,.image = image,.image_len = image_len,.stream_len = UINT64CONST(1) << 32,
	.read_stream = read_pattern,.ranges = &r,.nranges = 1};
	SiftTierObj obj;
	SiftTierErr err = {0};
	SiftTierStatus st = sift_tier_obj_build(&obj, &part, &err);

	if (st == SIFT_TIER_OK)
		sift_tier_obj_free(&obj);
	return st;
}

static void
test_built_objects_stay_readable(void)
{
	SIFT_CHECKF(build_with(64, SIFT_TIER_MAX_RUN_BYTES) == SIFT_TIER_OK, "a range of one read run builds");
	SIFT_CHECKF(build_with(64, SIFT_TIER_MAX_RUN_BYTES + 1) == SIFT_TIER_E_ARG, "a range no reader may ask for is refused before the upload");
	SIFT_CHECKF(build_with(BLCKSZ + 1, 128) == SIFT_TIER_E_ARG, "an image longer than a page is refused before the upload");
}

int
main(void)
{
	test_tail_ranges_stay_in_the_stream();
	test_header_lengths_cannot_wrap_or_ask_for_a_huge_image();
	test_built_objects_stay_readable();
	test_only_cold_settled_parts_are_eligible();
	test_multipart_computes_range_and_table_crcs();
	test_check_stored_rejects_zero_crc_tail();
	return sift_check_summary();
}

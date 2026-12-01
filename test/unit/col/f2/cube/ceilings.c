/*
 * test/unit/col/f2/cube/ceilings.c - regression tests for col/f2/cube assemble/emit 1 GiB StringInfoData ceilings and uint32 offset truncation / overflow guards.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/wire.h"

volatile sig_atomic_t InterruptPending = false;

static void
try_sdict_overflow(void *arg)
{
	SiftScopeDict *d = arg;
	StringInfoData out;

	initStringInfo(&out);
	sift_sdict_write(d, &out);
	pfree(out.data);
}

/* 1. sift_sdict_write must catch uint32 offset overflow cleanly with ERRCODE_PROGRAM_LIMIT_EXCEEDED. */
static void
test_sdict_overflow_guard(void)
{
	uint32		lens[2] = {UINT32_MAX, 16};
	char	   *strs[2] = {"a", "b"};
	SiftScopeDict d = {.n = 2, .cap = 2, .str = strs, .len = lens};
	bool		ok = pgshim_try(try_sdict_overflow, &d);

	SIFT_CHECKF(!ok, "sift_sdict_write did not reject > UINT32_MAX dictionary offset");
	SIFT_CHECKF(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED,
				"sift_sdict_write overflow raised sqlstate %d, expected ERRCODE_PROGRAM_LIMIT_EXCEEDED (%d): %s",
				pgshim_sqlstate, ERRCODE_PROGRAM_LIMIT_EXCEEDED, pgshim_errmsg);
}

static void
try_shift_overflow(void *arg)
{
	(void) arg;
	(void) sift_scope_shift_u32(UINT32_MAX - 4, 16, "level-1 block");
}

static void
test_l1_shift_overflow_guard(void)
{
	bool		ok = pgshim_try(try_shift_overflow, NULL);

	SIFT_CHECKF(!ok, "sift_scope_shift_u32 did not reject > UINT32_MAX offset");
	SIFT_CHECKF(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED,
				"sift_scope_shift_u32 overflow raised sqlstate %d, expected %d",
				pgshim_sqlstate, ERRCODE_PROGRAM_LIMIT_EXCEEDED);
}

/* 2. Monthmap and dict streaming past 4 GiB via SIFT_SMETA_OFF64 / SIFT_SMETA_DICT64 + backward compat. */
typedef struct SparseReaderCtx
{
	uint64		head_len;
	const char *head;
	uint64		tail_off;
	uint64		tail_len;
	const char *tail;
} SparseReaderCtx;

static void
sparse_section_read(void *arg, uint64 off, uint64 len, void *dst)
{
	const SparseReaderCtx *c = arg;

	while (len > 0)
	{
		if (off < c->head_len)
		{
			uint64		take = Min(len, c->head_len - off);

			memcpy(dst, c->head + off, take);
			dst = (char *) dst + take;
			off += take;
			len -= take;
		}
		else if (off < c->tail_off)
		{
			uint64		z = Min(len, c->tail_off - off);

			memset(dst, 0, z);
			dst = (char *) dst + z;
			off += z;
			len -= z;
		}
		else
		{
			uint64		at = off - c->tail_off;
			uint64		take = at < c->tail_len ? Min(len, c->tail_len - at) : 0;

			SIFT_CHECKF(take > 0, "sparse_section_read out of bounds: off=%llu len=%llu", (unsigned long long) off, (unsigned long long) len);
			memcpy(dst, c->tail + at, take);
			dst = (char *) dst + take;
			off += take;
			len -= take;
		}
	}
}

typedef struct StreamCapture
{
	StringInfoData buf;
	uint64		calls;
} StreamCapture;

static void
capture_write(void *arg, const void *bytes, uint64 n)
{
	StreamCapture *c = arg;

	c->calls++;
	if (c->buf.len < 65536)
		appendBinaryStringInfo(&c->buf, bytes, (int) Min(n, 65536 - (uint64) c->buf.len));
}

typedef struct JumpSink
{
	SiftScopeWrite *out;
	bool		jumped;
	const char *trigger;
	uint32		trigger_len;
} JumpSink;

static void
jump_write(void *arg, const void *bytes, uint64 n)
{
	JumpSink   *j = arg;

	if (!j->jumped && n == j->trigger_len && memcmp(bytes, j->trigger, n) == 0)
	{
		j->jumped = true;
		j->out->len += 0x100000000ULL;
	}
}

static void
test_monthmap_past_4gb(void)
{
	SiftScopeMonthMapHeader mh = {.ngranules = 4, .nmonths = 1, .pad = 0};
	SiftScopeMonthBucket bk = {.month_id = 202601, .flags = SIFT_MMAP_LIST16, .count = 2, .data_off = sizeof(mh) + sizeof(bk)};
	uint16		ords[2] = {1, 3};
	StringInfoData mm;
	char		marker[8] = "MMJUMP01";
	SiftKeyRec	recs[2];
	SiftEmit	em = {0};
	JumpSink	js = {0};
	SiftScopeWrite out = {.append = jump_write, .arg = &js};
	SparseReaderCtx sp;
	SiftScopeMeta m64 = {0};
	SiftScopeMonthBucket got_bk[1];
	uint32		got_ords[4];

	initStringInfo(&mm);
	appendBinaryStringInfo(&mm, &mh, sizeof(mh));
	appendBinaryStringInfo(&mm, &bk, sizeof(bk));
	appendBinaryStringInfo(&mm, ords, sizeof(ords));
	while (mm.len % 8 != 0)
		appendStringInfoChar(&mm, '\0');

	/* Key 0 writes marker (8 bytes), triggering out->len += 4 GiB so key 1 sits past UINT32_MAX without copying 4 GiB. */
	memset(recs, 0, sizeof(recs));
	recs[0].root.scope_key = 1;
	recs[0].root.flags = SIFT_L2_HAS_MONTHMAP;
	recs[0].monthmap = marker;
	recs[0].root.monthmap_len = sizeof(marker);
	recs[1].root.scope_key = 2;
	recs[1].root.flags = SIFT_L2_HAS_MONTHMAP;
	recs[1].monthmap = mm.data;
	recs[1].root.monthmap_len = mm.len;

	js.out = &out;
	js.trigger = marker;
	js.trigger_len = sizeof(marker);
	em.hdr.nkeys = 2;
	em.hdr.total_granules = 4;
	sift_emit_object(NULL, &out, &em, recs, 2);
	SIFT_CHECK(js.jumped);
	SIFT_CHECKF(recs[1].root.monthmap_off == 8 && (uint32) recs[1].root.reserved1[1] == 1,
				"key 1 monthmap_off did not record high 32 bits past 4 GiB (off=%u reserved1[1]=%llu)",
				recs[1].root.monthmap_off, (unsigned long long) recs[1].root.reserved1[1]);

	sp = (SparseReaderCtx) {.tail_off = 0x100000008ULL, .tail_len = mm.len, .tail = mm.data};
	m64.hdr.flags = SIFT_SMETA_OFF64;
	m64.monthmap = (SiftScopeSection) {.len = sp.tail_off + mm.len, .read = sparse_section_read, .arg = &sp};
	SIFT_CHECK(sift_scope_monthmap_offset(&m64, &recs[1].root) == 0x100000008ULL);
	SIFT_CHECK(sift_scope_monthmap_nmonths(&m64, &recs[1].root) == 1);
	SIFT_CHECK(sift_scope_monthmap_buckets(&m64, &recs[1].root, got_bk, 1) == 1 && got_bk[0].month_id == 202601);
	SIFT_CHECK(sift_scope_monthmap_granules(&m64, &recs[1].root, 202601, got_ords, 4) == 2 && got_ords[0] == 1 && got_ords[1] == 3);

	/* Backward compat: without SIFT_SMETA_OFF64, reserved1[1] is ignored and 32-bit monthmap_off is read. */
	{
		SiftScopeMeta m32 = {0};
		SiftScopeL2Root r32 = recs[1].root;

		r32.monthmap_off = 64;
		sp.tail_off = 64;
		m32.monthmap = (SiftScopeSection) {.len = 64 + mm.len, .read = sparse_section_read, .arg = &sp};
		SIFT_CHECK(sift_scope_monthmap_offset(&m32, &r32) == 64);
		SIFT_CHECK(sift_scope_monthmap_granules(&m32, &r32, 202601, got_ords, 4) == 2 && got_ords[0] == 1 && got_ords[1] == 3);
	}
	pfree(mm.data);
}

static void
test_dict_and_route_streaming(void)
{
	/* Streamed 32-bit dict and 64-bit dict past UINT32_MAX. */
	SiftScopeDict d;
	SiftEntHome homes[4] = {{10, 1}, {10, 2}, {20, 1}, {30, 3}};
	SiftKeyRec	rec = {0};
	SiftEmit	em = {0};
	StreamCapture cap = {0};
	SiftScopeWrite out = {.append = capture_write, .arg = &cap};
	SiftScopeMeta m = {0};
	char	   *owned = NULL;
	uint32		len = 0;
	const char *s;

	initStringInfo(&cap.buf);
	sift_sdict_init(&d, CurrentMemoryContext);
	sift_sdict_intern(&d, "first", 5);
	sift_sdict_intern(&d, "second", 6);
	em.dict_src = &d;
	em.route_homes = homes;
	em.route_nhomes = 4;
	em.hdr.nkeys = 1;
	em.hdr.total_granules = 4;
	em.hdr.flags = SIFT_SMETA_CLUSTERED_PP;
	sift_emit_object(NULL, &out, &em, &rec, 1);
	SIFT_CHECK(cap.calls > 0 && sift_scope_meta_open(&m, cap.buf.data, out.len));
	s = sift_scope_dict_get(&m, 1, &len, &owned);
	SIFT_CHECK(s != NULL && len == 6 && memcmp(s, "second", 6) == 0);
	if (owned != NULL)
		pfree(owned);
	{
		int64		got_homes[4];
		uint32		nh = 0;

		SIFT_CHECK(sift_scope_ent_route(&m, 10, got_homes, 4, &nh) == SIFT_ROUTE_SPILL && nh == 2);
		SIFT_CHECK(got_homes[0] == 1 && got_homes[1] == 2);
	}
	sift_scope_meta_close(&m);
	pfree(cap.buf.data);

	/* Direct 64-bit dictionary read past 4 GiB using SIFT_SMETA_DICT64. */
	{
		const uint64 big_off = (uint64) UINT32_MAX + 33;
		uint32		n = 2;
		uint64		offs[3] = {0, big_off, big_off + 5};
		StringInfoData hdr;
		SparseReaderCtx sp;
		SiftScopeMeta md = {0};

		initStringInfo(&hdr);
		appendBinaryStringInfo(&hdr, &n, sizeof(n));
		appendBinaryStringInfo(&hdr, offs, sizeof(offs));
		sp = (SparseReaderCtx) {.head_len = hdr.len, .head = hdr.data, .tail_off = hdr.len + big_off, .tail_len = 5, .tail = "world"};
		md.hdr.flags = SIFT_SMETA_DICT64;
		md.dict = (SiftScopeSection) {.len = sp.tail_off + 5, .read = sparse_section_read, .arg = &sp};
		owned = NULL;
		s = sift_scope_dict_get(&md, 1, &len, &owned);
		SIFT_CHECK(s != NULL && len == 5 && memcmp(s, "world", 5) == 0);
		if (owned != NULL)
			pfree(owned);
		pfree(hdr.data);
	}
}

int
main(void)
{
	test_sdict_overflow_guard();
	test_l1_shift_overflow_guard();
	test_monthmap_past_4gb();
	test_dict_and_route_streaming();
	return sift_check_summary();
}

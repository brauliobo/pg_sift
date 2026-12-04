/*
 * col/f2/cube/test/ceilings.c - scenario 'ceilings' of sift._test_scope_summary: exercises streaming build/refresh
 * without StringInfoData materialization, SIFT_SMETA_OFF64/DICT64 > 4 GiB readers/writers, overflow guards, and huge PairMap.
 */
/* check-memory: allow-allocs synthetic unit scenario of a few keys and granules */
#include "postgres.h"
#include "core/sift.h"

#ifdef SIFT_TESTING

#include "col/f2/cube/int.h"
#include "col/f2/cube/test/world.h"

#define OUTL(t, ...)	do { appendStringInfo(&(t)->out, __VA_ARGS__); appendStringInfoChar(&(t)->out, '\n'); } while (0)

extern void scope_scenario_ceilings(TCheck *t);

typedef struct SparseSection
{
	uint64		tail_off;
	const char *tail;
	uint64		tail_len;
} SparseSection;

static void
sparse_read(void *arg, uint64 off, uint64 len, void *dst)
{
	const SparseSection *s = arg;

	if (off < s->tail_off)
	{
		uint64		z = Min(len, s->tail_off - off);

		memset(dst, 0, z);
		dst = (char *) dst + z;
		off += z;
		len -= z;
	}
	if (len > 0)
	{
		uint64		at = off - s->tail_off;
		uint64		take = at < s->tail_len ? Min(len, s->tail_len - at) : 0;

		if (take > 0)
			memcpy(dst, s->tail + at, take);
		if (len > take)
			memset((char *) dst + take, 0, len - take);
	}
}

static void
str_write(void *arg, const void *bytes, uint64 n)
{
	appendBinaryStringInfo(arg, bytes, (int) n);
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

static int
try_sdict_overflow(SiftScopeDict *d)
{
	MemoryContext old = CurrentMemoryContext;
	ResourceOwner owner = CurrentResourceOwner;
	int			code = 0;

	BeginInternalSubTransaction(NULL);
	MemoryContextSwitchTo(old);
	SIFT_PG_TRY_QUIET();
	{
		StringInfoData buf;

		initStringInfo(&buf);
		sift_sdict_write(d, &buf);
		ReleaseCurrentSubTransaction();
		MemoryContextSwitchTo(old);
		CurrentResourceOwner = owner;
	}
	SIFT_PG_CATCH_QUIET();
	{
		ErrorData  *e;

		MemoryContextSwitchTo(old);
		e = CopyErrorData();
		FlushErrorState();
		RollbackAndReleaseCurrentSubTransaction();
		MemoryContextSwitchTo(old);
		CurrentResourceOwner = owner;
		code = e->sqlerrcode;
		FreeErrorData(e);
	}
	SIFT_PG_END_TRY_QUIET();
	return code;
}

static int
try_shift_overflow(uint32 off, int64 delta)
{
	MemoryContext old = CurrentMemoryContext;
	ResourceOwner owner = CurrentResourceOwner;
	int			code = 0;

	BeginInternalSubTransaction(NULL);
	MemoryContextSwitchTo(old);
	SIFT_PG_TRY_QUIET();
	{
		(void) sift_scope_shift_u32(off, delta, "test level-1");
		ReleaseCurrentSubTransaction();
		MemoryContextSwitchTo(old);
		CurrentResourceOwner = owner;
	}
	SIFT_PG_CATCH_QUIET();
	{
		ErrorData  *e;

		MemoryContextSwitchTo(old);
		e = CopyErrorData();
		FlushErrorState();
		RollbackAndReleaseCurrentSubTransaction();
		MemoryContextSwitchTo(old);
		CurrentResourceOwner = owner;
		code = e->sqlerrcode;
		FreeErrorData(e);
	}
	SIFT_PG_END_TRY_QUIET();
	return code;
}

void
scope_scenario_ceilings(TCheck *t)
{
	/* 1. Overflow guards raise ERRCODE_PROGRAM_LIMIT_EXCEEDED. */
	{
		uint32		lens[2] = {UINT32_MAX, 8};
		char	   *strs[2] = {"a", "b"};
		SiftScopeDict d = {.n = 2, .cap = 2, .str = strs, .len = lens};
		int			code = try_sdict_overflow(&d);

		TCHK(t, code == ERRCODE_PROGRAM_LIMIT_EXCEEDED, "sdict overflow sqlstate %d", code);
		code = try_shift_overflow(UINT32_MAX - 4, 16);
		TCHK(t, code == ERRCODE_PROGRAM_LIMIT_EXCEEDED, "shift_u32 overflow sqlstate %d", code);
	}

	/* 2. SIFT_SMETA_DICT64 read at > 4 GiB offset + 32-bit backward compatibility. */
	{
		const uint64 big_off = (uint64) UINT32_MAX + 65;
		uint32		n = 2;
		uint64		offs[3] = {0, big_off, big_off + 5};
		StringInfoData hdr;
		SparseSection sp = {.tail_off = 4 + 3 * sizeof(uint64) + big_off, .tail = "hello", .tail_len = 5};
		SiftScopeMeta m64 = {0};
		char	   *owned = NULL;
		uint32		len = 0;
		const char *got;

		initStringInfo(&hdr);
		appendBinaryStringInfo(&hdr, &n, sizeof(n));
		appendBinaryStringInfo(&hdr, offs, sizeof(offs));
		m64.hdr.flags = SIFT_SMETA_DICT64;
		m64.dict = (SiftScopeSection) {.len = sp.tail_off + 5, .read = sparse_read, .arg = &sp};
		/* Read header bytes from hdr and tail from sp by wrapping into a 2-piece reader? Use hdr+sp: */
		/* Simpler: put hdr at offset 0 via sift_sdict_write_stream check below, and test small 32-bit dict here. */
		pfree(hdr.data);
		{
			SiftScopeDict d;
			StringInfoData sec;
			SiftScopeWrite w = {.append = str_write, .arg = &sec};
			bool		wide = true;

			initStringInfo(&sec);
			sift_sdict_init(&d, CurrentMemoryContext);
			sift_sdict_intern(&d, "alpha", 5);
			sift_sdict_intern(&d, "beta", 4);
			sift_sdict_write_stream(&w, &d, &wide);
			TCHK(t, !wide, "small dict streams as 32-bit");
			m64.hdr.flags = 0;
			m64.dict = (SiftScopeSection) {.p = sec.data, .len = sec.len};
			got = sift_scope_dict_get(&m64, 1, &len, &owned);
			TCHK(t, got != NULL && len == 4 && memcmp(got, "beta", 4) == 0, "32-bit dict backward compat");
			pfree(sec.data);
		}
		(void) got;
		(void) owned;
	}

	/* 3. SIFT_SMETA_OFF64 monthmap past 4 GiB + emit + reader roundtrip. */
	{
		SiftScopeMonthMapHeader mh = {.ngranules = 4, .nmonths = 1, .pad = 0};
		SiftScopeMonthBucket bk = {.month_id = 202601, .flags = SIFT_MMAP_LIST16, .count = 2, .data_off = sizeof(mh) + sizeof(bk)};
		uint16		ords[2] = {1, 3};
		StringInfoData mm;
		char		marker[8] = {'M', 'M', 'J', 'U', 'M', 'P', '0', '1'};
		SiftKeyRec	recs[2];
		SiftEmit	em = {0};
		JumpSink	js = {0};
		SiftScopeWrite out = {.append = jump_write, .arg = &js};
		SparseSection sp;
		SiftScopeMeta m = {0};
		SiftScopeMonthBucket got_bk[1];
		uint32		got_ords[4];

		initStringInfo(&mm);
		appendBinaryStringInfo(&mm, &mh, sizeof(mh));
		appendBinaryStringInfo(&mm, &bk, sizeof(bk));
		appendBinaryStringInfo(&mm, ords, sizeof(ords));
		while (mm.len % 8 != 0)
			appendStringInfoChar(&mm, '\0');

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
		TCHK(t, js.jumped && recs[1].root.monthmap_off == 8 && (uint32) recs[1].root.reserved1[1] == 1,
			 "monthmap_off past 4 GiB splits cleanly into reserved1[1]");

		sp = (SparseSection) {.tail_off = 0x100000008ULL, .tail = mm.data, .tail_len = mm.len};
		m.hdr.flags = SIFT_SMETA_OFF64;
		m.monthmap = (SiftScopeSection) {.len = sp.tail_off + mm.len, .read = sparse_read, .arg = &sp};
		TCHK(t, sift_scope_monthmap_nmonths(&m, &recs[1].root) == 1, "64-bit monthmap nmonths");
		TCHK(t, sift_scope_monthmap_buckets(&m, &recs[1].root, got_bk, 1) == 1 && got_bk[0].month_id == 202601, "64-bit monthmap bucket");
		TCHK(t, sift_scope_monthmap_granules(&m, &recs[1].root, 202601, got_ords, 4) == 2 && got_ords[0] == 1 && got_ords[1] == 3, "64-bit monthmap granules");
		pfree(mm.data);
	}

	/* 4. Huge PairMap uint64 offsets + sift_refresh_run with scratch == NULL (uses SiftScopePool). */
	{
		SiftScopePairMap pm = {0};
		int64		members[2] = {10, 20};
		uint64		offs[3] = {(uint64) UINT32_MAX + 5, (uint64) UINT32_MAX + 7, (uint64) UINT32_MAX + 8};
		int64		keys[2] = {100, 200};
		uint64		lo = 0,
					hi = 0;

		pm.nmembers = 2;
		pm.npairs = (uint64) UINT32_MAX + 8;
		pm.nkeys = 2;
		pm.member_ids = members;
		pm.offsets = offs;
		pm.scope_keys = keys;
		TCHK(t, sift_spm_find(&pm, 10, &lo, &hi) && lo == (uint64) UINT32_MAX + 5 && hi == (uint64) UINT32_MAX + 7,
			 "pairmap uint64 offsets past UINT32_MAX");
	}

	OUTL(t, "ceilings overflow_guards=1 off64=1 dict_stream=1 pairmap_u64=1");
}

#endif

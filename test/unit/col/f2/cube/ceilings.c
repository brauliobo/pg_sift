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
#include "col/f2/cube/build_int.h"
#include "col/f2/cube/wire.h"
#include "core/memtrack.h"
#include "storage/fd.h"

volatile sig_atomic_t InterruptPending = false;
int			temp_file_limit = -1;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	(void) cls;
	return (Size) (64 << 20) / Max(nparticipants * noperators, 1);
}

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
	SiftEntRoutePartRec homes[4] = {{10, 1, 1}, {10, 2, 1}, {20, 1, 1}, {30, 3, 1}};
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
	em.route_parts = (SiftScopeSection) {.p = (const char *) homes, .len = sizeof(homes)};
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

/* 3. C8: sift_idix_* must handle 65,536+ distinct days without uint16 wrap/corruption. */
static void
test_idix_past_65535(void)
{
	SiftScopeDayTable dt;
	SiftScopeShape sh = {.nmeas = 0};
	SiftScopeCubeAcc c = {.shape = sh, .row_count = 1};
	const uint32 ndays = 65600;

	sift_sday_init(&dt);
	/* Insert out of order so table switches to unsorted + sift_idix_rebuild/note/find. */
	for (uint32 i = 0; i < ndays; i++)
		sift_sday_merge_cube(&dt, sh, (int32) (ndays - 1 - i), &c, NULL);
	SIFT_CHECKF(dt.n == ndays, "C8: day table expected %u entries, got %u", ndays, dt.n);
	/* Re-lookup day at slot 65535 (where uint16(65535+1)==0) and slot 65536 (uint16==1). */
	sift_sday_merge_cube(&dt, sh, (int32) (ndays - 1 - 65535), &c, NULL);
	sift_sday_merge_cube(&dt, sh, (int32) (ndays - 1 - 65536), &c, NULL);
	SIFT_CHECKF(dt.n == ndays, "C8: re-lookup past 65535 created duplicate entries (n=%u expected %u)", dt.n, ndays);
	SIFT_CHECKF(dt.e[65535].row_count == 2 && dt.e[65536].row_count == 2 && dt.e[0].row_count == 1,
				"C8: slot counts corrupted (slot0=%llu slot65535=%llu slot65536=%llu)",
				(unsigned long long) dt.e[0].row_count,
				(unsigned long long) dt.e[65535].row_count,
				(unsigned long long) dt.e[65536].row_count);
	sift_sday_free(&dt);
}

/* 4. C10: sift_scope_entity_months must not read months[n - 1] past months[max] (including max=0). */
static void
str_write_append(void *arg, const void *bytes, uint64 len)
{
	appendBinaryStringInfo(arg, bytes, (int) len);
}

static void
test_entity_months_oob(void)
{
	SiftScopeShape sh = {.nmeas = 0};
	SiftEntityMonthAcc *em = sift_em_begin(CurrentMemoryContext, sh, NULL, 1 << 20, 0);
	SiftScopeCubeAcc c = {.shape = sh, .row_count = 1};
	StringInfoData buf;
	SiftScopeWrite wr;
	SiftScopeMeta m = {0};
	int32	   *small;
	uint32		n0,
				n2;

	for (int32 mo = 202501; mo <= 202505; mo++)
		sift_em_add_cube(em, 42, mo, 0, &c);
	initStringInfo(&buf);
	wr = (SiftScopeWrite) {.append = str_write_append, .arg = &buf};
	SIFT_CHECK(sift_em_finish(em, &wr));
	m.entity_month = (SiftScopeSection) {.p = buf.data, .len = (uint64) buf.len};

	/* max = 2 with exact 2-element heap allocation catches OOB read under ASan. */
	small = palloc(2 * sizeof(int32));
	n2 = sift_scope_entity_months(&m, 42, true, true, small, 2);
	SIFT_CHECKF(n2 == 5 && small[0] == 202501 && small[1] == 202502,
				"C10: small max=2 returned %u [%d,%d]", n2, small[0], small[1]);
	pfree(small);

	/* max = 0 with NULL months must count without dereferencing months. */
	n0 = sift_scope_entity_months(&m, 42, true, true, NULL, 0);
	SIFT_CHECKF(n0 == 5, "C10: max=0 returned %u, expected 5", n0);
	pfree(buf.data);
}

/* 5. H1: sift_scope_inline_pool_cap must stay below MaxAllocSize / 2. */
static void
test_inline_pool_cap(void)
{
	uint64		cap = sift_scope_inline_pool_cap((uint64) MaxAllocSize * 2);

	SIFT_CHECKF(cap < MaxAllocSize / 2, "H1: inline pool cap %llu is not < MaxAllocSize/2 (%zu)",
				(unsigned long long) cap, (Size) (MaxAllocSize / 2));
}

/* 6. H2: lazy excl out of SiftKeyRec + evict.c writes no temp file when temp_file_limit == 0. */
static void
test_h2_lazy_excl_and_tfl0(void)
{
	SiftScopeMemberKey pairs[40];
	SiftScopePairMap *pm;
	SiftScopeBuildSpec spec = {0};
	SiftScopeBuild *b;
	SiftScopeShape sh = {.nmeas = 1};
	SiftScopeCubeAcc c = {0};
	int			saved_tfl = temp_file_limit;

	SIFT_CHECKF(sizeof(SiftKeyRec) < 512, "H2: SiftKeyRec too large (%zu bytes, excl not lazy)", sizeof(SiftKeyRec));
	for (uint32 i = 0; i < 40; i++)
		pairs[i] = (SiftScopeMemberKey) {i + 1, i + 1};
	pm = sift_spm_build(pairs, 40, false);
	spec.shape = sh;
	spec.member_leaf = 0;
	spec.time_leaf = 1;
	spec.ntopk_rings = 1;
	spec.null_filter_leaf = -1;
	spec.mem_budget = 4096;
	spec.pool_limit = 1 << 20;
	memset(spec.extra_leaf, 0xFF, sizeof(spec.extra_leaf));

	temp_file_limit = 0;
	b = sift_scope_build_begin(&spec, pm);
	sift_scube_init(&c, sh);
	c.row_count = 1;
	for (uint32 i = 0; i < 40; i++)
	{
		KeyAcc	   *k = MemoryContextAllocZero(b->mcxt, sizeof(*k));
		bool		found;

		k->ord = i;
		k->idx = b->nactive;
		k->scope_key = pm->scope_keys[i];
		k->ring = MemoryContextAllocZero(b->mcxt, sizeof(SiftTopKHeap));
		sift_scube_init(&k->l1_all, sh);
		sift_scube_init(&k->l2_all, sh);
		sift_smonth_init(&k->l1_months);
		sift_smonth_init(&k->l2_months);
		sift_sday_init(&k->l1_days);
		sift_sday_init(&k->l2_days);
		for (int32 mo = 202501; mo <= 202504; mo++)
			sift_smonth_merge_cube(&k->l2_months, sh, mo, &c, NULL);
		key_index_insert(b->key_index, i, &found)->idx = k->idx;
		b->keys[b->nactive++] = k;
		sift_sbld_account(b, k);
	}
	pgshim_buffile_reset_stats();
	sift_sbld_evict_if_over(b);
	SIFT_CHECKF(pgshim_buffile_creates() == 0 && b->l2m_live <= b->budget,
				"H2: evict.c wrote a temp file under temp_file_limit=0 or kept %llu level-2 bytes over a %llu budget (drops=%llu)",
				(unsigned long long) b->l2m_live, (unsigned long long) b->budget, (unsigned long long) b->stats.l2_spills);
	temp_file_limit = saved_tfl;
	sift_scube_free(&c);
	sift_spm_free(pm);
}

/* 7. H15: SiftScopeLeafAgg.bin_n[5] must be uint64 and round-trip > UINT32_MAX. */
static void
test_leaf_bin_u64(void)
{
	SiftScopeShape sh = {.nmeas = 1, .bin_meas = 1};
	SiftScopeCubeAcc a,
				got;
	StringInfoData buf;
	volatile uint64 big = (uint64) UINT32_MAX + 12345ULL;

	SIFT_CHECKF(sizeof(((SiftScopeLeafAgg *) 0)->bin_n[0]) == sizeof(uint64),
				"H15: SiftScopeLeafAgg.bin_n is %zu bytes, expected 8",
				sizeof(((SiftScopeLeafAgg *) 0)->bin_n[0]));
	sift_scube_init(&a, sh);
	a.row_count = big;
	a.leaf[0].zflags = SIFT_SLA_BINS;
	a.leaf[0].bin_n[2] = big;
	initStringInfo(&buf);
	sift_scube_write(&buf, &a);
	SIFT_CHECK(sift_scube_read(buf.data, (uint32) buf.len, &got));
	SIFT_CHECKF(got.leaf[0].bin_n[2] == big,
				"H15: bin_n[2] round-trip truncated (%llu vs %llu)",
				(unsigned long long) got.leaf[0].bin_n[2], (unsigned long long) big);
	pfree(buf.data);
	sift_scube_free(&a);
	sift_scube_free(&got);
}

/* 8. T3-11: multi-run spilled entity_month min-heap finish + single k-way heap merge across 6 sections. */
static void
test_t3_11_em_spill_and_kway_merge(void)
{
	SiftScopeShape sh = {.nmeas = 1};
	SiftScopeCubeAcc c;
	SiftEntityMonthAcc *em;
	StringInfoData spilled;
	SiftScopeWrite wr;
	SiftScopeMeta m = {0};
	SiftScopeCubeAcc got;

	sift_scube_init(&c, sh);
	c.row_count = 3;
	c.leaf[0].sum = 30;
	c.leaf[0].min = 10;
	c.leaf[0].max = 10;

	/* Tiny budget forces >= 4 separate BufFile runs with overlapping keys. */
	em = sift_em_begin(CurrentMemoryContext, sh, NULL, 4096, 0);
	for (int pass = 0; pass < 3; pass++)
		for (int64 ent = 1; ent <= 40; ent++)
			for (int32 mo = 202501; mo <= 202503; mo++)
				sift_em_add_cube(em, ent, mo, (uint8) (ent % 2), &c);
	initStringInfo(&spilled);
	wr = (SiftScopeWrite) {.append = str_write_append, .arg = &spilled};
	SIFT_CHECK(sift_em_finish(em, &wr));
	m.entity_month = (SiftScopeSection) {.p = spilled.data, .len = (uint64) spilled.len};
	SIFT_CHECKF(sift_em_nentries(&m.entity_month) == 120,
				"T3-11: spilled finish expected 120 entries, got %u",
				sift_em_nentries(&m.entity_month));
	for (int64 ent = 1; ent <= 40; ent += 7)
	{
		SIFT_CHECK(sift_scope_entity_month_cube(&m, ent, 202502, 202502, ent % 2 == 0, ent % 2 != 0, sh, &got));
		SIFT_CHECKF(got.row_count == 9 && (int64) got.leaf[0].sum == 90,
					"T3-11: spilled ent %lld got rows=%llu sum=%lld",
					(long long) ent, (unsigned long long) got.row_count, (long long) got.leaf[0].sum);
		sift_scube_free(&got);
	}
	pfree(spilled.data);

	/* K-way merge across 6 sections: overlapping keys (merged) + single-source keys (raw pass-through). */
	{
		StringInfoData parts[6];
		SiftScopeSection secs[6];
		StringInfoData merged;
		SiftScopeWrite mwr;

		for (int s = 0; s < 6; s++)
		{
			SiftEntityMonthAcc *a = sift_em_begin(CurrentMemoryContext, sh, NULL, 1 << 20, 0);
			SiftScopeWrite swr;

			/* Shared key across all 6 sources */
			sift_em_add_cube(a, 100, 202501, 0, &c);
			/* Pair-shared key */
			sift_em_add_cube(a, 200 + (s / 2), 202502, 0, &c);
			/* Unique single-source key */
			sift_em_add_cube(a, 300 + s, 202503, 1, &c);
			initStringInfo(&parts[s]);
			swr = (SiftScopeWrite) {.append = str_write_append, .arg = &parts[s]};
			SIFT_CHECK(sift_em_finish(a, &swr));
			secs[s] = (SiftScopeSection) {.p = parts[s].data, .len = (uint64) parts[s].len};
		}
		initStringInfo(&merged);
		mwr = (SiftScopeWrite) {.append = str_write_append, .arg = &merged};
		sift_em_merge_sections(secs, 6, &mwr);
		m.entity_month = (SiftScopeSection) {.p = merged.data, .len = (uint64) merged.len};
		SIFT_CHECKF(sift_em_nentries(&m.entity_month) == 10,
					"T3-11: 6-way merge expected 10 entries, got %u",
					sift_em_nentries(&m.entity_month));
		SIFT_CHECK(sift_scope_entity_month_cube(&m, 100, 202501, 202501, true, false, sh, &got));
		SIFT_CHECKF(got.row_count == 18 && (int64) got.leaf[0].sum == 180,
					"T3-11: 6-way shared key rows=%llu sum=%lld",
					(unsigned long long) got.row_count, (long long) got.leaf[0].sum);
		sift_scube_free(&got);
		SIFT_CHECK(sift_scope_entity_month_cube(&m, 201, 202502, 202502, true, false, sh, &got));
		SIFT_CHECKF(got.row_count == 6 && (int64) got.leaf[0].sum == 60,
					"T3-11: 6-way pair key rows=%llu sum=%lld",
					(unsigned long long) got.row_count, (long long) got.leaf[0].sum);
		sift_scube_free(&got);
		SIFT_CHECK(sift_scope_entity_month_cube(&m, 305, 202503, 202503, false, true, sh, &got));
		SIFT_CHECKF(got.row_count == 3 && (int64) got.leaf[0].sum == 30,
					"T3-11: 6-way unique key rows=%llu sum=%lld",
					(unsigned long long) got.row_count, (long long) got.leaf[0].sum);
		sift_scube_free(&got);
		pfree(merged.data);
		for (int s = 0; s < 6; s++)
			pfree(parts[s].data);
	}
	sift_scube_free(&c);
}

typedef struct SparseEmitSink
{
	SiftScopeWrite *out;
	uint64		jump_after_calls;
	uint64		jump_bytes;
	uint64		calls;
	bool		jumped;
	uint64		tail_off;
	StringInfoData head;
	StringInfoData tail;
} SparseEmitSink;

static void
sparse_emit_append(void *arg, const void *bytes, uint64 len)
{
	SparseEmitSink *s = arg;

	if (!s->jumped)
	{
		appendBinaryStringInfo(&s->head, bytes, (int) len);
		s->calls++;
		if (s->calls == s->jump_after_calls)
		{
			s->jumped = true;
			s->out->len += s->jump_bytes;
			s->tail_off = s->out->len + len;
		}
	}
	else
		appendBinaryStringInfo(&s->tail, bytes, (int) len);
}

/* 9. H7: 64-bit offsets past 4 GiB in sift_emit_years and sift_emit_excl. */
static void
test_h7_64bit_emit_offsets(void)
{
	const uint64 jump = (UINT64CONST(4) << 30) + 65536;
	SiftScopeShape sh = {.nmeas = 1};
	SiftScopeCubeAcc c0,
				c1;
	SiftKeyRec	recs[2] = {0};
	SiftScopeMonthTable mt0,
				mt1;
	SiftScopeYearTable yt0,
				yt1;
	SiftKeyExcl ex0 = {0},
				ex1 = {0};
	SparseEmitSink ys = {0},
				es = {0};
	SiftScopeWrite yw = {.append = sparse_emit_append, .arg = &ys},
				ew = {.append = sparse_emit_append, .arg = &es};
	SiftScopeMeta m = {0};
	SparseReaderCtx ysp,
				esp;
	SiftScopeCubeAcc got;
	int32	   *months = NULL;
	uint32		nm;

	sift_scube_init(&c0, sh);
	c0.row_count = 3;
	c0.leaf[0].sum = 33;
	c0.leaf[0].min = 11;
	c0.leaf[0].max = 11;

	sift_scube_init(&c1, sh);
	c1.row_count = 7;
	c1.leaf[0].sum = 77;
	c1.leaf[0].min = 11;
	c1.leaf[0].max = 11;

	sift_smonth_init(&mt0);
	sift_smonth_merge_cube(&mt0, sh, 2024 * 12 + 5, &c0, NULL);
	sift_syear_from_months(&yt0, sh, &mt0);
	sift_smonth_init(&mt1);
	sift_smonth_merge_cube(&mt1, sh, 2025 * 12 + 3, &c1, NULL);
	sift_syear_from_months(&yt1, sh, &mt1);

	sift_scube_init(&ex0.all, sh);
	sift_scube_merge(&ex0.all, &c0, NULL);
	sift_smonth_init(&ex0.months);
	sift_sday_init(&ex0.days);

	sift_scube_init(&ex1.all, sh);
	sift_scube_merge(&ex1.all, &c1, NULL);
	sift_smonth_init(&ex1.months);
	sift_smonth_merge_cube(&ex1.months, sh, 202504, &c1, NULL);
	sift_sday_init(&ex1.days);

	recs[0].root.scope_key = 10;
	recs[0].l2_years = &yt0;
	recs[0].excl = &ex0;
	recs[1].root.scope_key = 20;
	recs[1].l2_years = &yt1;
	recs[1].excl = &ex1;

	/* Year section: key 0's cube triggers +4 GiB jump so key 1's cube_off > UINT32_MAX. */
	ys.out = &yw;
	ys.jump_after_calls = 1;
	ys.jump_bytes = jump;
	initStringInfo(&ys.head);
	initStringInfo(&ys.tail);
	sift_emit_years(&yw, recs, 2);
	SIFT_CHECKF(ys.jumped && ys.tail.len > 0 && yw.len > jump, "H7: years emit past 4 GiB failed");
	ysp = (SparseReaderCtx) {
		.head_len = (uint64) ys.head.len, .head = ys.head.data,
		.tail_off = ys.tail_off, .tail_len = (uint64) ys.tail.len, .tail = ys.tail.data
	};
	m.l2_year = (SiftScopeSection) {.len = yw.len, .read = sparse_section_read, .arg = &ysp};
	SIFT_CHECK(sift_scope_key_year_cube(&m, 1, yt1.e[0].year, true, &got));
	SIFT_CHECKF(got.row_count == 7 && (int64) got.leaf[0].sum == 77,
				"H7: year cube past 4 GiB mismatch (%llu/%lld)",
				(unsigned long long) got.row_count, (long long) got.leaf[0].sum);
	sift_scube_free(&got);
	pfree(ys.head.data);
	pfree(ys.tail.data);

	/* Excl section: key 0's all-cube triggers +4 GiB jump so key 1's all_off & month cube_off > UINT32_MAX. */
	es.out = &ew;
	es.jump_after_calls = 1;
	es.jump_bytes = jump;
	initStringInfo(&es.head);
	initStringInfo(&es.tail);
	sift_emit_excl(&ew, recs, 2);
	SIFT_CHECKF(es.jumped && es.tail.len > 0 && ew.len > jump, "H7: excl emit past 4 GiB failed");
	esp = (SparseReaderCtx) {
		.head_len = (uint64) es.head.len, .head = es.head.data,
		.tail_off = es.tail_off, .tail_len = (uint64) es.tail.len, .tail = es.tail.data
	};
	m.excl = (SiftScopeSection) {.len = ew.len, .read = sparse_section_read, .arg = &esp};
	SIFT_CHECK(sift_scope_excl_cube(&m, 1, SIFT_SCOPE_NO_MONTH, true, &got));
	SIFT_CHECKF(got.row_count == 7 && (int64) got.leaf[0].sum == 77,
				"H7: excl all cube past 4 GiB mismatch (%llu/%lld)",
				(unsigned long long) got.row_count, (long long) got.leaf[0].sum);
	sift_scube_free(&got);
	SIFT_CHECK(sift_scope_excl_cube(&m, 1, 202504, true, &got));
	SIFT_CHECKF(got.row_count == 7 && (int64) got.leaf[0].sum == 77,
				"H7: excl month cube past 4 GiB mismatch (%llu/%lld)",
				(unsigned long long) got.row_count, (long long) got.leaf[0].sum);
	sift_scube_free(&got);
	nm = sift_scope_excl_months(&m, 1, &months);
	SIFT_CHECKF(nm == 1 && months != NULL && months[0] == 202504, "H7: excl months past 4 GiB returned %u", nm);
	if (months != NULL)
		pfree(months);
	pfree(es.head.data);
	pfree(es.tail.data);

	sift_smonth_free(&mt0);
	sift_smonth_free(&mt1);
	sift_syear_free(&yt0);
	sift_syear_free(&yt1);
	sift_scube_free(&ex0.all);
	sift_smonth_free(&ex0.months);
	sift_sday_free(&ex0.days);
	sift_scube_free(&ex1.all);
	sift_smonth_free(&ex1.months);
	sift_sday_free(&ex1.days);
	sift_scube_free(&c0);
	sift_scube_free(&c1);
}

typedef struct FillPoolsArg
{
	SiftScopePool *pool;
	const char *piece;
	uint64		len;
} FillPoolsArg;

static void
fill_pool_once(void *arg)
{
	FillPoolsArg *a = arg;

	sift_scpool_append(a->pool, a->piece, a->len);
}

/* 10. Combined multi-pool appends under temp_file_limit=0 must stop before sift_mem_used(&b->mem) exceeds b->budget. */
static void
test_shared_pool_budget_under_live_mem(void)
{
	SiftScopeShape sh = {.nmeas = 1};
	SiftScopeBuildSpec spec = {0};
	SiftScopeMemberKey pairs[4] = {{1, 1}, {2, 2}, {3, 3}, {4, 4}};
	SiftScopePairMap *pm = sift_spm_build(pairs, 4, false);
	SiftScopeBuild *b;
	const uint64 budget = 8U * 1024U * 1024U;
	static const char piece[65536] = {0};
	int			saved_tfl = temp_file_limit;
	bool		refused = false;
	Size		peak_used = 0;

	spec.shape = sh;
	spec.member_leaf = 0;
	spec.time_leaf = 1;
	spec.ntopk_rings = 1;
	spec.null_filter_leaf = -1;
	spec.mem_budget = budget;
	memset(spec.extra_leaf, 0xFF, sizeof(spec.extra_leaf));

	temp_file_limit = 0;
	pgshim_buffile_reset_stats();
	b = sift_scope_build_begin(&spec, pm);
	/* Pre-occupy 2 MiB of non-pool memory in b->mcxt to ensure live build memory is counted alongside pools. */
	(void) MemoryContextAllocZero(b->acc_cx, 2U * 1024U * 1024U);
	for (unsigned i = 0; i < 60 && !refused; i++)
	{
		SiftScopePool *targets[3] = {&b->l0pool, &b->l1pool, i < 15 ? &b->entries_pool : NULL};

		for (int t = 0; t < 3 && !refused; t++)
		{
			FillPoolsArg arg = {.pool = targets[t], .piece = piece, .len = sizeof(piece)};
			Size		used;

			if (targets[t] == NULL)
				continue;
			if (!pgshim_try(fill_pool_once, &arg))
			{
				SIFT_CHECKF(strstr(pgshim_errmsg, "temp_file_limit = 0") != NULL,
							"shared pool overflow raised unexpected error: %s", pgshim_errmsg);
				refused = true;
			}
			used = sift_mem_used(&b->mem);
			if (used > peak_used)
				peak_used = used;
			SIFT_CHECKF(used <= budget,
						"sift_mem_used(&b->mem) exceeded budget: used=%zu budget=%llu (iter=%u pool=%d)",
						used, (unsigned long long) budget, i, t);
		}
	}
	SIFT_CHECKF(refused, "expected PROGRAM_LIMIT_EXCEEDED before filling 3 pools past 8 MiB");
	SIFT_CHECKF(peak_used <= budget && b->pool_budget->peak <= budget,
				"peak memory exceeded budget: mem_peak=%zu pool_peak=%llu budget=%llu",
				peak_used, (unsigned long long) b->pool_budget->peak, (unsigned long long) budget);
	SIFT_CHECKF(pgshim_buffile_creates() == 0, "expected 0 temp files under temp_file_limit=0");
	sift_scope_build_abort(b);
	MemoryContextDelete(b->mcxt);
	sift_spm_free(pm);
	temp_file_limit = saved_tfl;
}

int
main(void)
{
	test_sdict_overflow_guard();
	test_l1_shift_overflow_guard();
	test_monthmap_past_4gb();
	test_dict_and_route_streaming();
	test_idix_past_65535();
	test_entity_months_oob();
	test_inline_pool_cap();
	test_h2_lazy_excl_and_tfl0();
	test_leaf_bin_u64();
	test_t3_11_em_spill_and_kway_merge();
	test_h7_64bit_emit_offsets();
	test_shared_pool_budget_under_live_mem();
	return sift_check_summary();
}

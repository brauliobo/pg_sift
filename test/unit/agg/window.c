/*
 * test/unit/agg/window.c - the ring of held rows of agg/window.c: it grows while one palloc holds it and work_mem has room, and spills its rows past that, at any work_mem.
 */
#include "postgres.h"

#include "agg/window.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);
}

text *
cstring_to_text_with_len(const char *s, int len)
{
	text	   *t = palloc(VARHDRSZ + (Size) len);

	SET_VARSIZE(t, VARHDRSZ + (Size) len);
	memcpy(VARDATA(t), s, (Size) len);
	return t;
}

static SiftWindowExec *
range_window(uint64 max_bytes)
{
	SiftWindowSpec spec = {.mode = SWIN_MODE_WINDOW,.n_part = 1,.n_ord = 1,.n_funcs = 1,.limit = SIFT_WIN_NO_LIMIT};

	spec.funcs = MemoryContextAllocAligned(CurrentMemoryContext, spec.n_funcs * sizeof(SiftWinFuncSpec), _Alignof(SiftWinFuncSpec), 0);
	spec.funcs[0] = (SiftWinFuncSpec) {.kind = SWIN_COUNT_STAR,.range_frame = true};
	return sift_window_create(CurrentMemoryContext, &spec, max_bytes, NULL, NULL, NULL, NULL, NULL);
}

static void
test_ring_grows(void)
{
	SiftWindowExec *w = range_window(UINT64CONST(4) << 30);
	const uint32 cap = w->cap;

	grow_ring(w);
	SIFT_CHECK(w->cap == 2 * cap && w->spill == NULL);
	sift_window_free(w);
}

static void
test_ring_past_max_alloc_spills(void)
{
	SiftWindowExec *w = range_window(UINT64CONST(4) << 30);
	const uint32 cap = pg_nextpower2_32(MaxAllocSize / w->row_size + 1) / 2;

	w->cap = cap;
	grow_ring(w);
	SIFT_CHECK(w->cap == cap && w->spill != NULL);
	w->cap = 1U << 31;
	grow_ring(w);
	SIFT_CHECK(w->cap == 1U << 31 && w->spill != NULL);
	sift_window_free(w);
}

static void
test_frame_wide_varlena_spill(void)
{
	char		buf[4][12000];
	SiftStrView sv[4];
	const SiftVec arg_vec = {.data = sv,.all_valid = true,.dense = true,.len = 4,.type = SVEC_STRVIEW};
	const SiftVec *args[] = {&arg_vec, &arg_vec};
	const SiftWinBatch batch = {.n = 4,.arg = args};

	for (int r = 0; r < 4; r++)
	{
		memset(buf[r], 'a' + r, sizeof(buf[r]));
		sv[r] = (SiftStrView) {.len = sizeof(buf[r]),.u.ptr = buf[r]};
	}

	/* Single wide function: row 0 fits in 16 KiB, row 1 triggers spill_start. */
	{
		SiftWindowSpec spec = {.mode = SWIN_MODE_WINDOW,.n_ord = 1,.n_funcs = 1,.has_frame = true,.limit = SIFT_WIN_NO_LIMIT,
			.frame = {.mode = SWIN_FRAME_ROWS,.start_kind = SWIN_BND_OFFSET_PRECEDING,.start_off = 1,
					  .end_kind = SWIN_BND_OFFSET_FOLLOWING,.end_off = 1}};
		SiftWinFrameBuf *fb;
		SiftWinRow *out = MemoryContextAllocAligned(CurrentMemoryContext, sift_win_row_size(spec.n_funcs), _Alignof(SiftWinRow), MCXT_ALLOC_ZERO);

		spec.funcs = MemoryContextAllocAligned(CurrentMemoryContext, spec.n_funcs * sizeof(SiftWinFuncSpec), _Alignof(SiftWinFuncSpec), 0);
		spec.funcs[0] = (SiftWinFuncSpec) {.kind = SWIN_LAST_VALUE,.arg_type = SVEC_STRVIEW};
		fb = sift_win_frame_create(CurrentMemoryContext, &spec, 16384);
		for (uint32 r = 0; r < 4; r++)
			sift_win_frame_push(fb, &batch, r, r + 10, r == 0);
		sift_win_frame_finish(fb);
		for (uint32 r = 0; r < 4; r++)
		{
			const uint32 want = r < 3 ? r + 1 : 3;
			const text *t;

			SIFT_CHECK(sift_win_frame_next(fb, out));
			SIFT_CHECK(!sift_win_row_flags(out, spec.n_funcs)[0] && (spec.n_funcs == 1 || !sift_win_row_flags(out, spec.n_funcs)[1]));
			t = (const text *) DatumGetPointer((Datum) out->res[0].i);
			SIFT_CHECK(VARSIZE_ANY_EXHDR(t) == sizeof(buf[want]));
			SIFT_CHECK(memcmp(VARDATA_ANY(t), buf[want], sizeof(buf[want])) == 0);
		}
		SIFT_CHECK(!sift_win_frame_next(fb, out));
		sift_win_frame_free(fb);
		pfree(out);
	}

	/* Two wide functions: row 0 itself crosses 16 KiB with nrows == 0. */
	{
		SiftWindowSpec spec = {.mode = SWIN_MODE_WINDOW,.n_ord = 1,.n_funcs = 2,.has_frame = true,.limit = SIFT_WIN_NO_LIMIT,
			.frame = {.mode = SWIN_FRAME_ROWS,.start_kind = SWIN_BND_OFFSET_PRECEDING,.start_off = 1,
					  .end_kind = SWIN_BND_OFFSET_FOLLOWING,.end_off = 1}};
		SiftWinFrameBuf *fb;
		SiftWinRow *out = MemoryContextAllocAligned(CurrentMemoryContext, sift_win_row_size(spec.n_funcs), _Alignof(SiftWinRow), MCXT_ALLOC_ZERO);

		spec.funcs = MemoryContextAllocAligned(CurrentMemoryContext, spec.n_funcs * sizeof(SiftWinFuncSpec), _Alignof(SiftWinFuncSpec), 0);
		spec.funcs[0] = (SiftWinFuncSpec) {.kind = SWIN_FIRST_VALUE,.arg_type = SVEC_STRVIEW};
		spec.funcs[1] = (SiftWinFuncSpec) {.kind = SWIN_LAST_VALUE,.arg_type = SVEC_STRVIEW};
		fb = sift_win_frame_create(CurrentMemoryContext, &spec, 16384);
		for (uint32 r = 0; r < 4; r++)
			sift_win_frame_push(fb, &batch, r, r + 20, r == 0);
		sift_win_frame_finish(fb);
		for (uint32 r = 0; r < 4; r++)
		{
			const uint32 want0 = r > 0 ? r - 1 : 0;
			const uint32 want1 = r < 3 ? r + 1 : 3;
			const text *t0;
			const text *t1;

			SIFT_CHECK(sift_win_frame_next(fb, out));
			SIFT_CHECK(!sift_win_row_flags(out, spec.n_funcs)[0] && (spec.n_funcs == 1 || !sift_win_row_flags(out, spec.n_funcs)[1]));
			t0 = (const text *) DatumGetPointer((Datum) out->res[0].i);
			t1 = (const text *) DatumGetPointer((Datum) out->res[1].i);
			SIFT_CHECK(VARSIZE_ANY_EXHDR(t0) == sizeof(buf[want0]) && memcmp(VARDATA_ANY(t0), buf[want0], sizeof(buf[want0])) == 0);
			SIFT_CHECK(VARSIZE_ANY_EXHDR(t1) == sizeof(buf[want1]) && memcmp(VARDATA_ANY(t1), buf[want1], sizeof(buf[want1])) == 0);
		}
		SIFT_CHECK(!sift_win_frame_next(fb, out));
		sift_win_frame_free(fb);
		pfree(out);
	}
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	if (unit_wants("window_ring_grows"))
		test_ring_grows();
	if (unit_wants("window_ring_max_alloc"))
		test_ring_past_max_alloc_spills();
	if (unit_wants("frame_wide_varlena_spill"))
		test_frame_wide_varlena_spill();
	puts("window: ok");
	return 0;
}

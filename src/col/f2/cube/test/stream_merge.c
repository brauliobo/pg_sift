/*
 * col/f2/cube/test/stream_merge.c - unit regression tests for O(1) streaming L1 merge
 * (sift_join_key_stream + sift_emit_stream_l1_node), same-origin & Bloom/range L1 coalescing,
 * SiftScopePool-backed EmOut, and ent_month.c hash/slot budget guard.
 */
/* check-memory: allow-allocs synthetic unit test fixtures for skewed-key merge and entity-month scale checks */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "core/cmp.h"
#include "core/memtrack.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/ent_month_int.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/overlay.h"
#include "col/f2/cube/test/world.h"

typedef struct SynthNodeSpec
{
	uint32		nrefs;
	uint32		first_gidx;
	int64		first_member;
	uint32		nmembers;
	bool		force_range;	/* emit bloom_len == 0 (range-only) */
	bool		impure;			/* attach one L0 slice per ref */
	uint32		nmonths;
	uint32		ndims;
} SynthNodeSpec;

static SiftScopeShape
synth_shape(uint16 ndims)
{
	return (SiftScopeShape) {.nmeas = 1, .ndims = ndims};
}

static void
synth_fill_cube(SiftScopeCubeAcc *c, SiftScopeShape sh, int64 base_val, int64 ts, uint32 ngroups)
{
	int64		mv[1];
	int64		dv[1];
	int64		tv[1] = {ts};
	SiftScopeRows r = {0};

	r.n = 1;
	r.time = tv;
	r.meas[0] = mv;
	if (sh.ndims > 0)
		r.dim[0] = dv;
	sift_scube_init(c, sh);
	for (uint32 g = 0; g < ngroups; g++)
	{
		dv[0] = (int64) g;
		mv[0] = base_val + (int64) g;
		sift_scube_add_row(c, &r, 0, NULL, NULL);
	}
}

/* Build a valid SiftScopeMeta with one skewed key (key_id) and explicit L1 node specs + optional entity_month */
static void
build_synth_obj(SiftScopeShape sh, int64 key_id, const SynthNodeSpec *specs, uint32 nspecs,
				uint64 part_gen, uint32 total_grans, uint32 em_nents, int64 em_ent_base, uint32 em_months,
				StringInfo out)
{
	SiftScopePool l0_pool;
	SiftScopeL0SliceEntry *l0_ents = NULL;
	uint32		nl0 = 0,
				cap_l0 = 0;
	SiftScopePool em_pool = {0};
	bool		have_em = false;
	SiftScopeDict dict;
	SiftScopePartMapEntry part = {part_gen, 0, total_grans};
	SiftScopeDimDesc ddesc[SIFT_SCOPE_DIMS_CAP] = {{0}};
	SiftScopeMemberKey dummy_pair = {specs[0].first_member, key_id};
	SiftScopePairMap *pm = sift_spm_build(&dummy_pair, 1, CurrentMemoryContext);
	SiftKeyRec	rec = {0};
	SiftScopeCubeAcc all;
	SiftScopeMonthTable months;
	SiftScopeDayTable days;
	StringInfoData l2 = {0};
	uint64		sum_members = 0;
	SiftEmit	em = {0};
	SiftEmitStream *st;

	sift_scpool_init(&l0_pool, CurrentMemoryContext, SIFT_EMIT_STREAM_POOL_CAP);
	sift_sdict_init(&dict, CurrentMemoryContext);
	sift_scube_init(&all, sh);
	sift_smonth_init(&months);
	sift_sday_init(&days);

	rec.nodes = palloc0(sizeof(SiftKeyNodeRec) * Max(nspecs, 1));
	rec.nnodes = nspecs;
	for (uint32 i = 0; i < nspecs; i++)
	{
		const SynthNodeSpec *sp = &specs[i];
		SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
		SiftScopeCubeAcc n_all;
		SiftScopeMonthTable n_months;
		SiftScopeDayTable n_days;
		int64	   *mems = NULL;
		StringInfoData blk;
		SiftScopeL1Node *d = &rec.nodes[i].node;

		sift_scube_init(&n_all, sh);
		sift_smonth_init(&n_months);
		sift_sday_init(&n_days);
		d->flags = sp->impure ? SIFT_L1_HAS_IMPURE : SIFT_L1_ALL_PURE;
		d->member_lo = sp->first_member;
		d->member_hi = sp->first_member + (int64) sp->nmembers - 1;
		d->member_count = sp->nmembers;

		for (uint32 r = 0; r < sp->nrefs; r++)
		{
			uint32		sid = SIFT_SCOPE_PURE_GRANULE;

			if (sp->impure)
			{
				SiftScopeCubeAcc sc;
				StringInfoData sb;
				SiftScopeL0SliceEntry se = {0};

				synth_fill_cube(&sc, sh, 10 + (int64) r, T0_USEC + (int64) r * DAY_USEC, 2);
				initStringInfo(&sb);
				sift_scube_write(&sb, &sc);
				se.global_granule_idx = sp->first_gidx + r;
				se.row_count = (uint32) sc.row_count;
				se.cube_off = (uint32) l0_pool.len;
				se.cube_len = (uint32) sb.len;
				se.time_min = sc.time_min;
				se.time_max = sc.time_max;
				sift_scpool_append(&l0_pool, sb.data, (uint64) sb.len);
				pfree(sb.data);
				sift_scube_free(&sc);
				if (nl0 == cap_l0)
				{
					cap_l0 = cap_l0 == 0 ? 64 : cap_l0 * 2;
					l0_ents = l0_ents == NULL ? palloc(sizeof(*l0_ents) * cap_l0) : repalloc(l0_ents, sizeof(*l0_ents) * cap_l0);
				}
				sid = nl0;
				l0_ents[nl0++] = se;
			}
			refs[r] = (SiftScopeGranRef) {sp->first_gidx + r, sid};
		}

		for (uint32 m = 0; m < sp->nmonths; m++)
		{
			int64		ts = T0_USEC + (int64) m * 31 * DAY_USEC;
			int32		mid = sift_scope_month_of(ts);
			SiftScopeCubeAcc mc;

			synth_fill_cube(&mc, sh, (int64) (i + 1) * 100 + (int64) m, ts, sp->ndims > 0 ? 12 : 2);
			sift_scube_merge(&n_all, &mc, NULL);
			sift_smonth_merge_cube(&n_months, sh, mid, &mc, NULL);
			sift_sday_merge_cube(&n_days, sh, (int32) (ts / DAY_USEC), &mc, NULL);
			sift_scube_free(&mc);
		}
		sift_smonth_sort(&n_months);
		sift_scube_merge(&all, &n_all, NULL);
		sift_smonth_merge(&months, sh, &n_months, NULL);
		sift_sday_merge(&days, sh, &n_days, NULL);

		if (!sp->force_range && sp->nmembers > 0)
		{
			mems = palloc(sizeof(int64) * sp->nmembers);
			for (uint32 q = 0; q < sp->nmembers; q++)
				mems[q] = sp->first_member + (int64) q;
		}
		initStringInfo(&blk);
		sift_l1_encode(&blk, d, refs, sp->nrefs, mems, mems != NULL ? sp->nmembers : 0,
					   &n_all, &n_months, &n_days, NULL, NULL, NULL);
		rec.nodes[i].block = blk.data;
		rec.nodes[i].block_len = (uint32) blk.len;
		sum_members += d->member_count;
		if (mems != NULL)
			pfree(mems);
		sift_scube_free(&n_all);
		sift_smonth_free(&n_months);
		sift_sday_free(&n_days);
	}

	rec.root.scope_key = key_id;
	rec.root.row_count = all.row_count;
	rec.root.member_count = (uint32) Min(sum_members, UINT32_MAX);
	rec.root.time_min = all.has_time ? all.time_min : 0;
	rec.root.time_max = all.has_time ? all.time_max : 0;
	rec.root.flags = SIFT_L2_NULL_TIME_KNOWN | (nspecs == 1 ? SIFT_L2_SINGLE_L1 : 0) | (months.n > 0 ? SIFT_L2_HAS_MONTHS : 0);
	initStringInfo(&l2);
	sift_l2_block(&l2, &rec.root, &all, &months);
	rec.l2block = l2.data;
	rec.l2block_len = (uint32) l2.len;
	rec.root.all_cube_off = 0;
	rec.l2_days = &days;
	rec.l2_years = palloc0(sizeof(SiftScopeYearTable));
	sift_syear_from_months(rec.l2_years, sh, &months);

	if (em_nents > 0 && em_months > 0)
	{
		SiftEntityMonthAcc *ema = sift_em_begin(CurrentMemoryContext, sh, NULL, 2 * 1024 * 1024, 0);
		SiftScopeWrite em_wr = {.append = sift_scpool_write_cb, .arg = &em_pool};
		SiftScopeCubeAcc ec;

		synth_fill_cube(&ec, sh, 7, T0_USEC, 1);
		for (uint32 e = 0; e < em_nents; e++)
			for (uint32 m = 0; m < em_months; m++)
				sift_em_add_cube(ema, em_ent_base + (int64) e, sift_scope_month_of(T0_USEC) + (int32) m, 0, &ec);
		sift_scube_free(&ec);
		sift_scpool_init(&em_pool, CurrentMemoryContext, SIFT_EMIT_STREAM_POOL_CAP);
		have_em = sift_em_finish(ema, &em_wr);
		if (!have_em)
			sift_scpool_close(&em_pool);
	}

	em.hdr.nparts = 1;
	em.hdr.total_granules = total_grans;
	em.hdr.max_part_gen = part_gen;
	em.hdr.time_leaf = 1;
	em.hdr.member_leaf = 0;
	em.hdr.flags = have_em ? SIFT_SMETA_ENTITY_MONTH : 0;
	em.parts = &part;
	em.pairs = pm;
	em.l0 = sift_scpool_section(&l0_pool);
	em.l0_entries = l0_ents;
	em.l0_nentries = nl0;
	em.dict_src = &dict;
	em.dim_desc = sh.ndims > 0 ? ddesc : NULL;
	em.ndims_meta = sh.ndims;
	if (have_em)
		em.entity_month = sift_scpool_section(&em_pool);

	initStringInfo(out);
	st = sift_emit_stream_begin(out, NULL, &em, SIFT_EMIT_STREAM_POOL_CAP, CurrentMemoryContext);
	sift_emit_stream_key(st, &rec);
	sift_emit_stream_finish(st, &em);

	for (uint32 i = 0; i < nspecs; i++)
		pfree((void *) rec.nodes[i].block);
	pfree(rec.nodes);
	pfree(l2.data);
	sift_syear_free(rec.l2_years);
	pfree(rec.l2_years);
	sift_scube_free(&all);
	sift_smonth_free(&months);
	sift_sday_free(&days);
	sift_scpool_close(&l0_pool);
	if (l0_ents != NULL)
		pfree(l0_ents);
	if (have_em)
		sift_scpool_close(&em_pool);
	sift_spm_free(pm);
}

/* 1. O(1) streaming merge scale-law: 1x (128 L1 nodes) vs 4x (512 L1 nodes) across 4 participants with gidx_shift != 0 & slice_base != 0 */
static void
check_stream_merge_scale(TCheck *t, uint64 *out_peak_1x, uint64 *out_peak_4x)
{
	const uint32 nsrc = 4;
	const uint32 scales[2] = {1, 4};
	uint64		peaks[2] = {0, 0};
	SiftScopeShape sh = synth_shape(1);

	for (uint32 si = 0; si < 2; si++)
	{
		const uint32 sc = scales[si];
		const uint32 nodes_per_src = 32 * sc;
		const uint32 refs_per_node = SIFT_SCOPE_L1_MIN;	/* 16: non-coalescible so all 128 vs 512 L1 nodes stream */
		const uint32 grans_per_src = nodes_per_src * refs_per_node;
		const uint32 em_ents_per_src = 250 * sc;
		const uint32 em_months = 12;
		StringInfoData src_objs[4];
		SiftScopeMeta src_meta[4];
		SiftScopeMergeSrc msrc[4];
		SiftScopePartMapEntry parts[4];
		SiftScopeMemberKey pk = {1, 1};
		SiftScopePairMap *pm = sift_spm_build(&pk, 1, CurrentMemoryContext);
		SiftScopeBuildSpec spec = {0};
		SiftScopePool out_pool;
		SiftScopeWrite out_wr;
		MemoryContext merge_cx;
		MemoryContext old_cx;
		uint64		peak = 0;
		SiftScopeMeta merged;
		SiftScopeSection out_sec;
		const SiftScopeL2Root *r;
		SiftScopeCubeAcc cube;
		uint64		want_rows = 0;

		for (uint32 s = 0; s < nsrc; s++)
		{
			SynthNodeSpec *ns = palloc0(sizeof(*ns) * nodes_per_src);

			for (uint32 i = 0; i < nodes_per_src; i++)
			{
				ns[i] = (SynthNodeSpec) {
					.nrefs = refs_per_node,
					.first_gidx = i * refs_per_node,
					.first_member = (int64) (s * nodes_per_src + i) * 4 + 1,
					.nmembers = 4,
					.impure = true,
					.nmonths = 6,
					.ndims = 1
				};
				want_rows += (uint64) 6 * 12;
			}
			build_synth_obj(sh, 1, ns, nodes_per_src, (uint64) s + 1, grans_per_src,
							em_ents_per_src, (int64) s * (int64) em_ents_per_src + 1, em_months, &src_objs[s]);
			pfree(ns);
			tw_open(t, &src_objs[s], &src_meta[s]);
			msrc[s] = (SiftScopeMergeSrc) {.meta = &src_meta[s], .gidx_shift = s * grans_per_src};
			parts[s] = (SiftScopePartMapEntry) {(uint64) s + 1, s * grans_per_src, grans_per_src};
		}

		sift_scpool_init(&out_pool, CurrentMemoryContext, 64 * 1024);
		out_wr = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = &out_pool, .read = sift_scpool_read};
		spec.shape = sh;
		spec.time_leaf = 1;
		spec.member_leaf = 0;
		spec.ntopk_rings = 1;
		spec.flags = SIFT_SMETA_ENTITY_MONTH;
		spec.pool_limit = 64 * 1024;
		spec.output = &out_wr;

		merge_cx = sift_mem_allocset_create(CurrentMemoryContext, "test stream merge");
		old_cx = MemoryContextSwitchTo(merge_cx);
		sift_scope_merge(&(SiftScopeMergeJob) {
			.spec = &spec, .pm = pm, .parts = parts, .nparts = nsrc,
			.src = msrc, .nsrc = nsrc, .peak_bytes = &peak
		}, NULL);
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(merge_cx);
		peaks[si] = peak;

		out_sec = sift_scpool_section(&out_pool);
		TCHK(t, sift_scope_meta_open_range(&merged, &out_sec, 0), "stream_scale/%ux: merged opens", sc);
		TCHK(t, merged.hdr.nl1_nodes == nsrc * nodes_per_src,
			 "stream_scale/%ux: nl1_nodes=%u want %u", sc, merged.hdr.nl1_nodes, nsrc * nodes_per_src);
		TCHK(t, merged.hdr.nl0_slices == nsrc * grans_per_src,
			 "stream_scale/%ux: nl0_slices=%u want %u", sc, merged.hdr.nl0_slices, nsrc * grans_per_src);
		r = sift_scope_l2_find(&merged, 1, &(SiftScopeL2Root) {0});
		TCHK(t, r != NULL && r->row_count == want_rows,
			 "stream_scale/%ux: key rows=%llu want %llu", sc,
			 (unsigned long long) (r ? r->row_count : 0), (unsigned long long) want_rows);
		if (r != NULL)
		{
			TCHK(t, sift_scope_key_cube(&merged, r, SIFT_SCOPE_NO_MONTH, &cube) && cube.row_count == want_rows,
				 "stream_scale/%ux: L2 all cube matches", sc);
			sift_scube_free(&cube);
		}
		TCHK(t, sift_em_nentries(&merged.entity_month) == nsrc * em_ents_per_src * em_months,
			 "stream_scale/%ux: entity_month entries=%u want %u", sc,
			 sift_em_nentries(&merged.entity_month), nsrc * em_ents_per_src * em_months);
		{
			int64		probe_ent = (int64) (nsrc - 1) * (int64) em_ents_per_src + 1;
			SiftScopeCubeAcc ec;
			bool		have = sift_scope_entity_month_cube(&merged, probe_ent, PG_INT32_MIN + 1, PG_INT32_MAX,
															  true, false, sh, &ec);

			TCHK(t, have && ec.row_count == em_months && (int64) ec.leaf[0].sum == (int64) em_months * 7,
				 "stream_scale/%ux: entity_month probe rows=%llu sum=%lld", sc,
				 (unsigned long long) (have ? ec.row_count : 0), (long long) (have ? (int64) ec.leaf[0].sum : 0));
			if (have)
				sift_scube_free(&ec);
		}
		sift_scope_meta_close(&merged);
		sift_scpool_close(&out_pool);
		for (uint32 s = 0; s < nsrc; s++)
		{
			sift_scope_meta_close(&src_meta[s]);
			pfree(src_objs[s].data);
		}
		sift_spm_free(pm);
	}

	*out_peak_1x = peaks[0];
	*out_peak_4x = peaks[1];
	TCHK(t, peaks[0] > 0 && peaks[1] > 0 && peaks[1] <= peaks[0] * 3 / 2 + 512 * 1024,
		 "stream_scale O(1): peak_4x=%llu > 1.5*peak_1x (%llu) + 512 KiB",
		 (unsigned long long) peaks[1], (unsigned long long) peaks[0]);
	TCHK(t, peaks[1] < 8 * 1024 * 1024,
		 "stream_scale budget: peak_4x=%llu >= 8 MiB", (unsigned long long) peaks[1]);
}

/* 2. EmOut SiftScopePool scale-law: 40k vs 160k entries crosses 2 MiB inline cap and stays strictly O(1) */
static void
check_emout_pool_scale(TCheck *t, uint64 *out_em_1x, uint64 *out_em_4x)
{
	const uint32 counts[2] = {40000, 160000};
	uint64		peaks[2] = {0, 0};

	for (uint32 si = 0; si < 2; si++)
	{
		SiftScopePool sink;
		SiftScopeWrite wr = {.append = sift_scpool_write_cb, .arg = &sink};
		MemoryContext em_cx = sift_mem_allocset_create(CurrentMemoryContext, "test emout pool");
		MemoryContext old_cx;
		EmOut		eo;
		uint64		peak = 0;
		SiftScopeSection sec;

		sift_scpool_init(&sink, CurrentMemoryContext, 64 * 1024);
		old_cx = MemoryContextSwitchTo(em_cx);
		sift_em_out_init(&eo, &wr);
		for (uint32 i = 0; i < counts[si]; i++)
		{
			EmKey		k = {(int64) (i / 4) + 1, (int32) (i % 4), 0};

			sift_em_out_push(&eo, &k, (uint64) i * 16, 16, 0);
			if ((i & 4095) == 0 || i + 1 == counts[si])
			{
				uint64		cur = (uint64) MemoryContextMemAllocated(em_cx, true);

				if (cur > peak)
					peak = cur;
			}
		}
		sift_em_out_finish(&eo);
		sift_em_out_free(&eo);
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(em_cx);

		sec = sift_scpool_section(&sink);
		TCHK(t, sift_em_nentries(&sec) == counts[si],
			 "emout_scale/%u: nentries=%u want %u", counts[si], sift_em_nentries(&sec), counts[si]);
		sift_scpool_close(&sink);
		peaks[si] = peak;
	}
	*out_em_1x = peaks[0];
	*out_em_4x = peaks[1];
	TCHK(t, peaks[1] <= 6 * 1024 * 1024,
		 "emout_scale O(1): 160k peak=%llu exceeds 6 MiB (unbounded EmOut)", (unsigned long long) peaks[1]);
}

/* 3. ent_month.c hash/slot budget guard: spills before doubling past 2 MiB budget */
static void
check_ent_month_budget_guard(TCheck *t, uint64 *out_acc_peak)
{
	SiftScopeShape sh = synth_shape(0);
	MemoryContext em_cx = sift_mem_allocset_create(CurrentMemoryContext, "test em acc guard");
	const Size	budget = 2 * 1024 * 1024;
	SiftEntityMonthAcc *acc = sift_em_begin(em_cx, sh, NULL, budget, 0);
	SiftScopeCubeAcc c;
	SiftScopePool sink;
	SiftScopeWrite wr = {.append = sift_scpool_write_cb, .arg = &sink};
	uint64		peak = 0;
	bool		ok;
	SiftScopeSection sec;

	synth_fill_cube(&c, sh, 5, T0_USEC, 1);
	for (uint32 i = 0; i < 30000; i++)
	{
		sift_em_add_cube(acc, (int64) (i / 3) + 1, 202500 + (int32) (i % 3), 0, &c);
		if ((i & 255) == 0)
		{
			uint64		cur = (uint64) MemoryContextMemAllocated(em_cx, true);

			if (cur > peak)
				peak = cur;
		}
	}
	sift_scube_free(&c);
	sift_scpool_init(&sink, CurrentMemoryContext, 64 * 1024);
	ok = sift_em_finish(acc, &wr);
	sec = sift_scpool_section(&sink);
	TCHK(t, ok && sift_em_nentries(&sec) == 30000,
		 "em_budget_guard: ok=%d entries=%u want 30000", ok, sift_em_nentries(&sec));
	TCHK(t, peak <= budget * 2,
		 "em_budget_guard: peak=%llu > 2*budget (%llu)", (unsigned long long) peak, (unsigned long long) (budget * 2));
	sift_scpool_close(&sink);
	MemoryContextDelete(em_cx);
	*out_acc_peak = peak;
}

typedef struct TestEntityCtx
{
	int64		lo;
	int64		hi;
} TestEntityCtx;

static bool
test_ent_owns(void *arg, int64 member, int64 key)
{
	const TestEntityCtx *ctx = arg;

	(void) key;
	return member >= ctx->lo && member <= ctx->hi;
}

/* 4. Same-origin + cross-origin coalescing: exact collapse, Bloom bitwise-OR, and mismatched-Bloom range fallback */
static void
check_coalescing_modes(TCheck *t, uint32 *same_before, uint32 *same_after,
					   uint32 *bloom_or_nodes, uint32 *range_fb_nodes)
{
	SiftScopeShape sh = synth_shape(0);
	SiftScopeBuildSpec spec = {.shape = sh, .time_leaf = 1, .member_leaf = 0, .ntopk_rings = 1};
	SiftScopeMemberKey pk = {1, 1};
	SiftScopePairMap *pm = sift_spm_build(&pk, 1, CurrentMemoryContext);

	/* 4a. Same-origin fragmentation (1 source, 64 tiny 2-ref nodes -> collapses to 2 nodes of 64 refs) */
	{
		SynthNodeSpec ns[64];
		StringInfoData src_obj,
					out;
		SiftScopeMeta sm,
					om;
		SiftScopeMergeSrc msrc;
		SiftScopePartMapEntry part = {1, 0, 128};
		const SiftScopeL2Root *r;
		SiftScopeCubeAcc cube;
		uint64		want_rows = 0;

		for (uint32 i = 0; i < 64; i++)
		{
			ns[i] = (SynthNodeSpec) {
				.nrefs = 2, .first_gidx = i * 2, .first_member = (int64) i * 2 + 1,
				.nmembers = 2, .nmonths = 2, .ndims = 0
			};
			want_rows += 4;
		}
		build_synth_obj(sh, 1, ns, 64, 1, 128, 0, 0, 0, &src_obj);
		tw_open(t, &src_obj, &sm);
		*same_before = sm.hdr.nl1_nodes;
		msrc = (SiftScopeMergeSrc) {.meta = &sm, .gidx_shift = 0};
		initStringInfo(&out);
		sift_scope_merge(&(SiftScopeMergeJob) {.spec = &spec, .pm = pm, .parts = &part, .nparts = 1, .src = &msrc, .nsrc = 1}, &out);
		tw_open(t, &out, &om);
		*same_after = om.hdr.nl1_nodes;
		TCHK(t, *same_before == 64 && *same_after <= 4,
			 "coal_same_origin: collapsed %u -> %u nodes (want <= 4)", *same_before, *same_after);
		r = sift_scope_l2_find(&om, 1, &(SiftScopeL2Root) {0});
		TCHK(t, r != NULL && r->row_count == want_rows, "coal_same_origin: rows match");
		TCHK(t, r != NULL && sift_scope_key_cube(&om, r, SIFT_SCOPE_NO_MONTH, &cube) && cube.row_count == want_rows,
			 "coal_same_origin: L2 cube matches");
		sift_scube_free(&cube);
		for (int64 m = 1; m < 129; m++)
		{
			bool		hit = false;

			for (uint32 j = 0; r != NULL && j < r->l1_count; j++)
				hit |= sift_scope_node_has_member(&om, &om.nodes[r->l1_first + j], m);
			TCHK(t, hit, "coal_same_origin: member %lld missing (false negative)", (long long) m);
		}
		sift_scope_meta_close(&om);
		sift_scope_meta_close(&sm);
		pfree(out.data);
		pfree(src_obj.data);
	}

	/* 4b. Bloom bitwise-OR coalescing (same bloom_len = 64 B, 40 + 40 members, cross-origin) */
	{
		SynthNodeSpec ns0 = {.nrefs = 4, .first_gidx = 0, .first_member = 1000, .nmembers = 40, .nmonths = 2};
		SynthNodeSpec ns1 = {.nrefs = 4, .first_gidx = 0, .first_member = 2000, .nmembers = 40, .nmonths = 2};
		StringInfoData o0,
					o1,
					out;
		SiftScopeMeta m0,
					m1,
					om;
		SiftScopeMergeSrc msrc[2];
		SiftScopePartMapEntry parts[2] = {{1, 0, 4}, {2, 4, 4}};
		const SiftScopeL2Root *r;
		const SiftScopeL1Node *nd;
		uint32		fps = 0;
		TestEntityCtx ectx = {1000, 2039};
		SiftScopeEntity ent = {.arg = &ectx, .owns = test_ent_owns};
		int64		probe_changed[2] = {1005, 99999};
		SiftScopeEdit ed;

		build_synth_obj(sh, 1, &ns0, 1, 1, 4, 0, 0, 0, &o0);
		build_synth_obj(sh, 1, &ns1, 1, 2, 4, 0, 0, 0, &o1);
		tw_open(t, &o0, &m0);
		tw_open(t, &o1, &m1);
		TCHK(t, (m0.nodes[0].flags & SIFT_L1_HAS_BLOOM) && m0.nodes[0].bloom_len == 64 &&
			 (m1.nodes[0].flags & SIFT_L1_HAS_BLOOM) && m1.nodes[0].bloom_len == 64,
			 "coal_bloom_or: source nodes are 64B Bloom (%u, %u)", m0.nodes[0].bloom_len, m1.nodes[0].bloom_len);
		msrc[0] = (SiftScopeMergeSrc) {.meta = &m0, .gidx_shift = 0};
		msrc[1] = (SiftScopeMergeSrc) {.meta = &m1, .gidx_shift = 4};
		initStringInfo(&out);
		sift_scope_merge(&(SiftScopeMergeJob) {.spec = &spec, .pm = pm, .parts = parts, .nparts = 2, .src = msrc, .nsrc = 2}, &out);
		tw_open(t, &out, &om);
		*bloom_or_nodes = om.hdr.nl1_nodes;
		r = sift_scope_l2_find(&om, 1, &(SiftScopeL2Root) {0});
		nd = &om.nodes[0];
		TCHK(t, om.hdr.nl1_nodes == 1 && (nd->flags & SIFT_L1_HAS_BLOOM) != 0 && nd->bloom_len == 64,
			 "coal_bloom_or: collapsed to 1 node preserving 64B Bloom (nodes=%u flags=%x blen=%u)",
			 om.hdr.nl1_nodes, nd->flags, nd->bloom_len);
		TCHK(t, r != NULL && r->row_count == 8, "coal_bloom_or: rows=%llu want 8", (unsigned long long) (r ? r->row_count : 0));
		for (int64 m = 1000; m < 1040; m++)
			TCHK(t, sift_scope_node_has_member(&om, nd, m), "coal_bloom_or: missing member %lld", (long long) m);
		for (int64 m = 2000; m < 2040; m++)
			TCHK(t, sift_scope_node_has_member(&om, nd, m), "coal_bloom_or: missing member %lld", (long long) m);
		for (int64 p = 1100; p < 1900; p++)
			fps += sift_scope_node_has_member(&om, nd, p);
		TCHK(t, fps < 200, "coal_bloom_or: FP count %u / 800 too high", fps);
		sift_scope_overlay_classify(&om, r, 1, &ent, probe_changed, NULL, 2, &ed);
		TCHK(t, !ed.exact, "coal_bloom_or: overlay classify marks Bloom hit as non-exact (OLD_MAYBE)");
		sift_scope_edit_free(&ed);
		sift_scope_meta_close(&om);
		sift_scope_meta_close(&m0);
		sift_scope_meta_close(&m1);
		pfree(out.data);
		pfree(o0.data);
		pfree(o1.data);
	}

	/* 4c. Fragmented mismatched-Bloom -> clean range-only fallback (bloom_len == 0, SIFT_L1_HAS_BLOOM cleared) */
	{
		SynthNodeSpec ns[2] = {
			{.nrefs = 4, .first_gidx = 0, .first_member = 100, .nmembers = 40, .nmonths = 2},	/* 64 B Bloom */
			{.nrefs = 4, .first_gidx = 4, .first_member = 500, .nmembers = 90, .nmonths = 2}	/* 128 B Bloom */
		};
		StringInfoData src_obj,
					out;
		SiftScopeMeta sm,
					om;
		SiftScopeMergeSrc msrc;
		SiftScopePartMapEntry part = {1, 0, 8};
		const SiftScopeL2Root *r;
		const SiftScopeL1Node *nd;
		TestEntityCtx ectx = {100, 589};
		SiftScopeEntity ent = {.arg = &ectx, .owns = test_ent_owns};
		int64		out_of_range = 9999;
		SiftScopeEdit ed;

		build_synth_obj(sh, 1, ns, 2, 1, 8, 0, 0, 0, &src_obj);
		tw_open(t, &src_obj, &sm);
		TCHK(t, sm.nodes[0].bloom_len == 64 && sm.nodes[1].bloom_len == 128,
			 "coal_range_fb: source blooms %u and %u", sm.nodes[0].bloom_len, sm.nodes[1].bloom_len);
		msrc = (SiftScopeMergeSrc) {.meta = &sm, .gidx_shift = 0};
		initStringInfo(&out);
		sift_scope_merge(&(SiftScopeMergeJob) {.spec = &spec, .pm = pm, .parts = &part, .nparts = 1, .src = &msrc, .nsrc = 1}, &out);
		tw_open(t, &out, &om);
		*range_fb_nodes = om.hdr.nl1_nodes;
		r = sift_scope_l2_find(&om, 1, &(SiftScopeL2Root) {0});
		nd = &om.nodes[0];
		TCHK(t, om.hdr.nl1_nodes == 1 && nd->bloom_len == 0 && !(nd->flags & SIFT_L1_HAS_BLOOM) &&
			 nd->member_lo == 100 && nd->member_hi == 589,
			 "coal_range_fb: collapsed to 1 range-only node (nodes=%u flags=%x blen=%u range=[%lld,%lld])",
			 om.hdr.nl1_nodes, nd->flags, nd->bloom_len, (long long) nd->member_lo, (long long) nd->member_hi);
		for (int64 m = 100; m < 140; m++)
			TCHK(t, sift_scope_node_has_member(&om, nd, m), "coal_range_fb: missing member %lld", (long long) m);
		for (int64 m = 500; m < 590; m++)
			TCHK(t, sift_scope_node_has_member(&om, nd, m), "coal_range_fb: missing member %lld", (long long) m);
		TCHK(t, !sift_scope_node_has_member(&om, nd, 99) && !sift_scope_node_has_member(&om, nd, 590),
			 "coal_range_fb: out-of-range members pruned");
		sift_scope_overlay_classify(&om, r, 1, &ent, &out_of_range, NULL, 1, &ed);
		TCHK(t, ed.exact && ed.nadded == 0 && ed.nremoved == 0,
			 "coal_range_fb: out-of-range overlay classify stays exact");
		sift_scope_edit_free(&ed);
		sift_scope_meta_close(&om);
		sift_scope_meta_close(&sm);
		pfree(out.data);
		pfree(src_obj.data);
	}
	sift_spm_free(pm);
}

/* Configure TWorld with production shape: dims + 2 rollups + minmax + days, ndsets = 0 (deferred l1_rows) */
static void
tw_apply_prod_shape(TWorld *w, bool sparse_excl)
{
	w->shape.nrollups = 2;
	w->shape.rollup[0] = (SiftScopeRollupDef) {2, {0, 1}};
	w->shape.rollup[1] = (SiftScopeRollupDef) {1, {1}};
	w->shape.ndsets = 0;
	w->shape.minmax = true;
	for (uint32 gi = 0; gi < w->ngran; gi++)
	{
		TGran	   *g = &w->g[gi];
		SiftScopeRows r;

		if (sparse_excl && w->spec.null_filtered)
			for (uint32 i = 0; i < g->n; i++)
				g->soft[i] = ((gi + i) % 37 == 0) ? 1 : 0;
		sift_scube_free(&g->cube);
		sift_smonth_free(&g->months);
		sift_sday_free(&g->days);
		tw_gran_rows_of(g, &r);
		sift_scube_init(&g->cube, w->shape);
		sift_smonth_init(&g->months);
		sift_sday_init(&g->days);
		sift_scube_add_rows(&g->cube, &r, NULL, g->n, NULL, w->bin_cut);
		sift_smonth_add_rows(&g->months, w->shape, &r, NULL, g->n, NULL, w->bin_cut);
		sift_sday_add_rows(&g->days, w->shape, &r, NULL, g->n, NULL, w->bin_cut);
	}
}

static bool
day_cube_matches_month(const SiftScopeCubeAcc *day, const SiftScopeCubeAcc *mo)
{
	if (day->row_count != mo->row_count || day->has_time != mo->has_time)
		return false;
	if (day->has_time && (day->time_min != mo->time_min || day->time_max != mo->time_max))
		return false;
	for (uint32 m = 0; m < mo->shape.nmeas; m++)
	{
		const SiftScopeLeafAgg *x = &day->leaf[m],
				   *y = &mo->leaf[m];
		bool		has = mo->row_count > y->nnull;

		if (x->nnull != y->nnull || x->sum != y->sum || sift_f8_cmp(x->sum_f, y->sum_f) != 0)
			return false;
		if (has && (x->min != y->min || x->max != y->max))
			return false;
	}
	return true;
}

/* Exact batched single-pass parity check for DUAL_EXCL scopes: live all-time/months/dayblocks + SEC_SCOPE_EXCL */
static void
check_dual_excl_meta(TCheck *t, const TWorld *w, const SiftScopeMeta *m, SiftScopePairMap *pm, const char *label)
{
	const uint32 batch = 32;
	uint32		present_keys = 0;
	int32		m0 = sift_scope_month_of(T0_USEC) - 1;
	int32		m1 = m0 + (int32) w->spec.months + 3;
	MemoryContext chk_cx = sift_mem_allocset_create(CurrentMemoryContext, "test dual excl check");

	for (uint32 base = 0; base < pm->nkeys; base += batch)
	{
		uint32		cnt = Min(batch, pm->nkeys - base);
		MemoryContext old_cx = MemoryContextSwitchTo(chk_cx);
		SiftScopeCubeAcc *l_all = palloc0(sizeof(*l_all) * cnt),
				   *e_all = palloc0(sizeof(*e_all) * cnt);
		SiftScopeMonthTable *l_mo = palloc0(sizeof(*l_mo) * cnt),
				   *e_mo = palloc0(sizeof(*e_mo) * cnt);

		for (uint32 j = 0; j < cnt; j++)
		{
			sift_scube_init(&l_all[j], w->shape);
			sift_scube_init(&e_all[j], w->shape);
			sift_smonth_init(&l_mo[j]);
			sift_smonth_init(&e_mo[j]);
		}
		for (uint32 gi = 0; gi < w->ngran; gi++)
		{
			const TGran *g = &w->g[gi];
			SiftScopeRows r;
			SiftScopeDictMap map = {{w->dmap[g->part]}, {TW_NSTR}};

			if (g->retired)
				continue;
			tw_gran_rows_of(g, &r);
			for (uint32 ri = 0; ri < g->n; ri++)
			{
				uint64		lo,
							hi;
				bool		is_excl = w->spec.null_filtered && g->soft[ri];

				if (g->mnull[ri] || !sift_spm_find(pm, g->member[ri], &lo, &hi))
					continue;
				for (uint64 q = lo; q < hi; q++)
				{
					uint32		ord = pm->key_ordinals[q];

					if (ord < base || ord >= base + cnt)
						continue;
					sift_scube_add_row(is_excl ? &e_all[ord - base] : &l_all[ord - base], &r, ri, &map, w->bin_cut);
					if (!g->tnull[ri])
						sift_smonth_add_rows(is_excl ? &e_mo[ord - base] : &l_mo[ord - base],
											 w->shape, &r, &ri, 1, &map, w->bin_cut);
				}
			}
		}
		for (uint32 j = 0; j < cnt; j++)
		{
			int64		key = pm->scope_keys[base + j];
			const SiftScopeL2Root *r = sift_scope_l2_find(m, key, &(SiftScopeL2Root) {0});
			bool		has_live = l_all[j].row_count > 0;
			bool		has_excl = e_all[j].row_count > 0;
			uint32		ord;
			SiftScopeCubeAcc got;

			TCHK(t, (has_live || has_excl) == (r != NULL),
				 "%s: key %lld %s (live=%d excl=%d)", label, (long long) key,
				 r != NULL ? "present" : "missing", has_live, has_excl);
			if (r == NULL)
				continue;
			present_keys++;
			ord = sift_scope_root_ordinal(m, r);
			TCHK(t, r->row_count == l_all[j].row_count,
				 "%s: key %lld rows=%llu want=%llu", label, (long long) key,
				 (unsigned long long) r->row_count, (unsigned long long) l_all[j].row_count);
			if (has_live)
			{
				TCHK(t, sift_scope_key_cube(m, r, SIFT_SCOPE_NO_MONTH, &got) && sift_scube_equal(&got, &l_all[j]),
					 "%s: key %lld live all-time cube differs", label, (long long) key);
				sift_scube_free(&got);
			}
			{
				bool		eg = sift_scope_excl_cube(m, ord, SIFT_SCOPE_NO_MONTH, true, &got);

				TCHK(t, eg == has_excl, "%s: key %lld excl all-time presence", label, (long long) key);
				if (eg && has_excl)
					TCHK(t, sift_scube_equal(&got, &e_all[j]), "%s: key %lld excl all-time cube differs", label, (long long) key);
				if (eg)
					sift_scube_free(&got);
			}
			for (int32 mo = m0; mo < m1; mo++)
			{
				const SiftScopeCubeAcc *lm = sift_smonth_find(&l_mo[j], mo);
				const SiftScopeCubeAcc *em = sift_smonth_find(&e_mo[j], mo);
				bool		gh = sift_scope_key_cube(m, r, mo, &got);

				TCHK(t, (lm != NULL) == gh, "%s: key %lld month %d live presence", label, (long long) key, mo);
				if (lm != NULL && gh)
				{
					int32		dlo = sift_scope_day_of(sift_scope_month_start(mo));
					int32		dhi = sift_scope_day_of(sift_scope_month_end(mo)) - 1;
					SiftScopeCubeAcc dgot;
					bool		dh = sift_scope_key_dayrange_cube(m, ord, dlo, dhi, &dgot);

					TCHK(t, sift_scube_equal(&got, lm), "%s: key %lld month %d live cube differs", label, (long long) key, mo);
					TCHK(t, dh && day_cube_matches_month(&dgot, lm),
						 "%s: key %lld month %d dayblock cube differs", label, (long long) key, mo);
					if (dh)
						sift_scube_free(&dgot);
				}
				if (gh)
					sift_scube_free(&got);

				gh = sift_scope_excl_cube(m, ord, mo, true, &got);
				TCHK(t, (em != NULL) == gh, "%s: key %lld month %d excl presence", label, (long long) key, mo);
				if (em != NULL && gh)
					TCHK(t, sift_scube_equal(&got, em), "%s: key %lld month %d excl cube differs", label, (long long) key, mo);
				if (gh)
					sift_scube_free(&got);
			}
		}
		MemoryContextSwitchTo(old_cx);
		MemoryContextReset(chk_cx);
	}
	MemoryContextDelete(chk_cx);
	TCHK(t, m->hdr.nkeys == present_keys, "%s: nkeys=%u want %u", label, m->hdr.nkeys, present_keys);
}

typedef struct DualExclRun
{
	TWorld		w;
	SiftScopePairMap *pm;
	SiftScopePool pool;
	SiftScopeWrite wr;
	SiftScopeBuildSpec spec;
	SiftScopeBuildStats st;
	SiftScopeMeta m;
} DualExclRun;

/* A production-shape world and a sparse DUAL_EXCL build spec under budget that writes to a pool of pool_cap bytes */
static void
dual_excl_begin(TCheck *t, DualExclRun *r, const TWorldSpec *ws, bool sparse_excl, uint64 budget, uint32 pool_cap,
				uint64 *end_peak)
{
	*r = (DualExclRun) {0};
	tw_gen(&r->w, t, ws);
	tw_apply_prod_shape(&r->w, sparse_excl);
	r->pm = tw_pm(&r->w);
	sift_scpool_init(&r->pool, CurrentMemoryContext, pool_cap);
	r->wr = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = &r->pool, .read = sift_scpool_read};
	tw_spec(&r->w, &r->spec, 0);
	r->spec.flags = (r->spec.flags & ~SIFT_SMETA_NULL_FILTERED) | SIFT_SMETA_DUAL_EXCL;
	r->spec.mem_budget = budget;
	r->spec.pool_limit = pool_cap;
	r->spec.output = &r->wr;
	r->spec.end_peak_bytes = end_peak;
}

static void
dual_excl_open(TCheck *t, DualExclRun *r, const char *label)
{
	SiftScopeSection sec = sift_scpool_section(&r->pool);

	TCHK(t, sift_scope_meta_open_range(&r->m, &sec, 0), "%s: meta opens", label);
	check_dual_excl_meta(t, &r->w, &r->m, r->pm, label);
}

static void
dual_excl_free(DualExclRun *r)
{
	sift_scope_meta_close(&r->m);
	sift_scpool_close(&r->pool);
	sift_spm_free(r->pm);
	tw_free(&r->w);
}

/* 5a. 512 keys, dims, rollups, 36 months, deferred l1_rows, sparse DUAL_EXCL: before its keys a build holds no chunks it freed */
static void
check_build_end_multikey_budget(TCheck *t, uint64 budget, uint64 *out_pre_end, uint64 *out_end_peak)
{
	TWorldSpec	ws = {
		.nmembers = 512, .maxrows = 240, .granule_rows = 256, .nparts = 4,
		.months = 36, .nkeys = 512, .keys_per_member = 4, .null_filtered = true
	};
	DualExclRun r;
	MemoryContext build_cx,
				old_cx;
	SiftScopeBuild *b;
	SiftScopeGranSource src;
	MemoryContextCounters held = {0};
	uint64		pre_end = 0,
				end_peak = 0;

	dual_excl_begin(t, &r, &ws, true, budget, 64 * 1024, &end_peak);
	old_cx = CurrentMemoryContext;
	build_cx = sift_mem_allocset_create(old_cx, "test build_end multikey");
	MemoryContextSwitchTo(build_cx);
	b = sift_scope_build_begin(&r.spec, r.pm);
	MemoryContextSwitchTo(old_cx);
	src = tw_source(&r.w);
	tw_dict_maps(&r.w, b);
	r.w.cur_pm = r.pm;
	for (uint32 p = 0; p < r.w.nparts; p++)
	{
		uint32		base = sift_scope_build_add_part(b, r.w.part_gen[p], r.w.part_n[p]);

		for (uint32 gi = 0; gi < r.w.part_n[p]; gi++)
			sift_scope_build_on_granule(b, &src, base + gi);
	}
	pre_end = (uint64) MemoryContextMemAllocated(build_cx, true);
	MemoryContextMemConsumed(build_cx, &held);
	TCHK(t, held.freespace <= held.totalspace / 8, "build_end_multikey: the build holds %zu free of %zu bytes before its keys at a budget of %llu",
		 held.freespace, held.totalspace, (unsigned long long) budget);
	sift_scope_build_end(b, NULL, &r.st);
	MemoryContextDelete(build_cx);

	*out_pre_end = pre_end;
	*out_end_peak = end_peak;
	OUTL(t, "build_end_5a budget=%llu pre_end=%llu end_peak=%llu delta=%lld peak_live=%llu evictions=%llu l1_flushes=%llu l2_spills=%llu pure=%llu impure=%llu runs=%llu free=%zu/%zu",
		 (unsigned long long) budget, (unsigned long long) pre_end, (unsigned long long) end_peak,
		 (long long) end_peak - (long long) pre_end,
		 (unsigned long long) r.st.peak_live, (unsigned long long) r.st.evictions,
		 (unsigned long long) r.st.l1_flushes, (unsigned long long) r.st.l2_spills,
		 (unsigned long long) r.st.pure, (unsigned long long) r.st.impure, (unsigned long long) r.st.runs, held.freespace, held.totalspace);
	TCHK(t, end_peak > 0 && end_peak < 2 * r.spec.mem_budget,
		 "build_end_multikey: end_peak=%llu >= 2*budget (%llu)",
		 (unsigned long long) end_peak, (unsigned long long) (2 * r.spec.mem_budget));
	TCHK(t, end_peak <= pre_end + 4 * 1024 * 1024,
		 "build_end_multikey: end_peak=%llu spiked >4 MiB above pre_end=%llu",
		 (unsigned long long) end_peak, (unsigned long long) pre_end);
	dual_excl_open(t, &r, "build_end_multikey");
	dual_excl_free(&r);
}

/* 5. Multi-key deferred-l1_rows build_end O(1 key) RAM bound + streaming L1 coalescing parity */
static void
check_build_end_multikey_mem(TCheck *t, uint64 *out_pre_end, uint64 *out_end_peak, uint64 *out_coal_peak)
{
	uint64		small[2] = {0};

	check_build_end_multikey_budget(t, 16 * 1024 * 1024, out_pre_end, out_end_peak);
	check_build_end_multikey_budget(t, 2 * 1024 * 1024, &small[0], &small[1]);
	/* 5b. Eviction + streaming L1 coalescing with final open L1 node under tiny budget */
	{
		TWorldSpec	ws = {
			.nmembers = 96, .maxrows = 120, .granule_rows = 128, .nparts = 4,
			.months = 18, .nkeys = 16, .keys_per_member = 4, .null_filtered = true
		};
		DualExclRun r;
		uint64		coal_peak = 0;

		dual_excl_begin(t, &r, &ws, false, 256 * 1024, 32 * 1024, &coal_peak);
		tw_build(&r.w, &r.spec, r.pm, true, NULL, &r.st);
		*out_coal_peak = coal_peak;
		TCHK(t, r.st.evictions > 0, "build_end_coal: expected evictions > 0");
		TCHK(t, coal_peak > 0 && coal_peak < 4 * 1024 * 1024,
			 "build_end_coal: coal_peak=%llu >= 4 MiB", (unsigned long long) coal_peak);
		dual_excl_open(t, &r, "build_end_coal");
		TCHK(t, r.m.hdr.nl1_nodes <= r.st.l1_flushes,
			 "build_end_coal: nl1_nodes=%u > l1_flushes=%llu", r.m.hdr.nl1_nodes, (unsigned long long) r.st.l1_flushes);
		dual_excl_free(&r);
	}
}

void
scope_scenario_stream_merge(TCheck *t)
{
	uint64		peak_1x = 0,
				peak_4x = 0,
				em_1x = 0,
				em_4x = 0,
				acc_peak = 0,
				be_pre = 0,
				be_peak = 0,
				be_coal = 0;
	uint32		same_before = 0,
				same_after = 0,
				bloom_or_nodes = 0,
				range_fb_nodes = 0;

	check_stream_merge_scale(t, &peak_1x, &peak_4x);
	check_emout_pool_scale(t, &em_1x, &em_4x);
	check_ent_month_budget_guard(t, &acc_peak);
	check_coalescing_modes(t, &same_before, &same_after, &bloom_or_nodes, &range_fb_nodes);
	check_build_end_multikey_mem(t, &be_pre, &be_peak, &be_coal);
	OUTL(t, "stream_merge merge_peak_1x=%llu merge_peak_4x=%llu emout_peak_1x=%llu emout_peak_4x=%llu em_acc_peak=%llu coal_same=%u->%u bloom_or=%u range_fb=%u build_end_pre=%llu build_end_peak=%llu build_end_coal_peak=%llu",
		 (unsigned long long) peak_1x, (unsigned long long) peak_4x,
		 (unsigned long long) em_1x, (unsigned long long) em_4x,
		 (unsigned long long) acc_peak,
		 same_before, same_after, bloom_or_nodes, range_fb_nodes,
		 (unsigned long long) be_pre, (unsigned long long) be_peak, (unsigned long long) be_coal);
}

#endif							/* SIFT_TESTING */

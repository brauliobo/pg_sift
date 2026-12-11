/*
 * col/f2/cube/test/merge.c - the scenario of sift._test_scope_summary (col/f2/cube/test/core.c) about the merge of the objects of several builders (col/f2/cube/merge.c):
 * the participants of a parallel build, each over the parts it claimed and numbering granules as the whole build does, and the parts of an index build, each
 * summarized alone while it was written. The merged object answers as the brute force does and as the serial build does: the same keys, rows, months,
 * rings (entries and partial flags), granules of each month, day and year cubes, route and per-entity months; every level-0 slice is named by one node.
 * Also the scenario spans: the runs a build writes past its budget (col/f2/cube/build_run.c), cut between two granules or two keys of one, merge to that object.
 */
/* check-memory: allow-allocs the arrays follow the rows of a synthetic table of a few thousand rows that a test builds */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "core/cmp.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/test/world.h"

extern void scope_scenario_merge(TCheck *t);
extern void scope_scenario_spans(TCheck *t);

typedef struct MergeCase
{
	const char *name;
	TWorldSpec	world;
	uint32		flags;
} MergeCase;

static const MergeCase cases[] = {
	{"plain", {.nmembers = 700, .maxrows = 50, .long_pct = 3, .granule_rows = 64, .nparts = 5, .months = 9, .nkeys = 30, .keys_per_member = 3, .nrings = 2}, SIFT_SMETA_ENTITY_MONTH},
	{"primary", {.nmembers = 800, .maxrows = 60, .long_pct = 2, .granule_rows = 64, .nparts = 4, .months = 8, .nkeys = 40, .clustered_pp = true, .multi_pct = 30}, SIFT_SMETA_CLUSTERED_PP},
	{"rich", {.nmembers = 500, .maxrows = 40, .long_pct = 4, .granule_rows = 48, .nparts = 6, .months = 7, .nkeys = 25, .keys_per_member = 2, .rich = true, .nrings = 1}, 0},
	{"filtered", {.nmembers = 600, .maxrows = 40, .long_pct = 3, .granule_rows = 64, .nparts = 4, .months = 6, .nkeys = 20, .keys_per_member = 2, .null_filtered = true}, 0},
};

/* The world's source for a builder that numbers the granules of its parts from 0: granule g of the builder is granule g + shift of the world */
typedef struct Shifted
{
	SiftScopeGranSource in;
	uint32		shift;
} Shifted;

static void
sh_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	Shifted    *s = arg;

	s->in.head(s->in.arg, gidx + s->shift, h);
}

static void
sh_cube(void *arg, uint32 gidx, SiftScopeGranCube *c)
{
	Shifted    *s = arg;

	s->in.cube(s->in.arg, gidx + s->shift, c);
}

static uint32
sh_tail_ring(void *arg, uint32 gidx, uint32 ring, uint32 max, SiftScopeTail *out)
{
	Shifted    *s = arg;

	return s->in.tail_ring(s->in.arg, gidx + s->shift, ring, max, out);
}

static void
sh_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	Shifted    *s = arg;

	s->in.rows(s->in.arg, gidx + s->shift, r, map);
}

static uint32
sh_runs(void *arg, uint32 gidx, SiftEntHome *out)
{
	Shifted    *s = arg;

	return s->in.runs(s->in.arg, gidx + s->shift, out);
}

/* The builder of the granules of parts [p0, p1): every part registered (granules numbered as the whole build does), or only those (numbered from 0) */
static void
build_parts(TWorld *w, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, uint32 p0, uint32 p1, bool all_parts, StringInfo out)
{
	SiftScopeBuild *b = sift_scope_build_begin(spec, pm);
	Shifted		sh = {tw_source(w), all_parts ? 0 : w->part_base[p0]};
	SiftScopeGranSource src = {&sh, sh_head, sh_cube, sh_tail_ring, sh_rows, sh_runs, NULL};

	tw_dict_maps(w, b);
	w->cur_pm = pm;
	for (uint32 p = all_parts ? 0 : p0; p < (all_parts ? w->nparts : p1); p++)
		(void) sift_scope_build_add_part(b, w->part_gen[p], w->part_n[p]);
	for (uint32 p = p0; p < p1; p++)
		for (uint32 g = 0; g < w->part_n[p]; g++)
		{
			const uint32 gidx = all_parts ? w->part_base[p] + g : w->part_base[p] - w->part_base[p0] + g;

			sift_scope_build_on_granule(b, &src, gidx);
		}
	initStringInfo(out);
	sift_scope_build_end(b, out, NULL);
}

static uint32
ring_of(const SiftScopeMeta *m, const SiftScopeL2Root *r, uint32 ring, SiftScopeNewest *out)
{
	return sift_scope_ring_present(m, r, ring) ? sift_scope_topk_get_ring(m, r, ring, out) : 0;
}

/* The granules of each month of a key, by granule index: month id << 32 | gidx, ascending */
static uint32
month_granules(const SiftScopeMeta *m, const SiftScopeL2Root *r, uint64 **out)
{
	uint32		nref = sift_scope_key_refs(m, r, NULL),
				nb = sift_scope_monthmap_nmonths(m, r),
				n = 0;
	SiftScopeGranRef *refs = palloc(sizeof(*refs) * Max(nref, 1));
	SiftScopeMonthBucket *bk = palloc(sizeof(*bk) * Max(nb, 1));
	uint32	   *ords = palloc(sizeof(uint32) * Max(nref, 1));

	*out = palloc(sizeof(uint64) * Max(nref * Max(nb, 1), 1));
	(void) sift_scope_key_refs(m, r, refs);
	nb = sift_scope_monthmap_ngranules(m, r) == 0 ? 0 : sift_scope_monthmap_buckets(m, r, bk, nb);
	for (uint32 i = 0; i < nb; i++)
	{
		uint32		ng = sift_scope_monthmap_bucket_granules(m, r, &bk[i], ords, nref);

		for (uint32 g = 0; g < ng; g++)
			if (ords[g] < nref)
				(*out)[n++] = (uint64) (uint32) bk[i].month_id << 32 | refs[ords[g]].global_granule_idx;
	}
	qsort(*out, n, sizeof(uint64), sift_cmp_u64);
	pfree(refs);
	pfree(bk);
	pfree(ords);
	return n;
}

/* Every slice is named by exactly one node, every node of at most SIFT_SCOPE_L1_CAP refs */
static void
check_slices(TCheck *t, const SiftScopeMeta *m, const char *label)
{
	uint8	   *named = palloc0(Max(m->hdr.nl0_slices, 1));

	for (uint32 k = 0; k < m->hdr.nl1_nodes; k++)
	{
		SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
		uint32		n = m->nodes[k].nrefs;

		TCHK(t, n >= 1 && n <= SIFT_SCOPE_L1_CAP, "%s: node %u of %u refs", label, k, n);
		n = sift_scope_node_refs(m, &m->nodes[k], refs);
		for (uint32 i = 0; i < n; i++)
		{
			TCHK(t, refs[i].global_granule_idx < m->hdr.total_granules, "%s: node %u names granule %u of %llu", label, k, refs[i].global_granule_idx,
				 (unsigned long long) m->hdr.total_granules);
			if (SIFT_SCOPE_REF_SLICED(refs[i].slice_id) && refs[i].slice_id < m->hdr.nl0_slices)
			{
				named[refs[i].slice_id]++;
				TCHK(t, m->slices[refs[i].slice_id].global_granule_idx == refs[i].global_granule_idx, "%s: slice %u is of granule %u, its ref of %u", label,
					 refs[i].slice_id, m->slices[refs[i].slice_id].global_granule_idx, refs[i].global_granule_idx);
			}
		}
	}
	for (uint32 i = 0; i < m->hdr.nl0_slices; i++)
		TCHK(t, named[i] == 1, "%s: slice %u is named %u times", label, i, named[i]);
	pfree(named);
}

/* The merged object against the serial one: what a read gets of every key and every entity */
static void
check_like_serial(TCheck *t, TWorld *w, const SiftScopeMeta *s, const SiftScopeMeta *m, SiftScopePairMap *pm, uint32 nsrc, const char *label)
{
	int32		m0 = sift_scope_month_of(T0_USEC) - 1;

	TCHK(t, s->hdr.nkeys == m->hdr.nkeys && s->hdr.total_granules == m->hdr.total_granules && s->hdr.nparts == m->hdr.nparts && s->ntopk_rings == m->ntopk_rings,
		 "%s: keys %u/%u granules %llu/%llu", label, s->hdr.nkeys, m->hdr.nkeys, (unsigned long long) s->hdr.total_granules, (unsigned long long) m->hdr.total_granules);
	TCHK(t, ((s->hdr.flags ^ m->hdr.flags) & ~SIFT_SMETA_OFF64) == 0, "%s: flags %x, serial %x", label, m->hdr.flags, s->hdr.flags);
	TCHK(t, sift_scope_sections_equal(&s->ent_route, &m->ent_route), "%s: the route is not the serial one", label);
	TCHK(t, sift_scope_sections_equal(&s->member_keys, &m->member_keys), "%s: the member keys are not the serial ones", label);
	for (uint32 k = 0; k < Min(s->hdr.nkeys, m->hdr.nkeys); k++)
	{
		const SiftScopeL2Root *a = sift_scope_root_at(s, k, &(SiftScopeL2Root) {0}),
				   *b = sift_scope_root_at(m, k, &(SiftScopeL2Root) {0});
		const uint32 mask = SIFT_L2_SINGLE_L1 | SIFT_L2_HAS_MONTHMAP;
		uint64	   *ga,
				   *gb;
		uint32		na,
					nb;

		TCHK(t, a->scope_key == b->scope_key && a->row_count == b->row_count && (uint32) llabs((int64) a->member_count - b->member_count) <= Max(a->l1_count, b->l1_count) + nsrc &&
			 a->time_min == b->time_min &&
			 a->time_max == b->time_max && a->nmonths == b->nmonths && (a->flags & ~mask) == (b->flags & ~mask),
			 "%s: key %lld root differs (rows %llu/%llu members %u/%u flags %x/%x)", label, (long long) a->scope_key, (unsigned long long) a->row_count,
			 (unsigned long long) b->row_count, a->member_count, b->member_count, a->flags, b->flags);
		for (uint32 r = 0; r < s->ntopk_rings; r++)
		{
			SiftScopeNewest ea[SIFT_SCOPE_TOPK_CAP],
						eb[SIFT_SCOPE_TOPK_CAP];
			uint32		ka = ring_of(s, a, r, ea),
						kb = ring_of(m, b, r, eb);

			TCHK(t, ka == kb && memcmp(ea, eb, sizeof(*ea) * ka) == 0 && sift_scope_ring_partial(a, r) == sift_scope_ring_partial(b, r) &&
				 sift_scope_ring_excl_mask(s, a, r) == sift_scope_ring_excl_mask(m, b, r),
				 "%s: key %lld ring %u: %u/%u entries, partial %d/%d", label, (long long) a->scope_key, r, ka, kb, sift_scope_ring_partial(a, r), sift_scope_ring_partial(b, r));
		}
		na = month_granules(s, a, &ga);
		nb = month_granules(m, b, &gb);
		TCHK(t, (na == nb && memcmp(ga, gb, sizeof(uint64) * na) == 0) || (na <= 1 && nb <= 1), "%s: key %lld month map: %u/%u granules", label, (long long) a->scope_key, na, nb);
		pfree(ga);
		pfree(gb);
		for (int32 mo = m0; s->hdr.time_leaf >= 0 && mo < m0 + (int32) w->spec.months + 3; mo += 12)
		{
			SiftScopeCubeAcc ca,
						cb;
			const int32 y = sift_scope_year_of(mo);
			bool		ha = sift_scope_key_year_cube(s, k, y, &ca),
						hb = sift_scope_key_year_cube(m, k, y, &cb);

			TCHK(t, ha == hb && (!ha || sift_scube_equal(&ca, &cb)), "%s: key %lld year %d differs", label, (long long) a->scope_key, y);
			if (ha)
				sift_scube_free(&ca);
			if (hb)
				sift_scube_free(&cb);
		}
		if (s->hdr.time_leaf >= 0)
		{
			SiftScopeCubeAcc ca,
						cb;
			const int32 d0 = (int32) (T0_USEC / DAY_USEC) - 40,
						d1 = d0 + 31 * ((int32) w->spec.months + 3);
			bool		ha = sift_scope_key_dayrange_cube(s, k, d0, d1, &ca),
						hb = sift_scope_key_dayrange_cube(m, k, d0, d1, &cb);

			TCHK(t, ha == hb && (!ha || sift_scube_equal(&ca, &cb)), "%s: key %lld days differ", label, (long long) a->scope_key);
			if (ha)
				sift_scube_free(&ca);
			if (hb)
				sift_scube_free(&cb);
		}
	}
	for (uint32 i = 0; (s->hdr.flags & SIFT_SMETA_ENTITY_MONTH) && i < pm->nmembers; i++)
	{
		int32		ma[64],
					mb[64];
		uint32		na = sift_scope_entity_months(s, pm->member_ids[i], true, true, ma, lengthof(ma)),
					nb = sift_scope_entity_months(m, pm->member_ids[i], true, true, mb, lengthof(mb));
		SiftScopeCubeAcc ca,
					cb;
		bool		ha = sift_scope_entity_month_cube(s, pm->member_ids[i], PG_INT32_MIN + 1, PG_INT32_MAX, true, true, w->shape, &ca),
					hb = sift_scope_entity_month_cube(m, pm->member_ids[i], PG_INT32_MIN + 1, PG_INT32_MAX, true, true, w->shape, &cb);

		TCHK(t, na == nb && memcmp(ma, mb, sizeof(int32) * Min(na, lengthof(ma))) == 0, "%s: entity %lld has %u/%u months", label, (long long) pm->member_ids[i], na, nb);
		TCHK(t, ha == hb && (!ha || sift_scube_equal(&ca, &cb)), "%s: entity %lld cube differs", label, (long long) pm->member_ids[i]);
		if (ha)
			sift_scube_free(&ca);
		if (hb)
			sift_scube_free(&cb);
	}
}

/* The sources of a merge of nsrc builders over contiguous runs of parts, as the participants of a parallel build (all_parts) or as one source for each part */
static void
merge_round(TCheck *t, TWorld *w, const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopeMeta *serial, uint32 nsrc, bool all_parts, const char *label)
{
	SiftScopeMergeSrc *src = palloc0(sizeof(*src) * nsrc);
	SiftScopeMeta *metas = palloc0(sizeof(*metas) * nsrc);
	StringInfoData *objs = palloc0(sizeof(*objs) * nsrc);
	SiftScopePartMapEntry *parts = palloc(sizeof(*parts) * w->nparts);
	StringInfoData out;
	SiftScopeMeta m;

	for (uint32 p = 0; p < w->nparts; p++)
		parts[p] = (SiftScopePartMapEntry) {w->part_gen[p], w->part_base[p], w->part_n[p]};
	for (uint32 s = 0; s < nsrc; s++)
	{
		const uint32 p0 = s * w->nparts / nsrc,
					p1 = (s + 1) * w->nparts / nsrc;

		build_parts(w, spec, pm, p0, p1, all_parts, &objs[s]);
		tw_open(t, &objs[s], &metas[s]);
		src[s] = (SiftScopeMergeSrc) {&metas[s], all_parts || p0 == p1 ? 0 : w->part_base[p0]};
	}
	initStringInfo(&out);
	sift_scope_merge(&(SiftScopeMergeJob) {.spec = spec,.pm = pm,.parts = parts,.nparts = w->nparts,.src = src,.nsrc = nsrc}, &out);
	tw_open(t, &out, &m);
	w->cur_pm = pm;
	tw_check_meta(t, w, &m, pm, label);
	check_slices(t, &m, label);
	check_like_serial(t, w, serial, &m, pm, nsrc, label);
	sift_scope_meta_close(&m);
	for (uint32 s = 0; s < nsrc; s++)
		sift_scope_meta_close(&metas[s]);
}

/* Two-source merge where one source drops SIFT_SMETA_ENTITY_MONTH and the other keeps it, in both orders */
static void
check_mixed_em(TCheck *t)
{
	const TWorldSpec ws = {.nmembers = 120,.maxrows = 200,.long_pct = 2,.granule_rows = 64,.nparts = 5,.months = 4,.nkeys = 12,.keys_per_member = 2,.clustered_pp = true,.nrings = 1};
	TWorld		w;
	SiftScopeBuildSpec spec;
	SiftScopePairMap *pm;
	StringInfoData ser;
	SiftScopeMeta s;
	SiftScopePartMapEntry *parts;

	pm = tw_new_summary(&w, t, &ws, SIFT_SMETA_ENTITY_MONTH, &spec, &ser, &s);
	parts = palloc(sizeof(*parts) * w.nparts);
	for (uint32 p = 0; p < w.nparts; p++)
		parts[p] = (SiftScopePartMapEntry) {w.part_gen[p], w.part_base[p], w.part_n[p]};
	for (uint32 ord = 0; ord < 2; ord++)
	{
		const uint32 cut = ord == 0 ? w.nparts - 1 : 1;
		const uint32 lo[2] = {0, cut},
					hi[2] = {cut, w.nparts};
		SiftScopeMergeSrc src[2];
		SiftScopeMeta metas[2];
		StringInfoData objs[2];
		StringInfoData out;
		SiftScopeMeta m;
		bool		have[2];

		memset(metas, 0, sizeof(metas));
		memset(objs, 0, sizeof(objs));

		for (uint32 i = 0; i < 2; i++)
		{
			build_parts(&w, &spec, pm, lo[i], hi[i], false, &objs[i]);
			tw_open(t, &objs[i], &metas[i]);
			src[i] = (SiftScopeMergeSrc) {&metas[i], w.part_base[lo[i]]};
			have[i] = (metas[i].hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0;
		}
		TCHK(t, have[0] != have[1], "mixed_em/%u: expected mixed entity_month flags (%d, %d)", ord, have[0], have[1]);
		initStringInfo(&out);
		sift_scope_merge(&(SiftScopeMergeJob) {.spec = &spec,.pm = pm,.parts = parts,.nparts = w.nparts,.src = src,.nsrc = 2}, &out);
		tw_open(t, &out, &m);
		w.cur_pm = pm;
		check_like_serial(t, &w, &s, &m, pm, 2, ord == 0 ? "mixed_em/drop_first" : "mixed_em/keep_first");
		sift_scope_meta_close(&m);
		for (uint32 i = 0; i < 2; i++)
			sift_scope_meta_close(&metas[i]);
	}
	sift_scope_meta_close(&s);
	tw_free(&w);
}

/* Parts ordered by partition key rather than part_gen (e.g. after compacting partition 0): max_part_gen must be Max(part_gen), not parts[nparts-1].part_gen */
static void
check_max_part_gen(TCheck *t)
{
	const TWorldSpec ws = {.nmembers = 90,.maxrows = 30,.long_pct = 2,.granule_rows = 32,.nparts = 3,.months = 3,.nkeys = 6,.keys_per_member = 2,.clustered_pp = true,.nrings = 1};
	TWorld		w;
	SiftScopeBuildSpec spec;
	SiftScopePairMap *pm;
	SiftScopePartMapEntry parts[3];
	SiftScopeMergeSrc src[3];
	SiftScopeMeta metas[3];
	StringInfoData objs[3];
	StringInfoData ser,
				out;
	SiftScopeMeta s,
				m;
	uint64		rgen = 0;

	tw_gen(&w, t, &ws);
	/* Make parts[0].part_gen strictly larger than parts[last].part_gen */
	w.part_gen[0] = 500;
	w.part_gen[1] = 10;
	w.part_gen[2] = 20;
	pm = tw_pm(&w);
	tw_spec(&w, &spec, SIFT_SMETA_CLUSTERED_PP);
	initStringInfo(&ser);
	tw_build(&w, &spec, pm, false, &ser, NULL);
	tw_open(t, &ser, &s);
	TCHK(t, s.hdr.max_part_gen == 500, "build_end max_part_gen=%llu want 500", (unsigned long long) s.hdr.max_part_gen);
	TCHK(t, sift_scope_ent_route_gen(&s, &rgen) && rgen == 500, "build_end route max_part_gen=%llu want 500", (unsigned long long) rgen);
	memset(metas, 0, sizeof(metas));
	memset(objs, 0, sizeof(objs));
	for (uint32 p = 0; p < w.nparts; p++)
	{
		parts[p] = (SiftScopePartMapEntry) {w.part_gen[p], w.part_base[p], w.part_n[p]};
		build_parts(&w, &spec, pm, p, p + 1, false, &objs[p]);
		tw_open(t, &objs[p], &metas[p]);
		src[p] = (SiftScopeMergeSrc) {&metas[p], w.part_base[p]};
	}
	initStringInfo(&out);
	sift_scope_merge(&(SiftScopeMergeJob) {.spec = &spec,.pm = pm,.parts = parts,.nparts = w.nparts,.src = src,.nsrc = w.nparts}, &out);
	tw_open(t, &out, &m);
	TCHK(t, m.hdr.max_part_gen == 500, "merge max_part_gen=%llu want 500", (unsigned long long) m.hdr.max_part_gen);
	rgen = 0;
	TCHK(t, sift_scope_ent_route_gen(&m, &rgen) && rgen == 500, "merge route max_part_gen=%llu want 500", (unsigned long long) rgen);
	sift_scope_meta_close(&m);
	for (uint32 p = 0; p < w.nparts; p++)
		sift_scope_meta_close(&metas[p]);
	sift_scope_meta_close(&s);
	tw_free(&w);
}

void
scope_scenario_merge(TCheck *t)
{
	uint64		base = pg_prng_uint64(&t->rng);
	uint32		rounds = 0;

	for (uint32 c = 0; c < lengthof(cases); c++)
		for (uint32 round = 0; round < 2; round++)
		{
			TWorld		w;
			SiftScopeBuildSpec spec;
			SiftScopePairMap *pm;
			StringInfoData ser;
			SiftScopeMeta s;
			char	   *label;

			reseed(t, base, c * 16 + round);
			tw_gen(&w, t, &cases[c].world);
			pm = tw_pm(&w);
			tw_spec(&w, &spec, cases[c].flags);
			spec.mem_budget = round == 0 ? 0 : 256 * 1024;
			initStringInfo(&ser);
			tw_build(&w, &spec, pm, false, &ser, NULL);
			tw_open(t, &ser, &s);
			label = psprintf("%s/%u participants", cases[c].name, 2 + round);
			merge_round(t, &w, &spec, pm, &s, 2 + round, true, label);
			label = psprintf("%s/parts", cases[c].name);
			merge_round(t, &w, &spec, pm, &s, w.nparts, false, label);
			sift_scope_meta_close(&s);
			tw_free(&w);
			rounds++;
		}
	reseed(t, base, 99);
	check_mixed_em(t);
	reseed(t, base, 100);
	check_max_part_gen(t);
	OUTL(t, "merge rounds=%u participants_like_serial=1 parts_like_serial=1", rounds);
}

/* ---------------------------------------------------------------------------
 * spans: a build whose budget holds a few keys writes runs, cut between two granules or between two keys of one granule, and merges them in levels; the
 * object answers as the serial build of the default budget does
 * ------------------------------------------------------------------------- */

static const MergeCase span_cases[] = {
	{"clustered", {.nmembers = 600, .maxrows = 50, .long_pct = 4, .granule_rows = 64, .nparts = 3, .months = 6, .nkeys = 300, .clustered = true}, SIFT_SMETA_CLUSTERED_11},
	{"primary_keys", {.nmembers = 900, .maxrows = 40, .long_pct = 2, .granule_rows = 64, .nparts = 3, .months = 6, .nkeys = 300, .clustered_pp = true, .multi_pct = 40},
	SIFT_SMETA_CLUSTERED_PP},
	{"many_keys", {.nmembers = 900, .maxrows = 30, .long_pct = 2, .granule_rows = 64, .nparts = 4, .months = 5, .nkeys = 400, .keys_per_member = 3, .nrings = 1},
	SIFT_SMETA_ENTITY_MONTH},
};

static void
spans_case(TCheck *t, const MergeCase *c, uint64 *runs, uint64 *split)
{
	static const uint64 budgets[] = {256 * 1024, 64 * 1024};
	TWorld		w;
	SiftScopeBuildSpec spec;
	SiftScopePairMap *pm;
	SiftScopeBuildStats st;
	StringInfoData ser;
	SiftScopeMeta s;

	tw_gen(&w, t, &c->world);
	pm = tw_pm(&w);
	tw_spec(&w, &spec, c->flags);
	initStringInfo(&ser);
	tw_build(&w, &spec, pm, false, &ser, &st);
	TCHK(t, st.runs == 0, "%s: the default budget writes no run (%llu)", c->name, (unsigned long long) st.runs);
	tw_open(t, &ser, &s);
	for (uint32 i = 0; i < lengthof(budgets); i++)
	{
		const char *label = psprintf("%s/%llu kB", c->name, (unsigned long long) budgets[i] / 1024);
		StringInfoData obj;
		SiftScopeMeta m;

		spec.mem_budget = budgets[i];
		initStringInfo(&obj);
		tw_build(&w, &spec, pm, false, &obj, &st);
		*runs = Max(*runs, st.runs);
		*split += st.split_granules;
		tw_open(t, &obj, &m);
		w.cur_pm = pm;
		tw_check_meta(t, &w, &m, pm, label);
		check_slices(t, &m, label);
		check_like_serial(t, &w, &s, &m, pm, (uint32) st.runs + 1, label);
		if (c->flags & SIFT_SMETA_CLUSTERED_PP)
			tw_check_route(t, &w, &m, label);
		sift_scope_meta_close(&m);
	}
	sift_scope_meta_close(&s);
	tw_free(&w);
}

void
scope_scenario_spans(TCheck *t)
{
	uint64		base = pg_prng_uint64(&t->rng),
				runs = 0,
				split = 0;

	for (uint32 c = 0; c < lengthof(cases); c++)
	{
		reseed(t, base, c);
		spans_case(t, &cases[c], &runs, &split);
	}
	for (uint32 c = 0; c < lengthof(span_cases); c++)
	{
		reseed(t, base, 16 + c);
		spans_case(t, &span_cases[c], &runs, &split);
	}
	TCHK(t, runs > 2, "a build merges runs in levels: at most %llu runs", (unsigned long long) runs);
	TCHK(t, split > 0, "a run is cut between two keys of one granule");
	OUTL(t, "spans runs_in_levels=%d split_granules=%d like_serial=1", runs > 2, split > 0);
}

#endif							/* SIFT_TESTING */

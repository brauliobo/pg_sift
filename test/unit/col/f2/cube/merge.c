/*
 * test/unit/col/f2/cube/merge.c - the merge of the objects of several builders of a scope summary (col/f2/cube/merge.c, join.c) against the build of one builder
 * over the same granules: participants over runs of parts that number granules as the whole build does, and one builder a part numbering its own from 0.
 * Every key has the rows, cubes and ring of the serial build and every level-0 slice is named once. Every key is in every granule, fewer than a node holds: the
 * small nodes of the builders are coalesced into the one node of the serial build. A builder that takes its parts out of the order of the object ranks
 * them, so that its ring breaks ties of time as the serial build does: over rows that share their times too, every ring is the serial one.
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
#include "core/memtrack.h"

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
	return (Size) (64 << 20) / Max(nparticipants * noperators, 1);
}

#define NPARTS		4
#define PART_GRANS	6
#define NGRAN		(NPARTS * PART_GRANS)
#define GROWS		200
#define NMEMBERS	150
#define DAY_USEC	INT64CONST(86400000000)

typedef struct Gran
{
	int64		member[GROWS];
	int64		time[GROWS];
	int64		meas[GROWS];
} Gran;

static Gran grans[NGRAN];

/* A builder numbering the granules of its parts from 0 reads granule g + shift of the world */
typedef struct Src
{
	uint32		shift;
} Src;

/* Distinct times rising with the granule, or (tied) two days shared by every granule, most rows on the later one */
static void
fill_world(bool tied)
{
	for (uint32 g = 0; g < NGRAN; g++)
		for (uint32 r = 0; r < GROWS; r++)
		{
			grans[g].member[r] = 1 + (g * 7 + r) % NMEMBERS;
			grans[g].time[r] = INT64CONST(789004800000000) + (tied ? (r % 8 != 0) * DAY_USEC :
																	(int64) g * 9 * DAY_USEC + (int64) r * 3600 * INT64CONST(1000000));
			grans[g].meas[r] = (g * 31 + r * 17) % 997;
		}
}

static void
zone(SiftScopeZone *z, const int64 *v)
{
	*z = (SiftScopeZone) {.min = v[0],.max = v[0],.has_min_max = true};
	for (uint32 r = 1; r < GROWS; r++)
	{
		z->min = Min(z->min, v[r]);
		z->max = Max(z->max, v[r]);
	}
}

static void
src_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	const Gran *g = &grans[gidx + ((Src *) arg)->shift];

	h->nrows = GROWS;
	zone(&h->member, g->member);
	zone(&h->time, g->time);
}

static void
src_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	const Gran *g = &grans[gidx + ((Src *) arg)->shift];

	r->n = GROWS;
	r->member = g->member;
	r->time = g->time;
	r->meas[0] = g->meas;
	*map = NULL;
}

static SiftScopePairMap *
pairs(void)
{
	SiftScopeMemberKey *p = palloc(sizeof(SiftScopeMemberKey) * NMEMBERS * 2);
	uint64		n = 0;

	for (int64 m = 1; m <= NMEMBERS; m++)
	{
		p[n++] = (SiftScopeMemberKey) {m, m % 9};
		if (m % 4 == 0)
			p[n++] = (SiftScopeMemberKey) {m, 100 + m % 5};
	}
	return sift_spm_build(p, n, false);
}

static void
spec_of(SiftScopeBuildSpec *spec, uint32 flags)
{
	memset(spec, 0, sizeof(*spec));
	spec->shape.nmeas = 1;
	spec->flags = flags;
	spec->member_leaf = 0;
	spec->time_leaf = 1;
	spec->ntopk_rings = 1;
	spec->null_filter_leaf = -1;
	spec->nrows = (uint64) NGRAN * GROWS;
	spec->schema_hash = 7;
	spec->meta_epoch = 1;
	spec->pool_limit = 1 << 20;
	memset(spec->extra_leaf, 0xFF, sizeof(spec->extra_leaf));
}

/* The object of the granules of parts [p0, p1): every part registered, or only those */
static void
build(const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, uint32 p0, uint32 p1, bool all_parts, StringInfo out)
{
	Src			s = {all_parts ? 0 : p0 * PART_GRANS};
	SiftScopeGranSource src = {&s, src_head, NULL, NULL, src_rows, NULL, NULL};
	SiftScopeBuild *b = sift_scope_build_begin(spec, pm);

	for (uint32 p = all_parts ? 0 : p0; p < (all_parts ? NPARTS : p1); p++)
		(void) sift_scope_build_add_part(b, 10 + p, PART_GRANS);
	for (uint32 g = p0 * PART_GRANS; g < p1 * PART_GRANS; g++)
		sift_scope_build_on_granule(b, &src, g - s.shift);
	initStringInfo(out);
	sift_scope_build_end(b, out, NULL);
}

/* Every slice is named by one node; the refs of a node ascend unless a builder took its parts out of order */
static void
check_slices(const SiftScopeMeta *m, bool ascending)
{
	uint8	   *named = palloc0(Max(m->hdr.nl0_slices, 1));

	for (uint32 k = 0; k < m->hdr.nl1_nodes; k++)
	{
		SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
		uint32		n = sift_scope_node_refs(m, &m->nodes[k], refs);

		for (uint32 i = 0; i < n; i++)
		{
			SIFT_CHECKF(refs[i].global_granule_idx < NGRAN, "node %u names granule %u", k, refs[i].global_granule_idx);
			SIFT_CHECKF(!ascending || i == 0 || refs[i - 1].global_granule_idx < refs[i].global_granule_idx, "node %u: granules not ascending", k);
			if (SIFT_SCOPE_REF_SLICED(refs[i].slice_id))
			{
				SIFT_CHECKF(refs[i].slice_id < m->hdr.nl0_slices, "node %u names slice %u of %u", k, refs[i].slice_id, m->hdr.nl0_slices);
				named[refs[i].slice_id]++;
				SIFT_CHECKF(m->slices[refs[i].slice_id].global_granule_idx == refs[i].global_granule_idx, "slice %u of another granule", refs[i].slice_id);
			}
		}
	}
	for (uint32 i = 0; i < m->hdr.nl0_slices; i++)
		SIFT_CHECKF(named[i] == 1, "slice %u named %u times", i, named[i]);
	pfree(named);
}

/* A builder over an explicit non-contiguous list of part indices, numbering its local granules from 0 */
typedef struct ListSrc
{
	const uint32 *parts;
	uint32		nparts;
} ListSrc;

static uint32
plist_global(const ListSrc *ls, uint32 local_gidx)
{
	uint32		p = local_gidx / PART_GRANS;

	SIFT_CHECK(p < ls->nparts);
	return ls->parts[p] * PART_GRANS + (local_gidx % PART_GRANS);
}

static void
plist_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	const Gran *g = &grans[plist_global(arg, gidx)];

	h->nrows = GROWS;
	zone(&h->member, g->member);
	zone(&h->time, g->time);
}

static void
plist_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	const Gran *g = &grans[plist_global(arg, gidx)];

	r->n = GROWS;
	r->member = g->member;
	r->time = g->time;
	r->meas[0] = g->meas;
	*map = NULL;
}

static void
build_list(const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const uint32 *plist, uint32 nplist,
		   SiftPartGidxMap *gmap, StringInfo out)
{
	ListSrc		ls = {plist, nplist};
	SiftScopeGranSource src = {&ls, plist_head, NULL, NULL, plist_rows, NULL, NULL};
	SiftScopeBuild *b = sift_scope_build_begin(spec, pm);
	SiftTopKOrder order = {0};

	sift_scope_build_ring_order(b, &order);
	for (uint32 i = 0; i < nplist; i++)
	{
		uint32		lbase = sift_scope_build_add_part(b, 10 + plist[i], PART_GRANS);

		sift_topk_order_add(&order, CurrentMemoryContext, lbase, plist[i]);
		gmap[i] = (SiftPartGidxMap) {.local_base = lbase,.ngranules = PART_GRANS,.global_base = plist[i] * PART_GRANS};
	}
	for (uint32 g = 0; g < nplist * PART_GRANS; g++)
		sift_scope_build_on_granule(b, &src, g);
	initStringInfo(out);
	sift_scope_build_end(b, out, NULL);
}

static void
check_like_ex(const SiftScopeMeta *s, const SiftScopeMeta *m, bool check_l1_count, bool in_order, const char *label)
{
	SIFT_CHECKF(s->hdr.nkeys == m->hdr.nkeys && s->hdr.total_granules == m->hdr.total_granules && s->hdr.nparts == m->hdr.nparts,
				"%s: %u/%u keys", label, s->hdr.nkeys, m->hdr.nkeys);
	for (uint32 k = 0; k < Min(s->hdr.nkeys, m->hdr.nkeys); k++)
	{
		const SiftScopeL2Root *a = sift_scope_root_at(s, k, &(SiftScopeL2Root) {0}),
				   *b = sift_scope_root_at(m, k, &(SiftScopeL2Root) {0});
		SiftScopeCubeAcc ca,
					cb;
		SiftScopeNewest ea[SIFT_SCOPE_TOPK_CAP],
					eb[SIFT_SCOPE_TOPK_CAP];
		uint32		na = sift_scope_topk_get_ring(s, a, 0, ea),
					nb = sift_scope_topk_get_ring(m, b, 0, eb);

		SIFT_CHECKF(a->scope_key == b->scope_key && a->row_count == b->row_count && a->time_min == b->time_min && a->time_max == b->time_max &&
					a->nmonths == b->nmonths, "%s: key %lld root differs", label, (long long) a->scope_key);
		SIFT_CHECKF(sift_scope_key_cube(s, a, SIFT_SCOPE_NO_MONTH, &ca) && sift_scope_key_cube(m, b, SIFT_SCOPE_NO_MONTH, &cb) && sift_scube_equal(&ca, &cb),
					"%s: key %lld cube differs", label, (long long) a->scope_key);
		SIFT_CHECKF(na == nb && memcmp(ea, eb, sizeof(*ea) * na) == 0 && sift_scope_ring_partial(a, 0) == sift_scope_ring_partial(b, 0),
					"%s: key %lld ring differs (%u/%u)", label, (long long) a->scope_key, na, nb);
		if (check_l1_count)
			SIFT_CHECKF(b->l1_count == a->l1_count, "%s: key %lld has %u nodes, the serial build %u", label, (long long) a->scope_key, b->l1_count, a->l1_count);
	}
	check_slices(m, in_order);
}

static void
check_like(const SiftScopeMeta *s, const SiftScopeMeta *m, const char *label)
{
	check_like_ex(s, m, true, true, label);
}

/* Two builders over alternate parts, each taking its parts in the order given (in_order: that of the object) */
static void
merge_interleaved(const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopeMeta *serial, const uint32 *w0, const uint32 *w1,
				  bool in_order, const char *label)
{
	SiftPartGidxMap map0[2],
				map1[2];
	SiftScopeMeta metas[2],
				m;
	SiftScopeMergeSrc src[2];
	StringInfoData objs[2],
				out;
	SiftScopePartMapEntry parts[NPARTS];

	for (uint32 p = 0; p < NPARTS; p++)
		parts[p] = (SiftScopePartMapEntry) {10 + p, p * PART_GRANS, PART_GRANS};
	build_list(spec, pm, w0, 2, map0, &objs[0]);
	build_list(spec, pm, w1, 2, map1, &objs[1]);
	SIFT_CHECKF(sift_scope_meta_open(&metas[0], objs[0].data, objs[0].len), "%s: w0 open", label);
	SIFT_CHECKF(sift_scope_meta_open(&metas[1], objs[1].data, objs[1].len), "%s: w1 open", label);
	src[0] = (SiftScopeMergeSrc) {.meta = &metas[0],.part_gidx_map = map0,.npart_gidx_map = 2};
	src[1] = (SiftScopeMergeSrc) {.meta = &metas[1],.part_gidx_map = map1,.npart_gidx_map = 2};
	initStringInfo(&out);
	sift_scope_merge(&(SiftScopeMergeJob) {.spec = spec,.pm = pm,.parts = parts,.nparts = NPARTS,.src = src,.nsrc = 2}, &out);
	SIFT_CHECKF(sift_scope_meta_open(&m, out.data, out.len), "%s: merged open", label);
	check_like_ex(serial, &m, false, in_order, label);
	sift_scope_meta_close(&m);
	sift_scope_meta_close(&metas[0]);
	sift_scope_meta_close(&metas[1]);
}

static void
merge_round(const SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftScopeMeta *serial, const uint32 *cut, uint32 nsrc, bool all_parts, const char *label)
{
	SiftScopeMeta metas[NPARTS],
				m;
	SiftScopeMergeSrc src[NPARTS];
	StringInfoData objs[NPARTS],
				out;
	SiftScopePartMapEntry parts[NPARTS];

	for (uint32 p = 0; p < NPARTS; p++)
		parts[p] = (SiftScopePartMapEntry) {10 + p, p * PART_GRANS, PART_GRANS};
	for (uint32 i = 0; i < nsrc; i++)
	{
		build(spec, pm, cut[i], cut[i + 1], all_parts, &objs[i]);
		SIFT_CHECKF(sift_scope_meta_open(&metas[i], objs[i].data, objs[i].len), "%s: source %u does not open", label, i);
		src[i] = (SiftScopeMergeSrc) {&metas[i], all_parts ? 0 : cut[i] * PART_GRANS};
	}
	initStringInfo(&out);
	sift_scope_merge(&(SiftScopeMergeJob) {.spec = spec,.pm = pm,.parts = parts,.nparts = NPARTS,.src = src,.nsrc = nsrc}, &out);
	SIFT_CHECKF(sift_scope_meta_open(&m, out.data, out.len), "%s: the merged object does not open", label);
	check_like(serial, &m, label);
	sift_scope_meta_close(&m);
	for (uint32 i = 0; i < nsrc; i++)
		sift_scope_meta_close(&metas[i]);
}

int
main(void)
{
	static const uint32 halves[] = {0, 2, NPARTS},
				uneven[] = {0, 1, 3, NPARTS},
				each[] = {0, 1, 2, 3, NPARTS},
				even[] = {0, 2},
				odd[] = {1, 3},
				even_back[] = {2, 0},
				odd_back[] = {3, 1};
	SiftScopeBuildSpec spec;
	SiftScopePairMap *pm;
	StringInfoData ser;
	SiftScopeMeta s;

	pm = pairs();
	for (int round = 0; round < 4; round++)
	{
		fill_world(round >= 2);
		spec_of(&spec, round % 2 == 0 ? 0 : SIFT_SMETA_ENTITY_MONTH);
		build(&spec, pm, 0, NPARTS, true, &ser);
		SIFT_CHECK(sift_scope_meta_open(&s, ser.data, ser.len));
		merge_round(&spec, pm, &s, halves, 2, true, "two participants");
		merge_round(&spec, pm, &s, uneven, 3, true, "three participants");
		merge_round(&spec, pm, &s, each, NPARTS, false, "a builder a part");
		merge_interleaved(&spec, pm, &s, even, odd, true, "interleaved part_gidx_map");
		merge_interleaved(&spec, pm, &s, even_back, odd_back, false, "interleaved part_gidx_map, parts taken backwards");
		sift_scope_meta_close(&s);
	}
	return sift_check_summary();
}

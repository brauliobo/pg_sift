/*
 * test/unit/col/f2/card_zones_skip.c - unit tests for:
 *   1. card.c: card_shm_load() seqlock key validation & ensure_col() safety after manifest shrink.
 *   2. zones.c: sift_f2_zone_admits() + sift_f2_zones_leaves() when SIP passes and normal preds/range_head also exist.
 *   3. hybrid_splice.c: sift_hybrid_splice_skip_index() preserving SIFT_SKIP_DESC_EXPLICIT under tight/zero auto budget.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "agg/sip.h"
#include "col/f2/aux_budget.h"
#include "col/f2/compact/hybrid.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/scan/int.h"
#include "col/f2/store/scan.h"
#include "col/skip/skip.h"
#include "core/limits.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/agg/card.c"
#include "col/f2/agg/card_shm.c"

/* ---- Shared globals / mocks ---- */
int64_t		sift_limit_eff[SIFT_LIM_COUNT];
int			sift_shared_cache_kb = 4096;
uint64		am_leaf_plan = 0;

static CardShm mock_card_shm;
static bool mock_shm_inited;
static RelationData mock_rel;
static FormData_pg_class mock_pgclass;
static SiftF2Rel mock_f2rel;
static SiftColRel mock_colrel;
static SiftColSchema mock_schema;
static SiftPlanSnapshot mock_plan;
static SiftPartitionEntry mock_part_entry;
static SiftPlanPartList mock_part_list;
static SiftPartDesc mock_part_desc;
static SiftPart mock_part;
static SiftF2PartPin mock_pin;
static SiftGranuleDesc mock_gdir[64];
static SiftZone mock_zones_buf[64];
static SiftSecDirEntry mock_zone_sec;

bool
RecoveryInProgress(void)
{
	return false;
}

Size
sift_shm_limit_bytes(void)
{
	return sizeof(CardShm) * 4;
}

void *
sift_dsm_attach(const char *name, Size size, SiftDsmInit init_fn, bool *failed, const char *what, const char *guc, bool required)
{
	if (!mock_shm_inited)
	{
		SIFT_DSM_INIT_CALL(init_fn, &mock_card_shm);
		mock_shm_inited = true;
	}
	return &mock_card_shm;
}

Relation
relation_open(Oid relid, LOCKMODE lockmode)
{
	return &mock_rel;
}

void
relation_close(Relation relation, LOCKMODE lockmode)
{
}

const SiftPlanSnapshot *
sift_plan_cache_get(Relation rel, MemoryContext cx)
{
	return &mock_plan;
}

SiftF2Rel *
sift_f2_rel(Relation index)
{
	return &mock_f2rel;
}

SiftColRel *
sift_col_rel(Relation index)
{
	return &mock_colrel;
}

MemoryContext
sift_col_plan_memo(uint64 *plan)
{
	if (plan != NULL)
		*plan = 0;
	return NULL;
}

SiftPart *
sift_part_open_desc(Relation rel, const SiftPartDesc *d, uint32 part_id)
{
	return &mock_part;
}

SiftGranuleDesc *
sift_part_granule_dir(Relation rel, const SiftPart *part)
{
	return mock_gdir;
}

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	return tag == SEC_ZONES ? &mock_zone_sec : NULL;
}

void *
sift_part_read_section(Relation rel, const SiftPart *part, uint16 tag, uint64 *len)
{
	*len = 0;
	return NULL;
}

void
sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, void *dst)
{
	memcpy(dst, mock_zones_buf, len);
}

/* ---- Mocks for zones.c ---- */
static SiftZone mock_pin_zones[2][4];
static bool mock_sip_probe_ret = true;

const SiftZone *
sift_f2_pin_zones(Relation rel, SiftF2PartPin *pin, int leaf)
{
	return (leaf >= 0 && leaf < 2) ? mock_pin_zones[leaf] : NULL;
}

bool
sift_f2_exc_has(const SiftVariantExcSummary *exc, int nexc, uint32 g, int leaf)
{
	return false;
}

bool
sift_f2_exc_blocks_pred(Relation rel, SiftF2PartPin *pin, const SiftPart *part, const SiftColDef *def, const SiftColPred *pred, const SiftVariantExcSummary *ex, int nex,
						uint32 g, int col)
{
	return false;
}

bool
sift_sip_probe_granule(const SiftSipFilter *sip, int64 zmin, int64 zmax, SiftSipStats *st)
{
	if (st)
		st->granules_probed++;
	return mock_sip_probe_ret;
}

ZoneVerdict
sift_f2_zone_verdict(const SiftColDef *d, const SiftColPred *p, const SiftZone *z, uint32 nrows, bool exceptions, struct SiftPredSet *ps)
{
	if (p->op == SIFT_COLOP_EQ && p->nvals == 1)
	{
		int64		v = p->vals[0].v.i;

		if (v < z->min || v > z->max)
			return Z_NONE;
	}
	return Z_MAYBE;
}

const SiftRangeZone *
sift_f2_pin_range_zone(Relation rel, SiftF2PartPin *pin, uint32 g, int leaf, Oid range_type)
{
	static SiftRangeZone rz;

	rz = (SiftRangeZone) {.nvalues = 0};
	return &rz;
}

/* ---- Test 1: card.c ensure_col() manifest shrink safety + card_shm_load() seqlock ---- */
static void
setup_card_mocks(uint64 manifest_version, uint32 ngranules)
{
	memset(&mock_rel, 0, sizeof(mock_rel));
	memset(&mock_pgclass, 0, sizeof(mock_pgclass));
	mock_rel.rd_id = 4242;
	mock_rel.rd_rel = &mock_pgclass;
	mock_rel.rd_locator = (RelFileLocator) {.spcOid = 1663,.dbOid = 5,.relNumber = 4242};

	memset(&mock_schema, 0, sizeof(mock_schema));
	mock_schema.ncols = 2;
	mock_schema.hash = 0x12345678;
	mock_colrel.schema = &mock_schema;

	memset(&mock_f2rel, 0, sizeof(mock_f2rel));
	mock_f2rel.ncols = 2;

	memset(&mock_part, 0, sizeof(mock_part));
	mock_part.hdr.ncols = 2;
	mock_part.hdr.ngranules = ngranules;
	for (uint32 g = 0; g < ngranules; g++)
	{
		mock_gdir[g] = (SiftGranuleDesc) {.nrows = 100};
		mock_zones_buf[g] = (SiftZone) {.min = (int64) g * 100,.max = (int64) g * 100 + 99,.nnull = 0,.flags = 0};
	}
	mock_zone_sec = (SiftSecDirEntry) {.tag = SEC_ZONES,.off = 0,.len = (uint64) 2 * ngranules * sizeof(SiftZone)};

	mock_part_desc = (SiftPartDesc) {.part_gen = 10,.header_blk = 1,.nrows = (uint64) ngranules * 100,.nbytes = 4096};
	mock_part_list = (SiftPlanPartList) {.nparts = 1,.parts = &mock_part_desc};
	mock_part_entry = (SiftPartitionEntry) {.part_id = 1,.l0_slab_blk = InvalidBlockNumber,.total_rows = (uint64) ngranules * 100};
	mock_plan = (SiftPlanSnapshot) {
		.manifest_version = manifest_version,
		.total_rows = (uint64) ngranules * 100,
		.total_dead = 0,
		.total_bytes = 4096,
		.npartitions = 1,
		.partitions = &mock_part_entry,
		.partlists = &mock_part_list,
	};
}

static void
test_card_ensure_col_manifest_shrink(void)
{
	CardRel		cr = {.ncols = 2,.timed = false,.schema_hash = 0x12345678,.store = NULL};
	CardShmKey	key;
	SiftPlanCardPart sampled[SIFT_AGG_CARD_PARTS];
	int			nsampled = 0;
	SiftCardStatsView *v_orig;
	SiftCardStatsView *v_shm;
	F2CardView *fv_shm;

	card_shm = NULL;
	card_shm_failed = false;
	mock_shm_inited = false;

	/* Step 1: Build and store a card view with 40 granules (stride=1, n_sample=40) at manifest v1. */
	setup_card_mocks(1, 40);
	SIFT_CHECK(sift_f2_card_shm_make_key(&mock_rel, &cr, false, &mock_plan, false, &key));
	v_orig = build_view(&mock_rel, &cr, &mock_plan, false, CurrentMemoryContext, sampled, &nsampled);
	SIFT_CHECK(v_orig != NULL && v_orig->n_sample == 40);
	sift_f2_card_shm_store(&mock_rel, &key, (const F2CardView *) v_orig, sampled, nsampled);

	/* Step 2: Load from SHM (needs_chosen = true, n_sample = 40, stride = 1). */
	v_shm = sift_f2_card_shm_load(&mock_rel, &key, CurrentMemoryContext, sampled, &nsampled);
	SIFT_CHECK(v_shm != NULL && v_shm->n_sample == 40);
	fv_shm = (F2CardView *) v_shm;
	SIFT_CHECK(fv_shm->needs_chosen);

	/* Step 3: Manifest shrinks from 40 granules (v1) to 5 granules (v2) before ensure_col() runs! */
	setup_card_mocks(2, 5);
	sift_f2_card_ensure_col(v_shm, 0);

	/* Must NOT crash/OOB under ASan, must detach stale shm_key and avoid writing mismatched col_zones. */
	SIFT_CHECKF(fv_shm->col_loaded[0] == 1, "ensure_col must mark column loaded");
	SIFT_CHECKF(!fv_shm->has_shm_key, "ensure_col must clear has_shm_key on manifest mismatch");
	SIFT_CHECKF(fv_shm->col_zones[0] == NULL, "ensure_col must leave col_zones[0] NULL on manifest shrink");
	SIFT_CHECKF((v_shm->cols[0].flags & SIFT_CSTAT_HAS_RANGE) != 0 && v_shm->cols[0].max_i64 == 499,
				"ensure_col must rebuild range stats from shrunk manifest (got max=%lld)",
				(long long) v_shm->cols[0].max_i64);

	/* Step 4: Verify SHM slot was NOT poisoned with v2's col_loaded=1 under v1's key! */
	{
		SiftCardStatsView *v_again = sift_f2_card_shm_load(&mock_rel, &key, CurrentMemoryContext, sampled, &nsampled);

		SIFT_CHECK(v_again != NULL);
		SIFT_CHECKF(((F2CardView *) v_again)->col_loaded[0] == 0,
					"stale ensure_col must not poison v1 SHM slot");
	}
	pgshim_reset();
}

/* ---- Test 2: zones.c SIP + normal preds / range_head combined pruning ---- */
static void
test_zones_sip_falls_through_to_preds(void)
{
	SiftColDef	defs[2] = {
		{.id = 0,.store = SIFT_COLS_INT,.parent = -1,.lane = 0},
		{.id = 1,.store = SIFT_COLS_INT,.parent = -1,.lane = 0}
	};
	SiftColSchema schema = {.ncols = 2,.cols = defs};
	SiftColValue val = {.v.i = 999};
	SiftColPred pred = {.col = 1,.op = SIFT_COLOP_EQ,.nvals = 1,.vals = &val};
	SiftSipFilter fake_sip = {0};
	SiftSipStats stats = {0};
	SiftColPrune z = {0};
	bool		leaves[2] = {false, false};
	F2Scan		f2s = {.zones = &z,.nzones = 1};

	mock_pin_zones[0][0] = (SiftZone) {.min = 1,.max = 100,.nnull = 0,.flags = 0};
	mock_pin_zones[1][0] = (SiftZone) {.min = 1,.max = 10,.nnull = 0,.flags = 0};
	mock_sip_probe_ret = true;

	/* z carries BOTH a passing SIP filter on col 0 AND a normal predicate (col 1 = 999) ruled out by zone [1..10]. */
	z.sip = &fake_sip;
	z.key_col = 0;
	z.sip_stats = &stats;
	z.preds = &pred;
	z.npreds = 1;

	SIFT_CHECKF(!sift_f2_zone_admits(NULL, &schema, &mock_pin, &z, 0, 100, NULL, 0, NULL),
				"passing SIP must fall through to normal preds and prune granule");
	SIFT_CHECK(stats.granules_probed == 1);

	/* tree_leaves must mark BOTH key_col (0) and pred col (1). */
	sift_f2_zones_leaves(&f2s, leaves);
	SIFT_CHECKF(leaves[0] && leaves[1], "sift_f2_zones_leaves must mark both key_col and pred cols");

	/* Also verify range_head is evaluated after SIP passes (mock range_zone has nvalues=0 -> prune). */
	z.npreds = 0;
	z.preds = NULL;
	z.range_head = 2;
	SIFT_CHECKF(!sift_f2_zone_admits(NULL, &schema, &mock_pin, &z, 0, 100, NULL, 0, NULL),
				"passing SIP must fall through to range_head and prune granule");

	/* SIP alone (no preds, no range_head, no kids) still returns true when SIP passes. */
	z.range_head = 0;
	SIFT_CHECKF(sift_f2_zone_admits(NULL, &schema, &mock_pin, &z, 0, 100, NULL, 0, NULL),
				"SIP-only prune node must admit granule when SIP passes");
}

/* ---- Test 2b: zones.c the sorted keys of a join rule out a granule whose zone holds none of them ---- */
static void
test_zones_key_set_bisects(void)
{
	SiftColDef	defs[1] = {{.id = 0,.store = SIFT_COLS_INT,.parent = -1,.lane = 0}};
	SiftColSchema schema = {.ncols = 1,.cols = defs};
	const int64 outside[] = {-5, 0, 101, 200, 70000},
				inside[] = {-5, 0, 100, 200},
				none[] = {1};
	SiftColPrune z = {.set = outside,.nset = lengthof(outside),.key_col = 0};
	bool		leaves[1] = {false};
	F2Scan		f2s = {.zones = &z,.nzones = 1};

	mock_pin_zones[0][0] = (SiftZone) {.min = 1,.max = 100,.nnull = 0,.flags = 0};
	SIFT_CHECKF(!sift_f2_zone_admits(NULL, &schema, &mock_pin, &z, 0, 100, NULL, 0, NULL), "keys on both sides of the zone and none in it must rule the granule out");
	z.set = inside;
	z.nset = lengthof(inside);
	SIFT_CHECKF(sift_f2_zone_admits(NULL, &schema, &mock_pin, &z, 0, 100, NULL, 0, NULL), "a key at the edge of the zone must admit the granule");
	z.set = none;
	z.nset = lengthof(none);
	mock_pin_zones[0][0] = (SiftZone) {.flags = SIFT_ZONE_NONE};
	SIFT_CHECKF(sift_f2_zone_admits(NULL, &schema, &mock_pin, &z, 0, 100, NULL, 0, NULL), "a zone with no range must admit the granule");
	sift_f2_zones_leaves(&f2s, leaves);
	SIFT_CHECKF(leaves[0], "sift_f2_zones_leaves must mark the key column of a key set");
}

/* ---- Test 3: hybrid_splice.c preserves SIFT_SKIP_DESC_EXPLICIT under zero auto budget ---- */
static void
test_hybrid_splice_preserves_explicit_skip(void)
{
	SiftPartBuf src_skip = {0};
	SiftSkipIndexHeader sh = {.magic = SIFT_SKIP_MAGIC,.version = SIFT_SKIP_VERSION,.nentries = 1,.ngranules = 2};
	SiftSkipColDesc sd = {.col = 1,.kind = SIFT_SKIP_BLOOM_SB,.flags = SIFT_SKIP_DESC_EXPLICIT,.param = 10};
	uint32		goff[3] = {0, 32, 64};
	uint8		gflags[2] = {SIFT_SKIP_GRAN_PRESENT, SIFT_SKIP_GRAN_PRESENT};
	uint8		payload[64];
	SiftHybridIn in = {0};
	SiftHybridOutGran grans[2] = {{0}};
	SiftPartSpec spec = {0};
	SiftHybridCtx hx = {0};
	SiftAuxBudget aux;
	SiftPartBuf out = {0};
	bool		ok;

	memset(payload, 0xA5, sizeof(payload));
	sd.meta_off = sizeof(sh) + sizeof(sd);
	sd.data_off = sd.meta_off + MAXALIGN(sizeof(goff) + sizeof(gflags));
	sift_part_buf_append(&src_skip, &sh, sizeof(sh));
	sift_part_buf_append(&src_skip, &sd, sizeof(sd));
	sift_part_buf_append(&src_skip, goff, sizeof(goff));
	sift_part_buf_append(&src_skip, gflags, sizeof(gflags));
	sift_part_buf_pad8(&src_skip);
	sift_part_buf_append(&src_skip, payload, sizeof(payload));

	in.ngranules = 2;
	in.skip_blob = src_skip.data;
	in.skip_len = src_skip.len;
	grans[0] = (SiftHybridOutGran) {.is_pass = true,.src_part = 0,.src_g = 0};
	grans[1] = (SiftHybridOutGran) {.is_pass = true,.src_part = 0,.src_g = 1};
	hx.spec = &spec;
	hx.in = &in;
	hx.ngens = 1;
	hx.dp.dominant = 0;

	/* Tiny table (< SIFT_AUX_SKIP_MIN_ROWS = 16384): auto skip budget is 0! */
	sift_aux_begin(&aux, 4096, 4096, 512, 2000, 2, SIFT_MAX_PART_LEVEL);
	SIFT_CHECK(sift_aux_skip_budget(&aux) == 0);

	ok = sift_hybrid_splice_skip_index(&hx, grans, 2, &aux, &out);
	SIFT_CHECKF(ok && out.len >= sizeof(SiftSkipIndexHeader) + sizeof(SiftSkipColDesc),
				"hybrid splice must keep explicit skip_index even when auto budget is 0");
	if (ok)
	{
		const SiftSkipIndexHeader *oh = (const SiftSkipIndexHeader *) out.data;
		const SiftSkipColDesc *od = (const SiftSkipColDesc *) (out.data + sizeof(*oh));

		SIFT_CHECK(oh->nentries == 1 && oh->ngranules == 2);
		SIFT_CHECKF((od[0].flags & SIFT_SKIP_DESC_EXPLICIT) != 0,
					"hybrid splice must preserve SIFT_SKIP_DESC_EXPLICIT flag (got 0x%x)", od[0].flags);
	}
	sift_part_buf_free(&out);
	sift_part_buf_free(&src_skip);
	pgshim_reset();
}

int
main(void)
{
	test_card_ensure_col_manifest_shrink();
	test_zones_sip_falls_through_to_preds();
	test_zones_key_set_bisects();
	test_hybrid_splice_preserves_explicit_skip();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_agg_time_bound_zone_safe(void) { pgshim_unreached("sift_agg_time_bound_zone_safe"); }
SiftF2Store * sift_f2_store_open(Relation rel) { pgshim_unreached("sift_f2_store_open"); }
const int16 * sift_f2_store_part_phys(const SiftF2Store *store, const struct SiftF2ColMap *map, MemoryContext cx) { pgshim_unreached("sift_f2_store_part_phys"); }
SiftGranuleView sift_granule_open_part(Relation rel, const SiftPart *part, const char *rec, uint32 len, const SiftGranuleDesc *desc) { pgshim_unreached("sift_granule_open_part"); }
void sift_index_ident(void) { pgshim_unreached("sift_index_ident"); }
void sift_lazy_granule_open_desc(Relation rel, const SiftPart *part, uint32 g, const SiftGranuleDesc *gd, SiftLazyGranule *lg) { pgshim_unreached("sift_lazy_granule_open_desc"); }
SiftMStatsCol sift_mstats_col_get(const SiftMStats *ms, int c) { pgshim_unreached("sift_mstats_col_get"); }
int sift_mstats_col_hist(const SiftMStats *ms, int c, int64 *fences_out) { pgshim_unreached("sift_mstats_col_hist"); }
int sift_mstats_col_mcvs(const SiftMStats *ms, int c, SiftMStatsMcv *out, int max_out) { pgshim_unreached("sift_mstats_col_mcvs"); }
bool sift_mstats_col_ndv(const SiftMStats *ms, int c, SiftMStatsNdv *out) { pgshim_unreached("sift_mstats_col_ndv"); }
SiftMStatsJoint sift_mstats_joint_get(const SiftMStats *ms, int j) { pgshim_unreached("sift_mstats_joint_get"); }
bool sift_mstats_joint_ndv(const SiftMStats *ms, int j, SiftMStatsNdv *out) { pgshim_unreached("sift_mstats_joint_ndv"); }
SiftMStatsHistSrc sift_mstats_hist_src(const SiftMStatsCol *mc, const int64 *fences, int nb, const SiftMStatsMcv *mcvs, int n_mcv, double weight) { pgshim_unreached("sift_mstats_hist_src"); }
bool sift_mstats_merge_hists(const SiftMStatsHistSrc *src, int n, const uint64 *kept, int n_kept, int64 *out_fences, bool *rest) { pgshim_unreached("sift_mstats_merge_hists"); }
uint64 sift_mstats_ndv_estimate(const SiftMStatsNdv *s) { pgshim_unreached("sift_mstats_ndv_estimate"); }
void sift_mstats_ndv_merge(SiftMStatsNdv *dst, const SiftMStatsNdv *src) { pgshim_unreached("sift_mstats_ndv_merge"); }

/*
 * test/unit/col/f2/cube/merge_par_off64.c - fast (<3s) unit tests for
 * col/f2/cube/merge_par.c:
 *   1. 520-key shard-boundary byte-for-byte parity (memcmp == 0) vs serial
 *      sift_scope_merge(): 520 pair-map keys (516 active -> crosses two 256-key
 *      SIFT_SCOPE_KEY_BLOCK boundaries mid-shard), 1 mega-key (>20% L1 nodes),
 *      gap & single-source keys, partial DUAL_EXCL, 2 wide TopK rings,
 *      ENTITY_MONTH, ENT_ROUTE, and 4 sources with non-zero gidx_shift/slice_base.
 *   2. Synthetic >4 GiB OFF64 stitch verification via sparse virtual
 *      SiftScopeWrite / SiftScopeSection (0 GiB RAM): simultaneous L1, MonthMap,
 *      and L2 crossings past UINT32_MAX, mid-stitch l1_off64 transition +
 *      l1_hi_pool zero-backfill, straddling new_at + blen > UINT32_MAX,
 *      reserved1[1] low/high 32-bit cases (a)(b)(c)(d), and shard_off64 with
 *      non-zero local_hi stitched past 8 GiB, with full decoded readback.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"
#undef printf
#undef fprintf
#undef snprintf
#undef qsort
#include <time.h>
#include "miscadmin.h"
#include "port/atomics.h"
#include "storage/buffile.h"
#include "storage/fd.h"
#include "storage/sharedfileset.h"
#include "utils/memutils.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "col/f2/cube/build_int.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/merge_par.h"
#include "core/limits.h"
#include "core/memtrack.h"

volatile sig_atomic_t InterruptPending = false;
int			temp_file_limit = -1;
int64_t sift_limit_eff[SIFT_LIM_COUNT] = {[SIFT_LIM_scope_spill_blk] = SIFT_SCOPE_SPILL_BLK};
sigjmp_buf *PG_exception_stack = NULL;
ErrorContextCallback *error_context_stack = NULL;

void ProcessInterrupts(void) {}
void pg_re_throw(void) { if (PG_exception_stack != NULL) siglongjmp(*PG_exception_stack, 1); abort(); }
MemoryContext sift_mem_allocset_create(MemoryContext p, const char *n) { return AllocSetContextCreateInternal(p, n, ALLOCSET_DEFAULT_SIZES); }
Size sift_mem_budget_bytes(SiftBudgetClass c, int np, int no) { (void) c; return (Size) (64 << 20) / Max(np * no, 1); }

/* RawBuf + in-memory SharedFileSet / BufFile mock scoped exclusively to merge_par.c */
typedef struct RawBuf { char *data; uint64 len, cap; } RawBuf;
typedef struct MemShard { bool used; char name[MAXPGPATH]; RawBuf buf; } MemShard;
typedef struct MemBf { MemShard *ent; uint64 pos; bool wr; } MemBf;

static void rawbuf_free(RawBuf *b) { free(b->data); memset(b, 0, sizeof(*b)); }

static void
rawbuf_reserve(RawBuf *b, uint64 need)
{
	if (need <= b->cap) return;
	b->cap = b->cap == 0 ? 4096 : b->cap;
	while (b->cap < need) b->cap *= 2;
	b->data = realloc(b->data, (size_t) b->cap);
	SIFT_CHECK(b->data != NULL);
}

static void rawbuf_append(void *arg, const void *bytes, uint64 len)
{ RawBuf *b = arg; if (len == 0) return; rawbuf_reserve(b, b->len + len); memcpy(b->data + b->len, bytes, (size_t) len); b->len += len; }
static void rawbuf_read(void *arg, uint64 off, uint64 len, void *dst)
{ const RawBuf *b = arg; SIFT_CHECK(off + len <= b->len); memcpy(dst, b->data + off, (size_t) len); }

#define MOCK_MAX_SHARDS 512
static MemShard mock_shards[MOCK_MAX_SHARDS];

static void mem_shard_reset(void) { for (uint32 i = 0; i < MOCK_MAX_SHARDS; i++) { rawbuf_free(&mock_shards[i].buf); memset(&mock_shards[i], 0, sizeof(mock_shards[i])); } }
static uint32 mem_shard_live(void) { uint32 n = 0; for (uint32 i = 0; i < MOCK_MAX_SHARDS; i++) n += mock_shards[i].used; return n; }
static MemShard *mem_shard_find(const char *name) { for (uint32 i = 0; i < MOCK_MAX_SHARDS; i++) if (mock_shards[i].used && strcmp(mock_shards[i].name, name) == 0) return &mock_shards[i]; return NULL; }

static BufFile *
mock_bf_alloc(MemShard *slot, bool wr)
{
	MemBf	   *bf = calloc(1, sizeof(*bf));
	SIFT_CHECK(bf != NULL);
	bf->ent = slot;
	bf->wr = wr;
	return (BufFile *) bf;
}

static BufFile *
mock_bf_create(FileSet *fs, const char *name)
{
	MemShard   *slot = NULL;
	(void) fs;
	SIFT_CHECK(mem_shard_find(name) == NULL);
	for (uint32 i = 0; i < MOCK_MAX_SHARDS && slot == NULL; i++)
		if (!mock_shards[i].used) slot = &mock_shards[i];
	SIFT_CHECK(slot != NULL);
	memset(slot, 0, sizeof(*slot));
	slot->used = true;
	snprintf(slot->name, sizeof(slot->name), "%s", name);
	return mock_bf_alloc(slot, true);
}

static BufFile *
mock_bf_open(FileSet *fs, const char *name, int mode, bool missing_ok)
{
	MemShard   *slot = mem_shard_find(name);
	(void) fs; (void) mode;
	if (slot == NULL) { SIFT_CHECK(missing_ok); return NULL; }
	return mock_bf_alloc(slot, false);
}

static bool
mock_bf_delete(FileSet *fs, const char *name, bool missing_ok)
{
	MemShard   *slot = mem_shard_find(name);
	(void) fs;
	if (slot == NULL) { SIFT_CHECK(missing_ok); return false; }
	rawbuf_free(&slot->buf);
	memset(slot, 0, sizeof(*slot));
	return true;
}

static void
mock_bf_write(BufFile *file, const void *ptr, size_t size)
{
	MemBf	   *bf = (MemBf *) file;
	SIFT_CHECK(bf->wr);
	if (size == 0) return;
	rawbuf_reserve(&bf->ent->buf, bf->pos + size);
	memcpy(bf->ent->buf.data + bf->pos, ptr, size);
	bf->pos += size;
	if (bf->pos > bf->ent->buf.len) bf->ent->buf.len = bf->pos;
}

static void
mock_bf_read(BufFile *file, void *ptr, size_t size)
{
	MemBf	   *bf = (MemBf *) file;
	SIFT_CHECK(bf->pos + size <= bf->ent->buf.len);
	if (size > 0) memcpy(ptr, bf->ent->buf.data + bf->pos, size);
	bf->pos += size;
}

static int mock_bf_seek_blk(BufFile *f, int64 blk) { if (blk < 0) return -1; ((MemBf *) f)->pos = (uint64) blk * BLCKSZ; return 0; }
static int mock_bf_seek(BufFile *f, int fn, off_t off, int w)
{
	MemBf	   *bf = (MemBf *) f;
	if (fn != 0 || (w != SEEK_SET && w != SEEK_CUR)) return -1;
	bf->pos = w == SEEK_SET ? (uint64) off : (uint64) ((int64) bf->pos + (int64) off);
	return 0;
}
static void mock_bf_close(BufFile *f) { free(f); }
void sift_f2_scope_file_seek(BufFile *f, uint64 off) { ((MemBf *) f)->pos = off; }

#define BufFileCreateFileSet	mock_bf_create
#define BufFileOpenFileSet		mock_bf_open
#define BufFileDeleteFileSet	mock_bf_delete
#define BufFileWrite			mock_bf_write
#define BufFileReadExact		mock_bf_read
#define BufFileSeek				mock_bf_seek
#define BufFileSeekBlock		mock_bf_seek_blk
#define BufFileClose			mock_bf_close
void sift_test_phase_wait(int phase pg_attribute_unused()) {}

#include "col/f2/scope/lz4file.c"
#include "col/f2/scope/handoff.c"
#include "col/f2/cube/merge_par.c"
#undef BufFileCreateFileSet
#undef BufFileOpenFileSet
#undef BufFileDeleteFileSet
#undef BufFileWrite
#undef BufFileReadExact
#undef BufFileSeek
#undef BufFileSeekBlock
#undef BufFileClose

/* Sparse virtual Off64Sink / VirtSection (zero 4 GiB RAM allocation) */
typedef struct VirtRegion { uint64 off; const char *data; uint64 len; } VirtRegion;
typedef struct VirtSection { VirtRegion regs[64]; uint32 nregs; } VirtSection;
typedef struct Off64Split { uint64 real_off, jump; } Off64Split;
typedef struct Off64Sink
{
	SiftScopeWrite *out;
	const SiftScopePool *mm_pool, *l2_pool;
	Off64Split	mm_splits[8], l2_splits[8];
	uint32		nmm_splits, nl2_splits, nchunks;
	uint64		virt_off[32];
	RawBuf		chunks[32];
} Off64Sink;

static void
virt_read(void *arg, uint64 off, uint64 len, void *dst)
{
	const VirtSection *vs = arg;
	memset(dst, 0, (size_t) len);
	for (uint32 i = 0; i < vs->nregs; i++)
	{
		const VirtRegion *r = &vs->regs[i];
		uint64		a = Max(off, r->off), b = Min(off + len, r->off + r->len);
		if (a < b) memcpy((char *) dst + (a - off), r->data + (a - r->off), (size_t) (b - a));
	}
}

static void
off64_put_chunk(Off64Sink *s, uint64 at, const void *bytes, uint64 n)
{
	if (n == 0) return;
	if (s->nchunks == 0 || s->virt_off[s->nchunks - 1] + s->chunks[s->nchunks - 1].len != at)
	{
		SIFT_CHECK(s->nchunks < lengthof(s->chunks));
		s->virt_off[s->nchunks] = at;
		memset(&s->chunks[s->nchunks], 0, sizeof(s->chunks[s->nchunks]));
		s->nchunks++;
	}
	rawbuf_append(&s->chunks[s->nchunks - 1], bytes, n);
}

static void
off64_write_split(Off64Sink *s, const char *bytes, uint64 n, const Off64Split *sp, uint32 nsp)
{
	uint64		pos = 0, cur = s->out->len, tot = 0;
	for (uint32 i = 0; i < nsp; i++)
	{
		SIFT_CHECK(sp[i].real_off >= pos && sp[i].real_off <= n);
		if (sp[i].real_off > pos)
		{
			off64_put_chunk(s, cur, bytes + pos, sp[i].real_off - pos);
			cur += sp[i].real_off - pos;
			pos = sp[i].real_off;
		}
		cur += sp[i].jump;
		tot += sp[i].jump;
	}
	if (n > pos) off64_put_chunk(s, cur, bytes + pos, n - pos);
	s->out->len += tot;
}

static void
off64_sink_write(void *arg, const void *bytes, uint64 n)
{
	Off64Sink  *s = arg;
	if (n == 0) return;
	if (s->mm_pool != NULL && s->nmm_splits > 0 && bytes == s->mm_pool->bytes.data && n == s->mm_pool->len)
	{ off64_write_split(s, (const char *) bytes, n, s->mm_splits, s->nmm_splits); s->mm_pool = NULL; return; }
	if (s->l2_pool != NULL && s->nl2_splits > 0 && bytes == s->l2_pool->bytes.data && n == s->l2_pool->len)
	{ off64_write_split(s, (const char *) bytes, n, s->l2_splits, s->nl2_splits); s->l2_pool = NULL; return; }
	off64_put_chunk(s, s->out->len, bytes, n);
}

static void off64_sink_to_virt(const Off64Sink *s, VirtSection *vs)
{ memset(vs, 0, sizeof(*vs)); for (uint32 i = 0; i < s->nchunks; i++) vs->regs[vs->nregs++] = (VirtRegion) {s->virt_off[i], s->chunks[i].data, s->chunks[i].len}; }

static void off64_sink_free(Off64Sink *s)
{ for (uint32 i = 0; i < s->nchunks; i++) rawbuf_free(&s->chunks[i]); memset(s, 0, sizeof(*s)); }

static double now_ms(void) { struct timespec ts; clock_gettime(CLOCK_MONOTONIC, &ts); return (double) ts.tv_sec * 1000.0 + (double) ts.tv_nsec / 1e6; }

static void zone_of(SiftScopeZone *z, const int64 *v, uint32 n)
{ *z = (SiftScopeZone) {.min = v[0], .max = v[0], .has_min_max = true}; for (uint32 i = 1; i < n; i++) { z->min = Min(z->min, v[i]); z->max = Max(z->max, v[i]); } }

static void check_cube_eq(bool h1, SiftScopeCubeAcc *c1, bool h2, SiftScopeCubeAcc *c2, const char *label, const char *what, uint32 k)
{ SIFT_CHECKF(h1 == h2 && (!h1 || sift_scube_equal(c1, c2)), "%s: %s mismatch ord=%u", label, what, k); if (h1) sift_scube_free(c1); if (h2) sift_scube_free(c2); }

#define SYNTH_MAX_ROWS	256U
#define DAY_USEC		INT64CONST(86400000000)

typedef struct SynthSrc
{
	uint32		s, n;
	int32		base_mo;
	void		(*fill) (struct SynthSrc *st, uint32 gidx);
	int64		member[SYNTH_MAX_ROWS], time[SYNTH_MAX_ROWS], extra[SYNTH_MAX_ROWS], meas[SYNTH_MAX_ROWS];
	uint8		excl[SYNTH_MAX_ROWS];
} SynthSrc;

static void
synth_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	SynthSrc   *st = arg;
	uint32		nnull = 0;
	st->fill(st, gidx);
	memset(h, 0, sizeof(*h));
	h->nrows = st->n;
	zone_of(&h->member, st->member, st->n);
	zone_of(&h->time, st->time, st->n);
	zone_of(&h->extra_topk[0], st->extra, st->n);
	for (uint32 i = 0; i < st->n; i++) nnull += (st->excl[i] == 0);
	h->has_filter_zone = true;
	h->filter = (SiftScopeZone) {.nnull = nnull};
}

static void
synth_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	SynthSrc   *st = arg;
	st->fill(st, gidx);
	r->n = st->n; r->member = st->member; r->time = st->time;
	r->extra[0] = st->extra; r->meas[0] = st->meas; r->excluded = st->excl;
	*map = NULL;
}

static SiftScopeBuildSpec
make_spec(SiftScopeWrite *out_wr, uint32 flags, uint64 nrows)
{
	SiftScopeBuildSpec spec = {.shape = {.nmeas = 1}, .flags = flags, .member_leaf = 0, .time_leaf = 1,
		.null_filter_leaf = 2, .ntopk_rings = 2, .schema_hash = 0x520ULL, .meta_epoch = 7,
		.mem_budget = 8U << 20, .pool_limit = 256U << 10, .nrows = nrows, .output = out_wr};
	memset(spec.extra_leaf, 0xFF, sizeof(spec.extra_leaf));
	spec.extra_leaf[0] = 3;
	return spec;
}

static void
build_synth_src(uint32 s, int32 base_mo, void (*fill) (SynthSrc *, uint32),
				uint32 (*runs) (void *, uint32, SiftEntHome *), SiftScopePairMap *pm,
				uint32 flags, uint64 nrows, uint64 part_gen, uint32 ngrans,
				RawBuf *out_buf, SiftScopeSection *out_sec, SiftScopeMeta *out_meta)
{
	SynthSrc	st = {.s = s, .base_mo = base_mo, .fill = fill};
	SiftScopeWrite swr = {.append = rawbuf_append, .arg = out_buf};
	SiftScopeBuildSpec sspec = make_spec(&swr, flags, nrows);
	SiftScopeGranSource gs = {&st, synth_head, NULL, NULL, synth_rows, runs, NULL};
	SiftScopeBuild *b = sift_scope_build_begin(&sspec, pm);
	(void) sift_scope_build_add_part(b, part_gen, ngrans);
	for (uint32 g = 0; g < ngrans; g++) sift_scope_build_on_granule(b, &gs, g);
	sift_scope_build_end(b, NULL, NULL);
	*out_sec = (SiftScopeSection) {.len = out_buf->len, .read = rawbuf_read, .arg = out_buf};
	SIFT_CHECK(sift_scope_meta_open_range(out_meta, out_sec, 0));
}

static void
verify_decoded_parity(const SiftScopeMeta *a, const SiftScopeMeta *b, int32 base_mo, const char *label)
{
	const int32 base_yr = sift_scope_year_of(base_mo);
	int32		d0 = sift_scope_day_of(sift_scope_month_start(base_mo));
	SIFT_CHECKF(a->hdr.nkeys == b->hdr.nkeys && a->hdr.nl1_nodes == b->hdr.nl1_nodes &&
				a->hdr.nl0_slices == b->hdr.nl0_slices && a->hdr.nparts == b->hdr.nparts &&
				a->hdr.total_granules == b->hdr.total_granules && a->ntopk_rings == b->ntopk_rings,
				"%s: hdr mismatch", label);
	for (uint32 sl = 0; sl < a->hdr.nl0_slices; sl++)
	{
		SiftScopeCubeAcc c1, c2;
		check_cube_eq(sift_scope_slice_cube(a, sl, &c1), &c1, sift_scope_slice_cube(b, sl, &c2), &c2, label, "L0", sl);
	}
	for (uint32 k = 0; k < a->hdr.nkeys; k++)
	{
		SiftScopeL2Root ra = {0}, rb = {0}, rf = {0};
		const SiftScopeL2Root *r1 = sift_scope_root_at(a, k, &ra), *r2 = sift_scope_root_at(b, k, &rb);
		SiftScopeCubeAcc c1, c2;
		SIFT_CHECKF(sift_scope_l2_find(b, r1->scope_key, &rf) != NULL && rf.scope_key == r1->scope_key &&
					r1->scope_key == r2->scope_key && r1->row_count == r2->row_count &&
					r1->l1_first == r2->l1_first && r1->l1_count == r2->l1_count && r1->nmonths == r2->nmonths,
					"%s: root mismatch ord=%u", label, k);
		for (uint32 ni = 0; ni < r1->l1_count; ni++)
		{
			SiftScopeL1Node na = {0}, nb = {0};
			const SiftScopeL1Node *n1, *n2;
			SiftScopeGranRef g1[SIFT_SCOPE_L1_CAP], g2[SIFT_SCOPE_L1_CAP];
			SiftScopeQueryNeeds qg = {.month = SIFT_SCOPE_NO_MONTH, .unfiltered_excl = true};
			SiftScopeQueryNeeds qgm = {.month = base_mo, .unfiltered_excl = true};
			uint32		nr1, nr2;
			if (r1->l1_count > 16 && ni > 2 && ni + 2 < r1->l1_count && (ni % 17) != 0) continue;
			n1 = sift_scope_node_at(a, r1->l1_first + ni, &na);
			n2 = sift_scope_node_at(b, r2->l1_first + ni, &nb);
			nr1 = sift_scope_node_refs(a, n1, g1);
			nr2 = sift_scope_node_refs(b, n2, g2);
			SIFT_CHECKF(n1->node_id == n2->node_id && n1->key_ordinal == n2->key_ordinal &&
						n1->row_count == n2->row_count && nr1 == nr2 && memcmp(g1, g2, sizeof(*g1) * nr1) == 0 &&
						sift_scope_node_has_member(a, n1, n1->member_lo) == sift_scope_node_has_member(b, n2, n2->member_lo) &&
						!sift_scope_node_has_member(b, n2, n2->member_hi + 99999), "%s: L1 %u/%u", label, k, ni);
			check_cube_eq(sift_scope_node_cube(a, n1, SIFT_SCOPE_NO_MONTH, &c1), &c1, sift_scope_node_cube(b, n2, SIFT_SCOPE_NO_MONTH, &c2), &c2, label, "L1 all", k);
			check_cube_eq(sift_scope_node_cube(a, n1, base_mo, &c1), &c1, sift_scope_node_cube(b, n2, base_mo, &c2), &c2, label, "L1 mo0", k);
			check_cube_eq(sift_scope_node_cube(a, n1, base_mo + 3, &c1), &c1, sift_scope_node_cube(b, n2, base_mo + 3, &c2), &c2, label, "L1 mo3", k);
			check_cube_eq(sift_scope_node_gross_cube(a, n1, &qg, &c1), &c1, sift_scope_node_gross_cube(b, n2, &qg, &c2), &c2, label, "L1 gross", k);
			check_cube_eq(sift_scope_node_gross_cube(a, n1, &qgm, &c1), &c1, sift_scope_node_gross_cube(b, n2, &qgm, &c2), &c2, label, "L1 gross mo", k);
		}
		check_cube_eq(sift_scope_key_cube(a, r1, SIFT_SCOPE_NO_MONTH, &c1), &c1, sift_scope_key_cube(b, r2, SIFT_SCOPE_NO_MONTH, &c2), &c2, label, "L2 all", k);
		for (int32 mo = base_mo; mo < base_mo + 18; mo += 4)
			check_cube_eq(sift_scope_key_cube(a, r1, mo, &c1), &c1, sift_scope_key_cube(b, r2, mo, &c2), &c2, label, "L2 mo", k);
		for (uint32 ring = 0; ring < a->ntopk_rings; ring++)
		{
			SiftScopeNewest e1[SIFT_SCOPE_TOPK_CAP], e2[SIFT_SCOPE_TOPK_CAP];
			uint32		n1 = sift_scope_topk_get_ring(a, r1, ring, e1), n2 = sift_scope_topk_get_ring(b, r2, ring, e2);
			SIFT_CHECKF(n1 == n2 && memcmp(e1, e2, sizeof(*e1) * n1) == 0 &&
						sift_scope_ring_excl_mask(a, r1, ring) == sift_scope_ring_excl_mask(b, r2, ring), "%s: TopK r=%u ord=%u", label, ring, k);
		}
		{
			uint32		nm1 = sift_scope_monthmap_nmonths(a, r1), nm2 = sift_scope_monthmap_nmonths(b, r2);
			SiftScopeMonthBucket bk1[32], bk2[32];
			uint32		gr1[64], gr2[64];
			SIFT_CHECKF(nm1 == nm2 && sift_scope_monthmap_ngranules(a, r1) == sift_scope_monthmap_ngranules(b, r2), "%s: MM hdr ord=%u", label, k);
			if (nm1 > 0 && nm1 <= 32)
			{
				uint32		nb1 = sift_scope_monthmap_buckets(a, r1, bk1, 32), nb2 = sift_scope_monthmap_buckets(b, r2, bk2, 32);
				SIFT_CHECKF(nb1 == nb2 && memcmp(bk1, bk2, sizeof(*bk1) * nb1) == 0, "%s: MM bkt ord=%u", label, k);
				if (nb1 > 0)
				{
					uint32		ng1 = sift_scope_monthmap_granules(a, r1, bk1[0].month_id, gr1, 64);
					uint32		ng2 = sift_scope_monthmap_granules(b, r2, bk2[0].month_id, gr2, 64);
					SIFT_CHECKF(ng1 == ng2 && memcmp(gr1, gr2, sizeof(*gr1) * ng1) == 0, "%s: MM gr ord=%u", label, k);
				}
			}
		}
		for (int32 yr = base_yr; yr <= base_yr + 1; yr++)
			check_cube_eq(sift_scope_key_year_cube(a, k, yr, true, &c1), &c1, sift_scope_key_year_cube(b, k, yr, true, &c2), &c2, label, "Year", k);
		check_cube_eq(sift_scope_key_dayrange_cube(a, k, d0 + 10, d0 + 190, &c1), &c1, sift_scope_key_dayrange_cube(b, k, d0 + 10, d0 + 190, &c2), &c2, label, "Day", k);
		check_cube_eq(sift_scope_excl_cube(a, k, SIFT_SCOPE_NO_MONTH, true, &c1), &c1, sift_scope_excl_cube(b, k, SIFT_SCOPE_NO_MONTH, true, &c2), &c2, label, "Excl", k);
		check_cube_eq(sift_scope_excl_year_cube(a, k, base_yr, true, &c1), &c1, sift_scope_excl_year_cube(b, k, base_yr, true, &c2), &c2, label, "ExclY", k);
		check_cube_eq(sift_scope_excl_dayrange_cube(a, k, d0, d0 + 300, &c1), &c1, sift_scope_excl_dayrange_cube(b, k, d0, d0 + 300, &c2), &c2, label, "ExclD", k);
	}
}

/* ---------------------------------------------------------------------------
 * Test 1: 520-key shard-boundary byte-for-byte parity (memcmp == 0)
 * ------------------------------------------------------------------------- */
#define P_NKEYS			520U
#define P_NSRC			4U
#define P_MEGA_ORD		100U
#define P_MEGA_GRANS	6144U
#define P_NORM_GRANS	16U
#define P_SLICE_GRANS	2U
#define P_PART_GRANS	(P_MEGA_GRANS + P_NORM_GRANS + P_SLICE_GRANS)

static bool p_is_gap(uint32 k) { return k == 0 || k == 128 || k == 384 || k == 519; }
static bool p_key_in_src(uint32 k, uint32 s)
{
	if (p_is_gap(k)) return false;
	if (k == P_MEGA_ORD) return true;
	if ((k % 3) == 1) return (k % P_NSRC) == s;
	if ((k % 3) == 2) return (k % P_NSRC) == s || ((k + 1) % P_NSRC) == s;
	return true;
}

static void
p520_fill(SynthSrc *st, uint32 gidx)
{
	uint32		n = 0;
	if (gidx < P_MEGA_GRANS)
		for (uint32 j = 0; j < 2; j++, n++)
		{
			int32		mo = st->base_mo + (int32) ((gidx + st->s * 3 + j) % 16);
			st->member[n] = 1 + (int64) j;
			st->time[n] = sift_scope_month_start(mo) + (int64) ((gidx + j) % 25) * DAY_USEC + (int64) (st->s * 1000 + gidx * 7 + j);
			st->extra[n] = (int64) (st->s * 100000 + gidx * 13 + j * 5);
			st->meas[n] = (int64) (10 + ((gidx + j) % 97));
			st->excl[n] = (j == 1 && (gidx % 8) == 0) ? 1 : 0;
		}
	else if (gidx < P_MEGA_GRANS + P_NORM_GRANS)
	{
		for (uint32 k = gidx - P_MEGA_GRANS; k < P_NKEYS; k += P_NORM_GRANS)
			if (k != P_MEGA_ORD && p_key_in_src(k, st->s))
				for (uint32 j = 0; j < 4; j++, n++)
				{
					int32		mo = st->base_mo + (int32) ((k + st->s * 3 + j * 5) % 18);
					st->member[n] = (j == 3 && k >= 10 && k < 26) ? (int64) k : (int64) (100 + k);
					st->time[n] = sift_scope_month_start(mo) + (int64) ((k + j * 4) % 26) * DAY_USEC + (int64) (st->s * 500 + k * 3 + j);
					st->extra[n] = (int64) (st->s * 50000 + k * 19 + j * 11);
					st->meas[n] = (int64) (5 + ((k * 7 + st->s * 13 + j) % 200));
					st->excl[n] = ((k % 2) == 0 && j == 2) ? 1 : 0;
				}
		if (n < 2)
			for (uint32 j = 0; j < 2; j++, n++)
			{
				st->member[n] = 1 + (int64) j; st->time[n] = sift_scope_month_start(st->base_mo) + j;
				st->extra[n] = 1 + j; st->meas[n] = 1; st->excl[n] = 0;
			}
	}
	else
	{
		uint32		sg = gidx - P_MEGA_GRANS - P_NORM_GRANS;
		uint32		k0 = 6 + st->s * 12 + sg * 6, k1 = 300 + st->s * 12 + sg * 6;
		for (uint32 r = 0; r < 80; r++, n++)
		{
			uint32		k = r < 40 ? k0 : k1;
			int32		mo = st->base_mo + (int32) ((r + st->s) % 14);
			st->member[n] = (int64) (100 + k);
			st->time[n] = sift_scope_month_start(mo) + (int64) (r % 24) * DAY_USEC + (int64) (st->s * 100 + r);
			st->extra[n] = (int64) (st->s * 70000 + r * 31 + k);
			st->meas[n] = (int64) (20 + (r % 50));
			st->excl[n] = ((k % 2) == 0 && (r % 10) == 0) ? 1 : 0;
		}
	}
	st->n = n;
}

static uint32
p520_runs(void *arg, uint32 gidx, SiftEntHome *out)
{
	SynthSrc   *st = arg;
	uint32		nr = 0;
	st->fill(st, gidx);
	for (uint32 i = 0; i < st->n; i++)
	{
		int64		e = st->member[i];
		int64		home = (e <= 2) ? (1000 + P_MEGA_ORD) : (e < 100) ? (1000 + e) : (1000 + (e - 100));
		if (nr == 0 || out[nr - 1].entity_id != e) out[nr++] = (SiftEntHome) {e, home};
	}
	return nr;
}

static SiftScopePairMap *
p520_pairs(void)
{
	SiftScopeMemberKey *p = palloc(sizeof(*p) * (P_NKEYS + 64));
	uint64		n = 0;
	p[n++] = (SiftScopeMemberKey) {1, 1000 + P_MEGA_ORD};
	p[n++] = (SiftScopeMemberKey) {2, 1000 + P_MEGA_ORD};
	for (uint32 k = 0; k < P_NKEYS; k++)
		if (k != P_MEGA_ORD) p[n++] = (SiftScopeMemberKey) {100 + (int64) k, 1000 + (int64) k};
	for (uint32 i = 0; i < 16; i++)
	{
		p[n++] = (SiftScopeMemberKey) {10 + (int64) i, 1000 + 10 + (int64) i};
		p[n++] = (SiftScopeMemberKey) {10 + (int64) i, 1000 + 300 + (int64) i};
	}
	return sift_spm_build(p, n, false);
}

static void
test_520_key_parity(void)
{
	const int32 base_mo = sift_scope_month_of(INT64CONST(757382400000000));
	const uint32 flags = SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_CLUSTERED_PP;
	SiftScopePairMap *pm = p520_pairs();
	RawBuf		src_bufs[P_NSRC] = {0}, ser_buf = {0}, par_buf = {0};
	SiftScopeSection src_secs[P_NSRC];
	SiftScopeMeta src_metas[P_NSRC] = {0};
	SiftScopeMergeSrc msrc[P_NSRC];
	SiftScopePartMapEntry parts[P_NSRC + 1];
	SiftScopeWrite ser_wr = {.append = rawbuf_append, .arg = &ser_buf};
	SiftScopeWrite par_wr = {.append = rawbuf_append, .arg = &par_buf};
	SiftScopeBuildSpec ser_spec = make_spec(&ser_wr, flags, 4000000ULL), par_spec = make_spec(&par_wr, flags, 4000000ULL);
	SiftScopeMergeJob ser_job, par_job;
	SiftScopeParMergePlan plan;
	SharedFileSet dummy_fs = {0};
	uint64		total_in_l1 = 0, mega_in_l1 = 0, par_peak = 0;
	bool		mega_isolated = false, cross_256 = false, cross_512 = false;
	uint32		out_ord = 0;
	double		t0 = now_ms();
	SIFT_CHECK(pm->nkeys == P_NKEYS);
	parts[0] = (SiftScopePartMapEntry) {0, 0, SIFT_TOPK_COMPACT_GRANS};
	for (uint32 s = 0; s < P_NSRC; s++)
	{
		SiftScopeL2Root mr = {0};
		build_synth_src(s, base_mo, p520_fill, p520_runs, pm, flags, 4000000ULL,
						100 + s, P_PART_GRANS, &src_bufs[s], &src_secs[s], &src_metas[s]);
		SIFT_CHECKF(src_metas[s].hdr.nl0_slices > 0 && (src_metas[s].hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0,
					"src %u missing L0 slices or EM", s);
		total_in_l1 += src_metas[s].hdr.nl1_nodes;
		SIFT_CHECK(sift_scope_l2_find(&src_metas[s], 1000 + P_MEGA_ORD, &mr) != NULL);
		mega_in_l1 += mr.l1_count;
		parts[s + 1] = (SiftScopePartMapEntry) {100 + s, SIFT_TOPK_COMPACT_GRANS + s * P_PART_GRANS, P_PART_GRANS};
		msrc[s] = (SiftScopeMergeSrc) {.meta = &src_metas[s], .gidx_shift = SIFT_TOPK_COMPACT_GRANS + s * P_PART_GRANS};
	}
	SIFT_CHECKF(mega_in_l1 * 5 > total_in_l1, "mega-key L1=%llu/%llu (need >20%%)",
				(unsigned long long) mega_in_l1, (unsigned long long) total_in_l1);
	ser_job = (SiftScopeMergeJob) {.spec = &ser_spec, .pm = pm, .parts = parts, .nparts = P_NSRC + 1, .src = msrc, .nsrc = P_NSRC};
	par_job = (SiftScopeMergeJob) {.spec = &par_spec, .pm = pm, .parts = parts, .nparts = P_NSRC + 1, .src = msrc, .nsrc = P_NSRC, .peak_bytes = &par_peak};

	SIFT_CHECKF(sift_scope_par_merge_plan(&par_job, 3, &plan), "par_merge_plan failed");
	SIFT_CHECKF(plan.wide && plan.nrings == 2 && plan.slice_base[1] > 0 && plan.slice_base[3] > plan.slice_base[2],
				"plan wide=%d nrings=%u slice_base=(%u,%u,%u,%u)", (int) plan.wide, plan.nrings,
				plan.slice_base[0], plan.slice_base[1], plan.slice_base[2], plan.slice_base[3]);
	for (uint32 i = 0; i < plan.nitems; i++)
	{
		uint32		active = 0;

		for (uint32 k = plan.items[i].key_lo; k < plan.items[i].key_hi; k++) active += !p_is_gap(k);
		if (plan.items[i].key_lo == P_MEGA_ORD && plan.items[i].key_hi == P_MEGA_ORD + 1)
		{
			mega_isolated = true;
			SIFT_CHECKF(plan.order[0] == i, "mega-key item %u not order[0]", i);
		}
		if (out_ord < 256 && out_ord + active > 256) cross_256 = true;
		if (out_ord < 512 && out_ord + active > 512) cross_512 = true;
		out_ord += active;
	}
	SIFT_CHECKF(mega_isolated && cross_256 && cross_512 && out_ord == 516,
				"plan geometry mega=%d c256=%d c512=%d active=%u", mega_isolated, cross_256, cross_512, out_ord);

	mem_shard_reset();
	sift_scope_par_merge_worker(&par_job, &plan, &dummy_fs, "par520", NULL);
	SIFT_CHECKF(mem_shard_live() > 0, "worker wrote 0 shards");
	sift_scope_par_merge_finish(&par_job, &plan, &dummy_fs, "par520", NULL);
	SIFT_CHECKF(mem_shard_live() == 0, "leaked %u shards", mem_shard_live());
	sift_scope_merge(&ser_job, NULL);

	SIFT_CHECKF(par_buf.len == ser_buf.len && memcmp(par_buf.data, ser_buf.data, (size_t) ser_buf.len) == 0,
				"520-key memcmp mismatch (par=%llu ser=%llu)", (unsigned long long) par_buf.len, (unsigned long long) ser_buf.len);

	/* Bounded shared handoff: fewer slots than shards, excess spills, all slots recycle on stitch */
	{
		const uint64 shm_cap = 512 * 1024;
		char	   *shm = malloc(shm_cap);
		RawBuf		shm_buf = {0};
		SiftScopeWrite shm_out = {.append = rawbuf_append, .arg = &shm_buf};
		SiftScopeBuildSpec shm_spec = make_spec(&shm_out, flags, 4000000ULL);
		SiftScopeMergeJob shm_job = {.spec = &shm_spec, .pm = pm, .parts = parts, .nparts = P_NSRC + 1, .src = msrc, .nsrc = P_NSRC};

		SIFT_CHECK(shm != NULL);
		SIFT_CHECK(sift_scope_par_merge_plan(&shm_job, 3, &plan));
		sift_scope_par_merge_set_handoff(&plan, shm_cap);
		SIFT_CHECKF(plan.pool_nslots > 0 && plan.pool_nslots < plan.active_items,
					"expected bounded slot pool: nslots=%u active=%u", plan.pool_nslots, plan.active_items);
		mem_shard_reset();
		sift_scope_par_merge_worker(&shm_job, &plan, &dummy_fs, "par520shm", shm);
		sift_scope_par_merge_finish(&shm_job, &plan, &dummy_fs, "par520shm", shm);
		SIFT_CHECKF(mem_shard_live() == 0, "leaked %u shm-handoff shards", mem_shard_live());
		SIFT_CHECKF(plan.pool_free_n == plan.pool_next,
					"slot recycle mismatch: free=%u next=%u", plan.pool_free_n, plan.pool_next);
		SIFT_CHECKF(shm_buf.len == ser_buf.len && memcmp(shm_buf.data, ser_buf.data, (size_t) ser_buf.len) == 0,
					"520-key shm-handoff memcmp mismatch (shm=%llu ser=%llu)",
					(unsigned long long) shm_buf.len, (unsigned long long) ser_buf.len);
		rawbuf_free(&shm_buf);
		free(shm);
	}
	{
		SiftScopeSection sa = {.len = ser_buf.len, .read = rawbuf_read, .arg = &ser_buf};
		SiftScopeSection sb = {.len = par_buf.len, .read = rawbuf_read, .arg = &par_buf};
		SiftScopeMeta ma = {0}, mb = {0};
		SiftScopeL2Root tmp = {0};
		SiftScopeCubeAcc ec;
		uint32		want = SIFT_SMETA_TOPK_WIDE | SIFT_SMETA_MULTI_TOPK | flags;

		SIFT_CHECK(sift_scope_meta_open_range(&ma, &sa, 0) && sift_scope_meta_open_range(&mb, &sb, 0));
		SIFT_CHECKF((mb.hdr.flags & want) == want && mb.hdr.nkeys == 516 && mb.keydir.len == 3 * sizeof(int64),
					"flags=0x%x nkeys=%u keydir=%llu", mb.hdr.flags, mb.hdr.nkeys, (unsigned long long) mb.keydir.len);
		verify_decoded_parity(&ma, &mb, base_mo, "520-key");
		SIFT_CHECK(sift_scope_l2_find(&mb, 1000, &tmp) == NULL &&
				   sift_scope_l2_find(&mb, 1000 + 128, &tmp) == NULL &&
				   sift_scope_l2_find(&mb, 1000 + 519, &tmp) == NULL);
		SIFT_CHECK(sift_scope_l2_find(&mb, 1000 + 3, &tmp) != NULL &&
				   !sift_scope_excl_cube(&mb, sift_scope_root_ordinal(&mb, &tmp), SIFT_SCOPE_NO_MONTH, true, &ec));
		for (int64 ent = 1; ent <= 25; ent++)
		{
			int64		h1[4], h2[4];
			uint32		nh1 = 0, nh2 = 0;
			SiftScopeCubeAcc em1, em2;

			if (ent > 2 && ent < 10) continue;
			SIFT_CHECKF(sift_scope_ent_route(&ma, ent, h1, 4, &nh1) == sift_scope_ent_route(&mb, ent, h2, 4, &nh2) &&
						nh1 == nh2 && memcmp(h1, h2, sizeof(*h1) * nh1) == 0, "ent_route ent=%lld", (long long) ent);
			check_cube_eq(sift_scope_entity_month_cube(&ma, ent, base_mo, base_mo + 17, true, true, ser_spec.shape, &em1), &em1,
						  sift_scope_entity_month_cube(&mb, ent, base_mo, base_mo + 17, true, true, par_spec.shape, &em2), &em2,
						  "520-key", "entity_month", (uint32) ent);
		}
		sift_scope_meta_close(&ma);
		sift_scope_meta_close(&mb);
	}
	printf("  [520-key parity] nitems=%u active=516/520 mega_l1=%llu/%llu (%.1f%%) bytes=%llu elapsed=%.1fms\n",
		   plan.nitems, (unsigned long long) mega_in_l1, (unsigned long long) total_in_l1,
		   100.0 * (double) mega_in_l1 / (double) total_in_l1, (unsigned long long) par_buf.len, now_ms() - t0);
	for (uint32 s = 0; s < P_NSRC; s++) { sift_scope_meta_close(&src_metas[s]); rawbuf_free(&src_bufs[s]); }
	rawbuf_free(&ser_buf); rawbuf_free(&par_buf); sift_spm_free(pm);
}

/* ---------------------------------------------------------------------------
 * Test 2: Synthetic >4 GiB OFF64 stitch verification (L1, MonthMap, L2)
 * ------------------------------------------------------------------------- */
#define O_NKEYS		16U
#define O_NSRC		2U
#define O_GRANS		96U
#define O_SHARDS	4U

static void
o64_fill(SynthSrc *st, uint32 gidx)
{
	for (uint32 k = 0; k < O_NKEYS; k++)
		for (uint32 j = 0; j < 2; j++)
		{
			uint32		idx = k * 2 + j;
			int32		mo = st->base_mo + (int32) ((gidx + k + st->s * 3 + j * 2) % 8);

			st->member[idx] = 1 + (int64) idx;
			st->time[idx] = sift_scope_month_start(mo) + (int64) ((gidx + j * 5) % 24) * DAY_USEC + (int64) (st->s * 1000 + gidx * 17 + k * 3 + j);
			st->extra[idx] = (int64) (st->s * 10000 + gidx * 41 + k * 7 + j);
			st->meas[idx] = (int64) (100 + k * 11 + st->s * 7 + j);
			st->excl[idx] = (j == 1 && (gidx % 4) == 0) ? 1 : 0;
		}
	st->n = O_NKEYS * 2;
}

static SiftScopePairMap *
o64_pairs(void)
{
	SiftScopeMemberKey *p = palloc(sizeof(*p) * O_NKEYS * 2);

	for (uint32 k = 0; k < O_NKEYS; k++)
	{
		p[k * 2] = (SiftScopeMemberKey) {1 + (int64) (k * 2), 2000 + (int64) k};
		p[k * 2 + 1] = (SiftScopeMemberKey) {2 + (int64) (k * 2), 2000 + (int64) k};
	}
	return sift_spm_build(p, O_NKEYS * 2, false);
}

static void
shard_convert_l1_off64(const char *name, SiftHandoffLen *shard_len, uint32 local_hi_val)
{
	MemShard   *ent = mem_shard_find(name);
	SiftLz4Reader lr;
	SiftLz4Writer lw;
	BufFile    *f;
	RawBuf		raw = {0};
	SiftParShardFooter ft;
	uint32	   *his;
	uint64		hi_off;

	SIFT_CHECK(ent != NULL && shard_len->disk_len == ent->buf.len);
	f = mock_bf_alloc(ent, false);
	sift_lz4r_open(&lr, f, shard_len->disk_len);
	rawbuf_reserve(&raw, lr.raw_len);
	sift_lz4r_read(&lr, 0, lr.raw_len, raw.data);
	raw.len = lr.raw_len;
	sift_lz4r_close(&lr);
	mock_bf_close(f);

	SIFT_CHECK(raw.len >= sizeof(ft));
	memcpy(&ft, raw.data + raw.len - sizeof(ft), sizeof(ft));
	SIFT_CHECK(ft.magic == SIFT_PAR_SHARD_MAGIC && (ft.flags & SIFT_PAR_SHARD_L1_OFF64) == 0 && ft.nnodes > 0);
	for (uint32 i = 0; i < ft.nnodes; i++)
	{
		SiftScopeL1Node d;
		uint64		doff = ft.l1_desc_off + (uint64) i * sizeof(d);
		uint32		ob;

		memcpy(&d, raw.data + doff, sizeof(d));
		ob = (d.flags & SIFT_L1_REL_OFF) != 0 ? 0 : d.ref_off;
		d.flags |= SIFT_L1_REL_OFF | SIFT_L1_CELL_REL;
		d.all_cube_off -= ob;
		if (d.bloom_len > 0) d.bloom_off -= ob;
		if (d.nmonths > 0) d.month_dir_off -= ob;
		if (d.day_len > 0) d.day_off -= ob;
		if (d.excl_len > 0) d.excl_off -= ob;
		memcpy(raw.data + doff, &d, sizeof(d));
	}
	hi_off = raw.len - sizeof(ft);
	his = malloc((size_t) ft.nnodes * sizeof(uint32));
	SIFT_CHECK(his != NULL);
	for (uint32 i = 0; i < ft.nnodes; i++) his[i] = local_hi_val;
	ft.flags |= SIFT_PAR_SHARD_L1_OFF64; ft.l1_hi_off = hi_off; ft.l1_hi_len = (uint64) ft.nnodes * sizeof(uint32);
	raw.len = hi_off;
	rawbuf_append(&raw, his, ft.l1_hi_len);
	rawbuf_append(&raw, &ft, sizeof(ft));
	ent->buf.len = 0;
	f = mock_bf_alloc(ent, true);
	sift_lz4w_init(&lw, f, CurrentMemoryContext);
	sift_lz4w_write(&lw, raw.data, raw.len);
	shard_len->disk_len = sift_lz4w_finish(&lw);
	shard_len->raw_len = raw.len;
	mock_bf_close(f);
	free(his);
	rawbuf_free(&raw);
}

typedef struct StitchState { int mode; Off64Sink *sink; uint32 l1_first[O_SHARDS], key_first[O_SHARDS]; uint64 l1_base[O_SHARDS], l1_start; } StitchState;
static StitchState g_st;

static void
off64_stitch_hook(uint32 idx, const struct SiftEmitStreamStitch *info)
{
	Off64Sink  *sk = g_st.sink;
	const SiftScopePool *mm_p = (const SiftScopePool *) info->mm_wr->arg;
	const SiftScopePool *l2_p = (const SiftScopePool *) info->l2_wr->arg;

	g_st.l1_start = info->l1_start;
	if (idx < O_SHARDS) { g_st.l1_first[idx] = *info->nnodes; g_st.key_first[idx] = *info->nkeys; }
	sk->mm_pool = mm_p;
	sk->l2_pool = l2_p;
	if (g_st.mode == 0)
	{
		/* 2A: S0 <4G; S1 L1 straddles 0xFFFFFFF0 & MM>4G/L2<=4G [a]; S2 pre-off64 >4G & L2>4G [c+d]; S3 >8G */
		if (idx == 1)
		{
			sift_scope_write_pad(info->out); info->out->len = info->l1_start + UINT64CONST(0xFFFFFFF0);
			sk->mm_splits[sk->nmm_splits++] = (Off64Split) {mm_p->len, UINT64CONST(0x100000080)};
			info->mm_wr->len += UINT64CONST(0x100000080);
		}
		else if (idx == 2)
		{
			sift_scope_write_pad(info->l2_wr);
			sk->l2_splits[sk->nl2_splits++] = (Off64Split) {l2_p->len, UINT64CONST(0x100000100)};
			info->l2_wr->len += UINT64CONST(0x100000100);
		}
		else if (idx == 3)
		{
			sift_scope_write_pad(info->out); info->out->len += UINT64CONST(0x100000000);
			sk->mm_splits[sk->nmm_splits++] = (Off64Split) {mm_p->len, UINT64CONST(0x100000000)};
			info->mm_wr->len += UINT64CONST(0x100000000);
			sift_scope_write_pad(info->l2_wr);
			sk->l2_splits[sk->nl2_splits++] = (Off64Split) {l2_p->len, UINT64CONST(0x100000000)};
			info->l2_wr->len += UINT64CONST(0x100000000);
		}
	}
	else if (g_st.mode == 1 && idx == 1)
	{
		/* 2B: Case (b) - L2 straddles 0xFFFFFFF0 then >4G while MM<=4G and L1<=4G */
		sift_scope_write_pad(info->l2_wr);
		sk->l2_splits[sk->nl2_splits++] = (Off64Split) {l2_p->len, UINT64CONST(0xFFFFFFF0) - info->l2_wr->len};
		info->l2_wr->len = UINT64CONST(0xFFFFFFF0);
	}
	else if (g_st.mode == 2 && (idx == 1 || idx == 2))
	{ sift_scope_write_pad(info->out); info->out->len += (idx == 1 ? UINT64CONST(0x100000080) : UINT64CONST(0x100000000)); }
	if (idx < O_SHARDS) { sift_scope_write_pad(info->out); g_st.l1_base[idx] = info->out->len - info->l1_start; }
}

static void
run_off64_case(int mode, const SiftScopeParMergePlan *base_plan, const RawBuf bak[O_SHARDS],
			   SiftScopePairMap *pm, const SiftScopePartMapEntry *parts, const SiftScopeMergeSrc *msrc,
			   const SiftScopeMeta *ser_meta, int32 base_mo)
{
	SiftScopeParMergePlan plan = *base_plan;
	Off64Sink	sink = {0};
	SiftScopeWrite out = {.append = off64_sink_write, .arg = &sink};
	SiftScopeBuildSpec spec = make_spec(&out, SIFT_SMETA_DUAL_EXCL, 100000ULL);
	SiftScopeMergeJob job = {.spec = &spec, .pm = pm, .parts = parts, .nparts = O_NSRC, .src = msrc, .nsrc = O_NSRC};
	SharedFileSet dummy_fs = {0};
	VirtSection vs;
	SiftScopeSection obj;
	SiftScopeMeta m = {0}, m_lazy = {0};
	SiftParShardFooter ft1;
	RawBuf		raw1 = {0};
	uint64		hi_off;

	mem_shard_reset();
	for (uint32 i = 0; i < O_SHARDS; i++)
	{
		char		name[MAXPGPATH];
		BufFile    *f;

		snprintf(name, sizeof(name), "o64.%u", i);
		f = mock_bf_create(NULL, name);
		mock_bf_write(f, bak[i].data, (size_t) bak[i].len);
		mock_bf_close(f);
		plan.shard_len[i] = (SiftHandoffLen) {.raw_len = base_plan->shard_len[i].raw_len, .disk_len = bak[i].len};
		plan.shard_slot[i] = 0;
	}
	if (mode == 0) shard_convert_l1_off64("o64.3", &plan.shard_len[3], 0);
	else if (mode == 2) shard_convert_l1_off64("o64.1", &plan.shard_len[1], 1);

	sink.out = &out;
	memset(&g_st, 0, sizeof(g_st));
	g_st.mode = mode;
	g_st.sink = &sink;
	sift_scope_par_merge_stitch_hook = off64_stitch_hook;
	sift_scope_par_merge_finish(&job, &plan, &dummy_fs, "o64", NULL);
	sift_scope_par_merge_stitch_hook = NULL;
	SIFT_CHECK(mem_shard_live() == 0);

	off64_sink_to_virt(&sink, &vs);
	if (mode == 2)
	{
		MemShard	tmp = {.used = true, .buf = bak[1]};
		BufFile    *f1 = mock_bf_alloc(&tmp, false);
		SiftLz4Reader lr1;

		sift_lz4r_open(&lr1, f1, bak[1].len);
		rawbuf_reserve(&raw1, lr1.raw_len);
		sift_lz4r_read(&lr1, 0, lr1.raw_len, raw1.data);
		raw1.len = lr1.raw_len;
		sift_lz4r_close(&lr1);
		mock_bf_close(f1);
		memcpy(&ft1, raw1.data + raw1.len - sizeof(ft1), sizeof(ft1));
		vs.regs[vs.nregs++] = (VirtRegion) {g_st.l1_start + g_st.l1_base[1] + UINT64CONST(0x100000000), raw1.data + ft1.l1_off, ft1.l1_len};
	}
	obj = (SiftScopeSection) {.len = out.len, .read = virt_read, .arg = &vs};
	SIFT_CHECKF(sift_scope_meta_open_range(&m, &obj, 0), "OFF64 mode %d open failed", mode);
	SIFT_CHECKF(sift_scope_meta_open_range(&m_lazy, &obj, SIFT_SMETA_OPEN_LAZY_TOPK), "OFF64 mode %d lazy failed", mode);
	SIFT_CHECK(m_lazy.nodes_off == m.nodes_off && m_lazy.roots_off == m.roots_off);
	sift_scope_meta_close(&m_lazy);

	hi_off = m.nodes_off + (uint64) m.hdr.nl1_nodes * sizeof(SiftScopeL1Node);
	SIFT_CHECKF((m.hdr.flags & (SIFT_SMETA_OFF64 | SIFT_SMETA_L1_OFF64)) ==
				(mode == 1 ? SIFT_SMETA_OFF64 : (SIFT_SMETA_OFF64 | SIFT_SMETA_L1_OFF64)), "mode %d flags=0x%x", mode, m.hdr.flags);

	if (mode == 0)
		for (uint32 n = 0; n < m.hdr.nl1_nodes; n++)
		{
			SiftScopeL1Node nd = {0};
			uint32		hi = UINT32_MAX;

			sift_scope_node_at(&m, n, &nd);
			sift_scope_bytes_read(&m.l1, hi_off + (uint64) n * sizeof(uint32), sizeof(hi), &hi);
			if (n < g_st.l1_first[1])
				SIFT_CHECKF(hi == 0 && (nd.flags & SIFT_L1_REL_OFF) == 0, "2A backfill n=%u hi=%u", n, hi);
			else if (n == g_st.l1_first[1])
				SIFT_CHECKF(hi == 0 && nd.ref_off == UINT32_C(0xFFFFFFF0) && nd.all_cube_off < 4096 &&
							(nd.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) == (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL),
							"2A straddle n=%u hi=%u off=0x%x", n, hi, nd.ref_off);
			else
				SIFT_CHECKF(hi == (n < g_st.l1_first[3] ? 1U : 2U) &&
							(nd.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) == (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL),
							"2A >4G n=%u hi=%u", n, hi);
		}
	else if (mode == 2)
		for (uint32 n = g_st.l1_first[1]; n < g_st.l1_first[2]; n++)
		{
			uint32		hi = 0;

			sift_scope_bytes_read(&m.l1, hi_off + (uint64) n * sizeof(uint32), sizeof(hi), &hi);
			SIFT_CHECKF(hi == 2, "2C local_hi=1 + base>4G n=%u hi=%u", n, hi);
		}

	if (mode == 0 || mode == 1)
		for (uint32 k = 0; k < m.hdr.nkeys; k++)
		{
			SiftScopeL2Root rt = {0};
			uint32		want_mm = mode == 1 ? 0U : (k < g_st.key_first[1] ? 0U : (k < g_st.key_first[3] ? 1U : 2U));
			uint32		want_l2 = mode == 0 ? (k < g_st.key_first[2] ? 0U : (k < g_st.key_first[3] ? 1U : 2U)) :
				(k <= g_st.key_first[1] ? 0U : 1U);
			bool		want_rel = mode == 0 ? (want_l2 > 0) : (k >= g_st.key_first[1]);

			sift_scope_root_at(&m, k, &rt);
			SIFT_CHECKF((uint32) rt.reserved1[1] == want_mm && (uint32) (rt.reserved1[1] >> 32) == want_l2 &&
						((rt.flags & SIFT_L2_REL_OFF) != 0) == want_rel && (rt.flags & SIFT_L2_CELL_REL) != 0,
						"mode=%d k=%u r1=0x%llx flags=0x%x", mode, k, (unsigned long long) rt.reserved1[1], rt.flags);
			if (mode == 1 && k == g_st.key_first[1])
				SIFT_CHECKF(rt.all_cube_off == UINT32_C(0xFFFFFFF0), "2B straddle off=0x%x", rt.all_cube_off);
		}

	verify_decoded_parity(ser_meta, &m, base_mo, mode == 0 ? "OFF64 2A" : mode == 1 ? "OFF64 2B" : "OFF64 2C");
	sift_scope_meta_close(&m);
	off64_sink_free(&sink);
	rawbuf_free(&raw1);
}

static void
test_synthetic_off64_stitch(void)
{
	const int32 base_mo = sift_scope_month_of(INT64CONST(789004800000000));
	SiftScopePairMap *pm = o64_pairs();
	RawBuf		src_bufs[O_NSRC] = {0}, ser_buf = {0}, bak[O_SHARDS] = {0};
	SiftScopeSection src_secs[O_NSRC], ser_sec;
	SiftScopeMeta src_metas[O_NSRC] = {0}, ser_meta = {0};
	SiftScopeMergeSrc msrc[O_NSRC];
	SiftScopePartMapEntry parts[O_NSRC];
	SiftScopeWrite ser_wr = {.append = rawbuf_append, .arg = &ser_buf};
	SiftScopeBuildSpec ser_spec = make_spec(&ser_wr, SIFT_SMETA_DUAL_EXCL, 100000ULL);
	SiftScopeMergeJob ser_job;
	SiftScopeParMergePlan base_plan;
	SharedFileSet dummy_fs = {0};
	double		t0 = now_ms();

	for (uint32 s = 0; s < O_NSRC; s++)
	{
		build_synth_src(s, base_mo, o64_fill, NULL, pm, SIFT_SMETA_DUAL_EXCL, 100000ULL,
						200 + s, O_GRANS, &src_bufs[s], &src_secs[s], &src_metas[s]);
		parts[s] = (SiftScopePartMapEntry) {200 + s, s * O_GRANS, O_GRANS};
		msrc[s] = (SiftScopeMergeSrc) {.meta = &src_metas[s], .gidx_shift = s * O_GRANS};
	}

	ser_job = (SiftScopeMergeJob) {.spec = &ser_spec, .pm = pm, .parts = parts, .nparts = O_NSRC, .src = msrc, .nsrc = O_NSRC};
	sift_scope_merge(&ser_job, NULL);
	ser_sec = (SiftScopeSection) {.len = ser_buf.len, .read = rawbuf_read, .arg = &ser_buf};
	SIFT_CHECK(sift_scope_meta_open_range(&ser_meta, &ser_sec, 0));

	SIFT_CHECK(sift_scope_par_merge_plan(&ser_job, 4, &base_plan));
	base_plan.nitems = O_SHARDS;
	for (uint32 i = 0; i < O_SHARDS; i++)
	{
		base_plan.items[i] = (SiftScopeParMergeItem) {i * 4, (i + 1) * 4, 10};
		base_plan.order[i] = i;
	}
	pg_atomic_init_u32(&base_plan.next_order, 0);

	mem_shard_reset();
	sift_scope_par_merge_worker(&ser_job, &base_plan, &dummy_fs, "o64", NULL);
	for (uint32 i = 0; i < O_SHARDS; i++)
	{
		char		name[MAXPGPATH];
		MemShard   *ent;

		snprintf(name, sizeof(name), "o64.%u", i);
		ent = mem_shard_find(name);
		SIFT_CHECK(ent != NULL && ent->buf.len == base_plan.shard_len[i].disk_len);
		rawbuf_append(&bak[i], ent->buf.data, ent->buf.len);
	}
	for (int mode = 0; mode < 3; mode++)
		run_off64_case(mode, &base_plan, bak, pm, parts, msrc, &ser_meta, base_mo);

	printf("  [OFF64 stitch] runs=2A+2B+2C nkeys=%u nl1=%u elapsed=%.1fms\n",
		   ser_meta.hdr.nkeys, ser_meta.hdr.nl1_nodes, now_ms() - t0);
	for (uint32 i = 0; i < O_SHARDS; i++) rawbuf_free(&bak[i]);
	sift_scope_meta_close(&ser_meta); rawbuf_free(&ser_buf);
	for (uint32 s = 0; s < O_NSRC; s++) { sift_scope_meta_close(&src_metas[s]); rawbuf_free(&src_bufs[s]); }
	sift_spm_free(pm);
}

int
main(void)
{
	double		t0 = now_ms();

	test_520_key_parity();
	test_synthetic_off64_stitch();
	mem_shard_reset();
	printf("  [total] elapsed=%.1fms\n", now_ms() - t0);
	return sift_check_summary();
}

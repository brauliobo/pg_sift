/*
 * core/f2/manifest/projdir.c - the projection directory of the manifest of format major 2: a chain of SIFT_PT_PROJDIR pages of refs in ascending proj_id, and for each projection its own
 * directory of parts (core/f2/proj.h). Every piece is written afresh by the commit that changes it and the pages it replaces are released with that commit, as the scope directory is.
 */
#include "core/host.h"

#include "col/f2/meta.h"
#include "core/f2/chain_io.h"
#include "core/f2/manifest/int.h"
#include "core/f2/proj.h"
#include "core/f2/walk.h"
#include "core/hash.h"
#include "core/page_io.h"

#define PDIRP(p)	((SiftProjDirPageData *) SiftPageGetData(p))
#define PNODE(p)	((SiftPartDirPageData *) SiftPageGetData(p))

static void
check_chain_header(Relation rel, BlockNumber blk, const SiftProjDirPageData *d, uint64 gen, uint16 flags, size_t cap, uint32 room)
{
	if (d->proj_dir_gen != gen || d->flags != flags || d->nentries == 0 || d->nentries > cap || d->nentries > room)
		SIFT_CORRUPT(rel, "Block %u: the projection directory page holds %u entries (flags %u, generation %llu), %u are left to read.", blk, d->nentries, d->flags,
					 (unsigned long long) d->proj_dir_gen, room);
}

/* A count the manifest stores is damage when its entries could not be one allocation (the chain that holds them could not either) */
static void
check_count(Relation rel, uint32 n, size_t esize, const char *what)
{
	if (!AllocSizeIsValid((Size) Max(n, 1) * esize))
		SIFT_CORRUPT(rel, "The manifest names %u %s, more than one allocation holds.", n, what);
}

/* The entries of a chain of nentries in all (refs when proj_id is 0, else the links of that projection), appended to blocks */
typedef struct ProjChainArg
{
	char	   *out;
	uint32		n;
	uint32		nentries;
	uint64		gen;
	uint16		flags;
	size_t		esize;
	size_t		cap;
	BlkVec	   *blocks;
} ProjChainArg;

static BlockNumber
proj_chain_page(Relation rel, BlockNumber blk, Page p, void *arg)
{
	ProjChainArg *a = arg;
	SiftProjDirPageData *d = PDIRP(p);

	check_chain_header(rel, blk, d, a->gen, a->flags, a->cap, a->nentries - a->n);
	memcpy(a->out + a->n * a->esize, d->entries, d->nentries * a->esize);
	a->n += d->nentries;
	if (a->blocks != NULL)
		sift_mf_blk_add(a->blocks, blk);
	return d->next_blk;
}

static char *
read_chain(Relation rel, BlockNumber head, uint32 nentries, uint64 gen, uint32 proj_id, size_t esize, size_t cap, BlkVec *blocks, int *pages)
{
	ProjChainArg a = {.nentries = nentries,.gen = gen,.flags = proj_id == 0 ? 0 : SIFT_PROJDIR_FLAG_LINKS,.esize = esize,.cap = cap,.blocks = blocks};

	check_count(rel, nentries, esize, "projection directory entries");
	a.out = palloc(Max(nentries, 1) * esize);
	sift_f2_chain_read(rel, head, &(SiftChainReadSpec) {
		.what = "the projection directory chain",.type = SIFT_PT_PROJDIR,.magic = SIFT_PROJDIR_MAGIC,
		.gen = gen,.part_id = proj_id,.pages = pages,.on_page = proj_chain_page,.arg = &a
	});
	if (a.n != nentries)
		SIFT_CORRUPT(rel, "The projection directory chain holds %u entries, the anchor says %u.", a.n, nentries);
	return a.out;
}

static SiftManifestProjRef *
read_ref_chain(Relation rel, const SiftColMetaPageData *meta, int *nprojs, BlkVec *blocks, int *pages)
{
	SiftManifestProjRef *out;

	*nprojs = 0;
	if (meta->proj_dir_blk == InvalidBlockNumber)
	{
		if (meta->nprojs != 0)
			SIFT_CORRUPT(rel, "The metapage counts %u projections and names no projection directory.", meta->nprojs);
		if (meta->common.ro_compat_flags & SIFT_ROCOMPAT_PROJECTIONS)
			SIFT_CORRUPT(rel, "The metapage says the relation has projections and names no projection directory.");
		return NULL;
	}
	if (meta->nprojs == 0 || meta->nprojs > SIFT_PROJ_ID_MAX || !(meta->common.ro_compat_flags & SIFT_ROCOMPAT_PROJECTIONS))
		SIFT_CORRUPT(rel, "The metapage counts %u projections (feature bit %s).", meta->nprojs, (meta->common.ro_compat_flags & SIFT_ROCOMPAT_PROJECTIONS) ? "set" : "clear");
	out = (SiftManifestProjRef *) read_chain(rel, meta->proj_dir_blk, meta->nprojs, meta->proj_dir_gen, 0, sizeof(SiftManifestProjRef), SIFT_PROJDIR_REF_CAP, blocks, pages);
	for (int i = 0; i < (int) meta->nprojs; i++)
	{
		const SiftManifestProjRef *r = &out[i];

		if (r->proj_id == 0 || r->proj_id > SIFT_PROJ_ID_MAX || (i > 0 && out[i - 1].proj_id >= r->proj_id) || (r->kind != SIFT_PROJ_SORT && r->kind != SIFT_PROJ_AGG) ||
			r->state > SIFT_PROJ_STALE || memchr(r->name, '\0', SIFT_PROJ_NAME_LEN) == NULL || r->name[0] == '\0' || r->partdir_root_blk == InvalidBlockNumber ||
			r->npartitions != 1 || (r->link_blk == InvalidBlockNumber) != (r->nlinks == 0) || r->nlinks != r->nparts)
			SIFT_CORRUPT(rel, "The projection directory entry %d (id %u) is damaged.", i, r->proj_id);
	}
	*nprojs = (int) meta->nprojs;
	return out;
}

SiftManifestProjRef *
sift_manifest_read_projs(Relation rel, const SiftColMetaPageData *meta, int *nprojs)
{
	return read_ref_chain(rel, meta, nprojs, NULL, NULL);
}

const SiftManifestProjRef *
sift_proj_find(const SiftManifestProjRef *refs, int nrefs, const char *name)
{
	for (int i = 0; i < nrefs; i++)
		if (strncmp(refs[i].name, name, SIFT_PROJ_NAME_LEN) == 0)
			return &refs[i];
	return NULL;
}

void
sift_mf_decode_parts(Relation rel, Page page, SiftPartDesc *out)
{
	const SiftPartListPageData *l = PLIST(page);
	Size		stride = sift_partlist_stride(l);

	if (SiftPageGetUsed(page) < offsetof(SiftPartListPageData, parts) + l->nparts * stride)
		SIFT_CORRUPT(rel, "The part list of partition %llu is too short for its descriptors.", (unsigned long long) l->part_id);
	if (stride == sizeof(SiftPartDesc))
		memcpy(out, l->parts, l->nparts * stride);
	else
		for (int i = 0; i < l->nparts; i++)
		{
			out[i] = (SiftPartDesc) {0};
			memcpy(&out[i], (const char *) l->parts + i * stride, stride);
		}
}

/* The leaf of a projection's own directory, and the part list it names: the blocks they occupy go to blocks */
static int part_cmp(const void *a, const void *b);

typedef struct ProjPartArg
{
	const SiftManifestProjRef *ref;
	SiftPartDesc *out;
	uint32		n;
	BlkVec	   *blocks;
} ProjPartArg;

static BlockNumber
proj_part_page(Relation rel, BlockNumber blk, Page p, void *arg)
{
	ProjPartArg *a = arg;
	SiftPartListPageData *l = PLIST(p);

	if (l->part_id != 1 || (l->flags & ~SIFT_PARTLIST_FLAG_GRANULES) != 0 || l->manifest_gen != a->ref->manifest_gen || l->nparts == 0 || l->nparts > a->ref->nparts - a->n)
		SIFT_CORRUPT(rel, "Block %u: the part list of projection \"%s\" holds %u parts, the directory says %u in all.", blk, a->ref->name, l->nparts, a->ref->nparts);
	sift_mf_decode_parts(rel, p, a->out + a->n);
	a->n += l->nparts;
	if (a->blocks != NULL)
		sift_mf_blk_add(a->blocks, blk);
	return l->next_blk;
}

static SiftPartDesc *
read_part_list(Relation rel, const SiftManifestProjRef *ref, BlkVec *blocks, int *pages)
{
	Page		leaf = sift_mf_read_page(rel, ref->partdir_root_blk, SIFT_PT_PARTDIR, SIFT_PARTDIR_MAGIC, ref->manifest_gen, 0, pages);
	const SiftPartitionEntry *e = (const SiftPartitionEntry *) (SiftPageGetData(leaf) + sizeof(SiftPartDirPageData));
	ProjPartArg a = {.ref = ref,.blocks = blocks};

	check_count(rel, ref->nparts, sizeof(SiftPartDesc), "parts of a projection");
	a.out = palloc(Max(ref->nparts, 1) * sizeof(SiftPartDesc));
	if (ref->partdir_level != 0 || PNODE(leaf)->level != 0 || PNODE(leaf)->nentries != 1 || e->part_id != 1 || e->nparts != ref->nparts || e->manifest_gen != ref->manifest_gen)
		SIFT_CORRUPT(rel, "Block %u: the directory of projection \"%s\" is damaged.", ref->partdir_root_blk, ref->name);
	if (blocks != NULL)
		sift_mf_blk_add(blocks, ref->partdir_root_blk);
	sift_f2_chain_read(rel, e->manifest_blk, &(SiftChainReadSpec) {
		.what = "the part list of a projection",.type = SIFT_PT_PARTLIST,.magic = SIFT_PARTLIST_MAGIC,
		.gen = ref->manifest_gen,.part_id = 1,.pages = pages,.on_page = proj_part_page,.arg = &a
	});
	pfree(leaf);
	if (a.n != ref->nparts)
		SIFT_CORRUPT(rel, "The part list of projection \"%s\" holds %u parts, the directory says %u.", ref->name, a.n, ref->nparts);
	for (uint32 i = 1; i < a.n; i++)
		if (a.out[i - 1].part_gen >= a.out[i].part_gen)
			SIFT_CORRUPT(rel, "The part list of projection \"%s\" is not in ascending generation at part %llu.", ref->name, (unsigned long long) a.out[i].part_gen);
	return a.out;
}

static SiftProjLink *
read_proj_links(Relation rel, const SiftManifestProjRef *ref, BlkVec *blocks, int *pages)
{
	SiftProjLink *links;

	if (ref->nlinks == 0)
		return NULL;
	links = (SiftProjLink *) read_chain(rel, ref->link_blk, ref->nlinks, ref->link_gen, ref->proj_id, sizeof(SiftProjLink), SIFT_PROJDIR_LINK_CAP, blocks, pages);
	for (int i = 1; i < ref->nlinks; i++)
		if (links[i - 1].src_gen > links[i].src_gen ||
			(links[i - 1].src_gen == links[i].src_gen && links[i - 1].proj_gen >= links[i].proj_gen))
			SIFT_CORRUPT(rel, "The links of projection \"%s\" are not in ascending base generation at part %llu.", ref->name, (unsigned long long) links[i].src_gen);
	return links;
}

static void
check_link_parts(Relation rel, const SiftManifestProjRef *ref, const SiftProjParts *r)
{
	for (int i = 0; i < r->nlinks; i++)
	{
		SiftPartDesc key = {.part_gen = r->links[i].proj_gen};

		if (bsearch(&key, r->parts, r->nparts, sizeof(SiftPartDesc), part_cmp) == NULL)
			SIFT_CORRUPT(rel, "A link of projection \"%s\" names the part %llu it does not have.", ref->name, (unsigned long long) r->links[i].proj_gen);
	}
}

static SiftProjParts
read_proj_parts(Relation rel, const SiftManifestProjRef *ref, BlkVec *blocks, int *pages)
{
	SiftProjParts r = {.nparts = (int) ref->nparts,.nlinks = (int) ref->nlinks};

	r.parts = read_part_list(rel, ref, blocks, pages);
	r.links = read_proj_links(rel, ref, blocks, pages);
	check_link_parts(rel, ref, &r);
	return r;
}

SiftProjParts
sift_manifest_read_proj_parts(Relation rel, const SiftManifestProjRef *ref)
{
	return read_proj_parts(rel, ref, NULL, NULL);
}

BlockNumber *
sift_proj_dir_blocks(Relation rel, const SiftColMetaPageData *meta, int *n)
{
	BlkVec		blocks = {0};
	int			nrefs;
	SiftManifestProjRef *refs = read_ref_chain(rel, meta, &nrefs, &blocks, NULL);

	for (int i = 0; i < nrefs; i++)
		(void) read_proj_parts(rel, &refs[i], &blocks, NULL);
	*n = blocks.n;
	return blocks.v;
}

BlockNumber *
sift_proj_ref_dir_blocks(Relation rel, const SiftColMetaPageData *meta, int *n)
{
	BlkVec		blocks = {0};
	int			nrefs;

	(void) read_ref_chain(rel, meta, &nrefs, &blocks, NULL);
	*n = blocks.n;
	return blocks.v;
}

BlockNumber *
sift_proj_one_dir_blocks(Relation rel, const SiftManifestProjRef *ref, int *n)
{
	BlkVec		blocks = {0};

	(void) read_proj_parts(rel, ref, &blocks, NULL);
	*n = blocks.n;
	return blocks.v;
}

typedef struct ProjDirArg
{
	uint64		gen;
	uint64		version;
	uint32		proj_id;
	const char *entries;
	size_t		esize;
} ProjDirArg;

static void
projdir_fill(char *img, int from, int cnt, BlockNumber next, void *arg)
{
	const ProjDirArg *a = arg;
	SiftProjDirPageData *d;

	sift_page_init_part(img, SIFT_PT_PROJDIR, a->gen, a->proj_id);
	d = PDIRP(img);
	d->magic = SIFT_PROJDIR_MAGIC;
	d->nentries = cnt;
	d->flags = a->proj_id == 0 ? 0 : SIFT_PROJDIR_FLAG_LINKS;
	d->next_blk = next;
	d->manifest_version = a->version;
	d->proj_dir_gen = a->gen;
	memcpy(d->entries, a->entries + (size_t) from * a->esize, cnt * a->esize);
	SiftPageSetUsed(img, offsetof(SiftProjDirPageData, entries) + cnt * a->esize);
	sift_page_seal(img);
}

static BlockNumber
write_chain(Relation rel, uint64 gen, uint64 version, uint32 proj_id, const char *entries, size_t esize, size_t cap, int n, BlkVec *created)
{
	ProjDirArg	a = {gen, version, proj_id, entries, esize};

	return sift_f2_chain_write(rel, &(SiftChainSpec) {n, (int) cap, sift_mf_chain_blk, created, projdir_fill, &a});
}

static uint64
sum_rows(const SiftPartDesc *parts, int n, bool bytes)
{
	uint64		s = 0;

	for (int i = 0; i < n; i++)
		s += bytes ? parts[i].nbytes : parts[i].nrows - parts[i].ndead;
	return s;
}

static uint32
base_gen_bit(uint64 gen)
{
	return UINT32_C(1) << (sift_fmix64(gen) % 32);
}

static uint32
base_gen_hi_bit(uint64 gen)
{
	return UINT32_C(1) << (sift_fmix64(gen ^ UINT64CONST(0x9E3779B97F4A7C15)) % SIFT_PROJREF_BLOOM_HI_BITS);
}

static bool
ref_bloom_may_match(const SiftManifestProjRef *ref, const uint64 *drop_gens, int ndrop)
{
	const bool	has_hi = (ref->flags & SIFT_PROJREF_FLAG_BLOOM_HI) != 0;
	const uint32 hi_bloom = ref->flags >> SIFT_PROJREF_BLOOM_HI_SHIFT;

	if (ref->nlinks == 0 || ndrop <= 0)
		return false;
	if (ref->base_gen_bloom == 0)
		return true;
	for (int i = 0; i < ndrop; i++)
	{
		if ((ref->base_gen_bloom & base_gen_bit(drop_gens[i])) != 0 &&
			(!has_hi || (hi_bloom & base_gen_hi_bit(drop_gens[i])) != 0))
			return true;
	}
	return false;
}

static void
write_parts(Relation rel, SiftManifestProjRef *ref, uint64 gen, uint64 version, const SiftProjParts *p, BlkVec *created)
{
	PGAlignedBlock img;
	SiftPartitionEntry *e;

	sift_page_init_part(img.data, SIFT_PT_PARTDIR, gen, 0);
	PNODE(img.data)->magic = SIFT_PARTDIR_MAGIC;
	PNODE(img.data)->level = 0;
	PNODE(img.data)->nentries = 1;
	PNODE(img.data)->manifest_version = version;
	e = (SiftPartitionEntry *) (SiftPageGetData(img.data) + sizeof(SiftPartDirPageData));
	memset(e, 0, sizeof(SiftPartitionEntry));
	e->part_id = 1;
	e->manifest_blk = sift_mf_write_partlist(rel, 1, gen, p->parts, p->nparts, created, NULL);
	e->nparts = p->nparts;
	e->manifest_gen = gen;
	e->l0_slab_blk = e->pend_del_blk = InvalidBlockNumber;
	e->total_rows = sum_rows(p->parts, p->nparts, false);
	e->total_bytes = sum_rows(p->parts, p->nparts, true);
	SiftPageSetUsed(img.data, sizeof(SiftPartDirPageData) + sizeof(SiftPartitionEntry));
	sift_page_seal(img.data);
	ref->partdir_root_blk = sift_mf_new_page_blk(rel, created);
	sift_mf_write_image(rel, ref->partdir_root_blk, img.data);
	ref->partdir_level = 0;
	ref->npartitions = 1;
	ref->nparts = p->nparts;
	ref->manifest_gen = gen;
	ref->synced_version = version;
	ref->total_rows = e->total_rows;
	ref->total_bytes = e->total_bytes;
}

static void
write_links(Relation rel, SiftManifestProjRef *ref, uint64 gen, uint64 version, const SiftProjParts *p, BlkVec *created)
{
	uint32		hi_bloom = 0;

	ref->link_gen = gen;
	ref->base_gen_bloom = 0;
	for (int i = 0; i < p->nlinks; i++)
	{
		ref->base_gen_bloom |= base_gen_bit(p->links[i].src_gen);
		hi_bloom |= base_gen_hi_bit(p->links[i].src_gen);
	}
	ref->flags = (ref->flags & SIFT_PROJREF_SPEC_FLAGS) |
		(p->nlinks > 0 ? SIFT_PROJREF_FLAG_BLOOM_HI | (hi_bloom << SIFT_PROJREF_BLOOM_HI_SHIFT) : 0);
	ref->nlinks = p->nlinks;
	ref->link_blk = write_chain(rel, gen, version, ref->proj_id, (const char *) p->links, sizeof(SiftProjLink), SIFT_PROJDIR_LINK_CAP, p->nlinks, created);
}

static int
ref_cmp(const void *a, const void *b)
{
	uint16		x = ((const SiftManifestProjRef *) a)->proj_id,
				y = ((const SiftManifestProjRef *) b)->proj_id;

	return x < y ? -1 : x > y;
}

static int
part_cmp(const void *a, const void *b)
{
	uint64		x = ((const SiftPartDesc *) a)->part_gen,
				y = ((const SiftPartDesc *) b)->part_gen;

	return x < y ? -1 : x > y;
}

static int
link_cmp(const void *a, const void *b)
{
	const SiftProjLink *x = (const SiftProjLink *) a,
			   *y = (const SiftProjLink *) b;

	if (x->src_gen != y->src_gen)
		return x->src_gen < y->src_gen ? -1 : 1;
	return x->proj_gen < y->proj_gen ? -1 : x->proj_gen > y->proj_gen;
}

static int
gen_cmp(const void *a, const void *b)
{
	uint64		x = *(const uint64 *) a,
				y = *(const uint64 *) b;

	return x < y ? -1 : x > y;
}

/* A sorted copy of gens: the membership tests of one call are binary searches */
static uint64 *
sorted_gens(const uint64 *v, int n)
{
	/* check-memory: allow the generations of one projection delta, which a commit bounds */
	uint64	   *s = palloc(Max(n, 1) * sizeof(uint64));

	if (n > 0)
		memcpy(s, v, n * sizeof(uint64));
	qsort(s, n, sizeof(uint64), gen_cmp);
	return s;
}

static bool
sorted_has(const uint64 *v, int n, uint64 g)
{
	return bsearch(&g, v, n, sizeof(uint64), gen_cmp) != NULL;
}

/* The first link in cur with src_gen (cur->links is ascending by (src_gen, proj_gen)) */
static const SiftProjLink *
find_link(const SiftProjParts *cur, uint64 src_gen)
{
	int			lo = 0,
				hi = cur->nlinks - 1,
				first = -1;

	while (lo <= hi)
	{
		int			mid = lo + (hi - lo) / 2;

		if (cur->links[mid].src_gen == src_gen)
		{
			first = mid;
			hi = mid - 1;
		}
		else if (cur->links[mid].src_gen < src_gen)
			lo = mid + 1;
		else
			hi = mid - 1;
	}
	return first >= 0 ? &cur->links[first] : NULL;
}

static bool
sift_proj_delta_applies(const SiftProjParts *cur, const SiftProjDelta *d)
{
	uint64	   *drops = sorted_gens(d->drop_proj_gens, d->ndrop_parts);
	bool		ok = true;

	if (d->move_from != NULL)
	{
		const SiftPartDesc *part = bsearch(d->move_from, cur->parts, cur->nparts, sizeof(SiftPartDesc), part_cmp);

		ok = part != NULL && part->header_blk == d->move_from->header_blk;
	}

	for (int i = 0; i < d->ndrop_parts && ok; i++)
	{
		SiftPartDesc key = {.part_gen = drops[i]};

		ok = bsearch(&key, cur->parts, cur->nparts, sizeof(SiftPartDesc), part_cmp) != NULL;
	}
	for (int i = 0; i < d->nadd_links && ok; i++)
	{
		const SiftProjLink *l = find_link(cur, d->add_links[i].src_gen);
		bool		found = false;

		for (; l != NULL && l < cur->links + cur->nlinks && l->src_gen == d->add_links[i].src_gen && !found; l++)
			found = sorted_has(drops, d->ndrop_parts, l->proj_gen);
		ok = found;
	}
	pfree(drops);
	return ok;
}

/* The parts of cur that are not in drops (both ascending) in out, and how many drops met a part */
static int
keep_parts(const SiftProjParts *cur, const uint64 *drops, int ndrops, SiftPartDesc *out, int *nout)
{
	int			di = 0,
				dropped = 0;

	*nout = 0;
	for (int i = 0; i < cur->nparts; i++)
	{
		while (di < ndrops && drops[di] < cur->parts[i].part_gen)
			di++;
		if (di < ndrops && drops[di] == cur->parts[i].part_gen)
		{
			dropped++;
			di++;
		}
		else
			out[(*nout)++] = cur->parts[i];
	}
	return dropped;
}

static void
keep_links(const SiftProjParts *cur, const uint64 *drops, int ndrops, SiftProjLink *out, int *nout)
{
	*nout = 0;
	for (int i = 0; i < cur->nlinks; i++)
		if (!sorted_has(drops, ndrops, cur->links[i].proj_gen))
			out[(*nout)++] = cur->links[i];
}

static void
sift_proj_apply_delta(const SiftProjParts *cur, const SiftProjDelta *d, SiftProjParts *out)
{
	SiftPartDesc *kept = palloc((cur->nparts + 1) * sizeof(SiftPartDesc)),
			   *adds = palloc((d->nadd_parts + 1) * sizeof(SiftPartDesc)),
			   *parts = palloc((cur->nparts + d->nadd_parts + 1) * sizeof(SiftPartDesc));
	SiftProjLink *kept_links = palloc((cur->nlinks + 1) * sizeof(SiftProjLink)),
			   *add_links = palloc((d->nadd_links + 1) * sizeof(SiftProjLink)),
			   *links = palloc((cur->nlinks + d->nadd_links + 1) * sizeof(SiftProjLink));
	uint64	   *drops = sorted_gens(d->drop_proj_gens, d->ndrop_parts);
	int			np = 0,
				nl = 0,
				nk,
				nkl,
				dropped_parts;
	bool	   *used;

	dropped_parts = keep_parts(cur, drops, d->ndrop_parts, kept, &nk);
	if (dropped_parts != d->ndrop_parts)
		ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("projection %u does not have %d of the parts to drop", d->proj_id, d->ndrop_parts - dropped_parts)));
	if (d->nadd_parts > 0)
		memcpy(adds, d->add_parts, d->nadd_parts * sizeof(SiftPartDesc));
	qsort(adds, d->nadd_parts, sizeof(SiftPartDesc), part_cmp);
	for (int k = 0, a = 0; k < nk || a < d->nadd_parts;)
	{
		bool		from_kept = a == d->nadd_parts || (k < nk && kept[k].part_gen < adds[a].part_gen);

		parts[np++] = from_kept ? kept[k++] : adds[a++];
		if (np > 1 && parts[np - 2].part_gen == parts[np - 1].part_gen)
			ereport(ERROR, (errcode(ERRCODE_UNIQUE_VIOLATION), errmsg("projection %u has the part %llu twice", d->proj_id, (unsigned long long) parts[np - 1].part_gen)));
	}
	if (d->nadd_links > 0)
		memcpy(add_links, d->add_links, d->nadd_links * sizeof(SiftProjLink));
	qsort(add_links, d->nadd_links, sizeof(SiftProjLink), link_cmp);
	keep_links(cur, drops, d->move_from != NULL ? 0 : d->ndrop_parts, kept_links, &nkl);
	for (int k = 0, a = 0; k < nkl || a < d->nadd_links;)
	{
		bool		from_kept = a == d->nadd_links || (k < nkl && link_cmp(&kept_links[k], &add_links[a]) < 0);

		links[nl++] = from_kept ? kept_links[k++] : add_links[a++];
		if (nl > 1 && link_cmp(&links[nl - 2], &links[nl - 1]) == 0)
			ereport(ERROR, (errcode(ERRCODE_UNIQUE_VIOLATION), errmsg("projection %u has two links of base part %llu and part %llu", d->proj_id, (unsigned long long) links[nl - 1].src_gen,
																	 (unsigned long long) links[nl - 1].proj_gen)));
	}
	used = palloc0((np + 1) * sizeof(bool));
	for (int i = 0; i < nl; i++)
	{
		SiftPartDesc key = {.part_gen = links[i].proj_gen};
		SiftPartDesc *at = bsearch(&key, parts, np, sizeof(SiftPartDesc), part_cmp);

		if (at == NULL || used[at - parts])
			ereport(ERROR, (errcode(ERRCODE_DATA_EXCEPTION), errmsg("projection %u: the link of base part %llu names part %llu, which it does not have once", d->proj_id,
																   (unsigned long long) links[i].src_gen, (unsigned long long) links[i].proj_gen)));
		used[at - parts] = true;
	}
	if (nl != np)
		ereport(ERROR, (errcode(ERRCODE_DATA_EXCEPTION), errmsg("projection %u would have %d parts and %d links", d->proj_id, np, nl)));
	pfree(used);
	pfree(kept);
	pfree(adds);
	pfree(kept_links);
	pfree(add_links);
	pfree(drops);
	*out = (SiftProjParts) {.parts = parts,.nparts = np,.links = links,.nlinks = nl};
}

static const SiftProjDelta *
find_delta(const SiftManifestProjUpdate *u, uint16 id)
{
	for (int i = 0; i < u->ndeltas; i++)
		if (u->deltas[i].proj_id == id)
			return &u->deltas[i];
	return NULL;
}

static bool
has_ref(const SiftManifestProjRef *refs, int n, uint16 id)
{
	for (int i = 0; i < n; i++)
		if (refs[i].proj_id == id)
			return true;
	return false;
}

static bool
dropped(const SiftManifestProjUpdate *u, uint16 id)
{
	for (int i = 0; i < u->ndrop; i++)
		if (u->drop_ids[i] == id)
			return true;
	return false;
}

static void
release_add(Change *ch, const SiftExtent *ext, int n)
{
	if (ch->nproj_release + n > ch->proj_release_cap)
	{
		ch->proj_release_cap = Max(Max(16, ch->proj_release_cap * 2), ch->nproj_release + n);
		/* check-memory: allow the extents of the projection parts one commit releases, which the parts it drops bound */
		ch->proj_release = ch->proj_release == NULL ? palloc(ch->proj_release_cap * sizeof(SiftExtent)) : repalloc(ch->proj_release, ch->proj_release_cap * sizeof(SiftExtent));
	}
	memcpy(ch->proj_release + ch->nproj_release, ext, n * sizeof(SiftExtent));
	ch->nproj_release += n;
}

static void
release_parts(Relation rel, Change *ch, const SiftProjParts *cur, const uint64 *gens, int ngens, bool all)
{
	uint64	   *sorted = all ? NULL : sorted_gens(gens, ngens);

	for (int i = 0; i < cur->nparts; i++)
	{
		int			n;
		SiftExtent *ext;

		if (!all && !sorted_has(sorted, ngens, cur->parts[i].part_gen))
			continue;
		ext = sift_proj_part_extents(rel, &cur->parts[i], &n);
		release_add(ch, ext, n);
		pfree(ext);
	}
	if (sorted != NULL)
		pfree(sorted);
}

static SiftManifestProjRef
write_applied(Relation rel, SiftManifestProjRef ref, const SiftProjParts *cur, const SiftProjDelta *d, uint64 gen, uint64 version, BlkVec *created)
{
	SiftProjParts next;

	sift_proj_apply_delta(cur, d, &next);
	if (d->set_state)
		ref.state = d->state;
	write_parts(rel, &ref, gen, version, &next, created);
	if (d->move_from == NULL)
		write_links(rel, &ref, gen, version, &next, created);
	pfree(next.parts);
	pfree(next.links);
	return ref;
}

static void
append_gens(const uint64 **dst, int *ndst, const uint64 *src, int nsrc)
{
	uint64	   *v = palloc(Max(*ndst + nsrc, 1) * sizeof(uint64));

	if (*ndst > 0)
		memcpy(v, *dst, *ndst * sizeof(uint64));
	if (nsrc > 0)
		memcpy(v + *ndst, src, nsrc * sizeof(uint64));
	*dst = v;
	*ndst += nsrc;
}

/*
 * The directory the metapage names with the update applied to the lists it holds: a projection with a delta gets its directory of parts and links written afresh, one without keeps its own,
 * a dropped one leaves; the refs are written as a new chain. The pages of the chain it replaces and of every directory of a projection it rewrites or drops are released with the commit.
 */
void
sift_mf_build_commit_projs(Relation rel, Tree *t, Change *ch, const SiftManifestProjUpdate *u, const uint64 *drop_gens, int ndrop, BlkVec *created)
{
	const SiftManifestProjUpdate empty = {0};
	const int old_start = ch->old.n;
	int			n,
				nall = 0,
				changed = 0,
				matched = 0;
	uint64		gen = 0,
				version = t->meta.manifest_version + 1;
	SiftProjParts none = {0};
	SiftManifestProjRef *cur,
					   *all;

	if (u == NULL && (ndrop == 0 || t->meta.nprojs == 0))
		return;
	if (u == NULL)
		u = &empty;
	cur = read_ref_chain(rel, &t->meta, &n, &ch->old, &t->pages);
	all = palloc((n + u->ndeltas + 1) * sizeof(SiftManifestProjRef));

	for (int i = 0; i < n; i++)
	{
		const SiftProjDelta *d = find_delta(u, cur[i].proj_id);
		const bool drop = dropped(u, cur[i].proj_id);
		const bool derive = ndrop > 0 && ref_bloom_may_match(&cur[i], drop_gens, ndrop);
		const int old_parts = ch->old.n;
		SiftProjParts parts = {.nparts = cur[i].nparts,.nlinks = cur[i].nlinks};
		SiftProjDelta merged;

		if (drop && d != NULL)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift index \"%s\": projection %d is dropped and changed in one commit", RelationGetRelationName(rel), cur[i].proj_id)));
		if (d != NULL && d->create)
			ereport(ERROR, (errcode(ERRCODE_DUPLICATE_OBJECT), errmsg("sift index \"%s\": projection %d exists already", RelationGetRelationName(rel), d->proj_id)));
		matched += d != NULL;
		if (d == NULL && !drop && !derive)
		{
			all[nall++] = cur[i];
			continue;
		}
		bool		moving = d != NULL && d->move_from != NULL;

		Assert(!moving || ndrop == 0);
		parts.links = read_proj_links(rel, &cur[i], moving ? NULL : &ch->old, &t->pages);

		if (d != NULL && d->move_if_present)
		{
			parts.parts = read_part_list(rel, &cur[i], &ch->old, &t->pages);
			check_link_parts(rel, &cur[i], &parts);
			*d->move_applied = sift_proj_delta_applies(&parts, d);
			if (!*d->move_applied)
				d = NULL;
		}
		if (derive && !drop)
		{
			SiftProjDelta derived;

			sift_proj_delta_for_dropped_parts(&parts, drop_gens, ndrop, &derived);
			if (derived.ndrop_parts > 0)
			{
				merged = d != NULL ? *d : (SiftProjDelta) {.proj_id = cur[i].proj_id};
				append_gens(&merged.drop_proj_gens, &merged.ndrop_parts, derived.drop_proj_gens, derived.ndrop_parts);
				append_gens(&merged.drop_src_gens, &merged.ndrop_links, derived.drop_src_gens, derived.ndrop_links);
				d = &merged;
			}
			pfree((void *) derived.drop_proj_gens);
			pfree((void *) derived.drop_src_gens);
		}
		if (d == NULL && !drop)
		{
			ch->old.n = old_parts;
			all[nall++] = cur[i];
		}
		else if (d != NULL && d->set_state && d->nadd_parts == 0 && d->ndrop_parts == 0 && d->nadd_links == 0 && d->ndrop_links == 0)
		{
			ch->old.n = old_parts;
			cur[i].state = d->state;
			all[nall++] = cur[i];
			changed++;
		}
		else
		{
			if (parts.parts == NULL)
			{
				parts.parts = read_part_list(rel, &cur[i], &ch->old, &t->pages);
				check_link_parts(rel, &cur[i], &parts);
			}
			if (d != NULL && d->move_from != NULL)
				release_add(ch, d->move_release, d->nmove_release);
			else
				release_parts(rel, ch, &parts, d != NULL ? d->drop_proj_gens : NULL, d != NULL ? d->ndrop_parts : 0, drop);
			if (gen == 0)
				gen = sift_manifest_new_gen(rel, 1);
			if (!drop)
				all[nall++] = write_applied(rel, cur[i], &parts, d, gen, version, created);
			changed++;
		}
		if (parts.parts != NULL)
			pfree(parts.parts);
		if (parts.links != NULL)
			pfree(parts.links);
	}
	for (int j = 0; j < u->ndeltas; j++)
	{
		SiftManifestProjRef ref;

		if (!u->deltas[j].create)
			continue;
		if (u->deltas[j].proj_id == 0 || u->deltas[j].proj_id > SIFT_PROJ_ID_MAX)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift index \"%s\": projection id %d is out of range", RelationGetRelationName(rel), u->deltas[j].proj_id)));
		ref = u->deltas[j].ref;
		ref.proj_id = u->deltas[j].proj_id;
		if (gen == 0)
			gen = sift_manifest_new_gen(rel, 1);
		all[nall++] = write_applied(rel, ref, &none, &u->deltas[j], gen, version, created);
		changed++;
		matched++;
	}
	for (int j = 0; j < u->ndeltas; j++)
		if (u->deltas[j].move_if_present && !has_ref(cur, n, u->deltas[j].proj_id))
		{
			*u->deltas[j].move_applied = false;
			matched++;
		}
	if (matched != u->ndeltas)
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_OBJECT), errmsg("sift index \"%s\": a projection to change does not exist", RelationGetRelationName(rel))));
	if (changed == 0)
	{
		ch->old.n = old_start;
		return;
	}
	qsort(all, nall, sizeof(SiftManifestProjRef), ref_cmp);
	for (int i = 1; i < nall; i++)
		if (all[i - 1].proj_id == all[i].proj_id)
			ereport(ERROR, (errcode(ERRCODE_UNIQUE_VIOLATION), errmsg("sift index \"%s\": projection id %d is in the directory twice", RelationGetRelationName(rel), all[i].proj_id)));
	if (gen == 0)
		gen = sift_manifest_new_gen(rel, 1);
	ch->set_projs = true;
	ch->nprojs = nall;
	ch->proj_dir_gen = gen;
	ch->proj_dir_blk = write_chain(rel, gen, version, 0, (const char *) all, sizeof(SiftManifestProjRef), SIFT_PROJDIR_REF_CAP, nall, created);
}

/* The whole directory read and checked: the pages, the order of the refs and links, a part for each link, and a base part for each link (the commit that dropped the base part dropped its link) */
void
sift_proj_check(Relation rel, const SiftColMetaPageData *meta, uint64 *base_gens, int nbase)
{
	int			nrefs;
	SiftManifestProjRef *refs = read_ref_chain(rel, meta, &nrefs, NULL, NULL);

	qsort(base_gens, nbase, sizeof(uint64), gen_cmp);
	for (int i = 0; i < nrefs; i++)
	{
		SiftProjParts p = read_proj_parts(rel, &refs[i], NULL, NULL);

		for (int j = 0; j < p.nlinks; j++)
			if (bsearch(&p.links[j].src_gen, base_gens, nbase, sizeof(uint64), gen_cmp) == NULL)
				SIFT_CORRUPT(rel, "Projection \"%s\" holds a link to base part %llu, which the manifest does not have.", refs[i].name, (unsigned long long) p.links[j].src_gen);
	}
}

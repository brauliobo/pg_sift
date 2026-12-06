/*
 * core/manifest/scopedir.c - the scope directory of the manifest of format major 2: a chain of pages of refs in ascending scope_ord (core/manifest.h).
 */
#include "core/host.h"

#include "col/f2/meta.h"
#include "core/f2/chain_io.h"
#include "core/f2/manifest/int.h"
#include "core/page_io.h"

#define SDIR(p)		((SiftScopeDirPageData *) SiftPageGetData(p))

typedef struct ScopeReadArg
{
	const SiftColMetaPageData *meta;
	SiftManifestScopeRef *out;
	int			n;
	BlkVec	   *blocks;
} ScopeReadArg;

static BlockNumber
scopedir_page(Relation rel, BlockNumber blk, Page p, void *arg)
{
	ScopeReadArg *a = arg;
	SiftScopeDirPageData *d = SDIR(p);

	if (d->scope_dir_gen != a->meta->scope_dir_gen || d->nentries == 0 || d->nentries > SIFT_SCOPEDIR_CAP || a->n + d->nentries > a->meta->nscopes)
		SIFT_CORRUPT(rel, "Block %u: the scope directory page holds %u scopes, the metapage says %u in all.", blk, d->nentries, a->meta->nscopes);
	memcpy(a->out + a->n, d->entries, d->nentries * sizeof(SiftManifestScopeRef));
	a->n += d->nentries;
	if (a->blocks != NULL)
		sift_mf_blk_add(a->blocks, blk);
	return d->next_blk;
}

static SiftManifestScopeRef *
read_scope_chain(Relation rel, const SiftColMetaPageData *meta, int *nscopes, BlkVec *blocks, int *pages)
{
	ScopeReadArg a = {.meta = meta,.blocks = blocks};

	*nscopes = 0;
	if (meta->scope_dir_blk == InvalidBlockNumber)
	{
		if (meta->nscopes != 0)
			SIFT_CORRUPT(rel, "The metapage counts %u scopes and names no scope directory.", meta->nscopes);
		return NULL;
	}
	if (meta->nscopes == 0 || meta->nscopes > (uint32) SIFT_SCOPE_ORD_MAX + 1)
		SIFT_CORRUPT(rel, "The metapage counts %u scopes.", meta->nscopes);
	a.out = palloc(meta->nscopes * sizeof(SiftManifestScopeRef));
	sift_f2_chain_read(rel, meta->scope_dir_blk, &(SiftChainReadSpec) {
		.what = "the scope directory of the manifest",.type = SIFT_PT_SCOPEDIR,.magic = SIFT_SCOPEDIR_MAGIC,
		.gen = meta->scope_dir_gen,.pages = pages,.on_page = scopedir_page,.arg = &a
	});
	if (a.n != (int) meta->nscopes)
		SIFT_CORRUPT(rel, "The scope directory holds %d scopes, the metapage says %u.", a.n, meta->nscopes);
	for (int i = 1; i < a.n; i++)
		if (a.out[i - 1].scope_ord >= a.out[i].scope_ord)
			SIFT_CORRUPT(rel, "The scope directory is not in ascending scope order at scope %u.", a.out[i].scope_ord);
	*nscopes = a.n;
	return a.out;
}

SiftManifestScopeRef *
sift_manifest_read_scopes(Relation rel, const SiftColMetaPageData *meta, int *nscopes)
{
	return read_scope_chain(rel, meta, nscopes, NULL, NULL);
}

SiftManifestScopeRef *
sift_manifest_read_scope_dir(Relation rel, BlockNumber scope_dir_blk, uint32 nscopes, uint64 scope_dir_gen, int *nread)
{
	SiftColMetaPageData dir = {.scope_dir_blk = scope_dir_blk,.nscopes = nscopes,.scope_dir_gen = scope_dir_gen};

	return read_scope_chain(rel, &dir, nread, NULL, NULL);
}

bool
sift_manifest_scopedir_from(Relation rel, BlockNumber lo)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	BlkVec		blocks = {0};
	SiftManifestScopeRef *cur = read_scope_chain(rel, &meta, &n, &blocks, NULL);
	bool		high = false;

	for (int i = 0; i < blocks.n && !high; i++)
		high = blocks.v[i] >= lo;
	if (cur != NULL)
		pfree(cur);
	if (blocks.v != NULL)
		pfree(blocks.v);
	return high;
}

typedef struct ScopeDirArg
{
	uint64		gen;
	uint64		version;
	const SiftManifestScopeRef *refs;
} ScopeDirArg;

static void
scopedir_fill(char *img, int from, int cnt, BlockNumber next, void *arg)
{
	const ScopeDirArg *a = arg;
	SiftScopeDirPageData *d;

	sift_page_init_part(img, SIFT_PT_SCOPEDIR, a->gen, 0);
	d = SDIR(img);
	d->magic = SIFT_SCOPEDIR_MAGIC;
	d->nentries = cnt;
	d->next_blk = next;
	d->manifest_version = a->version;
	d->scope_dir_gen = a->gen;
	memcpy(d->entries, a->refs + from, cnt * sizeof(SiftManifestScopeRef));
	SiftPageSetUsed(img, offsetof(SiftScopeDirPageData, entries) + cnt * sizeof(SiftManifestScopeRef));
	sift_page_seal(img);
}

/* STOR[STOR-SCOPE-06]: dedicated 8 KB scope dir page vs inline meta ref (8160 B slack per single scope) */
static BlockNumber
write_scopedir(Relation rel, uint64 gen, uint64 version, const SiftManifestScopeRef *refs, int n, BlkVec *created)
{
	ScopeDirArg a = {gen, version, refs};

	return sift_f2_chain_write(rel, &(SiftChainSpec) {n, SIFT_SCOPEDIR_CAP, sift_mf_chain_blk, created, scopedir_fill, &a});
}

typedef struct SeqRef
{
	SiftManifestScopeRef ref;
	int			seq;
} SeqRef;

static int
seq_ref_cmp(const void *a, const void *b)
{
	const SeqRef *x = a,
			   *y = b;

	if (x->ref.scope_ord != y->ref.scope_ord)
		return x->ref.scope_ord < y->ref.scope_ord ? -1 : 1;
	return (x->seq > y->seq) - (x->seq < y->seq);
}

/*
 * The directory the metapage names with the refs of the edit merged in by scope_ord (a later ref of the same ord wins), written as a new chain; the pages it replaces are released with the commit.
 * The edit's refs are sorted once, and merged with the chain, which is already in scope_ord order, in one pass.
 */
void
sift_mf_build_scopes(Relation rel, Tree *t, Change *ch, const SiftManifestEdit *e, BlkVec *created)
{
	const int old_start = ch->old.n;
	int			n;
	SiftManifestScopeRef *cur = read_scope_chain(rel, &t->meta, &n, &ch->old, &t->pages);
	SiftManifestScopeRef *all = palloc((n + e->nupdate_scopes) * sizeof(SiftManifestScopeRef));
	/* check-memory: allow the scope refs of one edit, which the scopes a manifest holds bound */
	SeqRef	   *upd = palloc(Max(e->nupdate_scopes, 1) * sizeof(SeqRef));
	int			nupd = 0,
				nall = 0,
				ci = 0;
	uint64		new_version = t->meta.manifest_version + 1;

	if (e->expect_scopes != NULL)
	{
		bool		ok = true;

		for (int i = 0; i < e->nupdate_scopes && ok; i++)
		{
			const SiftManifestScopeRef *exp = &e->expect_scopes[i];
			bool		found = (exp->flags == 0);

			for (int j = 0; j < n; j++)
				if (cur[j].scope_ord == exp->scope_ord)
				{
					found = exp->flags != 0 &&
						cur[j].flags == exp->flags &&
						cur[j].header_blk == exp->header_blk &&
						cur[j].meta_gen == exp->meta_gen;
					break;
				}
			ok = found;
		}
		if (e->scope_applied != NULL)
			*e->scope_applied = ok;
		if (!ok)
		{
			ch->old.n = old_start;
			if (cur != NULL)
				pfree(cur);
			pfree(all);
			pfree(upd);
			return;
		}
	}
	for (int i = 0; i < e->nupdate_scopes; i++)
	{
		if (e->update_scopes[i].scope_ord > SIFT_SCOPE_ORD_MAX)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift index \"%s\": scope ordinal %d is out of range", RelationGetRelationName(rel), e->update_scopes[i].scope_ord)));
		upd[i] = (SeqRef) {e->update_scopes[i], i};
	}
	qsort(upd, e->nupdate_scopes, sizeof(SeqRef), seq_ref_cmp);
	for (int ui = 0; ui < e->nupdate_scopes; ui++)
	{
		if (ui + 1 < e->nupdate_scopes && upd[ui + 1].ref.scope_ord == upd[ui].ref.scope_ord)
			continue;
		upd[nupd++] = upd[ui];
	}
	for (int ui = 0; ui < nupd; ui++)
	{
		while (ci < n && cur[ci].scope_ord < upd[ui].ref.scope_ord)
			all[nall++] = cur[ci++];
		if (ci < n && cur[ci].scope_ord == upd[ui].ref.scope_ord)
			ci++;
		all[nall++] = upd[ui].ref;
	}
	while (ci < n)
		all[nall++] = cur[ci++];
	pfree(upd);
	if (!e->relist_scopes && nall == n && (n == 0 || memcmp(cur, all, n * sizeof(SiftManifestScopeRef)) == 0))
		ch->old.n = old_start;
	else if (nall > 0)
	{
		ch->set_scopes = true;
		ch->nscopes = nall;
		ch->scope_dir_gen = sift_manifest_new_gen(rel, 1);
		ch->scope_dir_blk = write_scopedir(rel, ch->scope_dir_gen, new_version, all, nall, created);
	}
	else
		ch->old.n = old_start;
	if (cur != NULL)
		pfree(cur);
	pfree(all);
}

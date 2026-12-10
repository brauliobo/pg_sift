/*
 * col/keystore/run.c - the keys of a scope key store: runs in the directory of its relation, the append that gives a new key its code,
 * and the view a backend keeps of them (docs/COL-SCOPE.md "Key types")
 *
 * The code space of a store is append-only: a key has exactly one code, the position at which it was appended, and a code never moves. A run
 * is an immutable segment of the directory (kind SIFT_SEG_VALRUN) that holds the keys of the codes [base, base + n) in code order, in the
 * serialized form of a string dictionary. A writer asks the store for the codes of a batch of keys: those it finds are answered, the others are
 * appended as one run, under the extension lock of the store (the one heavyweight lock that the members of a parallel build do not share: core/extlock.h) that is held for the append and no longer, and published by a directory update that is logged after the pages
 * of the run, so that a segment that names the codes (published later, by the writer) is never seen without them.
 * Runs are merged by the appender (adjacent runs, the codes unchanged), so that a lookup reads few of them, under a merge lock of their own that it only tries for: no append waits for a merge
 * (the members of a parallel build merge under the extension lock too, see merge_when_idle).
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/transam.h"
#include "access/xact.h"
#include "access/table.h"
#include "catalog/pg_class.h"
#include "lib/stringinfo.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "storage/proc.h"
#include "utils/inval.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "col/api/journal.h"
#include "col/codec/codec.h"
#include "col/dictshm/dictshm.h"
#include "col/f1/enc/enc.h"
#include "col/f1/seg/seg.h"
#include "col/f1/seg/int.h"
#include "core/cachebudget.h"
#include "core/memtrack.h"
#include "col/keystore/keystore.h"
#include "col/keystore/int.h"
#include "core/extlock.h"
#include "core/limits.h"
#include "core/maint/maint.h"
#include "core/sift.h"
#include "core/f1/store/store.h"
#include "core/visibility/visibility.h"
#include "core/damage.h"
#include "core/catname.h"

#define VRUN_MAGIC			0x4e555256	/* 'VRUN' */
#define VRUN_MERGE_ABOVE	12			/* runs above which the appender merges the smallest adjacent ones */
#define VRUN_MERGE_WIDTH	4
#define VRUN_MAX_BYTES		(UINT64CONST(256) << 20)	/* bounded run ceiling well below 1 GiB StringInfoData MaxAllocSize */

typedef struct VRunHead
{
	uint32		magic;
	uint32		version;
	uint64		epoch;
	uint64		base;
	uint32		n;
	uint32		pad;
} VRunHead;

struct SiftKeyStore
{
	Relation	rel;
	KeyStoreView *view;
	ViewPin    *pin;
};

static void
ks_corrupt(Relation rel, const char *what)
{
	SIFT_DAMAGE_OTHER_DATA(errmsg("scope key store \"%s\": %s", RelationGetRelationName(rel), what));
}

SiftKeyStore *
sift_keystore_open(Oid store, LOCKMODE lock)
{
	return sift_keystore_open_epoch(store, lock, 0);
}

SiftKeyStore *
sift_keystore_open_epoch(Oid store, LOCKMODE lock, uint64 epoch)
{
	SiftKeyStore *ks = palloc(sizeof(SiftKeyStore));

	ks->rel = table_open(sift_rel_must_exist(store), lock);
	if (!sift_keystore_is_store(store))
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a scope key store", RelationGetRelationName(ks->rel))));
	ks->view = kview_open(store, epoch, &ks->pin);
	return ks;
}

void
sift_keystore_close(SiftKeyStore *ks)
{
	kview_release(ks->pin);
	table_close(ks->rel, NoLock);
	pfree(ks);
}

static int
cmp_base(const void *a, const void *b)
{
	uint64		x = ((const SiftSegEntry *) a)->sum_dl,
				y = ((const SiftSegEntry *) b)->sum_dl;

	return x < y ? -1 : x > y;
}

/* The runs of the epoch of the store in code order, each starting where the one before ends (an empty run holds no code) */
static int
dir_runs(Relation rel, const SiftDirSnapshot *snap, uint64 epoch, SiftSegEntry *runs)
{
	int			n = 0;

	for (int i = 0; i < snap->nsegs; i++)
		if (snap->segs[i].kind == SIFT_SEG_VALRUN && snap->segs[i].reserved == epoch && snap->segs[i].ndocs > 0)
			runs[n++] = snap->segs[i];
	qsort(runs, n, sizeof(SiftSegEntry), cmp_base);
	for (int i = 0; i < n; i++)
		if (runs[i].sum_dl != (i == 0 ? 0 : runs[i - 1].sum_dl + runs[i - 1].ndocs))
			ks_corrupt(rel, "the runs are not contiguous in the codes");
	return n;
}

/* The extents of the segment of an entry, from its header page */
static int
seg_extents(Relation rel, const SiftSegEntry *e, SiftExtent *ext)
{
	Buffer		buf = ReadBuffer(rel, e->header_blk);
	SiftSegHeaderData *hdr;
	int			n;

	LockBuffer(buf, BUFFER_LOCK_SHARE);
	sift_store_check_page(rel, buf, SIFT_PT_SEGHEADER, e->gen);
	hdr = (SiftSegHeaderData *) SiftPageGetData(BufferGetPage(buf));
	n = Min(hdr->nextents, SIFT_MAX_EXTENTS);
	memcpy(ext, hdr->extents, n * sizeof(SiftExtent));
	UnlockReleaseBuffer(buf);
	return n;
}

static SiftCDict *
load_run(SiftKeyStore *ks, const SiftSegEntry *e, MemoryContext parent)
{
	SiftExtent *ext = palloc(SIFT_MAX_EXTENTS * sizeof(SiftExtent));
	int			next = seg_extents(ks->rel, e, ext);
	SiftStreamReader sr;
	VRunHead	head, scratch_head;
	DictKey		key;
	SiftCDict  *run;

	if (e->bytes < sizeof(head))
		ks_corrupt(ks->rel, "a run is shorter than its header");
	sift_sr_init(&sr, ks->rel, ext, next, e->gen);
	memcpy(&head, sift_sr_get(&sr, 0, sizeof(head), (char *) &scratch_head), sizeof(head));
	sift_sr_release(&sr);
	if (head.magic != VRUN_MAGIC || head.epoch != ks->view->key.epoch || head.base != e->sum_dl || head.n != e->ndocs)
		ks_corrupt(ks->rel, "a run does not match its directory entry");

	memset(&key, 0, sizeof(key));
	key.rel = ks->rel->rd_locator;
	key.header_blk = e->header_blk;
	key.gen = e->gen;
	key.ndocs = e->ndocs;
	key.col = -1;
	key.unit = UINT32_MAX;
	run = sift_dictshm_read_cached(&key, parent);
	if (run == NULL)
	{
		const Size bytes = e->bytes - sizeof(head);
		char	   *scratch = MemoryContextAllocHuge(CurrentMemoryContext, Max(bytes, 1));
		const char *data = sift_sr_get(&sr, sizeof(head), bytes, scratch);
		MemoryContext cx = sift_cache_create_context_in(parent, "sift cache scope key store run");
		Size		used;
		SiftCDict  *shared;

		sift_cache_room(e->bytes);
		run = sift_cdict_parse(cx, data, bytes, &used);
		sift_sr_release(&sr);
		if (run == NULL || run->n != head.n || !run->stored_order)
			ks_corrupt(ks->rel, "a run does not parse");
		if (sift_dictshm_write(&key, run) == SIFT_DICTSHM_KEPT && (shared = sift_dictshm_read_cached(&key, parent)) != NULL)
		{
			sift_cache_delete_context(cx);
			run = shared;
		}
		pfree(scratch);
	}
	pfree(ext);
	return run;
}

#define KEYSTORE_PREFETCH	32	/* hashes computed, and their slots prefetched, before they are probed */

/* The run that holds a code */
static int
view_run_at(const KeyStoreView *v, uint64 code)
{
	int lo = 0,
		hi = v->nruns - 1;

	Assert(code < v->total);
	while (lo < hi)
	{
		int mid = (lo + hi + 1) / 2;

		if (v->runs[mid].base <= code)
			lo = mid;
		else
			hi = mid - 1;
	}
	return lo;
}

static const char *
view_string(const KeyStoreView *v, uint64 code, uint32 *len)
{
	const ViewRun *run = &v->runs[view_run_at(v, code)];

	return sift_cdict_str(run->dict, (uint32) (code - run->base), len);
}

static void
slot_put(uint64 *slots, uint32 nslots, uint64 slot)
{
	uint32		i = (uint32) (slot >> 32) & (nslots - 1);

	while (slots[i])
		i = (i + 1) & (nslots - 1);
	slots[i] = slot;
}

/* The table of the view holds the hash of every string of the runs (a code is found by its hash, the string is compared in its run), at load 1/2 at the most */
static void
view_index(SiftKeyStore *ks)
{
	KeyStoreView *v = ks->view;
	int pi = v->indexed < v->total ? view_run_at(v, v->indexed) : 0;

	if (v->slots == NULL || v->nslots < v->total * 2)
	{
		uint32		nslots = pg_nextpower2_32(Max(1024, v->total * 2));
		uint64	   *slots = MemoryContextAllocExtended(v->cx, (Size) nslots * sizeof(uint64), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);

		for (uint32 i = 0; i < v->nslots; i++)
			if (v->slots[i])
				slot_put(slots, nslots, v->slots[i]);
		if (v->slots)
			pfree(v->slots);
		v->slots = slots;
		v->nslots = nslots;
	}
	for (uint64 c = v->indexed; c < v->total; c += KEYSTORE_PREFETCH)
	{
		uint32 n = Min(KEYSTORE_PREFETCH, v->total - c);
		uint64 slot[KEYSTORE_PREFETCH];

		for (uint32 j = 0; j < n; j++)
		{
			uint32 len;
			const char *s;

			while (pi + 1 < v->nruns && v->runs[pi + 1].base <= c + j)
				pi++;
			s = sift_cdict_str(v->runs[pi].dict, (uint32) (c + j - v->runs[pi].base), &len);

			slot[j] = (uint64) sift_cdict_mem_hash(s, len) << 32 | (c + j + 1);
			__builtin_prefetch(&v->slots[(uint32) (slot[j] >> 32) & (v->nslots - 1)], 1);
		}
		for (uint32 j = 0; j < n; j++)
			slot_put(v->slots, v->nslots, slot[j]);
	}
	v->indexed = v->total;
}

/* The code of a string among those indexed, or -1 */
static int64
view_find(const KeyStoreView *v, const char *s, uint32 len, uint32 hash)
{
	for (uint32 i = hash & (v->nslots - 1);; i = (i + 1) & (v->nslots - 1))
	{
		uint64		u = v->slots[i];
		uint32		l = 0;

		if (u == 0)
			return -1;
		if ((uint32) (u >> 32) == hash)
		{
			const char *cand = view_string(v, (uint32) u - 1, &l);

			if (l == len && memcmp(cand, s, len) == 0)
				return (uint32) u - 1;
		}
	}
}

static bool
uninitialized_store(const SiftKeyStore *ks)
{
	return ks->view->total == 0 && sift_maint_file_is_new(ks->rel) && RelationGetNumberOfBlocks(ks->rel) == 0;
}

static void
refresh_runs(SiftKeyStore *ks, const SiftDirSnapshot *snap)
{
	KeyStoreView *v = ks->view;
	MemoryContext cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope key store runs");
	SiftSegEntry *entries = palloc(Max(snap->nsegs, 1) * sizeof(SiftSegEntry));
	int			n = dir_runs(ks->rel, snap, v->key.epoch, entries);
	ViewRun    *runs = MemoryContextAlloc(cx, Max(n, 1) * sizeof(ViewRun));
	int			old = 0;

	for (int i = 0; i < n; i++)
	{
		const SiftSegEntry *e = &entries[i];
		SiftCDict  *dict;

		while (old < v->nruns && v->runs[old].base < e->sum_dl)
			old++;
		if (old < v->nruns && v->runs[old].gen == e->gen)
			dict = v->runs[old++].dict;
		else
			dict = load_run(ks, e, cx);
		runs[i] = (ViewRun) {e->sum_dl, e->gen, dict};
	}
	kview_set_runs(v, cx, runs, n, snap->version);
	pfree(entries);
}

static SiftDirSnapshot *
view_refresh(SiftKeyStore *ks)
{
	SiftDirSnapshot *snap = uninitialized_store(ks) ? sift_dir_alloc(0) : sift_dir_read(ks->rel);

	if (!ks->view->loaded || ks->view->version != snap->version)
		refresh_runs(ks, snap);
	return snap;
}

const char *
sift_keystore_string(SiftKeyStore *ks, uint32 code, uint32 *len)
{
	if (code >= ks->view->total)
		sift_dir_free(view_refresh(ks));
	if (code >= ks->view->total)
		ks_corrupt(ks->rel, "a code is past the codes of the store");
	return view_string(ks->view, code, len);
}

typedef struct DirEdit
{
	SiftSegEntry neu;
	uint64		old[VRUN_MERGE_WIDTH];
	int			nold;
} DirEdit;

static void
dir_edit(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg)
{
	DirEdit    *ed = arg;
	int			k = 0;

	/* STOR[STOR-COL-10]: keystore run 16 KB min page pair per intern batch (until merge threshold) */
	for (int i = 0; i < dir->nsegs; i++)
	{
		bool		gone = false;

		for (int j = 0; j < ed->nold; j++)
			gone |= dir->segs[i].gen == ed->old[j];
		if (!gone)
			dir->segs[k++] = dir->segs[i];
	}
	dir->segs[k++] = ed->neu;
	dir->nsegs = k;
	meta->next_gen = Max(meta->next_gen, ed->neu.gen + 1);
}

static inline uint64
vrun_est_bytes(uint64 n, uint64 str_bytes)
{
	return sizeof(VRunHead) + 32 + str_bytes + n * 8;
}

/* Raw string bytes covered by codes [lo, lo + n) in the loaded view */
static uint64
view_range_bytes(const KeyStoreView *v, uint64 lo, uint64 n)
{
	uint64		bytes = 0;
	uint64		cur = lo;
	uint64		end = lo + n;

	if (n == 0 || v->nruns == 0 || lo >= v->total)
		return 0;
	for (int pi = view_run_at(v, lo); pi < v->nruns && cur < end; pi++)
	{
		const ViewRun *run = &v->runs[pi];
		uint64		p_end = pi + 1 < v->nruns ? v->runs[pi + 1].base : v->total;
		uint64		take_end = Min(end, p_end);

		if (take_end > cur)
		{
			uint32		a = (uint32) (cur - run->base);
			uint32		b = (uint32) (take_end - run->base);

			bytes += (uint64) run->dict->off[b] - run->dict->off[a];
			cur = take_end;
		}
	}
	return bytes;
}

/*
 * Writes the strings [from, from + n) of src (of the view's runs by code when src is NULL) as one bounded run (< 1 GiB) that starts at code lo, and publishes it,
 * replacing the entries in old (nold may be 0)
 */
static void
write_one_run(SiftKeyStore *ks, const SiftCDict *src, uint32 from, uint32 lo, uint32 n, const SiftCcPolicy *pol, const SiftSegEntry *old, int nold)
{
	Relation	rel = ks->rel;
	uint32		hi = lo + n;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope key store run");
	SiftCDict  *t = sift_cdict_create(cx);
	StringInfoData out;
	VRunHead	head = {VRUN_MAGIC, 1, 0, lo, hi - lo, 0};
	SiftWriteTarget *wt;
	SiftStreamWriter *sw;
	SiftExtent *ext;
	int			next;
	uint64		gen;
	DirEdit		ed = {0};
	SiftDirChange chg = {0};
	SiftExtent *rel_ext = NULL;
	int			nrel = 0;

	const bool	bulk = uninitialized_store(ks);

	SIFT_INVARIANT(n > 0, "sift keystore: an empty run at code %u", lo);
	for (uint32 c = 0; c < n; c++)
	{
		uint32		len;
		const char *s = src ? sift_cdict_str(src, from + c, &len) : sift_keystore_string(ks, from + c, &len);

		(void) sift_cdict_intern(t, s, len);
	}
	initStringInfo(&out);
	appendBinaryStringInfo(&out, (const char *) &head, sizeof(head));
	t->packperm = true;
	sift_cdict_serialize(t, pol, DICT_LOOKUP, &out);
	wt = sift_wt_begin(rel, bulk ? SIFT_WRITE_BULK : SIFT_WRITE_SHARED);
	if (bulk)
		sift_store_init_meta_ex(wt, 0, 0, 0, SIFT_KEYSTORE_META_FLAG);
	sift_wt_expect(wt, out.len + BLCKSZ);
	gen = bulk ? 1 : sift_store_new_gen(rel);
	sw = sift_sw_begin(wt, gen);
	sift_sw_write(sw, out.data, out.len);
	ext = sift_sw_finish(sw, &next);
	ed.neu = (SiftSegEntry) {.gen = gen, .kind = SIFT_SEG_VALRUN, .format = SIFT_COL_FORMAT_VSTORE, .reserved = 0,
							 .ndocs = hi - lo, .sum_dl = lo, .bytes = out.len};
	ed.neu.header_blk = sift_wt_write_seghdr(wt, &(SiftSegHeaderData) {.gen = gen, .ndocs = hi - lo}, ext, next, NULL, 0);
	sift_wt_finish(wt);
	ed.nold = nold;
	if (nold > 0)
		rel_ext = palloc(nold * (SIFT_MAX_EXTENTS + 1) * sizeof(SiftExtent));
	for (int i = 0; i < nold; i++)
	{
		ed.old[i] = old[i].gen;
		nrel += seg_extents(rel, &old[i], rel_ext + nrel);
		sift_extent_push(rel_ext, &nrel, old[i].header_blk, 1);
	}
	chg.fn = dir_edit;
	chg.nadd = 1;
	chg.arg = &ed;
	chg.release = rel_ext;
	chg.nrelease = nrel;
	sift_dir_update(rel, &chg);
	pfree(out.data);
	MemoryContextDelete(cx);
}

/*
 * Writes [from, from + n) as one or more bounded runs (each <= VRUN_MAX_BYTES < 1 GiB StringInfoData ceiling).
 * A merge (nold > 0) is already bounded by merge_runs and writes one replacement run; an append (nold == 0) splits large batches.
 */
static void
write_run(SiftKeyStore *ks, const SiftCDict *src, uint32 from, uint32 lo, uint32 n, const SiftCcPolicy *pol, const SiftSegEntry *old, int nold)
{
	uint32		pos = 0;

	if (nold > 0)
	{
		write_one_run(ks, src, from, lo, n, pol, old, nold);
		return;
	}
	while (pos < n)
	{
		uint32		cnt = 0;
		uint64		str_bytes = 0;

		while (pos + cnt < n)
		{
			uint32		len;

			(void) (src ? sift_cdict_str(src, from + pos + cnt, &len) : sift_keystore_string(ks, from + pos + cnt, &len));
			if (cnt > 0 && vrun_est_bytes((uint64) cnt + 1, str_bytes + len) > VRUN_MAX_BYTES)
				break;
			str_bytes += len;
			cnt++;
		}
		write_one_run(ks, src, from + pos, lo + pos, cnt, pol, NULL, 0);
		pos += cnt;
	}
}

/*
 * The one session that appends codes: the codes it hands out start at the end of the store it read under this lock, and its run is published before the lock goes. The relation
 * extension lock, because it is the only heavyweight lock that conflicts between the members of a lock group too (src/backend/storage/lmgr/README, LockCheckConflicts: every other
 * lock of a group is shared): the members of a parallel build intern concurrently. Under it nothing may take a heavyweight lock: the xid is assigned first (the catalog the directory
 * update reads is read by the lock, core/extlock.h)
 */
static void
lock_extend(SiftKeyStore *ks)
{
	(void) GetCurrentTransactionId();
	sift_extension_lock(ks->rel);
}

/* The smallest window of adjacent runs that stays within VRUN_MAX_BYTES, merged into one (the codes do not change) */
static bool
merge_runs(SiftKeyStore *ks, const SiftCcPolicy *pol, const SiftDirSnapshot *snap)
{
	SiftSegEntry *runs = palloc(Max(snap->nsegs, 1) * sizeof(SiftSegEntry));
	int			n = dir_runs(ks->rel, snap, ks->view->key.epoch, runs);

	for (int width = VRUN_MERGE_WIDTH; n > VRUN_MERGE_ABOVE && width >= 2; width--)
	{
		int			best = -1;
		uint64		best_bytes = UINT64_MAX;
		uint32		best_n = 0;

		for (int i = 0; i + width <= n; i++)
		{
			uint64		bytes = 0;
			uint64		lo = runs[i].sum_dl;
			uint64		total_n = runs[i + width - 1].sum_dl + runs[i + width - 1].ndocs - lo;

			for (int j = 0; j < width; j++)
				bytes += runs[i + j].bytes;
			if (bytes > VRUN_MAX_BYTES || bytes >= best_bytes)
				continue;
			if (vrun_est_bytes(total_n, view_range_bytes(ks->view, lo, total_n)) > VRUN_MAX_BYTES)
				continue;
			best_bytes = bytes;
			best = i;
			best_n = (uint32) total_n;
		}
		if (best >= 0)
		{
			write_run(ks, NULL, runs[best].sum_dl, runs[best].sum_dl, best_n, pol, &runs[best], width);
			pfree(runs);
			return true;
		}
	}
	pfree(runs);
	return false;
}

/*
 * The merge of the runs after an append, by the one session that gets the merge lock: another that interns meanwhile appends (the append is under the extension lock, which the merge
 * does not hold) and leaves the merge to the one that holds it. The runs a skipped merge leaves are merged by the next append. The members of a lock group share the merge lock (page
 * locks do not conflict inside a group): they take the extension lock for the merge as well, one after the other as the appends of a parallel build are
 */
static void
merge_when_idle(SiftKeyStore *ks, const SiftCcPolicy *pol)
{
	SiftDirSnapshot *snap;
	bool		in_group = MyProc->lockGroupLeader != NULL;

	if (!ConditionalLockPage(ks->rel, SIFT_KEYSTORE_MERGE_LOCK_BLKNO, ExclusiveLock))
	{
		sift_keystore_refresh(ks);
		return;
	}
	SIFT_TEST_GATE(sift_test_intern_gate, 12);
	if (in_group)
		lock_extend(ks);
	snap = view_refresh(ks);
	if (merge_runs(ks, pol, snap))
		sift_keystore_refresh(ks);
	sift_dir_free(snap);
	if (in_group)
		sift_extension_unlock(ks->rel);
	UnlockPage(ks->rel, SIFT_KEYSTORE_MERGE_LOCK_BLKNO, ExclusiveLock);
}

/* map[i] = the code of the key i of the batch for the keys the table of the view has (the others are left as they are) */
static uint32
map_codes(SiftKeyStore *ks, SiftCDict *batch, uint32 *map)
{
	KeyStoreView *v = ks->view;
	uint32		hash[KEYSTORE_PREFETCH];
	uint32		missing = 0;

	view_index(ks);
	for (uint32 i = 0; i < batch->n; i += KEYSTORE_PREFETCH)
	{
		uint32		n = Min(KEYSTORE_PREFETCH, batch->n - i);

		for (uint32 j = 0; j < n; j++)
		{
			uint32		len;
			const char *s = sift_cdict_str(batch, i + j, &len);

			hash[j] = sift_cdict_mem_hash(s, len);
			__builtin_prefetch(&v->slots[hash[j] & (v->nslots - 1)]);
		}
		for (uint32 j = 0; j < n; j++)
		{
			uint32		len;
			const char *s;
			int64		code;

			if (map[i + j] != PG_UINT32_MAX)
				continue;
			s = sift_cdict_str(batch, i + j, &len);
			code = view_find(v, s, len, hash[j]);
			map[i + j] = code < 0 ? PG_UINT32_MAX : (uint32) code;
			missing += code < 0;
		}
	}
	return missing;
}

void
sift_keystore_refresh(SiftKeyStore *ks)
{
	sift_dir_free(view_refresh(ks));
}

int64
sift_keystore_find_code(SiftKeyStore *ks, const char *s, uint32 len)
{
	KeyStoreView *v = ks->view;

	if (!v->loaded)
		sift_dir_free(view_refresh(ks));
	if (v->slots != NULL && v->indexed == v->total)
		return view_find(v, s, len, sift_cdict_mem_hash(s, len));
	for (int i = v->nruns - 1; i >= 0; i--)
	{
		const ViewRun *run = &v->runs[i];
		SiftCDict  *d = run->dict;
		int64		code = d->sorted != NULL ? sift_cdict_find_ordered(d, s, len) : sift_cdict_find(d, s, len);

		if (code >= 0)
			return run->base + code;
	}
	return -1;
}

static inline uint32
word_mix(int64 w)
{
	uint64		u = (uint64) w * UINT64CONST(0x9E3779B97F4A7C15);

	return (uint32) (u ^ (u >> 32));
}

static void
word_slot_put(uint32 *slots, uint32 nslots, int64 w, uint32 code)
{
	uint32		i = word_mix(w) & (nslots - 1);

	while (slots[i] != 0)
		i = (i + 1) & (nslots - 1);
	slots[i] = code + 1;
}

static void
word_index(SiftKeyStore *ks)
{
	KeyStoreView *v = ks->view;
	int			pi;
	int			bits = 0;

#ifdef SIFT_TESTING
	bits = sift_test_member_hash_bits;
	if (v->word_slots != NULL && v->word_bits != bits)
	{
		v->word_indexed = 0;
		memset(v->word_slots, 0, (Size) v->word_nslots * sizeof(uint32));
	}
#endif
	if (v->total == 0 || (v->word_slots != NULL && v->word_indexed == v->total))
		return;
	if (v->word_slots == NULL || v->word_nslots < v->total * 2)
	{
		uint32		nslots = pg_nextpower2_32(Max(1024, v->total * 2));
		uint32		cap = nslots / 2;
		uint32	   *slots;
		int64	   *vals;

		(void) sift_cache_room((Size) nslots * sizeof(uint32) + (Size) cap * sizeof(int64));
		slots = MemoryContextAllocExtended(v->cx, (Size) nslots * sizeof(uint32), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
		vals = MemoryContextAllocExtended(v->cx, (Size) cap * sizeof(int64), MCXT_ALLOC_HUGE);
		if (v->word_indexed > 0)
			memcpy(vals, v->word_vals, (Size) v->word_indexed * sizeof(int64));
		for (uint64 c = 0; c < v->word_indexed; c++)
			word_slot_put(slots, nslots, vals[c], (uint32) c);
		if (v->word_slots != NULL)
			pfree(v->word_slots);
		if (v->word_vals != NULL)
			pfree(v->word_vals);
		v->word_slots = slots;
		v->word_nslots = nslots;
		v->word_vals = vals;
	}
	pi = v->word_indexed < v->total ? view_run_at(v, v->word_indexed) : 0;
	for (uint64 c = v->word_indexed; c < v->total; c++)
	{
		uint32		len;
		const char *s;
		int64		w;

		while (pi + 1 < v->nruns && v->runs[pi + 1].base <= c)
			pi++;
		s = sift_cdict_str(v->runs[pi].dict, (uint32) (c - v->runs[pi].base), &len);
		w = (int64) sift_member_hash_bytes(s, len);
		v->word_vals[c] = w;
		word_slot_put(v->word_slots, v->word_nslots, w, (uint32) c);
	}
	v->word_indexed = v->total;
	v->word_bits = bits;
	(void) sift_cache_commit();
}

bool
sift_keystore_word_codes(SiftKeyStore *ks, const int64 *words, uint32 nwords, int64 **out, uint32 *nout, uint32 *cap, bool *all_matched, uint32 limit)
{
	KeyStoreView *v = ks->view;

	*all_matched = nwords == 0;
	if (nwords == 0)
		return true;
	if (!v->loaded)
		sift_dir_free(view_refresh(ks));
	word_index(ks);
	if (v->word_slots == NULL)
		return true;
	*all_matched = true;
	for (uint32 i = 0; i < nwords; i++)
	{
		const int64 w = words[i];
		const uint32 mask = v->word_nslots - 1;
		bool		hit = false;

		for (uint32 slot = word_mix(w) & mask; v->word_slots[slot] != 0; slot = (slot + 1) & mask)
		{
			const uint32 c = v->word_slots[slot] - 1;

			if (v->word_vals[c] == w)
			{
				if (*nout >= limit)
					return false;
				if (*nout == *cap)
					*out = repalloc(*out, (*cap *= 2) * sizeof(int64));
				(*out)[(*nout)++] = (int64) c;
				hit = true;
			}
		}
		*all_matched &= hit;
	}
	return true;
}

/* Appends the keys of the batch that map does not code as one run, under the extension lock; returns how many */
static uint32
append_missing(SiftKeyStore *ks, SiftCDict *batch, const SiftCcPolicy *pol, uint32 *map)
{
	MemoryContext batch_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift cache scope key batch");
	SiftCDict  *fresh = sift_cdict_create(batch_cx);
	uint32		lo = ks->view->total;
	uint32		n;

	for (uint32 i = 0; i < batch->n; i++)
	{
		uint32		len;
		const char *s;

		if (map[i] != PG_UINT32_MAX)
			continue;
		s = sift_cdict_str(batch, i, &len);
		if (len > sift_limit(dict_entry, SIFT_COL_DICT_MAX_ENTRY))
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("a scope key of %u bytes is longer than the %d bytes a scope key store holds", len, (int) sift_limit(dict_entry, SIFT_COL_DICT_MAX_ENTRY)),
							errhint("Use a shorter key, or a key column of an integer type.")));
		map[i] = lo + sift_cdict_intern(fresh, s, len);
	}
	if ((uint64) lo + fresh->n > (uint64) sift_limit(key_store_codes, SIFT_KEYSTORE_MAX_CODES))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope key store \"%s\" cannot hold more than " UINT64_FORMAT " keys", RelationGetRelationName(ks->rel),
							   (uint64) sift_limit(key_store_codes, SIFT_KEYSTORE_MAX_CODES)),
						errdetail("It has %u and the batch needs %u more.", lo, fresh->n)));
	n = fresh->n;
	write_run(ks, fresh, 0, lo, n, pol, NULL, 0);
	MemoryContextDelete(batch_cx);
	return n;
}

/*
 * map[i]: the code of the key i of the batch (batch->n entries); the keys the store has not got are appended as one run. Returns how many were. The caller holds the store in
 * RowExclusiveLock to the end of its transaction
 */
uint32
sift_keystore_intern(SiftKeyStore *ks, const SiftCDict *batch_in, const SiftCcPolicy *pol, uint32 *map)
{
	SiftCDict  *batch = (SiftCDict *) batch_in;
	uint32		appended;
	uint32		missing;
	uint32		total;

	if (batch->n == 0)
	{
		if (uninitialized_store(ks))
			sift_keystore_finish_layout(ks->rel);
		return 0;
	}
	memset(map, 0xff, batch->n * sizeof(uint32));
	sift_dir_free(view_refresh(ks));
	total = ks->view->total;
	missing = map_codes(ks, batch, map);
	if (missing == 0)
		return 0;
	lock_extend(ks);
	sift_dir_free(view_refresh(ks));
	if (ks->view->total != total)
		missing = map_codes(ks, batch, map);
	appended = missing > 0 ? append_missing(ks, batch, pol, map) : 0;
	sift_extension_unlock(ks->rel);
	if (appended > 0)
		merge_when_idle(ks, pol);
	return appended;
}

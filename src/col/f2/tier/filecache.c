/*
 * col/f2/tier/filecache.c - 32-shard DSM shared-memory index with atomic refcounts for local NVMe FileCache.
 */
#include "core/host.h"

#include <errno.h>
#include <signal.h>
#include <sys/file.h>
#include <unistd.h>

#include "miscadmin.h"
#include "port/atomics.h"
#include "storage/fd.h"
#include "storage/lwlock.h"

#include "core/shm/dsmreg.h"
#include "col/f2/tier/filecache.h"
#include "core/hash.h"

#define SIFT_FC_SHM_MAGIC		UINT32_C(0x53464644)	/* "SFFD" */
#define SIFT_FC_TRAILER_LEN		8
#define FC_SHARDS				32
#define FC_SLOTS_PER_SHARD		256
#define FC_DIR_COUNT			32

#define SIFT_FC_EMPTY			0
#define SIFT_FC_LIVE			1
#define SIFT_FC_TOMB			2
#define SIFT_FC_EVICTING		3

typedef struct FcDirEntry
{
	uint64		dir_hash;
	bool		in_use;
	bool		ready;
	uint32		next_seg_id;
	uint32		active_seg_id;
	uint32		recovered_seg_id;
	int32		recover_owner_pid;
	char		path[SIFT_FC_DIR_CAP];
} FcDirEntry;

typedef struct FcSlot
{
	uint64		dir_hash;
	uint64		hash_hi;
	uint64		hash_lo;
	uint32		idx;
	uint32		bytes;
	uint32		seg_id;
	uint32		seg_off;
	uint32		payload_crc;
	uint32		pad0;
	uint64		tick;
	pg_atomic_uint32 refcount;
	uint8		state;
	uint8		dir_id;
	uint8		pad[2];
} FcSlot;

typedef struct FcShard
{
	LWLock		lock;
	uint64		clock;
	uint32		total_entries;
	uint32		pad;
	uint64		total_bytes;
	FcSlot		slots[FC_SLOTS_PER_SHARD];
} FcShard;

typedef struct SiftFcShm
{
	uint32		magic;
	uint32		pad;
	pg_atomic_uint64 cache_gen;
	LWLock		dir_lock;
	FcDirEntry	dirs[FC_DIR_COUNT];
	FcShard		shards[FC_SHARDS];
} SiftFcShm;

static SiftFcShm *fc_shm = NULL;
static bool fc_shm_failed = false;
static int	fc_tranche_id = 0;

static void
fc_shm_init(SIFT_DSM_INIT_ARGS)
{
	SiftFcShm  *s = (SiftFcShm *) ptr;

	memset(s, 0, sizeof(*s));
	s->magic = SIFT_FC_SHM_MAGIC;
	pg_atomic_init_u64(&s->cache_gen, 1);
	LWLockInitialize(&s->dir_lock, fc_tranche_id);
	for (int i = 0; i < FC_SHARDS; i++)
	{
		LWLockInitialize(&s->shards[i].lock, fc_tranche_id);
		for (int j = 0; j < FC_SLOTS_PER_SHARD; j++)
			pg_atomic_init_u32(&s->shards[i].slots[j].refcount, 0);
	}
}

static SiftFcShm *
fc_shm_get(void)
{
	if (fc_shm != NULL)
		return fc_shm;
	if (fc_shm_failed)
		return NULL;
	/* Resolve tranche BEFORE sift_dsm_try() to avoid nested AddinShmemInitLock */
	if (fc_tranche_id == 0)
		fc_tranche_id = sift_tranche_shared("sift_tier_filecache");
	fc_shm = sift_dsm_try("sift_tier_filecache", sizeof(SiftFcShm), fc_shm_init);
	if (fc_shm == NULL)
		fc_shm_failed = true;
	return fc_shm;
}

static uint8
fc_dir_id_find(SiftFcShm *s, uint64 dir_hash)
{
	for (int i = 0; i < FC_DIR_COUNT; i++)
		if (s->dirs[i].in_use && s->dirs[i].dir_hash == dir_hash)
			return (uint8) i;
	return UINT8_MAX;
}

bool
sift_fc_shm_register_dir(const char *dir, uint64 dh)
{
	SiftFcShm  *s = fc_shm_get();
	uint8		id;

	if (s == NULL)
		return false;
	LWLockAcquire(&s->dir_lock, LW_EXCLUSIVE);
	id = fc_dir_id_find(s, dh);
	if (id == UINT8_MAX)
	{
		for (int i = 0; i < FC_DIR_COUNT; i++)
			if (!s->dirs[i].in_use)
			{
				id = i;
				s->dirs[i].dir_hash = dh;
				s->dirs[i].in_use = true;
				snprintf(s->dirs[i].path, sizeof(s->dirs[i].path), "%s", dir);
				break;
			}
	}
	LWLockRelease(&s->dir_lock);
	return id != UINT8_MAX;
}

bool
sift_fc_directory_ready(uint64 hash, bool publish)
{
	SiftFcShm  *s = fc_shm_get();
	uint8		id;
	bool		ready;

	LWLockAcquire(&s->dir_lock, publish ? LW_EXCLUSIVE : LW_SHARED);
	id = fc_dir_id_find(s, hash);
	Assert(id != UINT8_MAX);
	if (publish)
	{
		s->dirs[id].ready = true;
		s->dirs[id].recover_owner_pid = 0;
	}
	ready = s->dirs[id].ready;
	LWLockRelease(&s->dir_lock);
	return ready;
}

uint64
sift_fc_shm_generation(void)
{
	SiftFcShm  *s = fc_shm_get();

	return s != NULL ? pg_atomic_read_u64(&s->cache_gen) : 0;
}

bool
sift_fc_recover_begin(uint64 hash, uint32 *last_seg_id)
{
	SiftFcShm  *s = fc_shm_get();
	uint8		id;
	bool		claimed = false;

	if (last_seg_id != NULL)
		*last_seg_id = 0;
	if (s == NULL)
		return false;
	LWLockAcquire(&s->dir_lock, LW_EXCLUSIVE);
	id = fc_dir_id_find(s, hash);
	if (id != UINT8_MAX && !s->dirs[id].ready)
	{
		FcDirEntry *d = &s->dirs[id];

		if (d->recover_owner_pid == 0 || d->recover_owner_pid == MyProcPid ||
			(kill((pid_t) d->recover_owner_pid, 0) != 0 && errno == ESRCH))
		{
			d->recover_owner_pid = MyProcPid;
			if (last_seg_id != NULL)
				*last_seg_id = d->recovered_seg_id;
			claimed = true;
		}
	}
	LWLockRelease(&s->dir_lock);
	return claimed;
}

void
sift_fc_recover_advance(uint64 hash, uint32 seg_id, uint32 next_seg_id)
{
	SiftFcShm  *s = fc_shm_get();
	uint8		id;

	if (s == NULL)
		return;
	LWLockAcquire(&s->dir_lock, LW_EXCLUSIVE);
	id = fc_dir_id_find(s, hash);
	if (id != UINT8_MAX)
	{
		FcDirEntry *d = &s->dirs[id];

		if (seg_id > d->recovered_seg_id)
			d->recovered_seg_id = seg_id;
		if (next_seg_id > d->next_seg_id)
			d->next_seg_id = next_seg_id;
	}
	LWLockRelease(&s->dir_lock);
}

void
sift_fc_recover_end(uint64 hash, bool finished)
{
	SiftFcShm  *s = fc_shm_get();
	uint8		id;

	if (s == NULL)
		return;
	LWLockAcquire(&s->dir_lock, LW_EXCLUSIVE);
	id = fc_dir_id_find(s, hash);
	if (id != UINT8_MAX)
	{
		FcDirEntry *d = &s->dirs[id];

		if (d->recover_owner_pid == MyProcPid)
			d->recover_owner_pid = 0;
		if (finished)
			d->ready = true;
	}
	LWLockRelease(&s->dir_lock);
}

uint32
sift_fc_dir_get_active_seg(uint64 hash)
{
	SiftFcShm  *s = fc_shm_get();
	uint8		id;
	uint32		seg = 0;

	if (s == NULL)
		return 0;
	LWLockAcquire(&s->dir_lock, LW_SHARED);
	id = fc_dir_id_find(s, hash);
	if (id != UINT8_MAX)
		seg = s->dirs[id].active_seg_id;
	LWLockRelease(&s->dir_lock);
	return seg;
}

void
sift_fc_dir_set_active_seg(uint64 hash, uint32 seg_id, uint32 next_seg_id)
{
	SiftFcShm  *s = fc_shm_get();
	uint8		id;

	if (s == NULL)
		return;
	LWLockAcquire(&s->dir_lock, LW_EXCLUSIVE);
	id = fc_dir_id_find(s, hash);
	if (id != UINT8_MAX)
	{
		s->dirs[id].active_seg_id = seg_id;
		if (next_seg_id > s->dirs[id].next_seg_id)
			s->dirs[id].next_seg_id = next_seg_id;
	}
	LWLockRelease(&s->dir_lock);
}

uint32
sift_fc_dir_next_seg_id(uint64 hash)
{
	SiftFcShm  *s = fc_shm_get();
	uint8		id;
	uint32		seg = 1;

	if (s == NULL)
		return 1;
	LWLockAcquire(&s->dir_lock, LW_EXCLUSIVE);
	id = fc_dir_id_find(s, hash);
	if (id != UINT8_MAX)
	{
		if (s->dirs[id].next_seg_id == 0)
			s->dirs[id].next_seg_id = 1;
		seg = s->dirs[id].next_seg_id++;
	}
	LWLockRelease(&s->dir_lock);
	return seg;
}

static void
fill_evicted(const SiftFcShm *s, const FcSlot *e, SiftFcEvicted *out)
{
	out->hash_hi = e->hash_hi;
	out->hash_lo = e->hash_lo;
	out->idx = e->idx;
	out->bytes = e->bytes;
	out->seg_id = e->seg_id;
	if (e->dir_id < FC_DIR_COUNT && s->dirs[e->dir_id].in_use)
		snprintf(out->dir, sizeof(out->dir), "%s", s->dirs[e->dir_id].path);
	else
		out->dir[0] = '\0';
}

static inline uint64
fc_key_hash(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx)
{
	return sift_fmix64(dir_hash ^ hi ^ sift_fmix64(lo + idx));
}

static inline uint32
fc_shard_of(uint64 h)
{
	return (uint32) ((h >> 32) & (FC_SHARDS - 1));
}

static inline uint32
fc_home_of(uint64 h)
{
	return (uint32) (h & (FC_SLOTS_PER_SHARD - 1));
}

static int
shard_find_locked(const FcShard *sh, uint64 h, uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx,
				  bool match_evicting, int *first_free)
{
	uint32		home = fc_home_of(h);

	if (first_free != NULL)
		*first_free = -1;
	for (uint32 probe = 0; probe < FC_SLOTS_PER_SHARD; probe++)
	{
		uint32		pos = (home + probe) & (FC_SLOTS_PER_SHARD - 1);
		const FcSlot *e = &sh->slots[pos];

		if (e->state == SIFT_FC_EMPTY)
		{
			if (first_free != NULL && *first_free < 0)
				*first_free = (int) pos;
			return -1;
		}
		if (e->state == SIFT_FC_TOMB)
		{
			if (first_free != NULL && *first_free < 0)
				*first_free = (int) pos;
			continue;
		}
		if (e->dir_hash == dir_hash && e->hash_hi == hi && e->hash_lo == lo && e->idx == idx &&
			(e->state == SIFT_FC_LIVE || match_evicting))
			return (int) pos;
	}
	return -1;
}

bool
sift_fc_shm_pin_loc(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx, SiftFcLoc *loc_out)
{
	SiftFcShm  *s = fc_shm_get();
	uint64		h;
	FcShard    *sh;
	int			pos;

	if (s == NULL)
		return false;
	h = fc_key_hash(dir_hash, hi, lo, idx);
	sh = &s->shards[fc_shard_of(h)];
	LWLockAcquire(&sh->lock, LW_EXCLUSIVE);
	pos = shard_find_locked(sh, h, dir_hash, hi, lo, idx, false, NULL);
	if (pos >= 0)
	{
		FcSlot	   *e = &sh->slots[pos];

		e->tick = ++sh->clock;
		pg_atomic_fetch_add_u32(&e->refcount, 1);
		if (loc_out != NULL)
		{
			loc_out->bytes = e->bytes;
			loc_out->seg_id = e->seg_id;
			loc_out->seg_off = e->seg_off;
			loc_out->payload_crc = e->payload_crc;
		}
		LWLockRelease(&sh->lock);
		return true;
	}
	LWLockRelease(&sh->lock);
	return false;
}

bool
sift_fc_shm_pin(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx, uint32 *bytes_out)
{
	SiftFcLoc	loc;

	if (!sift_fc_shm_pin_loc(dir_hash, hi, lo, idx, &loc))
		return false;
	if (bytes_out != NULL)
		*bytes_out = loc.bytes;
	return true;
}

bool
sift_fc_shm_unpin(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx, SiftFcEvicted *unlink_out)
{
	SiftFcShm  *s = fc_shm_get();
	uint64		h;
	FcShard    *sh;
	int			pos;
	bool		do_unlink = false;

	if (s == NULL)
		return false;
	h = fc_key_hash(dir_hash, hi, lo, idx);
	sh = &s->shards[fc_shard_of(h)];
	LWLockAcquire(&sh->lock, LW_EXCLUSIVE);
	pos = shard_find_locked(sh, h, dir_hash, hi, lo, idx, true, NULL);
	if (pos >= 0)
	{
		FcSlot	   *e = &sh->slots[pos];
		uint32		prev = pg_atomic_read_u32(&e->refcount);

		if (prev > 0)
			prev = pg_atomic_fetch_sub_u32(&e->refcount, 1);
		if (prev <= 1 && e->state == SIFT_FC_EVICTING)
		{
			if (unlink_out != NULL)
				fill_evicted(s, e, unlink_out);
			e->state = SIFT_FC_TOMB;
			do_unlink = true;
		}
	}
	LWLockRelease(&sh->lock);
	return do_unlink;
}

static bool
evict_slot_locked(SiftFcShm *s, FcShard *sh, int vic, SiftFcEvicted *evicted, int *nev, int max_evicted)
{
	FcSlot	   *e = &sh->slots[vic];

	pg_atomic_fetch_add_u64(&s->cache_gen, 1);
	sh->total_bytes -= (uint64) e->bytes + SIFT_FC_TRAILER_LEN;
	sh->total_entries--;
	if (pg_atomic_read_u32(&e->refcount) == 0)
	{
		if (evicted != NULL && *nev < max_evicted)
			fill_evicted(s, e, &evicted[(*nev)++]);
		e->state = SIFT_FC_TOMB;
		return true;
	}
	e->state = SIFT_FC_EVICTING;
	return false;
}

static uint64
shard_dir_bytes_locked(const FcShard *sh, uint64 dir_hash, int *oldest_pos)
{
	uint64		bytes = 0;
	uint64		min_tick = UINT64_MAX;
	int			old = -1;

	for (int i = 0; i < FC_SLOTS_PER_SHARD; i++)
	{
		const FcSlot *e = &sh->slots[i];

		if (e->state == SIFT_FC_LIVE && e->dir_hash == dir_hash)
		{
			bytes += (uint64) e->bytes + SIFT_FC_TRAILER_LEN;
			if (e->tick < min_tick)
			{
				min_tick = e->tick;
				old = i;
			}
		}
	}
	if (oldest_pos != NULL)
		*oldest_pos = old;
	return bytes;
}

int
sift_fc_shm_insert_loc(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx, const SiftFcLoc *loc,
					   uint64 budget_bytes, SiftFcEvicted *evicted, int max_evicted)
{
	SiftFcShm  *s = fc_shm_get();
	uint64		h;
	FcShard    *sh;
	uint8		dir_id;
	uint64		shard_budget;
	int			pos,
				free_pos = -1,
				nev = 0;

	if (s == NULL)
		return 0;
	dir_id = fc_dir_id_find(s, dir_hash);
	h = fc_key_hash(dir_hash, hi, lo, idx);
	sh = &s->shards[fc_shard_of(h)];
	shard_budget = Max((uint64) loc->bytes + SIFT_FC_TRAILER_LEN, budget_bytes / FC_SHARDS);

	LWLockAcquire(&sh->lock, LW_EXCLUSIVE);
	pos = shard_find_locked(sh, h, dir_hash, hi, lo, idx, false, &free_pos);
	if (pos >= 0)
	{
		FcSlot	   *e = &sh->slots[pos];

		e->tick = ++sh->clock;
		if (loc->seg_id > 0)
		{
			e->seg_id = loc->seg_id;
			e->seg_off = loc->seg_off;
			e->payload_crc = loc->payload_crc;
		}
		LWLockRelease(&sh->lock);
		return 0;
	}
	/* Evict oldest unpinned live slot in this shard when occupancy >= 75% or no free slot */
	if (free_pos < 0 || sh->total_entries * 4 >= FC_SLOTS_PER_SHARD * 3)
	{
		uint64		min_t = UINT64_MAX;
		int			vic = -1;

		for (int i = 0; i < FC_SLOTS_PER_SHARD; i++)
			if (sh->slots[i].state == SIFT_FC_LIVE && sh->slots[i].tick < min_t)
			{
				min_t = sh->slots[i].tick;
				vic = i;
			}
		if (vic >= 0 && evict_slot_locked(s, sh, vic, evicted, &nev, max_evicted) && free_pos < 0)
			free_pos = vic;
	}
	if (free_pos >= 0)
	{
		FcSlot	   *e = &sh->slots[free_pos];

		e->dir_hash = dir_hash;
		e->hash_hi = hi;
		e->hash_lo = lo;
		e->idx = idx;
		e->bytes = loc->bytes;
		e->seg_id = loc->seg_id;
		e->seg_off = loc->seg_off;
		e->payload_crc = loc->payload_crc;
		e->tick = ++sh->clock;
		pg_atomic_write_u32(&e->refcount, 0);
		e->state = SIFT_FC_LIVE;
		e->dir_id = dir_id;
		sh->total_entries++;
		sh->total_bytes += (uint64) loc->bytes + SIFT_FC_TRAILER_LEN;
		pg_atomic_fetch_add_u64(&s->cache_gen, 1);
	}
	/* Enforce per-directory byte budget within this shard via LRU eviction */
	while (nev < max_evicted)
	{
		int			old = -1;
		uint64		used = shard_dir_bytes_locked(sh, dir_hash, &old);

		if (used <= shard_budget || old < 0)
			break;
		if (old == free_pos)
			break;
		(void) evict_slot_locked(s, sh, old, evicted, &nev, max_evicted);
	}
	LWLockRelease(&sh->lock);
	return nev;
}

int
sift_fc_shm_insert(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx, uint32 bytes,
				   uint64 budget_bytes, SiftFcEvicted *evicted, int max_evicted)
{
	SiftFcLoc	loc = {.bytes = bytes,.seg_id = 0,.seg_off = 0,.payload_crc = 0};

	return sift_fc_shm_insert_loc(dir_hash, hi, lo, idx, &loc, budget_bytes, evicted, max_evicted);
}

bool
sift_fc_shm_remove(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx)
{
	SiftFcShm  *s = fc_shm_get();
	uint64		h;
	FcShard    *sh;
	int			pos;
	bool		unlink_now = true;

	if (s == NULL)
		return true;
	h = fc_key_hash(dir_hash, hi, lo, idx);
	sh = &s->shards[fc_shard_of(h)];
	LWLockAcquire(&sh->lock, LW_EXCLUSIVE);
	pos = shard_find_locked(sh, h, dir_hash, hi, lo, idx, false, NULL);
	if (pos >= 0)
	{
		FcSlot	   *e = &sh->slots[pos];

		pg_atomic_fetch_add_u64(&s->cache_gen, 1);
		sh->total_bytes -= (uint64) e->bytes + SIFT_FC_TRAILER_LEN;
		sh->total_entries--;
		if (pg_atomic_read_u32(&e->refcount) == 0)
			e->state = SIFT_FC_TOMB;
		else
		{
			e->state = SIFT_FC_EVICTING;
			unlink_now = false;
		}
	}
	LWLockRelease(&sh->lock);
	return unlink_now;
}

void
sift_fc_shm_remove_seg(uint64 dir_hash, uint32 seg_id)
{
	SiftFcShm  *s = fc_shm_get();

	if (s == NULL || seg_id == 0)
		return;
	for (int si = 0; si < FC_SHARDS; si++)
	{
		FcShard    *sh = &s->shards[si];

		LWLockAcquire(&sh->lock, LW_EXCLUSIVE);
		for (int i = 0; i < FC_SLOTS_PER_SHARD; i++)
		{
			FcSlot	   *e = &sh->slots[i];

			if (e->state == SIFT_FC_LIVE && e->dir_hash == dir_hash && e->seg_id == seg_id)
			{
				pg_atomic_fetch_add_u64(&s->cache_gen, 1);
				sh->total_bytes -= (uint64) e->bytes + SIFT_FC_TRAILER_LEN;
				sh->total_entries--;
				if (pg_atomic_read_u32(&e->refcount) == 0)
					e->state = SIFT_FC_TOMB;
				else
					e->state = SIFT_FC_EVICTING;
			}
		}
		LWLockRelease(&sh->lock);
	}
}

static bool
fc_tmp_file_is_dead(const char *name)
{
	const char *at = strstr(name, ".tmp.");
	long		pid = at != NULL ? strtol(at + 5, NULL, 10) : 0;

	return pid <= 0 || (kill((pid_t) pid, 0) != 0 && errno == ESRCH);
}

void
sift_fc_sweep_dead_tmp_files(const char *dir)
{
	DIR		   *root = AllocateDir(dir);
	struct dirent *rde;

	if (root == NULL)
		return;
	if (flock(dirfd(root), LOCK_EX | LOCK_NB) == 0)
	{
		while ((rde = ReadDir(root, dir)) != NULL)
		{
			char		sdir[SIFT_FC_DIR_CAP + 8];
			DIR		   *sd;
			struct dirent *de;

			CHECK_FOR_INTERRUPTS();
			if (strlen(rde->d_name) != 2 || strspn(rde->d_name, "0123456789abcdef") != 2)
				continue;
			snprintf(sdir, sizeof(sdir), "%s/%s", dir, rde->d_name);
			if ((sd = AllocateDir(sdir)) == NULL)
				continue;
			while ((de = ReadDir(sd, sdir)) != NULL)
			{
				CHECK_FOR_INTERRUPTS();
				if (strstr(de->d_name, ".tmp.") != NULL && fc_tmp_file_is_dead(de->d_name))
				{
					char		path[600];

					snprintf(path, sizeof(path), "%s/%s", sdir, de->d_name);
					unlink(path);
				}
			}
			FreeDir(sd);
		}
	}
	FreeDir(root);
}

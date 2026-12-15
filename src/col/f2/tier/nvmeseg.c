/*
 * col/f2/tier/nvmeseg.c - Bounded multi-64 KiB persistent local NVMe cache segments
 * with CRC32C-protected segment indexes and single-owner incremental restart recovery.
 */
#include "core/host.h"

#include <dirent.h>
#include <fcntl.h>
#include <signal.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <unistd.h>

#include "miscadmin.h"
#include "storage/fd.h"

#include "col/f2/tier/nvmeseg.h"

#define NVME_SEG_MAX_ENTRIES	4096U
#define NVME_SEG_MIN_BYTES		(UINT32_C(2) * SIFT_NVME_SEG_UNIT)
#define NVME_SEG_MAX_BYTES		(UINT32_C(16) << 20)

static bool
pwrite_all(int fd, const void *buf, size_t n, off_t off)
{
	const char *p = (const char *) buf;
	size_t		done = 0;

	while (done < n)
	{
		ssize_t		w = pwrite(fd, p + done, n - done, off + (off_t) done);

		if (w < 0 && errno == EINTR)
			continue;
		if (w <= 0)
			return false;
		done += (size_t) w;
	}
	return true;
}

static uint32
hdr_crc(const SiftNvmeSegHeader *h)
{
	SiftNvmeSegHeader copy = *h;

	copy.hdr_crc32c = 0;
	return sift_tier_crc32c_extend(0, &copy, sizeof(copy));
}

static uint32
ftr_crc(const SiftNvmeSegFooter *f)
{
	SiftNvmeSegFooter copy = *f;

	copy.footer_crc32c = 0;
	return sift_tier_crc32c_extend(0, &copy, sizeof(copy));
}

void
sift_nvme_seg_path(const char *dir, uint32 seg_id, char *out, size_t cap)
{
	snprintf(out, cap, "%s/seg-%08x.nvme", dir, seg_id);
}

static uint32
seg_target_bytes(uint64 budget)
{
	uint64		raw = budget / 64;
	uint32		clamped;

	if (raw < NVME_SEG_MIN_BYTES)
		clamped = NVME_SEG_MIN_BYTES;
	else if (raw > NVME_SEG_MAX_BYTES)
		clamped = NVME_SEG_MAX_BYTES;
	else
		clamped = (uint32) raw;
	return (clamped / SIFT_NVME_SEG_UNIT) * SIFT_NVME_SEG_UNIT;
}

static bool
parse_seg_name(const char *name, uint32 *seg_id_out)
{
	unsigned	id = 0;
	int			len = 0;

	if (sscanf(name, "seg-%8x.nvme%n", &id, &len) == 1 && name[len] == '\0' && id > 0)
	{
		*seg_id_out = (uint32) id;
		return true;
	}
	return false;
}

static bool
nvme_tmp_is_dead(const char *name)
{
	const char *at = strstr(name, ".tmp.");
	long		pid;

	if (at == NULL)
		return false;
	pid = strtol(at + 5, NULL, 10);
	return pid <= 0 || (kill((pid_t) pid, 0) != 0 && errno == ESRCH);
}

typedef struct SegInfo
{
	uint32		seg_id;
	uint64		file_bytes;
} SegInfo;

static int
seg_info_cmp(const void *a, const void *b)
{
	uint32		x = ((const SegInfo *) a)->seg_id;
	uint32		y = ((const SegInfo *) b)->seg_id;

	return x < y ? -1 : x > y;
}

static int
list_segments(const char *dir, SegInfo **out)
{
	DIR		   *d = AllocateDir(dir);
	struct dirent *de;
	SegInfo    *list = NULL;
	int			n = 0,
				cap = 0;

	*out = NULL;
	if (d == NULL)
		return 0;
	while ((de = ReadDir(d, dir)) != NULL)
	{
		char		path[600];
		uint32		sid = 0;
		struct stat st;

		CHECK_FOR_INTERRUPTS();
		if (!sift_tier_join_path(path, sizeof(path), dir, de->d_name))
			continue;
		if (strstr(de->d_name, ".tmp.") != NULL)
		{
			if (nvme_tmp_is_dead(de->d_name))
				unlink(path);
			continue;
		}
		if (!parse_seg_name(de->d_name, &sid))
			continue;
		if (stat(path, &st) != 0 || !S_ISREG(st.st_mode))
			continue;
		if (n == cap)
		{
			int			max_cap = (int) (MaxAllocSize / sizeof(SegInfo));

			cap = cap ? Min(cap * 2, max_cap) : 32;
			list = list ? repalloc(list, (Size) cap * sizeof(SegInfo)) : palloc((Size) cap * sizeof(SegInfo));
		}
		list[n++] = (SegInfo) {.seg_id = sid,.file_bytes = (uint64) st.st_size};
	}
	FreeDir(d);
	if (n > 1)
		qsort(list, n, sizeof(SegInfo), seg_info_cmp);
	*out = list;
	return n;
}

static bool
load_seg_index(int fd, uint32 expect_seg_id, SiftNvmeSegHeader *hdr_out,
			   SiftNvmeSegEntry **entries_out)
{
	struct stat st;
	SiftNvmeSegHeader hdr;
	SiftNvmeSegFooter ftr;
	size_t		idx_bytes;
	SiftNvmeSegEntry *entries = NULL;

	*entries_out = NULL;
	if (fstat(fd, &st) != 0)
		return false;
	if (st.st_size < (off_t) (sizeof(hdr) + sizeof(ftr)))
		return false;
	if (sift_tier_pread_all(fd, &hdr, sizeof(hdr), 0) != (ssize_t) sizeof(hdr))
		return false;
	if (hdr.magic != SIFT_NVME_SEG_MAGIC || hdr.version != SIFT_NVME_SEG_VERSION ||
		hdr.hdr_size != sizeof(hdr) || hdr.seg_id != expect_seg_id ||
		hdr.hdr_crc32c != hdr_crc(&hdr))
		return false;
	if (hdr.data_end < sizeof(hdr) || hdr.index_off != hdr.data_end ||
		hdr.index_count > NVME_SEG_MAX_ENTRIES)
		return false;
	idx_bytes = (size_t) hdr.index_count * sizeof(SiftNvmeSegEntry);
	if ((uint64) st.st_size < hdr.index_off + idx_bytes + sizeof(ftr))
		return false;
	if (sift_tier_pread_all(fd, &ftr, sizeof(ftr), (off_t) (hdr.index_off + idx_bytes)) != (ssize_t) sizeof(ftr))
		return false;
	if (ftr.magic != SIFT_NVME_FTR_MAGIC || ftr.seg_id != hdr.seg_id ||
		ftr.index_off != hdr.index_off || ftr.index_count != hdr.index_count ||
		ftr.index_crc32c != hdr.index_crc32c || ftr.footer_crc32c != ftr_crc(&ftr))
		return false;
	if (hdr.index_count > 0)
	{
		entries = palloc(idx_bytes);
		if (sift_tier_pread_all(fd, entries, idx_bytes, (off_t) hdr.index_off) != (ssize_t) idx_bytes ||
			sift_tier_crc32c_extend(0, entries, idx_bytes) != hdr.index_crc32c)
		{
			pfree(entries);
			return false;
		}
	}
	*hdr_out = hdr;
	*entries_out = entries;
	return true;
}

static void
enforce_seg_budget_locked(SiftTierCache *c, uint32 keep_seg_id)
{
	SegInfo    *segs = NULL;
	int			n = list_segments(c->dir, &segs);
	uint64		total = 0;

	for (int i = 0; i < n; i++)
		total += segs[i].file_bytes;
	for (int i = 0; i < n && total > c->budget; i++)
	{
		char		path[600];

		if (segs[i].seg_id == keep_seg_id)
			continue;
		sift_nvme_seg_path(c->dir, segs[i].seg_id, path, sizeof(path));
		if (unlink(path) == 0)
		{
			total = total > segs[i].file_bytes ? total - segs[i].file_bytes : 0;
			if (c->use_shm)
				sift_fc_shm_remove_seg(c->dir_hash, segs[i].seg_id);
			c->st.evictions++;
		}
	}
	if (segs != NULL)
		pfree(segs);
}

bool
sift_nvme_store_chunk(SiftTierCache *c, uint64 hi, uint64 lo, uint32 idx,
					  const char *payload, uint32 bytes, SiftFcLoc *loc_out)
{
	DIR		   *root;
	uint32		target = seg_target_bytes(c->budget);
	uint32		seg_id;
	uint32		rec_off = sizeof(SiftNvmeSegHeader);
	uint32		crc = sift_tier_crc32c_extend(0, payload, bytes);
	ChunkTrailer trailer = {.crc32c = crc,.magic = CHUNK_MAGIC};
	SiftNvmeSegHeader hdr;
	SiftNvmeSegFooter ftr;
	SiftNvmeSegEntry *entries = NULL;
	uint32		nentries = 0;
	char		path[600];
	int			fd = -1;
	bool		ok = false;

	root = AllocateDir(c->dir);
	if (root == NULL)
		return false;
	if (flock(dirfd(root), LOCK_EX) != 0)
	{
		FreeDir(root);
		return false;
	}

	seg_id = c->use_shm ? sift_fc_dir_get_active_seg(c->dir_hash) : c->nvme_active_seg;
	if (seg_id > 0)
	{
		sift_nvme_seg_path(c->dir, seg_id, path, sizeof(path));
		fd = open(path, O_RDWR | O_CLOEXEC);
		if (fd >= 0)
		{
			if (load_seg_index(fd, seg_id, &hdr, &entries))
			{
				uint64		need = hdr.data_end + bytes + sizeof(ChunkTrailer) +
					(uint64) (hdr.index_count + 1) * sizeof(SiftNvmeSegEntry) + sizeof(SiftNvmeSegFooter);

				if (hdr.index_count < NVME_SEG_MAX_ENTRIES && (need <= target || hdr.index_count == 0))
				{
					nentries = hdr.index_count;
					rec_off = (uint32) hdr.data_end;
				}
				else
				{
					if (entries != NULL)
					{
						pfree(entries);
						entries = NULL;
					}
					close(fd);
					fd = -1;
					seg_id = 0;
				}
			}
			else
			{
				close(fd);
				fd = -1;
				unlink(path);
				seg_id = 0;
			}
		}
		else
			seg_id = 0;
	}

	if (fd < 0)
	{
		seg_id = c->use_shm ? sift_fc_dir_next_seg_id(c->dir_hash) : ++c->nvme_next_seg;
		sift_nvme_seg_path(c->dir, seg_id, path, sizeof(path));
		fd = open(path, O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
		if (fd < 0)
			goto out_unlock;
		memset(&hdr, 0, sizeof(hdr));
		hdr.magic = SIFT_NVME_SEG_MAGIC;
		hdr.version = SIFT_NVME_SEG_VERSION;
		hdr.hdr_size = sizeof(hdr);
		hdr.seg_id = seg_id;
		hdr.data_end = sizeof(hdr);
		rec_off = sizeof(hdr);
		nentries = 0;
	}

	{
		SiftNvmeSegEntry *next;

		/* check-memory: allow bounded by NVME_SEG_MAX_ENTRIES */
		next = palloc_array(SiftNvmeSegEntry, nentries + 1);
		if (entries != NULL)
		{
			if (nentries > 0)
				memcpy(next, entries, (size_t) nentries * sizeof(SiftNvmeSegEntry));
			pfree(entries);
		}
		entries = next;
	}
	entries[nentries++] = (SiftNvmeSegEntry) {
		.hash_hi = hi,
		.hash_lo = lo,
		.idx = idx,
		.off = rec_off,
		.bytes = bytes,
		.payload_crc32c = crc,
		.pad = 0
	};

	hdr.data_end = (uint64) rec_off + bytes + sizeof(ChunkTrailer);
	hdr.index_off = hdr.data_end;
	hdr.index_count = nentries;
	hdr.index_crc32c = sift_tier_crc32c_extend(0, entries, (size_t) nentries * sizeof(SiftNvmeSegEntry));
	hdr.total_payload_bytes += bytes;
	hdr.hdr_crc32c = hdr_crc(&hdr);

	memset(&ftr, 0, sizeof(ftr));
	ftr.magic = SIFT_NVME_FTR_MAGIC;
	ftr.seg_id = seg_id;
	ftr.index_off = hdr.index_off;
	ftr.index_count = hdr.index_count;
	ftr.index_crc32c = hdr.index_crc32c;
	ftr.footer_crc32c = ftr_crc(&ftr);

	ok = pwrite_all(fd, payload, bytes, (off_t) rec_off) &&
		pwrite_all(fd, &trailer, sizeof(trailer), (off_t) (rec_off + bytes)) &&
		pwrite_all(fd, entries, (size_t) nentries * sizeof(SiftNvmeSegEntry), (off_t) hdr.index_off) &&
		pwrite_all(fd, &ftr, sizeof(ftr), (off_t) (hdr.index_off + (uint64) nentries * sizeof(SiftNvmeSegEntry))) &&
		pwrite_all(fd, &hdr, sizeof(hdr), 0);

	close(fd);
	if (entries != NULL)
		pfree(entries);

	if (ok)
	{
		if (c->use_shm)
			sift_fc_dir_set_active_seg(c->dir_hash, seg_id, seg_id + 1);
		c->nvme_active_seg = seg_id;
		if (seg_id >= c->nvme_next_seg)
			c->nvme_next_seg = seg_id;
		enforce_seg_budget_locked(c, seg_id);
		if (loc_out != NULL)
		{
			loc_out->bytes = bytes;
			loc_out->seg_id = seg_id;
			loc_out->seg_off = rec_off;
			loc_out->payload_crc = crc;
		}
	}

out_unlock:
	FreeDir(root);
	return ok;
}

bool
sift_nvme_read_chunk(SiftTierCache *c, const SiftFcLoc *loc,
					 uint32 from, uint32 n, char *dst, char **scratch)
{
	char		path[600];
	int			fd;
	ChunkTrailer trailer;
	bool		ok = false;

	if (loc->seg_id == 0 || from + n > loc->bytes)
		return false;
	if (!AcquireExternalFD())
		return false;
	sift_nvme_seg_path(c->dir, loc->seg_id, path, sizeof(path));
	fd = open(path, O_RDONLY | O_CLOEXEC);
	if (fd < 0)
	{
		ReleaseExternalFD();
		return false;
	}
	if (*scratch == NULL &&
		(*scratch = MemoryContextAllocExtended(CurrentMemoryContext, c->chunk_bytes, MCXT_ALLOC_NO_OOM)) == NULL)
	{
		close(fd);
		ReleaseExternalFD();
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory")));
	}
	if (sift_tier_pread_all(fd, *scratch, loc->bytes, (off_t) loc->seg_off) == (ssize_t) loc->bytes &&
		sift_tier_pread_all(fd, &trailer, sizeof(trailer), (off_t) (loc->seg_off + loc->bytes)) == (ssize_t) sizeof(trailer) &&
		trailer.magic == CHUNK_MAGIC &&
		trailer.crc32c == loc->payload_crc &&
		sift_tier_crc32c_extend(0, *scratch, loc->bytes) == loc->payload_crc)
	{
		memcpy(dst, *scratch + from, n);
		ok = true;
	}
	close(fd);
	ReleaseExternalFD();
	return ok;
}

bool
sift_nvme_recover_incremental(SiftTierCache *c, SiftTierErr *err)
{
	DIR		   *volatile root = AllocateDir(c->dir);
	uint32		last_seg_id = 0;
	bool		volatile claimed = false;
	bool		volatile finished = false;

	if (root == NULL || flock(dirfd(root), LOCK_EX) != 0)
	{
		sift_tier_fail(err, SIFT_TIER_E_IO, "locking the cache directory %s: %m", c->dir);
		if (root != NULL)
			FreeDir(root);
		return false;
	}
	if (sift_fc_directory_ready(c->dir_hash, false))
	{
		FreeDir(root);
		return true;
	}
	claimed = sift_fc_recover_begin(c->dir_hash, &last_seg_id);
	if (!claimed)
	{
		FreeDir(root);
		return true;
	}

	PG_TRY();
	{
		SegInfo    *segs = NULL;
		int			n = list_segments(c->dir, &segs);
		uint32		max_seg = last_seg_id;

		for (int i = 0; i < n; i++)
		{
			char		path[600];
			int			fd;
			SiftNvmeSegHeader hdr;
			SiftNvmeSegEntry *entries = NULL;

			CHECK_FOR_INTERRUPTS();
			if (segs[i].seg_id > max_seg)
				max_seg = segs[i].seg_id;
			if (segs[i].seg_id <= last_seg_id)
				continue;

			sift_nvme_seg_path(c->dir, segs[i].seg_id, path, sizeof(path));
			fd = open(path, O_RDONLY | O_CLOEXEC);
			if (fd < 0)
				continue;
			if (!load_seg_index(fd, segs[i].seg_id, &hdr, &entries))
			{
				close(fd);
				unlink(path);
				sift_fc_recover_advance(c->dir_hash, segs[i].seg_id, max_seg + 1);
				continue;
			}
			close(fd);
			for (uint32 j = 0; j < hdr.index_count; j++)
			{
				SiftFcLoc	loc = {
					.bytes = entries[j].bytes,
					.seg_id = segs[i].seg_id,
					.seg_off = entries[j].off,
					.payload_crc = entries[j].payload_crc32c
				};

				(void) sift_fc_shm_insert_loc(c->dir_hash, entries[j].hash_hi, entries[j].hash_lo,
											  entries[j].idx, &loc, c->budget, NULL, 0);
			}
			if (entries != NULL)
				pfree(entries);
			sift_fc_recover_advance(c->dir_hash, segs[i].seg_id, max_seg + 1);
		}
		if (segs != NULL)
			pfree(segs);
		enforce_seg_budget_locked(c, 0);
		if (max_seg > 0)
			sift_fc_dir_set_active_seg(c->dir_hash, 0, max_seg + 1);
		finished = true;
	}
	PG_FINALLY();
	{
		sift_fc_recover_end(c->dir_hash, finished);
		FreeDir(root);
	}
	PG_END_TRY();
	return true;
}

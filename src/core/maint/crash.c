#include "postgres.h"

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

#include "miscadmin.h"
#include "storage/proc.h"
#include "utils/timestamp.h"

#include "core/damage.h"
#include "core/maint/crash.h"

#define SIFT_MAINT_CRASH_DIR			"pg_sift/maint_crash"
#define SIFT_MAINT_CRASH_LIMIT			3

#ifdef SIFT_TESTING
extern char *sift_test_maint_crash;
char	   *sift_test_maint_crash = "";
#endif

static void
crash_mkdir_one(const char *path)
{
	if (mkdir(path, 0700) != 0 && errno != EEXIST)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: could not create directory \"%s\": %m", path)));
}

static void
crash_dir_ensure(void)
{
	char		dir[MAXPGPATH];

	snprintf(dir, sizeof(dir), "%s/pg_sift", DataDir);
	crash_mkdir_one(dir);
	snprintf(dir, sizeof(dir), "%s/%s", DataDir, SIFT_MAINT_CRASH_DIR);
	crash_mkdir_one(dir);
}

static void
crash_unlink_file(const char *path)
{
	if (unlink(path) != 0 && errno != ENOENT)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: could not remove file \"%s\": %m", path)));
}

static void
crash_marker_path(char *buf, size_t sz, int worker)
{
	snprintf(buf, sz, "%s/%s/run_%d", DataDir, SIFT_MAINT_CRASH_DIR, worker);
}

static void
crash_count_path(char *buf, size_t sz, Oid db, Oid rel, uint8 kind)
{
	snprintf(buf, sz, "%s/%s/cnt_%u_%u_%u", DataDir, SIFT_MAINT_CRASH_DIR,
			 (unsigned) db, (unsigned) rel, (unsigned) kind);
}

static void
crash_write_file_atomic(const char *path, const char *line, int len, const char *label)
{
	char		tmp[MAXPGPATH];
	int			fd;

	snprintf(tmp, sizeof(tmp), "%s.tmp.%d", path, (int) getpid());
	fd = open(tmp, O_WRONLY | O_CREAT | O_TRUNC, 0600);
	if (fd < 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: could not create %s \"%s\": %m", label, tmp)));
	if (write(fd, line, (size_t) len) != (ssize_t) len)
	{
		int			saved = errno;

		close(fd);
		crash_unlink_file(tmp);
		errno = saved;
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: could not write %s \"%s\": %m", label, tmp)));
	}
	if (close(fd) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: could not close %s \"%s\": %m", label, tmp)));
	if (rename(tmp, path) != 0)
	{
		int			saved = errno;

		crash_unlink_file(tmp);
		errno = saved;
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: could not rename %s \"%s\" to \"%s\": %m", label, tmp, path)));
	}
}

static DIR *
crash_open_dir(char *dirpath, size_t sz)
{
	DIR		   *d;

	snprintf(dirpath, sz, "%s/%s", DataDir, SIFT_MAINT_CRASH_DIR);
	d = opendir(dirpath);
	if (d == NULL && errno != ENOENT)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: could not open directory \"%s\": %m", dirpath)));
	return d;
}

static uint32
crash_count_read(Oid db, Oid rel, uint8 kind)
{
	char		path[MAXPGPATH];
	char		buf[32];
	int			fd;
	ssize_t		n;
	unsigned	val = 0;

	crash_count_path(path, sizeof(path), db, rel, kind);
	fd = open(path, O_RDONLY);
	if (fd < 0)
	{
		if (errno == ENOENT)
			return 0;
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: could not open crash counter \"%s\": %m", path)));
	}
	n = read(fd, buf, sizeof(buf) - 1);
	if (n < 0)
	{
		int			saved = errno;

		close(fd);
		errno = saved;
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: could not read crash counter \"%s\": %m", path)));
	}
	close(fd);
	buf[n] = '\0';
	if (sscanf(buf, "%u", &val) != 1)
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift: malformed crash counter \"%s\"", path));
	return (uint32) val;
}

static void
crash_count_write(Oid db, Oid rel, uint8 kind, uint32 count)
{
	char		path[MAXPGPATH];
	char		line[32];
	int			len;

	crash_dir_ensure();
	crash_count_path(path, sizeof(path), db, rel, kind);
	len = snprintf(line, sizeof(line), "%u\n", (unsigned) count);
	crash_write_file_atomic(path, line, len, "crash counter");
}

void
sift_maint_crash_count_delete(Oid db, Oid rel, uint8 kind)
{
	char		path[MAXPGPATH];

	crash_count_path(path, sizeof(path), db, rel, kind);
	crash_unlink_file(path);
}

void
sift_maint_crash_begin(int worker, const SiftMaintClaim *claim)
{
	char		path[MAXPGPATH];
	char		line[128];
	int			len;

	crash_dir_ensure();
	crash_marker_path(path, sizeof(path), worker);
	len = snprintf(line, sizeof(line), "%u %u %u %d\n",
				   (unsigned) claim->db, (unsigned) claim->rel,
				   (unsigned) claim->kind, (int) MyProcPid);
	crash_write_file_atomic(path, line, len, "crash marker");
}

void
sift_maint_crash_end(int worker)
{
	char		path[MAXPGPATH];

	crash_marker_path(path, sizeof(path), worker);
	crash_unlink_file(path);
}

static void
crash_seed_slot_backoff(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, Oid rel, SiftMaintKind kind, uint32 crashes, TimestampTz now)
{
	int64		backoff = sift_maint_kind_backoff_us(m, kind, crashes);
	SiftMaintReq req = {.db = db,.rel = rel,.kind = kind,.tier = SIFT_MAINT_TIER_DEFAULT};

	(void) sift_maint_enqueue(m, host, &req);
	sift_maint_begin(m);
	for (uint32 i = 0; i < SIFT_MAINT_SLOTS; i++)
	{
		SiftMaintSlot *s = &m->slot[i];

		if (s->state != SIFT_SLOT_FREE && s->db == db && s->rel == rel && s->kind == kind)
		{
			s->failures = crashes;
			s->crashes = crashes;
			s->not_before = now + backoff;
			break;
		}
	}
	sift_maint_end(m);
	ereport(LOG,
			(errmsg("sift: maintenance crash marker found for (db=%u rel=%u kind=%u), backing off for " INT64_FORMAT " ms (crash %u/%u)",
					(unsigned) db, (unsigned) rel, (unsigned) kind,
					backoff / 1000, crashes, SIFT_MAINT_CRASH_LIMIT)));
}

void
sift_maint_crash_reap_leftovers(SiftMaintShmem *m, const SiftMaintHost *host)
{
	char		dirpath[MAXPGPATH];
	DIR		   *d;
	struct dirent *de;
	TimestampTz now = GetCurrentTimestamp();

	if (!IsUnderPostmaster)
		return;
	d = crash_open_dir(dirpath, sizeof(dirpath));
	if (d == NULL)
		return;
	while ((de = readdir(d)) != NULL)
	{
		char		fpath[MAXPGPATH];
		char		buf[128];
		unsigned	db = 0,
					rel = 0,
					kind = 0;
		int			pid = 0;
		int			fd;
		ssize_t		n;
		uint32		crashes;

		if (strncmp(de->d_name, "run_", 4) != 0)
			continue;
		snprintf(fpath, sizeof(fpath), "%s/%s", dirpath, de->d_name);
		fd = open(fpath, O_RDONLY);
		if (fd < 0)
		{
			if (errno == ENOENT)
				continue;
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: could not open crash marker \"%s\": %m", fpath)));
		}
		n = read(fd, buf, sizeof(buf) - 1);
		close(fd);
		crash_unlink_file(fpath);
		if (n <= 0)
			SIFT_DAMAGE_OTHER_DATA(errmsg("sift: malformed crash marker \"%s\"", fpath));
		buf[n] = '\0';
		if (sscanf(buf, "%u %u %u %d", &db, &rel, &kind, &pid) < 3)
			SIFT_DAMAGE_OTHER_DATA(errmsg("sift: malformed crash marker \"%s\"", fpath));
		crashes = crash_count_read((Oid) db, (Oid) rel, (uint8) kind) + 1;
		crash_count_write((Oid) db, (Oid) rel, (uint8) kind, crashes);
		if (crashes >= SIFT_MAINT_CRASH_LIMIT)
		{
			SiftMaintReq qreq = {.db = (Oid) db,.rel = (Oid) rel,.kind = SIFT_MK_QUARANTINE_MARK,.tier = SIFT_MAINT_TIER_DEFAULT};

			(void) sift_maint_enqueue(m, host, &qreq);
			ereport(WARNING,
					(errmsg("sift: maintenance for (db=%u rel=%u kind=%u) crashed the server %u times; scheduling quarantine",
							db, rel, kind, crashes)));
		}
		else
			crash_seed_slot_backoff(m, host, (Oid) db, (Oid) rel, (SiftMaintKind) kind, crashes, now);
	}
	closedir(d);
}

bool
sift_maint_crash_quarantine_reason(Oid db, Oid rel, char *buf, size_t sz)
{
	char		dirpath[MAXPGPATH];
	char		prefix[64];
	DIR		   *d;
	struct dirent *de;
	size_t		plen;
	uint32		max_crashes = 0;

	d = crash_open_dir(dirpath, sizeof(dirpath));
	if (d == NULL)
		return false;
	plen = (size_t) snprintf(prefix, sizeof(prefix), "cnt_%u_%u_", (unsigned) db, (unsigned) rel);
	while ((de = readdir(d)) != NULL)
	{
		unsigned	kind = 0;
		uint32		c;

		if (strncmp(de->d_name, prefix, plen) != 0)
			continue;
		if (sscanf(de->d_name + plen, "%u", &kind) != 1)
			continue;
		c = crash_count_read(db, rel, (uint8) kind);
		if (c > max_crashes)
			max_crashes = c;
	}
	closedir(d);
	if (max_crashes < SIFT_MAINT_CRASH_LIMIT)
		return false;
	snprintf(buf, sz, "maintenance crashed the server %u times", max_crashes);
	return true;
}

void
sift_maint_crash_clear_count(Oid db, Oid rel)
{
	char		dirpath[MAXPGPATH];
	char		prefix[64];
	DIR		   *d;
	struct dirent *de;
	size_t		plen;

	d = crash_open_dir(dirpath, sizeof(dirpath));
	if (d == NULL)
		return;
	plen = (size_t) snprintf(prefix, sizeof(prefix), "cnt_%u_%u_", (unsigned) db, (unsigned) rel);
	while ((de = readdir(d)) != NULL)
	{
		char		fpath[MAXPGPATH];

		if (strncmp(de->d_name, prefix, plen) != 0)
			continue;
		snprintf(fpath, sizeof(fpath), "%s/%s", dirpath, de->d_name);
		crash_unlink_file(fpath);
	}
	closedir(d);
}

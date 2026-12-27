/*
 * col/f1/seg/int.h - shared between the files of the column segment writer and reader (col/f1/seg/seg.c, col/f1/seg_write/seg_write.c, col/f1/seg/maint.c).
 */
#ifndef SIFT_COL_SEG_INT_H
#define SIFT_COL_SEG_INT_H

#include "core/host.h"

#include "col/f1/gorder/gorder.h"
#include "col/f1/point.h"
#include "col/f1/preagg/preagg.h"
#include "col/f1/seg/seg.h"
#include "col/f1/ver.h"
#include "core/f1/live/live.h"
#include "core/ring.h"

#define ULL(x)			((unsigned long long) (x))

/* One leaf of the segment: what sift_cseg_leaf_stats adds up over the zones of its units, and where its sample is (a pair of arrays of LstHeader.nsample entries) */
typedef struct LstLeaf
{
	double		nvals;
	double		nnull;
	double		sum;
	double		span;
	double		nzone;
	double		novf;
	int64		min;
	int64		max;
	uint64		sample_off;		/* from the start of the block, 0: no sample (a leaf that is not an integer scalar) */
	uint32		flags;
	uint32		pad;
} LstLeaf;

typedef struct LstHeader
{
	uint32		magic;
	uint32		ncols;
	uint32		nsb;
	uint32		nsample;		/* units sampled (sift_lst_nsample) */
	uint64		len;			/* the block: this header, ncols LstLeaf, the samples */
} LstHeader;

StaticAssertDecl(sizeof(LstLeaf) == 80 && sizeof(LstHeader) == 24, "the leaf statistics block is a file format");

/* The version section: a header, a SiftColVerUnit per unit, then the vectors of the units that have any (xmin, then cmin) */
typedef struct VersHeader
{
	uint32		magic;
	uint32		version;
	uint32		nsb;
	uint32		flags;
	uint32		min_xid;		/* of the unfrozen rows, in the order of the server's xids */
	uint32		max_xid;
	uint64		blob_bytes;
} VersHeader;

typedef struct VersUnit
{
	uint32		xmin_lo;
	uint32		xmin_hi;
	uint32		cmin_hi;
	uint32		flags;
	uint64		off;			/* of the vectors, from the end of the unit directory */
	uint32		xlen;			/* bytes of the xmin vector; the cmin vector follows */
	uint32		clen;
} VersUnit;

StaticAssertDecl(sizeof(VersHeader) == 32 && sizeof(VersUnit) == 32, "the version section is made of 32 byte records");

#define corrupt(seg, ...) SIFT_SEG_CORRUPT((seg)->index, (seg)->entry.gen, __VA_ARGS__)

/*
 * The pre-aggregates, at the end of the ZONES section (docs/COL-PREAGG.md section 2): a header (magic, version, ncols, nsb, the offset of the
 * cube directory and its blob bytes, the offset of each INT leaf's sums), then per INT leaf the sums of all units as arrays, then the cube
 * directory (u64 offset of each unit's blob, nsb + 1 entries) and the blobs. Offsets are from the start of the header.
 * Version 2 (column format minor 4) adds two entries after the offsets of the sums, the offset of the element directory and its blob bytes,
 * and after the cubes that directory (8-aligned) and the element blobs, laid out like the cubes.
 * Version 3 (column format minor 10) adds two more, the offset of the small-set summaries and their bytes (0: none): a SetsHeader, a SetsLeaf per
 * leaf that has them, then per leaf a directory of nsb + 1 offsets and the blobs, laid out like the cubes (offsets from the start of the header).
 */
typedef struct PaggHeader
{
	uint32		magic;
	uint32		version;
	uint32		ncols;
	uint32		nsb;
	uint64		cubedir_off;			/* 0: no cube in any unit */
	uint64		cube_bytes;
	uint64		lagg_off[FLEXIBLE_ARRAY_MEMBER];	/* [ncols], 0: the leaf has none */
} PaggHeader;

typedef struct SetsHeader
{
	uint32		magic;
	uint32		version;		/* 1 */
	uint32		nleaves;
	uint32		nsb;
} SetsHeader;

typedef struct SetsLeaf
{
	uint32		leaf;			/* ascending */
	uint32		flags;			/* SETS_EXACT, SETS_BLOOM: the kinds of blob some unit has (a hint: a test no filter can answer reads no blob of a leaf with only filters) */
	uint64		dir_off;		/* the leaf's directory, from the start of the pre-aggregates, 8-aligned */
	uint64		bytes;			/* the blobs after it */
} SetsLeaf;

StaticAssertDecl(sizeof(SetsHeader) == 16 && sizeof(SetsLeaf) == 24, "the small-set section is made of 16 and 24 byte records");

typedef struct SuperHeader
{
	uint32		magic;
	uint32		fan;
	uint32		nsu;					/* groups: ceil(nsb / fan) */
	uint32		nleaf;					/* INT leaves of the schema */
	uint64		cubedir_off;			/* 0: no group has a cube */
	uint64		cube_bytes;
} SuperHeader;

StaticAssertDecl(sizeof(SuperHeader) == 32, "the superunit header is 32 bytes");

typedef SetsLeaf RunsLeaf;

typedef struct ZoneArrays
{
	const int64 *min;
	const int64 *max;
	const int64 *sum;
	const uint32 *nnull;
	const uint32 *nvals;
	const uint32 *flags;
	const uint64 (*set)[4];
	const int64 *wmin;			/* per word of 64 units: the smallest minimum and the largest maximum (NULL: not made, a text leaf or a short segment) */
	const int64 *wmax;
	const uint64 *wbad;			/* the words with an overflow or inline unit */
	bool		any_ovf;		/* some unit flags SIFT_COLZ_OVERFLOW */
	bool		any_inl;		/* some unit flags SIFT_COLZ_INLINE: its min and max are prefix keys, not codes */
} ZoneArrays;

#define BISECT_STR			24	/* a string up to this long is kept in its slot */

/* A position of the sorted order a bisection looked at: its code and, when short, its string; slot[hash(pos)] holds one, an empty or unused one is taken over (hits is aged by each miss on it) */
typedef struct BisectSlot
{
	uint32		pos1;			/* position + 1, 0: empty */
	uint32		code;
	uint16		len;			/* BISECT_NOSTR: only the code is kept */
	uint8		hits;
	char		str[BISECT_STR];
} BisectSlot;

/* What the backend remembers of the bisections of one dictionary searched in the stream (col/dictcache.c), under its segment generation like the dictionaries */
typedef struct DictLookHead
{
	uint32		n;
	uint32		fixed;
	uint32		nbytes;
	uint64		offs_at;
	uint64		bytes_at;
	uint64		boff_at;
	uint64		blk_at;
	uint64		blk_len;
	uint64		perm_at;
	uint32		perm_bits;		/* the bits of a code of the order (DICT_PERM_PACKED), 0: u32 */
	uint64		cum_at;			/* the row counts of the places in byte order, by block (DICT_LOOKUP_COUNT, col/f1/enc/enc.h), 0: none */
	uint64		hash_at;		/* the hash of the strings to their codes (DICT_HASHED, col/f1/enc/enc.h), 0: none */
	uint64		sig_at;			/* the trigram signatures of the blocks (DICT_TSIG_MAGIC), 0: none */
	uint32		sig_lg;
} DictLookHead;

typedef struct SiftCBisect
{
	uint64		spent;			/* instructions the searches of the stream cost since the entry was made */
	bool		have_head;		/* head: where the parts of the dictionary lie, so that the next query does not read them again */
	DictLookHead head;
} SiftCBisect;

/* The positions a search of the stream looked at, made by the first search of a dictionary and not by the open of its segment: a merge or a scan that never searches holds none */
typedef struct SiftCBisectSlots
{
	uint32		mask;
	BisectSlot	slot[FLEXIBLE_ARRAY_MEMBER];
} SiftCBisectSlots;

/* A block of strings that was decompressed for a string by code, kept for the next ones of the backend (look_block) */
typedef struct LookKept
{
	uint32		b1;				/* block + 1, 0: empty */
	uint32		cap;
	uint16		off[DICT_BLOCK + 1];
	uint8	   *raw;
} LookKept;

/* A dictionary stored plain or in blocks (DICT_PLAIN, DICT_BLOCKS, DICT_LOOKUP): where its parts lie in the stream */
typedef struct DictLook
{
	SiftCDictLook look;
	SiftColSegment *seg;
	int			col;
	uint32		n;
	uint32		fixed;			/* the length of every string, 0: off[] says */
	uint32		nbytes;
	uint64		offs_at;		/* stream offsets: plain (form 0): u32 off[n + 1], the strings */
	uint64		bytes_at;
	uint64		boff_at;		/* the block forms (2, 3): u32 boff[blocks + 1], the blocks of DICT_BLOCK strings, and for form 2 u32 code[n] in byte order */
	uint64		blk_at;
	uint64		blk_len;
	uint64		perm_at;
	uint32		perm_bits;
	uint64		cum_at;			/* form 4: the row counts by block after code[n] (col/f1/enc/enc.h); 0: none */
	uint64		hash_at;		/* DICT_HASHED: the hash after all of the above; 0: none */
	uint64		sig_at;			/* the trigram signatures of the blocks, 2^sig_lg bits each (col/f1/enc/enc.h); 0: none */
	uint32		sig_lg;
	uint32		blkno;			/* the block in blkraw (UINT32_MAX: none) */
	bool		searchable;		/* form 2: find and match read the stream */
	bool		blocked;		/* forms 2 and 3: the strings are in blocks */
	uint32		reads;			/* strings read in place for sift_cseg_dict_lazy */
	uint32		loads;			/* blocks decompressed for the strings of sift_cseg_dict_view_lazy */
	SiftCDict	stub;			/* n and look only: what a test is given instead of the parsed dictionary */
	SiftCBisect *bc;			/* what the backend kept of the searches of the dictionary (NULL: none yet, or too few strings) */
	SiftCBisectSlots *slots;	/* the positions its searches looked at (NULL: no search yet) */
	bool		bc_tried;
	LookKept   *kept;			/* the last LOOK_KEEP compressed blocks read for a string by code, oldest replaced first (NULL: none yet) */
	SiftRing	kept_ring;
	uint32	   *boffw;			/* the block offsets around the last block read, boffw_n of them from block boffw_b0: blocks read in turn take them from one read (NULL: none yet) */
	uint32		boffw_b0;
	uint32		boffw_n;
	uint32		boffw_last1;	/* the last block read, plus 1 */
	/* written before they are read, so not cleared with the rest (look_alloc) */
	uint16		blkoff[DICT_BLOCK + 1];	/* where its strings start in blkraw */
	uint8		blkraw[DICT_BLOCK_RAW_MAX];
	uint8		blkz[DICT_BLOCK_RAW_MAX + DICT_BLOCK_HEAD];
	char		buf[SIFT_COL_DICT_MAX_ENTRY];	/* the string a bisection looks at */
} DictLook;

/* The block of a leaf's point directory (col/f1/point.h): stream offset of its table, slots, distinct keys, rows listed, words of the lists after the table */
typedef struct PointLeaf
{
	uint64		at;
	uint32		nslots;
	uint32		nkeys;
	uint32		count;
	uint32		words;
	bool		tids;			/* the slots list heap addresses (column format minor 16), not rows of the segment */
	bool		zrows;			/* the lists of rows are coded as those of addresses (SIFT_CPOINT_MODE_ZROWS) */
	bool		exact;			/* the slot count is not a power of two (SIFT_CPOINT_EXACT) */
	uint32		ndense;			/* the keys that have no list (SIFT_CPOINT_DENSE), counted by sift_cseg_verify_points */
	bool		packed;			/* the block is a packed table (SIFT_CPOINT_PACKED, column format minor 35): nslots is its entries, pk says how it is laid out */
	SiftCPackPar pk;
} PointLeaf;

/* The plain chunk a grouped block's positions were last read from, and the entries of it decoded: a sub-block of a seekable chunk, all of any other */
typedef struct GOrdPlainCache
{
	uint32		c;
	uint8	   *raw;
	SiftCGOrdSeek s;
	bool		seek;
	uint32		from;
	uint32		n;
	int64		key[SIFT_CGORD_CAP];
	uint64		addr[SIFT_CGORD_CAP];
} GOrdPlainCache;

/* The global order block of a leaf (col/f1/gorder/gorder.h): stream offset and bytes, the directory read on first use */
typedef struct GOrdLeaf
{
	uint64		at;
	uint64		bytes;
	SiftCGOrdHdr hdr;
	uint8	   *dir;			/* the header bytes, read on first use (NULL: not yet) */
	uint64		gat;			/* where the chunks end, which is where the groups or the strings start (seg_gord_gat; 0: not yet known) */
	uint8	   *ents;			/* the directory entries, read by the first seek (a cursor reads the one entry of its chunk) and checked entry by entry as they are used (verify checks them all) */
	uint32		nstr;			/* a text block: the number of strings (read by the first one; 0 until then), the block of them in sblk (sbno, sblen bytes; UINT32_MAX: none) */
	uint32		sbno;
	uint32		sblen;
	uint32		pbits;			/* version 5: the bits of a code in the section of the strings */
	SiftCDict  *sdict;			/* ... and the dictionary the strings are read from, once it is parsed */
	uint8	   *sblk;			/* allocated by the first string: the block, then the string decoded from it */
	SiftCStrPos spos;			/* the decode of the block, which goes on from the string decoded last */
	int8		probe;			/* a compact block: whether the keys it does not store can be read from the heap rows (0: not yet asked, -1: no) */
	int16		hatt;			/* ... and the heap attribute of the leaf */
	uint32		hrel;			/* ... the heap (its Oid) */
	struct ProbeDead *pdead;	/* ... and, in a segment with rows bulkdelete cleared, the addresses of those of each unit (one list of the segment when it is cut by key), which the heap no longer says anything of; listed as a probe asks (col/f1/seg/probe.c) */
	SiftCGOrdGrp *grps;			/* the group table of a grouped block, read whole by the second probe of the segment (NULL: not yet), and the probes counted until then */
	uint32		gprobes;
	uint32		ghint;			/* the group the last probe found: a scan that goes through the groups in order finds the next one beside it */
	int64		gfirst;			/* a packed table of groups: the first group (read with gfirst_ok) */
	bool		gfirst_ok;
	struct SegGOrdHead *head;	/* the backend's copy of the header, which also keeps where the chunks end once it is known */
	GOrdPlainCache *pcache;		/* a plain block: the chunk the positional chunks of the block grouped beside it read last (NULL: none yet) */
} GOrdLeaf;

/* What a segment's point directory records say, kept by the backend (col/dictcache.c): the records of seg_points_read, without the state a scan adds to a leaf */
typedef struct SegPts
{
	uint64		dict_end;
	uint64		point_bytes;
	uint64		gorder_bytes;
	PointLeaf  *pt;				/* [ncols] */
	GOrdLeaf   *go;				/* [2 * ncols], NULL: the segment has no global order */
} SegPts;

/* The header of a global order block, parsed once: it is of an immutable segment. Its chunk directory joins it in cx when a seek or a cursor first reads it (most statements never do) */
typedef struct SegGOrdHead
{
	SiftCGOrdHdr hdr;
	uint64		gat;
	uint8	   *dir;
	MemoryContext cx;
	uint8	   *ents;
} SegGOrdHead;

/* The backend's cache of both, pinned for the segment's context, else NULL; keep takes the one made in cx, a child of the segment's context */
extern SegPts *sift_cseg_pts_find(SiftColSegment *seg);
extern void sift_cseg_pts_keep(SiftColSegment *seg, MemoryContext cx, SegPts *p);
extern SegGOrdHead *sift_cseg_gordh_find(SiftColSegment *seg, int col);
extern void sift_cseg_gordh_keep(SiftColSegment *seg, int col, MemoryContext cx, SegGOrdHead *h);
extern void sift_cseg_gordh_grew(SiftColSegment *seg, int col, Size bytes);

/* The hooks of the reader of the heap rows of a compact block (set by sift_cseg_probe_init, col/f1/seg/probe.c) */
extern bool (*sift_gprobe_ok) (SiftColSegment *seg, GOrdLeaf *g, int col);
extern void *(*sift_gprobe_open) (SiftColSegment *seg, GOrdLeaf *g, int col);
extern void (*sift_gprobe_close) (void *probe);
extern bool (*sift_gprobe_key) (void *probe, uint64 addr, int64 *key);

typedef struct SegPriv
{
	SiftLive	live;
	Buffer		live_pin;		/* the LIVE page the last dirty bit came from, pinned between reads (never locked) and released by sift_cseg_close */
	SiftCDict **dict;
	MemoryContext *stream_cx;	/* [ncols] the context of a dictionary parsed for a maintenance read (sift_cseg_dict_stream), NULL: dict[col] is the cache's or none */
	DictLook  **look;			/* [ncols] read on first use; a NULL entry with look_checked: the dictionary is not of that form */
	bool	   *look_checked;
	ZoneArrays **zones;
	uint8	   *unitbuf;
	Size		unitcap;
	bool		unit_kept;		/* unitbuf goes back to the backend's spare buffers when the segment's context ends (seg.c, unit_room) */
	PaggHeader *pagg;			/* the sidecar's header, read on first use */
	Size		pagg_end;		/* offset of the sidecar in the ZONES section */
	struct SegNet *net;		/* the net pre-aggregates of the dirty units (col/f1/seg/net.c), NULL: the segment has none */
	bool		net_read;
	const uint8 *mirror;		/* the mirror of the header page (MirrorHeader first, in the copy of the header), NULL: the segment has none */
	bool		mirror_sound;	/* its checksum was checked, when a read first took from it (or by the backend, for the same header: SegHead.mirror_sound) */
	struct SegHead *head;		/* the segment's head, which keeps that check for the backend */
	const uint8 *lst;			/* the leaf statistics block (LstHeader first), NULL: the segment has none */
	bool		lst_read;
	uint64	   *cubedir;		/* nsb + 1 */
	uint8	   *cubebuf;
	Size		cubecap;
	const SuperHeader *super;	/* the superunit block's header, read on first use; NULL with super_checked: there is none */
	bool		super_checked;
	uint32	   *sgfirst;		/* the key groups of a scope segment (SUPER_KMAGIC): the first unit of each and its units, nsu of each; NULL for a fan of units */
	uint32	   *sgn;
	uint64	   *sgx;			/* the bytes of the merged cube in the blob of each key group */
	uint64	   *supdir;			/* nsu + 1 */
	uint8	   *supbuf;
	Size		supcap;
	uint64		setsat;			/* the offset in the superunit block of the id sets of the key groups (nsu + 1 offsets, the sets) and their bytes */
	uint64		setsbytes;
	uint64	   *setsdir;
	uint8	   *setsbuf;
	Size		setscap;
	uint32		setsk;			/* the group whose sets are in setsblob (PG_UINT32_MAX: none) */
	uint8	   *setsblob;
	uint32		setslen;
	SiftCSuperLeaf **sleaf;		/* [ncols] the records of the INT leaf over the groups, read on first use */
	uint64	   *ecubedir;		/* the same for the element blobs */
	uint8	   *ecubebuf;
	Size		ecubecap;
	uint64	   *xcubedir;		/* the same for the exception cubes and element blobs (version 6) */
	uint8	   *xcubebuf;
	Size		xcubecap;
	uint64	   *xecubedir;
	uint8	   *xecubebuf;
	Size		xecubecap;
	const uint64 **lagg;		/* [ncols] sums of the INT leaves, read on first use: slo, shi, qlo, qhi, then flags */
	SetsLeaf   *sets;			/* [ncols] the small-set record of each leaf (dir_off 0: none), read on first use */
	uint64    **setdir;			/* [ncols] its directory, once read */
	uint8	   *setbuf;
	Size		setcap;
	struct SetsOpen **setopen;	/* [ncols] the opened summaries of the units of a leaf whose blobs are small, once found or made */
	SetsLeaf   *hlls;			/* [ncols] the sketch record of each leaf (dir_off 0: none), read on first use */
	uint64    **hlldir;			/* [ncols] its directory, once read */
	uint8	   *hllbuf;
	Size		hllcap;
	struct SiftCHistDim **ktdim;	/* [ncols] the key table of each leaf (NULL: none), once read */
	RunsLeaf   *runs;			/* [ncols] the sorted-run record of each leaf (dir_off 0: none), read on first use */
	uint64    **rundir;			/* [ncols] its directory, once read */
	Size		vers_at;		/* offset of the version section in the DOCMAP section; vers_len 0: there is none */
	Size		vers_len;
	VersUnit   *vu;				/* its directory of units, read on first use */
	uint64		vblob_at;		/* stream offset of the vectors */
	uint64		vblob_len;
	uint32		vmin;
	uint32		vmax;
	bool		pt_checked;		/* the point directories at the end of the DICT section were looked for */
	uint64		dict_end;		/* where the dictionaries end in the DICT section (before the point directories, if any) */
	uint64		point_bytes;	/* the tables of the point directories and the bytes of the global orders that follow the dictionaries */
	uint64		gorder_bytes;
	PointLeaf  *pt;				/* [ncols] (nslots 0: none) */
	SiftCSbSpan *spans;			/* the superblocks the units have rows of, once asked (sift_cseg_sb_spans) */
	uint32		nspans;
	GOrdLeaf   *go;				/* [ncols] (bytes 0: none) */
} SegPriv;

/* The buffer of a unit record holds len bytes and the SIFT_COL_PAD bytes the kernels read past it: taken from the spare buffers of the backend by the first unit a segment reads */
extern void sift_cseg_unit_room(SiftColSegment *seg, SegPriv *pv, uint32 len);

#define PRIV(seg)	((SegPriv *) (seg)->priv)

/* The bytes of a header page that mean something: up to its last extent */
#define SEG_HDRLEN(h)	(offsetof(SiftSegHeaderData, extents) + (h)->nextents * sizeof(SiftExtent))

typedef struct MirrorHeader
{
	uint32		magic;
	uint32		nranges;
	uint64		len;			/* the block, in bytes */
	uint64		sum;			/* of the bytes after this header */
} MirrorHeader;

typedef struct MirrorRange
{
	uint64		off;			/* in the stream */
	uint32		len;
	uint32		at;				/* of the copy, from the start of the block */
} MirrorRange;

StaticAssertDecl(sizeof(MirrorHeader) == 24 && sizeof(MirrorRange) == 16, "the mirror is part of the header page, a file format");

typedef struct SegHead
{
	SiftSegHeaderData *hdr;
	Size		hdrlen;
	SiftColSchema *schema;
	SiftColSBRef *sbdir;		/* [hdr->dictroot_n] */
	int			nconn;
	SiftConnStamp conn[SIFT_CONN_MAX_CONNECTIONS];	/* the stamps after the schema of a segment with connection flags, then those of its scopes */
	int			nscope;
	SiftConnStamp scope[SIFT_SCOPE_MAX][SIFT_SCOPE_JOURNALS];
	int			scope_journals[SIFT_SCOPE_MAX];	/* the stamps each scope has in the segment (1: the stamp of its relation; 3: one for each journal of two paths) */
	int			ncut;			/* the record of the leaves the units are cut by (SEG_CUT_MAGIC), 0: none */
	int			cut[SIFT_COL_CUT_MAX];
	bool		mirror_sound;	/* the checksum of the mirror of the header it was made under was checked: the backend does not again for each statement */
} SegHead;

/* The backend keeps them in the cache below: the head made under header h from the cache (pinned for mcxt), else NULL; keep takes the one made in cx, a child of mcxt */
extern const SegHead *sift_cseg_head_find(Relation index, const SiftSegEntry *entry, const SiftSegHeaderData *h, MemoryContext mcxt);
extern void sift_cseg_head_keep(Relation index, const SiftSegEntry *entry, MemoryContext cx, SegHead *hd, MemoryContext mcxt);

/* The zone arrays of leaf col of seg from the cache (pinned for the segment's context), else NULL; keep takes the ones made in cx, a child of the segment's context */
extern ZoneArrays *sift_cseg_zones_find(SiftColSegment *seg, int col);
extern void sift_cseg_zones_keep(SiftColSegment *seg, int col, MemoryContext cx, ZoneArrays *z);
/* ... and the opened small-set summaries of the units of leaf col (sets.c), made in cx the same way */
extern void *sift_cseg_sets_find(SiftColSegment *seg, int col);
extern void sift_cseg_sets_keep(SiftColSegment *seg, int col, MemoryContext cx, void *sets);

/* The backend's cache of parsed dictionaries (col/dictcache.c): the dictionary of leaf col of seg, from the cache, else made by load into the memory context it is given */
typedef SiftCDict *(*SiftCDictLoad) (SiftColSegment *seg, int col, MemoryContext mcxt);
extern SiftCDict *sift_cseg_dict_cached(SiftColSegment *seg, int col, SiftCDictLoad load);
/* The same without loading: NULL when the cache does not hold it */
extern SiftCDict *sift_cseg_dict_peek(SiftColSegment *seg, int col);
/* Counts one more test of the dictionary of leaf col that was searched in the stream, and says how many the backend made */
extern uint32 sift_cseg_dict_asked(SiftColSegment *seg, int col);
extern bool sift_cseg_dict_nokeep(SiftColSegment *seg, int col);
/* A test the signatures hardly helped (spent: the cost it counts) makes the next search parse the dictionary, as the searches of the stream would have after DICT_PARSE_AFTER */
/* The bytes of parsed dictionaries a backend keeps (dict_cache_kb), and what a dictionary of n strings of nbytes takes parsed: the strings, an offset and the lookup slots of each */
extern Size sift_cdict_cache_budget(void);
extern Size sift_cdict_parsed_bytes(Size nbytes, uint32 n);
extern void sift_cseg_dict_heavy(SiftColSegment *seg, int col, uint64 spent);
/* Adds add to what the checks of strings the hash of the dictionary found cost in this backend, and returns the sum: the dictionary is parsed once they cost what the parse does (DICT_PARSE_COST) */
extern uint64 sift_cseg_dict_spent(SiftColSegment *seg, int col, uint64 add);
/* The bisection cache of the dictionary of leaf col (n strings), pinned for the segment's context; made empty when the cache has none, NULL if it has no room */
extern SiftCBisect *sift_cseg_bisect(SiftColSegment *seg, int col);
extern SiftCBisectSlots *sift_cseg_bisect_slots(SiftColSegment *seg, int col, uint32 n);
extern SiftCBisect *sift_cseg_bisect_find(SiftColSegment *seg, int col);

/* The head is not kept while a test flips a byte of what is read: the flipped one must not be found by the next open, nor the next one skip the read */

#ifdef SIFT_TESTING
extern int64 sift_col_gorder_decoded;
#endif

#endif

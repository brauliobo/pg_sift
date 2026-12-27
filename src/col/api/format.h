/*
 * col/api/format.h - the column format minors and the limits of a leaf, a value and a unit
 * A piece of col/col.h: include col/col.h, not this file.
 */
struct SiftCGOrdBuf;
struct SiftCGOrdWant;
struct SiftCGOrdCuts;

#define SIFT_COL_FORMAT_MIN_READ 3			/* the oldest minor 3.1 reads; 3.0 read only minor 3 (no release wrote 0 to 2) */
#define SIFT_COL_FORMAT_VERS	4			/* the minor a segment with a version section needs, whatever sift.col_format_minor says */
#define SIFT_COL_FORMAT_PRESENCE	15		/* 3.3: the segment has the key list or bitmap (every distinct key) of some leaf in some unit; written only for an index whose key_columns keep a key list or bitmap, and then for a schema that has no shredded leaves or whose every kind is known */
#define SIFT_COL_FORMAT_KEYED	17			/* 3.4: the segment's units are cut by the range of the declared key (the reloption key_cut), not by superblock, and list their TIDs; written only for an index with the reloption key_cut and sift.col_format_minor 15 or more */
#define SIFT_COL_FORMAT_ROWKEY	43	/* 4.0: the index has a tombstone log (directory kind SIFT_SEG_TOMB) and the rows of its write buffer carry the transaction that inserted them (option track_changes) */
#define SIFT_COL_FORMAT_WBUFKEY	55	/* 5.1: the pages of the write buffer of a key_cut index with an integer key start with the range of the keys of their rows (SiftColPageHead), so that a read of a range of keys skips the pages that hold none of it: the format of the directory entry of the buffer, so that an older release refuses the index */
#define SIFT_COL_FORMAT_MAX_READ SIFT_COL_FORMAT_WBUFKEY	/* the newest minor this build reads */
#define SIFT_COL_META_FLAG		0x00010000	/* SiftMetaPageData.flags: this is a sift_col index */
#define SIFT_COL_MAX_COLS		128
#define SIFT_TBL_F2_MAX_COLS	1600		/* columns of a sift_table of format major 2: the 1,600 of PostgreSQL (MaxHeapAttributeNumber) */
#define SIFT_F2_MAX_COLS		1024		/* leaves of an index of format major 2: its granules name a column in 10 bits */
#define SIFT_COL_MAX_VALUE		0x3FFFFFFF	/* bytes of a string value: PostgreSQL's 1 GB */
#define SIFT_COL_UNIT_MAX_BYTES	SIFT_COL_MAX_VALUE	/* bytes of the strings of one leaf in one unit; the values past it are stored as overflow */
#define SIFT_COL_DICT_MAX_ENTRY	255			/* a longer string is never a dictionary entry of a segment: its unit stores the strings inline */
#define SIFT_COL_DICT_MAX_BYTES	(64 << 20)	/* bytes of one segment dictionary: a unit that would exceed it stores its strings inline */
#define SIFT_COL_UNIT_MAX_ROWS	(SIFT_SB_PAGES * MaxHeapTuplesPerPage)

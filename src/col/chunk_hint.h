#ifndef SIFT_COL_CHUNK_HINT_H
#define SIFT_COL_CHUNK_HINT_H

/* What the owner of a column knows about its values that the rows do not tell: the encoding it wants for them */
typedef enum SiftChunkHint
{
	SIFT_CHINT_AUTO = 0,
	SIFT_CHINT_NUM64,			/* an INT column that is a numeric of scale SiftColIn.scale */
	SIFT_CHINT_NUM128,			/* a STR column of 16-byte SiftI128 */
	SIFT_CHINT_UUID,			/* a STR column of 16-byte uuids */
	SIFT_CHINT_INTERVAL,		/* a STR column of 16-byte SiftInterval16 */
	SIFT_CHINT_BOOL,			/* an INT column of 0 and 1 */
	SIFT_CHINT_VIEW,			/* a STR column read as SiftStrView */
	SIFT_CHINT_LIST,			/* an INT column of array lengths */
	SIFT_CHINT_KEY_PRESENT,		/* an INT column that is null where a key of a document is missing and holds no value else (SIFT_CENC_KEY_PRESENT) */
	SIFT_CHINT_DOC_PRESENT,		/* the boolean presence of a shredded document */
	SIFT_CHINT_F4				/* a SIFT_CELL_F8 column whose values are promoted float4s */
} SiftChunkHint;

/* Set on the hint of a column the rows are written from (SiftPartSpec.hints) for an astext leaf: the column is a SiftColIn.astext, its hint the rest */
#define SIFT_CHINT_ASTEXT		0x80

#endif

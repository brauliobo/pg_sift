/// Documents in ascending order of their keys. `field_lengths` has a row of lengths for each document, or nothing.
#[derive(Copy, Clone, Debug, Default)]
pub struct DocBatch<'a> {
    pub keys: &'a [u64],
    pub lengths: &'a [u16],
    pub field_lengths: &'a [u16],
    pub attributes: Option<AttributeBatch<'a>>,
}

/// The stored columns: a row of values for each document, and which of them are null, a bit for each column.
#[derive(Copy, Clone, Debug)]
pub struct AttributeBatch<'a> {
    pub values: &'a [i64],
    pub nulls: &'a [u8],
}

/// Postings of one term in ascending order of their keys. The positions are the stored records, one after the other.
#[derive(Copy, Clone, Debug, Default)]
pub struct PostingBatch<'a> {
    pub keys: &'a [u64],
    pub tf: &'a [u8],
    pub lengths: &'a [u16],
    pub positions: Option<Positions<'a>>,
}

#[derive(Copy, Clone, Debug)]
pub struct Positions<'a> {
    pub records: &'a [u8],
    pub lengths: &'a [u32],
}

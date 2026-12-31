use crate::index_access::byte_sort::{ByteSort, Reads, SortSpace, SortedBytes};
use crate::terms::{SiftTermFreq, TermBuffer};
use sift_bm25::wbuf_pack::unpack_sorted_doc_head;
use sift_pg_base::pg::{McxtRef, PgError};

/// Documents that [`pack_sorted_doc`](sift_bm25::wbuf_pack::pack_sorted_doc) packed, in the order of their rows.
pub(crate) struct SortedDocs<'a> {
    docs: SortedBytes<'a>,
    terms: TermBuffer,
    last: Option<u64>,
}

/// One document, whose terms point into the sort.
pub(crate) struct SortedDoc<'d> {
    pub key: u64,
    pub dl: u16,
    pub terms: &'d mut [SiftTermFreq<'d>],
}

pub(crate) fn sort_docs(memory_kb: i32, cx: McxtRef<'_>) -> Result<ByteSort<'_>, PgError> {
    ByteSort::begin(memory_kb, Reads::Again, cx)
}

impl<'a> SortedDocs<'a> {
    pub(crate) fn new(docs: ByteSort<'a>) -> Result<Self, PgError> {
        Ok(Self { docs: docs.finish()?, terms: TermBuffer::default(), last: None })
    }

    pub(crate) fn space(&self) -> SortSpace {
        self.docs.space()
    }

    /// The next document. A row that was written twice returns its first one.
    pub(crate) fn next(&mut self) -> Result<Option<SortedDoc<'_>>, PgError> {
        let (last, mut head) = (self.last, None);
        let packed = self.docs.next_where(|packed| {
            head = unpack_sorted_doc_head(packed);
            head.as_ref().is_none_or(|head| last != Some(head.key))
        })?;
        let (Some(packed), Some(head)) = (packed, head) else {
            return Ok(None);
        };
        self.last = Some(head.key);
        let terms = self.terms.start();
        crate::entry::wbuf::unpack_doc_terms(packed, &head, terms);
        Ok(Some(SortedDoc { key: head.key, dl: head.dl, terms }))
    }

    /// The rows of the next documents, at most `limit`. They stay the next ones.
    pub(crate) fn peek_keys(&mut self, limit: usize) -> Result<Vec<u64>, PgError> {
        let (mut keys, mut last) = (Vec::with_capacity(limit), self.last);
        self.docs.peek(|packed| {
            let Some(head) = unpack_sorted_doc_head(packed) else { return false };
            if last != Some(head.key) {
                last = Some(head.key);
                keys.push(head.key);
            }
            keys.len() < limit
        })?;
        Ok(keys)
    }
}

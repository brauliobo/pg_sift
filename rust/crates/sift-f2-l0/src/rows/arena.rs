use sift_alloc::{Budget, BudgetVec, Full};

const CHUNK: usize = 262_144;

/// Where a byte string lies in its [`Arena`]; the default one is empty.
#[derive(Copy, Clone, Debug, Default)]
pub struct Span {
    chunk: u32,
    at: u32,
    len: u32,
}

impl Span {
    #[inline]
    pub const fn len(self) -> usize {
        self.len as usize
    }
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }
}

/// Byte strings which go away together.
#[derive(Debug)]
pub struct Arena {
    chunks: Vec<BudgetVec<u8>>,
    open: usize,
    budget: Budget,
}

impl Arena {
    pub const fn new(budget: Budget) -> Self {
        Self { chunks: Vec::new(), open: 0, budget }
    }

    #[inline]
    pub const fn budget(&self) -> &Budget {
        &self.budget
    }

    pub fn clear(&mut self) {
        self.chunks.clear();
        self.open = 0;
    }

    #[inline]
    pub fn copy(&mut self, bytes: &[u8]) -> Result<Span, Full> {
        if bytes.is_empty() {
            return Ok(Span::default());
        }
        let chunk = self.room_for(bytes.len())?;
        let to = &mut self.chunks[chunk];
        let at = to.len() as u32;
        to.extend_from_slice(bytes)?;
        Ok(Span { chunk: chunk as u32, at, len: bytes.len() as u32 })
    }

    #[inline]
    fn room_for(&mut self, need: usize) -> Result<usize, Full> {
        let last = self.chunks.len();
        if need > CHUNK / 4 {
            self.add_chunk(need)?;
            return Ok(last);
        }
        if self.chunks.get(self.open).is_none_or(|open| open.capacity() - open.len() < need) {
            self.add_chunk(CHUNK)?;
            self.open = last;
        }
        Ok(self.open)
    }

    #[cold]
    #[inline(never)]
    fn add_chunk(&mut self, room: usize) -> Result<(), Full> {
        self.chunks.push(BudgetVec::collect(&self.budget, room, [])?);
        Ok(())
    }

    #[inline]
    pub fn get(&self, span: Span) -> &[u8] {
        let at = span.at as usize;
        self.chunks.get(span.chunk as usize).map_or(&[], |chunk| &chunk[at..at + span.len()])
    }
}

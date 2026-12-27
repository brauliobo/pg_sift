//! Composite hash keys assembled in a reused buffer: probing a table allocates nothing, only a new entry does.

/// One borrowed component of a composite key.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum KeyPart<'a> {
    Null,
    Bytes(&'a [u8]),
    Word(u64),
}

/// Encoded composite key. Parts are tagged and variable-length parts carry their length, so equal bytes mean equal parts.
#[derive(Debug, Default)]
pub struct KeyBuf(Vec<u8>);

impl KeyBuf {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn push(&mut self, part: KeyPart<'_>) {
        match part {
            KeyPart::Null => self.0.push(0),
            KeyPart::Bytes(b) => {
                self.0.push(1);
                self.0.extend_from_slice(&(b.len() as u64).to_le_bytes());
                self.0.extend_from_slice(b);
            }
            KeyPart::Word(w) => {
                self.0.push(2);
                self.0.extend_from_slice(&w.to_le_bytes());
            }
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

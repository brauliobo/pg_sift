//! The bytes of the host that a device holds.
use core::cell::Cell;
use std::rc::Rc;

/// Counts the bytes of each living [`Charge`], and those of a ledger above it.
#[derive(Clone, Debug, Default)]
pub struct Ledger {
    bytes: Rc<Cell<u64>>,
    above: Option<Rc<Cell<u64>>>,
}
impl Ledger {
    /// A ledger whose bytes this one counts too.
    pub fn part(&self) -> Self {
        Self { bytes: Rc::default(), above: Some(self.bytes.clone()) }
    }
    pub fn bytes(&self) -> u64 {
        self.bytes.get()
    }
    pub fn charge(&self, bytes: u64) -> Charge {
        let charge = Charge { ledger: self.clone(), bytes };
        charge.add(bytes as i64);
        charge
    }
}
/// Some bytes of a [`Ledger`] until it is dropped.
#[derive(Debug)]
pub struct Charge {
    ledger: Ledger,
    bytes: u64,
}
impl Charge {
    fn add(&self, delta: i64) {
        for bytes in [Some(&self.ledger.bytes), self.ledger.above.as_ref()].into_iter().flatten() {
            bytes.set(bytes.get().wrapping_add_signed(delta));
        }
    }
    pub fn resize(&mut self, bytes: u64) {
        self.add(bytes.wrapping_sub(self.bytes) as i64);
        self.bytes = bytes;
    }
}
impl Drop for Charge {
    fn drop(&mut self) {
        self.add((self.bytes as i64).wrapping_neg());
    }
}

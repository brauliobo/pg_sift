use sift_col_api::{
    ColFormatKind, ColumnFormat, ColumnSource, F1_CAPABILITIES, F2_CAPABILITIES,
    FormatCapabilities, SIFT_COLO_NOWBUF, SIFT_COLO_POINTS, ScanOpenFlags,
};

struct DummyF3;

impl ColumnFormat for DummyF3 {
    const KIND: ColFormatKind = ColFormatKind::Future(3);
    const CAPABILITIES: FormatCapabilities = F2_CAPABILITIES;
}

struct VecSource {
    items: Vec<u32>,
    pos: usize,
}

impl ColumnSource for VecSource {
    type Batch = u32;
    type Error = ();

    fn format_kind(&self) -> ColFormatKind {
        ColFormatKind::F2
    }

    fn next_batch(&mut self) -> Result<Option<Self::Batch>, Self::Error> {
        let out = self.items.get(self.pos).copied();
        if out.is_some() {
            self.pos += 1;
        }
        Ok(out)
    }

    fn reset(&mut self) -> Result<(), Self::Error> {
        self.pos = 0;
        Ok(())
    }
}

#[test]
fn format_kind_and_capabilities_support_f1_f2_and_future() {
    assert_eq!(ColFormatKind::from_major(0), None);
    assert_eq!(ColFormatKind::from_major(1), Some(ColFormatKind::F1));
    assert_eq!(ColFormatKind::from_major(2), Some(ColFormatKind::F2));
    assert_eq!(ColFormatKind::from_major(3), Some(ColFormatKind::Future(3)));
    assert!(ColFormatKind::F1.is_f1());
    assert!(ColFormatKind::F2.is_f2());
    assert_eq!(ColFormatKind::F1.as_str(), "f1");
    assert_eq!(ColFormatKind::F2.as_str(), "f2");
    assert_eq!(DummyF3.format_kind().major(), 3);
    assert_eq!(F1_CAPABILITIES.max_cols, F2_CAPABILITIES.max_cols);
}

#[test]
fn scan_flags_and_column_source_round_trip() {
    let flags = ScanOpenFlags::EMPTY
        .with(SIFT_COLO_NOWBUF)
        .with(SIFT_COLO_POINTS);
    assert!(flags.contains(SIFT_COLO_NOWBUF));
    assert!(flags.contains(SIFT_COLO_POINTS));
    assert_eq!(flags.bits(), SIFT_COLO_NOWBUF | SIFT_COLO_POINTS);

    let mut src = VecSource {
        items: vec![10, 20],
        pos: 0,
    };
    assert_eq!(src.format_kind(), ColFormatKind::F2);
    assert_eq!(src.next_batch().unwrap(), Some(10));
    assert_eq!(src.next_batch().unwrap(), Some(20));
    assert_eq!(src.next_batch().unwrap(), None);
    src.reset().unwrap();
    assert_eq!(src.next_batch().unwrap(), Some(10));
}

use sift_f1_col::engine::gorder::UnitColumns;

#[test]
fn filter_columns_extend_sort_columns_before_unit_reads() {
    for keys in [0i16, 1, 4] {
        let mut columns = UnitColumns::default();
        for att in (1..=keys).chain(1..=12) {
            assert_eq!(
                columns.add(att, || Ok::<_, ()>(Some((i32::from(att) + 10, 23)))),
                Ok(true)
            );
        }
        let actual: Vec<_> = columns
            .as_slice()
            .iter()
            .map(|c| (c.att, c.leaf, c.typid))
            .collect();
        let expected: Vec<_> = (1i16..=12)
            .map(|att| (att, i32::from(att) + 10, 23))
            .collect();
        assert_eq!(actual, expected);
    }
}

use lightcraft_codecs::space::{NamedSpace, SourceSpace, SpaceOrigin};

#[test]
fn source_space_to_working_preserves_white() {
    for n in NamedSpace::ALL {
        let s = SourceSpace::named(n, SpaceOrigin::Container);
        let w = s.to_working().apply([1.0, 1.0, 1.0]);
        for c in w {
            assert!((c - 1.0).abs() < 1e-5, "{}", n.name());
        }
    }
}

#[test]
fn source_space_is_working_only_rec2020() {
    for n in NamedSpace::ALL {
        let s = SourceSpace::named(n, SpaceOrigin::Container);
        assert_eq!(s.is_working(), n == NamedSpace::Rec2020);
    }
}

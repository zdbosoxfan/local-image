use super::*;

#[test]
fn the_shim_tries_the_longest_key_first_and_never_rewrites_its_own_output() {
    let shim = parse("[lightcraft]\n\"a::\" = \"b::\"\n\"a::x::\" = \"a::\"\n").unwrap().remove("lightcraft").unwrap();
    assert_eq!(shim.apply(b"a::x::y a::z"), b"a::y b::z");
}

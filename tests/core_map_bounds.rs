use spar::Engine;

#[test]
fn generic_map_key_requires_eq_and_hash_bounds() {
    let good = "struct Holder<K: Eq + Hash, V> { values: Map<K, V>; };";
    Engine::default()
        .check_source(good)
        .expect("bounded key type should be accepted");
    for source in [
        "struct Holder<K, V> { values: Map<K, V>; };",
        "struct Holder<K: Eq, V> { values: Map<K, V>; };",
        "struct Holder<K: Hash, V> { values: Map<K, V>; };",
    ] {
        let errors = Engine::default().check_source(source).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.to_string().contains("map key type")),
            "{source}: {errors:#?}"
        );
    }
}

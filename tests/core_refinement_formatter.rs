use spar::formatter::format_source;
use spar::Engine;

#[test]
fn mixed_refinement_syntax_formats_idempotently_and_keeps_documentation() {
    let source = r#"
        /// Code accepted by the formatter.
        typeDef Code=string|int;
        enum State { Pending, Done };
        fn double(value:int)->int { return value*2; };
        fn main()->int {
            var result:int=scope {
                var state:State=State::Done;
                match state { State::Pending=>1, State::Done=>2 }
            };
            return result|double();
        };
    "#;
    let formatted = format_source(source).expect("mixed syntax should format");
    assert!(formatted.contains("/// Code accepted by the formatter."));
    assert!(formatted.contains("typeDef Code = string | int;"));
    assert!(formatted.contains("scope {"));
    assert!(formatted.contains("match state"));
    assert!(formatted.contains("return result\n") && formatted.contains("| double()"));
    assert_eq!(format_source(&formatted).unwrap(), formatted);
    assert_eq!(
        Engine::default()
            .execute_source(&formatted)
            .unwrap_or_else(|errors| panic!("formatted program failed: {errors:#?}"))
            .exit_status,
        4
    );
}

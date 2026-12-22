use spar::{CompileOptions, Engine};

fn run(source: &str) -> i32 {
    Engine::new(CompileOptions::default())
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("parse program failed: {errors:#?}"))
        .exit_status
}

#[test]
fn parses_every_supported_primitive_width() {
    assert_eq!(
        run(r#"
        fn main() -> int {
            if "-9223372036854775808".parse<int>().unwrap() != -9223372036854775808 { return 1; }
            if "18446744073709551615".parse<u64>().unwrap() != 18446744073709551615u64 { return 2; }
            if "-128".parse<i8>().unwrap() != -128i8 { return 3; }
            if "32767".parse<i16>().unwrap() != 32767i16 { return 4; }
            if "2147483647".parse<i32>().unwrap() != 2147483647i32 { return 5; }
            if "255".parse<u8>().unwrap() != 255u8 { return 6; }
            if "65535".parse<u16>().unwrap() != 65535u16 { return 7; }
            if "4294967295".parse<u32>().unwrap() != 4294967295u32 { return 8; }
            if "12.5".parse<f32>().unwrap() != 12.5f32 { return 9; }
            if "12.5".parse<float>().unwrap() != 12.5 { return 10; }
            if !"true".parse<bool>().unwrap() || "false".parse<bool>().unwrap() { return 11; }
            return 0;
        };
    "#),
        0
    );
}

#[test]
fn parse_errors_distinguish_malformed_overflow_and_invalid_conversion() {
    assert_eq!(
        run(r#"
        fn main() -> int {
            var malformed = "12x".parse<i32>();
            if !malformed.isErr() || malformed.unwrapErr().kind != "malformed" { return 1; }
            if malformed.unwrapErr().input != "12x" { return 2; }
            if "256".parse<u8>().unwrapErr().kind != "overflow" { return 3; }
            if "9223372036854775808".parse<int>().unwrapErr().kind != "overflow" { return 4; }
            if "1e999".parse<f64>().unwrapErr().kind != "overflow" { return 5; }
            if "-1".parse<u32>().unwrapErr().kind != "invalid" { return 6; }
            if "TRUE".parse<bool>().unwrapErr().kind != "malformed" { return 7; }
            if " 12".parse<int>().unwrapErr().kind != "malformed" { return 8; }
            if "12 ".parse<int>().unwrapErr().kind != "malformed" { return 9; }
            if "1_000".parse<i32>().unwrapErr().kind != "malformed" { return 10; }
            if "NaN".parse<f64>().unwrapErr().kind != "invalid" { return 11; }
            if "+12".parse<i32>().unwrap() != 12i32 { return 12; }
            return 0;
        };
    "#),
        0
    );
}

#[test]
fn user_defined_parse_trait_dispatches_through_a_bound() {
    assert_eq!(
        run(r#"
        struct Ticket { id: i32; };
        impl Parse for Ticket {
            fn parse(text: string) -> Result<Ticket, ParseError> {
                var id = text.parse<i32>();
                if id.isErr() { return err<Ticket, ParseError>(error: id.unwrapErr()); }
                return ok<Ticket, ParseError>(value: Ticket(id: id.unwrap()));
            };
        };
        fn read<T: Parse>(text: string) -> Result<T, ParseError> {
            return T::parse(text: text);
        };
        fn main() -> int {
            if read<Ticket>(text: "42").unwrap().id != 42i32 { return 1; }
            if !read<Ticket>(text: "bad").isErr() { return 2; }
            return 0;
        };
    "#),
        0
    );
}

#[test]
fn parse_rejects_missing_or_unsupported_targets_and_bad_impls() {
    for source in [
        "fn main() -> int { var result = \"1\".parse(); return 0; };",
        "fn main() -> int { var result = \"1\".parse<string>(); return 0; };",
        "struct Ticket { id: int; }; impl Parse for Ticket { fn parse(text: string) -> Ticket { return Ticket(id: 1); }; };",
    ] {
        assert!(Engine::default().check_source(source).is_err(), "{source}");
    }
}

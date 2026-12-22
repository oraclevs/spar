use spar::lexer::Lexer;
use spar::token::Token;
use spar::Engine;

#[test]
fn separated_literals_execute_with_decimal_float_and_radix_values() {
    let source = r#"
        fn main() -> int {
            var amount: int = 10_000_000_000;
            var ratio: float = 1_250.50;
            var rounded: f32 = 1_250.5_0f32;
            var mask: u8 = 0b1111_0000u8;
            var octal: int = 0o7_5;
            var hex: u16 = 0x00_ffu16;
            if amount != 10000000000 || ratio != 1250.5 || rounded != 1250.5f32 {
                return 1;
            }
            if mask != 240u8 || octal != 61 || hex != 255u16 {
                return 2;
            }
            return 0;
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
}

#[test]
fn separated_integer_suffixes_preserve_signed_and_unsigned_bounds() {
    let tokens = Lexer::new("-9_223_372_036_854_775_808i64 18_446_744_073_709_551_615u64")
        .tokenize()
        .unwrap();
    assert_eq!(tokens[1].token, Token::I64MinMagnitude);
    assert_eq!(tokens[2].token, Token::UIntLit(u64::MAX));

    for literal in [
        "18_446_744_073_709_551_616u64",
        "0x1_0000_0000_0000_0000u64",
        "9_223_372_036_854_775_809i64",
    ] {
        let error = Lexer::new(literal).tokenize().unwrap_err();
        assert!(
            error.to_string().contains("out of range"),
            "{literal}: {error}"
        );
    }

    let errors = Engine::default()
        .execute_source("fn main() -> int { var bad: u8 = 2_56u8; return 0; };")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("out of range")),
        "{errors:#?}"
    );
}

#[test]
fn separators_must_be_between_digits_of_the_same_number_part() {
    for literal in [
        "1__0", "1_", "0_b10", "0b_10", "0b10_", "0b1_2", "0o7__1", "0x_ff", "1_.0", "1._0",
        "1.0_", "1.0__1", "1_0_u8",
    ] {
        let error = Lexer::new(literal).tokenize().unwrap_err();
        assert!(
            error.to_string().contains("numeric separator"),
            "{literal}: {error}"
        );
    }
}

#[test]
fn radix_literals_reject_missing_or_invalid_digits() {
    for literal in ["0b", "0o", "0x", "0b102", "0o78", "0x1g"] {
        let error = Lexer::new(literal).tokenize().unwrap_err();
        assert!(error.to_string().contains("digit"), "{literal}: {error}");
    }
}

#[test]
fn plain_literals_and_float_suffixes_keep_their_token_kinds() {
    let tokens = Lexer::new("3000 3.14 255u8 1f32 0b1010 0o12 0x1f")
        .tokenize()
        .unwrap()
        .into_iter()
        .map(|token| token.token)
        .collect::<Vec<_>>();
    assert_eq!(tokens[0], Token::IntLit(3000));
    assert_eq!(tokens[1], Token::FloatLit("3.14".parse().unwrap()));
    assert_eq!(
        tokens[2],
        Token::FixedIntLit(spar::numeric::FixedKind::U8, 255)
    );
    assert_eq!(tokens[3], Token::FixedFloatLit(1.0));
    assert_eq!(tokens[4], Token::IntLit(10));
    assert_eq!(tokens[5], Token::IntLit(10));
    assert_eq!(tokens[6], Token::IntLit(31));
}

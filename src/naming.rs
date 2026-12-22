pub fn is_pascal_case(name: &str) -> bool {
    matches!(name.chars().next(), Some(c) if c.is_uppercase()) && !name.contains('_')
}

/// Legacy value names used by fields, import aliases, and native declarations.
/// These still accept `snake_case` for source and API compatibility.
pub fn is_value_name(name: &str) -> bool {
    matches!(name.chars().next(), Some(c) if c.is_lowercase())
}

/// Source-level functions, methods, variables, and parameters use lowerCamelCase.
/// The loader's module prefix is compiler plumbing; imported declarations are
/// validated at their source as well as after import.
pub fn is_lower_camel_case(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_lowercase()) && chars.all(|c| c.is_alphanumeric())
}

pub fn lower_camel_case_hint(name: &str) -> String {
    format!("rename to '{}'", to_camel_case(&demangle(name)))
}

/// `MAX_RETRIES`-style names used for compile-time constants.
pub fn is_screaming_snake_case(name: &str) -> bool {
    let name = strip_module_mangling(name);
    matches!(name.chars().next(), Some(c) if c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

#[derive(Debug, Clone, PartialEq)]
pub struct NamingWarning {
    pub message: String,
    pub hint: String,
    pub span: crate::Span,
}

impl NamingWarning {
    pub fn for_const(name: &str, span: &crate::Span) -> Option<Self> {
        if is_screaming_snake_case(name) {
            return None;
        }
        let source_name = demangle(name);
        Some(Self {
            message: format!("constant '{source_name}' should be ALL_UPPER_CASE"),
            hint: format!(
                "rename to '{}'",
                to_snake_case(&source_name).to_ascii_uppercase()
            ),
            span: span.clone(),
        })
    }
}

/// Imports rename private declarations to `sparModule<hex><Name>` / `SparModule<hex><Name>`
/// (see `loader_scope`). Naming rules apply to the original spelling, so look past the prefix.
fn strip_module_mangling(mut name: &str) -> &str {
    // A name imported through several modules is mangled once per hop.
    while let Some(rest) = name
        .strip_prefix("sparModule")
        .or_else(|| name.strip_prefix("SparModule"))
    {
        let hex = rest
            .chars()
            .take_while(|c| matches!(c, '0'..='9' | 'a'..='f'))
            .count();
        if hex == 0 {
            break;
        }
        name = &rest[hex..];
    }
    name
}

pub fn to_pascal_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut cap = true;
    for ch in name.chars() {
        if ch == '_' {
            cap = true;
        } else if cap {
            out.extend(ch.to_uppercase());
            cap = false;
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn to_camel_case(name: &str) -> String {
    let pascal = to_pascal_case(name);
    let mut chars = pascal.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_lowercase().collect::<String>() + chars.as_str(),
    }
}

pub fn pascal_case_hint(name: &str) -> String {
    format!("rename to '{}'", to_pascal_case(name))
}

pub fn to_snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let mut prev_lower = false;
    for ch in name.chars() {
        if ch.is_uppercase() {
            if prev_lower {
                out.push('_');
            }
            out.extend(ch.to_lowercase());
            prev_lower = false;
        } else {
            prev_lower = ch.is_lowercase() || ch.is_ascii_digit();
            out.push(ch);
        }
    }
    out
}

pub fn value_name_hint(name: &str) -> String {
    format!("rename to '{}'", to_snake_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pascal_accepts_single_uppercase_word() {
        assert!(is_pascal_case("Server"));
    }
    #[test]
    fn pascal_accepts_multipart() {
        assert!(is_pascal_case("MetaData"));
    }
    #[test]
    fn pascal_rejects_lowercase_start() {
        assert!(!is_pascal_case("metaData"));
    }
    #[test]
    fn pascal_rejects_snake_case() {
        assert!(!is_pascal_case("meta_data"));
    }
    #[test]
    fn pascal_rejects_empty() {
        assert!(!is_pascal_case(""));
    }

    #[test]
    fn camel_accepts_single_lowercase_word() {
        assert!(is_value_name("port"));
    }
    #[test]
    fn camel_accepts_multipart() {
        assert!(is_value_name("poolSize"));
    }
    #[test]
    fn camel_rejects_uppercase_start() {
        assert!(!is_value_name("PoolSize"));
    }
    #[test]
    fn value_name_accepts_snake_case() {
        assert!(is_value_name("pool_size"));
    }
    #[test]
    fn lower_camel_accepts_words_and_imported_names() {
        assert!(is_lower_camel_case("port"));
        assert!(is_lower_camel_case("poolSize2"));
        assert!(is_lower_camel_case("sparModuleceaf02011e9250b8PoolSize"));
    }
    #[test]
    fn lower_camel_rejects_snake_uppercase_and_empty_names() {
        assert!(!is_lower_camel_case("pool_size"));
        assert!(!is_lower_camel_case("PoolSize"));
        assert!(!is_lower_camel_case(""));
    }
    #[test]
    fn lower_camel_hint_uses_source_spelling() {
        assert_eq!(lower_camel_case_hint("pool_size"), "rename to 'poolSize'");
        assert_eq!(lower_camel_case_hint("PoolSize"), "rename to 'poolSize'");
        assert_eq!(
            lower_camel_case_hint("sparModuleceaf02011e9250b8Pool_Size"),
            "rename to 'poolSize'"
        );
    }
    #[test]
    fn camel_rejects_empty() {
        assert!(!is_value_name(""));
    }

    #[test]
    fn pascal_converts_camel_start() {
        assert_eq!(to_pascal_case("metaData"), "MetaData");
    }
    #[test]
    fn pascal_converts_snake() {
        assert_eq!(to_pascal_case("meta_data"), "MetaData");
    }
    #[test]
    fn pascal_leaves_correct_unchanged() {
        assert_eq!(to_pascal_case("MetaData"), "MetaData");
    }

    #[test]
    fn camel_converts_pascal() {
        assert_eq!(to_camel_case("MetaData"), "metaData");
    }
    #[test]
    fn camel_converts_snake() {
        assert_eq!(to_camel_case("meta_data"), "metaData");
    }
    #[test]
    fn camel_leaves_correct_unchanged() {
        assert_eq!(to_camel_case("poolSize"), "poolSize");
    }

    #[test]
    fn screaming_snake_accepts_module_mangled_names() {
        assert!(is_screaming_snake_case("SparModuleceaf02011e9250b8DIGITS"));
        assert!(!is_screaming_snake_case("SparModuleceaf02011e9250b8Digits"));
        assert!(is_screaming_snake_case(
            "SparModule43a23648dd15b01SparModuleceaf02011e9250b8DIGITS"
        ));
        assert!(!is_screaming_snake_case("Max_Retries"));
    }
    #[test]
    fn hint_pascal_suggests_renamed_form() {
        assert_eq!(pascal_case_hint("metaData"), "rename to 'MetaData'");
    }
    #[test]
    fn hint_camel_suggests_renamed_form() {
        assert_eq!(value_name_hint("MetaData"), "rename to 'meta_data'");
        assert_eq!(to_snake_case("HTTPServer"), "httpserver");
        assert_eq!(to_snake_case("poolSize"), "pool_size");
    }
}

/// Reverses `loader_scope::isolate`'s mangling for display: `SparModule<hex>Name` -> `Name`,
/// `sparModule<hex>Name` -> `name`. The mangled spelling is compiler plumbing and must never reach
/// diagnostics, hovers or completions. Text without mangled names is returned unchanged.
pub fn demangle(text: &str) -> String {
    if !text.contains("arModule") {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        let rest = &text[i..];
        let lower = rest.starts_with("sparModule");
        let upper = rest.starts_with("SparModule");
        let boundary = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if (lower || upper) && boundary {
            let hex_start = i + "sparModule".len();
            let mut j = hex_start;
            while j < bytes.len()
                && (bytes[j].is_ascii_digit() || (b'a'..=b'f').contains(&bytes[j]))
            {
                j += 1;
            }
            // The mangled name always continues with the (upper-cased) first letter of the original.
            if j > hex_start && j < bytes.len() && bytes[j].is_ascii_uppercase() {
                if lower {
                    out.push(bytes[j].to_ascii_lowercase() as char);
                } else {
                    out.push(bytes[j] as char);
                }
                i = j + 1;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod demangle_tests {
    use super::demangle;

    #[test]
    fn strips_mangled_prefixes() {
        assert_eq!(
            demangle("List<SparModulec5a597130d9698afShelve>"),
            "List<Shelve>"
        );
        assert_eq!(demangle("sparModule1f2Request"), "request");
        assert_eq!(
            demangle("fn(a: SparModuleabcHttpClient) -> SparModuleabcHttpClient"),
            "fn(a: HttpClient) -> HttpClient"
        );
        assert_eq!(
            demangle("plain SparModule and MySparModule1aFoo"),
            "plain SparModule and MySparModule1aFoo"
        );
        assert_eq!(demangle("héllo"), "héllo");
    }
}

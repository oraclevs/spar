//! Compiler-owned lint names, codes, and default levels.

use std::collections::BTreeMap;

use crate::Span;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LintLevel {
    Allow,
    Expect,
    Warn,
    Deny,
    Forbid,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LintFix {
    pub span: Span,
    pub replacement: String,
}

#[derive(Debug, Clone)]
pub struct LintDiagnostic {
    pub rule: String,
    pub code: &'static str,
    pub level: LintLevel,
    pub message: String,
    pub span: Span,
    pub related: Vec<(String, Span)>,
    pub explanation: &'static str,
    pub help: String,
    pub fix: Option<LintFix>,
}

impl LintDiagnostic {
    pub fn is_error(&self) -> bool {
        self.level.is_error()
    }
}

/// Compiler defaults, then manifest, then explicit caller policy. A `forbid`
/// level cannot be downgraded by a later layer.
#[derive(Debug, Clone, Default)]
pub struct LintPolicy {
    overrides: BTreeMap<String, LintLevel>,
}

impl LintPolicy {
    pub fn levels(&self) -> BTreeMap<String, LintLevel> {
        self.overrides.clone()
    }

    pub fn level(&self, name: &str) -> Option<LintLevel> {
        let rule = rule(name)?;
        Some(self.overrides.get(name).copied().unwrap_or(rule.default))
    }

    pub fn set(&mut self, name: &str, level: LintLevel) -> Result<(), String> {
        let Some(rule) = rule(name) else {
            return Err(format!("unknown lint rule '{name}'"));
        };
        if self.level(name) == Some(LintLevel::Forbid) && level != LintLevel::Forbid {
            return Err(format!(
                "forbidden lint '{}' cannot be downgraded",
                rule.name
            ));
        }
        self.overrides.insert(name.to_owned(), level);
        Ok(())
    }

    pub fn extend(&mut self, levels: &BTreeMap<String, LintLevel>) -> Result<(), String> {
        for (name, level) in levels {
            self.set(name, *level)?;
        }
        Ok(())
    }
}

impl LintLevel {
    pub fn is_error(self) -> bool {
        matches!(self, Self::Deny | Self::Forbid)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LintRule {
    pub name: &'static str,
    pub code: &'static str,
    pub default: LintLevel,
    pub explanation: &'static str,
    /// Coverage of the current semantic pass. Unsupported rules stay in the
    /// catalog for policy validation and explanation, but emit no findings.
    pub support: LintSupport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LintSupport {
    Partial,
    Unsupported,
}

pub const RULES: &[LintRule] = &[
    LintRule {
        name: "unusedVariable",
        code: "SPAR-L1001",
        default: LintLevel::Deny,
        explanation: "A local binding is never read.",
        support: LintSupport::Partial,
    },
    LintRule {
        name: "unusedImport",
        code: "SPAR-L1002",
        default: LintLevel::Deny,
        explanation: "An imported symbol is never used.",
        support: LintSupport::Partial,
    },
    LintRule {
        name: "unusedAssignment",
        code: "SPAR-L1003",
        default: LintLevel::Deny,
        explanation: "A value written to a binding is replaced before it is read.",
        support: LintSupport::Partial,
    },
    LintRule {
        name: "unusedFunction",
        code: "SPAR-L1004",
        default: LintLevel::Warn,
        explanation: "A private function has no semantic callers.",
        support: LintSupport::Partial,
    },
    LintRule {
        name: "unusedMethod",
        code: "SPAR-L1005",
        default: LintLevel::Warn,
        explanation: "A private method has no semantic callers.",
        support: LintSupport::Partial,
    },
    LintRule {
        name: "unusedStructField",
        code: "SPAR-L1006",
        default: LintLevel::Warn,
        explanation: "A private struct field is never read.",
        support: LintSupport::Partial,
    },
    LintRule {
        name: "unusedParameter",
        code: "SPAR-L1007",
        default: LintLevel::Warn,
        explanation: "A function parameter is never read.",
        support: LintSupport::Partial,
    },
    LintRule {
        name: "unusedMut",
        code: "SPAR-L1008",
        default: LintLevel::Warn,
        explanation: "A mutable binding is never mutated.",
        support: LintSupport::Partial,
    },
    LintRule {
        name: "unusedMustUse",
        code: "SPAR-L1009",
        default: LintLevel::Deny,
        explanation: "A must-use result is discarded without an explicit decision.",
        support: LintSupport::Partial,
    },
    LintRule {
        name: "unreachableCode",
        code: "SPAR-L1010",
        default: LintLevel::Deny,
        explanation: "This statement cannot execute.",
        support: LintSupport::Partial,
    },
    LintRule {
        name: "unreachablePattern",
        code: "SPAR-L1011",
        default: LintLevel::Warn,
        explanation: "A prior pattern already covers this case.",
        support: LintSupport::Partial,
    },
    LintRule {
        name: "deprecatedApi",
        code: "SPAR-L1012",
        default: LintLevel::Warn,
        explanation: "This API is marked deprecated.",
        support: LintSupport::Partial,
    },
    LintRule {
        name: "deadCode",
        code: "SPAR-L1013",
        default: LintLevel::Warn,
        explanation: "A private declaration cannot be reached.",
        support: LintSupport::Partial,
    },
];

pub fn rule(name: &str) -> Option<&'static LintRule> {
    RULES.iter().find(|rule| rule.name == name)
}

pub fn group(name: &str) -> Option<Vec<&'static LintRule>> {
    match name {
        "all" => Some(RULES.iter().collect()),
        "unused" => Some(
            RULES
                .iter()
                .filter(|rule| rule.name.starts_with("unused"))
                .collect(),
        ),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn catalog_has_unique_names_and_codes_and_strict_baseline() {
        let mut names = HashSet::new();
        let mut codes = HashSet::new();
        for rule in RULES {
            assert!(names.insert(rule.name));
            assert!(codes.insert(rule.code));
            assert!(rule.code.starts_with("SPAR-L"));
        }
        for name in [
            "unusedVariable",
            "unusedImport",
            "unusedAssignment",
            "unusedMustUse",
            "unreachableCode",
        ] {
            assert!(rule(name).unwrap().default.is_error());
        }
        assert_eq!(group("unused").unwrap().len(), 9);
        assert!(rule("unknownRule").is_none());
    }
}

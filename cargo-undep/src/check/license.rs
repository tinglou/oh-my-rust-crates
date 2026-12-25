//! SPDX license expression parsing and the hardcoded license policy.
//!
//! The policy intentionally stays small and explicit:
//! * strong/network copyleft and non-commercial/source-available licenses are restricted;
//! * weak copyleft licenses are on a watch list;
//! * `AND` takes the worst operand, while `OR` is acceptable when at least one
//!   alternative is acceptable;
//! * the legacy slash form (`MIT/Apache-2.0`) is treated as `OR`.

use super::model::{LicenseEvaluation, LicenseRisk};

/// Strong/network copyleft licenses treated as restricted.
const RESTRICTED_STRONG: &[&str] = &[
    "GPL-2.0",
    "GPL-2.0-ONLY",
    "GPL-2.0-OR-LATER",
    "GPL-2.0+",
    "GPL-3.0",
    "GPL-3.0-ONLY",
    "GPL-3.0-OR-LATER",
    "GPL-3.0+",
    "AGPL-3.0",
    "AGPL-3.0-ONLY",
    "AGPL-3.0-OR-LATER",
    "AGPL-3.0+",
];

/// Non-commercial or source-available licenses treated as restricted.
const RESTRICTED_NONCOMMERCIAL: &[&str] = &[
    "POLYFORM-NONCOMMERCIAL-1.0.0",
    "BUSL-1.1",
    "ELASTIC-2.0",
    "SSPL-1.0",
];

/// Weak copyleft licenses kept on the watch list.
const WEAK_COPYLEFT: &[&str] = &[
    "LGPL-2.1",
    "LGPL-2.1-ONLY",
    "LGPL-2.1-OR-LATER",
    "LGPL-2.1+",
    "LGPL-3.0",
    "LGPL-3.0-ONLY",
    "LGPL-3.0-OR-LATER",
    "LGPL-3.0+",
    "MPL-2.0",
    "EPL-2.0",
    "CDDL-1.0",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Expr {
    License {
        id: String,
        exception: Option<String>,
    },
    And(Vec<Expr>),
    Or(Vec<Expr>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Ident(String),
    And,
    Or,
    With,
    LParen,
    RParen,
}

impl Token {
    fn from_word(word: &str) -> Result<Self, String> {
        if word.eq_ignore_ascii_case("AND") {
            return Ok(Self::And);
        }
        if word.eq_ignore_ascii_case("OR") {
            return Ok(Self::Or);
        }
        if word.eq_ignore_ascii_case("WITH") {
            return Ok(Self::With);
        }
        if !word
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+' | ':' | '_'))
        {
            return Err(format!("invalid license identifier `{word}`"));
        }
        Ok(Self::Ident(word.to_ascii_uppercase()))
    }
}

fn tokenize(expression: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let mut word = String::new();

    let flush = |word: &mut String, tokens: &mut Vec<Token>| -> Result<(), String> {
        if word.is_empty() {
            return Ok(());
        }
        tokens.push(Token::from_word(word)?);
        word.clear();
        Ok(())
    };

    for ch in expression.chars() {
        match ch {
            '(' => {
                flush(&mut word, &mut tokens)?;
                tokens.push(Token::LParen);
            }
            ')' => {
                flush(&mut word, &mut tokens)?;
                tokens.push(Token::RParen);
            }
            '/' => {
                flush(&mut word, &mut tokens)?;
                tokens.push(Token::Or);
            }
            ch if ch.is_whitespace() => flush(&mut word, &mut tokens)?,
            ch => word.push(ch),
        }
    }
    flush(&mut word, &mut tokens)?;

    if tokens.is_empty() {
        return Err("empty license expression".to_string());
    }
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos).cloned();
        if token.is_some() {
            self.pos += 1;
        }
        token
    }

    fn parse(mut self) -> Result<Expr, String> {
        let expr = self.parse_or()?;
        if self.pos != self.tokens.len() {
            return Err("unexpected trailing tokens in license expression".to_string());
        }
        Ok(expr)
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut operands = vec![self.parse_and()?];
        while matches!(self.peek(), Some(Token::Or)) {
            self.next();
            operands.push(self.parse_and()?);
        }
        Ok(flatten_or(operands))
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut operands = vec![self.parse_with()?];
        while matches!(self.peek(), Some(Token::And)) {
            self.next();
            operands.push(self.parse_with()?);
        }
        Ok(flatten_and(operands))
    }

    fn parse_with(&mut self) -> Result<Expr, String> {
        let primary = self.parse_primary()?;
        if matches!(self.peek(), Some(Token::With)) {
            self.next();
            let Some(Token::Ident(exception)) = self.next() else {
                return Err("expected license exception after WITH".to_string());
            };
            return match primary {
                Expr::License { id, .. } => Ok(Expr::License {
                    id,
                    exception: Some(exception),
                }),
                _ => Err("WITH must follow a single license identifier".to_string()),
            };
        }
        Ok(primary)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Some(Token::Ident(id)) => Ok(Expr::License {
                id,
                exception: None,
            }),
            Some(Token::LParen) => {
                let inner = self.parse_or()?;
                match self.next() {
                    Some(Token::RParen) => Ok(inner),
                    _ => Err("missing closing parenthesis in license expression".to_string()),
                }
            }
            Some(Token::And | Token::Or | Token::With) => {
                Err("operator without a license operand".to_string())
            }
            Some(Token::RParen) => Err("unexpected closing parenthesis".to_string()),
            None => Err("expected a license identifier".to_string()),
        }
    }
}

fn flatten_and(mut operands: Vec<Expr>) -> Expr {
    if operands.len() == 1 {
        return operands.remove(0);
    }
    let mut flattened = Vec::new();
    for operand in operands {
        match operand {
            Expr::And(children) => flattened.extend(children),
            other => flattened.push(other),
        }
    }
    Expr::And(flattened)
}

fn flatten_or(mut operands: Vec<Expr>) -> Expr {
    if operands.len() == 1 {
        return operands.remove(0);
    }
    let mut flattened = Vec::new();
    for operand in operands {
        match operand {
            Expr::Or(children) => flattened.extend(children),
            other => flattened.push(other),
        }
    }
    Expr::Or(flattened)
}

fn parse_expression(expression: &str) -> Result<Expr, String> {
    Parser::new(tokenize(expression)?).parse()
}

fn classify_identifier(id: &str) -> (LicenseRisk, Option<String>) {
    if RESTRICTED_STRONG.contains(&id)
        || RESTRICTED_NONCOMMERCIAL.contains(&id)
        || id.starts_with("CC-BY-NC-")
    {
        return (LicenseRisk::Restricted, Some(id.to_string()));
    }
    if WEAK_COPYLEFT.contains(&id) {
        return (LicenseRisk::WeakCopyleft, Some(id.to_string()));
    }
    (LicenseRisk::Allowed, None)
}

fn risk_rank(risk: LicenseRisk) -> u8 {
    match risk {
        LicenseRisk::Allowed => 0,
        LicenseRisk::WeakCopyleft => 1,
        LicenseRisk::Restricted => 2,
        LicenseRisk::Invalid | LicenseRisk::Missing => 3,
    }
}

fn evaluate_expr(expr: &Expr) -> (LicenseRisk, Vec<String>) {
    match expr {
        Expr::License { id, .. } => {
            let (risk, reason) = classify_identifier(id);
            (risk, reason.into_iter().collect())
        }
        Expr::And(children) => {
            let mut worst = LicenseRisk::Allowed;
            let mut reasons = Vec::new();
            for child in children {
                let (risk, child_reasons) = evaluate_expr(child);
                if risk_rank(risk) > risk_rank(worst) {
                    worst = risk;
                }
                reasons.extend(child_reasons);
            }
            (worst, reasons)
        }
        Expr::Or(children) => {
            let mut best: Option<(LicenseRisk, Vec<String>)> = None;
            for child in children {
                let (risk, reasons) = evaluate_expr(child);
                let replace = match &best {
                    None => true,
                    Some((best_risk, _)) => risk_rank(risk) < risk_rank(*best_risk),
                };
                if replace {
                    best = Some((risk, reasons));
                }
            }
            match best {
                Some((LicenseRisk::Allowed, _)) | None => (LicenseRisk::Allowed, Vec::new()),
                Some((risk, reasons)) => (risk, reasons),
            }
        }
    }
}

fn canonical_expr(expr: &Expr, parent_precedence: u8) -> String {
    match expr {
        Expr::License { id, exception } => match exception {
            Some(exception) => format!("{id} WITH {exception}"),
            None => id.clone(),
        },
        Expr::And(children) => {
            let mut parts: Vec<String> = children
                .iter()
                .map(|child| canonical_expr(child, 2))
                .collect();
            parts.sort();
            let joined = parts.join(" AND ");
            if parent_precedence > 1 {
                format!("({joined})")
            } else {
                joined
            }
        }
        Expr::Or(children) => {
            let mut parts: Vec<String> = children
                .iter()
                .map(|child| canonical_expr(child, 1))
                .collect();
            parts.sort();
            let joined = parts.join(" OR ");
            if parent_precedence > 1 {
                format!("({joined})")
            } else {
                joined
            }
        }
    }
}

/// Evaluate an SPDX-like license expression using the hardcoded policy.
pub fn evaluate_license(expression: &str) -> LicenseEvaluation {
    match parse_expression(expression) {
        Ok(expr) => {
            let (risk, reasons) = evaluate_expr(&expr);
            LicenseEvaluation {
                risk,
                reasons,
                canonical: Some(canonical_expr(&expr, 0)),
            }
        }
        Err(error) => LicenseEvaluation {
            risk: LicenseRisk::Invalid,
            reasons: vec![error],
            canonical: None,
        },
    }
}

/// Return the canonical form of an expression, falling back to trimmed text.
pub fn canonical_form(expression: &str) -> String {
    let trimmed = expression.trim();
    match parse_expression(trimmed) {
        Ok(expr) => canonical_expr(&expr, 0),
        Err(_) => trimmed.to_string(),
    }
}

/// Return `true` when two license expressions differ after canonicalization.
pub fn licenses_differ(from: &str, to: &str) -> bool {
    canonical_form(from) != canonical_form(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn and_warns_when_any_operand_is_restricted() {
        let evaluation = evaluate_license("MIT AND GPL-3.0");
        assert_eq!(evaluation.risk, LicenseRisk::Restricted);
        assert!(
            evaluation
                .reasons
                .iter()
                .any(|reason| reason.contains("GPL-3.0"))
        );
    }

    #[test]
    fn or_is_allowed_when_any_alternative_is_acceptable() {
        let evaluation = evaluate_license("MIT OR GPL-3.0");
        assert_eq!(evaluation.risk, LicenseRisk::Allowed);
        assert!(evaluation.reasons.is_empty());

        let evaluation = evaluate_license("GPL-3.0 OR MIT");
        assert_eq!(evaluation.risk, LicenseRisk::Allowed);
    }

    #[test]
    fn legacy_slash_is_or() {
        let evaluation = evaluate_license("MIT/Apache-2.0");
        assert_eq!(evaluation.risk, LicenseRisk::Allowed);

        let evaluation = evaluate_license("GPL-3.0/MIT");
        assert_eq!(evaluation.risk, LicenseRisk::Allowed);

        let evaluation = evaluate_license("GPL-3.0/AGPL-3.0");
        assert_eq!(evaluation.risk, LicenseRisk::Restricted);
    }

    #[test]
    fn or_with_only_bad_options_reports_the_best_bad_option() {
        let evaluation = evaluate_license("LGPL-2.1 OR GPL-3.0");
        assert_eq!(evaluation.risk, LicenseRisk::WeakCopyleft);
        assert!(
            evaluation
                .reasons
                .iter()
                .any(|reason| reason.contains("LGPL-2.1"))
        );

        let evaluation = evaluate_license("GPL-3.0 OR AGPL-3.0");
        assert_eq!(evaluation.risk, LicenseRisk::Restricted);
    }

    #[test]
    fn weak_copyleft_list() {
        for license in ["LGPL-2.1", "LGPL-3.0", "MPL-2.0", "EPL-2.0", "CDDL-1.0"] {
            assert_eq!(evaluate_license(license).risk, LicenseRisk::WeakCopyleft);
        }
        assert_eq!(
            evaluate_license("MPL-2.0 AND MIT").risk,
            LicenseRisk::WeakCopyleft
        );
    }

    #[test]
    fn restricted_lists() {
        for license in [
            "GPL-2.0",
            "GPL-2.0-only",
            "GPL-2.0-or-later",
            "GPL-3.0",
            "GPL-3.0-only",
            "GPL-3.0-or-later",
            "AGPL-3.0",
            "AGPL-3.0-only",
            "AGPL-3.0-or-later",
            "CC-BY-NC-4.0",
            "CC-BY-NC-SA-4.0",
            "PolyForm-Noncommercial-1.0.0",
            "BUSL-1.1",
            "Elastic-2.0",
            "SSPL-1.0",
        ] {
            assert_eq!(
                evaluate_license(license).risk,
                LicenseRisk::Restricted,
                "{license}"
            );
        }
    }

    #[test]
    fn handles_parentheses_with_exception_and_common_licenses() {
        assert_eq!(
            evaluate_license("(MIT OR Apache-2.0) AND BSD-3-Clause").risk,
            LicenseRisk::Allowed
        );
        assert_eq!(
            evaluate_license("Apache-2.0 WITH LLVM-exception").risk,
            LicenseRisk::Allowed
        );
        assert_eq!(
            evaluate_license("MIT AND (Apache-2.0 OR GPL-3.0)").risk,
            LicenseRisk::Allowed
        );
        assert_eq!(
            evaluate_license("MIT OR (Apache-2.0 AND GPL-3.0)").risk,
            LicenseRisk::Allowed
        );
        assert_eq!(
            evaluate_license("MIT AND (Apache-2.0 AND GPL-3.0)").risk,
            LicenseRisk::Restricted
        );
    }

    #[test]
    fn rejects_unrecognized_spdx() {
        assert_eq!(evaluate_license("MIT OR").risk, LicenseRisk::Invalid);
        assert_eq!(
            evaluate_license("MIT, Apache-2.0").risk,
            LicenseRisk::Invalid
        );
        assert_eq!(
            evaluate_license("(MIT OR Apache-2.0").risk,
            LicenseRisk::Invalid
        );
        assert_eq!(evaluate_license("").risk, LicenseRisk::Invalid);
    }

    #[test]
    fn canonicalizes_equivalent_expressions() {
        assert!(!licenses_differ("MIT/Apache-2.0", "Apache-2.0 OR MIT"));
        assert!(!licenses_differ("mit or apache-2.0", "Apache-2.0 OR MIT"));
        assert!(licenses_differ("MIT", "GPL-3.0"));
        assert!(licenses_differ("MIT OR Apache-2.0", "MIT AND Apache-2.0"));
    }
}

//! Linear-time secret and credential redaction for audit logs and diagnostics.

use regex::Regex;
use std::sync::OnceLock;

/// Replacement token inserted in place of detected secrets.
pub const REDACTED_PLACEHOLDER: &str = "[REDACTED]";

struct RedactionPattern {
    regex: Regex,
    replacement: &'static str,
}

fn patterns() -> &'static [RedactionPattern] {
    static PATTERNS: OnceLock<Vec<RedactionPattern>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        vec![
            // 1. PEM private key blocks (multiline).
            RedactionPattern {
                regex: Regex::new(
                    r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
                )
                .expect("valid PEM regex"),
                replacement: REDACTED_PLACEHOLDER,
            },
            // 2. Anthropic / OpenAI / Stripe `sk-*` keys.
            RedactionPattern {
                regex: Regex::new(r"\bsk-ant-[A-Za-z0-9_-]{12,}\b").expect("valid sk-ant regex"),
                replacement: REDACTED_PLACEHOLDER,
            },
            RedactionPattern {
                regex: Regex::new(r"\bsk-[A-Za-z0-9_-]{12,}\b").expect("valid sk regex"),
                replacement: REDACTED_PLACEHOLDER,
            },
            // 3. GitHub classic & fine-grained tokens.
            RedactionPattern {
                regex: Regex::new(r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{16,}\b")
                    .expect("valid gh regex"),
                replacement: REDACTED_PLACEHOLDER,
            },
            RedactionPattern {
                regex: Regex::new(r"\bgithub_pat_[A-Za-z0-9_]{16,}\b")
                    .expect("valid github_pat regex"),
                replacement: REDACTED_PLACEHOLDER,
            },
            // 4. AWS Access Key IDs (`AKIA...`).
            RedactionPattern {
                regex: Regex::new(r"\bAKIA[0-9A-Z]{16}\b").expect("valid AKIA regex"),
                replacement: REDACTED_PLACEHOLDER,
            },
            // 5. `Bearer <token>` headers / strings.
            RedactionPattern {
                regex: Regex::new(r"(?i)\b(Bearer\s+)[A-Za-z0-9._~+/=-]{8,}")
                    .expect("valid bearer regex"),
                replacement: "${1}[REDACTED]",
            },
            // 6. `Authorization: <scheme> <value>` headers (non-Bearer schemes or raw values).
            RedactionPattern {
                regex: Regex::new(
                    r"(?i)\b(Authorization\s*:\s*)(?:(?:Basic|Token|ApiKey)\s+)?([^\s,;'&]+)",
                )
                .expect("valid auth header regex"),
                replacement: "${1}[REDACTED]",
            },
            // 7. Generic key-value secret assignments (`api_key=...`, `token=...`, `password=...`, `secret=...`).
            RedactionPattern {
                regex: Regex::new(
                    r#"(?i)\b((?:api[_-]?key|access[_-]?token|auth[_-]?token|refresh[_-]?token|client[_-]?secret|private[_-]?key|token|password|passwd|secret))(\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,&;'"]+)"#,
                )
                .expect("valid kv secret regex"),
                replacement: "${1}${2}[REDACTED]",
            },
        ]
    })
}

/// Masks known API keys, tokens, Authorization headers, PEM private keys, and key-value secrets
/// in `input` using linear-time regular expressions while preserving diagnostic command structure.
#[must_use]
pub fn redact_secrets(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut current = input.to_owned();
    for pat in patterns() {
        let replaced = pat.regex.replace_all(&current, pat.replacement);
        if let std::borrow::Cow::Owned(updated) = replaced {
            current = updated;
        }
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_all_supported_secret_formats_preserving_structure() {
        let openai_tok = ["sk", "proj", "dummytest1234567890"].join("-");
        let gh_tok = ["ghp", "1234567890abcdefghij"].join("_");
        let aws_key = ["AKIA", "000000000000TEST"].join("");
        let anthropic_tok = ["sk", "ant", "dummytest1234567890"].join("-");
        let bearer_tok = "dummyBearerTokenValue123";
        let cmd = format!(
            "curl -H 'Authorization: Bearer {bearer_tok}' \
             -H 'X-Key: {openai_tok}' \
             https://api.example.com?token={gh_tok} \
             AWS_KEY={aws_key} password=supersecret api_key=\"{anthropic_tok}\""
        );
        let redacted = redact_secrets(&cmd);
        assert!(redacted.contains("curl -H"));
        assert!(redacted.contains("https://api.example.com"));
        assert!(redacted.contains(REDACTED_PLACEHOLDER));
        assert!(!redacted.contains(bearer_tok));
        assert!(!redacted.contains(&openai_tok));
        assert!(!redacted.contains(&gh_tok));
        assert!(!redacted.contains(&aws_key));
        assert!(!redacted.contains("supersecret"));
        assert!(!redacted.contains(&anthropic_tok));
    }

    #[test]
    fn redacts_multiline_pem_private_key_blocks() {
        let begin = ["-----BEGIN ", "RSA PRIVATE KEY", "-----"].concat();
        let end = ["-----END ", "RSA PRIVATE KEY", "-----"].concat();
        let pem = format!("prefix\n{begin}\nDUMMYBASE64BODY123456\n{end}\nsuffix");
        let redacted = redact_secrets(&pem);
        assert_eq!(redacted, "prefix\n[REDACTED]\nsuffix");
    }
}

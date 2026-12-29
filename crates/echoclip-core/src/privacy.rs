//! In-memory Privacy Firewall.
//!
//! Runs before OCR, embedding generation and SQLite writes. Nothing here logs,
//! stores or returns the content it inspects: callers only learn a [`BlockReason`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, PoisonError, RwLock};

use regex::Regex;
use serde::{Deserialize, Serialize};

/// Applications and window titles that are never captured.
pub const DEFAULT_BLOCKLIST: &[&str] = &[
    "Bitwarden",
    "KeePass",
    "1Password",
    "LastPass",
    "InPrivate",
    "Incognito",
    "Navegação anônima",
];

const DEFAULT_ENTROPY_THRESHOLD: f64 = 3.85;
const DEFAULT_MIN_ENTROPY_TOKEN_LEN: usize = 20;
/// Entropy at which two character classes are enough to flag any token.
const VERY_HIGH_ENTROPY: f64 = 4.2;
/// Share of a token's alphanumerics found in word-like runs above which it is
/// treated as an identifier rather than a random secret.
const WORDLIKE_SHARE: f64 = 0.5;
/// Letter/digit alternations in one unbroken run that mark it as random, however
/// word-like its letters happen to look.
const RANDOM_RUN_SWITCHES: usize = 5;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FirewallConfig {
    pub blocklist: Vec<String>,
    pub entropy_enabled: bool,
    pub entropy_threshold: f64,
    pub min_entropy_token_len: usize,
}

impl Default for FirewallConfig {
    fn default() -> Self {
        Self {
            blocklist: DEFAULT_BLOCKLIST.iter().map(|s| (*s).to_owned()).collect(),
            entropy_enabled: true,
            entropy_threshold: DEFAULT_ENTROPY_THRESHOLD,
            min_entropy_token_len: DEFAULT_MIN_ENTROPY_TOKEN_LEN,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum BlockReason {
    /// Holds the matched blocklist pattern, never the window title.
    BlockedApp(String),
    OpenAiApiKey,
    GitHubToken,
    AwsAccessKey,
    JwtToken,
    PemPrivateKey,
    ConnectionStringWithPassword,
    CreditCard,
    HighEntropySecret,
    OsExclusionFlag,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirewallDecision {
    Allowed,
    Blocked { reason: BlockReason },
}

/// Compiles a pattern that is a literal in this file.
fn pattern(source: &str) -> Regex {
    // Invariant: every pattern is a constant exercised by the unit tests.
    Regex::new(source).expect("built-in firewall pattern must compile")
}

static SECRET_PATTERNS: LazyLock<Vec<(BlockReason, Regex)>> = LazyLock::new(|| {
    vec![
        (
            BlockReason::OpenAiApiKey,
            pattern(r"\b(?:sk-proj-[A-Za-z0-9_-]{20,}|sk-[A-Za-z0-9]{20,})\b"),
        ),
        (
            BlockReason::GitHubToken,
            pattern(
                r"\b(?:(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,})\b",
            ),
        ),
        (
            BlockReason::AwsAccessKey,
            pattern(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
        ),
        (
            BlockReason::JwtToken,
            pattern(r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b"),
        ),
        (
            BlockReason::PemPrivateKey,
            pattern(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----"),
        ),
        (
            // The username may be empty, as in `redis://:password@host`.
            BlockReason::ConnectionStringWithPassword,
            pattern(
                r"(?i)\b(?:postgres|postgresql|mongodb|mongodb\+srv|mysql|mariadb|redis|rediss|amqp|amqps)://[^:\s/@]*:[^@\s/]+@",
            ),
        ),
    ]
});

static DIGIT_SEQUENCE: LazyLock<Regex> = LazyLock::new(|| pattern(r"[0-9]+(?:[ -][0-9]+)*"));

static UUID: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b")
});

static URL: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"(?i)\b(?:(?:https?|ftp|file)://|mailto:)[^\s"'<>`]*"#));

/// A password in the userinfo of a URL of any scheme.
static URL_PASSWORD: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)\b[a-z][a-z0-9+.-]*://[^/\s?#:@]*:[^/\s?#@]+@"));

/// A non-empty query or fragment parameter that carries a credential.
static SENSITIVE_URL_PARAM: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i)[?&#;](?:access_token|token|api_key|apikey|key|secret|password|pwd|auth|sig|signature|session|code|client_secret)=[^&#;\s]+",
    )
});

/// A long hex value or UUID shortly after a label that names a secret.
static LABELLED_HEX_SECRET: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i)(?:key|token|secret|auth|authorization|api|password|bearer|session(?:id)?|sig|signature)s?(?:[^a-z0-9]|[^a-z0-9].{0,40}?[^a-z0-9])(?:[0-9a-f]{32,}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})(?:[^a-z0-9]|$)",
    )
});

/// Hex long enough to be a 256-bit key even without a label.
static LONG_HEX: LazyLock<Regex> = LazyLock::new(|| pattern(r"\b[0-9a-fA-F]{64,}\b"));

/// Separates random hex from padding such as a run of zeros.
const MIN_HEX_ENTROPY: f64 = 3.0;

/// Abbreviated hashes, as in asset filenames. Longer hex keys are still scanned.
static SHORT_HASH: LazyLock<Regex> = LazyLock::new(|| pattern(r"\b[0-9a-fA-F]{7,20}\b"));

/// Drive-letter paths, and Unix paths that are rooted or explicitly relative.
static PATH: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r#"(?:\b[A-Za-z]:[\\/]|(?:^|[\s"'=(])(?:\.{1,2}/|~/|/[A-Za-z0-9._-]+/))[^\s"'<>|]*"#)
});

/// Returns `true` if `digits` (ASCII digits only) passes the Luhn checksum.
pub fn is_valid_luhn(digits: &str) -> bool {
    if digits.is_empty() {
        return false;
    }
    let mut sum = 0u32;
    for (i, c) in digits.chars().rev().enumerate() {
        let Some(mut d) = c.to_digit(10) else {
            return false;
        };
        if i % 2 == 1 {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum = (sum + d % 10) % 10;
    }
    sum == 0
}

/// Shannon entropy of `s` in bits per character.
pub fn shannon_entropy(s: &str) -> f64 {
    let mut chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return 0.0;
    }
    chars.sort_unstable();
    let total = chars.len() as f64;
    chars
        .chunk_by(|a, b| a == b)
        .map(|run| {
            let p = run.len() as f64 / total;
            -p * p.log2()
        })
        .sum()
}

/// Card numbers in their usual layouts. Issuer prefixes 2-6 cover the major
/// networks and keep epoch-millisecond timestamps from matching.
fn is_card(groups: &[&str]) -> bool {
    let lengths: Vec<usize> = groups.iter().map(|g| g.len()).collect();
    let layout_ok = matches!(
        lengths.as_slice(),
        [13..=19] | [4, 4, 4, 4] | [4, 4, 4, 4, 1..=3] | [4, 6, 4] | [4, 6, 5]
    );
    layout_ok
        && matches!(groups[0].as_bytes().first(), Some(b'2'..=b'6'))
        && is_valid_luhn(&groups.concat())
}

fn contains_credit_card(text: &str) -> bool {
    let is_glue = |c: char| c.is_alphanumeric() || c == '_';
    DIGIT_SEQUENCE.find_iter(text).any(|m| {
        let mut before = text[..m.start()].chars().rev();
        // Digits glued to letters or following a decimal point are not cards.
        let glued_before = match before.next() {
            Some('.') => before.next().is_some_and(|c| c.is_ascii_digit()),
            Some(c) => is_glue(c),
            None => false,
        };
        let glued_after = text[m.end()..].chars().next().is_some_and(is_glue);
        let groups: Vec<&str> = m.as_str().split([' ', '-']).collect();
        (0..groups.len()).any(|start| {
            (start + 1..=groups.len().min(start + 5)).any(|end| {
                !(start == 0 && glued_before)
                    && !(end == groups.len() && glued_after)
                    && is_card(&groups[start..end])
            })
        })
    })
}

/// A letter run long enough to be a word and containing a vowel. Base64 text is
/// full of letter runs, but they rarely have vowels.
fn is_word(run: &[char]) -> bool {
    run.len() >= 3 && run.iter().any(|c| "aeiouAEIOU".contains(*c))
}

/// Share of the alphanumeric characters that sit in word-like runs: lowercase or
/// Capitalized words, or numbers of two or more digits.
/// All-caps words count only in tokens without any lowercase letter.
fn wordlike_share(token: &str) -> f64 {
    let chars: Vec<char> = token.chars().collect();
    let has_lower = chars.iter().any(|c| c.is_lowercase());
    let total = chars.iter().filter(|c| c.is_alphanumeric()).count();
    if total == 0 {
        return 0.0;
    }
    let mut wordlike = 0;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let mut end = i + 1;
        let run_of = |from: usize, test: fn(char) -> bool| {
            from + chars[from..].iter().take_while(|&&c| test(c)).count()
        };
        if c.is_numeric() {
            end = run_of(i, char::is_numeric);
            if end - i >= 2 {
                wordlike += end - i;
            }
        } else if c.is_lowercase() {
            end = run_of(i, char::is_lowercase);
            if is_word(&chars[i..end]) {
                wordlike += end - i;
            }
        } else if c.is_uppercase() {
            if chars.get(end).is_some_and(|c| c.is_lowercase()) {
                end = run_of(end, char::is_lowercase);
                if is_word(&chars[i..end]) {
                    wordlike += end - i;
                }
            } else {
                end = run_of(i, char::is_uppercase);
                // In `HTMLParser` the last capital starts the next word.
                if end - i > 1 && chars.get(end).is_some_and(|c| c.is_lowercase()) {
                    end -= 1;
                }
                if !has_lower && is_word(&chars[i..end]) {
                    wordlike += end - i;
                }
            }
        }
        i = end;
    }
    wordlike as f64 / total as f64
}

/// Whether the token has a long alphanumeric run, other than hex, that keeps
/// switching between letters and digits.
fn has_random_run(token: &str, min_len: usize) -> bool {
    token
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|run| {
            let switches = run
                .as_bytes()
                .windows(2)
                .filter(|pair| pair[0].is_ascii_digit() != pair[1].is_ascii_digit())
                .count();
            run.len() >= min_len
                && switches >= RANDOM_RUN_SWITCHES
                && !run.chars().all(|c| c.is_ascii_hexdigit())
        })
}

fn is_high_entropy_token(token: &str, config: &FirewallConfig) -> bool {
    if token.chars().count() < config.min_entropy_token_len || token.matches('\\').count() >= 2 {
        return false;
    }
    let classes = [
        token.chars().any(char::is_lowercase),
        token.chars().any(char::is_uppercase),
        token.chars().any(|c| c.is_ascii_digit()),
        token.chars().any(|c| !c.is_alphanumeric()),
    ]
    .into_iter()
    .filter(|present| *present)
    .count();
    let random_run = has_random_run(token, config.min_entropy_token_len);
    let looks_like_words = !random_run && wordlike_share(token) >= WORDLIKE_SHARE;
    if classes < 2 || looks_like_words {
        return false;
    }
    let entropy = shannon_entropy(token);
    // A random run is evidence of its own, like a third character class.
    ((classes >= 3 || random_run) && entropy >= config.entropy_threshold)
        || entropy >= VERY_HIGH_ENTROPY
}

fn contains_high_entropy_secret(text: &str, config: &FirewallConfig) -> bool {
    // Known shapes are masked first: splitting on `:` or `=` would destroy them.
    let masked = URL.replace_all(text, " ");
    let masked = UUID.replace_all(&masked, " ");
    let masked = PATH.replace_all(&masked, " ");
    let masked = SHORT_HASH.replace_all(&masked, " ");
    masked
        .split(|c: char| c.is_whitespace() || "\"'`=:,;()[]{}<>|&?".contains(c))
        .map(|token| token.trim_matches(['.', '!']))
        .any(|token| is_high_entropy_token(token, config))
}

fn detect_secret(text: &str, config: &FirewallConfig) -> Option<BlockReason> {
    if let Some((reason, _)) = SECRET_PATTERNS.iter().find(|(_, re)| re.is_match(text)) {
        return Some(reason.clone());
    }
    // Checked on the raw text: the entropy scan masks URLs and UUIDs.
    if URL_PASSWORD.is_match(text) {
        return Some(BlockReason::ConnectionStringWithPassword);
    }
    if URL
        .find_iter(text)
        .any(|url| SENSITIVE_URL_PARAM.is_match(url.as_str()))
        || LABELLED_HEX_SECRET.is_match(text)
        || (config.entropy_enabled
            && LONG_HEX
                .find_iter(text)
                .any(|hex| shannon_entropy(hex.as_str()) >= MIN_HEX_ENTROPY))
    {
        return Some(BlockReason::HighEntropySecret);
    }
    if contains_credit_card(&UUID.replace_all(text, " ")) {
        return Some(BlockReason::CreditCard);
    }
    (config.entropy_enabled && contains_high_entropy_secret(text, config))
        .then_some(BlockReason::HighEntropySecret)
}

/// Lowercases and removes Portuguese diacritics, composed or decomposed.
pub(crate) fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .filter(|c| !('\u{0300}'..='\u{036f}').contains(c))
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            other => other,
        })
        .collect()
}

fn detect_blocked_app(
    source_app: Option<&str>,
    window_title: Option<&str>,
    config: &FirewallConfig,
) -> Option<BlockReason> {
    let haystacks: Vec<String> = [source_app, window_title]
        .into_iter()
        .flatten()
        .map(fold)
        .collect();
    config
        .blocklist
        .iter()
        .find(|entry| {
            let needle = fold(entry.trim());
            !needle.is_empty() && haystacks.iter().any(|h| h.contains(&needle))
        })
        .map(|entry| BlockReason::BlockedApp(entry.clone()))
}

/// Thread-safe firewall with a per-session count of blocked captures.
#[derive(Debug)]
pub struct PrivacyFirewall {
    config: RwLock<FirewallConfig>,
    blocked: AtomicU64,
}

impl PrivacyFirewall {
    pub fn new(config: FirewallConfig) -> Self {
        Self {
            config: RwLock::new(config),
            blocked: AtomicU64::new(0),
        }
    }

    pub fn default_firewall() -> Self {
        Self::new(FirewallConfig::default())
    }

    pub fn config(&self) -> FirewallConfig {
        self.config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn update_config(&self, config: FirewallConfig) {
        *self.config.write().unwrap_or_else(PoisonError::into_inner) = config;
    }

    pub fn blocked_count(&self) -> u64 {
        self.blocked.load(Ordering::Relaxed)
    }

    /// Counts a block decided elsewhere, such as an OS clipboard exclusion flag.
    pub fn record_external_block(&self, reason: &BlockReason) -> FirewallDecision {
        self.decide(Some(reason.clone()))
    }

    /// Checks the application name and window title against the blocklist.
    pub fn inspect_context(
        &self,
        source_app: Option<&str>,
        window_title: Option<&str>,
    ) -> FirewallDecision {
        let config = self.config();
        self.decide(detect_blocked_app(source_app, window_title, &config))
    }

    /// Checks the context, then scans the text, window title and application
    /// name for secrets, since all three are persisted.
    pub fn inspect_text(
        &self,
        text: &str,
        source_app: Option<&str>,
        window_title: Option<&str>,
    ) -> FirewallDecision {
        let config = self.config();
        let reason = detect_blocked_app(source_app, window_title, &config).or_else(|| {
            [Some(text), window_title, source_app]
                .into_iter()
                .flatten()
                .find_map(|value| detect_secret(value, &config))
        });
        self.decide(reason)
    }

    fn decide(&self, reason: Option<BlockReason>) -> FirewallDecision {
        match reason {
            Some(reason) => {
                self.blocked.fetch_add(1, Ordering::Relaxed);
                FirewallDecision::Blocked { reason }
            }
            None => FirewallDecision::Allowed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inspect(text: &str) -> FirewallDecision {
        PrivacyFirewall::default_firewall().inspect_text(text, None, None)
    }

    fn assert_blocked(text: &str, reason: BlockReason) {
        // The message names the expected reason only, never the inspected text.
        assert_eq!(
            inspect(text),
            FirewallDecision::Blocked {
                reason: reason.clone()
            },
            "expected {reason:?}"
        );
    }

    // Fake secrets are assembled at compile time so repository scanners ignore them.
    const OPENAI: &str = concat!("sk-", "abcdefghijklmnopqrstuvwx1234");
    const OPENAI_PROJECT: &str = concat!("sk-", "proj-Ab12_cd34-Ef56gh78Ij90kl");
    const GITHUB: &str = concat!("ghp", "_abcdefghijklmnopqrstuvwxyz0123456789");
    const GITHUB_PAT: &str = concat!("github", "_pat_11ABCDEFG0abcdefghij_klmnopqrstuvwxyz");
    const AWS: &str = concat!("AKIA", "IOSFODNN7EXAMPLE");
    const JWT: &str = concat!(
        "eyJ",
        "hbGciOiJIUzI1NiJ9.",
        "eyJ",
        "zdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N"
    );

    #[test]
    fn every_secret_type_reports_its_reason() {
        assert_blocked(OPENAI, BlockReason::OpenAiApiKey);
        assert_blocked(OPENAI_PROJECT, BlockReason::OpenAiApiKey);
        assert_blocked(GITHUB, BlockReason::GitHubToken);
        assert_blocked(GITHUB_PAT, BlockReason::GitHubToken);
        assert_blocked(AWS, BlockReason::AwsAccessKey);
        assert_blocked(JWT, BlockReason::JwtToken);
        assert_blocked(
            concat!("-----BEGIN RSA ", "PRIVATE KEY-----\nabc"),
            BlockReason::PemPrivateKey,
        );
        for url in [
            concat!("postgres://admin:", "hunter2@db.local:5432/app"),
            concat!("mongodb+srv://user:", "pw@cluster.example.net"),
            concat!("redis://:", "pw@localhost:6379"),
        ] {
            assert_blocked(url, BlockReason::ConnectionStringWithPassword);
        }
    }

    #[test]
    fn secrets_in_window_titles_are_blocked() {
        let firewall = PrivacyFirewall::default_firewall();
        let decision = firewall.inspect_text("hello", Some("Terminal"), Some(GITHUB));
        assert_eq!(
            decision,
            FirewallDecision::Blocked {
                reason: BlockReason::GitHubToken
            }
        );
    }

    #[test]
    fn valid_cards_are_blocked_in_common_layouts() {
        for card in [
            "4111111111111111",
            "4111 1111 1111 1111",
            "4111-1111-1111-1111",
            "5500 0000 0000 0004",
            "378282246310005",
            "3782 822463 10005",
            "4222222222222",
            "card: 4111 1111 1111 1111 12/28",
            "4111 1111 1111 1111 123",
            "qty 2 4111 1111 1111 1111",
        ] {
            assert_blocked(card, BlockReason::CreditCard);
        }
    }

    #[test]
    fn non_cards_are_allowed() {
        for text in [
            "4111 1111 1111 1112",
            "1234567890123456",
            "0000000000000000",
            "1700000000006",
            "order id 41111111111111111111111",
            "hash a4111111111111111f",
            "pi = 3.4111111111111111",
        ] {
            assert_eq!(inspect(text), FirewallDecision::Allowed, "{text}");
        }
        assert!(is_valid_luhn("79927398713"));
        assert!(!is_valid_luhn("79927398710"));
        assert!(!is_valid_luhn(""));
    }

    #[test]
    fn random_tokens_and_passwords_are_blocked() {
        for secret in [
            concat!("q8Zr2LmX9vTb4NcY7pWd", "3KjH6sFg1AeU"),
            concat!("wJalrXUtnFEMI/K7MDENG/", "bPxRfiCYEXAMPLEKEY"),
            concat!("dGhpcyBpcyBhIHZlcnkg", "c2VjcmV0IHBhc3N3b3Jk+/9x=="),
            concat!("password=Xk9#mQ2$vL7@", "nR4!pT8^wZ3&"),
            concat!("API_TOKEN: \"Zx81Kq0PmT5v", "Rb2NcY6hLs9D\""),
            concat!("{\"secret\":\"f7Gk2Lp9Qw4E", "r8Ty1Ui6Op3As\"}"),
            concat!("k3j9x7q2m5v8b1n4z6h0", "w2e5r8t1y4u7"),
        ] {
            assert_blocked(secret, BlockReason::HighEntropySecret);
        }
    }

    #[test]
    fn most_generated_tokens_are_blocked() {
        const LOWER: &str = "abcdefghijklmnopqrstuvwxyz";
        const UPPER: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let alphabets = [
            format!("{LOWER}0123456789"),
            format!("{UPPER}234567"),
            format!("{UPPER}{LOWER}0123456789"),
            format!("{UPPER}{LOWER}0123456789+/"),
        ];
        // Fixed-seed xorshift keeps the sample reproducible.
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let config = FirewallConfig::default();
        for alphabet in alphabets {
            let symbols: Vec<char> = alphabet.chars().collect();
            let blocked = (0..500)
                .filter(|_| {
                    let token: String = (0..40)
                        .map(|_| symbols[(next() % symbols.len() as u64) as usize])
                        .collect();
                    contains_high_entropy_secret(&token, &config)
                })
                .count();
            assert!(blocked >= 475, "{blocked}/500 for {alphabet}");
        }
    }

    #[test]
    fn ordinary_content_is_allowed() {
        for text in [
            "https://example.com/docs/Guide2/getting-started?utm_source=newsletter&id=12345#Part-2",
            "See <https://github.com/rust-lang/rust/pull/123456/files> please",
            "mailto:someone.Else2024@example.com",
            r"C:\Users\Maria\AppData\Local\EchoClip\images\2024-01-15_Screenshot.png",
            r"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools",
            "/usr/local/lib/python3.11/site-packages/numpy/__init__.py",
            "./target/x86_64-unknown-linux-gnu/release/echoclip",
            "src/components/SearchResults/ResultItem2.tsx",
            "550e8400-e29b-41d4-a716-446655440000",
            "main.4c51dc6a9f0e8b7d.js",
            "dist/assets/styles-4c51dc6a9f0e8b7d.css",
            "feature-4c51dc6a9f0e8b7d",
            "commit 4c51dc6a9f0e8b7d6c5a4938271605f4e3d2c1b0",
            "use std::collections::HashMap;\nlet mut counts: HashMap<String, u64> = HashMap::new();",
            "const getUserById2FromDatabase = async (userId: string) => fetchJson(`/api/users/${userId}`);",
            "def calculate_total_price_v2(items, tax_rate=0.175): return sum(i.price for i in items)",
            "{\"name\":\"echoclip-core\",\"version\":\"0.1.0\",\"features\":[\"bundled\"],\"count\":42}",
            "MAX_RETRY_COUNT_V2_LIMIT x86_64-pc-windows-msvc AbstractSingletonProxyFactoryBean",
            "A configuração do coração da aplicação não exige ação imediata; atenção às exceções.",
            "Meeting at 14:30 on 2024-03-15, room B-204. Total: R$ 1.234,56",
        ] {
            assert_eq!(inspect(text), FirewallDecision::Allowed, "{text}");
        }
    }

    #[test]
    fn blocklisted_apps_and_titles_are_blocked() {
        let firewall = PrivacyFirewall::default_firewall();
        for name in [
            "bitwarden",
            "KeePassXC",
            "1Password",
            "LASTPASS",
            "New InPrivate window - Edge",
            "New Incognito tab",
            "NAVEGAÇÃO ANÔNIMA",
            "navegacao anonima",
        ] {
            assert!(
                matches!(
                    firewall.inspect_context(None, Some(name)),
                    FirewallDecision::Blocked {
                        reason: BlockReason::BlockedApp(_)
                    }
                ),
                "{name}"
            );
        }
        for name in ["VS Code", "Firefox", "Windows Terminal"] {
            let decision = firewall.inspect_context(Some(name), Some(name));
            assert_eq!(decision, FirewallDecision::Allowed);
        }
    }

    #[test]
    fn block_reason_carries_the_pattern_not_the_title() {
        let firewall = PrivacyFirewall::default_firewall();
        let decision = firewall.inspect_context(None, Some("My bank vault - Bitwarden"));
        assert_eq!(
            decision,
            FirewallDecision::Blocked {
                reason: BlockReason::BlockedApp("Bitwarden".into())
            }
        );
    }

    #[test]
    fn counter_counts_each_block_once_without_leaking() {
        let firewall = PrivacyFirewall::default_firewall();
        let secret = firewall.inspect_text(OPENAI, None, None);
        let app = firewall.inspect_text("hi", Some("KeePass"), None);
        firewall.inspect_text("hi", None, None);
        firewall.record_external_block(&BlockReason::OsExclusionFlag);
        assert_eq!(firewall.blocked_count(), 3);
        let debug = format!("{secret:?}{app:?}{firewall:?}");
        assert!(!debug.contains(OPENAI));
    }

    #[test]
    fn disabling_entropy_keeps_other_detectors() {
        let firewall = PrivacyFirewall::default_firewall();
        firewall.update_config(FirewallConfig {
            entropy_enabled: false,
            blocklist: vec![String::new()],
            ..FirewallConfig::default()
        });
        assert!(!firewall.config().entropy_enabled);
        let random = concat!("q8Zr2LmX9vTb4NcY7pWd", "3KjH6sFg1AeU");
        assert_eq!(
            firewall.inspect_text(random, Some("Firefox"), None),
            FirewallDecision::Allowed
        );
        for text in [AWS, "4111111111111111"] {
            assert_ne!(
                firewall.inspect_text(text, None, None),
                FirewallDecision::Allowed
            );
        }
    }

    #[test]
    fn config_round_trips_through_json() {
        let json = serde_json::to_string(&FirewallConfig::default()).expect("serialize");
        let back: FirewallConfig = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, FirewallConfig::default());
    }

    #[test]
    fn entropy_of_simple_strings() {
        assert_eq!(shannon_entropy(""), 0.0);
        assert_eq!(shannon_entropy("aaaa"), 0.0);
        assert!((shannon_entropy("abcd") - 2.0).abs() < 1e-9);
    }
}

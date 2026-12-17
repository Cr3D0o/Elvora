use crate::hash::sha256_bytes;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// The metadata covered by a manifest fingerprint.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestMetadata {
    #[serde(rename = "titleID")]
    pub title_id: String,
    pub build: String,
    pub identity: String,
    pub mode: String,
    pub source_run_token: String,
    pub recorded_at_millis: i64,
}

/// A request to normalize keys, apply the first-pass cap and fingerprint a pipeline manifest.
#[derive(Debug, Clone, Deserialize)]
pub struct ManifestBuildRequest {
    #[serde(flatten)]
    pub metadata: ManifestMetadata,
    pub keys: Vec<String>,
    pub limit: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestBuildResult {
    pub keys: Vec<String>,
    pub truncated: bool,
    pub fingerprint: String,
}

/// A request to validate stored keys and the stored fingerprint of a decoded manifest.
#[derive(Debug, Clone, Deserialize)]
pub struct ManifestVerifyRequest {
    #[serde(flatten)]
    pub metadata: ManifestMetadata,
    pub keys: Vec<String>,
    pub truncated: bool,
    pub fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestVerifyResult {
    pub keys_valid: bool,
    pub fingerprint_valid: bool,
}

/// Keeps the first occurrence of every 32-hex key in source order. Empty and invalid lines are
/// dropped, matching the launcher's previous behavior.
pub fn normalize_keys(raw: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    for line in raw {
        let value = line.trim().to_lowercase();
        let valid = value.chars().count() == 32
            && value.chars().all(|character| character.is_ascii_hexdigit());
        if valid && seen.insert(value.clone()) {
            keys.push(value);
        }
    }
    keys
}

/// Canonical, deterministic bytes for the manifest fingerprint. The timestamp is milliseconds
/// since 1970 so an encode/decode round trip does not change the value.
fn fingerprint(metadata: &ManifestMetadata, keys: &[String], truncated: bool) -> String {
    let mut text = String::from("vx-manifest\x001\x00");
    text.push_str(&metadata.title_id);
    text.push('\0');
    text.push_str(&metadata.build);
    text.push('\0');
    text.push_str(&metadata.identity);
    text.push('\0');
    text.push_str(&metadata.mode);
    text.push('\0');
    text.push_str(&metadata.source_run_token);
    text.push('\0');
    text.push_str(&metadata.recorded_at_millis.to_string());
    text.push('\0');
    text.push(if truncated { '1' } else { '0' });
    text.push('\0');
    text.push_str(&keys.len().to_string());
    for key in keys {
        text.push('\0');
        text.push_str(key);
    }
    sha256_bytes(text.as_bytes())
}

pub fn build(request: &ManifestBuildRequest) -> ManifestBuildResult {
    let normalized = normalize_keys(&request.keys);
    let truncated = normalized.len() as i64 > request.limit;
    let take = usize::try_from(request.limit.max(0)).unwrap_or(usize::MAX);
    let keys: Vec<String> = normalized.into_iter().take(take).collect();
    let fingerprint = fingerprint(&request.metadata, &keys, truncated);
    ManifestBuildResult {
        keys,
        truncated,
        fingerprint,
    }
}

pub fn verify(request: &ManifestVerifyRequest) -> ManifestVerifyResult {
    let normalized = normalize_keys(&request.keys);
    let keys_valid = normalized == request.keys;
    let expected = fingerprint(&request.metadata, &request.keys, request.truncated);
    ManifestVerifyResult {
        keys_valid,
        fingerprint_valid: expected == request.fingerprint,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(character: char) -> String {
        String::from(character).repeat(32)
    }

    fn metadata() -> ManifestMetadata {
        ManifestMetadata {
            title_id: "PPSA01234".to_owned(),
            build: "01.002.000".to_owned(),
            identity: "identity".to_owned(),
            mode: "optimised".to_owned(),
            source_run_token: "run-token".to_owned(),
            recorded_at_millis: 1_700_000_000_123,
        }
    }

    fn request(keys: Vec<String>, limit: i64) -> ManifestBuildRequest {
        ManifestBuildRequest {
            metadata: metadata(),
            keys,
            limit,
        }
    }

    #[test]
    fn build_normalizes_keys_and_matches_the_legacy_fingerprint() {
        let raw = vec![
            format!("  {}  ", key('A')),
            key('b').to_uppercase(),
            "not-a-key".to_owned(),
            key('a'),
            String::new(),
            "   ".to_owned(),
            key('b'),
        ];
        let result = build(&request(raw, 2_000));
        assert_eq!(result.keys, vec![key('a'), key('b')]);
        assert!(!result.truncated);
        assert_eq!(
            result.fingerprint,
            "f23998774649daccb51a0c2a9c8f4e5afc8d56f7ef6612af7f4cadbca203f1a8"
        );
    }

    #[test]
    fn build_caps_keys_and_keeps_the_truncated_fingerprint() {
        let result = build(&request(vec![key('a'), key('b'), key('c')], 1));
        assert_eq!(result.keys, vec![key('a')]);
        assert!(result.truncated);
        assert_eq!(
            result.fingerprint,
            "6a7b33e0b7c725773cfff034caab3958de5b1edccdb67f04ed5d61ae5d833cf0"
        );

        let empty = build(&request(vec![key('a')], -1));
        assert!(empty.keys.is_empty());
        assert!(empty.truncated);
    }

    #[test]
    fn normalization_drops_empty_invalid_and_duplicate_lines() {
        assert_eq!(
            normalize_keys(&[String::new(), "   ".to_owned()]),
            Vec::<String>::new()
        );
        assert_eq!(normalize_keys(&["bad".to_owned()]), Vec::<String>::new());
        assert_eq!(
            normalize_keys(&[key('a'), key('a').to_uppercase()]),
            vec![key('a')]
        );
    }

    #[test]
    fn verify_requires_normalized_keys_and_the_exact_fingerprint() {
        let keys = vec![key('a'), key('b')];
        let built = build(&request(keys.clone(), 2_000));
        let verify_request = ManifestVerifyRequest {
            metadata: metadata(),
            keys: keys.clone(),
            truncated: false,
            fingerprint: built.fingerprint.clone(),
        };
        assert_eq!(
            verify(&verify_request),
            ManifestVerifyResult {
                keys_valid: true,
                fingerprint_valid: true,
            }
        );

        let duplicate = ManifestVerifyRequest {
            keys: vec![key('a'), key('a')],
            ..verify_request.clone()
        };
        let result = verify(&duplicate);
        assert!(!result.keys_valid);
        assert!(!result.fingerprint_valid);

        let uppercase = ManifestVerifyRequest {
            keys: vec![key('A'), key('b')],
            ..verify_request.clone()
        };
        assert!(!verify(&uppercase).keys_valid);

        let altered = ManifestVerifyRequest {
            fingerprint: "0".repeat(64),
            ..verify_request
        };
        let result = verify(&altered);
        assert!(result.keys_valid);
        assert!(!result.fingerprint_valid);
    }
}

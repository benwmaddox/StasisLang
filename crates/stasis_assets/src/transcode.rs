//! Per-target image transcoding: `stasis.json` `assets.targets` parsing, override
//! resolution, and the encoder interface. Pixel work lives in `prepare_asset_bundle`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Package families that may carry their own transcode settings.
pub const TRANSCODE_TARGET_KEYS: [&str; 4] = ["desktop", "web", "android", "ios"];

/// Encodes lossless (`quality` = None) or lossy WebP. The build host supplies the encoder;
/// `identity` names its exact version and settings and joins the transcode cache key.
pub trait WebpEncoder {
    fn identity(&self) -> String;
    /// `rgba` is straight (non-premultiplied) RGBA8, `width * height * 4` bytes.
    fn encode_rgba(
        &self,
        width: u32,
        height: u32,
        rgba: &[u8],
        quality: Option<u8>,
    ) -> Result<Vec<u8>, String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TranscodeFormat {
    Png,
    Webp,
    #[serde(alias = "jpeg")]
    Jpg,
}

impl TranscodeFormat {
    pub fn name(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Jpg => "jpg",
        }
    }
}

/// One override entry. A restated `format` replaces the whole choice (so a
/// `webp` override without `quality` is lossless); a `quality`-only override
/// keeps the target's format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscodeOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<TranscodeFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscodeTarget {
    pub format: TranscodeFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<u8>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overrides: BTreeMap<String, TranscodeOverride>,
}

/// The output format and quality for one asset. `quality` None means lossless
/// for WebP and is not used for PNG.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranscodeChoice {
    pub format: TranscodeFormat,
    pub quality: Option<u8>,
}

/// Per-file line of the size report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscodeRecord {
    pub path: String,
    pub format: String,
    pub quality: Option<u8>,
    pub source_bytes: u64,
    pub output_bytes: u64,
    /// Size of the configured encoding when it was not smaller than PNG, so
    /// a PNG shipped instead.
    pub rejected_bytes: Option<u64>,
    /// The PNG that shipped is the untouched master, at its own dimensions.
    pub original: bool,
    pub cache_hit: bool,
    pub encoder: String,
}

/// Parses `assets.targets` from `stasis.json`. Missing means no transcoding.
pub fn parse_transcode_targets(
    targets: Option<&serde_json::Value>,
) -> Result<BTreeMap<String, TranscodeTarget>, String> {
    let Some(targets) = targets else {
        return Ok(BTreeMap::new());
    };
    let object = targets
        .as_object()
        .ok_or_else(|| "assets.targets must be an object keyed by target name".to_string())?;
    let mut parsed = BTreeMap::new();
    for (key, value) in object {
        if !TRANSCODE_TARGET_KEYS.contains(&key.as_str()) {
            return Err(format!(
                "assets.targets.{key} is not a target; use one of {}",
                TRANSCODE_TARGET_KEYS.join(", ")
            ));
        }
        let target: TranscodeTarget = serde_json::from_value(value.clone())
            .map_err(|error| format!("invalid assets.targets.{key}: {error}"))?;
        validate_target(key, &target)?;
        parsed.insert(key.clone(), target);
    }
    Ok(parsed)
}

fn validate_target(key: &str, target: &TranscodeTarget) -> Result<(), String> {
    check_choice(
        key,
        &choice_of(target.format, target.quality),
        "assets.targets",
    )?;
    for (pattern, entry) in &target.overrides {
        validate_glob(pattern)?;
        if entry.format.is_none() && entry.quality.is_none() {
            return Err(format!(
                "assets.targets.{key}.overrides[{pattern}] sets neither format nor quality"
            ));
        }
        let effective = effective_choice(target, entry);
        check_choice(
            key,
            &effective,
            &format!("assets.targets.{key}.overrides[{pattern}]"),
        )?;
    }
    Ok(())
}

fn choice_of(format: TranscodeFormat, quality: Option<u8>) -> TranscodeChoice {
    TranscodeChoice { format, quality }
}

fn check_choice(key: &str, choice: &TranscodeChoice, label: &str) -> Result<(), String> {
    if key == "ios" && choice.format != TranscodeFormat::Png {
        return Err(format!(
            "{label}: iOS cannot decode {}; the ios target must use png",
            choice.format.name()
        ));
    }
    if let Some(quality) = choice.quality {
        if !(1..=100).contains(&quality) {
            return Err(format!(
                "{label}: quality must be 1 through 100, found {quality}"
            ));
        }
    }
    match choice.format {
        TranscodeFormat::Png if choice.quality.is_some() => {
            Err(format!("{label}: png takes no quality"))
        }
        TranscodeFormat::Jpg if choice.quality.is_none() => Err(format!(
            "{label}: jpg needs an explicit quality (1 through 100); jpg has no lossless form"
        )),
        _ => Ok(()),
    }
}

fn effective_choice(target: &TranscodeTarget, entry: &TranscodeOverride) -> TranscodeChoice {
    match entry.format {
        Some(format) => choice_of(format, entry.quality),
        None => choice_of(target.format, entry.quality),
    }
}

impl TranscodeTarget {
    /// The choice for one `assets/...` source path. Overrides that match with
    /// different settings are an error, so no result depends on key order.
    pub fn choice_for(&self, path: &str) -> Result<TranscodeChoice, String> {
        let mut chosen: Option<(&str, TranscodeChoice)> = None;
        for (pattern, entry) in &self.overrides {
            if !glob_matches(pattern, path) {
                continue;
            }
            let effective = effective_choice(self, entry);
            match chosen {
                None => chosen = Some((pattern, effective)),
                Some((_, previous)) if previous == effective => {}
                Some((previous_pattern, _)) => {
                    return Err(format!(
                        "{path} matches assets.targets overrides {previous_pattern} and {pattern} with different settings"
                    ))
                }
            }
        }
        Ok(match chosen {
            Some((_, choice)) => choice,
            None => choice_of(self.format, self.quality),
        })
    }

    /// True when some path may be written in `format`.
    pub fn uses_format(&self, format: TranscodeFormat) -> bool {
        self.format == format
            || self
                .overrides
                .values()
                .any(|entry| effective_choice(self, entry).format == format)
    }

    /// True when any path may be encoded as WebP, so the encoder must exist.
    pub fn uses_webp(&self) -> bool {
        self.uses_format(TranscodeFormat::Webp)
    }
}

fn validate_glob(pattern: &str) -> Result<(), String> {
    let valid = pattern.starts_with("assets/")
        && !pattern.contains('\\')
        && !pattern.contains("//")
        && pattern
            .split('/')
            .all(|segment| segment != "." && segment != "..");
    if valid {
        Ok(())
    } else {
        Err(format!(
            "assets.targets override pattern {pattern} must be a normalized path under assets/"
        ))
    }
}

/// Matches `assets/...` paths: `**` spans any number of folders, `*` and `?`
/// stay inside one folder name.
pub fn glob_matches(pattern: &str, path: &str) -> bool {
    let pattern: Vec<&str> = pattern.split('/').collect();
    let path: Vec<&str> = path.split('/').collect();
    segments_match(&pattern, &path)
}

fn segments_match(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|skip| segments_match(rest, &path[skip..])),
        Some((first, rest)) => match path.split_first() {
            Some((segment, tail)) => {
                name_matches(first.as_bytes(), segment.as_bytes()) && segments_match(rest, tail)
            }
            None => false,
        },
    }
}

fn name_matches(pattern: &[u8], name: &[u8]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some((b'*', rest)) => (0..=name.len()).any(|skip| name_matches(rest, &name[skip..])),
        Some((b'?', rest)) => !name.is_empty() && name_matches(rest, &name[1..]),
        Some((&byte, rest)) => name.first() == Some(&byte) && name_matches(rest, &name[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(value: serde_json::Value) -> Result<BTreeMap<String, TranscodeTarget>, String> {
        parse_transcode_targets(Some(&value))
    }

    #[test]
    fn globs_follow_folder_and_name_rules() {
        assert!(glob_matches("assets/meadow/**", "assets/meadow/a.png"));
        assert!(glob_matches("assets/meadow/**", "assets/meadow/deep/a.png"));
        assert!(!glob_matches("assets/meadow/*", "assets/meadow/deep/a.png"));
        assert!(glob_matches("assets/*.png", "assets/hero.png"));
        assert!(!glob_matches("assets/*.png", "assets/art/hero.png"));
        assert!(glob_matches("assets/h?ro.png", "assets/hero.png"));
        assert!(!glob_matches("assets/h?ro.png", "assets/hro.png"));
    }

    #[test]
    fn webp_without_quality_is_lossless_and_quality_is_lossy() {
        let targets = parse(json!({
            "desktop": {"format": "webp"},
            "web": {"format": "webp", "quality": 80}
        }))
        .unwrap();
        let desktop = &targets["desktop"];
        assert_eq!(
            desktop.choice_for("assets/a.png").unwrap(),
            TranscodeChoice {
                format: TranscodeFormat::Webp,
                quality: None
            }
        );
        assert_eq!(
            targets["web"].choice_for("assets/a.png").unwrap().quality,
            Some(80)
        );
    }

    #[test]
    fn override_with_format_replaces_and_quality_only_inherits() {
        let targets = parse(json!({
            "web": {
                "format": "webp",
                "quality": 80,
                "overrides": {
                    "assets/lossless/**": {"format": "webp"},
                    "assets/meadow/**": {"quality": 92}
                }
            }
        }))
        .unwrap();
        let web = &targets["web"];
        assert_eq!(
            web.choice_for("assets/lossless/x.png").unwrap().quality,
            None
        );
        assert_eq!(
            web.choice_for("assets/meadow/x.png").unwrap(),
            TranscodeChoice {
                format: TranscodeFormat::Webp,
                quality: Some(92)
            }
        );
        assert_eq!(
            web.choice_for("assets/other.png").unwrap().quality,
            Some(80)
        );
    }

    #[test]
    fn overrides_that_disagree_on_one_file_are_an_error() {
        let targets = parse(json!({
            "web": {
                "format": "webp",
                "overrides": {
                    "assets/**": {"quality": 70},
                    "assets/meadow/**": {"quality": 92}
                }
            }
        }))
        .unwrap();
        let error = targets["web"]
            .choice_for("assets/meadow/x.png")
            .unwrap_err();
        assert!(error.contains("different settings"), "{error}");
    }

    #[test]
    fn ios_must_use_png_and_jpg_needs_quality() {
        let ios = parse(json!({"ios": {"format": "webp"}})).unwrap_err();
        assert!(ios.contains("iOS cannot decode webp"), "{ios}");
        let jpg = parse(json!({"web": {"format": "jpg"}})).unwrap_err();
        assert!(jpg.contains("needs an explicit quality"), "{jpg}");
        assert!(parse(json!({"web": {"format": "jpg", "quality": 85}})).is_ok());
    }

    #[test]
    fn unknown_target_names_and_quality_range_are_rejected() {
        let name = parse(json!({"console": {"format": "png"}})).unwrap_err();
        assert!(name.contains("is not a target"), "{name}");
        let range = parse(json!({"web": {"format": "webp", "quality": 0}})).unwrap_err();
        assert!(range.contains("1 through 100"), "{range}");
        let png = parse(json!({"desktop": {"format": "png", "quality": 90}})).unwrap_err();
        assert!(png.contains("png takes no quality"), "{png}");
    }
}

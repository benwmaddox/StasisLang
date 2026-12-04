use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub mod transcode;
pub use transcode::{
    parse_transcode_targets, TranscodeChoice, TranscodeFormat, TranscodeRecord, TranscodeTarget,
    WebpEncoder, TRANSCODE_TARGET_KEYS,
};

pub const ASSET_MANIFEST_SCHEMA: &str = "stasis-assets";
pub const ASSET_MANIFEST_VERSION: u32 = 2;
pub const DEFAULT_ASSET_MANIFEST_PATH: &str = "assets/manifest.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssetLimits {
    pub max_manifest_bytes: u64,
    pub max_assets: usize,
    pub max_asset_bytes: u64,
}

impl Default for AssetLimits {
    fn default() -> Self {
        Self {
            max_manifest_bytes: 1024 * 1024,
            max_assets: 4096,
            max_asset_bytes: 64 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetManifest {
    pub schema: String,
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<AssetDisplay>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dynamic_assets: Vec<String>,
    pub assets: Vec<AssetEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetDisplay {
    pub logical_width: u32,
    pub logical_height: u32,
    pub max_physical_width: u32,
    pub max_physical_height: u32,
    #[serde(default)]
    pub scale_mode: AssetScaleMode,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetScaleMode {
    #[default]
    Fit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetEntry {
    pub id: String,
    pub path: String,
    pub content_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared_from_sha256: Option<String>,
    pub format: AssetFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare: Option<SpritePreparation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpritePreparation {
    pub max_logical_width: u32,
    pub max_logical_height: u32,
    #[serde(default = "default_render_scale")]
    pub max_render_scale: f64,
}

/// The uniform, row-major grid stored in a sprite-sheet atlas.
///
/// A layout describes the logical cells in the complete source image. Every
/// cell has the same dimensions; the source width must be divisible by
/// `columns` and the source height by `rows`. The manifest resolver bounds
/// each axis to keep malformed metadata from creating unreasonably large
/// frame counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpriteSheetLayout {
    pub columns: u32,
    pub rows: u32,
}

pub const MAX_SPRITE_SHEET_AXIS: u32 = 256;
/// Largest logical sprite (width * height) any Stasis host can load.
pub const MAX_SPRITE_LOGICAL_PIXELS: u64 = 16 * 1024 * 1024;

fn default_render_scale() -> f64 {
    1.0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AssetFormat {
    Sprite {
        encoding: SpriteEncoding,
        width: u32,
        height: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout: Option<SpriteSheetLayout>,
    },
    Audio {
        encoding: AudioEncoding,
        sample_rate: u32,
        channels: u16,
        duration_frames: u64,
    },
    Font {
        encoding: FontEncoding,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpriteEncoding {
    Png,
    Svg,
    Jpeg,
    Webp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioEncoding {
    Wav,
    Ogg,
    Mp3,
    M4a,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontEncoding {
    Ttf,
    Otf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetHandle(u32);

impl AssetHandle {
    pub fn from_u32(value: u32) -> Option<Self> {
        (value != 0).then_some(Self(value))
    }

    pub fn from_i32(value: i32) -> Option<Self> {
        Self::from_u32(value as u32)
    }

    pub fn get(self) -> u32 {
        self.0
    }

    pub fn as_i32(self) -> i32 {
        self.0 as i32
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedAsset {
    pub handle: AssetHandle,
    pub entry: AssetEntry,
    pub absolute_path: PathBuf,
    pub byte_length: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedAssetManifest {
    pub manifest_path: PathBuf,
    pub dynamic_assets: BTreeSet<String>,
    pub assets: Vec<ResolvedAsset>,
    /// Display envelope for an inferred (manifest-free) bundle; an authored
    /// manifest carries its own `display` instead.
    pub display: Option<AssetDisplay>,
}

impl ResolvedAssetManifest {
    pub fn by_id(&self, id: &str) -> Option<&ResolvedAsset> {
        self.assets.iter().find(|asset| asset.entry.id == id)
    }

    pub fn by_handle(&self, handle: AssetHandle) -> Option<&ResolvedAsset> {
        self.assets.iter().find(|asset| asset.handle == handle)
    }

    pub fn retain_paths(&self, paths: &BTreeSet<String>) -> Self {
        let mut retained_ids = self
            .assets
            .iter()
            .filter(|asset| paths.contains(&asset.entry.path))
            .map(|asset| asset.entry.id.clone())
            .collect::<BTreeSet<_>>();
        loop {
            let dependency_ids = self
                .assets
                .iter()
                .filter(|asset| retained_ids.contains(&asset.entry.id))
                .flat_map(|asset| asset.entry.dependencies.iter().cloned())
                .collect::<BTreeSet<_>>();
            let before = retained_ids.len();
            retained_ids.extend(dependency_ids);
            if retained_ids.len() == before {
                break;
            }
        }
        Self {
            manifest_path: self.manifest_path.clone(),
            dynamic_assets: self.dynamic_assets.intersection(paths).cloned().collect(),
            assets: self
                .assets
                .iter()
                .filter(|asset| retained_ids.contains(&asset.entry.id))
                .cloned()
                .collect(),
            display: self.display.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetManifestError {
    pub code: &'static str,
    pub entry_id: Option<String>,
    pub path: Option<String>,
    pub detail: String,
}

impl fmt::Display for AssetManifestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.code)?;
        if let Some(id) = &self.entry_id {
            write!(formatter, " [{id}]")?;
        }
        if let Some(path) = &self.path {
            write!(formatter, " ({path})")?;
        }
        write!(formatter, ": {}", self.detail)
    }
}

impl std::error::Error for AssetManifestError {}

pub fn stable_asset_handle(entry: &AssetEntry) -> AssetHandle {
    let kind = match entry.format {
        AssetFormat::Sprite { .. } => "sprite",
        AssetFormat::Audio { .. } => "audio",
        AssetFormat::Font { .. } => "font",
    };
    let mut hash = 2_166_136_261u32;
    for byte in kind.bytes().chain([b':']).chain(entry.id.bytes()) {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    if hash == 0 {
        hash = 1;
    }
    AssetHandle(hash)
}

pub fn load_project_asset_manifest(
    project_root: impl AsRef<Path>,
    limits: AssetLimits,
) -> Result<ResolvedAssetManifest, AssetManifestError> {
    let root = project_root.as_ref().canonicalize().map_err(|error| {
        manifest_error(
            "asset_root_unavailable",
            None,
            Some(project_root.as_ref()),
            error.to_string(),
        )
    })?;
    let manifest_path = root
        .join(DEFAULT_ASSET_MANIFEST_PATH)
        .canonicalize()
        .map_err(|error| {
            manifest_error(
                "asset_manifest_missing",
                None,
                Some(Path::new(DEFAULT_ASSET_MANIFEST_PATH)),
                error.to_string(),
            )
        })?;
    if !manifest_path.starts_with(&root) || !manifest_path.is_file() {
        return Err(manifest_error(
            "asset_manifest_outside_project",
            None,
            Some(Path::new(DEFAULT_ASSET_MANIFEST_PATH)),
            "manifest must resolve to a file inside the project root",
        ));
    }
    let manifest_bytes = read_bounded(
        &manifest_path,
        limits.max_manifest_bytes,
        "asset_manifest_too_large",
    )?;
    let manifest: AssetManifest = serde_json::from_slice(&manifest_bytes).map_err(|error| {
        manifest_error(
            "asset_manifest_invalid_json",
            None,
            Some(&manifest_path),
            error.to_string(),
        )
    })?;
    validate_manifest_header(&manifest)?;
    validate_display(&manifest)?;
    if manifest.assets.len() > limits.max_assets {
        return Err(manifest_error(
            "asset_manifest_too_many_entries",
            None,
            Some(&manifest_path),
            format!(
                "{} entries exceeds limit {}",
                manifest.assets.len(),
                limits.max_assets
            ),
        ));
    }

    let mut ids = BTreeSet::new();
    let mut handles = BTreeMap::new();
    for entry in &manifest.assets {
        validate_entry(entry)?;
        if !ids.insert(entry.id.clone()) {
            return Err(entry_error(
                "asset_id_duplicate",
                entry,
                "asset IDs must be unique",
            ));
        }
        let handle = stable_asset_handle(entry);
        if let Some(other_id) = handles.insert(handle, entry.id.clone()) {
            return Err(entry_error(
                "asset_handle_collision",
                entry,
                format!("stable handle collides with asset {other_id}"),
            ));
        }
    }
    validate_dependencies(&manifest.assets, &ids)?;

    let asset_root = root.join("assets").canonicalize().map_err(|error| {
        manifest_error(
            "asset_root_unavailable",
            None,
            Some(Path::new("assets")),
            error.to_string(),
        )
    })?;
    let mut resolved = Vec::with_capacity(manifest.assets.len());
    for entry in manifest.assets {
        let relative = validate_relative_asset_path(&entry.path)
            .map_err(|detail| entry_error("asset_path_invalid", &entry, detail))?;
        validate_exact_path_case(&root, &relative)
            .map_err(|detail| entry_error("asset_path_case_mismatch", &entry, detail))?;
        let candidate = root.join(relative);
        let absolute_path = candidate
            .canonicalize()
            .map_err(|error| entry_error("asset_file_missing", &entry, error.to_string()))?;
        if !absolute_path.starts_with(&asset_root) || !absolute_path.is_file() {
            return Err(entry_error(
                "asset_path_outside_assets",
                &entry,
                "asset must resolve to a file inside the project assets directory",
            ));
        }
        let require_svg_lf = matches!(
            &entry.format,
            AssetFormat::Sprite {
                encoding: SpriteEncoding::Svg,
                ..
            }
        );
        let (content_sha256, byte_length) =
            sha256_file(&absolute_path, limits.max_asset_bytes, require_svg_lf)
                .map_err(|error| entry_error(error.0, &entry, error.1))?;
        if content_sha256 != entry.content_sha256 {
            return Err(entry_error(
                "asset_content_hash_mismatch",
                &entry,
                format!("expected {}, found {content_sha256}", entry.content_sha256),
            ));
        }
        resolved.push(ResolvedAsset {
            handle: stable_asset_handle(&entry),
            entry,
            absolute_path,
            byte_length,
        });
    }
    let declared_paths = resolved
        .iter()
        .map(|asset| asset.entry.path.clone())
        .collect::<BTreeSet<_>>();
    let dynamic_assets = manifest
        .dynamic_assets
        .iter()
        .map(|path| path.replace('\\', "/"))
        .collect::<BTreeSet<_>>();
    if let Some(path) = dynamic_assets
        .iter()
        .find(|path| !declared_paths.contains(*path))
    {
        return Err(manifest_error(
            "asset_dynamic_path_undeclared",
            None,
            Some(Path::new(path)),
            "dynamic_assets entries must name declared manifest asset paths",
        ));
    }
    resolved.sort_by(|left, right| left.entry.id.cmp(&right.entry.id));
    Ok(ResolvedAssetManifest {
        manifest_path,
        dynamic_assets,
        assets: resolved,
        display: None,
    })
}

/// Resolves a compiler-discovered, static asset closure without requiring an
/// authored `assets/manifest.json` in the project.
///
/// `paths` must use canonical project-relative `assets/...` spelling. The
/// resulting manifest remains in memory; [`prepare_asset_bundle`] serializes a
/// compatible manifest only into the requested bundle destination.
pub fn resolve_project_asset_paths(
    project_root: impl AsRef<Path>,
    paths: &BTreeSet<String>,
    limits: AssetLimits,
) -> Result<ResolvedAssetManifest, AssetManifestError> {
    let root = project_root.as_ref().canonicalize().map_err(|error| {
        manifest_error(
            "asset_root_unavailable",
            None,
            Some(project_root.as_ref()),
            error.to_string(),
        )
    })?;
    if paths.len() > limits.max_assets {
        return Err(manifest_error(
            "asset_manifest_too_many_entries",
            None,
            Some(Path::new(DEFAULT_ASSET_MANIFEST_PATH)),
            format!(
                "{} discovered assets exceeds limit {}",
                paths.len(),
                limits.max_assets
            ),
        ));
    }
    let asset_root = if paths.is_empty() {
        root.join("assets")
    } else {
        let asset_root = root.join("assets").canonicalize().map_err(|error| {
            manifest_error(
                "asset_root_unavailable",
                None,
                Some(Path::new("assets")),
                error.to_string(),
            )
        })?;
        if !asset_root.starts_with(&root) || !asset_root.is_dir() {
            return Err(manifest_error(
                "asset_root_unavailable",
                None,
                Some(Path::new("assets")),
                "assets must resolve to a directory inside the project root",
            ));
        }
        asset_root
    };

    let mut assets = Vec::with_capacity(paths.len());
    let mut ids = BTreeSet::new();
    let mut handles = BTreeMap::new();
    for path in paths {
        let relative = validate_relative_asset_path(path).map_err(|detail| {
            manifest_error("asset_path_invalid", None, Some(Path::new(path)), detail)
        })?;
        validate_exact_path_case(&root, &relative).map_err(|detail| {
            manifest_error(
                "asset_path_case_mismatch",
                None,
                Some(Path::new(path)),
                detail,
            )
        })?;
        let absolute_path = root.join(&relative).canonicalize().map_err(|error| {
            manifest_error(
                "asset_file_missing",
                None,
                Some(Path::new(path)),
                error.to_string(),
            )
        })?;
        if !absolute_path.starts_with(&asset_root) || !absolute_path.is_file() {
            return Err(manifest_error(
                "asset_path_outside_assets",
                None,
                Some(Path::new(path)),
                "asset must resolve to a file inside the project assets directory",
            ));
        }
        let require_svg_lf = Path::new(path)
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("svg"));
        let (content_sha256, byte_length) =
            sha256_file(&absolute_path, limits.max_asset_bytes, require_svg_lf).map_err(
                |(code, detail)| manifest_error(code, None, Some(Path::new(path)), detail),
            )?;
        let format = infer_asset_format(path, &absolute_path)?;
        let kind = asset_kind_name(&format);
        let id = format!(
            "generated-{kind}-{}",
            sha256_bytes(format!("{kind}:{path}").as_bytes())
        );
        let entry = AssetEntry {
            id,
            path: path.clone(),
            content_sha256,
            prepared_from_sha256: None,
            format,
            prepare: None,
            dependencies: Vec::new(),
        };
        validate_entry(&entry)?;
        if !ids.insert(entry.id.clone()) {
            return Err(entry_error(
                "asset_id_duplicate",
                &entry,
                "generated asset IDs must be unique",
            ));
        }
        let handle = stable_asset_handle(&entry);
        if let Some(other_id) = handles.insert(handle, entry.id.clone()) {
            return Err(entry_error(
                "asset_handle_collision",
                &entry,
                format!("stable handle collides with asset {other_id}"),
            ));
        }
        assets.push(ResolvedAsset {
            handle,
            entry,
            absolute_path,
            byte_length,
        });
    }
    assets.sort_by(|left, right| left.entry.id.cmp(&right.entry.id));
    Ok(ResolvedAssetManifest {
        manifest_path: root.join(DEFAULT_ASSET_MANIFEST_PATH),
        dynamic_assets: BTreeSet::new(),
        assets,
        display: None,
    })
}

fn asset_kind_name(format: &AssetFormat) -> &'static str {
    match format {
        AssetFormat::Sprite { .. } => "sprite",
        AssetFormat::Audio { .. } => "audio",
        AssetFormat::Font { .. } => "font",
    }
}

fn infer_asset_format(path: &str, absolute_path: &Path) -> Result<AssetFormat, AssetManifestError> {
    let extension = Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| {
            manifest_error(
                "asset_format_inference_unsupported",
                None,
                Some(Path::new(path)),
                "static asset path must have a supported extension",
            )
        })?;
    match extension.as_str() {
        "ttf" | "otf" => Ok(AssetFormat::Font {
            encoding: if extension == "ttf" {
                FontEncoding::Ttf
            } else {
                FontEncoding::Otf
            },
        }),
        "png" | "jpg" | "jpeg" | "webp" => {
            let reader = image::ImageReader::open(absolute_path)
                .map_err(|error| inference_error(path, error))?
                .with_guessed_format()
                .map_err(|error| inference_error(path, error))?;
            let expected_image_format = match extension.as_str() {
                "png" => image::ImageFormat::Png,
                "jpg" | "jpeg" => image::ImageFormat::Jpeg,
                "webp" => image::ImageFormat::WebP,
                _ => unreachable!("matched image extension"),
            };
            if reader.format() != Some(expected_image_format) {
                return Err(inference_error(
                    path,
                    format!(
                        "file bytes do not match the declared .{extension} image extension"
                    ),
                ));
            }
            // The image crate here is built for PNG only; the others need
            // nothing but their size, read from the header.
            let (width, height) = if expected_image_format == image::ImageFormat::Png {
                reader
                    .into_dimensions()
                    .map_err(|error| inference_error(path, error))?
            } else {
                let bytes =
                    fs::read(absolute_path).map_err(|error| inference_error(path, error))?;
                let size = if expected_image_format == image::ImageFormat::Jpeg {
                    jpeg_dimensions(&bytes)
                } else {
                    webp_dimensions(&bytes)
                };
                size.filter(|(width, height)| *width > 0 && *height > 0)
                    .ok_or_else(|| inference_error(path, "image header has no readable size"))?
            };
            let encoding = match extension.as_str() {
                "png" => SpriteEncoding::Png,
                "jpg" | "jpeg" => SpriteEncoding::Jpeg,
                "webp" => SpriteEncoding::Webp,
                _ => unreachable!("matched image extension"),
            };
            Ok(AssetFormat::Sprite {
                encoding,
                width,
                height,
                layout: None,
            })
        }
        "svg" => {
            let bytes = fs::read(absolute_path).map_err(|error| inference_error(path, error))?;
            let (width, height) = infer_svg_dimensions(path, &bytes)?;
            Ok(AssetFormat::Sprite {
                encoding: SpriteEncoding::Svg,
                width,
                height,
                layout: None,
            })
        }
        "wav" | "mp3" => {
            let bytes = fs::read(absolute_path).map_err(|error| inference_error(path, error))?;
            let (encoding, metadata) = if extension == "wav" {
                (AudioEncoding::Wav, infer_wav_metadata(&bytes))
            } else {
                (AudioEncoding::Mp3, infer_mp3_metadata(&bytes))
            };
            let (sample_rate, channels, duration_frames) =
                metadata.map_err(|detail| inference_error(path, detail))?;
            Ok(AssetFormat::Audio {
                encoding,
                sample_rate,
                channels,
                duration_frames,
            })
        }
        "ogg" | "m4a" => Err(manifest_error(
            "asset_audio_metadata_requires_manifest",
            None,
            Some(Path::new(path)),
            "OGG and M4A metadata cannot be inferred (native hosts decode only WAV and MP3); convert the file or declare it in assets/manifest.json",
        )),
        _ => Err(manifest_error(
            "asset_format_inference_unsupported",
            None,
            Some(Path::new(path)),
            format!("cannot infer asset metadata from .{extension}"),
        )),
    }
}

/// Size from the first start-of-frame segment of a JPEG.
fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        if *bytes.get(at)? != 0xFF {
            return None;
        }
        let marker = *bytes.get(at + 1)?;
        match marker {
            // Fill byte before a marker.
            0xFF => at += 1,
            // Markers without a payload.
            0x01 | 0xD0..=0xD8 => at += 2,
            0xD9 | 0xDA => return None,
            _ => {
                let length = usize::from(u16::from_be_bytes(
                    bytes.get(at + 2..at + 4)?.try_into().ok()?,
                ));
                if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
                    let size = bytes.get(at + 5..at + 9)?;
                    return Some((
                        u32::from(u16::from_be_bytes([size[2], size[3]])),
                        u32::from(u16::from_be_bytes([size[0], size[1]])),
                    ));
                }
                at += 2 + length.max(2);
            }
        }
    }
}

/// Canvas size from the first chunk of a WebP (lossy, lossless, or extended).
fn webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let le = |range: std::ops::Range<usize>| -> Option<u32> {
        Some(
            bytes
                .get(range)?
                .iter()
                .rev()
                .fold(0, |value, byte| (value << 8) | u32::from(*byte)),
        )
    };
    if bytes.get(0..4)? != b"RIFF" || bytes.get(8..12)? != b"WEBP" {
        return None;
    }
    match bytes.get(12..16)? {
        b"VP8X" => Some((le(24..27)? + 1, le(27..30)? + 1)),
        b"VP8 " if bytes.get(23..26)? == [0x9D, 0x01, 0x2A] => {
            Some((le(26..28)? & 0x3FFF, le(28..30)? & 0x3FFF))
        }
        b"VP8L" if *bytes.get(20)? == 0x2F => {
            let bits = le(21..25)?;
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        _ => None,
    }
}

fn inference_error(path: &str, error: impl fmt::Display) -> AssetManifestError {
    manifest_error(
        "asset_metadata_inference_failed",
        None,
        Some(Path::new(path)),
        error.to_string(),
    )
}

/// (sample rate, channels, frames) of a WAV file the native runtime can play:
/// 16-bit PCM, mono or stereo, matching `stasis_audio_assets_load_wav`.
fn infer_wav_metadata(bytes: &[u8]) -> Result<(u32, u16, u64), String> {
    let u16_at = |offset: usize| -> Option<u16> {
        Some(u16::from_le_bytes(
            bytes.get(offset..offset + 2)?.try_into().ok()?,
        ))
    };
    let u32_at = |offset: usize| -> Option<u32> {
        Some(u32::from_le_bytes(
            bytes.get(offset..offset + 4)?.try_into().ok()?,
        ))
    };
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err("WAV file must start with a RIFF/WAVE header".to_string());
    }
    let mut format = None;
    let mut data_size = None;
    let mut offset = 12usize;
    while offset + 8 <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let size = u32_at(offset + 4).unwrap_or(0) as usize;
        let body = offset + 8;
        if id == b"fmt " {
            format = Some((
                u16_at(body).unwrap_or(0),
                u16_at(body + 2).unwrap_or(0),
                u32_at(body + 4).unwrap_or(0),
                u16_at(body + 14).unwrap_or(0),
            ));
        } else if id == b"data" {
            data_size = Some(size.min(bytes.len().saturating_sub(body)));
        }
        offset = body.saturating_add(size).saturating_add(size & 1);
    }
    let (encoding, channels, sample_rate, bits) =
        format.ok_or_else(|| "WAV file has no fmt chunk".to_string())?;
    let data_size = data_size.ok_or_else(|| "WAV file has no data chunk".to_string())?;
    if encoding != 1 || bits != 16 || !(1..=2).contains(&channels) {
        return Err(format!(
            "WAV must be 16-bit PCM mono or stereo (found format {encoding}, {bits}-bit, {channels} channel(s))"
        ));
    }
    let frame_bytes = usize::from(channels) * 2;
    if data_size == 0 || data_size % frame_bytes != 0 {
        return Err("WAV data chunk is empty or not a whole number of frames".to_string());
    }
    Ok((sample_rate, channels, (data_size / frame_bytes) as u64))
}

/// (sample rate, channels, frames) of an MPEG Layer III file, counted from its
/// frame headers. A leading ID3v2 tag and a Xing/Info header frame are skipped;
/// the duration can include the encoder's padding samples.
fn infer_mp3_metadata(bytes: &[u8]) -> Result<(u32, u16, u64), String> {
    const MPEG1_KBPS: [u32; 15] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const MPEG2_KBPS: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let mut offset = 0usize;
    if bytes.get(0..3) == Some(b"ID3") && bytes.len() >= 10 {
        let size = bytes[6..10].iter().fold(0usize, |total, byte| {
            (total << 7) | usize::from(byte & 0x7f)
        });
        let footer = if bytes[5] & 0x10 != 0 { 10 } else { 0 };
        offset = 10 + size + footer;
    }
    let mut stream: Option<(u32, u16)> = None;
    let mut frames = 0u64;
    let mut first = true;
    while offset + 4 <= bytes.len() {
        let header = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
        if header >> 21 != 0x7ff {
            if stream.is_none() {
                offset += 1;
                continue;
            }
            break;
        }
        let version = (header >> 19) & 3;
        let layer = (header >> 17) & 3;
        let bitrate_index = ((header >> 12) & 15) as usize;
        let rate_index = ((header >> 10) & 3) as usize;
        if version == 1
            || layer != 1
            || bitrate_index == 0
            || bitrate_index == 15
            || rate_index == 3
        {
            if stream.is_none() {
                offset += 1;
                continue;
            }
            break;
        }
        let mpeg1 = version == 3;
        let base_rate = [44_100u32, 48_000, 32_000][rate_index];
        let sample_rate = match version {
            3 => base_rate,
            2 => base_rate / 2,
            _ => base_rate / 4,
        };
        let channels: u16 = if (header >> 6) & 3 == 3 { 1 } else { 2 };
        let kbps = if mpeg1 { MPEG1_KBPS } else { MPEG2_KBPS }[bitrate_index];
        let padding = (header >> 9) & 1;
        let samples = if mpeg1 { 1152u64 } else { 576 };
        let length = (if mpeg1 { 144_000 } else { 72_000 } * kbps / sample_rate + padding) as usize;
        if length < 4 {
            break;
        }
        match stream {
            None => stream = Some((sample_rate, channels)),
            Some((rate, _)) if rate != sample_rate => break,
            _ => {}
        }
        let side_info = match (mpeg1, channels) {
            (true, 1) => 17,
            (true, _) => 32,
            (false, 1) => 9,
            (false, _) => 17,
        };
        let tag = bytes.get(offset + 4 + side_info..offset + 8 + side_info);
        let info_frame = first && matches!(tag, Some(b"Xing") | Some(b"Info"));
        if !info_frame {
            frames += samples;
        }
        first = false;
        offset += length;
    }
    let (sample_rate, channels) =
        stream.ok_or_else(|| "no MPEG Layer III audio frames found".to_string())?;
    if frames == 0 {
        return Err("MP3 file has no audio frames".to_string());
    }
    Ok((sample_rate, channels, frames))
}

fn infer_svg_dimensions(path: &str, bytes: &[u8]) -> Result<(u32, u32), AssetManifestError> {
    let source = std::str::from_utf8(bytes).map_err(|error| inference_error(path, error))?;
    let start = source.find("<svg").ok_or_else(|| {
        inference_error(path, "SVG source does not contain an <svg> root element")
    })?;
    let end = source[start..]
        .find('>')
        .map(|offset| start + offset)
        .ok_or_else(|| inference_error(path, "SVG root element is not terminated"))?;
    let root = &source[start..=end];
    let width = svg_dimension_attribute(root, "width");
    let height = svg_dimension_attribute(root, "height");
    let dimensions = match (width, height) {
        (Some(width), Some(height)) => Some((width, height)),
        (None, None) => svg_attribute(root, "viewBox").and_then(|view_box| {
            let values = view_box
                .split(|character: char| character.is_ascii_whitespace() || character == ',')
                .filter(|value| !value.is_empty())
                .map(str::parse::<f64>)
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            (values.len() == 4).then_some(()).and_then(|()| {
                exact_positive_dimension(values[2]).zip(exact_positive_dimension(values[3]))
            })
        }),
        _ => None,
    };
    dimensions.ok_or_else(|| {
        inference_error(
            path,
            "SVG requires positive integer width/height in pixels or a four-number viewBox; otherwise declare dimensions in assets/manifest.json",
        )
    })
}

fn svg_dimension_attribute(root: &str, name: &str) -> Option<u32> {
    let raw = svg_attribute(root, name)?;
    let number = raw.strip_suffix("px").unwrap_or(raw).parse::<f64>().ok()?;
    exact_positive_dimension(number)
}

fn exact_positive_dimension(value: f64) -> Option<u32> {
    (value.is_finite() && value.fract() == 0.0 && (1.0..=16_384.0).contains(&value))
        .then_some(value as u32)
}

fn svg_attribute<'a>(root: &'a str, name: &str) -> Option<&'a str> {
    let bytes = root.as_bytes();
    let name_bytes = name.as_bytes();
    let mut offset = 0;
    while offset + name_bytes.len() <= bytes.len() {
        let found = root[offset..].find(name)? + offset;
        let before_ok =
            found == 0 || bytes[found - 1].is_ascii_whitespace() || bytes[found - 1] == b'<';
        let after = found + name_bytes.len();
        let mut equals = after;
        while bytes.get(equals).is_some_and(u8::is_ascii_whitespace) {
            equals += 1;
        }
        if before_ok && bytes.get(equals) == Some(&b'=') {
            let mut quote_offset = equals + 1;
            while bytes.get(quote_offset).is_some_and(u8::is_ascii_whitespace) {
                quote_offset += 1;
            }
            let quote = *bytes.get(quote_offset)?;
            if quote != b'\'' && quote != b'"' {
                return None;
            }
            let value_start = quote_offset + 1;
            let value_end = bytes[value_start..]
                .iter()
                .position(|byte| *byte == quote)?
                + value_start;
            return root.get(value_start..value_end);
        }
        offset = after;
    }
    None
}

fn validate_exact_path_case(root: &Path, relative: &Path) -> Result<(), String> {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(expected) = component else {
            return Err("asset path must contain only relative path components".to_string());
        };
        let expected_text = expected.to_string_lossy();
        let mut exact = false;
        let mut insensitive = false;
        let entries = fs::read_dir(&current)
            .map_err(|error| format!("failed to inspect asset path casing: {error}"))?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_text = name.to_string_lossy();
            if name_text == expected_text {
                exact = true;
                break;
            }
            if name_text.eq_ignore_ascii_case(&expected_text) {
                insensitive = true;
            }
        }
        if !exact {
            return if insensitive {
                Err(format!(
                    "path component '{}' does not exactly match disk casing",
                    expected_text
                ))
            } else {
                Ok(())
            };
        }
        current.push(expected);
    }
    Ok(())
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub const ASSET_PACKAGE_IDENTITY_SCHEMA: &str = "stasis.asset_package";
pub const ASSET_PACKAGE_IDENTITY_VERSION: u32 = 1;
pub const ASSET_PACKAGE_IDENTITY_PATH: &str = "stasis_asset_package.json";
pub const ASSET_PACKAGE_IDENTITY_HASH_ALGORITHM: &str = "sha256";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetPackageIdentity {
    pub schema: String,
    pub version: u32,
    pub manifest_path: String,
    pub manifest_sha256: String,
}

impl AssetPackageIdentity {
    pub fn from_manifest_bytes(manifest_bytes: &[u8]) -> Self {
        Self {
            schema: ASSET_PACKAGE_IDENTITY_SCHEMA.to_string(),
            version: ASSET_PACKAGE_IDENTITY_VERSION,
            manifest_path: DEFAULT_ASSET_MANIFEST_PATH.to_string(),
            manifest_sha256: sha256_bytes(manifest_bytes),
        }
    }

    pub fn validate(&self) -> Result<(), AssetManifestError> {
        if self.schema != ASSET_PACKAGE_IDENTITY_SCHEMA {
            return Err(manifest_error(
                "asset_package_schema_unsupported",
                None,
                None,
                format!(
                    "expected {ASSET_PACKAGE_IDENTITY_SCHEMA}, found {}",
                    self.schema
                ),
            ));
        }
        if self.version != ASSET_PACKAGE_IDENTITY_VERSION {
            return Err(manifest_error(
                "asset_package_version_unsupported",
                None,
                None,
                format!(
                    "expected version {ASSET_PACKAGE_IDENTITY_VERSION}, found {}",
                    self.version
                ),
            ));
        }
        if self.manifest_path != DEFAULT_ASSET_MANIFEST_PATH {
            return Err(manifest_error(
                "asset_package_manifest_path_invalid",
                None,
                None,
                format!(
                    "expected manifest path {DEFAULT_ASSET_MANIFEST_PATH}, found {}",
                    self.manifest_path
                ),
            ));
        }
        if self.manifest_sha256.len() != 64
            || !self
                .manifest_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(manifest_error(
                "asset_package_manifest_hash_invalid",
                None,
                None,
                "manifest_sha256 must be 64 lowercase hexadecimal characters",
            ));
        }
        Ok(())
    }
}

pub fn write_asset_package_identity(
    destination_root: impl AsRef<Path>,
) -> Result<AssetPackageIdentity, String> {
    let destination_root = destination_root.as_ref();
    let manifest_path = destination_root.join(DEFAULT_ASSET_MANIFEST_PATH);
    let manifest_bytes = fs::read(&manifest_path).map_err(|error| {
        format!(
            "failed to read packaged asset manifest {}: {error}",
            manifest_path.display()
        )
    })?;
    let identity = AssetPackageIdentity::from_manifest_bytes(&manifest_bytes);
    let encoded = serde_json::to_vec_pretty(&identity)
        .map_err(|error| format!("failed to encode asset package identity: {error}"))?;
    fs::write(destination_root.join(ASSET_PACKAGE_IDENTITY_PATH), encoded)
        .map_err(|error| format!("failed to write asset package identity: {error}"))?;
    Ok(identity)
}

/// Gives an inferred (manifest-free) bundle build-time PNG preparation: each
/// PNG sprite with a known logical load size is prepared for `display`, the
/// way an authored manifest `prepare` entry would be. Returns the PNG paths
/// left unprepared because no constant load size was found.
pub fn prepare_inferred_sprites(
    resolved: &mut ResolvedAssetManifest,
    display: AssetDisplay,
    load_sizes: &BTreeMap<String, (u32, u32)>,
) -> Vec<String> {
    let mut without_size = Vec::new();
    for asset in &mut resolved.assets {
        if !matches!(
            asset.entry.format,
            AssetFormat::Sprite {
                encoding: SpriteEncoding::Png,
                ..
            }
        ) {
            continue;
        }
        match load_sizes.get(&asset.entry.path) {
            Some(&(width, height)) => {
                asset.entry.prepare = Some(SpritePreparation {
                    max_logical_width: width,
                    max_logical_height: height,
                    max_render_scale: default_render_scale(),
                });
            }
            None => without_size.push(asset.entry.path.clone()),
        }
    }
    resolved.display = Some(display);
    without_size
}

pub fn prepare_asset_bundle(
    resolved: &ResolvedAssetManifest,
    destination_root: impl AsRef<Path>,
    cache_root: impl AsRef<Path>,
) -> Result<PreparedAssetSummary, String> {
    prepare_asset_bundle_with_transcode(resolved, destination_root, cache_root, None)
}

/// A build target's image transcoding: the settings for each path and the
/// encoder that WebP output needs (required when `target.uses_webp()`).
pub struct AssetTranscode<'a> {
    pub target: &'a TranscodeTarget,
    pub webp: Option<&'a dyn WebpEncoder>,
}

/// `prepare_asset_bundle` plus per-file transcoding. With `None` the output is
/// byte-for-byte what `prepare_asset_bundle` produces.
pub fn prepare_asset_bundle_with_transcode(
    resolved: &ResolvedAssetManifest,
    destination_root: impl AsRef<Path>,
    cache_root: impl AsRef<Path>,
    transcode: Option<&AssetTranscode<'_>>,
) -> Result<PreparedAssetSummary, String> {
    let mut manifest = if resolved.manifest_path.is_file() {
        let manifest_bytes = fs::read(&resolved.manifest_path)
            .map_err(|error| format!("failed to read source asset manifest: {error}"))?;
        serde_json::from_slice(&manifest_bytes)
            .map_err(|error| format!("failed to decode source asset manifest: {error}"))?
    } else {
        AssetManifest {
            schema: ASSET_MANIFEST_SCHEMA.to_string(),
            version: ASSET_MANIFEST_VERSION,
            display: resolved.display.clone(),
            dynamic_assets: resolved.dynamic_assets.iter().cloned().collect(),
            assets: resolved
                .assets
                .iter()
                .map(|asset| asset.entry.clone())
                .collect(),
        }
    };
    let destination_root = destination_root.as_ref();
    let cache_root = cache_root.as_ref();
    fs::create_dir_all(destination_root.join("assets"))
        .map_err(|error| format!("failed to create asset output: {error}"))?;
    fs::create_dir_all(cache_root)
        .map_err(|error| format!("failed to create asset cache: {error}"))?;

    let display_scale = manifest.display.as_ref().map(display_scale);
    let by_id = resolved
        .assets
        .iter()
        .map(|asset| (asset.entry.id.as_str(), asset))
        .collect::<BTreeMap<_, _>>();
    manifest
        .assets
        .retain(|entry| by_id.contains_key(entry.id.as_str()));
    let mut manifest_ids = manifest
        .assets
        .iter()
        .map(|entry| entry.id.clone())
        .collect::<BTreeSet<_>>();
    manifest.assets.extend(
        resolved
            .assets
            .iter()
            .filter(|asset| manifest_ids.insert(asset.entry.id.clone()))
            .map(|asset| asset.entry.clone()),
    );
    manifest
        .dynamic_assets
        .retain(|path| resolved.dynamic_assets.contains(path));
    let mut summary = PreparedAssetSummary {
        copied_assets: 0,
        resized_assets: 0,
        cache_hits: 0,
        transcoded: Vec::new(),
    };

    for entry in &mut manifest.assets {
        let source = by_id
            .get(entry.id.as_str())
            .ok_or_else(|| format!("resolved asset missing from manifest: {}", entry.id))?;
        let destination = destination_root.join(&entry.path);
        fs::create_dir_all(destination.parent().expect("asset destination parent"))
            .map_err(|error| format!("failed to create asset directory: {error}"))?;
        if let Some(transcode) = transcode {
            if let Some(choice) = transcode_choice(transcode.target, entry)? {
                if choice.format != TranscodeFormat::Png {
                    let declared = declared_sprite_size(entry)?;
                    let output = match (&entry.prepare, display_scale) {
                        (Some(prepare), Some(scale)) => png_output_size(entry, prepare, scale),
                        (None, _) => declared,
                        (Some(_), None) => {
                            return Err(format!(
                                "asset {} has prepare metadata without display metadata",
                                entry.id
                            ))
                        }
                    };
                    let record = transcode_png_entry(
                        entry,
                        source,
                        &destination,
                        choice,
                        declared,
                        output,
                        cache_root,
                        transcode.webp,
                    )?;
                    summary.transcoded.push(record);
                    continue;
                }
            }
        }
        let Some(prepare) = &entry.prepare else {
            fs::copy(&source.absolute_path, &destination)
                .map_err(|error| format!("failed to copy asset {}: {error}", entry.id))?;
            summary.copied_assets += 1;
            continue;
        };
        let Some(scale) = display_scale else {
            return Err(format!(
                "asset {} has prepare metadata without display metadata",
                entry.id
            ));
        };
        if !matches!(
            entry.format,
            AssetFormat::Sprite {
                encoding: SpriteEncoding::Png,
                ..
            }
        ) {
            fs::copy(&source.absolute_path, &destination)
                .map_err(|error| format!("failed to copy asset {}: {error}", entry.id))?;
            summary.copied_assets += 1;
            continue;
        }

        let (declared_width, declared_height) = declared_sprite_size(entry)?;
        let (output_width, output_height) = png_output_size(entry, prepare, scale);
        if output_width == declared_width && output_height == declared_height {
            validate_png_dimensions(source, declared_width, declared_height)?;
            fs::copy(&source.absolute_path, &destination)
                .map_err(|error| format!("failed to copy asset {}: {error}", entry.id))?;
            summary.copied_assets += 1;
            continue;
        }

        let (cached, cache_hit) = cached_resized_png(
            entry,
            source,
            (declared_width, declared_height),
            (output_width, output_height),
            cache_root,
        )?;
        if cache_hit {
            summary.cache_hits += 1;
        }
        fs::copy(&cached, &destination)
            .map_err(|error| format!("failed to stage asset {}: {error}", entry.id))?;
        let (output_hash, _) = sha256_file(&destination, u64::MAX, false)
            .map_err(|error| format!("failed to hash prepared asset {}: {}", entry.id, error.1))?;
        entry.prepared_from_sha256 = Some(entry.content_sha256.clone());
        entry.content_sha256 = output_hash;
        if let AssetFormat::Sprite { width, height, .. } = &mut entry.format {
            *width = output_width;
            *height = output_height;
        }
        summary.resized_assets += 1;
    }

    let generated = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| format!("failed to encode prepared asset manifest: {error}"))?;
    fs::write(
        destination_root.join(DEFAULT_ASSET_MANIFEST_PATH),
        generated,
    )
    .map_err(|error| format!("failed to write prepared asset manifest: {error}"))?;
    write_asset_package_identity(destination_root)?;
    Ok(summary)
}

/// The cached PNG of `source` resized to `output`, building it on a miss.
/// Returns its path and whether it was already cached.
fn cached_resized_png(
    entry: &AssetEntry,
    source: &ResolvedAsset,
    declared: (u32, u32),
    output: (u32, u32),
    cache_root: &Path,
) -> Result<(PathBuf, bool), String> {
    let (width, height) = output;
    let cache_key = sha256_bytes(
        format!(
            "stasis-png-v2-linear-premultiplied-lanczos3:{}:{width}:{height}",
            source.entry.content_sha256
        )
        .as_bytes(),
    );
    let cached = cache_root.join(format!("{cache_key}.png"));
    if cached.is_file() {
        return Ok((cached, true));
    }
    let image = decode_png(source)?;
    if (image.width(), image.height()) != declared {
        return Err(format!(
            "PNG asset {} dimensions are {}x{}, manifest declares {}x{}",
            entry.id,
            image.width(),
            image.height(),
            declared.0,
            declared.1
        ));
    }
    let resized = resize_png_high_quality(&image, width, height);
    let temporary = cache_root.join(format!("{cache_key}.{}.tmp", std::process::id()));
    strip_opaque_alpha(resized)
        .save_with_format(&temporary, image::ImageFormat::Png)
        .map_err(|error| format!("failed to encode PNG asset {}: {error}", entry.id))?;
    if cached.is_file() {
        fs::remove_file(&temporary).map_err(|error| {
            format!(
                "failed to remove duplicate cache file for {}: {error}",
                entry.id
            )
        })?;
    } else if let Err(error) = fs::rename(&temporary, &cached) {
        if cached.is_file() {
            fs::remove_file(&temporary).map_err(|remove_error| {
                format!(
                    "failed to resolve cache race for {} after {error}: {remove_error}",
                    entry.id
                )
            })?;
        } else {
            return Err(format!(
                "failed to publish cached asset {}: {error}",
                entry.id
            ));
        }
    }
    Ok((cached, false))
}

fn declared_sprite_size(entry: &AssetEntry) -> Result<(u32, u32), String> {
    match entry.format {
        AssetFormat::Sprite { width, height, .. } => Ok((width, height)),
        _ => Err(format!("asset {} is not a sprite", entry.id)),
    }
}

/// Output size of a sprite PNG under `prepare` at the display scale. Layout
/// sheets resize whole cells so frame boundaries stay exact.
fn png_output_size(entry: &AssetEntry, prepare: &SpritePreparation, scale: f64) -> (u32, u32) {
    let target_width = prepared_axis(prepare.max_logical_width, scale, prepare.max_render_scale);
    let target_height = prepared_axis(prepare.max_logical_height, scale, prepare.max_render_scale);
    let (declared_width, declared_height) = match entry.format {
        AssetFormat::Sprite { width, height, .. } => (width, height),
        _ => unreachable!("PNG preparation requires a sprite entry"),
    };
    let ratio = f64::min(
        target_width as f64 / declared_width as f64,
        target_height as f64 / declared_height as f64,
    )
    .min(1.0);
    match entry.format {
        AssetFormat::Sprite {
            layout: Some(layout),
            ..
        } => {
            // Resize whole cells so the prepared atlas cannot split a
            // frame at a fractional boundary. The manifest validator has
            // already established divisibility and bounded axes.
            let source_cell_width = declared_width / layout.columns;
            let source_cell_height = declared_height / layout.rows;
            let cell_width = ((source_cell_width as f64 * ratio).round() as u32).max(1);
            let cell_height = ((source_cell_height as f64 * ratio).round() as u32).max(1);
            (cell_width * layout.columns, cell_height * layout.rows)
        }
        _ => (
            ((declared_width as f64 * ratio).round() as u32).max(1),
            ((declared_height as f64 * ratio).round() as u32).max(1),
        ),
    }
}

/// The configured choice for a source, or None for vector SVG, which is not
/// transcoded. Lossy masters are refused: they cannot be re-encoded without loss.
fn transcode_choice(
    target: &TranscodeTarget,
    entry: &AssetEntry,
) -> Result<Option<TranscodeChoice>, String> {
    let AssetFormat::Sprite { encoding, .. } = &entry.format else {
        return Ok(None);
    };
    match encoding {
        SpriteEncoding::Svg => Ok(None),
        SpriteEncoding::Png => target.choice_for(&entry.path).map(Some),
        SpriteEncoding::Jpeg => Err(format!(
            "{} is a JPEG master; JPEG is lossy, so an asset target cannot re-encode it. Use a PNG master for this file.",
            entry.path
        )),
        SpriteEncoding::Webp => Err(format!(
            "{} is a WebP master; an asset target currently needs PNG masters.",
            entry.path
        )),
    }
}

const TRANSCODE_ALGORITHM: &str = "stasis-transcode-v1";
const JPEG_ENCODER_IDENTITY: &str = "image-0.25-jpeg-v1";

/// Writes one sprite as WebP or JPEG through the cache, unless the original or
/// the resized PNG is no larger, and rewrites the entry to describe the bytes it
/// now ships. The path keeps the master's name.
#[allow(clippy::too_many_arguments)]
fn transcode_png_entry(
    entry: &mut AssetEntry,
    source: &ResolvedAsset,
    destination: &Path,
    choice: TranscodeChoice,
    declared: (u32, u32),
    output: (u32, u32),
    cache_root: &Path,
    webp: Option<&dyn WebpEncoder>,
) -> Result<TranscodeRecord, String> {
    let decoded = decode_png(source)?;
    if (decoded.width(), decoded.height()) != declared {
        return Err(format!(
            "PNG asset {} dimensions are {}x{}, manifest declares {}x{}",
            entry.id,
            decoded.width(),
            decoded.height(),
            declared.0,
            declared.1
        ));
    }
    let (width, height) = output;
    let pixels = if output == declared {
        decoded.to_rgba8()
    } else {
        resize_png_high_quality(&decoded, width, height).to_rgba8()
    };
    let (extension, encoder) = match choice.format {
        TranscodeFormat::Webp => {
            let encoder = webp.ok_or_else(|| {
                format!("{} needs a WebP encoder, and none was supplied", entry.path)
            })?;
            ("webp", encoder.identity())
        }
        TranscodeFormat::Jpg => ("jpg", JPEG_ENCODER_IDENTITY.to_string()),
        TranscodeFormat::Png => {
            return Err(format!("{}: PNG output is not transcoded", entry.path))
        }
    };
    let master = entry.content_sha256.clone();
    let quality = choice
        .quality
        .map_or_else(|| "lossless".to_string(), |quality| quality.to_string());
    let cache_key = sha256_bytes(
        format!(
            "{TRANSCODE_ALGORITHM}:{master}:{width}:{height}:{}:{quality}:{encoder}",
            choice.format.name()
        )
        .as_bytes(),
    );
    let cached = cache_root.join(format!("{cache_key}.{extension}"));
    let cache_hit = cached.is_file();
    if !cache_hit {
        let bytes = match choice.format {
            TranscodeFormat::Webp => webp
                .ok_or_else(|| format!("{} needs a WebP encoder", entry.path))?
                .encode_rgba(width, height, pixels.as_raw(), choice.quality)?,
            TranscodeFormat::Jpg => encode_jpeg(
                &entry.path,
                &pixels,
                choice
                    .quality
                    .ok_or_else(|| format!("{} needs a JPEG quality", entry.path))?,
            )?,
            TranscodeFormat::Png => unreachable!("PNG output is not transcoded"),
        };
        let temporary = cache_root.join(format!("{cache_key}.{}.tmp", std::process::id()));
        fs::write(&temporary, &bytes)
            .map_err(|error| format!("failed to stage transcoded asset {}: {error}", entry.id))?;
        if let Err(error) = fs::rename(&temporary, &cached) {
            if !cached.is_file() {
                return Err(format!(
                    "failed to publish transcoded asset {}: {error}",
                    entry.id
                ));
            }
            let _ = fs::remove_file(&temporary);
        }
    }
    let source_bytes = fs::metadata(&source.absolute_path)
        .map_err(|error| format!("failed to measure asset {}: {error}", entry.id))?
        .len();
    // What would ship without transcoding: the master, or its resized PNG.
    let png = if output == declared {
        source.absolute_path.clone()
    } else {
        cached_resized_png(entry, source, declared, output, cache_root)?.0
    };
    let png_bytes = fs::metadata(&png)
        .map_err(|error| format!("failed to measure asset {}: {error}", entry.id))?
        .len();
    let candidate_bytes = fs::metadata(&cached)
        .map_err(|error| format!("failed to measure transcoded asset {}: {error}", entry.id))?
        .len();
    // Prefer the better quality whenever it costs no more bytes: first the
    // original, then the lossless PNG at the output size, then the conversion.
    let original = source_bytes <= candidate_bytes.min(png_bytes);
    let keep_png = original || png_bytes <= candidate_bytes;
    let shipped = if original {
        &source.absolute_path
    } else if keep_png {
        &png
    } else {
        &cached
    };
    let (width, height) = if original { declared } else { (width, height) };
    fs::copy(shipped, destination)
        .map_err(|error| format!("failed to copy transcoded asset {}: {error}", entry.id))?;
    let output_bytes = fs::metadata(destination)
        .map_err(|error| format!("failed to measure transcoded asset {}: {error}", entry.id))?
        .len();
    let (output_hash, _) = sha256_file(destination, u64::MAX, false)
        .map_err(|error| format!("failed to hash transcoded asset {}: {}", entry.id, error.1))?;
    // A shipped original keeps the entry it came with.
    if !original {
        entry.prepared_from_sha256 = Some(master);
        entry.content_sha256 = output_hash;
    }
    if let AssetFormat::Sprite {
        encoding,
        width: entry_width,
        height: entry_height,
        ..
    } = &mut entry.format
    {
        *encoding = match choice.format {
            _ if keep_png => SpriteEncoding::Png,
            TranscodeFormat::Webp => SpriteEncoding::Webp,
            _ => SpriteEncoding::Jpeg,
        };
        *entry_width = width;
        *entry_height = height;
    }
    Ok(TranscodeRecord {
        path: entry.path.clone(),
        format: if keep_png {
            TranscodeFormat::Png.name().to_string()
        } else {
            choice.format.name().to_string()
        },
        quality: choice.quality.filter(|_| !keep_png),
        rejected_bytes: keep_png.then_some(candidate_bytes),
        original,
        source_bytes,
        output_bytes,
        cache_hit,
        encoder,
    })
}

fn encode_jpeg(path: &str, pixels: &image::RgbaImage, quality: u8) -> Result<Vec<u8>, String> {
    use image::ImageEncoder as _;
    if pixels.pixels().any(|pixel| pixel[3] != 255) {
        return Err(format!(
            "{path} has transparent pixels, which JPEG cannot store; use a webp target for it"
        ));
    }
    let rgb = image::DynamicImage::ImageRgba8(pixels.clone()).to_rgb8();
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|error| format!("failed to encode JPEG for {path}: {error}"))?;
    Ok(bytes)
}

fn decode_png(source: &ResolvedAsset) -> Result<image::DynamicImage, String> {
    image::ImageReader::open(&source.absolute_path)
        .map_err(|error| format!("failed to open PNG asset {}: {error}", source.entry.id))?
        .with_guessed_format()
        .map_err(|error| format!("failed to inspect PNG asset {}: {error}", source.entry.id))?
        .decode()
        .map_err(|error| format!("failed to decode PNG asset {}: {error}", source.entry.id))
}

fn validate_png_dimensions(
    source: &ResolvedAsset,
    declared_width: u32,
    declared_height: u32,
) -> Result<(), String> {
    let image = decode_png(source)?;
    if image.width() == declared_width && image.height() == declared_height {
        Ok(())
    } else {
        Err(format!(
            "PNG asset {} dimensions are {}x{}, manifest declares {declared_width}x{declared_height}",
            source.entry.id,
            image.width(),
            image.height()
        ))
    }
}

fn display_scale(display: &AssetDisplay) -> f64 {
    f64::min(
        display.max_physical_width as f64 / display.logical_width as f64,
        display.max_physical_height as f64 / display.logical_height as f64,
    )
}

fn prepared_axis(logical: u32, display_scale: f64, render_scale: f64) -> u32 {
    (logical as f64 * display_scale * render_scale)
        .ceil()
        .clamp(1.0, 16_384.0) as u32
}

fn resize_png_high_quality(
    image: &image::DynamicImage,
    output_width: u32,
    output_height: u32,
) -> image::DynamicImage {
    let source = image.to_rgba8();
    let linear_premultiplied =
        image::ImageBuffer::from_fn(source.width(), source.height(), |x, y| {
            let pixel = source.get_pixel(x, y);
            let alpha = f32::from(pixel[3]) / 255.0;
            image::Rgba([
                srgb_to_linear(f32::from(pixel[0]) / 255.0) * alpha,
                srgb_to_linear(f32::from(pixel[1]) / 255.0) * alpha,
                srgb_to_linear(f32::from(pixel[2]) / 255.0) * alpha,
                alpha,
            ])
        });
    let resized = image::imageops::resize(
        &linear_premultiplied,
        output_width,
        output_height,
        image::imageops::FilterType::Lanczos3,
    );
    let encoded = image::RgbaImage::from_fn(output_width, output_height, |x, y| {
        let pixel = resized.get_pixel(x, y);
        let alpha = pixel[3].clamp(0.0, 1.0);
        let encode = |channel: f32| {
            if alpha <= f32::EPSILON {
                0
            } else {
                normalized_to_u8(linear_to_srgb((channel / alpha).clamp(0.0, 1.0)))
            }
        };
        image::Rgba([
            encode(pixel[0]),
            encode(pixel[1]),
            encode(pixel[2]),
            normalized_to_u8(alpha),
        ])
    });
    image::DynamicImage::ImageRgba8(encoded)
}

fn srgb_to_linear(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(value: f32) -> f32 {
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

fn normalized_to_u8(value: f32) -> u8 {
    (value * 255.0).round().clamp(0.0, 255.0) as u8
}

fn strip_opaque_alpha(image: image::DynamicImage) -> image::DynamicImage {
    if image.color().has_alpha() && image.to_rgba8().pixels().all(|pixel| pixel[3] == 255) {
        image::DynamicImage::ImageRgb8(image.to_rgb8())
    } else {
        image
    }
}

fn validate_manifest_header(manifest: &AssetManifest) -> Result<(), AssetManifestError> {
    if manifest.schema != ASSET_MANIFEST_SCHEMA {
        return Err(manifest_error(
            "asset_manifest_schema_unsupported",
            None,
            None,
            format!(
                "expected {ASSET_MANIFEST_SCHEMA}, found {}",
                manifest.schema
            ),
        ));
    }
    if !(1..=ASSET_MANIFEST_VERSION).contains(&manifest.version) {
        return Err(manifest_error(
            "asset_manifest_version_unsupported",
            None,
            None,
            format!(
                "expected version 1..={ASSET_MANIFEST_VERSION}, found {}",
                manifest.version
            ),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedAssetSummary {
    pub copied_assets: usize,
    pub resized_assets: usize,
    pub cache_hits: usize,
    /// One line per file written in a target's format (the size report).
    pub transcoded: Vec<TranscodeRecord>,
}

fn validate_display(manifest: &AssetManifest) -> Result<(), AssetManifestError> {
    if manifest.version == 1
        && (manifest.display.is_some()
            || manifest.assets.iter().any(|entry| entry.prepare.is_some()))
    {
        return Err(manifest_error(
            "asset_display_requires_v2",
            None,
            None,
            "display preparation metadata requires manifest version 2",
        ));
    }
    if manifest.display.is_none() {
        if let Some(entry) = manifest.assets.iter().find(|entry| entry.prepare.is_some()) {
            return Err(entry_error(
                "asset_prepare_display_missing",
                entry,
                "sprite preparation requires top-level display metadata",
            ));
        }
    }
    if let Some(display) = &manifest.display {
        if display.logical_width == 0
            || display.logical_height == 0
            || display.max_physical_width == 0
            || display.max_physical_height == 0
            || display.max_physical_width > 16_384
            || display.max_physical_height > 16_384
        {
            return Err(manifest_error(
                "asset_display_dimensions_invalid",
                None,
                None,
                "display dimensions must be within 1..=16384",
            ));
        }
    }
    Ok(())
}

fn validate_entry(entry: &AssetEntry) -> Result<(), AssetManifestError> {
    if entry.id.is_empty()
        || entry.id.len() > 128
        || !entry
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return Err(entry_error(
            "asset_id_invalid",
            entry,
            "ID must be 1-128 ASCII letters, digits, '.', '_' or '-'",
        ));
    }
    if entry.content_sha256.len() != 64
        || !entry
            .content_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(entry_error(
            "asset_content_hash_invalid",
            entry,
            "content_sha256 must be 64 lowercase hexadecimal characters",
        ));
    }
    if let Some(hash) = &entry.prepared_from_sha256 {
        if hash.len() != 64
            || !hash
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(entry_error(
                "asset_prepared_source_hash_invalid",
                entry,
                "prepared_from_sha256 must be 64 lowercase hexadecimal characters",
            ));
        }
    }
    match entry.format {
        AssetFormat::Sprite {
            encoding,
            width,
            height,
            layout,
        } => {
            if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
                return Err(entry_error(
                    "asset_sprite_dimensions_invalid",
                    entry,
                    "sprite dimensions must be within 1..=16384",
                ));
            }
            // Mirrors the runtime's STASIS_GFX_MAX_SPRITE_PIXELS default. Larger
            // density-scaled rasters are downscaled at load; this logical size
            // could never load on any host.
            if u64::from(width) * u64::from(height) > MAX_SPRITE_LOGICAL_PIXELS {
                return Err(entry_error(
                    "asset_sprite_pixels_exceeded",
                    entry,
                    format!(
                        "sprite is {width}x{height} ({} pixels); the limit is {MAX_SPRITE_LOGICAL_PIXELS} pixels (for example 4096x4096). Split it or declare a smaller logical size",
                        u64::from(width) * u64::from(height)
                    ),
                ));
            }
            if let Some(layout) = layout {
                if layout.columns == 0
                    || layout.rows == 0
                    || layout.columns > MAX_SPRITE_SHEET_AXIS
                    || layout.rows > MAX_SPRITE_SHEET_AXIS
                    || width % layout.columns != 0
                    || height % layout.rows != 0
                    || width / layout.columns == 0
                    || height / layout.rows == 0
                {
                    return Err(entry_error(
                        "asset_sprite_layout_invalid",
                        entry,
                        format!(
                            "sprite-sheet layout must have columns and rows within 1..={MAX_SPRITE_SHEET_AXIS} and divide the nonzero sprite dimensions evenly"
                        ),
                    ));
                }
            }
            // A transcoded master keeps its source-path name, so its extension
            // no longer names the bytes; `encoding` records them instead.
            if entry.prepared_from_sha256.is_none() {
                validate_extension(entry, sprite_extension(encoding))?;
            }
        }
        AssetFormat::Audio {
            encoding,
            sample_rate,
            channels,
            duration_frames,
        } => {
            if !(8_000..=384_000).contains(&sample_rate)
                || !(1..=8).contains(&channels)
                || duration_frames == 0
            {
                return Err(entry_error("asset_audio_metadata_invalid", entry, "audio requires sample rate 8000..=384000, channels 1..=8, and nonzero duration"));
            }
            validate_extension(entry, audio_extension(encoding))?;
        }
        AssetFormat::Font { encoding } => {
            validate_extension(entry, font_extension(encoding))?;
        }
    }
    if let Some(prepare) = &entry.prepare {
        if !matches!(entry.format, AssetFormat::Sprite { .. }) {
            return Err(entry_error(
                "asset_prepare_non_sprite",
                entry,
                "prepare metadata is only valid for sprites",
            ));
        }
        if prepare.max_logical_width == 0
            || prepare.max_logical_height == 0
            || !prepare.max_render_scale.is_finite()
            || !(1.0..=8.0).contains(&prepare.max_render_scale)
        {
            return Err(entry_error(
                "asset_prepare_invalid",
                entry,
                "logical dimensions must be nonzero and max_render_scale must be within 1.0..=8.0",
            ));
        }
    }
    Ok(())
}

fn validate_extension(entry: &AssetEntry, expected: &str) -> Result<(), AssetManifestError> {
    let actual = Path::new(&entry.path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    if !(actual.eq_ignore_ascii_case(expected)
        || expected == "jpeg" && actual.eq_ignore_ascii_case("jpg"))
    {
        return Err(entry_error(
            "asset_format_extension_mismatch",
            entry,
            format!("declared format requires .{expected}"),
        ));
    }
    Ok(())
}

fn sprite_extension(encoding: SpriteEncoding) -> &'static str {
    match encoding {
        SpriteEncoding::Png => "png",
        SpriteEncoding::Svg => "svg",
        SpriteEncoding::Jpeg => "jpeg",
        SpriteEncoding::Webp => "webp",
    }
}

fn audio_extension(encoding: AudioEncoding) -> &'static str {
    match encoding {
        AudioEncoding::Wav => "wav",
        AudioEncoding::Ogg => "ogg",
        AudioEncoding::Mp3 => "mp3",
        AudioEncoding::M4a => "m4a",
    }
}

fn font_extension(encoding: FontEncoding) -> &'static str {
    match encoding {
        FontEncoding::Ttf => "ttf",
        FontEncoding::Otf => "otf",
    }
}

fn validate_relative_asset_path(path: &str) -> Result<PathBuf, &'static str> {
    if path.is_empty() || path.contains('\\') {
        return Err("asset path must use nonempty forward-slash project-relative syntax");
    }
    let parsed = Path::new(path);
    if parsed.is_absolute() || !path.starts_with("assets/") {
        return Err("asset path must be relative and remain under assets/");
    }
    if parsed
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err("asset path cannot contain root, parent, or current-directory components");
    }
    Ok(parsed.to_path_buf())
}

fn validate_dependencies(
    entries: &[AssetEntry],
    ids: &BTreeSet<String>,
) -> Result<(), AssetManifestError> {
    let by_id = entries
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    for entry in entries {
        let mut unique = BTreeSet::new();
        for dependency in &entry.dependencies {
            if dependency == &entry.id || !unique.insert(dependency) {
                return Err(entry_error(
                    "asset_dependency_invalid",
                    entry,
                    format!("invalid dependency {dependency}"),
                ));
            }
            if !ids.contains(dependency) {
                return Err(entry_error(
                    "asset_dependency_missing",
                    entry,
                    format!("missing dependency {dependency}"),
                ));
            }
        }
    }
    let mut complete = BTreeSet::new();
    let mut active = BTreeSet::new();
    for id in &by_id {
        visit_dependencies(id.0, &by_id, &mut active, &mut complete)?;
    }
    Ok(())
}

fn visit_dependencies<'a>(
    id: &'a str,
    entries: &BTreeMap<&'a str, &'a AssetEntry>,
    active: &mut BTreeSet<&'a str>,
    complete: &mut BTreeSet<&'a str>,
) -> Result<(), AssetManifestError> {
    if complete.contains(id) {
        return Ok(());
    }
    if !active.insert(id) {
        return Err(entry_error(
            "asset_dependency_cycle",
            entries[id],
            "asset dependencies must be acyclic",
        ));
    }
    for dependency in &entries[id].dependencies {
        visit_dependencies(dependency, entries, active, complete)?;
    }
    active.remove(id);
    complete.insert(id);
    Ok(())
}

fn read_bounded(
    path: &Path,
    limit: u64,
    code: &'static str,
) -> Result<Vec<u8>, AssetManifestError> {
    let file = File::open(path).map_err(|error| {
        manifest_error(
            "asset_manifest_read_failed",
            None,
            Some(path),
            error.to_string(),
        )
    })?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| {
            manifest_error(
                "asset_manifest_read_failed",
                None,
                Some(path),
                error.to_string(),
            )
        })?;
    if bytes.len() as u64 > limit {
        return Err(manifest_error(
            code,
            None,
            Some(path),
            format!("manifest exceeds limit {limit} bytes"),
        ));
    }
    Ok(bytes)
}

fn sha256_file(
    path: &Path,
    limit: u64,
    reject_carriage_returns: bool,
) -> Result<(String, u64), (&'static str, String)> {
    let mut file =
        File::open(path).map_err(|error| ("asset_file_read_failed", error.to_string()))?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 32 * 1024];
    let mut length = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| ("asset_file_read_failed", error.to_string()))?;
        if read == 0 {
            break;
        }
        length = length
            .checked_add(read as u64)
            .ok_or(("asset_file_too_large", "asset length overflow".to_string()))?;
        if length > limit {
            return Err((
                "asset_file_too_large",
                format!("asset exceeds {limit} bytes"),
            ));
        }
        if reject_carriage_returns && buffer[..read].contains(&b'\r') {
            return Err((
                "asset_svg_line_endings_not_lf",
                "SVG asset bytes must use LF line endings; add `*.svg text eol=lf` to .gitattributes"
                    .to_string(),
            ));
        }
        digest.update(&buffer[..read]);
    }
    Ok((format!("{:x}", digest.finalize()), length))
}

fn entry_error(
    code: &'static str,
    entry: &AssetEntry,
    detail: impl Into<String>,
) -> AssetManifestError {
    manifest_error(code, Some(&entry.id), Some(Path::new(&entry.path)), detail)
}

fn manifest_error(
    code: &'static str,
    entry_id: Option<&str>,
    path: Option<&Path>,
    detail: impl Into<String>,
) -> AssetManifestError {
    AssetManifestError {
        code,
        entry_id: entry_id.map(str::to_string),
        path: path.map(|value| value.to_string_lossy().replace('\\', "/")),
        detail: detail.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn project(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("stasis_assets_{name}_{stamp}"));
        fs::create_dir_all(root.join("assets/images")).unwrap();
        fs::create_dir_all(root.join("assets/audio")).unwrap();
        fs::create_dir_all(root.join("assets/fonts")).unwrap();
        root
    }

    fn sprite(id: &str, path: &str, bytes: &[u8]) -> AssetEntry {
        AssetEntry {
            id: id.to_string(),
            path: path.to_string(),
            content_sha256: sha256_bytes(bytes),
            prepared_from_sha256: None,
            format: AssetFormat::Sprite {
                encoding: SpriteEncoding::Png,
                width: 2,
                height: 3,
                layout: None,
            },
            prepare: None,
            dependencies: vec![],
        }
    }

    fn svg_sprite(id: &str, path: &str, bytes: &[u8]) -> AssetEntry {
        AssetEntry {
            id: id.to_string(),
            path: path.to_string(),
            content_sha256: sha256_bytes(bytes),
            prepared_from_sha256: None,
            format: AssetFormat::Sprite {
                encoding: SpriteEncoding::Svg,
                width: 2,
                height: 3,
                layout: None,
            },
            prepare: None,
            dependencies: vec![],
        }
    }

    fn write_manifest(root: &Path, entries: Vec<AssetEntry>) {
        let manifest = AssetManifest {
            schema: ASSET_MANIFEST_SCHEMA.to_string(),
            version: ASSET_MANIFEST_VERSION,
            display: None,
            dynamic_assets: Vec::new(),
            assets: entries,
        };
        fs::write(
            root.join(DEFAULT_ASSET_MANIFEST_PATH),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
    }

    fn wav_bytes(channels: u16, sample_rate: u32, frames: u32, bits: u16) -> Vec<u8> {
        let data_len = frames * u32::from(channels) * u32::from(bits / 8);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        let block = u32::from(channels) * u32::from(bits / 8);
        bytes.extend_from_slice(&(sample_rate * block).to_le_bytes());
        bytes.extend_from_slice(&(block as u16).to_le_bytes());
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        bytes.resize(bytes.len() + data_len as usize, 0);
        bytes
    }

    /// MPEG1 Layer III, 128 kbps, 44.1 kHz frames (417 bytes without padding).
    fn mp3_bytes(frames: usize, mono: bool, info_frame: bool) -> Vec<u8> {
        let mut bytes = b"ID3\x04\x00\x00\x00\x00\x00\x05hello".to_vec();
        let mode = if mono { 0xc4 } else { 0x44 };
        for index in 0..frames {
            let start = bytes.len();
            bytes.extend_from_slice(&[0xff, 0xfb, 0x90, mode]);
            bytes.resize(start + 417, 0);
            if info_frame && index == 0 {
                let side_info = if mono { 17 } else { 32 };
                bytes[start + 4 + side_info..start + 8 + side_info].copy_from_slice(b"Info");
            }
        }
        bytes
    }

    #[test]
    fn audio_metadata_is_inferred_from_wav_and_mp3_headers() {
        assert_eq!(
            infer_wav_metadata(&wav_bytes(2, 48_000, 960, 16)),
            Ok((48_000, 2, 960))
        );
        assert_eq!(
            infer_wav_metadata(&wav_bytes(1, 22_050, 7, 16)),
            Ok((22_050, 1, 7))
        );
        assert!(infer_wav_metadata(&wav_bytes(2, 48_000, 10, 8)).is_err());
        assert!(infer_wav_metadata(b"not a wav").is_err());

        assert_eq!(
            infer_mp3_metadata(&mp3_bytes(10, false, false)),
            Ok((44_100, 2, 11_520))
        );
        assert_eq!(
            infer_mp3_metadata(&mp3_bytes(10, true, true)),
            Ok((44_100, 1, 10_368))
        );
        assert!(infer_mp3_metadata(b"ID3\x04\x00\x00\x00\x00\x00\x00").is_err());
    }

    #[test]
    fn literal_audio_paths_need_no_manifest() {
        let root = project("audio_inference");
        fs::write(
            root.join("assets/audio/pond.wav"),
            wav_bytes(1, 44_100, 441, 16),
        )
        .unwrap();
        fs::write(
            root.join("assets/audio/splash.mp3"),
            mp3_bytes(3, false, false),
        )
        .unwrap();
        let paths = BTreeSet::from([
            "assets/audio/pond.wav".to_string(),
            "assets/audio/splash.mp3".to_string(),
        ]);
        let resolved = resolve_project_asset_paths(&root, &paths, AssetLimits::default())
            .expect("audio inferred without a manifest");
        let formats: Vec<_> = resolved
            .assets
            .iter()
            .map(|asset| asset.entry.format.clone())
            .collect();
        assert!(formats.contains(&AssetFormat::Audio {
            encoding: AudioEncoding::Wav,
            sample_rate: 44_100,
            channels: 1,
            duration_frames: 441,
        }));
        assert!(formats.contains(&AssetFormat::Audio {
            encoding: AudioEncoding::Mp3,
            sample_rate: 44_100,
            channels: 2,
            duration_frames: 3_456,
        }));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inferred_png_sprites_prepare_from_load_sizes() {
        let root = project("inferred_prepare");
        let image = image::RgbaImage::from_pixel(400, 300, image::Rgba([10, 200, 30, 255]));
        image.save(root.join("assets/images/hero.png")).unwrap();
        image.save(root.join("assets/images/loose.png")).unwrap();
        let paths = BTreeSet::from([
            "assets/images/hero.png".to_string(),
            "assets/images/loose.png".to_string(),
        ]);
        let mut resolved =
            resolve_project_asset_paths(&root, &paths, AssetLimits::default()).unwrap();
        let display = AssetDisplay {
            logical_width: 360,
            logical_height: 720,
            max_physical_width: 720,
            max_physical_height: 1440,
            scale_mode: AssetScaleMode::Fit,
        };
        let sizes = BTreeMap::from([("assets/images/hero.png".to_string(), (40, 30))]);
        let without_size = prepare_inferred_sprites(&mut resolved, display, &sizes);
        assert_eq!(without_size, vec!["assets/images/loose.png".to_string()]);

        let output = root.join("out");
        let summary = prepare_asset_bundle(&resolved, &output, root.join("cache")).unwrap();
        assert_eq!(summary.resized_assets, 1);
        // 40x30 logical at a 2x display scale prepares to 80x60.
        let hero = image::open(output.join("assets/images/hero.png")).unwrap();
        assert_eq!((hero.width(), hero.height()), (80, 60));
        let loose = image::open(output.join("assets/images/loose.png")).unwrap();
        assert_eq!((loose.width(), loose.height()), (400, 300));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn oversized_logical_sprite_is_rejected_at_manifest_load() {
        let root = project("sprite_pixels");
        let bytes =
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8192\" height=\"4096\"></svg>\n";
        fs::write(root.join("assets/images/huge.svg"), bytes).unwrap();
        let mut huge = svg_sprite("huge", "assets/images/huge.svg", bytes);
        huge.format = AssetFormat::Sprite {
            encoding: SpriteEncoding::Svg,
            width: 8192,
            height: 4096,
            layout: None,
        };
        write_manifest(&root, vec![huge]);
        let error = load_project_asset_manifest(&root, AssetLimits::default())
            .expect_err("33M-pixel sprite cannot load on any host");
        assert_eq!(error.code, "asset_sprite_pixels_exceeded");
        assert!(error.to_string().contains("8192x4096"), "{error}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn asset_package_identity_binds_exact_manifest_bytes_and_rejects_drift() {
        let root = project("package_identity");
        let manifest_bytes = br#"{"schema":"stasis-assets","version":2,"assets":[]}"#;
        fs::write(root.join(DEFAULT_ASSET_MANIFEST_PATH), manifest_bytes).unwrap();

        let identity = write_asset_package_identity(&root).expect("write identity");
        assert_eq!(identity.schema, ASSET_PACKAGE_IDENTITY_SCHEMA);
        assert_eq!(identity.version, ASSET_PACKAGE_IDENTITY_VERSION);
        assert_eq!(identity.manifest_path, DEFAULT_ASSET_MANIFEST_PATH);
        assert_eq!(identity.manifest_sha256, sha256_bytes(manifest_bytes));
        identity.validate().expect("valid identity");

        let encoded = fs::read(root.join(ASSET_PACKAGE_IDENTITY_PATH)).unwrap();
        let decoded: AssetPackageIdentity = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded, identity);

        let mut unsupported = identity.clone();
        unsupported.version += 1;
        assert_eq!(
            unsupported.validate().unwrap_err().code,
            "asset_package_version_unsupported"
        );
        let mut bad_hash = identity;
        bad_hash.manifest_sha256 = "ABC".to_string();
        assert_eq!(
            bad_hash.validate().unwrap_err().code,
            "asset_package_manifest_hash_invalid"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolves_and_prepares_declared_font_assets() {
        let root = project("font");
        let bytes = b"test font bytes";
        fs::write(root.join("assets/fonts/ui.ttf"), bytes).unwrap();
        write_manifest(
            &root,
            vec![AssetEntry {
                id: "ui".to_string(),
                path: "assets/fonts/ui.ttf".to_string(),
                content_sha256: sha256_bytes(bytes),
                prepared_from_sha256: None,
                format: AssetFormat::Font {
                    encoding: FontEncoding::Ttf,
                },
                prepare: None,
                dependencies: vec![],
            }],
        );

        let resolved = load_project_asset_manifest(&root, AssetLimits::default()).unwrap();
        assert_eq!(resolved.assets[0].entry.id, "ui");
        assert_eq!(
            prepare_asset_bundle(&resolved, root.join("output"), root.join("cache"))
                .unwrap()
                .copied_assets,
            1
        );
        assert_eq!(
            fs::read(root.join("output/assets/fonts/ui.ttf")).unwrap(),
            bytes
        );
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn resolves_and_packages_static_svg_without_source_manifest() {
        let root = project("generated_svg");
        let bytes = br#"<svg xmlns="http://www.w3.org/2000/svg" width="37" height="19"><path d="M0 0"/></svg>"#;
        let path = "assets/images/hero.svg";
        fs::write(root.join(path), bytes).unwrap();

        let resolved = resolve_project_asset_paths(
            &root,
            &BTreeSet::from([path.to_string()]),
            AssetLimits::default(),
        )
        .unwrap();
        assert!(!root.join(DEFAULT_ASSET_MANIFEST_PATH).exists());
        assert_eq!(resolved.assets.len(), 1);
        assert_eq!(resolved.assets[0].entry.content_sha256, sha256_bytes(bytes));
        assert_eq!(
            resolved.assets[0].entry.format,
            AssetFormat::Sprite {
                encoding: SpriteEncoding::Svg,
                width: 37,
                height: 19,
                layout: None,
            }
        );

        let output = root.join("output");
        prepare_asset_bundle(&resolved, &output, root.join("cache")).unwrap();
        assert!(!root.join(DEFAULT_ASSET_MANIFEST_PATH).exists());
        assert_eq!(fs::read(output.join(path)).unwrap(), bytes);
        let generated: AssetManifest =
            serde_json::from_slice(&fs::read(output.join(DEFAULT_ASSET_MANIFEST_PATH)).unwrap())
                .unwrap();
        assert_eq!(generated.assets, vec![resolved.assets[0].entry.clone()]);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn generated_static_png_uses_decoded_intrinsic_dimensions() {
        let root = project("generated_png");
        let path = "assets/images/hero.png";
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            23,
            11,
            image::Rgba([1, 2, 3, 255]),
        ))
        .save_with_format(root.join(path), image::ImageFormat::Png)
        .unwrap();

        let resolved = resolve_project_asset_paths(
            &root,
            &BTreeSet::from([path.to_string()]),
            AssetLimits::default(),
        )
        .unwrap();
        assert_eq!(
            resolved.assets[0].entry.format,
            AssetFormat::Sprite {
                encoding: SpriteEncoding::Png,
                width: 23,
                height: 11,
                layout: None,
            }
        );
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn rejects_manifest_entry_with_non_exact_disk_casing() {
        let root = project("case");
        let bytes = b"sprite";
        fs::write(root.join("assets/images/hero.png"), bytes).unwrap();
        write_manifest(&root, vec![sprite("hero", "assets/Images/hero.png", bytes)]);
        let error = load_project_asset_manifest(&root, AssetLimits::default()).unwrap_err();
        assert_eq!(error.code, "asset_path_case_mismatch");
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn rejects_manifest_asset_symlink_that_escapes_assets_directory() {
        let root = project("symlink_escape");
        fs::create_dir_all(root.join("private")).unwrap();
        let bytes = b"private sprite";
        fs::write(root.join("private/hero.png"), bytes).unwrap();
        let link = root.join("assets/link");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(root.join("private"), &link).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(root.join("private"), &link).is_ok();
        if !linked {
            fs::remove_dir_all(root).ok();
            return;
        }
        write_manifest(
            &root,
            vec![sprite("private", "assets/link/hero.png", bytes)],
        );
        let error = load_project_asset_manifest(&root, AssetLimits::default()).unwrap_err();
        assert_eq!(error.code, "asset_path_outside_assets");
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn resolves_sorted_assets_with_stable_handles_and_hashes() {
        let root = project("resolve");
        let ball = b"ball png";
        let paddle = b"paddle png";
        fs::write(root.join("assets/images/ball.png"), ball).unwrap();
        fs::write(root.join("assets/images/paddle.png"), paddle).unwrap();
        let mut paddle_entry = sprite("paddle", "assets/images/paddle.png", paddle);
        paddle_entry.dependencies.push("ball".to_string());
        let ball_entry = sprite("ball", "assets/images/ball.png", ball);
        let expected_handle = stable_asset_handle(&ball_entry);
        assert_eq!(expected_handle.get(), 0xa55f_97e3);
        assert_eq!(
            AssetHandle::from_i32(expected_handle.as_i32()),
            Some(expected_handle)
        );
        assert_eq!(AssetHandle::from_u32(0), None);
        write_manifest(&root, vec![paddle_entry, ball_entry]);

        let resolved = load_project_asset_manifest(&root, AssetLimits::default()).unwrap();
        assert_eq!(
            resolved
                .assets
                .iter()
                .map(|asset| asset.entry.id.as_str())
                .collect::<Vec<_>>(),
            vec!["ball", "paddle"]
        );
        assert_eq!(resolved.by_id("ball").unwrap().handle, expected_handle);
        assert_eq!(
            resolved.by_handle(expected_handle).unwrap().byte_length,
            ball.len() as u64
        );
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn retained_paths_include_dependencies_and_prepare_only_the_subset() {
        let root = project("retained_paths");
        let ball = b"ball png";
        let paddle = b"paddle png";
        let unused = b"unused png";
        fs::write(root.join("assets/images/ball.png"), ball).unwrap();
        fs::write(root.join("assets/images/paddle.png"), paddle).unwrap();
        fs::write(root.join("assets/images/unused.png"), unused).unwrap();
        let mut paddle_entry = sprite("paddle", "assets/images/paddle.png", paddle);
        paddle_entry.dependencies.push("ball".to_string());
        write_manifest(
            &root,
            vec![
                sprite("ball", "assets/images/ball.png", ball),
                paddle_entry,
                sprite("unused", "assets/images/unused.png", unused),
            ],
        );

        let resolved = load_project_asset_manifest(&root, AssetLimits::default()).unwrap();
        let retained =
            resolved.retain_paths(&BTreeSet::from(["assets/images/paddle.png".to_string()]));
        assert_eq!(
            retained
                .assets
                .iter()
                .map(|asset| asset.entry.id.as_str())
                .collect::<Vec<_>>(),
            vec!["ball", "paddle"]
        );

        let output = root.join("output");
        prepare_asset_bundle(&retained, &output, root.join("cache")).unwrap();
        assert!(output.join("assets/images/ball.png").is_file());
        assert!(output.join("assets/images/paddle.png").is_file());
        assert!(!output.join("assets/images/unused.png").exists());
        let output_manifest: AssetManifest =
            serde_json::from_slice(&fs::read(output.join(DEFAULT_ASSET_MANIFEST_PATH)).unwrap())
                .unwrap();
        assert_eq!(
            output_manifest
                .assets
                .iter()
                .map(|asset| asset.id.as_str())
                .collect::<Vec<_>>(),
            vec!["ball", "paddle"]
        );
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn rejects_paths_outside_project_and_hash_mismatches() {
        let root = project("deny");
        let bytes = b"image";
        fs::write(root.join("assets/images/ball.png"), bytes).unwrap();
        let mut entry = sprite("ball", "../ball.png", bytes);
        write_manifest(&root, vec![entry.clone()]);
        assert_eq!(
            load_project_asset_manifest(&root, AssetLimits::default())
                .unwrap_err()
                .code,
            "asset_path_invalid"
        );

        entry.path = "assets/images/ball.png".to_string();
        entry.content_sha256 = "0".repeat(64);
        write_manifest(&root, vec![entry]);
        assert_eq!(
            load_project_asset_manifest(&root, AssetLimits::default())
                .unwrap_err()
                .code,
            "asset_content_hash_mismatch"
        );
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn accepts_lf_svg_with_matching_raw_hash() {
        let root = project("svg_lf");
        let bytes = b"<svg>\n  <path/>\n</svg>\n";
        fs::write(root.join("assets/images/hero.svg"), bytes).unwrap();
        write_manifest(
            &root,
            vec![svg_sprite("hero", "assets/images/hero.svg", bytes)],
        );

        let resolved = load_project_asset_manifest(&root, AssetLimits::default()).unwrap();
        assert_eq!(resolved.assets[0].byte_length, bytes.len() as u64);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn rejects_crlf_svg_even_when_raw_hash_matches() {
        let root = project("svg_crlf");
        let bytes = b"<svg>\r\n  <path/>\r\n</svg>\r\n";
        fs::write(root.join("assets/images/hero.svg"), bytes).unwrap();
        write_manifest(
            &root,
            vec![svg_sprite("hero", "assets/images/hero.svg", bytes)],
        );

        let error = load_project_asset_manifest(&root, AssetLimits::default()).unwrap_err();
        assert_eq!(error.code, "asset_svg_line_endings_not_lf");
        assert!(error.detail.contains("*.svg text eol=lf"));
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn rejects_lone_carriage_return_in_svg() {
        let root = project("svg_cr");
        let bytes = b"<svg>\r  <path/>\r</svg>\r";
        fs::write(root.join("assets/images/hero.svg"), bytes).unwrap();
        write_manifest(
            &root,
            vec![svg_sprite("hero", "assets/images/hero.svg", bytes)],
        );

        let error = load_project_asset_manifest(&root, AssetLimits::default()).unwrap_err();
        assert_eq!(error.code, "asset_svg_line_endings_not_lf");
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn non_svg_asset_with_carriage_return_still_uses_exact_hash() {
        let root = project("png_cr");
        let bytes = b"binary\rdata";
        fs::write(root.join("assets/images/hero.png"), bytes).unwrap();
        write_manifest(&root, vec![sprite("hero", "assets/images/hero.png", bytes)]);

        let resolved = load_project_asset_manifest(&root, AssetLimits::default()).unwrap();
        assert_eq!(resolved.assets[0].byte_length, bytes.len() as u64);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn rejects_missing_and_cyclic_dependencies() {
        let root = project("deps");
        let bytes = b"image";
        fs::write(root.join("assets/images/a.png"), bytes).unwrap();
        fs::write(root.join("assets/images/b.png"), bytes).unwrap();
        let mut a = sprite("a", "assets/images/a.png", bytes);
        a.dependencies.push("missing".to_string());
        write_manifest(&root, vec![a.clone()]);
        assert_eq!(
            load_project_asset_manifest(&root, AssetLimits::default())
                .unwrap_err()
                .code,
            "asset_dependency_missing"
        );

        let mut b = sprite("b", "assets/images/b.png", bytes);
        a.dependencies = vec!["b".to_string()];
        b.dependencies = vec!["a".to_string()];
        write_manifest(&root, vec![a, b]);
        assert_eq!(
            load_project_asset_manifest(&root, AssetLimits::default())
                .unwrap_err()
                .code,
            "asset_dependency_cycle"
        );
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn rejects_future_versions_and_oversized_assets() {
        let root = project("limits");
        let bytes = b"image";
        fs::write(root.join("assets/images/ball.png"), bytes).unwrap();
        let entry = sprite("ball", "assets/images/ball.png", bytes);
        write_manifest(&root, vec![entry]);
        let limits = AssetLimits {
            max_asset_bytes: 2,
            ..AssetLimits::default()
        };
        assert_eq!(
            load_project_asset_manifest(&root, limits).unwrap_err().code,
            "asset_file_too_large"
        );

        let mut json: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join(DEFAULT_ASSET_MANIFEST_PATH)).unwrap())
                .unwrap();
        json["version"] = serde_json::json!(ASSET_MANIFEST_VERSION + 1);
        fs::write(
            root.join(DEFAULT_ASSET_MANIFEST_PATH),
            serde_json::to_vec(&json).unwrap(),
        )
        .unwrap();
        assert_eq!(
            load_project_asset_manifest(&root, AssetLimits::default())
                .unwrap_err()
                .code,
            "asset_manifest_version_unsupported"
        );
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn old_sprite_json_defaults_to_no_layout_and_omits_field() {
        let format: AssetFormat =
            serde_json::from_str(r#"{"kind":"sprite","encoding":"svg","width":32,"height":32}"#)
                .unwrap();
        assert_eq!(
            format,
            AssetFormat::Sprite {
                encoding: SpriteEncoding::Svg,
                width: 32,
                height: 32,
                layout: None,
            }
        );
        assert!(serde_json::to_value(&format)
            .unwrap()
            .get("layout")
            .is_none());
    }

    #[test]
    fn sprite_layout_roundtrips_and_rejects_invalid_grids() {
        let layout = SpriteSheetLayout {
            columns: 4,
            rows: 3,
        };
        let format = AssetFormat::Sprite {
            encoding: SpriteEncoding::Png,
            width: 800,
            height: 600,
            layout: Some(layout),
        };
        let encoded = serde_json::to_string(&format).unwrap();
        assert_eq!(
            serde_json::from_str::<AssetFormat>(&encoded).unwrap(),
            format
        );

        let root = project("sprite_layout_invalid");
        let bytes = b"sprite layout";
        let path = "assets/images/sheet.png";
        fs::write(root.join("assets/images/sheet.png"), bytes).unwrap();
        let cases = [
            SpriteSheetLayout {
                columns: 0,
                rows: 1,
            },
            SpriteSheetLayout {
                columns: MAX_SPRITE_SHEET_AXIS + 1,
                rows: 1,
            },
            SpriteSheetLayout {
                columns: 4,
                rows: 4,
            },
        ];
        for invalid in cases {
            let mut entry = sprite("sheet", path, bytes);
            entry.format = AssetFormat::Sprite {
                encoding: SpriteEncoding::Png,
                width: 2,
                height: 3,
                layout: Some(invalid),
            };
            write_manifest(&root, vec![entry]);
            let error = load_project_asset_manifest(&root, AssetLimits::default()).unwrap_err();
            assert_eq!(error.code, "asset_sprite_layout_invalid");
        }
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn prepares_png_for_logical_display_size_and_reuses_cache() {
        let root = project("prepare_png");
        let source_path = root.join("assets/images/hero.png");
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            800,
            800,
            image::Rgba([20, 40, 60, 255]),
        ))
        .save_with_format(&source_path, image::ImageFormat::Png)
        .unwrap();
        let source_bytes = fs::read(&source_path).unwrap();
        let mut hero = sprite("hero", "assets/images/hero.png", &source_bytes);
        hero.format = AssetFormat::Sprite {
            encoding: SpriteEncoding::Png,
            width: 800,
            height: 800,
            layout: Some(SpriteSheetLayout {
                columns: 4,
                rows: 4,
            }),
        };
        hero.prepare = Some(SpritePreparation {
            max_logical_width: 50,
            max_logical_height: 50,
            max_render_scale: 1.0,
        });
        let manifest = AssetManifest {
            schema: ASSET_MANIFEST_SCHEMA.to_string(),
            version: ASSET_MANIFEST_VERSION,
            display: Some(AssetDisplay {
                logical_width: 100,
                logical_height: 200,
                max_physical_width: 400,
                max_physical_height: 1000,
                scale_mode: AssetScaleMode::Fit,
            }),
            dynamic_assets: Vec::new(),
            assets: vec![hero],
        };
        fs::write(
            root.join(DEFAULT_ASSET_MANIFEST_PATH),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let resolved = load_project_asset_manifest(&root, AssetLimits::default()).unwrap();
        let output = root.join("output");
        let cache = root.join("cache");

        let first = prepare_asset_bundle(&resolved, &output, &cache).unwrap();
        assert_eq!(first.resized_assets, 1);
        assert_eq!(first.cache_hits, 0);
        let prepared = image::open(output.join("assets/images/hero.png")).unwrap();
        assert_eq!((prepared.width(), prepared.height()), (200, 200));
        assert_eq!(prepared.width() % 4, 0);
        assert_eq!(prepared.height() % 4, 0);
        assert_eq!(prepared.color(), image::ColorType::Rgb8);
        let generated: AssetManifest =
            serde_json::from_slice(&fs::read(output.join(DEFAULT_ASSET_MANIFEST_PATH)).unwrap())
                .unwrap();
        assert_eq!(
            generated.assets[0].prepared_from_sha256,
            Some(sha256_bytes(&source_bytes))
        );
        assert_ne!(
            generated.assets[0].content_sha256,
            sha256_bytes(&source_bytes)
        );
        assert_eq!(
            generated.assets[0].format,
            AssetFormat::Sprite {
                encoding: SpriteEncoding::Png,
                width: 200,
                height: 200,
                layout: Some(SpriteSheetLayout {
                    columns: 4,
                    rows: 4,
                }),
            }
        );

        let second = prepare_asset_bundle(&resolved, &output, &cache).unwrap();
        assert_eq!(second.resized_assets, 1);
        assert_eq!(second.cache_hits, 1);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn prepared_png_resizes_in_linear_light() {
        let source = image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(2, 1, |x, _| {
            let value = if x == 0 { 0 } else { 255 };
            image::Rgba([value, value, value, 255])
        }));

        let resized = resize_png_high_quality(&source, 1, 1).to_rgba8();
        let value = resized.get_pixel(0, 0)[0];

        assert!(
            (180..=195).contains(&value),
            "linear-light midpoint should be near 188, found {value}"
        );
    }

    #[test]
    fn prepared_png_resizes_premultiplied_alpha_without_color_halos() {
        let source = image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(2, 1, |x, _| {
            if x == 0 {
                image::Rgba([255, 0, 0, 255])
            } else {
                image::Rgba([0, 0, 255, 0])
            }
        }));

        let resized = resize_png_high_quality(&source, 1, 1).to_rgba8();
        let pixel = resized.get_pixel(0, 0);

        assert!(pixel[0] >= 250, "opaque color should remain red: {pixel:?}");
        assert!(
            pixel[2] <= 5,
            "transparent blue must not bleed in: {pixel:?}"
        );
        assert!(
            (120..=135).contains(&pixel[3]),
            "alpha should average: {pixel:?}"
        );
    }
}

#[cfg(test)]
mod header_size_tests {
    use super::{jpeg_dimensions, webp_dimensions};

    const JPG: &[u8] = include_bytes!("../../../runtime/tests/fixtures/image-formats/solid.jpg");
    const WEBP_ALPHA: &[u8] =
        include_bytes!("../../../runtime/tests/fixtures/image-formats/alpha.webp");

    #[test]
    fn jpeg_and_webp_sizes_come_from_their_headers() {
        assert_eq!(jpeg_dimensions(JPG), Some((32, 32)));
        assert_eq!(webp_dimensions(WEBP_ALPHA), Some((32, 32)));
        // Lossy and lossless streams without the extended header.
        let stream = |chunk: &[u8; 4], payload: &[u8]| {
            let mut bytes = b"RIFF".to_vec();
            bytes.extend([0; 4]);
            bytes.extend(b"WEBP");
            bytes.extend(chunk);
            bytes.extend([0; 4]);
            bytes.extend(payload);
            bytes
        };
        // Frame tag, start code, then 320 and 200 as 14-bit little endian.
        let lossy = stream(
            b"VP8 ",
            &[0, 0, 0, 0x9D, 0x01, 0x2A, 0x40, 0x01, 0xC8, 0x00],
        );
        assert_eq!(webp_dimensions(&lossy), Some((320, 200)));
        // Signature, then width - 1 and height - 1 packed as 14 bits each.
        let packed = (319_u32 | (199 << 14)).to_le_bytes();
        let lossless = stream(b"VP8L", &[0x2F, packed[0], packed[1], packed[2], packed[3]]);
        assert_eq!(webp_dimensions(&lossless), Some((320, 200)));
        assert_eq!(jpeg_dimensions(&JPG[..8]), None);
        assert_eq!(webp_dimensions(&WEBP_ALPHA[..20]), None);
    }
}

#[cfg(test)]
mod transcode_prepare_tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Stands in for libwebp: a RIFF/WEBP header plus the settings it received.
    struct FakeWebp;

    impl WebpEncoder for FakeWebp {
        fn identity(&self) -> String {
            "fake-webp-1".to_string()
        }

        fn encode_rgba(
            &self,
            width: u32,
            height: u32,
            rgba: &[u8],
            quality: Option<u8>,
        ) -> Result<Vec<u8>, String> {
            assert_eq!(rgba.len(), (width * height * 4) as usize);
            let mut out = b"RIFF\0\0\0\0WEBP".to_vec();
            out.extend_from_slice(format!("q={quality:?};{width}x{height}").as_bytes());
            Ok(out)
        }
    }

    fn project(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("stasis_transcode_{name}_{stamp}"));
        fs::create_dir_all(root.join("assets")).unwrap();
        root
    }

    fn write_png(path: &Path, width: u32, height: u32, alpha: u8) {
        image::RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([(x * 3) as u8, (y * 5) as u8, 90, alpha])
        })
        .save_with_format(path, image::ImageFormat::Png)
        .unwrap();
    }

    /// Compresses badly as PNG, so a lossy encoding is the smaller file.
    fn write_noise_png(path: &Path, side: u32) {
        image::RgbaImage::from_fn(side, side, |x, y| {
            let n = (x * 7919 + y * 104_729 + x * y * 31).wrapping_mul(2_654_435_761);
            image::Rgba([(n >> 8) as u8, (n >> 16) as u8, (n >> 24) as u8, 255])
        })
        .save_with_format(path, image::ImageFormat::Png)
        .unwrap();
    }

    fn resolve(root: &Path, path: &str) -> ResolvedAssetManifest {
        let paths = BTreeSet::from([path.to_string()]);
        resolve_project_asset_paths(root, &paths, AssetLimits::default()).unwrap()
    }

    fn target(value: serde_json::Value) -> TranscodeTarget {
        parse_transcode_targets(Some(&serde_json::json!({"web": value}))).unwrap()["web"].clone()
    }

    fn prepare(
        resolved: &ResolvedAssetManifest,
        destination: &Path,
        cache: &Path,
        target: &TranscodeTarget,
        webp: Option<&dyn WebpEncoder>,
    ) -> Result<PreparedAssetSummary, String> {
        let transcode = AssetTranscode { target, webp };
        prepare_asset_bundle_with_transcode(resolved, destination, cache, Some(&transcode))
    }

    #[test]
    fn webp_output_is_resized_cached_and_described_by_its_manifest_entry() {
        let root = project("webp");
        write_png(&root.join("assets/hero.png"), 64, 64, 255);
        let mut resolved = resolve(&root, "assets/hero.png");
        let display = AssetDisplay {
            logical_width: 100,
            logical_height: 100,
            max_physical_width: 50,
            max_physical_height: 50,
            scale_mode: AssetScaleMode::Fit,
        };
        let loads = BTreeMap::from([("assets/hero.png".to_string(), (40, 40))]);
        assert!(prepare_inferred_sprites(&mut resolved, display, &loads).is_empty());
        let web = target(serde_json::json!({"format": "webp", "quality": 80}));
        let cache = root.join("cache");
        let dest = root.join("out");

        let summary = prepare(&resolved, &dest, &cache, &web, Some(&FakeWebp)).unwrap();

        let bytes = fs::read(dest.join("assets/hero.png")).unwrap();
        assert!(bytes.starts_with(b"RIFF"));
        assert!(String::from_utf8_lossy(&bytes).ends_with("q=Some(80);20x20"));
        assert_eq!(summary.transcoded.len(), 1);
        let record = &summary.transcoded[0];
        assert_eq!(record.format, "webp");
        assert_eq!(record.quality, Some(80));
        assert!(!record.cache_hit);
        assert_eq!(record.encoder, "fake-webp-1");
        let master = sha256_bytes(&fs::read(root.join("assets/hero.png")).unwrap());
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(dest.join(DEFAULT_ASSET_MANIFEST_PATH)).unwrap())
                .unwrap();
        let entry = &manifest["assets"][0];
        assert_eq!(entry["path"], "assets/hero.png");
        assert_eq!(entry["format"]["encoding"], "webp");
        assert_eq!(entry["format"]["width"], 20);
        assert_eq!(entry["prepared_from_sha256"], master.as_str());

        let again = prepare(&resolved, &root.join("out2"), &cache, &web, Some(&FakeWebp)).unwrap();
        assert!(again.transcoded[0].cache_hit);
    }

    #[test]
    fn a_conversion_that_is_not_smaller_ships_the_png() {
        struct Bloated;
        impl WebpEncoder for Bloated {
            fn identity(&self) -> String {
                "bloated-1".to_string()
            }
            fn encode_rgba(
                &self,
                _: u32,
                _: u32,
                _: &[u8],
                _: Option<u8>,
            ) -> Result<Vec<u8>, String> {
                Ok(vec![0; 1 << 20])
            }
        }
        let web = target(serde_json::json!({"format": "webp", "quality": 80}));
        let display = || AssetDisplay {
            logical_width: 100,
            logical_height: 100,
            max_physical_width: 50,
            max_physical_height: 50,
            scale_mode: AssetScaleMode::Fit,
        };
        let loads = BTreeMap::from([("assets/hero.png".to_string(), (200, 200))]);

        // A one-pixel checkerboard is tiny as a master and large once resized,
        // so the original ships at its own size.
        let root = project("original");
        let checker = image::RgbaImage::from_fn(128, 128, |x, y| {
            let v = ((x + y) % 2) as u8 * 255;
            image::Rgba([v, v, v, 255])
        });
        let file = fs::File::create(root.join("assets/hero.png")).unwrap();
        image::ImageEncoder::write_image(
            image::codecs::png::PngEncoder::new_with_quality(
                file,
                image::codecs::png::CompressionType::Best,
                image::codecs::png::FilterType::Adaptive,
            ),
            checker.as_raw(),
            128,
            128,
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
        let master = fs::read(root.join("assets/hero.png")).unwrap();
        let mut resolved = resolve(&root, "assets/hero.png");
        assert!(prepare_inferred_sprites(&mut resolved, display(), &loads).is_empty());
        let dest = root.join("out");
        let summary = prepare(&resolved, &dest, &root.join("cache"), &web, Some(&Bloated)).unwrap();
        assert_eq!(fs::read(dest.join("assets/hero.png")).unwrap(), master);
        assert!(summary.transcoded[0].original);
        assert_eq!(summary.transcoded[0].format, "png");
        assert_eq!(summary.transcoded[0].rejected_bytes, Some(1 << 20));
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(dest.join(DEFAULT_ASSET_MANIFEST_PATH)).unwrap())
                .unwrap();
        assert_eq!(manifest["assets"][0]["format"]["width"], 128);
        assert!(manifest["assets"][0]["prepared_from_sha256"].is_null());

        // Noise shrinks with its dimensions, so the resized PNG ships.
        let root = project("resized");
        write_noise_png(&root.join("assets/hero.png"), 128);
        let mut resolved = resolve(&root, "assets/hero.png");
        assert!(prepare_inferred_sprites(&mut resolved, display(), &loads).is_empty());
        let dest = root.join("out");
        let summary = prepare(&resolved, &dest, &root.join("cache"), &web, Some(&Bloated)).unwrap();
        assert!(!summary.transcoded[0].original);
        assert_eq!(summary.transcoded[0].format, "png");
        let shipped = image::open(dest.join("assets/hero.png")).unwrap();
        assert_eq!((shipped.width(), shipped.height()), (100, 100));
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(dest.join(DEFAULT_ASSET_MANIFEST_PATH)).unwrap())
                .unwrap();
        assert_eq!(manifest["assets"][0]["format"]["encoding"], "png");
        assert_eq!(manifest["assets"][0]["format"]["width"], 100);
    }

    #[test]
    fn lossless_webp_and_per_file_overrides_pick_their_settings() {
        let root = project("override");
        write_png(&root.join("assets/hero.png"), 16, 16, 255);
        let resolved = resolve(&root, "assets/hero.png");
        let web = target(serde_json::json!({
            "format": "webp",
            "quality": 80,
            "overrides": {"assets/hero.png": {"format": "webp"}}
        }));
        let summary = prepare(
            &resolved,
            &root.join("out"),
            &root.join("cache"),
            &web,
            Some(&FakeWebp),
        )
        .unwrap();
        assert_eq!(summary.transcoded[0].quality, None);
        let bytes = fs::read(root.join("out/assets/hero.png")).unwrap();
        assert!(String::from_utf8_lossy(&bytes).ends_with("q=None;16x16"));
    }

    #[test]
    fn jpg_output_is_written_for_opaque_masters_and_refused_with_transparency() {
        let root = project("jpg");
        write_noise_png(&root.join("assets/opaque.png"), 32);
        write_png(&root.join("assets/clear.png"), 32, 32, 128);
        let jpg = target(serde_json::json!({"format": "jpg", "quality": 85}));

        let opaque = resolve(&root, "assets/opaque.png");
        let summary = prepare(&opaque, &root.join("out"), &root.join("cache"), &jpg, None).unwrap();
        assert_eq!(summary.transcoded[0].format, "jpg");
        let bytes = fs::read(root.join("out/assets/opaque.png")).unwrap();
        assert_eq!(&bytes[..3], &[0xFF, 0xD8, 0xFF]);

        let clear = resolve(&root, "assets/clear.png");
        let error = prepare(&clear, &root.join("out2"), &root.join("cache"), &jpg, None)
            .err()
            .expect("transparent JPEG must fail");
        assert!(error.contains("transparent pixels"), "{error}");
    }

    #[test]
    fn webp_without_an_encoder_and_lossy_masters_fail_clearly() {
        let root = project("refuse");
        write_png(&root.join("assets/hero.png"), 8, 8, 255);
        let resolved = resolve(&root, "assets/hero.png");
        let web = target(serde_json::json!({"format": "webp"}));
        let error = prepare(
            &resolved,
            &root.join("out"),
            &root.join("cache"),
            &web,
            None,
        )
        .err()
        .expect("webp needs an encoder");
        assert!(error.contains("needs a WebP encoder"), "{error}");

        image::RgbImage::from_pixel(8, 8, image::Rgb([9, 9, 9]))
            .save_with_format(root.join("assets/photo.jpg"), image::ImageFormat::Jpeg)
            .unwrap();
        let photo = resolve(&root, "assets/photo.jpg");
        let error = prepare(
            &photo,
            &root.join("out2"),
            &root.join("cache"),
            &web,
            Some(&FakeWebp),
        )
        .err()
        .expect("JPEG masters are lossy");
        assert!(error.contains("is a JPEG master"), "{error}");
    }
}

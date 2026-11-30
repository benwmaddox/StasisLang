//! `const NAME: AssetPaths = asset_folder("assets/dir", "*.png");`
//!
//! The folder is listed once per analysis, before constant collection. Every
//! later stage reads the resolved paths from `SourceFile::asset_folders`.

use crate::compiler::SourceFile;
use crate::frontend::body_parser::parse_value_expression_at;
use crate::frontend::parser::{parse_top_level_extern_functions, parse_top_level_type_layout};
use crate::ir::hir::SimpleExpr;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Arc;

pub(crate) const ASSET_PATHS_TYPE_NAME: &str = "AssetPaths";
pub(crate) const ASSET_FOLDER_BUILTIN: &str = "asset_folder";
pub(crate) const MAX_ASSET_FOLDER_ENTRIES: usize = 1024;

/// Resolved listings of one source file, keyed by `NAME` or `GROUP.NAME`.
pub type AssetFolderListings = BTreeMap<String, Arc<[String]>>;

#[derive(Debug, Clone)]
pub(crate) struct AssetFolderError {
    pub(crate) path: String,
    pub(crate) range: Range<usize>,
    pub(crate) symbol: String,
    pub(crate) message: String,
}

/// Where directory contents come from: an injected set of project asset paths,
/// or the filesystem under the project root.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AssetFolderSource<'a> {
    pub(crate) injected: Option<&'a BTreeSet<String>>,
    pub(crate) project_root: Option<&'a str>,
}

struct Declaration {
    key: String,
    value_text: String,
    range: Range<usize>,
}

fn declarations(file: &SourceFile) -> Vec<Declaration> {
    if !file.content.contains(ASSET_PATHS_TYPE_NAME) {
        return Vec::new();
    }
    // Malformed sources are reported by the canonical parser later.
    let Ok(layout) = parse_top_level_type_layout(&file.content) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    // Diagnostics point at the initializer in the original source.
    let mut declare = |key: String, value_text: String| {
        let text = value_text.trim();
        let start = file.original_content.find(text).unwrap_or(0);
        out.push(Declaration {
            range: start..start + text.len(),
            key,
            value_text,
        });
    };
    for constant in layout.constants {
        if constant.type_name.trim() == ASSET_PATHS_TYPE_NAME {
            declare(constant.name, constant.value_text);
        }
    }
    for group in layout.const_groups {
        for member in group.members {
            if member.type_name.trim() == ASSET_PATHS_TYPE_NAME {
                declare(format!("{}.{}", group.name, member.name), member.value_text);
            }
        }
    }
    out
}

/// The two string literals of an `asset_folder(folder, pattern)` initializer.
fn parse_initializer(key: &str, value_text: &str) -> Result<(String, String), String> {
    let usage = || {
        format!(
            "AssetPaths constant '{key}' must be initialized with asset_folder(\"assets/<folder>\", \"<pattern>\") using two string literals"
        )
    };
    let expression = parse_value_expression_at(value_text.trim(), 0).map_err(|_| usage())?;
    let SimpleExpr::Call { target, args, .. } = expression else {
        return Err(usage());
    };
    match (target.as_str(), args.as_slice()) {
        (
            ASSET_FOLDER_BUILTIN,
            [SimpleExpr::StringLiteral(folder), SimpleExpr::StringLiteral(pattern)],
        ) => Ok((folder.clone(), pattern.clone())),
        _ => Err(usage()),
    }
}

fn validate_folder(folder: &str) -> Result<(), String> {
    let mut segments = folder.split('/');
    let rooted = segments.next() == Some("assets");
    let rest = segments.collect::<Vec<_>>();
    if !rooted
        || rest.is_empty()
        || folder.contains(['\\', ':'])
        || rest
            .iter()
            .any(|segment| segment.is_empty() || *segment == "." || *segment == "..")
    {
        return Err(format!(
            "asset_folder folder '{folder}' must be a forward-slash path under assets/ without '..', '.', empty segments, backslashes, or ':'"
        ));
    }
    Ok(())
}

fn split_pattern(pattern: &str) -> Result<(&str, &str), String> {
    match pattern.split_once('*') {
        Some((prefix, suffix)) if !suffix.contains('*') && !pattern.contains(['/', '\\']) => {
            Ok((prefix, suffix))
        }
        _ => Err(format!(
            "asset_folder pattern '{pattern}' must be a file name with exactly one '*'"
        )),
    }
}

fn file_names_on_disk(project_root: &str, folder: &str) -> Result<Vec<String>, String> {
    let mut directory = std::path::PathBuf::from(project_root);
    // Match every segment by exact case so a Windows or macOS build cannot
    // accept a folder spelling that fails on Linux, Android, or the web.
    for segment in folder.split('/') {
        // `DirEntry::file_type` does not follow links, so a symbolic link or
        // Windows junction cannot pull files from outside the project.
        let found = std::fs::read_dir(&directory)
            .map_err(|error| format!("cannot list asset folder '{folder}': {error}"))?
            .filter_map(Result::ok)
            .find(|entry| entry.file_name().to_str() == Some(segment))
            .and_then(|entry| entry.file_type().ok());
        match found {
            Some(kind) if kind.is_dir() => {}
            Some(kind) if kind.is_symlink() => {
                return Err(format!(
                    "asset folder '{folder}' goes through a link at '{segment}'; asset folders must be real directories"
                ));
            }
            _ => {
                return Err(format!(
                    "asset folder '{folder}' does not exist under the project root (names are case-sensitive)"
                ));
            }
        }
        directory.push(segment);
    }
    let mut names = Vec::new();
    for entry in std::fs::read_dir(&directory)
        .map_err(|error| format!("cannot list asset folder '{folder}': {error}"))?
    {
        let entry =
            entry.map_err(|error| format!("cannot list asset folder '{folder}': {error}"))?;
        // Links are skipped rather than followed, like subfolders.
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|name| format!("asset folder '{folder}' has a non-UTF-8 file: {name:?}"))?;
        names.push(name);
    }
    Ok(names)
}

/// Dot-files (`.DS_Store`, `.gitkeep`) and Windows folder metadata are never
/// game assets, even when a pattern such as `*` would match them.
fn is_hidden_or_os_metadata(name: &str) -> bool {
    name.starts_with('.')
        || name.eq_ignore_ascii_case("Thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
}

/// Byte-sorted `assets/...` paths of the direct children matching `pattern`.
pub(crate) fn list_asset_folder(
    source: AssetFolderSource<'_>,
    folder: &str,
    pattern: &str,
) -> Result<Vec<String>, String> {
    validate_folder(folder)?;
    let (prefix, suffix) = split_pattern(pattern)?;
    let names = if let Some(injected) = source.injected {
        let directory = format!("{folder}/");
        injected
            .iter()
            .filter_map(|path| path.strip_prefix(&directory))
            .filter(|name| !name.contains('/'))
            .map(str::to_string)
            .collect()
    } else {
        let root = source.project_root.ok_or_else(|| {
            format!("cannot list asset folder '{folder}': compiler project root is not set")
        })?;
        file_names_on_disk(root, folder)?
    };
    let mut paths = names
        .into_iter()
        .filter(|name| {
            !is_hidden_or_os_metadata(name)
                && name.len() >= prefix.len() + suffix.len()
                && name.starts_with(prefix)
                && name.ends_with(suffix)
        })
        .map(|name| format!("{folder}/{name}"))
        .collect::<Vec<_>>();
    paths.sort();
    if paths.is_empty() {
        return Err(format!(
            "asset_folder(\"{folder}\", \"{pattern}\") matches no files"
        ));
    }
    if paths.len() > MAX_ASSET_FOLDER_ENTRIES {
        return Err(format!(
            "asset_folder(\"{folder}\", \"{pattern}\") matches {} files; the limit is {MAX_ASSET_FOLDER_ENTRIES}",
            paths.len()
        ));
    }
    Ok(paths)
}

pub(crate) fn resolve_file_asset_folders(
    file: &SourceFile,
    source: AssetFolderSource<'_>,
) -> Result<AssetFolderListings, AssetFolderError> {
    let error = |range: Range<usize>, symbol: &str, message: String| AssetFolderError {
        path: file.path.clone(),
        range,
        symbol: symbol.to_string(),
        message,
    };
    let mut listings = AssetFolderListings::new();
    for declaration in declarations(file) {
        let paths = parse_initializer(&declaration.key, &declaration.value_text)
            .and_then(|(folder, pattern)| list_asset_folder(source, &folder, &pattern))
            .map_err(|message| error(declaration.range.clone(), &declaration.key, message))?;
        listings.insert(declaration.key, paths.into());
    }
    Ok(listings)
}

/// `AssetPaths` exists only as a constant type. Struct fields, globals, and
/// extern lanes are rejected here; function and local lanes are rejected by
/// semantic validation.
pub(crate) fn validate_no_asset_paths_storage(file: &SourceFile) -> Result<(), AssetFolderError> {
    if !file.content.contains(ASSET_PATHS_TYPE_NAME) {
        return Ok(());
    }
    let Ok(layout) = parse_top_level_type_layout(&file.content) else {
        return Ok(());
    };
    let error = |symbol: String, message: String| {
        let start = file
            .original_content
            .find(ASSET_PATHS_TYPE_NAME)
            .unwrap_or(0);
        AssetFolderError {
            path: file.path.clone(),
            range: start..start + ASSET_PATHS_TYPE_NAME.len(),
            symbol,
            message,
        }
    };
    let redefined = layout
        .structs
        .iter()
        .any(|item| item.name == ASSET_PATHS_TYPE_NAME)
        || layout
            .enums
            .iter()
            .any(|item| item.name == ASSET_PATHS_TYPE_NAME);
    if redefined {
        return Err(error(
            ASSET_PATHS_TYPE_NAME.to_string(),
            "AssetPaths is a compiler-owned type and cannot be redefined".to_string(),
        ));
    }
    let fields = layout
        .structs
        .iter()
        .flat_map(|item| item.fields.iter().map(move |field| (&item.name, field)))
        .chain(
            layout
                .global_blocks
                .iter()
                .flat_map(|item| item.fields.iter().map(move |field| (&item.name, field))),
        )
        .map(|(owner, field)| (format!("{owner}.{}", field.name), field.type_name.clone()))
        .chain(
            layout
                .globals
                .iter()
                .map(|global| (global.name.clone(), global.type_name.clone())),
        );
    let externs = parse_top_level_extern_functions(&file.content).unwrap_or_default();
    let extern_lanes = externs.iter().flat_map(|external| {
        external
            .params
            .iter()
            .map(|parameter| parameter.type_name.clone())
            .chain(std::iter::once(external.return_type_name.clone()))
            .map(move |type_name| (external.name.clone(), type_name))
    });
    for (name, type_name) in fields.chain(extern_lanes) {
        if mentions_asset_paths(&type_name) {
            return Err(error(
                name.clone(),
                format!("'{name}' cannot store AssetPaths; AssetPaths is only a constant type"),
            ));
        }
    }
    Ok(())
}

/// Whether a source type spelling names `AssetPaths` itself or inside a type
/// application or array.
pub(crate) fn mentions_asset_paths(type_name: &str) -> bool {
    type_name
        .split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
        .any(|word| word == ASSET_PATHS_TYPE_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn injected(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().map(|path| path.to_string()).collect()
    }

    #[test]
    fn listing_is_sorted_filtered_and_not_recursive() {
        let paths = injected(&[
            "assets/s/b.png",
            "assets/s/B.png",
            "assets/s/a.png",
            "assets/s/a.PNG",
            "assets/s/note.txt",
            "assets/s/nested/c.png",
            "assets/other/d.png",
        ]);
        let source = AssetFolderSource {
            injected: Some(&paths),
            project_root: None,
        };
        assert_eq!(
            list_asset_folder(source, "assets/s", "*.png").unwrap(),
            ["assets/s/B.png", "assets/s/a.png", "assets/s/b.png"]
        );
        assert_eq!(
            list_asset_folder(source, "assets/s", "a*").unwrap(),
            ["assets/s/a.PNG", "assets/s/a.png"]
        );
        let cluttered = injected(&[
            "assets/c/a.png",
            "assets/c/.DS_Store",
            "assets/c/.gitkeep",
            "assets/c/Thumbs.db",
            "assets/c/desktop.ini",
        ]);
        let source = AssetFolderSource {
            injected: Some(&cluttered),
            project_root: None,
        };
        assert_eq!(
            list_asset_folder(source, "assets/c", "*").unwrap(),
            ["assets/c/a.png"]
        );
    }

    #[test]
    fn listing_rejects_bad_requests() {
        let paths = injected(&["assets/s/a.png"]);
        let source = AssetFolderSource {
            injected: Some(&paths),
            project_root: None,
        };
        for folder in [
            "s",
            "assets",
            "assets/",
            "assets/../s",
            "assets/./s",
            "assets//s",
            "assets\\s",
            "/assets/s",
            "assets/c:",
        ] {
            let error = list_asset_folder(source, folder, "*.png").unwrap_err();
            assert!(error.contains("under assets/"), "{folder}: {error}");
        }
        for pattern in ["a.png", "*.*", "x/*.png", "x\\*.png", ""] {
            let error = list_asset_folder(source, "assets/s", pattern).unwrap_err();
            assert!(error.contains("exactly one '*'"), "{pattern}: {error}");
        }
        let error = list_asset_folder(source, "assets/s", "*.jpg").unwrap_err();
        assert!(error.contains("matches no files"), "{error}");
        let error = list_asset_folder(
            AssetFolderSource {
                injected: None,
                project_root: None,
            },
            "assets/s",
            "*.png",
        )
        .unwrap_err();
        assert!(error.contains("project root is not set"), "{error}");
        let many = (0..=MAX_ASSET_FOLDER_ENTRIES)
            .map(|index| format!("assets/many/{index}.png"))
            .collect::<BTreeSet<_>>();
        let error = list_asset_folder(
            AssetFolderSource {
                injected: Some(&many),
                project_root: None,
            },
            "assets/many",
            "*.png",
        )
        .unwrap_err();
        assert!(error.contains("limit is 1024"), "{error}");
    }

    #[test]
    fn filesystem_listing_requires_exact_folder_case() {
        let root = std::env::temp_dir().join(format!(
            "stasis_asset_folder_listing_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(root.join("assets/Stickers/nested")).unwrap();
        std::fs::write(root.join("assets/Stickers/a.png"), b"a").unwrap();
        let root_text = root.to_string_lossy().into_owned();
        let source = AssetFolderSource {
            injected: None,
            project_root: Some(&root_text),
        };
        assert_eq!(
            list_asset_folder(source, "assets/Stickers", "*").unwrap(),
            ["assets/Stickers/a.png"]
        );
        let error = list_asset_folder(source, "assets/stickers", "*").unwrap_err();
        assert!(error.contains("does not exist"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn filesystem_listing_does_not_follow_links() {
        let root =
            std::env::temp_dir().join(format!("stasis_asset_folder_links_{}", std::process::id()));
        let outside = root.join("outside");
        std::fs::create_dir_all(root.join("project/assets/s")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.png"), b"x").unwrap();
        std::fs::write(root.join("project/assets/s/a.png"), b"a").unwrap();
        std::os::unix::fs::symlink(
            outside.join("secret.png"),
            root.join("project/assets/s/b.png"),
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, root.join("project/assets/linked")).unwrap();
        let root_text = root.join("project").to_string_lossy().into_owned();
        let source = AssetFolderSource {
            injected: None,
            project_root: Some(&root_text),
        };
        assert_eq!(
            list_asset_folder(source, "assets/s", "*.png").unwrap(),
            ["assets/s/a.png"]
        );
        let error = list_asset_folder(source, "assets/linked", "*.png").unwrap_err();
        assert!(error.contains("goes through a link"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }
}

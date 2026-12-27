// Compiled samples reach storage by address only: no AOT object calls a runtime
// helper that finds storage by name hash (docs/state_blocks.md, Status 4).
use object::{Object, ObjectSection, ObjectSymbol};
use stasis_compiler::backend::aot::AotProcess;
use std::path::{Path, PathBuf};

const HASH_HELPER_PREFIXES: &[&str] = &["stasis_jit_collection_i32_", "stasis_jit_global_"];

fn collect(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read source dir")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if path.is_dir() {
            if !matches!(
                name.as_str(),
                "build" | "tests" | "assets" | "tools" | "docs"
            ) {
                collect(&path, root, out);
            }
        } else if name.ends_with(".stasis") && !name.ends_with(".test.stasis") {
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.push((
                relative,
                std::fs::read_to_string(&path).expect("read source"),
            ));
        }
    }
}

fn hash_helper_calls(sample: &str) -> Vec<String> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = repo.join("samples").join(sample);
    let mut files = Vec::new();
    collect(&root.join("src"), &root, &mut files);
    // Brickout's vendor tree is generated and gitignored. Use the same
    // sources as clean CI even if a previous local build populated it.
    if sample == "brickout_defense" {
        let stdlib = repo.join("src/stdlib");
        let mut lib = Vec::new();
        collect(&stdlib, &stdlib, &mut lib);
        files.extend(
            lib.into_iter()
                .map(|(path, source)| (format!("vendor/stasis/stdlib/{path}"), source)),
        );
    } else {
        collect(&root.join("vendor"), &root, &mut files);
    }
    let mut process = AotProcess::new();
    process
        .set_project_root(root.to_string_lossy())
        .expect("project root");
    for (path, source) in files {
        process.upsert_file(path, source);
    }
    process
        .compile()
        .unwrap_or_else(|error| panic!("compile {sample}: {error:?}"));
    let out = std::env::temp_dir().join(format!("stasis_no_hash_{sample}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let objects = process
        .write_object_files_by_id(&out)
        .expect("write object files");
    let mut calls = Vec::new();
    for (_, (function, path)) in objects {
        let bytes = std::fs::read(&path).expect("read object");
        let file = object::File::parse(&*bytes).expect("parse object");
        for section in file.sections() {
            for (_, relocation) in section.relocations() {
                let object::RelocationTarget::Symbol(index) = relocation.target() else {
                    continue;
                };
                let name = file.symbol_by_index(index).unwrap().name().unwrap();
                if HASH_HELPER_PREFIXES
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                {
                    calls.push(format!("{function} -> {name}"));
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&out);
    calls
}

#[test]
fn brickout_defense_has_no_name_hash_lookups() {
    assert_eq!(hash_helper_calls("brickout_defense"), Vec::<String>::new());
}

#[test]
fn swarm_field_has_no_name_hash_lookups() {
    assert_eq!(hash_helper_calls("swarm_field"), Vec::<String>::new());
}

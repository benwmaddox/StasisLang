//! `AssetPaths` constant semantics: diagnostics, folding, and invalidation.

use stasis_compiler::backend::jit::JitProcess;
use stasis_compiler::compiler::Compiler;
use stasis_compiler::frontend::workshop::{
    workshop_call_hierarchy, workshop_inlay_hints, WorkshopSourceFile,
};

const DECLARATION: &str = "const S: AssetPaths = asset_folder(\"assets/s\", \"*.png\");\n";

fn compiler(source: &str, listing: &[&str]) -> Compiler {
    let mut compiler = Compiler::new();
    compiler.set_asset_folder_listing(listing.iter().map(|path| path.to_string()));
    compiler.upsert_file("main.stasis", source);
    compiler
}

fn check_error(source: &str) -> String {
    let mut compiler = compiler(source, &["assets/s/a.png", "assets/s/b.png"]);
    format!("{:?}", compiler.check().expect_err(source))
}

#[track_caller]
fn assert_rejected(source: &str, expected: &str) {
    let error = check_error(source);
    assert!(error.contains(expected), "{source}\n{error}");
}

#[test]
fn count_and_path_are_accepted_for_flat_and_group_constants() {
    let source = format!(
        "{DECLARATION}const G {{ T: AssetPaths = asset_folder(\"assets/s\", \"a*\"); }}\n\
         function pick(i: i32): string {{ return S.path(i + 1); }}\n\
         function main(): i32 {{ let first: string = G.T.path(0); return S.count() * 10 + G.T.count(); }}\n"
    );
    compiler(&source, &["assets/s/a.png", "assets/s/b.png"])
        .check()
        .expect("flat and group AssetPaths constants");
}

#[test]
fn a_local_or_parameter_named_like_the_constant_shadows_it() {
    let source = format!(
        "{DECLARATION}function twice(S: i32): i32 {{ return S * 2; }}
         function main(): i32 {{ let S: i32 = 20; return twice(S) + 1; }}
"
    );
    let root = std::env::temp_dir().join(format!("stasis_asset_shadow_{}", std::process::id()));
    std::fs::create_dir_all(root.join("assets/s")).expect("asset folder");
    std::fs::write(root.join("assets/s/a.png"), "a").expect("asset");
    let mut jit = JitProcess::new();
    jit.set_project_root(root.to_string_lossy().into_owned())
        .expect("project root");
    jit.upsert_file("main.stasis", source);
    jit.compile().expect("shadowed AssetPaths name");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(41));
    std::fs::remove_dir_all(root).expect("remove project");
}

#[test]
fn a_listing_change_after_a_failed_check_still_dirties_the_declaring_file() {
    let file = |main_body: &str| {
        format!(
            "{DECLARATION}function size(): i32 {{ return S.count(); }}
             function main(): i32 {{ {main_body} }}
"
        )
    };
    let good = file("return size();");
    let mut compiler = compiler(&good, &["assets/s/a.png"]);
    compiler.check().expect("initial listing");
    compiler
        .emit_pass_with(&mut |_, _, _| Ok(()))
        .expect("initial emit");
    compiler.set_asset_folder_listing(["assets/s/a.png".to_string(), "assets/s/b.png".to_string()]);
    compiler.upsert_file("main.stasis", file("return missing();"));
    compiler.check().expect_err("broken edit");
    compiler.upsert_file("main.stasis", good);
    let repaired = compiler.check().expect("repaired edit");
    // `size` folds the new count even though its text never changed.
    assert_eq!(repaired.dirty_functions, 2);
}

#[test]
fn count_folds_to_the_number_of_listed_files() {
    let mut jit = JitProcess::new();
    let root = std::env::temp_dir().join(format!("stasis_asset_count_{}", std::process::id()));
    std::fs::create_dir_all(root.join("assets/s")).expect("asset folder");
    for name in ["a.png", "b.png", "c.png", "d.txt"] {
        std::fs::write(root.join("assets/s").join(name), name).expect("asset");
    }
    jit.set_project_root(root.to_string_lossy().into_owned())
        .expect("project root");
    jit.upsert_file(
        "main.stasis",
        format!("{DECLARATION}function main(): i32 {{ return S.count(); }}\n"),
    );
    jit.compile().expect("compile count");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(3));
    std::fs::remove_dir_all(root).expect("remove project");
}

#[test]
fn listing_failures_are_compile_errors() {
    let main = "function main(): i32 { return 0; }\n";
    assert_rejected(
        &format!("const S: AssetPaths = asset_folder(\"assets/s\", \"*.jpg\");\n{main}"),
        "matches no files",
    );
    assert_rejected(
        &format!("const S: AssetPaths = asset_folder(\"../s\", \"*.png\");\n{main}"),
        "under assets/",
    );
    assert_rejected(
        &format!("const S: AssetPaths = asset_folder(\"assets/s\", \"a.png\");\n{main}"),
        "exactly one '*'",
    );
    assert_rejected(
        &format!("const S: AssetPaths = other(\"assets/s\", \"*.png\");\n{main}"),
        "must be initialized with asset_folder",
    );
    let mut unrooted = Compiler::new();
    unrooted.upsert_file("main.stasis", format!("{DECLARATION}{main}"));
    let error = format!("{:?}", unrooted.check().expect_err("no project root"));
    assert!(error.contains("project root is not set"), "{error}");
    assert_eq!(
        unrooted.last_source_diagnostic().map(|d| d.symbol.as_str()),
        Some("S")
    );
}

#[test]
fn asset_paths_is_only_a_constant_type() {
    let main = "function main(): i32 { return 0; }\n";
    for (source, expected) in [
        (
            "function main(): i32 { let x: AssetPaths = S; return 0; }".to_string(),
            "cannot store AssetPaths",
        ),
        (
            format!("struct Box {{ paths: AssetPaths; }}\n{main}"),
            "cannot store AssetPaths",
        ),
        (
            format!("global paths: AssetPaths;\n{main}"),
            "cannot store AssetPaths",
        ),
        (
            format!("global paths: AssetPaths[2];\n{main}"),
            "cannot store AssetPaths",
        ),
        (
            format!("function take(paths: AssetPaths): i32 {{ return 0; }}\n{main}"),
            "cannot accept or return AssetPaths",
        ),
        (
            format!("function @extern(\"x\") take(paths: AssetPaths): void;\n{main}"),
            "cannot store AssetPaths",
        ),
        (
            format!("struct AssetPaths {{ value: i32; }}\n{main}"),
            "cannot be redefined",
        ),
        (
            "function main(): i32 { let x = S; return 0; }".to_string(),
            "can only be used as S.count() or S.path(index)",
        ),
        (
            "function main(): i32 { let x: i32 = S; return x; }".to_string(),
            "can only be used as",
        ),
        (
            "function take(x: i32): i32 { return x; }\nfunction main(): i32 { return take(S); }"
                .to_string(),
            "can only be used as",
        ),
        (
            "function main(): i32 { return S; }".to_string(),
            "can only be used as",
        ),
        (
            "function main(): i32 { S = 1; return 0; }".to_string(),
            "cannot assign to AssetPaths constant",
        ),
        (
            "function main(): i32 { S.path(0); return 0; }".to_string(),
            "must be used as a value",
        ),
        (
            "function main(): i32 { let p: string = S.path(1.5); return 0; }".to_string(),
            "i32",
        ),
        (
            "function main(): i32 { return S.count(1); }".to_string(),
            "expects 0 argument(s)",
        ),
        (
            "function main(): i32 { let p: string = S.path(); return 0; }".to_string(),
            "expects 1 argument(s)",
        ),
        (
            "function main(): i32 { let p: string = asset_folder(\"assets/s\", \"*\"); return 0; }"
                .to_string(),
            "only allowed as the initializer",
        ),
    ] {
        assert_rejected(&format!("{DECLARATION}{source}\n"), expected);
    }
}

#[test]
fn a_listing_change_dirties_the_declaring_file_and_its_importers() {
    let library = format!("{DECLARATION}function size(): i32 {{ return S.count(); }}\n");
    let main = "import \"./library.stasis\";\nfunction main(): i32 { return size(); }\n";
    let mut compiler = Compiler::new();
    compiler.set_asset_folder_listing(["assets/s/a.png".to_string()]);
    compiler.upsert_file("library.stasis", library.clone());
    compiler.upsert_file("main.stasis", main);
    compiler.check().expect("initial listing");
    compiler
        .emit_pass_with(&mut |_, _, _| Ok(()))
        .expect("initial emit");
    let revision = |compiler: &Compiler| {
        compiler
            .files()
            .iter()
            .find(|file| file.path == "library.stasis")
            .expect("library")
            .hash
    };
    let initial = revision(&compiler);

    let unchanged = compiler.check().expect("same listing");
    assert_eq!(unchanged.dirty_functions, 0);
    assert_eq!(revision(&compiler), initial);

    compiler.set_asset_folder_listing(["assets/s/a.png".to_string(), "assets/s/b.png".to_string()]);
    let changed = compiler.check().expect("added file");
    assert_eq!(changed.dirty_functions, 2);
    assert_ne!(revision(&compiler), initial);

    compiler.set_asset_folder_listing(["assets/s/a.png".to_string()]);
    compiler.check().expect("removed file");
    assert_eq!(revision(&compiler), initial);
}

#[test]
fn an_imported_constant_works_qualified_and_in_editor_analyses() {
    let root = std::env::temp_dir().join(format!("stasis_asset_import_{}", std::process::id()));
    std::fs::create_dir_all(root.join("assets/s")).expect("asset folder");
    for name in ["a.png", "b.png"] {
        std::fs::write(root.join("assets/s").join(name), name).expect("asset");
    }
    let main = r#"import "./lib.stasis";
function @asset_path(path) open_art(path: string): i32 { return 1; }
function main(): i32 { return open_art(lib.S.path(1)) + lib.S.count() + open_art(S.path(0)); }
"#;
    let files = [("lib.stasis", DECLARATION), ("main.stasis", main)];
    let mut jit = JitProcess::new();
    jit.set_project_root(root.to_string_lossy().into_owned())
        .expect("project root");
    for (path, source) in files {
        jit.upsert_file(path, source);
    }
    jit.compile().expect("compile imported AssetPaths");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(4));
    let referenced = jit
        .program_snapshot()
        .expect("snapshot")
        .asset_references()
        .iter()
        .filter_map(|reference| reference.logical_path.clone())
        .collect::<Vec<_>>();
    // Two loads of a two-file folder.
    assert_eq!(referenced.len(), 4, "{referenced:?}");

    let editor_files = files
        .iter()
        .map(|(path, source)| WorkshopSourceFile {
            path: path.to_string(),
            source: source.to_string(),
        })
        .collect::<Vec<_>>();
    let root_text = root.to_string_lossy().into_owned();
    workshop_call_hierarchy(Some(&root_text), &editor_files).expect("call hierarchy");
    workshop_inlay_hints(Some(&root_text), &editor_files).expect("inlay hints");
    std::fs::remove_dir_all(root).expect("remove project");
}

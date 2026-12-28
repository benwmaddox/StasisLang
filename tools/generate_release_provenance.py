#!/usr/bin/env python3
"""Generate the content-addressed provenance manifest shipped by Stasis releases."""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import re
import subprocess
import tomllib


PINNED_SDL_DEPENDENCIES = {
    "sdl3": "3.4.10-static",
    "sdl3_image": "3.4.4-static",
}
COMMAND_BUFFER_NAME = "gfx_cmd"


RUNTIME_FILES = (
    "CMakeLists.txt",
    "MINIMP3-LICENSE.txt",
    "minimp3.h",
    "minimp3_ex.h",
    "cJSON.c",
    "cJSON.h",
    "stasis_svg.cpp",
    "stasis_svg.h",
    "stasis_display_scale.h",
    "stasis_desktop_adapter.h",
    "stasis_desktop_adapter_links.cmake",
    "stasis_asset_path.h",
    "stasis_render_contract.h",
    "stasis_renderer_lifecycle.h",
    "stasis_performance_metrics.h",
    "stasis_package_provenance_reader.h",
    "stasis_audio_assets.c",
    "stasis_audio_assets.h",
    "stasis_recording_audio.h",
    "stasis_graphics.c",
    "stasis_scene3d.h",
    "stasis_scene3d.c",
    "stasis_scene3d_software.c",
    "stasis_scene3d_d3d11.cpp",
    "stasis_scene3d_gles.c",
    "stasis_scene3d_metal.m",
    "stasis_mixed_quad_planner.h",
    "stasis_sprite_atlas_policy.h",
    "stasis_image_writer.c",
    "stasis_image_writer.h",
    "stasis_runner.manifest",
    "stasis_runner_macos.plist.in",
    "stasis_mobile_aot_runtime.c",
    "stasis_mobile_aot_runtime.h",
    "stasis_mobile_runtime.c",
    "stasis_mobile_runtime.h",
    "stasis_replay_consumer.c",
    "stasis_replay_consumer.h",
    "stasis_network_join_card.h",
    "stasis_platform_storage.c",
    "stasis_platform_storage.h",
    "stasis_platform_services.c",
    "stasis_platform_services.h",
    "stb_truetype.h",
    "stb_image.h",
    "stasis_image_formats.h",
    "stasis_image_jpg.c",
    "stasis_image_webp.c",
    "stasis_image_decoders.cmake",
    "LIBWEBP-LICENSE.txt",
)
RUNTIME_DIRS = ("third_party/thorvg",)
DESKTOP_NETWORK_ARTIFACT_SETS = (
    frozenset(
        {
            "desktop/network/windows-x86_64/stasis_network.dll",
            "desktop/network/windows-x86_64/stasis_network.dll.lib",
        }
    ),
    frozenset({
        "desktop/network/linux-x86_64/libstasis_network.so",
    }),
    frozenset({"desktop/network/linux-arm64/libstasis_network.so"}),
    frozenset({"desktop/network/macos-arm64/libstasis_network.dylib"}),
    frozenset({"desktop/network/macos-x86_64/libstasis_network.dylib"}),
)
DESKTOP_NETWORK_HEADER = "desktop/network/include/stasis_network.h"
MOBILE_NETWORK_REQUIRED = frozenset(
    {
        "mobile/network/include/stasis_network.h",
        "mobile/network/android-arm64/libstasis_network_v1.so",
        "mobile/network/android-x86_64/libstasis_network_v1.so",
    }
)
MOBILE_NETWORK_OPTIONAL = frozenset(
    {
        "mobile/network/ios-arm64/libstasis_network.a",
        "mobile/network/ios-simulator-arm64/libstasis_network.a",
    }
)


def sha256(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def desktop_network_artifact_hashes(root: pathlib.Path) -> dict[str, str]:
    directory = root / "desktop/network"
    if not directory.exists():
        return {}
    present = {
        path.relative_to(root).as_posix()
        for path in directory.rglob("*")
        if path.is_file()
    }
    artifact_sets = [
        artifacts
        for artifacts in DESKTOP_NETWORK_ARTIFACT_SETS
        if present == artifacts | {DESKTOP_NETWORK_HEADER}
    ]
    if len(artifact_sets) != 1:
        raise ValueError(
            "desktop network release artifacts are incomplete or unsupported: "
            "expected exactly one target-native shared-library set and the ABI header"
        )
    return {name: sha256(root / name) for name in sorted(present)}


def mobile_network_artifact_hashes(root: pathlib.Path) -> dict[str, str]:
    directory = root / "mobile/network"
    if not directory.exists():
        return {}
    present = {
        path.relative_to(root).as_posix()
        for path in directory.rglob("*")
        if path.is_file()
    }
    if not MOBILE_NETWORK_REQUIRED.issubset(present) or not present.issubset(
        MOBILE_NETWORK_REQUIRED | MOBILE_NETWORK_OPTIONAL
    ):
        raise ValueError(
            "mobile network release artifacts are incomplete or unsupported: "
            "expected the ABI header, both Android shared libraries, and only supported iOS archives"
        )
    return {name: sha256(root / name) for name in sorted(present)}


def render_contract_version(root: pathlib.Path) -> int:
    header = (root / "runtime" / "stasis_render_contract.h").read_text(encoding="utf-8")
    definitions = dict(
        re.findall(
            r"^#define\s+(STASIS_RENDER_[A-Z0-9_]+)\s+([^/\r\n]+)",
            header,
            re.MULTILINE,
        )
    )
    current = "STASIS_RENDER_VERSION"
    resolving: set[str] = set()

    def resolve(name: str) -> int:
        if name in resolving:
            raise ValueError(f"cyclic render contract alias: {name}")
        expression = definitions.get(name)
        if expression is None:
            raise ValueError(f"render contract is missing {name}")
        expression = expression.strip()
        if re.fullmatch(r"[0-9]+", expression):
            return int(expression)
        if not re.fullmatch(r"STASIS_RENDER_[A-Z0-9_]+", expression):
            raise ValueError(f"render contract {name} is not a numeric alias: {expression}")
        resolving.add(name)
        try:
            return resolve(expression)
        finally:
            resolving.remove(name)

    return resolve(current)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--archive-root", required=True, type=pathlib.Path)
    parser.add_argument("--release-tag", required=True)
    parser.add_argument("--source-commit", required=True)
    parser.add_argument("--compiler", required=True, type=pathlib.PurePosixPath)
    parser.add_argument("--development-build", action="store_true")
    parser.add_argument("--dependency", action="append", default=[])
    args = parser.parse_args()

    root = args.archive_root.resolve()
    command_buffer_version = render_contract_version(root)
    if args.compiler.is_absolute() or ".." in args.compiler.parts:
        parser.error("compiler must be a confined archive-relative path")
    compiler_relative = pathlib.Path(*args.compiler.parts)
    compiler = root / compiler_relative
    if not compiler.is_file():
        parser.error(f"compiler does not exist: {compiler}")
    if not args.release_tag or not args.source_commit:
        parser.error("release tag and source commit must be non-empty")
    if not args.development_build and not (
        args.release_tag.startswith("v") or args.release_tag.startswith("nightly-")
    ):
        parser.error("official release tags must start with v or nightly-")
    head = subprocess.run(
        ["git", "rev-parse", "HEAD"], check=True, capture_output=True, text=True
    ).stdout.strip()
    if args.source_commit != head:
        parser.error(f"source commit does not match checkout HEAD: {args.source_commit} != {head}")

    dirty = subprocess.run(
        ["git", "status", "--porcelain", "--untracked-files=no"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()
    if dirty and not args.development_build:
        parser.error("official release provenance requires a clean tracked worktree")

    runtime_sources = {}
    for name in RUNTIME_FILES:
        path = root / "runtime" / name
        if not path.is_file():
            parser.error(f"release runtime source is missing: {path}")
        runtime_sources[f"runtime/{name}"] = sha256(path)
    for name in RUNTIME_DIRS:
        directory = root / "runtime" / name
        if not directory.is_dir():
            parser.error(f"release runtime source directory is missing: {directory}")
        for path in sorted(directory.rglob("*")):
            if path.is_file():
                runtime_sources[path.relative_to(root).as_posix()] = sha256(path)
    mobile_shell_sources = {
        path.relative_to(root).as_posix(): sha256(path)
        for path in sorted((root / "mobile" / "shells").rglob("*"))
        if path.is_file()
    }
    if not mobile_shell_sources:
        parser.error("release mobile shell templates are missing")
    android_runtime_root = root / "mobile" / "android-runtime" / "arm64-v8a"
    android_runtime_manifest_path = android_runtime_root / "manifest.json"
    if not android_runtime_manifest_path.is_file():
        parser.error(
            f"release prebuilt Android runtime manifest is missing: {android_runtime_manifest_path}"
        )
    try:
        android_runtime_manifest = json.loads(
            android_runtime_manifest_path.read_text(encoding="utf-8")
        )
    except (OSError, ValueError) as error:
        parser.error(f"release prebuilt Android runtime manifest is invalid: {error}")
    if (
        android_runtime_manifest.get("schema") != "stasis.android_runtime.v1"
        or android_runtime_manifest.get("release_id") != args.release_tag
        or android_runtime_manifest.get("source_commit") != args.source_commit
        or android_runtime_manifest.get("abi") != "arm64-v8a"
        or android_runtime_manifest.get("ndk_version") != "27.0.12077973"
    ):
        parser.error(
            "release prebuilt Android runtime identity differs from release provenance"
        )
    android_runtime_artifacts = {
        path.relative_to(root).as_posix(): sha256(path)
        for path in sorted(android_runtime_root.rglob("*"))
        if path.is_file()
    }
    if len(android_runtime_artifacts) < 8:
        parser.error("release prebuilt Android runtime artifact set is incomplete")
    try:
        desktop_network_artifacts = desktop_network_artifact_hashes(root)
        mobile_network_artifacts = mobile_network_artifact_hashes(root)
    except ValueError as error:
        parser.error(str(error))

    rustc = subprocess.run(
        ["rustc", "--version"], check=True, capture_output=True, text=True
    ).stdout.strip()
    cargo_lock = pathlib.Path("Cargo.lock")
    cargo_packages = sorted(
        f"{package['name']} {package['version']} {package.get('source', 'workspace')}"
        for package in tomllib.loads(cargo_lock.read_text(encoding="utf-8"))["package"]
    )
    dependencies = {
        "rustc": rustc,
        "cargo_lock_sha256": sha256(cargo_lock),
        "cargo_packages": cargo_packages,
    }
    for item in args.dependency:
        name, separator, version = item.partition("=")
        if not separator or not name or not version:
            parser.error(f"dependency must use NAME=VERSION: {item}")
        dependencies[name] = version
    resolved_sdl = {name: dependencies.get(name) for name in PINNED_SDL_DEPENDENCIES}
    if resolved_sdl != PINNED_SDL_DEPENDENCIES:
        parser.error(
            "release provenance requires sdl3=3.4.10-static and "
            "sdl3_image=3.4.4-static"
        )
    manifest = {
        "schema": "stasis.release_provenance.v1",
        "release_tag": args.release_tag,
        "source_commit": args.source_commit,
        "dirty_state": bool(args.development_build),
        "development_build": bool(args.development_build),
        "compiler": {
            "path": args.compiler.as_posix(),
            "sha256": sha256(compiler),
        },
        "runtime_sources": runtime_sources,
        "mobile_shell_sources": mobile_shell_sources,
        "android_runtime_artifacts": android_runtime_artifacts,
        "desktop_network_artifacts": desktop_network_artifacts,
        "mobile_network_artifacts": mobile_network_artifacts,
        "command_buffer": {
            "name": COMMAND_BUFFER_NAME,
            "version": command_buffer_version,
        },
        "backends": ["sdl3"],
        "features": ["aot", "jit", "mobile-aot", "shared-renderer"],
        "dependencies": dependencies,
    }
    output = root / "stasis_release_provenance.json"
    output.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(output)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

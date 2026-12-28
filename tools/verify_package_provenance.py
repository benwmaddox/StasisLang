#!/usr/bin/env python3
"""Verify that a generated package contains the release's exact runtime sources."""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import re


COMMAND_BUFFER_NAME = "gfx_cmd"
CURRENT_COMMAND_BUFFER_VERSION = 8
LEGACY_VENDOR_HASH_VERSION = 1
CANONICAL_LF_VENDOR_HASH_VERSION = 2
CANONICAL_PROJECT_TARGETS = {
    "web", "windows-x86_64", "windows-arm64", "linux-x86_64", "linux-arm64",
    "macos-x86_64", "macos-arm64", "android-arm64", "android-x86_64", "ios-arm64",
    "ios-simulator-arm64",
}
DESKTOP_NATIVE_ADAPTER_SYSTEM_LINKS = {
    "windows": {
        "advapi32", "ole32", "runtime_object", "shell32", "user32", "windows_app",
    },
    "linux": {"dl", "m", "pthread"},
    "macos": {"app_kit", "foundation", "store_kit"},
}
ASSET_PACKAGE_IDENTITY_NAME = "stasis_asset_package.json"
ASSET_MANIFEST_RELATIVE_PATH = pathlib.PurePosixPath("assets/manifest.json")
ASSET_PACKAGE_IDENTITY_SCHEMA = "stasis.asset_package"
ASSET_PACKAGE_IDENTITY_VERSION = 1
SHA256_PATTERN = re.compile(r"^[0-9a-f]{64}$")


def required_image_decoders(root: Path) -> list[str]:
    """Optional decoders for the packaged files, recognized by content."""
    needed = set()
    for path in root.rglob("*"):
        if not path.is_file():
            continue
        with path.open("rb") as stream:
            header = stream.read(12)
        if header.startswith(b"\xff\xd8\xff"):
            needed.add("jpg")
        elif header[:4] == b"RIFF" and header[8:12] == b"WEBP":
            needed.add("webp")
    return sorted(needed)


def sha256(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def mobile_package_id(name: str) -> str:
    component = "game"
    for byte in name.encode("utf-8"):
        if chr(byte).isascii() and chr(byte).isalnum():
            component += chr(byte).lower()
        else:
            component += f"x{byte:02x}"
    return f"com.stasislang.{component}"


def verify_asset_package_identities(
    parser: argparse.ArgumentParser, package_root: pathlib.Path
) -> None:
    packaged_manifests = sorted(package_root.rglob("assets/manifest.json"))
    for manifest_path in packaged_manifests:
        identity_path = manifest_path.parent.parent / ASSET_PACKAGE_IDENTITY_NAME
        if not identity_path.is_file():
            parser.error(
                f"asset package identity is missing for packaged manifest: {manifest_path}"
            )

    for identity_path in sorted(package_root.rglob(ASSET_PACKAGE_IDENTITY_NAME)):
        identity = json.loads(identity_path.read_text(encoding="utf-8"))
        if set(identity) != {"schema", "version", "manifest_path", "manifest_sha256"}:
            parser.error(f"malformed asset package identity: {identity_path}")
        if identity["schema"] != ASSET_PACKAGE_IDENTITY_SCHEMA:
            parser.error(f"unsupported asset package identity schema: {identity_path}")
        if identity["version"] != ASSET_PACKAGE_IDENTITY_VERSION:
            parser.error(f"unsupported asset package identity version: {identity_path}")
        relative = pathlib.PurePosixPath(identity["manifest_path"])
        if relative.is_absolute() or ".." in relative.parts:
            parser.error(f"unsafe asset manifest identity path: {identity_path}")
        if relative != ASSET_MANIFEST_RELATIVE_PATH:
            parser.error(f"unsupported asset manifest identity path: {identity_path}")
        manifest_path = identity_path.parent / pathlib.Path(*relative.parts)
        if not manifest_path.is_file():
            parser.error(f"asset package identity manifest is missing: {manifest_path}")
        actual = sha256(manifest_path)
        if actual != identity["manifest_sha256"]:
            parser.error(
                f"asset package manifest hash mismatch: expected "
                f"{identity['manifest_sha256']}, found {actual}"
            )


def verify_network_guest_bundles(
    parser: argparse.ArgumentParser, package_root: pathlib.Path
) -> None:
    for bundle in sorted(package_root.rglob("network_guest.bundle")):
        if not bundle.with_suffix(".bundle.json").is_file():
            parser.error(f"network guest bundle identity is missing: {bundle}")
    for receipt in sorted(package_root.rglob("network_guest.bundle.json")):
        identity = json.loads(receipt.read_text(encoding="utf-8"))
        if not isinstance(identity, dict) or set(identity) != {"format", "path", "length", "sha256"}:
            parser.error(f"malformed network guest bundle identity: {receipt}")
        if identity["format"] != "stasis.static_bundle.v1":
            parser.error(f"unsupported network guest bundle format: {receipt}")
        if identity["path"] != "network_guest.bundle":
            parser.error(f"unsafe network guest bundle path: {receipt}")
        bundle = receipt.parent / "network_guest.bundle"
        if not bundle.is_file():
            parser.error(f"network guest bundle is missing: {bundle}")
        if type(identity["length"]) is not int or bundle.stat().st_size != identity["length"]:
            parser.error(f"network guest bundle length mismatch: {bundle}")
        if sha256(bundle) != identity["sha256"]:
            parser.error(f"network guest bundle hash mismatch: {bundle}")


def validate_command_buffer(parser: argparse.ArgumentParser, manifest: dict) -> None:
    command_buffer = manifest.get("command_buffer")
    if not isinstance(command_buffer, dict):
        parser.error("provenance is missing command_buffer contract")
    if command_buffer.get("name") != COMMAND_BUFFER_NAME:
        parser.error(
            "provenance command_buffer family must be gfx_cmd: "
            f"{command_buffer.get('name')!r}"
        )
    version = command_buffer.get("version")
    if type(version) is int and version == CURRENT_COMMAND_BUFFER_VERSION:
        return
    parser.error(
        "unsupported gfx_cmd command_buffer schema: "
        f"expected current {CURRENT_COMMAND_BUFFER_VERSION}"
        + f", found {version!r}"
    )


def validate_receipt_path(
    parser: argparse.ArgumentParser, value: object, label: str
) -> str:
    if not isinstance(value, str) or not value or "\\" in value:
        parser.error(f"desktop package provenance has invalid {label} path")
    relative = pathlib.PurePosixPath(value)
    if relative.is_absolute() or ".." in relative.parts or relative.as_posix() != value:
        parser.error(f"desktop package provenance has unsafe {label} path: {value!r}")
    return value


def validate_receipt_sha256(
    parser: argparse.ArgumentParser, value: object, label: str
) -> str:
    if not isinstance(value, str) or SHA256_PATTERN.fullmatch(value) is None:
        parser.error(f"desktop package provenance has invalid {label} sha256")
    return value


def validate_project_configuration(
    parser: argparse.ArgumentParser, value: object
) -> dict:
    legacy = {"target", "settings_sha256", "settings"}
    extended = legacy | {"library_set_sha256", "libraries", "included_libraries"}
    if not isinstance(value, dict) or set(value) not in (legacy, extended):
        parser.error("project configuration provenance is malformed")
    if not isinstance(value["target"], str) or value["target"] not in CANONICAL_PROJECT_TARGETS:
        parser.error(f"project configuration target is invalid: {value['target']!r}")
    validate_receipt_sha256(parser, value["settings_sha256"], "project settings")
    settings = value["settings"]
    sensitive_parts = (
        "secret", "password", "credential", "api_key", "private_key", "signing_key", "token"
    )
    if (
        not isinstance(settings, dict)
        or len(settings) > 128
        or any(
            not isinstance(key, str)
            or re.fullmatch(r"[a-z][a-z0-9_]{0,63}", key) is None
            or any(part in key for part in sensitive_parts)
            or kind not in ("string", "bool", "number")
            for key, kind in settings.items()
        )
    ):
        parser.error("project configuration setting summary is malformed")
    if set(value) == extended:
        validate_receipt_sha256(
            parser, value["library_set_sha256"], "included library set"
        )
        libraries = validate_library_feature_map(parser, value["libraries"])
        included = validate_included_libraries(
            parser,
            value["included_libraries"],
            value["target"],
            value["library_set_sha256"],
        )
        resolved = {
            library["id"]: library["features"]
            for library in included["libraries"]
        }
        if libraries != resolved:
            parser.error(
                "project configuration library summary differs from included-library closure"
            )
    return value


def validate_library_feature_map(
    parser: argparse.ArgumentParser, value: object
) -> dict[str, list[str]]:
    allowed = {"stasis.network": {"client", "host"}}
    if not isinstance(value, dict) or not set(value).issubset(allowed):
        parser.error("project configuration library summary is malformed")
    for library_id, features in value.items():
        if (
            not isinstance(features, list)
            or not features
            or any(not isinstance(feature, str) for feature in features)
            or features != sorted(set(features))
            or not set(features).issubset(allowed[library_id])
        ):
            parser.error(
                f"project configuration features for {library_id} are malformed"
            )
    return value


def validate_authenticated_input(
    parser: argparse.ArgumentParser, value: object, label: str
) -> None:
    if not isinstance(value, dict) or set(value) != {"path", "sha256"}:
        parser.error(f"included-library {label} input is malformed")
    validate_receipt_path(parser, value["path"], f"included-library {label}")
    validate_receipt_sha256(parser, value["sha256"], f"included-library {label}")


def validate_included_libraries(
    parser: argparse.ArgumentParser,
    value: object,
    target: str,
    library_set_sha256: str,
) -> dict:
    expected = {
        "schema", "catalog_version", "catalog_sha256", "target",
        "library_set_sha256", "libraries", "exclusions",
    }
    if not isinstance(value, dict) or set(value) != expected:
        parser.error("included-library closure provenance is malformed")
    if value["schema"] != "stasis.library_catalog.v1" or value["catalog_version"] != "1":
        parser.error("included-library closure schema is unsupported")
    validate_receipt_sha256(parser, value["catalog_sha256"], "library catalog")
    validate_receipt_sha256(parser, value["library_set_sha256"], "library closure")
    if value["target"] != target or value["library_set_sha256"] != library_set_sha256:
        parser.error("included-library closure identity differs from project configuration")
    libraries = value["libraries"]
    if not isinstance(libraries, list):
        parser.error("included-library closure libraries are malformed")
    ids: list[str] = []
    for library in libraries:
        expected_library = {
            "id", "version", "selection", "features", "capabilities",
            "source_modules", "artifact", "dependencies", "abi", "minimum_os",
            "toolchain", "license", "load_policy", "reasons",
        }
        if not isinstance(library, dict) or set(library) != expected_library:
            parser.error("included-library closure entry is malformed")
        library_id = library["id"]
        if library_id != "stasis.network" or library_id in ids:
            parser.error("included-library closure has an unknown or duplicate library")
        ids.append(library_id)
        features = validate_library_feature_map(
            parser, {library_id: library["features"]}
        )[library_id]
        expected_capabilities = [
            "network_client" if feature == "client" else "network"
            for feature in features
        ]
        if library["capabilities"] != expected_capabilities:
            parser.error("included-library capabilities do not match selected features")
        if library["selection"] not in {"explicit", "legacy-implicit"}:
            parser.error("included-library selection source is invalid")
        for field in ("version", "abi", "minimum_os", "toolchain", "load_policy"):
            if not isinstance(library[field], str) or not library[field]:
                parser.error(f"included-library {field} is invalid")
        source_modules = library["source_modules"]
        if not isinstance(source_modules, list) or not source_modules:
            parser.error("included-library source closure is malformed")
        source_paths: list[str] = []
        for source in source_modules:
            validate_authenticated_input(parser, source, "source")
            source_paths.append(source["path"])
        if source_paths != sorted(set(source_paths)):
            parser.error("included-library source closure is not canonical")
        validate_authenticated_input(parser, library["license"], "license")
        artifact = library["artifact"]
        if not isinstance(artifact, dict) or set(artifact) != {
            "path", "kind", "authentication", "catalog_release",
            "source_set_sha256", "toolchain_sha256",
        }:
            parser.error("included-library artifact is malformed")
        validate_receipt_path(parser, artifact["path"], "included-library artifact")
        if any(
            not isinstance(artifact[field], str) or not artifact[field]
            for field in ("kind", "authentication", "catalog_release")
        ):
            parser.error("included-library artifact identity is invalid")
        validate_receipt_sha256(
            parser, artifact["source_set_sha256"], "included-library source set"
        )
        validate_receipt_sha256(
            parser, artifact["toolchain_sha256"], "included-library toolchain"
        )
        dependencies = library["dependencies"]
        reasons = library["reasons"]
        if (
            not isinstance(dependencies, list)
            or dependencies != sorted(set(dependencies))
            or any(not isinstance(item, str) or not item for item in dependencies)
            or not isinstance(reasons, list)
            or not reasons
            or any(not isinstance(reason, str) or not reason for reason in reasons)
        ):
            parser.error("included-library dependency or reason closure is malformed")
    if ids != sorted(ids):
        parser.error("included-library closure order is not canonical")
    expected_library_set_sha256 = hashlib.sha256(
        json.dumps(
            {"target": target, "libraries": libraries},
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
    ).hexdigest()
    if value["library_set_sha256"] != expected_library_set_sha256:
        parser.error("included-library closure digest does not match its resolved libraries")
    exclusions = value["exclusions"]
    if not isinstance(exclusions, list):
        parser.error("included-library exclusions are malformed")
    excluded_ids: list[str] = []
    for exclusion in exclusions:
        if (
            not isinstance(exclusion, dict)
            or set(exclusion) != {"id", "reason"}
            or exclusion["id"] != "stasis.network"
            or not isinstance(exclusion["reason"], str)
            or not exclusion["reason"]
            or exclusion["id"] in excluded_ids
        ):
            parser.error("included-library exclusion is malformed")
        excluded_ids.append(exclusion["id"])
    if set(ids) & set(excluded_ids) or set(ids) | set(excluded_ids) != {"stasis.network"}:
        parser.error("included-library closure is incomplete or contradictory")
    return value


def validate_captured_input(
    parser: argparse.ArgumentParser, value: object, label: str
) -> None:
    if value is None:
        return
    if not isinstance(value, dict) or set(value) != {"path", "sha256"}:
        parser.error(f"desktop package provenance has malformed {label} input")
    validate_receipt_path(parser, value["path"], label)
    validate_receipt_sha256(parser, value["sha256"], label)


def validate_desktop_project_receipt(
    parser: argparse.ArgumentParser,
    value: object,
    label: str,
    package_root: pathlib.Path,
) -> None:
    expected = {
        "manifest", "entry", "reachable_sources", "vendor", "captured_inputs"
    }
    if not isinstance(value, dict) or set(value) != expected:
        parser.error(f"desktop package provenance has malformed {label} receipt")

    manifest = value["manifest"]
    if not isinstance(manifest, dict) or set(manifest) != {"path", "sha256"} \
            or manifest.get("path") != "stasis.json":
        parser.error(f"desktop package provenance has malformed {label} manifest")
    manifest_sha256 = validate_receipt_sha256(
        parser, manifest["sha256"], f"{label} manifest"
    )
    manifest_path = package_root / manifest["path"]
    if not manifest_path.is_file():
        parser.error(
            f"desktop package provenance {label} manifest is missing: {manifest_path}"
        )
    actual_manifest_sha256 = sha256(manifest_path)
    if actual_manifest_sha256 != manifest_sha256:
        parser.error(
            f"desktop package provenance {label} manifest hash mismatch: "
            f"expected {manifest_sha256}, found {actual_manifest_sha256}"
        )

    entry = value["entry"]
    if not isinstance(entry, dict) or set(entry) != {"path", "sha256"}:
        parser.error(f"desktop package provenance has malformed {label} entry")
    entry_path = validate_receipt_path(parser, entry["path"], f"{label} entry")
    entry_sha256 = validate_receipt_sha256(
        parser, entry["sha256"], f"{label} entry"
    )

    sources = value["reachable_sources"]
    if not isinstance(sources, dict) or not sources:
        parser.error(f"desktop package provenance has no {label} reachable sources")
    for path, digest in sources.items():
        validate_receipt_path(parser, path, f"{label} source")
        validate_receipt_sha256(parser, digest, f"{label} source")
    if sources.get(entry_path) != entry_sha256:
        parser.error(
            f"desktop package provenance {label} entry does not match reachable sources"
        )

    vendor = value["vendor"]
    if vendor is not None:
        legacy_vendor_keys = {"release_id", "recorded_sha256", "actual_sha256"}
        versioned_vendor_keys = legacy_vendor_keys | {
            "recorded_hash_version",
            "actual_hash_version",
        }
        if not isinstance(vendor, dict) \
                or set(vendor) not in (legacy_vendor_keys, versioned_vendor_keys) \
                or not isinstance(vendor.get("release_id"), str) \
                or not vendor["release_id"]:
            parser.error(f"desktop package provenance has malformed {label} vendor")
        validate_receipt_sha256(
            parser, vendor["recorded_sha256"], f"{label} recorded vendor"
        )
        validate_receipt_sha256(
            parser, vendor["actual_sha256"], f"{label} actual vendor"
        )
        if set(vendor) == versioned_vendor_keys:
            recorded_hash_version = vendor["recorded_hash_version"]
            if type(recorded_hash_version) is not int \
                    or recorded_hash_version not in (
                        LEGACY_VENDOR_HASH_VERSION,
                        CANONICAL_LF_VENDOR_HASH_VERSION,
                    ):
                parser.error(
                    f"desktop package provenance has invalid {label} recorded vendor hash version"
                )
            actual_hash_version = vendor["actual_hash_version"]
            if type(actual_hash_version) is not int \
                    or actual_hash_version != CANONICAL_LF_VENDOR_HASH_VERSION:
                parser.error(
                    f"desktop package provenance has unsupported {label} actual vendor hash version"
                )

    captured = value["captured_inputs"]
    captured_keys = {"assets", "data", "entry_support"}
    if not isinstance(captured, dict) or set(captured) != captured_keys:
        parser.error(f"desktop package provenance has malformed {label} captured inputs")
    for name in sorted(captured_keys):
        validate_captured_input(parser, captured[name], f"{label} {name}")


def validate_desktop_package_receipt(
    parser: argparse.ArgumentParser,
    value: object,
    package_root: pathlib.Path,
    project_target: str | None = None,
) -> None:
    legacy_keys = {"project", "network_guest"}
    current_keys = legacy_keys | {"native_adapter"}
    if not isinstance(value, dict) or set(value) not in (legacy_keys, current_keys):
        parser.error("desktop package provenance receipt is malformed")
    validate_desktop_project_receipt(
        parser, value["project"], "project", package_root
    )
    if value["network_guest"] is not None:
        validate_desktop_project_receipt(
            parser, value["network_guest"], "network guest", package_root
        )

    manifest_path = package_root / "stasis.json"
    try:
        project_manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError):
        parser.error("desktop package project manifest is malformed")
    if not isinstance(project_manifest, dict):
        parser.error("desktop package project manifest is malformed")
    expected_adapter = validate_manifest_desktop_native_adapter(
        parser, project_manifest.get("desktop"), project_target
    )

    if set(value) == legacy_keys:
        if expected_adapter is not None:
            parser.error(
                "desktop package provenance is missing configured native adapter"
            )
        return

    receipt_adapter = value["native_adapter"]
    if receipt_adapter is None:
        if expected_adapter is not None:
            parser.error(
                "desktop package provenance is missing configured native adapter"
            )
        return
    normalized_receipt_adapter = validate_desktop_native_adapter_receipt(
        parser, receipt_adapter
    )
    if normalized_receipt_adapter != expected_adapter:
        parser.error(
            "desktop package native adapter does not match project manifest"
        )


def _native_adapter_path_type(project_target: str | None):
    if project_target in {"windows-x86_64", "windows-arm64"}:
        return pathlib.PureWindowsPath
    if project_target in {
        "linux-x86_64", "linux-arm64", "macos-x86_64", "macos-arm64"
    }:
        return pathlib.PurePosixPath
    return None


def _normalize_desktop_native_adapter_source(
    parser: argparse.ArgumentParser, value: object, project_target: str | None
) -> str:
    if not isinstance(value, str) or not value:
        parser.error("desktop native adapter source is malformed")
    path_type = _native_adapter_path_type(project_target)
    if path_type is None:
        parser.error("desktop native adapter requires a validated desktop target")
    source_path = path_type(value)
    if (
        source_path.is_absolute()
        or source_path.drive
        or ".." in source_path.parts
        or source_path.suffix != ".c"
    ):
        parser.error("desktop native adapter source is unsafe or not a .c file")
    # Match the Rust producer: normalize host path components, then serialize
    # with forward slashes. This metadata is not a path to dereference here.
    return source_path.as_posix().replace("\\", "/")


def _normalize_desktop_native_adapter_system_links(
    parser: argparse.ArgumentParser, value: object
) -> dict[str, list[str]]:
    if not isinstance(value, dict) or not set(value).issubset(
        DESKTOP_NATIVE_ADAPTER_SYSTEM_LINKS
    ):
        parser.error("desktop native adapter system links are malformed")
    normalized: dict[str, list[str]] = {}
    total = 0
    for platform, allowed_names in DESKTOP_NATIVE_ADAPTER_SYSTEM_LINKS.items():
        names = value.get(platform, [])
        if not isinstance(names, list) or any(
            not isinstance(name, str) or name not in allowed_names for name in names
        ):
            parser.error("desktop native adapter system links are malformed")
        if len(set(names)) != len(names):
            parser.error("desktop native adapter system links contain duplicates")
        total += len(names)
        if names:
            normalized[platform] = names
    if total > 8:
        parser.error("desktop native adapter system links exceed capacity")
    return normalized


def validate_manifest_desktop_native_adapter(
    parser: argparse.ArgumentParser,
    desktop: object,
    project_target: str | None,
) -> dict | None:
    if desktop is None:
        return None
    if not isinstance(desktop, dict) or set(desktop) != {"native_adapter"}:
        parser.error("project manifest desktop configuration is malformed")
    adapter = desktop["native_adapter"]
    if not isinstance(adapter, dict) or not {"abi_version", "source"}.issubset(
        adapter
    ) or not set(adapter).issubset({"abi_version", "source", "system_links"}):
        parser.error("project manifest desktop native adapter is malformed")
    abi_version = adapter["abi_version"]
    if type(abi_version) is not int or abi_version != 1:
        parser.error("project manifest desktop native adapter ABI is invalid")
    source = _normalize_desktop_native_adapter_source(
        parser, adapter["source"], project_target
    )
    system_links = _normalize_desktop_native_adapter_system_links(
        parser, adapter.get("system_links", {})
    )
    normalized = {"abi_version": abi_version, "source": source}
    if system_links:
        normalized["system_links"] = system_links
    return normalized


def validate_desktop_native_adapter_receipt(
    parser: argparse.ArgumentParser, value: object
) -> dict:
    required = {"abi_version", "source", "sha256", "system_links"}
    if not isinstance(value, dict) or set(value) != required:
        parser.error("desktop package native adapter receipt is malformed")
    abi_version = value["abi_version"]
    if type(abi_version) is not int or abi_version != 1:
        parser.error("desktop package native adapter ABI is invalid")
    source = value["source"]
    if not isinstance(source, str) or not source:
        parser.error("desktop package native adapter source is malformed")
    validate_receipt_sha256(parser, value["sha256"], "desktop native adapter")
    receipt_links = value["system_links"]
    system_links = _normalize_desktop_native_adapter_system_links(
        parser, receipt_links
    )
    if system_links != receipt_links:
        parser.error("desktop package native adapter system links are malformed")
    normalized = {"abi_version": abi_version, "source": source}
    if system_links:
        normalized["system_links"] = system_links
    return normalized


def verify_included_library_artifacts(
    parser: argparse.ArgumentParser,
    value: object,
    package_root: pathlib.Path,
    project_configuration: dict | None,
) -> None:
    if value is None:
        return
    if not isinstance(value, dict) or set(value) != {"stasis.network"}:
        parser.error("included library artifact receipt is malformed")
    artifact = value["stasis.network"]
    required = {
        "path", "kind", "load_policy", "sha256", "size_bytes", "source",
        "build_duration_ms", "catalog_release", "source_set_sha256",
        "toolchain_sha256",
    }
    if not isinstance(artifact, dict) or set(artifact) != required:
        parser.error("stasis.network artifact receipt is malformed")
    relative = artifact["path"]
    if not isinstance(relative, str) or not relative:
        parser.error("stasis.network artifact path is invalid")
    allowed_root = package_root.parent.resolve()
    candidate = (package_root / relative).resolve()
    if candidate != allowed_root and allowed_root not in candidate.parents:
        parser.error("stasis.network artifact path escapes the desktop package")
    if not candidate.is_file():
        parser.error(f"stasis.network artifact is missing: {relative}")
    if artifact["load_policy"] != "normal-platform-dependency":
        parser.error("stasis.network artifact has an invalid load policy")
    if artifact["kind"] not in {
        "pe-shared-library", "elf-shared-object", "mach-o-dynamic-library"
    }:
        parser.error("stasis.network artifact has an invalid platform kind")
    if artifact["source"] not in {"prebuilt-release", "source-build"}:
        parser.error("stasis.network artifact has an invalid source")
    if type(artifact["build_duration_ms"]) is not int or artifact["build_duration_ms"] < 0:
        parser.error("stasis.network build duration is invalid")
    if type(artifact["size_bytes"]) is not int or artifact["size_bytes"] != candidate.stat().st_size:
        parser.error("stasis.network artifact size does not match the package")
    digest = artifact["sha256"]
    if not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest):
        parser.error("stasis.network artifact hash is invalid")
    if sha256(candidate) != digest:
        parser.error("stasis.network artifact hash does not match the package")
    expected = None
    if project_configuration is not None:
        libraries = project_configuration.get("included_libraries", {}).get("libraries", [])
        selected = next(
            (library for library in libraries if library.get("id") == "stasis.network"),
            None,
        )
        if selected is not None:
            expected = selected.get("artifact")
    if expected is None or any(
        artifact[field] != expected.get(field)
        for field in ("catalog_release", "source_set_sha256", "toolchain_sha256")
    ):
        parser.error("stasis.network artifact authentication differs from catalog closure")


def verify_mobile_shells(
    parser: argparse.ArgumentParser,
    release_root: pathlib.Path,
    package_root: pathlib.Path,
    manifest: dict,
    project_configuration: dict | None,
) -> None:
    shell_root = release_root / "mobile" / "shells"
    actual_shell_hashes = {
        path.relative_to(release_root).as_posix(): sha256(path)
        for path in sorted(shell_root.rglob("*"))
        if path.is_file()
    }
    if actual_shell_hashes != manifest.get("mobile_shell_sources"):
        parser.error("release mobile shell tree does not match its provenance hashes")
    receipt = json.loads(
        (package_root / "stasis_mobile_package.json").read_text(encoding="utf-8")
    )
    receipt_schema = receipt.get("schema")
    if receipt_schema not in (None, "stasis.mobile_package.v1", "stasis.mobile_package.v2"):
        parser.error(f"unsupported mobile package schema: {receipt_schema!r}")
    target = receipt.get("target")
    if target not in (
        "android-arm64", "android-x86_64", "ios-arm64", "ios-simulator-arm64"
    ):
        parser.error(f"unsupported mobile package target: {target!r}")
    network_selected = bool(receipt.get("network") or receipt.get("network_client"))
    artifact = receipt.get("network_artifact")
    explicit_libraries = (
        isinstance(project_configuration, dict)
        and "included_libraries" in project_configuration
    )
    if network_selected and explicit_libraries:
        if not isinstance(artifact, dict):
            parser.error("network-enabled mobile package is missing its artifact receipt")
        expected_artifact_fields = {
            "id", "path", "kind", "load_policy", "sha256", "size_bytes",
            "source", "build_duration_ms", "catalog_release",
            "source_set_sha256", "toolchain_sha256",
        }
        if set(artifact) != expected_artifact_fields or artifact.get("id") != "stasis.network":
            parser.error("mobile stasis.network artifact receipt is malformed")
        artifact_path = artifact.get("path")
        if not isinstance(artifact_path, str) or not artifact_path:
            parser.error("mobile stasis.network artifact path is invalid")
        resolved_artifact = (package_root / artifact_path).resolve()
        package_resolved = package_root.resolve()
        if package_resolved not in resolved_artifact.parents or not resolved_artifact.is_file():
            parser.error("mobile stasis.network artifact is missing or outside the package")
        if artifact.get("size_bytes") != resolved_artifact.stat().st_size:
            parser.error("mobile stasis.network artifact size does not match the package")
        if artifact.get("sha256") != sha256(resolved_artifact):
            parser.error("mobile stasis.network artifact hash does not match the package")
        if artifact.get("source") not in {"prebuilt-release", "source-build"}:
            parser.error("mobile stasis.network artifact source is invalid")
        duration = artifact.get("build_duration_ms")
        if type(duration) is not int or duration < 0:
            parser.error("mobile stasis.network build duration is invalid")
        expected_kind = "elf-shared-object" if target.startswith("android-") else "apple-static-archive"
        expected_policy = "normal-platform-dependency" if target.startswith("android-") else "static-link"
        if artifact.get("kind") != expected_kind or artifact.get("load_policy") != expected_policy:
            parser.error("mobile stasis.network artifact kind or load policy is invalid")
        libraries = project_configuration["included_libraries"]["libraries"]
        selected = next(
            (library for library in libraries if library.get("id") == "stasis.network"),
            None,
        )
        expected_authentication = selected.get("artifact") if selected else None
        if expected_authentication is None or any(
            artifact.get(field) != expected_authentication.get(field)
            for field in ("catalog_release", "source_set_sha256", "toolchain_sha256")
        ):
            parser.error("mobile stasis.network authentication differs from catalog closure")
    elif network_selected and "network_artifact" in receipt:
        parser.error("legacy mobile package unexpectedly contains a library artifact receipt")
    elif artifact is not None:
        parser.error("offline mobile package unexpectedly contains a network artifact receipt")
    receipt_configuration = receipt.get("project_configuration")
    if receipt_schema == "stasis.mobile_package.v2" and receipt_configuration is None:
        parser.error("mobile package v2 is missing project configuration")
    if receipt_configuration is not None and project_configuration is None:
        parser.error("mobile package configuration is missing from provenance")
    if receipt_configuration is not None \
            and receipt_configuration != project_configuration:
        parser.error("mobile package project configuration differs from provenance")
    if receipt_configuration is not None \
            and receipt_configuration.get("target") != target:
        parser.error("mobile package project configuration target differs from receipt target")
    project_manifest_path = package_root / "stasis.json"
    project_manifest = (
        json.loads(project_manifest_path.read_text(encoding="utf-8"))
        if project_manifest_path.is_file() else {}
    )
    graphics = project_manifest.get("graphics") or {}
    if not isinstance(graphics, dict):
        parser.error("mobile package graphics configuration is malformed")
    atlas_page_size = graphics.get("sprite_atlas_page_size")
    if atlas_page_size is None:
        atlas_page_size = 2048
    if type(atlas_page_size) is not int or not (
        256 <= atlas_page_size <= 4096 and atlas_page_size.bit_count() == 1
    ):
        parser.error("mobile package sprite atlas page size is invalid")
    shrink_unused_sprites = graphics.get("shrink_unused_sprites", False)
    if type(shrink_unused_sprites) is not bool:
        parser.error("mobile package shrink_unused_sprites setting is invalid")
    platform = target.split("-", 1)[0]
    package_id = receipt.get("package_id") or mobile_package_id(receipt["name"])
    gles_version = receipt.get("android_gles_version") or "0x00020000"
    if gles_version not in ("0x00020000", "0x00030000"):
        parser.error("mobile package Android GLES version is invalid")
    network_enabled = receipt.get("network") is True
    network_client_enabled = receipt.get("network_client") is True
    android_runtime = receipt.get("android_runtime")
    runtime_mode = (
        android_runtime.get("mode")
        if isinstance(android_runtime, dict)
        else "source"
    )
    runtime_variant = (
        "dual" if network_enabled and network_client_enabled
        else "host" if network_enabled
        else "client" if network_client_enabled
        else "offline"
    )
    if runtime_mode not in ("source", "prebuilt") or (
        isinstance(android_runtime, dict) and android_runtime.get("variant") != runtime_variant
    ):
        parser.error("mobile package Android runtime mode or variant is invalid")
    launcher_resources = receipt.get("android_launcher_resources")
    if launcher_resources is not None and (
        not isinstance(launcher_resources, str) or not launcher_resources
    ):
        parser.error("mobile package Android launcher resources path is malformed")
    packaged_assets = package_root / (
        "android/app/src/main/assets/stasis_game"
        if platform == "android" else "ios/StasisMobile/stasis_game"
    )
    replacements = {
        "@STASIS_IMAGE_DECODERS@": ";".join(required_image_decoders(packaged_assets)),
        "@STASIS_PERFORMANCE_HUD@": "true" if manifest.get("development_build") is True else "false",
        "@STASIS_APP_NAME@": receipt.get("app_name") or receipt["name"],
        "@STASIS_SPRITE_ATLAS_PAGE_SIZE@": str(atlas_page_size),
        "@STASIS_SHRINK_UNUSED_SPRITES@": "1" if shrink_unused_sprites else "0",
        "@STASIS_ANDROID_ICON_ATTRIBUTES@": (
            '        android:icon="@mipmap/ic_launcher"\n'
            '        android:roundIcon="@mipmap/ic_launcher"'
            if launcher_resources
            else ""
        ),
        "@STASIS_PACKAGE_ID@": package_id,
        "@STASIS_JNI_PACKAGE@": package_id.replace(".", "_"),
        "@STASIS_ASSET_BASE@": ".",
        "@STASIS_ANDROID_ORIENTATION@": receipt.get("android_orientation")
        or "sensorLandscape",
        "@STASIS_ANDROID_VERSION_CODE@": str(
            receipt.get("android_version_code") or "1"
        ),
        "@STASIS_ANDROID_VERSION_NAME@": receipt.get("android_version_name") or "1.0",
        "@STASIS_ANDROID_ABI@": "arm64-v8a" if target == "android-arm64" else "",
        "@STASIS_ANDROID_RUNTIME_MODE@": runtime_mode,
        "@STASIS_ANDROID_RUNTIME_VARIANT@": runtime_variant,
        "@STASIS_ANDROID_GLES_VERSION@": gles_version,
        "@STASIS_NETWORK_ENABLED@": "1" if network_enabled else "0",
        "@STASIS_NETWORK_CLIENT_ENABLED@": "1" if network_client_enabled else "0",
        "@STASIS_NETWORK_CLIENT_PERMISSION@": (
            f'    <permission android:name="{package_id}.permission.PROVISION_NETWORK_CLIENT" '
            'android:protectionLevel="signature" />'
            if network_client_enabled and not network_enabled
            else ""
        ),
        "@STASIS_NETWORK_CLIENT_ALIAS@": (
            '        <activity-alias android:name=".NetworkJoin" '
            'android:targetActivity=".MainActivity" android:exported="true" '
            f'android:permission="{package_id}.permission.PROVISION_NETWORK_CLIENT" />'
            if network_client_enabled and not network_enabled
            else ""
        ),
        "@STASIS_NETWORK_PERMISSION@": (
            '    <uses-permission android:name="android.permission.INTERNET" />\n'
            if network_enabled or network_client_enabled
            else ""
        ),
        "@STASIS_LOCAL_NETWORK_USAGE@": (
            f"    <key>NSLocalNetworkUsageDescription</key><string>{receipt.get('app_name') or receipt['name']} uses your local network to play with nearby friends.</string>\n"
            + ("    <key>NSBonjourServices</key><array><string>_stasis._tcp</string></array>\n"
               if network_client_enabled else "")
            if (network_enabled or network_client_enabled) and target in ("ios-arm64", "ios-simulator-arm64")
            else ""
        ),
    }
    expected_paths = set()
    for source_group in ("common", platform):
        source_root = release_root / "mobile" / "shells" / source_group
        for source in sorted(source_root.rglob("*")):
            if not source.is_file():
                continue
            relative = source.relative_to(source_root)
            expected_paths.add((source_group, relative.as_posix()))
            expected = source.read_bytes()
            try:
                text = expected.decode("utf-8")
            except UnicodeDecodeError:
                pass
            else:
                for token, value in replacements.items():
                    text = text.replace(token, value)
                expected = text.encode("utf-8")
            destination = package_root / source_group / relative
            if not destination.is_file() or destination.read_bytes() != expected:
                parser.error(f"packaged mobile shell does not match release transform: {destination}")

    if isinstance(android_runtime, dict) and android_runtime.get("mode") == "prebuilt":
        if target != "android-arm64" or android_runtime.get("variant") not in (
            "offline", "host", "client", "dual"
        ):
            parser.error("packaged prebuilt Android runtime target or variant is invalid")
        release_runtime = release_root / "mobile" / "android-runtime" / "arm64-v8a"
        packaged_runtime = package_root / "android" / "runtime"
        for source in sorted(release_runtime.rglob("*")):
            if not source.is_file():
                continue
            relative = source.relative_to(release_runtime)
            expected_paths.add(("android", f"runtime/{relative.as_posix()}"))
            destination = packaged_runtime / relative
            if not destination.is_file() or destination.read_bytes() != source.read_bytes():
                parser.error(
                    f"packaged prebuilt Android runtime differs from release artifact: {destination}"
                )

    expected_paths.add(("common", "stasis_package_provenance.h"))
    if target in ("ios-arm64", "ios-simulator-arm64"):
        expected_paths.add(("ios", "StasisMobile.xcconfig"))
    if launcher_resources:
        android_resource_root = package_root / "android/app/src/main/res"
        expected_paths.update(
            (
                "android",
                path.relative_to(package_root / "android").as_posix(),
            )
            for path in sorted(android_resource_root.rglob("*"))
            if path.is_file()
        )
    if network_enabled or network_client_enabled:
        if target in ("ios-arm64", "ios-simulator-arm64"):
            expected_paths.update(
                {
                    ("ios", "network/libstasis_network.a"),
                    ("ios", "network/include/stasis_network.h"),
                }
            )
        else:
            expected_paths.update(
                {
                    (
                        "android",
                        "app/src/main/cpp/network/libstasis_network_v1.so",
                    ),
                    ("android", "app/src/main/cpp/network/include/stasis_network.h"),
                }
            )
    asset_prefix = (
        "app/src/main/assets/stasis_game/"
        if target == "android-arm64"
        else "StasisMobile/stasis_game/"
    )
    actual_paths = {
        (source_group, path.relative_to(package_root / source_group).as_posix())
        for source_group in ("common", platform)
        for path in sorted((package_root / source_group).rglob("*"))
        if path.is_file()
        and not (
            source_group == platform
            and path.relative_to(package_root / source_group)
            .as_posix()
            .startswith(asset_prefix)
        )
    }
    unexpected = sorted(actual_paths - expected_paths)
    missing = sorted(expected_paths - actual_paths)
    if unexpected or missing:
        parser.error(
            f"packaged mobile source tree differs from release transform: "
            f"unexpected={unexpected}, missing={missing}"
        )

    tag = manifest.get("release_tag") or "development"
    commit = manifest.get("source_commit") or "unknown"
    label = (
        "non-release development build"
        if manifest.get("development_build")
        else "official release"
    )
    header = (
        "#ifndef STASIS_PACKAGE_PROVENANCE_H\n"
        "#define STASIS_PACKAGE_PROVENANCE_H\n"
        f"#define STASIS_PACKAGE_RELEASE_TAG {json.dumps(tag)}\n"
        f"#define STASIS_PACKAGE_SOURCE_COMMIT {json.dumps(commit)}\n"
        f"#define STASIS_PACKAGE_BUILD_LABEL {json.dumps(label)}\n"
        "#endif\n"
    ).encode("utf-8")
    generated = package_root / "common" / "stasis_package_provenance.h"
    if not generated.is_file() or generated.read_bytes() != header:
        parser.error("generated mobile provenance header does not match the release manifest")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--release-root", required=True, type=pathlib.Path)
    parser.add_argument("--package-root", required=True, type=pathlib.Path)
    parser.add_argument("--expect-runtime-sources", action="store_true")
    parser.add_argument("--expect-desktop-package", action="store_true")
    args = parser.parse_args()

    release = json.loads(
        (args.release_root / "stasis_release_provenance.json").read_text(encoding="utf-8")
    )
    packaged = json.loads(
        (args.package_root / "stasis_provenance.json").read_text(encoding="utf-8")
    )
    validate_command_buffer(parser, release)
    validate_command_buffer(parser, packaged)
    packaged_release = dict(packaged)
    desktop_package_missing = object()
    desktop_package = packaged_release.pop(
        "desktop_package", desktop_package_missing
    )
    project_configuration_value = packaged_release.pop("project_configuration", None)
    included_library_artifacts = packaged_release.pop("included_library_artifacts", None)
    project_configuration = (
        validate_project_configuration(parser, project_configuration_value)
        if project_configuration_value is not None
        else None
    )
    project_manifest_path = args.package_root / "stasis.json"
    if project_manifest_path.is_file():
        project_manifest = json.loads(project_manifest_path.read_text(encoding="utf-8"))
        if project_manifest.get("manifest_version") == 2 and project_configuration is None:
            parser.error("manifest_version 2 package is missing project configuration")
    if args.expect_desktop_package:
        if desktop_package is desktop_package_missing:
            parser.error("packaged provenance is missing desktop package receipt")
        validate_desktop_package_receipt(
            parser,
            desktop_package,
            args.package_root,
            project_configuration["target"] if project_configuration is not None else None,
        )
        verify_included_library_artifacts(
            parser, included_library_artifacts, args.package_root, project_configuration
        )
        if project_configuration is not None and not project_configuration["target"].startswith(
            ("windows-", "linux-", "macos-")
        ):
            parser.error("desktop package has a non-desktop project configuration target")
    elif desktop_package is not desktop_package_missing:
        parser.error("packaged provenance unexpectedly contains desktop package receipt")
    elif included_library_artifacts is not None:
        parser.error("non-desktop package unexpectedly contains desktop included-library artifacts")
    if release != packaged_release:
        parser.error("packaged provenance does not exactly match the release manifest")
    verify_asset_package_identities(parser, args.package_root)
    verify_network_guest_bundles(parser, args.package_root)
    mobile_receipt_path = args.package_root / "stasis_mobile_package.json"
    prebuilt_mobile_runtime = False
    if mobile_receipt_path.is_file():
        mobile_receipt = json.loads(mobile_receipt_path.read_text(encoding="utf-8"))
        prebuilt_mobile_runtime = (
            isinstance(mobile_receipt.get("android_runtime"), dict)
            and mobile_receipt["android_runtime"].get("mode") == "prebuilt"
        )
    runtime_sources = (
        release["runtime_sources"]
        if args.expect_runtime_sources and not prebuilt_mobile_runtime
        else {}
    )
    for relative, expected in runtime_sources.items():
        relative_path = pathlib.PurePosixPath(relative)
        if relative_path.is_absolute() or ".." in relative_path.parts:
            parser.error(f"unsafe runtime provenance path: {relative}")
        packaged_path = args.package_root / pathlib.Path(*relative_path.parts)
        actual = sha256(packaged_path)
        if actual != expected:
            parser.error(
                f"packaged runtime hash mismatch for {relative}: expected {expected}, found {actual}"
            )
    if args.expect_runtime_sources:
        verify_mobile_shells(
            parser, args.release_root, args.package_root, release, project_configuration
        )
    print(f"verified {args.package_root}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

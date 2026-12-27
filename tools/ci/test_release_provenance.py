import hashlib
import json
import pathlib
import re
import subprocess
import sys
import tempfile
import unittest

from tools.generate_release_provenance import (
    DESKTOP_NETWORK_ARTIFACT_SETS,
    DESKTOP_NETWORK_HEADER,
    MOBILE_NETWORK_REQUIRED,
    RUNTIME_DIRS,
    RUNTIME_FILES,
    desktop_network_artifact_hashes,
    mobile_network_artifact_hashes,
    render_contract_version,
)
from tools.verify_package_provenance import (
    validate_desktop_package_receipt,
    validate_project_configuration,
    validate_included_libraries,
    verify_asset_package_identities,
    verify_mobile_shells,
    verify_network_guest_bundles,
    verify_included_library_artifacts,
)


ROOT = pathlib.Path(__file__).resolve().parents[2]
VERIFY = ROOT / "tools" / "verify_package_provenance.py"


class ReleaseProvenanceTests(unittest.TestCase):
    SOURCE_SET_SHA256 = hashlib.sha256(b"source set").hexdigest()
    TOOLCHAIN_SHA256 = hashlib.sha256(b"toolchain").hexdigest()

    @staticmethod
    def project_configuration(target="windows-x86_64", features=(), reason="test fixture"):
        features = sorted(features)
        libraries = {"stasis.network": features} if features else {}
        resolved_libraries = []
        if features:
            source_modules = []
            if "host" in features:
                source_modules.append({
                    "path": "crates/stasis_network/include/stasis_network.h",
                    "sha256": hashlib.sha256(b"header").hexdigest(),
                })
            if "client" in features:
                source_modules.append({
                    "path": "src/stdlib/network_client.stasis",
                    "sha256": hashlib.sha256(b"client").hexdigest(),
                })
            source_modules.sort(key=lambda item: item["path"])
            resolved_libraries.append({
                "id": "stasis.network",
                "version": "1.0.0",
                "selection": "explicit",
                "features": features,
                "capabilities": [
                    "network_client" if feature == "client" else "network"
                    for feature in features
                ],
                "source_modules": source_modules,
                "artifact": {
                    "path": "mobile/network/android-arm64/libstasis_network_v1.so",
                    "kind": "elf-shared-library",
                    "authentication": (
                        "stasis_release_provenance.json#mobile_network_artifacts"
                    ),
                    "catalog_release": "stasis.network@1.0.0",
                    "source_set_sha256": ReleaseProvenanceTests.SOURCE_SET_SHA256,
                    "toolchain_sha256": ReleaseProvenanceTests.TOOLCHAIN_SHA256,
                },
                "dependencies": [],
                "abi": "stasis.network.c.v1",
                "minimum_os": "android-api-26;ndk-r27;page-size-16384",
                "toolchain": "0.1.0",
                "license": {
                    "path": "THIRD_PARTY_NOTICES.md",
                    "sha256": hashlib.sha256(b"license").hexdigest(),
                },
                "load_policy": "normal-platform-dependency",
                "reasons": [reason],
            })
        digest = hashlib.sha256(
            json.dumps(
                {"target": target, "libraries": resolved_libraries},
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
            ).encode("utf-8")
        ).hexdigest()
        return {
            "target": target,
            "settings_sha256": hashlib.sha256(b"project settings").hexdigest(),
            "settings": {"channel": "string", "touch_controls": "bool"},
            "library_set_sha256": digest,
            "libraries": libraries,
            "included_libraries": {
                "schema": "stasis.library_catalog.v1",
                "catalog_version": "1",
                "catalog_sha256": hashlib.sha256(b"catalog").hexdigest(),
                "target": target,
                "library_set_sha256": digest,
                "libraries": resolved_libraries,
                "exclusions": [] if features else [
                    {"id": "stasis.network", "reason": "not selected"}
                ],
            },
        }

    def test_project_configuration_rejects_malformed_targets_and_sensitive_keys(self):
        class Parser:
            @staticmethod
            def error(message):
                raise ValueError(message)

        valid = self.project_configuration()
        self.assertEqual(validate_project_configuration(Parser(), valid), valid)

        malformed_target = dict(valid)
        malformed_target["target"] = ["windows-x86_64"]
        with self.assertRaisesRegex(ValueError, "target is invalid"):
            validate_project_configuration(Parser(), malformed_target)

        sensitive = dict(valid)
        sensitive["settings"] = {"api_token": "string"}
        with self.assertRaisesRegex(ValueError, "setting summary is malformed"):
            validate_project_configuration(Parser(), sensitive)

        malformed_libraries = json.loads(json.dumps(valid))
        malformed_libraries["libraries"]["stasis.network"] = ["host", "host"]
        with self.assertRaisesRegex(ValueError, "features.*malformed"):
            validate_project_configuration(Parser(), malformed_libraries)

        mismatched_closure = json.loads(json.dumps(valid))
        mismatched_closure["included_libraries"]["library_set_sha256"] = "0" * 64
        with self.assertRaisesRegex(ValueError, "identity differs"):
            validate_project_configuration(Parser(), mismatched_closure)

        extra_closure_field = json.loads(json.dumps(valid))
        extra_closure_field["included_libraries"]["unexpected"] = True
        with self.assertRaisesRegex(ValueError, "closure provenance is malformed"):
            validate_project_configuration(Parser(), extra_closure_field)

    def test_included_library_digest_matches_canonical_unicode_struct_receipt(self):
        class Parser:
            @staticmethod
            def error(message):
                raise ValueError(message)

        configuration = self.project_configuration(
            target="linux-x86_64", features=("host",), reason="réseau fixture"
        )
        included_json = json.dumps(
            configuration["included_libraries"],
            ensure_ascii=False,
            separators=(",", ":"),
        )
        included = json.loads(included_json)
        library_json = json.dumps(
            included["libraries"][0], ensure_ascii=False, separators=(",", ":")
        )
        self.assertIn('"reasons":["réseau fixture"]', library_json)
        self.assertLess(library_json.index('"id"'), library_json.index('"version"'))

        canonical_json = json.dumps(
            {"target": configuration["target"], "libraries": included["libraries"]},
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        )
        digest = hashlib.sha256(canonical_json.encode("utf-8")).hexdigest()
        self.assertEqual(
            digest,
            "2e57e41c9e2ea9f6348eb53ad45e77c32e8b896e78ef6175fa17d1e629260e79",
        )
        self.assertEqual(configuration["library_set_sha256"], digest)
        self.assertEqual(
            validate_included_libraries(
                Parser(), included, configuration["target"], digest
            ),
            included,
        )

    @staticmethod
    def desktop_package_receipt(manifest=b"{}\n"):
        digest = hashlib.sha256(manifest).hexdigest()
        project = {
            "manifest": {"path": "stasis.json", "sha256": digest},
            "entry": {"path": "src/main.stasis", "sha256": digest},
            "reachable_sources": {"src/main.stasis": digest},
            "vendor": None,
            "captured_inputs": {
                "assets": {"path": "assets", "sha256": digest},
                "data": None,
                "entry_support": None,
            },
        }
        return {"project": project, "network_guest": None, "native_adapter": None}

    def test_desktop_package_receipt_is_fail_closed(self):
        class Parser:
            @staticmethod
            def error(message):
                raise ValueError(message)

        with tempfile.TemporaryDirectory() as temporary:
            package = pathlib.Path(temporary)
            (package / "stasis.json").write_bytes(b"{}\n")
            receipt = self.desktop_package_receipt()
            validate_desktop_package_receipt(Parser(), receipt, package)

            malformed = json.loads(json.dumps(receipt))
            malformed["project"]["entry"]["path"] = "../outside.stasis"
            with self.assertRaisesRegex(ValueError, "unsafe project entry path"):
                validate_desktop_package_receipt(Parser(), malformed, package)

            malformed = json.loads(json.dumps(receipt))
            malformed["project"]["entry"]["sha256"] = "not-a-hash"
            with self.assertRaisesRegex(ValueError, "invalid project entry sha256"):
                validate_desktop_package_receipt(Parser(), malformed, package)

            malformed = json.loads(json.dumps(receipt))
            malformed["unexpected"] = True
            with self.assertRaisesRegex(ValueError, "receipt is malformed"):
                validate_desktop_package_receipt(Parser(), malformed, package)

    def test_desktop_native_adapter_receipt_matches_manifest(self):
        class Parser:
            @staticmethod
            def error(message):
                raise ValueError(message)

        adapter_hash = hashlib.sha256(b"native adapter source").hexdigest()
        with tempfile.TemporaryDirectory() as temporary:
            package = pathlib.Path(temporary)
            missing_adapter = object()

            def make_case(manifest, receipt_adapter):
                manifest_bytes = json.dumps(manifest).encode("utf-8")
                (package / "stasis.json").write_bytes(manifest_bytes)
                receipt = self.desktop_package_receipt(manifest_bytes)
                if receipt_adapter is not missing_adapter:
                    receipt["native_adapter"] = receipt_adapter
                return receipt

            manifest = {
                "manifest_version": 3,
                "desktop": {
                    "native_adapter": {
                        "abi_version": 1,
                        "source": "./native//adapter.c",
                        "system_links": {
                            "windows": ["ole32", "windows_app"],
                            "linux": [],
                        },
                    }
                },
            }
            current = {
                "abi_version": 1,
                "source": "native/adapter.c",
                "sha256": adapter_hash,
                "system_links": {"windows": ["ole32", "windows_app"]},
            }
            validate_desktop_package_receipt(
                Parser(), make_case(manifest, current), package, "windows-x86_64"
            )
            self.assertFalse((package / "native" / "adapter.c").exists())

            empty_links_manifest = {
                "manifest_version": 3,
                "desktop": {
                    "native_adapter": {
                        "abi_version": 1,
                        "source": "native/adapter.c",
                        "system_links": {"windows": [], "linux": [], "macos": []},
                    }
                },
            }
            without_links = {
                "abi_version": 1,
                "source": "native/adapter.c",
                "sha256": adapter_hash,
                "system_links": {},
            }
            validate_desktop_package_receipt(
                Parser(),
                make_case(empty_links_manifest, without_links),
                package,
                "windows-x86_64",
            )

            posix_literal_backslash_manifest = {
                "manifest_version": 3,
                "desktop": {
                    "native_adapter": {
                        "abi_version": 1,
                        "source": r"native\..\adapter.c",
                    }
                },
            }
            posix_literal_backslash_receipt = {
                "abi_version": 1,
                "source": "native/../adapter.c",
                "sha256": adapter_hash,
                "system_links": {},
            }
            validate_desktop_package_receipt(
                Parser(),
                make_case(
                    posix_literal_backslash_manifest,
                    posix_literal_backslash_receipt,
                ),
                package,
                "linux-x86_64",
            )

            no_adapter_manifest = {"manifest_version": 3}
            legacy = make_case(no_adapter_manifest, missing_adapter)
            legacy.pop("native_adapter")
            validate_desktop_package_receipt(Parser(), legacy, package)

            with self.assertRaisesRegex(ValueError, "missing configured native adapter"):
                validate_desktop_package_receipt(
                    Parser(),
                    make_case(manifest, missing_adapter),
                    package,
                    "windows-x86_64",
                )
            with self.assertRaisesRegex(ValueError, "missing configured native adapter"):
                legacy_with_adapter = make_case(manifest, missing_adapter)
                legacy_with_adapter.pop("native_adapter")
                validate_desktop_package_receipt(
                    Parser(), legacy_with_adapter, package, "windows-x86_64"
                )

            malformed_receipts = (
                ({**current, "abi_version": True}, "ABI is invalid"),
                ({**current, "abi_version": 2}, "ABI is invalid"),
                ({**current, "sha256": "A" * 64}, "invalid desktop native adapter sha256"),
                ({**current, "extra": True}, "native adapter receipt is malformed"),
                (
                    {key: value for key, value in current.items() if key != "system_links"},
                    "native adapter receipt is malformed",
                ),
                (
                    {**current, "source": "../native/adapter.c"},
                    "does not match project manifest",
                ),
                (
                    {**current, "system_links": {"unknown": ["ole32"]}},
                    "system links are malformed",
                ),
                (
                    {**current, "system_links": {"windows": ["kernel32"]}},
                    "system links are malformed",
                ),
                (
                    {**current, "system_links": {"windows": ["ole32", "ole32"]}},
                    "contain duplicates",
                ),
                (
                    {**current, "system_links": {"windows": []}},
                    "system links are malformed",
                ),
                (
                    {
                        **current,
                        "system_links": {"windows": ["ole32"], "linux": []},
                    },
                    "system links are malformed",
                ),
                (
                    {
                        **current,
                        "system_links": {
                            "windows": [
                                "advapi32", "ole32", "runtime_object", "shell32",
                                "user32", "windows_app",
                            ],
                            "linux": ["dl", "m", "pthread"],
                        },
                    },
                    "exceed capacity",
                ),
            )
            for malformed_adapter, error in malformed_receipts:
                with self.subTest(adapter=malformed_adapter), self.assertRaisesRegex(
                    ValueError, error
                ):
                    validate_desktop_package_receipt(
                        Parser(),
                        make_case(manifest, malformed_adapter),
                        package,
                        "windows-x86_64",
                    )

            mismatched_manifest = {
                **manifest,
                "desktop": {
                    "native_adapter": {
                        **manifest["desktop"]["native_adapter"],
                        "source": "native/other.c",
                    }
                },
            }
            with self.assertRaisesRegex(ValueError, "does not match project manifest"):
                validate_desktop_package_receipt(
                    Parser(),
                    make_case(mismatched_manifest, current),
                    package,
                    "windows-x86_64",
                )

            for unsafe_source, target in (
                ("../native/adapter.c", "windows-x86_64"),
                ("C:native/adapter.c", "windows-x86_64"),
                ("/native/adapter.c", "linux-x86_64"),
                ("native/adapter.C", "linux-x86_64"),
            ):
                unsafe_manifest = {
                    "manifest_version": 3,
                    "desktop": {
                        "native_adapter": {
                            "abi_version": 1,
                            "source": unsafe_source,
                        }
                    },
                }
                with self.subTest(source=unsafe_source), self.assertRaisesRegex(
                    ValueError, "source is unsafe"
                ):
                    validate_desktop_package_receipt(
                        Parser(),
                        make_case(unsafe_manifest, current),
                        package,
                        target,
                    )

            with self.assertRaisesRegex(ValueError, "requires a validated desktop target"):
                validate_desktop_package_receipt(
                    Parser(), make_case(manifest, current), package
                )

            with self.assertRaisesRegex(ValueError, "does not match project manifest"):
                validate_desktop_package_receipt(
                    Parser(),
                    make_case(no_adapter_manifest, current),
                    package,
                    "windows-x86_64",
                )

            malformed_manifests = (
                (
                    {
                        **manifest,
                        "desktop": {
                            "native_adapter": {
                                **manifest["desktop"]["native_adapter"],
                                "abi_version": True,
                            }
                        },
                    },
                    "project manifest desktop native adapter ABI is invalid",
                ),
                (
                    {
                        **manifest,
                        "desktop": {
                            "native_adapter": {
                                **manifest["desktop"]["native_adapter"],
                                "unexpected": True,
                            }
                        },
                    },
                    "project manifest desktop native adapter is malformed",
                ),
                (
                    {
                        **manifest,
                        "desktop": {
                            "native_adapter": {
                                **manifest["desktop"]["native_adapter"],
                                "system_links": {"unknown": ["ole32"]},
                            }
                        },
                    },
                    "system links are malformed",
                ),
            )
            for malformed_manifest, error in malformed_manifests:
                with self.subTest(manifest=malformed_manifest), self.assertRaisesRegex(
                    ValueError, error
                ):
                    validate_desktop_package_receipt(
                        Parser(),
                        make_case(malformed_manifest, current),
                        package,
                        "windows-x86_64",
                    )

    def test_desktop_package_vendor_receipt_supports_versioned_hashes(self):
        class Parser:
            @staticmethod
            def error(message):
                raise ValueError(message)

        legacy_hash = hashlib.sha256(b"legacy raw vendor snapshot").hexdigest()
        canonical_hash = hashlib.sha256(b"canonical LF vendor snapshot").hexdigest()
        legacy_fields = {
            "release_id": "nightly-test",
            "recorded_sha256": legacy_hash,
            "actual_sha256": canonical_hash,
        }
        supported_vendor_receipts = (
            legacy_fields,
            {
                **legacy_fields,
                "recorded_hash_version": 1,
                "actual_hash_version": 2,
            },
            {
                **legacy_fields,
                "recorded_sha256": canonical_hash,
                "actual_sha256": canonical_hash,
                "recorded_hash_version": 2,
                "actual_hash_version": 2,
            },
        )

        with tempfile.TemporaryDirectory() as temporary:
            package = pathlib.Path(temporary)
            (package / "stasis.json").write_bytes(b"{}\n")
            for vendor in supported_vendor_receipts:
                with self.subTest(vendor=vendor):
                    receipt = self.desktop_package_receipt()
                    receipt["project"]["vendor"] = vendor
                    validate_desktop_package_receipt(Parser(), receipt, package)

            malformed_vendor_receipts = (
                (
                    {**legacy_fields, "recorded_hash_version": 2},
                    "malformed project vendor",
                ),
                (
                    {
                        **legacy_fields,
                        "recorded_hash_version": 2,
                        "actual_hash_version": 2,
                        "unrecognized": True,
                    },
                    "malformed project vendor",
                ),
                (
                    {
                        **legacy_fields,
                        "recorded_hash_version": True,
                        "actual_hash_version": 2,
                    },
                    "invalid project recorded vendor hash version",
                ),
                (
                    {
                        **legacy_fields,
                        "recorded_hash_version": 3,
                        "actual_hash_version": 2,
                    },
                    "invalid project recorded vendor hash version",
                ),
                (
                    {
                        **legacy_fields,
                        "recorded_hash_version": 1,
                        "actual_hash_version": 1,
                    },
                    "unsupported project actual vendor hash version",
                ),
            )
            for vendor, error in malformed_vendor_receipts:
                with self.subTest(vendor=vendor), self.assertRaisesRegex(ValueError, error):
                    receipt = self.desktop_package_receipt()
                    receipt["project"]["vendor"] = vendor
                    validate_desktop_package_receipt(Parser(), receipt, package)

    def test_desktop_package_verifier_preserves_exact_release_identity(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            release = root / "release"
            package = root / "package"
            release.mkdir()
            package.mkdir()
            manifest = {
                "command_buffer": {"name": "gfx_cmd", "version": 8},
                "release_tag": "nightly-test",
            }
            (release / "stasis_release_provenance.json").write_text(
                json.dumps(manifest), encoding="utf-8"
            )
            packaged_manifest = json.dumps(
                {
                    "name": "ci_smoke",
                    "manifest_version": 3,
                    "desktop": {
                        "native_adapter": {
                            "abi_version": 1,
                            "source": r"native\..\adapter.c",
                        }
                    },
                }
            ).encode("utf-8")
            (package / "stasis.json").write_bytes(packaged_manifest)
            packaged = dict(manifest)
            packaged["project_configuration"] = self.project_configuration(
                "linux-x86_64"
            )
            packaged["desktop_package"] = self.desktop_package_receipt(
                packaged_manifest
            )
            packaged["desktop_package"]["native_adapter"] = {
                "abi_version": 1,
                "source": "native/../adapter.c",
                "sha256": hashlib.sha256(b"packaged adapter source").hexdigest(),
                "system_links": {},
            }
            vendor_hash = hashlib.sha256(b"packaged vendor snapshot").hexdigest()
            packaged["desktop_package"]["project"]["vendor"] = {
                "release_id": "nightly-test",
                "recorded_sha256": vendor_hash,
                "recorded_hash_version": 2,
                "actual_sha256": vendor_hash,
                "actual_hash_version": 2,
            }
            (package / "stasis_provenance.json").write_text(
                json.dumps(packaged), encoding="utf-8"
            )
            command = [
                sys.executable, str(VERIFY),
                "--release-root", str(release),
                "--package-root", str(package),
                "--expect-desktop-package",
            ]
            self.assertEqual(subprocess.run(command, check=False).returncode, 0)

            packaged["desktop_package"]["native_adapter"]["source"] = (
                "native/adapter.c"
            )
            (package / "stasis_provenance.json").write_text(
                json.dumps(packaged), encoding="utf-8"
            )
            mismatched_adapter = subprocess.run(
                command, check=False, capture_output=True, text=True
            )
            self.assertNotEqual(mismatched_adapter.returncode, 0)
            self.assertIn("does not match project manifest", mismatched_adapter.stderr)
            packaged["desktop_package"]["native_adapter"]["source"] = (
                "native/../adapter.c"
            )
            (package / "stasis_provenance.json").write_text(
                json.dumps(packaged), encoding="utf-8"
            )

            (package / "stasis.json").write_bytes(b'{"name":"tampered"}\n')
            tampered_manifest = subprocess.run(
                command, check=False, capture_output=True, text=True
            )
            self.assertNotEqual(tampered_manifest.returncode, 0)
            self.assertIn("project manifest hash mismatch", tampered_manifest.stderr)

            (package / "stasis.json").unlink()
            missing_manifest = subprocess.run(
                command, check=False, capture_output=True, text=True
            )
            self.assertNotEqual(missing_manifest.returncode, 0)
            self.assertIn("project manifest is missing", missing_manifest.stderr)
            (package / "stasis.json").write_bytes(packaged_manifest)

            missing_mode = subprocess.run(
                command[:-1], check=False, capture_output=True, text=True
            )
            self.assertNotEqual(missing_mode.returncode, 0)
            self.assertIn("unexpectedly contains desktop package receipt", missing_mode.stderr)

            packaged["release_tag"] = "substituted"
            (package / "stasis_provenance.json").write_text(
                json.dumps(packaged), encoding="utf-8"
            )
            mismatch = subprocess.run(
                command, check=False, capture_output=True, text=True
            )
            self.assertNotEqual(mismatch.returncode, 0)
            self.assertIn("does not exactly match", mismatch.stderr)

            (package / "stasis_provenance.json").write_text(
                json.dumps(
                    manifest
                    | {
                        "project_configuration": self.project_configuration(
                            "android-arm64"
                        )
                    }
                ),
                encoding="utf-8",
            )
            missing_receipt = subprocess.run(
                command, check=False, capture_output=True, text=True
            )
            self.assertNotEqual(missing_receipt.returncode, 0)
            self.assertIn("missing desktop package receipt", missing_receipt.stderr)

    def test_android_network_client_shell_provenance(self):
        class Parser:
            @staticmethod
            def error(message):
                raise ValueError(message)

        template = (
            ROOT / "mobile/shells/android/app/src/main/AndroidManifest.xml"
        ).read_bytes()
        for mode in ("offline", "network", "network_client"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as temporary:
                root = pathlib.Path(temporary)
                release = root / "release"
                package = root / "package"
                relative = "android/app/src/main/AndroidManifest.xml"
                source = release / "mobile/shells" / relative
                destination = package / relative
                source.parent.mkdir(parents=True)
                destination.parent.mkdir(parents=True)
                source.write_bytes(template)
                receipt = {
                    "schema": "stasis.mobile_package.v2",
                    "target": "android-arm64",
                    "name": "demo",
                    "package_id": "com.example.demo",
                    "network": mode == "network",
                    "network_client": mode == "network_client",
                    "android_launcher_resources": "branding/android/res",
                    "project_configuration": self.project_configuration(
                        "android-arm64",
                        ("host",) if mode == "network" else (("client",) if mode == "network_client" else ()),
                    ),
                    "android_runtime": {
                        "mode": "source",
                        "variant": {
                            "offline": "offline",
                            "network": "host",
                            "network_client": "client",
                        }[mode],
                    },
                }
                if mode != "offline":
                    receipt["network_artifact"] = {
                        "id": "stasis.network",
                        "path": "android/app/src/main/cpp/network/libstasis_network_v1.so",
                        "kind": "elf-shared-object",
                        "load_policy": "normal-platform-dependency",
                        "sha256": hashlib.sha256(b"library").hexdigest(),
                        "size_bytes": len(b"library"),
                        "source": "prebuilt-release",
                        "build_duration_ms": 0,
                        "catalog_release": "stasis.network@1.0.0",
                        "source_set_sha256": self.SOURCE_SET_SHA256,
                        "toolchain_sha256": self.TOOLCHAIN_SHA256,
                    }
                (package / "stasis_mobile_package.json").write_text(
                    json.dumps(receipt), encoding="utf-8"
                )
                expected = template.decode("utf-8").replace("@STASIS_APP_NAME@", "demo")
                expected = expected.replace(
                    "@STASIS_ANDROID_ICON_ATTRIBUTES@",
                    '        android:icon="@mipmap/ic_launcher"\n'
                    '        android:roundIcon="@mipmap/ic_launcher"',
                )
                expected = expected.replace(
                    "@STASIS_ANDROID_ORIENTATION@", "sensorLandscape"
                )
                expected = expected.replace(
                    "@STASIS_NETWORK_PERMISSION@",
                    '    <uses-permission android:name="android.permission.INTERNET" />\n'
                    if mode != "offline" else "",
                ).replace(
                    "@STASIS_NETWORK_CLIENT_PERMISSION@",
                    '    <permission android:name="com.example.demo.permission.PROVISION_NETWORK_CLIENT" '
                    'android:protectionLevel="signature" />'
                    if mode == "network_client" else "",
                ).replace(
                    "@STASIS_NETWORK_CLIENT_ALIAS@",
                    '        <activity-alias android:name=".NetworkJoin" '
                    'android:targetActivity=".MainActivity" android:exported="true" '
                    'android:permission="com.example.demo.permission.PROVISION_NETWORK_CLIENT" />'
                    if mode == "network_client" else "",
                )
                destination.write_bytes(expected.encode("utf-8"))
                activity_source = source.parent / "client.txt"
                activity_source.write_bytes(
                    b"@STASIS_NETWORK_ENABLED@ @STASIS_NETWORK_CLIENT_ENABLED@"
                )
                (destination.parent / "client.txt").write_bytes(
                    {"offline": b"0 0", "network": b"1 0", "network_client": b"0 1"}[mode]
                )
                runtime_source = source.parent / "runtime.txt"
                runtime_source.write_bytes(
                    b"@STASIS_ANDROID_RUNTIME_MODE@ @STASIS_ANDROID_RUNTIME_VARIANT@"
                )
                (destination.parent / "runtime.txt").write_bytes(
                    {
                        "offline": b"source offline",
                        "network": b"source host",
                        "network_client": b"source client",
                    }[mode]
                )
                atlas_source = release / "mobile/shells/common/atlas.c"
                atlas_source.parent.mkdir(parents=True)
                atlas_source.write_bytes(b"page_size=@STASIS_SPRITE_ATLAS_PAGE_SIZE@\n")
                atlas_destination = package / "common/atlas.c"
                atlas_destination.parent.mkdir(parents=True, exist_ok=True)
                atlas_size = 1024 if mode == "network" else 2048
                atlas_destination.write_bytes(f"page_size={atlas_size}\n".encode())
                shrink_source = release / "mobile/shells/common/shrink.c"
                shrink_source.write_bytes(b"shrink=@STASIS_SHRINK_UNUSED_SPRITES@\n")
                shrink_destination = package / "common/shrink.c"
                shrink_destination.write_bytes(
                    b"shrink=1\n" if mode == "network" else b"shrink=0\n"
                )
                async_source = release / "mobile/shells/common/async_growth.c"
                async_source.write_bytes(b"async=@STASIS_ASYNC_SPRITE_GROWTH@\n")
                async_destination = package / "common/async_growth.c"
                async_destination.write_bytes(
                    b"async=1\n" if mode == "network" else b"async=0\n"
                )
                if mode == "network":
                    (package / "stasis.json").write_text(
                        json.dumps(
                            {
                                "graphics": {
                                    "sprite_atlas_page_size": atlas_size,
                                    "shrink_unused_sprites": True,
                                    "async_sprite_growth": True,
                                }
                            }
                        ),
                        encoding="utf-8",
                    )
                launcher = package / "android/app/src/main/res/mipmap-mdpi/ic_launcher.png"
                launcher.parent.mkdir(parents=True)
                launcher.write_bytes(b"project-owned launcher resource")
                if mode != "offline":
                    network = package / "android/app/src/main/cpp/network"
                    (network / "include").mkdir(parents=True)
                    (network / "libstasis_network_v1.so").write_bytes(b"library")
                    (network / "include/stasis_network.h").write_bytes(b"header")
                (package / "common/stasis_package_provenance.h").write_bytes(
                    b"#ifndef STASIS_PACKAGE_PROVENANCE_H\n#define STASIS_PACKAGE_PROVENANCE_H\n"
                    b'#define STASIS_PACKAGE_RELEASE_TAG "development"\n'
                    b'#define STASIS_PACKAGE_SOURCE_COMMIT "unknown"\n'
                    b'#define STASIS_PACKAGE_BUILD_LABEL "non-release development build"\n#endif\n'
                )
                manifest = {
                    "development_build": True,
                    "mobile_shell_sources": {
                        path.relative_to(release).as_posix(): hashlib.sha256(
                            path.read_bytes()
                        ).hexdigest()
                        for path in (
                            source,
                            activity_source,
                            runtime_source,
                            atlas_source,
                            shrink_source,
                            async_source,
                        )
                    },
                }
                project_configuration = self.project_configuration(
                    "android-arm64",
                    ("host",) if mode == "network" else (("client",) if mode == "network_client" else ()),
                )
                verify_mobile_shells(
                    Parser(), release, package, manifest, project_configuration
                )
                if mode == "network":
                    atlas_destination.write_bytes(b"page_size=2048\n")
                    with self.assertRaisesRegex(ValueError, "does not match release transform"):
                        verify_mobile_shells(
                            Parser(), release, package, manifest, project_configuration
                        )
                    atlas_destination.write_bytes(b"page_size=1024\n")
                    shrink_destination.write_bytes(b"shrink=0\n")
                    with self.assertRaisesRegex(ValueError, "does not match release transform"):
                        verify_mobile_shells(
                            Parser(), release, package, manifest, project_configuration
                        )
                    shrink_destination.write_bytes(b"shrink=1\n")
                    async_destination.write_bytes(b"async=0\n")
                    with self.assertRaisesRegex(ValueError, "does not match release transform"):
                        verify_mobile_shells(
                            Parser(), release, package, manifest, project_configuration
                        )
                    async_destination.write_bytes(b"async=1\n")
                mismatched_configuration = self.project_configuration("web")
                receipt["project_configuration"] = mismatched_configuration
                (package / "stasis_mobile_package.json").write_text(
                    json.dumps(receipt), encoding="utf-8"
                )
                with self.assertRaisesRegex(
                    ValueError,
                    "target differs from receipt target|authentication differs from catalog closure",
                ):
                    verify_mobile_shells(
                        Parser(),
                        release,
                        package,
                        manifest,
                        mismatched_configuration,
                    )
                receipt["project_configuration"] = project_configuration
                (package / "stasis_mobile_package.json").write_text(
                    json.dumps(receipt), encoding="utf-8"
                )
                destination.write_bytes(
                    expected.replace(
                        'android:exported="true"', 'android:exported="false"'
                    ).encode("utf-8")
                )
                with self.assertRaisesRegex(ValueError, "does not match release transform"):
                    verify_mobile_shells(
                        Parser(), release, package, manifest, project_configuration
                    )

    def test_desktop_network_artifact_hashes_are_exact_and_complete(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            self.assertEqual({}, desktop_network_artifact_hashes(root))

            native_set = DESKTOP_NETWORK_ARTIFACT_SETS[0]
            library = root / next(iter(native_set))
            header = root / DESKTOP_NETWORK_HEADER
            library.parent.mkdir(parents=True)
            library.write_bytes(b"network library")
            with self.assertRaisesRegex(ValueError, "incomplete"):
                desktop_network_artifact_hashes(root)

            for artifact in native_set:
                path = root / artifact
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b"network library")
            header.parent.mkdir(parents=True)
            header.write_bytes(b"network header")
            self.assertEqual(
                {
                    **{
                        artifact: hashlib.sha256(b"network library").hexdigest()
                        for artifact in native_set
                    },
                    DESKTOP_NETWORK_HEADER: hashlib.sha256(
                        b"network header"
                    ).hexdigest(),
                },
                desktop_network_artifact_hashes(root),
            )

    def test_release_network_artifact_sets_match_the_compiler_contract(self):
        source = (ROOT / "apps/stasis/src/toolchain_cli.rs").read_text(encoding="utf-8")

        def paths_in_constant(name, prefix):
            start = source.index(f"const {name}:")
            end = source.index("];", start)
            return set(re.findall(r'"(' + prefix + r'/[^"\n]+)"', source[start:end]))

        desktop = set().union(*DESKTOP_NETWORK_ARTIFACT_SETS) | {DESKTOP_NETWORK_HEADER}
        self.assertEqual(paths_in_constant("DESKTOP_NETWORK_ARTIFACTS", "desktop/network"), desktop)
        self.assertEqual(
            paths_in_constant("MOBILE_NETWORK_REQUIRED_ARTIFACTS", "mobile/network"),
            set(MOBILE_NETWORK_REQUIRED),
        )

    def test_desktop_network_shared_artifacts_require_exactly_one_target(self):
        for artifact_set in DESKTOP_NETWORK_ARTIFACT_SETS:
            with self.subTest(artifacts=artifact_set), tempfile.TemporaryDirectory() as temporary:
                root = pathlib.Path(temporary)
                header = root / DESKTOP_NETWORK_HEADER
                header.parent.mkdir(parents=True)
                header.write_bytes(b"header")
                with self.assertRaisesRegex(ValueError, "incomplete"):
                    desktop_network_artifact_hashes(root)
                for artifact in artifact_set:
                    native = root / artifact
                    native.parent.mkdir(parents=True, exist_ok=True)
                    native.write_bytes(b"native")
                self.assertEqual(
                    {**{artifact: hashlib.sha256(b"native").hexdigest()
                        for artifact in artifact_set},
                     DESKTOP_NETWORK_HEADER: hashlib.sha256(b"header").hexdigest()},
                    desktop_network_artifact_hashes(root),
                )
                other = next(iter(next(
                    candidate for candidate in DESKTOP_NETWORK_ARTIFACT_SETS
                    if candidate != artifact_set
                )))
                other_path = root / other
                other_path.parent.mkdir(parents=True, exist_ok=True)
                other_path.write_bytes(b"wrong target")
                with self.assertRaisesRegex(ValueError, "exactly one"):
                    desktop_network_artifact_hashes(root)
                other_path.unlink()
                (native.parent / "unexpected.bin").write_bytes(b"untracked payload")
                with self.assertRaisesRegex(ValueError, "unsupported"):
                    desktop_network_artifact_hashes(root)

    def test_mobile_network_shared_artifacts_are_hashed_and_exact(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            for relative in MOBILE_NETWORK_REQUIRED:
                path = root / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(relative.encode("utf-8"))
            expected = {
                relative: hashlib.sha256(relative.encode("utf-8")).hexdigest()
                for relative in MOBILE_NETWORK_REQUIRED
            }
            self.assertEqual(expected, mobile_network_artifact_hashes(root))
            unexpected = root / "mobile/network/android-arm64/untracked.a"
            unexpected.write_bytes(b"untracked")
            with self.assertRaisesRegex(ValueError, "unsupported"):
                mobile_network_artifact_hashes(root)

    def test_desktop_included_library_receipt_rejects_tampering(self):
        class Parser:
            @staticmethod
            def error(message):
                raise ValueError(message)

        with tempfile.TemporaryDirectory() as temporary:
            package = pathlib.Path(temporary) / "package"
            package.mkdir()
            library = package / "libstasis_network.so"
            library.write_bytes(b"shared library")
            receipt = {
                "stasis.network": {
                    "path": "libstasis_network.so",
                    "kind": "elf-shared-object",
                    "load_policy": "normal-platform-dependency",
                    "sha256": hashlib.sha256(b"shared library").hexdigest(),
                    "size_bytes": len(b"shared library"),
                    "source": "prebuilt-release",
                    "build_duration_ms": 0,
                    "catalog_release": "stasis.network@1.0.0",
                    "source_set_sha256": self.SOURCE_SET_SHA256,
                    "toolchain_sha256": self.TOOLCHAIN_SHA256,
                }
            }
            configuration = self.project_configuration("linux-x86_64", ("host",))
            verify_included_library_artifacts(Parser(), receipt, package, configuration)
            receipt["stasis.network"]["source_set_sha256"] = "0" * 64
            with self.assertRaisesRegex(ValueError, "authentication differs"):
                verify_included_library_artifacts(Parser(), receipt, package, configuration)
            receipt["stasis.network"]["source_set_sha256"] = self.SOURCE_SET_SHA256
            library.write_bytes(b"substituted")
            with self.assertRaisesRegex(ValueError, "size does not match|hash does not match"):
                verify_included_library_artifacts(Parser(), receipt, package, configuration)

    def test_network_guest_bundle_identity_rejects_corruption_and_missing_pairs(self):
        class Parser:
            @staticmethod
            def error(message):
                raise ValueError(message)

        with tempfile.TemporaryDirectory() as temporary:
            package = pathlib.Path(temporary)
            bundle = package / "network_guest.bundle"
            receipt = package / "network_guest.bundle.json"
            payload = b"SGB1 test payload"
            identity = {
                "format": "stasis.static_bundle.v1",
                "path": "network_guest.bundle",
                "length": len(payload),
                "sha256": hashlib.sha256(payload).hexdigest(),
            }
            verify_network_guest_bundles(Parser(), package)
            bundle.write_bytes(payload)
            with self.assertRaisesRegex(ValueError, "identity is missing"):
                verify_network_guest_bundles(Parser(), package)
            receipt.write_text(json.dumps(identity), encoding="utf-8")
            verify_network_guest_bundles(Parser(), package)
            bundle.write_bytes(b"X" + payload[1:])
            with self.assertRaisesRegex(ValueError, "hash mismatch"):
                verify_network_guest_bundles(Parser(), package)
            bundle.write_bytes(payload + b"X")
            with self.assertRaisesRegex(ValueError, "length mismatch"):
                verify_network_guest_bundles(Parser(), package)
            bundle.unlink()
            with self.assertRaisesRegex(ValueError, "bundle is missing"):
                verify_network_guest_bundles(Parser(), package)
            bundle.write_bytes(payload)
            for path in ("../network_guest.bundle", "/network_guest.bundle", "other.bundle"):
                identity["path"] = path
                receipt.write_text(json.dumps(identity), encoding="utf-8")
                with self.assertRaisesRegex(ValueError, "unsafe"):
                    verify_network_guest_bundles(Parser(), package)

    def test_asset_package_identity_binds_exact_manifest_bytes(self):
        class Parser:
            @staticmethod
            def error(message):
                raise ValueError(message)

        with tempfile.TemporaryDirectory() as temporary:
            package = pathlib.Path(temporary)
            (package / "assets").mkdir()
            manifest = b'{"schema":"stasis-assets","version":2,"assets":[]}'
            (package / "assets/manifest.json").write_bytes(manifest)
            identity = {
                "schema": "stasis.asset_package",
                "version": 1,
                "manifest_path": "assets/manifest.json",
                "manifest_sha256": hashlib.sha256(manifest).hexdigest(),
            }
            identity_path = package / "stasis_asset_package.json"
            identity_path.write_text(
                json.dumps(identity), encoding="utf-8"
            )
            verify_asset_package_identities(Parser(), package)
            identity_path.unlink()
            with self.assertRaisesRegex(ValueError, "identity is missing"):
                verify_asset_package_identities(Parser(), package)
            identity_path.write_text(json.dumps(identity), encoding="utf-8")
            (package / "assets/manifest.json").write_bytes(manifest + b"\n")
            with self.assertRaisesRegex(ValueError, "manifest hash mismatch"):
                verify_asset_package_identities(Parser(), package)

    def test_render_contract_version_reads_current_header_constant(self):
        self.assertEqual(8, render_contract_version(ROOT))

    def test_render_contract_version_rejects_missing_or_non_numeric_constant(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            runtime = root / "runtime"
            runtime.mkdir()
            header = runtime / "stasis_render_contract.h"
            header.write_text(
                "#define STASIS_RENDER_CURRENT_VERSION 6\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(ValueError, "missing STASIS_RENDER_VERSION"):
                render_contract_version(root)
            header.write_text(
                "#define STASIS_RENDER_VERSION 6\n",
                encoding="utf-8",
            )
            self.assertEqual(6, render_contract_version(root))
            header.write_text(
                "#define STASIS_RENDER_VERSION not_numeric\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(ValueError, "not a numeric alias"):
                render_contract_version(root)

    def test_audio_asset_decoder_is_part_of_release_provenance(self):
        self.assertIn("MINIMP3-LICENSE.txt", RUNTIME_FILES)
        self.assertIn("minimp3.h", RUNTIME_FILES)
        self.assertIn("minimp3_ex.h", RUNTIME_FILES)
        self.assertIn("stasis_audio_assets.c", RUNTIME_FILES)
        self.assertIn("stasis_audio_assets.h", RUNTIME_FILES)

    def test_mobile_preference_host_is_part_of_release_provenance(self):
        self.assertIn("stasis_platform_storage.c", RUNTIME_FILES)
        self.assertIn("stasis_platform_storage.h", RUNTIME_FILES)

    def test_thorvg_is_part_of_release_provenance(self):
        self.assertIn("stasis_svg.cpp", RUNTIME_FILES)
        self.assertIn("stasis_svg.h", RUNTIME_FILES)
        self.assertIn("third_party/thorvg", RUNTIME_DIRS)

    def test_thorvg_source_closure_is_wired_for_desktop_android_and_ios(self):
        thorvg = ROOT / "runtime/third_party/thorvg"
        cmake = (thorvg / "CMakeLists.txt").read_text(encoding="utf-8")
        sources = set(re.findall(r"^\s+(src/[^\s]+\.cpp)$", cmake, re.MULTILINE))
        self.assertGreater(len(sources), 30)
        for source in sources:
            self.assertTrue((thorvg / source).is_file(), source)

        runtime_cmake = (ROOT / "runtime/CMakeLists.txt").read_text(encoding="utf-8")
        graphics_sources = re.search(
            r"target_sources\(\$\{target\}\s+PRIVATE\s+([^)]*)\)", runtime_cmake
        )
        self.assertIsNotNone(graphics_sources)
        self.assertTrue({
            "stasis_graphics.c", "stasis_image_writer.c", "stasis_audio_assets.c",
            "stasis_platform_services.c", "stasis_svg.cpp",
        }.issubset(set(graphics_sources.group(1).split())))
        self.assertIn("stasis_thorvg", runtime_cmake)

        android_cmake = (
            ROOT / "mobile/android/app/src/main/cpp/CMakeLists.txt"
        ).read_text(encoding="utf-8")
        self.assertIn("runtime/stasis_svg.cpp", android_cmake)
        self.assertIn("runtime/third_party/thorvg", android_cmake)
        self.assertIn("stasis_thorvg", android_cmake)

        ios_project = (
            ROOT / "mobile/shells/ios/StasisMobile.xcodeproj/project.pbxproj"
        ).read_text(encoding="utf-8")
        self.assertIn("../runtime/stasis_svg.cpp", ios_project)
        for source in sources:
            self.assertIn(f"../runtime/third_party/thorvg/{source}", ios_project)

        self.assertFalse((ROOT / "runtime/nanosvg.h").exists())
        self.assertFalse((ROOT / "runtime/nanosvgrast.h").exists())

    def test_windows_dpi_manifest_is_part_of_release_provenance(self):
        self.assertIn("stasis_runner.manifest", RUNTIME_FILES)

    def test_image_writer_sources_are_part_of_release_provenance(self):
        self.assertIn("stasis_image_writer.c", RUNTIME_FILES)
        self.assertIn("stasis_image_writer.h", RUNTIME_FILES)

    def test_macos_retina_plist_is_part_of_release_provenance(self):
        self.assertIn("stasis_runner_macos.plist.in", RUNTIME_FILES)

    def test_canonical_runtime_files_close_over_quoted_local_includes(self):
        runtime = ROOT / "runtime"
        canonical_files = set(RUNTIME_FILES)
        canonical_directories = tuple(pathlib.PurePosixPath(path) for path in RUNTIME_DIRS)
        source_suffixes = {".c", ".cc", ".cpp", ".h", ".hpp"}

        for source_name in RUNTIME_FILES:
            source = runtime / source_name
            if source.suffix not in source_suffixes:
                continue
            includes = re.findall(
                r'^\s*#\s*include\s+"([^"]+)"',
                source.read_text(encoding="utf-8"),
                re.MULTILINE,
            )
            for include_name in includes:
                include_path = pathlib.PurePosixPath(include_name.replace("\\", "/"))
                direct = source.parent / pathlib.Path(*include_path.parts)
                candidates = [direct] if direct.is_file() else []
                if not candidates:
                    for directory in RUNTIME_DIRS:
                        subtree = runtime / directory
                        candidates.extend(
                            path
                            for path in subtree.rglob(include_path.name)
                            if pathlib.PurePosixPath(path.relative_to(subtree).as_posix()).as_posix().endswith(
                                include_path.as_posix()
                            )
                        )
                self.assertTrue(
                    candidates,
                    f'{source_name} quoted include "{include_name}" does not resolve inside the release runtime closure',
                )
                for candidate in candidates:
                    relative = pathlib.PurePosixPath(candidate.relative_to(runtime).as_posix())
                    self.assertTrue(
                        relative.as_posix() in canonical_files
                        or any(relative.is_relative_to(directory) for directory in canonical_directories),
                        f'{source_name} quoted include "{include_name}" resolves to uncatalogued runtime file {relative}',
                    )

    def test_mobile_runtime_closure_matches_release_provenance(self):
        toolchain = (ROOT / "apps/stasis/src/toolchain_cli.rs").read_text(encoding="utf-8")

        def rust_string_slice(name):
            match = re.search(
                rf"const {name}: &\[&str\]\s*=\s*&\[(.*?)\];",
                toolchain,
                re.DOTALL,
            )
            self.assertIsNotNone(match, name)
            return tuple(re.findall(r'"([^"]+)"', match.group(1)))

        self.assertEqual(RUNTIME_FILES, rust_string_slice("MOBILE_RUNTIME_FILES"))
        self.assertEqual(RUNTIME_DIRS, rust_string_slice("MOBILE_RUNTIME_DIRS"))

    def test_release_workflows_include_complete_knowledge_library(self):
        toolchain = (ROOT / "apps/stasis/src/toolchain_cli.rs").read_text(
            encoding="utf-8"
        )
        knowledge_match = re.search(
            r"const KNOWLEDGE_FILES: &\[&str\]\s*=\s*&\[(.*?)\];",
            toolchain,
            re.DOTALL,
        )
        self.assertIsNotNone(knowledge_match, "KNOWLEDGE_FILES")
        knowledge_files = tuple(re.findall(r'"([^"]+)"', knowledge_match.group(1)))
        self.assertTrue(knowledge_files)

        knowledge_root = ROOT / "docs/knowledge"
        for relative in knowledge_files:
            source = knowledge_root.joinpath(*pathlib.PurePosixPath(relative).parts)
            self.assertTrue(source.is_file(), relative)

        for workflow_name in (
            ".github/workflows/nightly-release.yml",
            ".github/workflows/bootstrap-artifacts.yml",
        ):
            workflow = (ROOT / workflow_name).read_text(encoding="utf-8")
            unix_copy = re.findall(
                r'^\s+cp -R docs/knowledge "\$\{out\}/docs/"\s*$',
                workflow,
                re.MULTILINE,
            )
            windows_copy = re.findall(
                r'^\s+Copy-Item docs/knowledge "\$out/docs/knowledge" -Recurse -Force\s*$',
                workflow,
                re.MULTILINE,
            )
            self.assertEqual(1, len(unix_copy), workflow_name)
            self.assertEqual(1, len(windows_copy), workflow_name)

    def test_release_workflows_assemble_every_provenance_runtime_file(self):
        for workflow_name in (
            ".github/workflows/nightly-release.yml",
            ".github/workflows/bootstrap-artifacts.yml",
        ):
            workflow = (ROOT / workflow_name).read_text(encoding="utf-8")
            unix_matches = re.findall(
                r'^\s+cp (?P<files>runtime/[^\n]+) "\$\{out\}/runtime/"\s*$',
                workflow,
                re.MULTILINE,
            )
            windows_matches = re.findall(
                r"^\s+@\((?P<files>[^\n]+)\) \| ForEach-Object \{ Copy-Item \"runtime/\$_\" \"\$out/runtime/\" -Force \}\s*$",
                workflow,
                re.MULTILINE,
            )
            self.assertEqual(1, len(unix_matches), workflow_name)
            self.assertEqual(1, len(windows_matches), workflow_name)

            unix_files = {pathlib.Path(path).name for path in unix_matches[0].split()}
            windows_files = set(re.findall(r"'([^']+)'", windows_matches[0]))
            self.assertEqual(set(RUNTIME_FILES), unix_files, workflow_name)
            self.assertEqual(set(RUNTIME_FILES), windows_files, workflow_name)
            self.assertIn("cp -R runtime/third_party", workflow)
            self.assertIn('Copy-Item "runtime/third_party"', workflow)

    def test_release_workflows_use_platform_smoke_executable(self):
        for workflow_name in (
            ".github/workflows/nightly-release.yml",
            ".github/workflows/bootstrap-artifacts.yml",
        ):
            workflow = (ROOT / workflow_name).read_text(encoding="utf-8")
            smoke_start = workflow.index("      - name: Smoke test bundled CLI (unix)")
            next_step = workflow.find("\n      - name:", smoke_start + 1)
            smoke_block = workflow[smoke_start:next_step if next_step != -1 else None]
            self.assertIn(
                'smoke_executable="./cli-smoke/build/ci_smoke"',
                smoke_block,
                workflow_name,
            )
            mac_executable = 'smoke_executable="./cli-smoke/build/ci_smoke.app/Contents/MacOS/ci_smoke"'
            if workflow_name.endswith("nightly-release.yml"):
                self.assertIn(mac_executable, smoke_block, workflow_name)
            else:
                self.assertNotIn(mac_executable, smoke_block, workflow_name)
            self.assertIn('"${smoke_executable}"', smoke_block, workflow_name)
            self.assertNotRegex(
                smoke_block,
                r"(?m)^\s+\./cli-smoke/build/ci_smoke\s*$",
                workflow_name,
            )

    def test_release_workflows_bound_graphical_smoke_processes(self):
        for workflow_name in (
            ".github/workflows/nightly-release.yml",
            ".github/workflows/bootstrap-artifacts.yml",
        ):
            workflow = (ROOT / workflow_name).read_text(encoding="utf-8")
            windows_start = workflow.index(
                "      - name: Smoke test bundled graphics runtime (windows)"
            )
            unix_start = workflow.index(
                "      - name: Smoke test bundled CLI (unix)"
            )
            windows_block = workflow[windows_start:unix_start]
            unix_end = workflow.find("\n      - name:", unix_start + 1)
            unix_block = workflow[unix_start:unix_end if unix_end != -1 else None]

            self.assertIn(
                'Start-Process -FilePath ".\\cli-smoke\\build\\ci_smoke.exe" -PassThru',
                windows_block,
                workflow_name,
            )
            self.assertIn("WaitForExit(5000)", windows_block, workflow_name)
            self.assertIn("$smokeProcess.ExitCode -ne 0", windows_block, workflow_name)
            self.assertIn("Stop-Process -Id $smokeProcess.Id -Force", windows_block, workflow_name)
            self.assertIn("$smokeProcess.WaitForExit()", windows_block, workflow_name)
            self.assertNotRegex(
                windows_block,
                r"(?m)^\s+\.\\cli-smoke\\build\\ci_smoke\.exe\s*$",
                workflow_name,
            )

            self.assertIn('smoke_driver=(python3)', unix_block, workflow_name)
            self.assertIn('smoke_driver=(xvfb-run -a python3)', unix_block, workflow_name)
            self.assertIn(
                '"${smoke_driver[@]}" - "${smoke_executable}" <<\'PY\'',
                unix_block,
                workflow_name,
            )
            self.assertIn("process = subprocess.Popen([sys.argv[1]])", unix_block, workflow_name)
            self.assertIn("process.wait(timeout=5)", unix_block, workflow_name)
            self.assertIn("if return_code != 0:", unix_block, workflow_name)
            self.assertIn("process.terminate()", unix_block, workflow_name)
            self.assertIn("process.kill()", unix_block, workflow_name)
            self.assertIn("process.wait()", unix_block, workflow_name)
            self.assertNotRegex(
                unix_block,
                r"(?m)^\s+\./cli-smoke/build/ci_smoke\s*$",
                workflow_name,
            )

    def test_linux_release_smokes_install_virtual_display(self):
        for workflow_name in (
            ".github/workflows/nightly-release.yml",
            ".github/workflows/bootstrap-artifacts.yml",
        ):
            workflow = (ROOT / workflow_name).read_text(encoding="utf-8")
            install_start = workflow.index(
                "      - name: Install SDL development packages (linux)"
            )
            next_step = workflow.index("\n      - name:", install_start + 1)
            install_block = workflow[install_start:next_step]
            self.assertRegex(install_block, r"\bxvfb\b", workflow_name)

    def test_desktop_package_provenance_calls_require_desktop_receipt(self):
        for workflow_name in (
            ".github/workflows/nightly-release.yml",
            ".github/workflows/bootstrap-artifacts.yml",
        ):
            workflow = (ROOT / workflow_name).read_text(encoding="utf-8")
            calls = [
                line for line in workflow.splitlines()
                if "verify_package_provenance.py" in line
                and "ci_smoke-desktop" in line
            ]
            self.assertTrue(calls, workflow_name)
            for call in calls:
                self.assertIn("--expect-desktop-package", call, workflow_name)
        network_call = next(
            line for line in (
                ROOT / ".github/workflows/nightly-release.yml"
            ).read_text(encoding="utf-8").splitlines()
            if "verify_package_provenance.py" in line
            and "network-desktop" in line
        )
        self.assertIn("--expect-desktop-package", network_call)

    def test_android_prebuilt_source_provenance_precedes_gradle_output(self):
        workflow = (ROOT / ".github/workflows/nightly-release.yml").read_text(
            encoding="utf-8"
        )
        start = workflow.index("for variant in offline host client legacy-v1-host legacy-v2-client; do")
        end = workflow.index("\n          done", start)
        block = workflow[start:end]
        self.assertLess(
            block.index("python3 tools/verify_package_provenance.py"),
            block.index('gradle -p "${root}/android" :app:assembleDebug'),
        )

    def test_bootstrap_packaged_runner_uses_linux_path_and_bounded_smoke(self):
        workflow = (ROOT / ".github/workflows/bootstrap-artifacts.yml").read_text(
            encoding="utf-8"
        )
        self.assertIn(
            'package_executable="./cli-smoke/dist/ci_smoke-desktop/ci_smoke"',
            workflow,
        )
        self.assertNotIn(
            'package_executable="./cli-smoke/dist/ci_smoke-desktop/'
            'ci_smoke.app/Contents/MacOS/ci_smoke"',
            workflow,
        )
        self.assertIn(
            'desktop_diagnostics="$("${smoke_driver[@]}" - "${package_executable}"',
            workflow,
        )
        self.assertIn("process.communicate(timeout=5)", workflow)
        self.assertIn("except subprocess.TimeoutExpired:", workflow)

    def test_windows_graphics_smoke_requires_monolithic_package_payload(self):
        for workflow_name in (
            ".github/workflows/nightly-release.yml",
            ".github/workflows/bootstrap-artifacts.yml",
        ):
            workflow = (ROOT / workflow_name).read_text(encoding="utf-8")
            windows_start = workflow.index(
                "      - name: Smoke test bundled graphics runtime (windows)"
            )
            unix_start = workflow.index(
                "      - name: Smoke test bundled CLI (unix)"
            )
            windows_block = workflow[windows_start:unix_start]

            self.assertRegex(
                windows_block,
                r'if \(-not \(Test-Path "[^"\n]+/app/stasis\.json"\)\) \{ throw "game package manifest missing" \}',
                workflow_name,
            )
            self.assertRegex(
                windows_block,
                r'if \(-not \(Test-Path "[^"\n]+/app/stasis_provenance\.json"\)\) \{ throw "game package provenance missing" \}',
                workflow_name,
            )
            self.assertRegex(
                windows_block,
                r'if \(Test-Path "[^"\n]+/app/ci_smoke\.dll"\) \{ throw "obsolete game package library present; monolithic Windows package must not contain app/ci_smoke\.dll" \}',
                workflow_name,
            )
            self.assertNotRegex(
                windows_block,
                r'if \(-not \(Test-Path "[^"\n]+/app/ci_smoke\.dll"\)\)',
                workflow_name,
            )

    def test_nightly_release_filters_top_level_regular_assets(self):
        workflow = (ROOT / ".github/workflows/nightly-release.yml").read_text(
            encoding="utf-8"
        )
        release_start = workflow.index("      - name: Create GitHub prerelease")
        release_block = workflow[release_start:]
        self.assertIn(
            "mapfile -d '' -t release_assets < <(find dist -maxdepth 1 -type f -print0 | sort -z)",
            release_block,
        )
        self.assertIn("if ((${#release_assets[@]} == 0)); then", release_block)
        self.assertIn(
            'echo "No regular release assets found directly under dist" >&2',
            release_block,
        )
        self.assertIn(
            'gh release create "${NIGHTLY_TAG}" "${release_assets[@]}"',
            release_block,
        )
        self.assertIn('--target "${GITHUB_SHA}"', release_block)
        self.assertNotRegex(
            release_block,
            r'gh release create .*dist/\*',
        )

    def test_package_verifier_detects_runtime_substitution(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            release = root / "release"
            package = root / "package"
            (release / "runtime").mkdir(parents=True)
            (package / "runtime").mkdir(parents=True)
            (release / "mobile/shells/common").mkdir(parents=True)
            (release / "mobile/shells/android").mkdir(parents=True)
            (package / "common").mkdir(parents=True)
            (package / "android").mkdir(parents=True)
            runtime = b"official renderer\n"
            expected = hashlib.sha256(runtime).hexdigest()
            common_shell = b"common\n"
            android_shell = (
                b"@STASIS_APP_NAME@ @STASIS_PACKAGE_ID@ "
                b"@STASIS_JNI_PACKAGE@ @STASIS_ANDROID_ORIENTATION@ "
                b"@STASIS_ANDROID_VERSION_CODE@ @STASIS_ANDROID_VERSION_NAME@\n"
                b"@STASIS_ANDROID_ABI@ @STASIS_NETWORK_ENABLED@ "
                b"@STASIS_NETWORK_CLIENT_ENABLED@\n"
                b"@STASIS_NETWORK_PERMISSION@"
                b"@STASIS_NETWORK_CLIENT_PERMISSION@\n"
                b"@STASIS_NETWORK_CLIENT_ALIAS@\n"
            )
            manifest = {
                "schema": "stasis.release_provenance.v1",
                "release_tag": "v1.0.0",
                "source_commit": "0123456789012345678901234567890123456789",
                "development_build": False,
                "dirty_state": False,
                "command_buffer": {"name": "gfx_cmd", "version": 8},
                "runtime_sources": {"runtime/stasis_graphics.c": expected},
                "mobile_shell_sources": {
                    "mobile/shells/common/main.c": hashlib.sha256(common_shell).hexdigest(),
                    "mobile/shells/android/main.c": hashlib.sha256(android_shell).hexdigest(),
                },
            }
            (release / "stasis_release_provenance.json").write_text(
                json.dumps(manifest), encoding="utf-8"
            )
            (package / "stasis_provenance.json").write_text(
                json.dumps(
                    manifest
                    | {
                        "project_configuration": self.project_configuration(
                            "android-arm64"
                        )
                    }
                ),
                encoding="utf-8",
            )
            (package / "runtime/stasis_graphics.c").write_bytes(runtime)
            (release / "mobile/shells/common/main.c").write_bytes(common_shell)
            (release / "mobile/shells/android/main.c").write_bytes(android_shell)
            (package / "common/main.c").write_bytes(common_shell)
            (package / "android/main.c").write_bytes(
                b"Demo App com.example.demo com_example_demo sensorPortrait 7 2.1.0\n"
                b"arm64-v8a 0 0\n\n\n"
            )
            (package / "stasis_mobile_package.json").write_text(
                json.dumps(
                    {
                        "schema": "stasis.mobile_package.v2",
                        "target": "android-arm64",
                        "name": "demo",
                        "app_name": "Demo App",
                        "package_id": "com.example.demo",
                        "android_orientation": "sensorPortrait",
                        "android_version_code": "7",
                        "android_version_name": "2.1.0",
                        "project_configuration": self.project_configuration("android-arm64"),
                    }
                ),
                encoding="utf-8",
            )
            (package / "common/stasis_package_provenance.h").write_bytes(
                ("#ifndef STASIS_PACKAGE_PROVENANCE_H\n"
                "#define STASIS_PACKAGE_PROVENANCE_H\n"
                '#define STASIS_PACKAGE_RELEASE_TAG "v1.0.0"\n'
                '#define STASIS_PACKAGE_SOURCE_COMMIT "0123456789012345678901234567890123456789"\n'
                '#define STASIS_PACKAGE_BUILD_LABEL "official release"\n'
                "#endif\n").encode("utf-8")
            )

            command = [
                sys.executable,
                str(VERIFY),
                "--release-root",
                str(release),
                "--package-root",
                str(package),
                "--expect-runtime-sources",
            ]
            self.assertEqual(subprocess.run(command, check=False).returncode, 0)
            network_client_receipt = {
                "schema": "stasis.mobile_package.v2",
                "target": "android-arm64",
                "name": "demo",
                "app_name": "Demo App",
                "package_id": "com.example.demo",
                "android_orientation": "sensorPortrait",
                "android_version_code": "7",
                "android_version_name": "2.1.0",
                "network_client": True,
                "network_artifact": {
                    "id": "stasis.network",
                    "path": "android/app/src/main/cpp/network/libstasis_network_v1.so",
                    "kind": "elf-shared-object",
                    "load_policy": "normal-platform-dependency",
                    "sha256": hashlib.sha256(b"library").hexdigest(),
                    "size_bytes": len(b"library"),
                    "source": "prebuilt-release",
                    "build_duration_ms": 0,
                    "catalog_release": "stasis.network@1.0.0",
                    "source_set_sha256": self.SOURCE_SET_SHA256,
                    "toolchain_sha256": self.TOOLCHAIN_SHA256,
                },
                "project_configuration": self.project_configuration(
                    "android-arm64", ("client",)
                ),
            }
            (package / "stasis_mobile_package.json").write_text(
                json.dumps(network_client_receipt), encoding="utf-8"
            )
            (package / "stasis_provenance.json").write_text(
                json.dumps(
                    manifest
                    | {"project_configuration": network_client_receipt["project_configuration"]}
                ),
                encoding="utf-8",
            )
            (package / "android/main.c").write_bytes(
                b"Demo App com.example.demo com_example_demo sensorPortrait 7 2.1.0\n"
                b"arm64-v8a 0 1\n"
                b'    <uses-permission android:name="android.permission.INTERNET" />\n'
                b'    <permission android:name="com.example.demo.permission.PROVISION_NETWORK_CLIENT" android:protectionLevel="signature" />\n'
                b'        <activity-alias android:name=".NetworkJoin" android:targetActivity=".MainActivity" android:exported="true" android:permission="com.example.demo.permission.PROVISION_NETWORK_CLIENT" />\n'
            )
            network = package / "android/app/src/main/cpp/network"
            (network / "include").mkdir(parents=True)
            (network / "libstasis_network_v1.so").write_bytes(b"library")
            (network / "include/stasis_network.h").write_bytes(b"header")
            self.assertEqual(subprocess.run(command, check=False).returncode, 0)
            network_client_receipt["network_client"] = False
            (package / "stasis_mobile_package.json").write_text(
                json.dumps(network_client_receipt), encoding="utf-8"
            )
            client_mismatch = subprocess.run(
                command, check=False, capture_output=True, text=True
            )
            self.assertNotEqual(client_mismatch.returncode, 0)
            self.assertIn(
                "offline mobile package unexpectedly contains a network artifact receipt",
                client_mismatch.stderr,
            )
            (package / "stasis_mobile_package.json").write_text(
                json.dumps(network_client_receipt | {"network_client": True}),
                encoding="utf-8",
            )
            legacy = dict(manifest)
            legacy["command_buffer"] = {"name": "gfx_cmd", "version": 4}
            (release / "stasis_release_provenance.json").write_text(
                json.dumps(legacy), encoding="utf-8"
            )
            (package / "stasis_provenance.json").write_text(
                json.dumps(
                    legacy
                    | {
                        "project_configuration": self.project_configuration(
                            "android-arm64"
                        )
                    }
                ),
            )
            legacy_failed = subprocess.run(command, check=False, capture_output=True, text=True)
            self.assertNotEqual(legacy_failed.returncode, 0)
            self.assertIn("expected current 8", legacy_failed.stderr)
            unsupported = dict(legacy)
            unsupported["command_buffer"] = {"name": "other_cmd", "version": 9}
            (release / "stasis_release_provenance.json").write_text(
                json.dumps(unsupported), encoding="utf-8"
            )
            (package / "stasis_provenance.json").write_text(
                json.dumps(
                    unsupported
                    | {
                        "project_configuration": self.project_configuration(
                            "android-arm64"
                        )
                    }
                ),
            )
            contract_failed = subprocess.run(
                command, check=False, capture_output=True, text=True
            )
            self.assertNotEqual(contract_failed.returncode, 0)
            self.assertIn("command_buffer family must be gfx_cmd", contract_failed.stderr)
            numeric_type = dict(manifest)
            numeric_type["command_buffer"] = {"name": "gfx_cmd", "version": 8.0}
            (release / "stasis_release_provenance.json").write_text(
                json.dumps(numeric_type), encoding="utf-8"
            )
            (package / "stasis_provenance.json").write_text(
                json.dumps(
                    numeric_type
                    | {
                        "project_configuration": self.project_configuration(
                            "android-arm64"
                        )
                    }
                ),
            )
            numeric_failed = subprocess.run(
                command, check=False, capture_output=True, text=True
            )
            self.assertNotEqual(numeric_failed.returncode, 0)
            self.assertIn("unsupported gfx_cmd command_buffer schema", numeric_failed.stderr)
            (release / "stasis_release_provenance.json").write_text(
                json.dumps(manifest), encoding="utf-8"
            )
            (package / "stasis_provenance.json").write_text(
                json.dumps(
                    manifest
                    | {
                        "project_configuration": self.project_configuration(
                            "android-arm64"
                        )
                    }
                ),
            )
            (package / "stasis_mobile_package.json").write_text(
                json.dumps(
                    {
                        "schema": "stasis.mobile_package.v2",
                        "target": "android-arm64",
                        "name": "demo",
                        "app_name": "Demo App",
                        "package_id": "com.example.demo",
                        "android_orientation": "sensorPortrait",
                        "android_version_code": "7",
                        "android_version_name": "2.1.0",
                        "project_configuration": self.project_configuration("android-arm64"),
                    }
                ),
                encoding="utf-8",
            )
            (package / "android/main.c").write_bytes(
                b"Demo App com.example.demo com_example_demo sensorPortrait 7 2.1.0\n"
                b"arm64-v8a 0 0\n\n\n"
            )
            (release / "mobile/shells/android/main.c").write_bytes(b"substituted shell\n")
            shell_failed = subprocess.run(command, check=False, capture_output=True, text=True)
            self.assertNotEqual(shell_failed.returncode, 0)
            self.assertIn("shell tree does not match", shell_failed.stderr)
            (release / "mobile/shells/android/main.c").write_bytes(android_shell)
            (package / "runtime/stasis_graphics.c").write_bytes(b"local worktree\n")
            failed = subprocess.run(command, check=False, capture_output=True, text=True)
            self.assertNotEqual(failed.returncode, 0)
            self.assertIn("packaged runtime hash mismatch", failed.stderr)
            (package / "runtime/stasis_graphics.c").write_bytes(runtime)
            (package / "android/untracked.java").write_text("class Untracked {}\n", encoding="utf-8")
            extra_failed = subprocess.run(command, check=False, capture_output=True, text=True)
            self.assertNotEqual(extra_failed.returncode, 0)
            self.assertIn("source tree differs", extra_failed.stderr)
            (package / "android/untracked.java").unlink()
            (package / "stasis_mobile_package.json").write_text(
                json.dumps({"target": "windows-arm64", "name": "demo"}), encoding="utf-8"
            )
            target_failed = subprocess.run(command, check=False, capture_output=True, text=True)
            self.assertNotEqual(target_failed.returncode, 0)
            self.assertIn("unsupported mobile package target", target_failed.stderr)


if __name__ == "__main__":
    unittest.main()

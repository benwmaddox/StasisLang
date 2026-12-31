from pathlib import Path
import json
import re
import shutil
import subprocess
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[2]


def read(path: str) -> str:
    return (ROOT / path).read_text(encoding="utf-8")


class AndroidEmulatorSeamContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.workflow = read(".github/workflows/android-device-seams.yml")
        cls.nightly_workflow = read(".github/workflows/nightly-release.yml")
        cls.nightly_validation_workflow = read(".github/workflows/nightly-validation.yml")
        cls.pr_workflow = read(".github/workflows/pr-ci.yml")
        cls.release_script = read("mobile/android/test_release_shell.ps1")
        cls.release_runner = read("tools/ci/run_android_release_shell_seam.py")
        cls.emulator_script = read("mobile/android/test_release_shell_emulator.ps1")
        cls.staged_android_workflow = read(
            ".github/workflows/staged-android-archive-acceptance.yml"
        )
        cls.staged_android_script = read(
            "tools/ci/run_staged_android_archive_acceptance.ps1"
        )
        cls.strategy = read("docs/integration_seam_testing_strategy.md")
        cls.checklist = read("docs/build_checklist.md")
        cls.android_readme = read("mobile/android/README.md")
        cls.touch_expectations = json.loads(
            read("samples/android_touch_seam/android_seam_expectations.json")
        )
        cls.asset_rejection_expectations = json.loads(
            read("samples/android_asset_rejection_seam/android_seam_expectations.json")
        )
        cls.workshop_script = read("mobile/android/test_render_emulator.ps1")
        cls.workshop_activity = read(
            "mobile/android/app/src/workshop/java/com/stasislang/workshop/MainActivity.java"
        )
        cls.surface_readiness = read(
            "mobile/android/app/src/main/java/com/stasislang/workshop/"
            "WorkshopRenderSurfaceReadiness.java"
        )
        cls.capture_manifest = json.loads(read("samples/render_parity/capture_manifest.json"))
        cls.preview_renderer = read(
            "mobile/android/app/src/main/java/com/stasislang/workshop/"
            "StasisPreviewRenderer.java"
        )
        cls.rust_bridge_script = read("mobile/android/build_rust_bridge.ps1")
        cls.provenance_script = read("mobile/android/rust_bridge_provenance.ps1")
        cls.mobile_main = read("mobile/shells/common/stasis_mobile_main.c")
        cls.main_activity = read(
            "mobile/shells/android/app/src/main/java/com/stasislang/game/MainActivity.java"
        )
        cls.android_assets_bridge = read(
            "mobile/shells/android/app/src/main/cpp/stasis_android_assets.c"
        )
        cls.generics_expectations = json.loads(
            read("samples/generics_collections/android_seam_expectations.json")
        )
        cls.generics_readme = read("samples/generics_collections/README.md")
        cls.numeric_text_expectations = json.loads(
            read("samples/android_numeric_text_seam/android_seam_expectations.json")
        )
        cls.numeric_text_sample = read("samples/android_numeric_text_seam/main.stasis")
        cls.shell_readme = read("mobile/shells/android/README.md")
        cls.workshop_resource_scope = read(
            "mobile/android/app/src/workshop/java/com/stasislang/workshop/"
            "WorkshopResourceScopeAcceptance.java"
        )

    def workflow_job_body(self, name: str) -> str:
        match = re.search(
            rf"(?ms)^  {re.escape(name)}:\n(?P<body>.*?)(?=^  [A-Za-z_][A-Za-z0-9_-]*:\n|\Z)",
            self.workflow,
        )
        self.assertIsNotNone(match, name)
        return match.group("body")

    def test_workflow_uses_hosted_x86_emulator(self):
        self.assertIn("runs-on: ubuntu-latest", self.workflow)
        self.assertNotIn("runs-on: macos-15", self.workflow)
        self.assertIn("reactivecircus/android-emulator-runner@a421e43855164a8197daf9d8d40fe71c6996bb0d", self.workflow)
        self.assertIn("api-level: 35", self.workflow)
        self.assertIn("arch: x86_64", self.workflow)
        self.assertIn("Enable KVM", self.workflow)
        self.assertIn("workflow_call:", self.workflow)
        self.assertIn("workflow_dispatch:", self.workflow)
        self.assertNotIn("pull_request:", self.workflow)
        self.assertIn('uses: actions/setup-python@5fda3b95a4ea91299a34e894583c3862153e4b97', self.workflow)
        self.assertIn('python-version: "3.12"', self.workflow)
        self.assertIn("group: android-emulator-seams-nightly", self.workflow)
        self.assertIn("cancel-in-progress: false", self.workflow)
        self.assertIn("uses: ./.github/workflows/android-device-seams.yml", self.nightly_workflow)
        self.assertIn(
            "needs: [detect, build, windows_signing, android_prebuilt_acceptance, vscode_extension, integration_seams, android_device_seams, performance_benchmarks, network_browser_acceptance, staged_archive_desktop_acceptance, staged_android_archive_acceptance, staged_ios_archive_acceptance]",
            self.nightly_workflow,
        )
        self.assertIn(
            "uses: ./.github/workflows/nightly-validation.yml",
            self.nightly_workflow,
        )
        self.assertNotIn("self-hosted", self.workflow)
        self.assertNotIn("runs-on: [self-hosted, Windows, android-device]", self.workflow)
        self.assertNotIn("ANDROID_SERIAL", self.workflow)

    def test_generics_sample_runs_in_emulator_with_bounded_digest_and_traps(self):
        expectations = self.generics_expectations
        self.assertEqual("ANDROID-GENERICS", expectations["test_id"])
        self.assertEqual(507, expectations["android_generics"]["digest"])
        self.assertEqual(-1430176193, expectations["android_generics"]["math_raw_digest"])
        self.assertEqual(
            {"low": -1, "high": 2},
            expectations["android_generics"]["bounds_indices"],
        )
        self.assertEqual("SIGILL", expectations["android_generics"]["bounds_signal"])
        self.assertEqual("digest_teal", expectations["regions"][0]["name"])
        self.assertIn('TestId = "ANDROID-GENERICS"', self.emulator_script)
        self.assertIn('Project = "samples/generics_collections"', self.emulator_script)
        self.assertIn("package_id", self.release_runner)
        self.assertIn("validate_android_generics_acceptance", self.release_runner)
        self.assertIn("validate_android_generics_bounds_trap", self.release_runner)
        self.assertIn("input_viewport = native_input_viewport(", self.release_runner)
        self.assertIn(
            "region_expectations = expectations_with_fitted_viewport(",
            self.release_runner,
        )
        self.assertIn('"process_exited": True', self.release_runner)
        self.assertIn('"-t",\n                "2000"', self.release_runner)
        self.assertIn('f"--pid={first_pid}"', self.release_runner)
        self.assertIn('"stasis.generics_bounds_index"', self.main_activity)
        self.assertIn('"ANDROID-GENERICS".equals(seamTestId)', self.main_activity)
        self.assertIn("nativeSetGenericsBoundsProbeIndex", self.android_assets_bridge)
        self.assertIn('strcmp(test_id, "ANDROID-GENERICS")', self.android_assets_bridge)
        self.assertIn("index != -1 && index != 2", self.android_assets_bridge)
        self.assertIn('"STASIS_ANDROID_GENERICS_BOUNDS_INDEX"', self.mobile_main)
        self.assertIn("seam_global(generics_collections_digest_value)", self.mobile_main)
        self.assertIn("seam_global(math_oracle_raw_digest_value)", self.mobile_main)
        self.assertIn("android-generics-collections-evidence", self.workflow)
        self.assertIn("x86_64 emulator", self.generics_readme)
        self.assertIn("ANDROID-GENERICS", self.shell_readme)

    def test_staged_generics_lane_uses_the_sample_fixture_from_each_archive_consumer(self):
        self.assertIn("[string]$GenericsExpectationsPath = \"\"", self.emulator_script)
        self.assertIn("$seam.Expectations = $GenericsExpectationsPath", self.emulator_script)
        self.assertIn(
            "-GenericsExpectationsPath $expectations",
            self.staged_android_script,
        )
        self.assertIn('Join-Path $project "android_seam_expectations.json"', self.staged_android_script)
        self.assertIn("STASIS_CLI_EXECUTABLE:", self.staged_android_workflow)
        self.assertIn("--target android-arm64", self.staged_android_workflow)
        self.assertIn(
            'tar -xf "$STASIS_ARTIFACT_FILE" -C target',
            self.staged_android_workflow,
        )
        self.assertIn(
            "--archive-root target/stasis-nightly-linux-x64",
            self.staged_android_workflow,
        )

    def test_staged_generics_uses_the_documented_temporary_android_test_signer(self):
        fingerprint = "f115a250a33dc3e49b3b7f939075f6db118ce95e139e8c2703c437b1b3f37cc0"
        self.assertIn("android_test_keystore_base64:", self.staged_android_workflow)
        self.assertIn("android_test_store_password:", self.staged_android_workflow)
        self.assertIn("android_test_key_password:", self.staged_android_workflow)
        self.assertIn("Materialize the documented Android test key in runner temp", self.staged_android_workflow)
        self.assertIn("tools/ci/materialize_android_test_signing.py", self.staged_android_workflow)
        self.assertIn("--init-script \"$STASIS_GRADLE_INIT_SCRIPT\"", self.staged_android_workflow)
        self.assertIn("--print-certs", self.staged_android_workflow)
        self.assertIn(f"--expected-sha256 \"$STASIS_EXPECTED_ANDROID_TEST_SIGNER_SHA256\"", self.staged_android_workflow)
        self.assertGreaterEqual(self.staged_android_workflow.count(fingerprint), 2)
        self.assertIn("Remove the temporary Android test keystore", self.staged_android_workflow)
        self.assertIn("if: always()", self.staged_android_workflow)
        self.assertIn("STASIS_ANDROID_TEST_KEY_PASSWORD", self.release_script)
        self.assertIn("Assert-AndroidTestSigner", self.release_script)
        self.assertIn('$evidenceRoot = Join-Path $artifactRoot "e"', self.release_script)
        self.assertIn(
            "New-Item -ItemType Directory -Force -Path $evidenceRoot | Out-Null",
            self.release_script,
        )
        self.assertLess(
            self.release_script.index(
                "New-Item -ItemType Directory -Force -Path $evidenceRoot | Out-Null"
            ),
            self.release_script.index("function Assert-AndroidTestSigner"),
        )
        self.assertIn('Set-Content -LiteralPath $EvidencePath', self.release_script)
        init_script = read("tools/ci/android_test_debug_signing.init.gradle")
        self.assertIn("androiddebugkey", init_script)
        self.assertIn("buildTypes.getByName('debug').signingConfig", init_script)
        nightly = self.nightly_workflow.split(
            "  staged_android_archive_acceptance:", 1
        )[1].split("  staged_ios_archive_acceptance:", 1)[0]
        for secret in (
            "STASIS_ANDROID_TEST_KEYSTORE_BASE64",
            "STASIS_ANDROID_TEST_STORE_PASSWORD",
            "STASIS_ANDROID_TEST_KEY_PASSWORD",
        ):
            self.assertIn(secret, nightly)

    def test_emulator_action_script_is_one_shell_command_with_loop_in_powershell_file(self):
        self.assertIn(
            "script: pwsh -NoProfile -File tools/ci/run_staged_android_archive_acceptance.ps1",
            self.staged_android_workflow,
        )
        script_lines = self.staged_android_workflow.split("script:", 1)[1].splitlines()
        command = next(line.strip() for line in script_lines if line.strip())
        self.assertEqual(command, "pwsh -NoProfile -File tools/ci/run_staged_android_archive_acceptance.ps1")
        self.assertIn('foreach ($consumer in @("bundled-generics", "generated-generics"))', self.staged_android_script)

    def test_staged_android_emulator_requires_hardware_kvm_and_valid_shell(self):
        def step_block(name):
            self.assertEqual(
                self.staged_android_workflow.count(f"      - name: {name}\n"), 1
            )
            pattern = (
                rf"(?ms)^      - name: {re.escape(name)}\n"
                r"(?P<body>.*?)(?=^      - (?:name|uses):|\Z)"
            )
            match = re.search(pattern, self.staged_android_workflow)
            self.assertIsNotNone(match, name)
            return match.group("body")

        sdk_install_name = "Install Android production package toolchain"
        kvm_name = "Enable and verify hardware KVM"
        materialize_name = "Materialize the documented Android test key in runner temp"
        emulator_name = "Run shipped Android packages on the x86_64 emulator"
        sdk_install_index = self.staged_android_workflow.index(
            f"      - name: {sdk_install_name}"
        )
        kvm_index = self.staged_android_workflow.index(f"      - name: {kvm_name}")
        materialize_index = self.staged_android_workflow.index(
            f"      - name: {materialize_name}"
        )
        emulator_index = self.staged_android_workflow.index(
            f"      - name: {emulator_name}"
        )
        self.assertLess(sdk_install_index, kvm_index)
        self.assertLess(kvm_index, materialize_index)
        self.assertLess(materialize_index, emulator_index)

        sdk_install = step_block(sdk_install_name)
        kvm = step_block(kvm_name)
        emulator = step_block(emulator_name)
        self.assertIn('sdkmanager "emulator"', sdk_install)
        self.assertIn("        shell: bash\n", kvm)
        for required in (
            "set -euo pipefail",
            'KERNEL=="kvm", GROUP="kvm", MODE="0666", OPTIONS+="static_node=kvm"',
            "udevadm control --reload-rules",
            "udevadm trigger --name-match=kvm",
            "udevadm settle --timeout=30",
            "udev_settle_status=$?",
            "KVM udev settle: failed",
            "stat --printf=",
            "id || echo",
            "command -v getfacl",
            "getfacl --absolute-names /dev/kvm",
            "if test -r /dev/kvm; then",
            "if test -w /dev/kvm; then",
            'emulator="${ANDROID_HOME:-}/emulator/emulator"',
            'if [[ ! -x "$emulator" ]]; then',
            'trap \'rm -f "$accel_output"\' EXIT',
            'if "$emulator" -accel-check >"$accel_output" 2>&1; then',
            'cat "$accel_output"',
            "grep -Eq '^KVM .* is installed and usable\\.?$'",
            '"$kvm_readable" -ne 1',
            '"$kvm_writable" -ne 1',
            '"$accel_status" -ne 0',
            '"$kvm_usable_report" -ne 1',
            '"$udev_settle_status" -ne 0',
            "KVM checks failed: udev_settle_exit=%s readable=%s writable=%s accel_exit=%s usable_report=%s",
        ):
            with self.subTest(required=required):
                self.assertIn(required, kvm)
        self.assertLess(kvm.index("if test -r /dev/kvm"), kvm.index('if "$emulator" -accel-check'))
        self.assertLess(kvm.index('if "$emulator" -accel-check'), kvm.index('"$kvm_readable" -ne 1'))
        self.assertIn("          disable-linux-hw-accel: false", emulator)
        self.assertIn("-accel on", emulator)
        for required in (
            "          api-level: 35",
            "          target: google_apis",
            "          arch: x86_64",
            "          profile: pixel_7",
            "          script: pwsh -NoProfile -File tools/ci/run_staged_android_archive_acceptance.ps1",
        ):
            with self.subTest(emulator_input=required):
                self.assertIn(required, emulator)

        bash = shutil.which("bash")
        if bash is None:
            candidate = Path(r"C:\Program Files\Git\bin\bash.exe")
            if candidate.is_file():
                bash = str(candidate)
        if bash is None:
            self.skipTest("bash is unavailable; workflow runner performs this syntax check")
        run_match = re.search(
            r"(?m)^        run: \|\n(?P<script>(?:^          [^\n]*\n)+)",
            kvm,
        )
        self.assertIsNotNone(run_match, "KVM script block")
        script = textwrap.dedent(run_match.group("script"))
        result = subprocess.run(
            [bash, "-n"],
            input=script,
            text=True,
            capture_output=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_generics_emulator_coverage_preserves_arm64_package_link_lane(self):
        self.assertIn(
            "--target android-arm64 --out dist/generics-android --development-build",
            self.nightly_validation_workflow,
        )
        self.assertIn("verify_android_native_library.py", self.nightly_validation_workflow)
        self.assertIn("mobile_aot_bundle_manifest.json", self.nightly_validation_workflow)

    def test_numeric_text_sample_uses_a_typed_bounded_actual_byte_receipt(self):
        expectations = self.numeric_text_expectations
        self.assertEqual("ANDROID-NUMERIC-TEXT", expectations["test_id"])
        self.assertEqual(4096, expectations["numeric_text"]["capacity"])
        self.assertGreaterEqual(len(expectations["numeric_text"]["cases"]), 90)
        self.assertEqual(
            list(range(1, len(expectations["numeric_text"]["cases"]) + 1)),
            [case["id"] for case in expectations["numeric_text"]["cases"]],
        )
        self.assertIn("global numeric_text_receipt: ascii[4096]", self.numeric_text_sample)
        self.assertIn('TestId = "ANDROID-NUMERIC-TEXT"', self.emulator_script)
        self.assertIn(
            'Project = "samples/android_numeric_text_seam"', self.emulator_script
        )
        self.assertIn("validate_android_numeric_text_acceptance", self.release_runner)
        self.assertIn(
            "bytes = stasis_state_array__numeric_text_receipt;",
            self.mobile_main,
        )
        self.assertIn("seam_global(numeric_text_receipt__length)", self.mobile_main)
        self.assertIn("seam_global(numeric_text_receipt__max_length)", self.mobile_main)
        self.assertIn(
            "seam_global(numeric_text_negative_zero_verified) != 1",
            self.mobile_main,
        )
        self.assertIn("1.0 / negative_zero < 0.0", self.numeric_text_sample)
        self.assertIn("function numeric_text_seed_keep(dst: ascii[]): void", self.numeric_text_sample)
        self.assertEqual(6, self.numeric_text_sample.count("numeric_text_seed_keep("))
        self.assertNotIn('copy(numeric_text_scratch, "keep")', self.numeric_text_sample)
        self.assertNotIn('copy(numeric_text_scratch, "score:")', self.numeric_text_sample)
        self.assertNotIn('copy(numeric_text_scratch, "42")', self.numeric_text_sample)
        self.assertNotIn('copy(numeric_text_i32_short, "keep")', self.numeric_text_sample)
        self.assertNotIn('copy(numeric_text_f32_short, "keep")', self.numeric_text_sample)
        for byte in (107, 101, 112, 115, 99, 111, 114, 58, 52, 50):
            self.assertIn(f"to_u8_trunc({byte})", self.numeric_text_sample)
        self.assertNotIn("(int32_t *)numeric_text_receipt", self.mobile_main)
        self.assertIn(
            "cp -R samples/android_numeric_text_seam/. \"$numeric_text_workspace/\"",
            self.nightly_validation_workflow,
        )
        self.assertIn(
            'cp -R src/stdlib "$numeric_text_workspace/vendor/stasis/src/stdlib"',
            self.nightly_validation_workflow,
        )
        self.assertIn(
            '--workspace "$numeric_text_workspace" package-mobile '
            "--target android-arm64 --out dist/numeric-text-android",
            self.nightly_validation_workflow,
        )
        self.assertIn(
            "target/numeric-text-android-native-link-evidence.json",
            self.nightly_validation_workflow,
        )

    def test_release_shell_builds_cli_with_a_verified_toolchain_fingerprint(self):
        fingerprint = self.release_script.index("tools/compute_toolchain_fingerprint.py")
        build = self.release_script.index("cargo build -p stasis")
        self.assertLess(fingerprint, build)
        self.assertIn("STASIS_BUILD_FINGERPRINT = $buildFingerprint", self.release_script)
        self.assertIn("STASIS_SOURCE_COMMIT = $sourceCommit", self.release_script)
        self.assertIn("STASIS_RELEASE_ID = $releaseId", self.release_script)
        self.assertIn("STASIS_RUNTIME_LIBRARY_PATH:", self.workflow)
        self.assertIn("Build matching host graphics runtime", self.workflow)
        self.assertIn("STASIS_BUILD_FINGERPRINT=\"$STASIS_BUILD_FINGERPRINT\"", self.workflow)
        self.assertIn("timeout-minutes: 15", self.workflow)

    def test_local_emulator_harness_establishes_and_reuses_matching_host_runtime(self):
        self.assertIn('"android-emulator-$sourceCommit"', self.emulator_script)
        self.assertIn("$env:STASIS_SOURCE_COMMIT = $sourceCommit", self.emulator_script)
        self.assertIn("$env:STASIS_BUILD_FINGERPRINT = $buildFingerprint", self.emulator_script)
        self.assertIn("if ($env:STASIS_RUNTIME_LIBRARY_PATH) {", self.emulator_script)
        self.assertIn("else {\n    if (-not $env:STASIS_SDL3_SOURCE", self.emulator_script)
        self.assertIn("Invoke-BoundedCMake $configureArguments", self.emulator_script)
        self.assertIn('"--target", "stasis_graphics", "--parallel", "2"', self.emulator_script)
        self.assertIn("HostRuntimeBuildTimeoutSeconds = 900", self.emulator_script)
        self.assertIn("$process.Kill($true)", self.emulator_script)
        self.assertIn("$runtimeBuildDirectory = Join-Path $repoRoot \"target/android-emulator-host-runtime\"", self.emulator_script)

    def test_full_platform_seams_live_in_unconditional_nightly_validation(self):
        self.assertNotIn("run_slow_seams", self.pr_workflow)
        self.assertNotIn("bootstrap-smoke-windows:", self.pr_workflow)
        self.assertNotIn("vscode-extension-e2e:", self.pr_workflow)
        self.assertNotIn("android-package-link:", self.pr_workflow)
        self.assertNotIn("pull_request:", self.nightly_validation_workflow)
        self.assertIn("workflow_dispatch:", self.nightly_validation_workflow)
        self.assertIn("workflow_call:", self.nightly_validation_workflow)
        self.assertNotIn("run_slow_seams", self.nightly_validation_workflow)

        full_lanes = (
            "pr-ci-browser-compiler",
            "pr-ci-cargo-stasis-test-harness",
            "pr-ci-cargo-stasis-provenance",
            "pr-ci-cargo-stasis-integration",
            "pr-ci-generics-cross-platform",
            "bootstrap-smoke-windows",
            "vscode-extension-e2e",
            "android-package-link",
        )
        summary = self.nightly_validation_workflow.split("  test:\n", 1)[1].split(
            "\n  pr-ci-preflight:", 1
        )[0]
        for lane in full_lanes:
            with self.subTest(lane=lane):
                self.assertRegex(summary, rf"(?m)^\s+- {lane}$")
                self.assertIn(f"needs.{lane}.result", summary)
        bootstrap = re.search(
            r"(?ms)^  bootstrap-smoke-windows:\n(.*?)(?=^  [A-Za-z0-9_-]+:\n|\Z)",
            self.nightly_validation_workflow,
        ).group(1)
        self.assertEqual(
            1,
            bootstrap.count(
                "run: python tools/cargo_cache.py run -- "
                "cargo test -p stasis_compiler -- --test-threads=1 --nocapture"
            ),
        )

    def test_workshop_benchmark_identity_tolerates_missing_console_avd_name(self):
        self.assertIn('Invoke-Adb @("emu", "avd", "name")', self.workshop_script)
        self.assertIn('getprop", "ro.boot.qemu.avd_name', self.workshop_script)
        self.assertIn('$observedAvd -ne $AvdName', self.workshop_script)

    def test_workshop_performance_sampling_is_explicit_and_acceptance_only(self):
        self.assertNotIn(
            "private final FramePerformanceSamples performanceSamples =",
            self.preview_renderer,
        )
        self.assertIn(
            "synchronized void startPerformanceSamplingForAcceptance()",
            self.preview_renderer,
        )
        self.assertIn(
            "performanceSamples = new FramePerformanceSamples(",
            self.preview_renderer,
        )
        self.assertIn(
            '"stasis_render_performance"', self.workshop_activity
        )
        self.assertIn("protected void onNewIntent(Intent intent)", self.workshop_activity)
        self.assertIn(
            "if (!BuildConfig.STASIS_RENDER_ACCEPTANCE || intent == null",
            self.workshop_activity,
        )
        self.assertIn(
            "queueEvent(renderer::startPerformanceSamplingForAcceptance)",
            self.workshop_activity,
        )
        self.assertIn(
            "renderer.isPerformanceSamplingForAcceptanceActive()",
            self.workshop_activity,
        )
        self.assertIn("postOnAnimation(this)", self.workshop_activity)
        self.assertIn(
            "postOnAnimation(performanceRenderPump)", self.workshop_activity
        )
        self.assertIn(
            "removeCallbacks(performanceRenderPump)", self.workshop_activity
        )
        self.assertIn("private volatile boolean reported", self.preview_renderer)

    def test_workshop_benchmarks_after_capture_with_one_retry(self):
        third_capture = self.workshop_script.index("$stableCaptures -ge 3")
        attempt_loop = self.workshop_script.index(
            "for ($attempt = 1; $attempt -le 2; $attempt += 1)"
        )
        trigger = self.workshop_script.index(
            '"stasis_render_performance", "true"', attempt_loop
        )
        self.assertLess(third_capture, attempt_loop)
        self.assertLess(attempt_loop, trigger)
        self.assertEqual(1, self.workshop_script.count("$attempt -le 2"))
        self.assertIn(
            '"$Name-performance-attempt-$attempt.log"', self.workshop_script
        )
        self.assertIn(
            '"--log", $attemptLog', self.workshop_script
        )
        self.assertIn(
            '$attemptReports[$reportCountBeforeAttempt]', self.workshop_script
        )
        self.assertIn(
            'render performance evidence failed after 2 attempts',
            self.workshop_script,
        )
        self.assertIn(
            '"--max-p50-ms", "$MaxRenderP50Millis"', self.workshop_script
        )
        self.assertIn(
            '"--max-p95-ms", "$MaxRenderP95Millis"', self.workshop_script
        )

    def test_nightly_grants_reusable_ci_read_permissions(self):
        workflow_permissions = self.nightly_workflow.split("jobs:", 1)[0]
        self.assertIn("  contents: read", workflow_permissions)
        self.assertNotIn("  contents: write", workflow_permissions)
        self.assertIn("  pull-requests: read", self.nightly_workflow)
        self.assertIn("  actions: read", self.nightly_workflow)
        release_job = self.nightly_workflow.split("  release:", 1)[1].split(
            "  no_changes:", 1
        )[0]
        self.assertIn("      contents: write", release_job)

    def test_workflow_supplies_build_inputs_and_uploads_each_seam(self):
        job_names = ("release-shell-seams", "workshop-seams")
        job_bodies = {name: self.workflow_job_body(name) for name in job_names}
        self.assertNotIn("generated-release-shell", self.workflow)
        self.assertNotIn("needs:", self.workflow)
        for body in job_bodies.values():
            self.assertEqual(1, body.count("runs-on: ubuntu-latest"))
            self.assertEqual(1, body.count("reactivecircus/android-emulator-runner@a421e43855164a8197daf9d8d40fe71c6996bb0d"))
            for setup in (
                "- name: Setup Gradle",
                "- name: Checkout SDL3",
                "- name: Checkout SDL3_image",
                "- name: Install Rust",
                "- name: Install Android Rust targets",
                "- name: Setup Python",
                "- name: Enable KVM",
            ):
                self.assertEqual(1, body.count(setup + "\n"), setup)
            self.assertIn('gradle-version: "8.9"', body)
            self.assertIn("ndk: 27.0.12077973", body)
            self.assertIn("cmake: 3.22.1", body)
            self.assertIn("api-level: 35", body)
            self.assertIn("target: google_apis", body)
            self.assertIn("arch: x86_64", body)
            self.assertIn('CARGO_BUILD_JOBS: "2"', body)
            self.assertIn("cores: 2", body)
            self.assertIn("8e37db5e797b6167f3a00d697d816a684bd259c7", body)
            self.assertIn("bec9134a26c7d0f31b36d6083c25296e04cabff5", body)
            self.assertIn(
                "rustup target add aarch64-linux-android x86_64-linux-android", body
            )
        self.assertEqual(2, self.workflow.count('CARGO_BUILD_JOBS: "2"'))
        self.assertEqual(2, self.workflow.count("cores: 2"))
        release_body = job_bodies["release-shell-seams"]
        workshop_body = job_bodies["workshop-seams"]
        self.assertIn("timeout-minutes: 75", workshop_body)
        self.assertIn("avd-name: Stasis_API_35", workshop_body)
        release_script = "pwsh -NoProfile -File ./mobile/android/test_release_shell_emulator.ps1"
        workshop_script = (
            "pwsh -NoProfile -File ./mobile/android/test_render_emulator.ps1 "
            "-Headless -AvdName Stasis_API_35 -StepTimeoutSeconds 1200 -TotalTimeoutSeconds 1500 "
            "-RenderTimeoutSeconds 90 "
            "-MaxRenderP50Millis 4.0 -MaxRenderP95Millis 14.0"
        )
        self.assertEqual(1, release_body.count(release_script))
        self.assertNotIn("test_render_emulator.ps1", release_body)
        self.assertEqual(1, workshop_body.count(workshop_script))
        self.assertEqual(1, self.workflow.count("-MaxRenderP50Millis 4.0"))
        self.assertEqual(1, self.workflow.count("-MaxRenderP95Millis 14.0"))
        self.assertNotIn("test_release_shell_emulator.ps1", workshop_body)
        release_artifacts = re.findall(r"(?m)^\s+name: (android-[^\s]+)$", release_body)
        workshop_artifacts = re.findall(r"(?m)^\s+name: (android-[^\s]+)$", workshop_body)
        self.assertEqual(
            sorted(
                (
                    "android-release-shell-seam",
                    "android-resource-restore-seam",
                    "android-touch-roundtrip-seam",
                    "android-orientation-metrics-seam",
                    "android-packaged-assets-seam",
                    "android-asset-rejection-seam",
                    "android-storage-persistence-seam",
                    "android-lifecycle-entry-failure-seam",
                    "android-generics-collections-evidence",
                )
            ),
            sorted(release_artifacts),
        )
        self.assertEqual(["android-workshop-it025-it032-seams"], workshop_artifacts)
        self.assertEqual(10, self.workflow.count("          name: android-"))
        self.assertEqual(10, self.workflow.count("        if: always()"))
        self.assertNotIn("\n      if: always()", self.workflow)

    def test_emulator_boot_timeout_kills_the_launched_process_tree(self):
        script = (ROOT / "mobile/android/start_emulator.ps1").read_text()
        self.assertIn("taskkill.exe /PID $emulatorProcess.Id /T /F", script)
        self.assertLess(
            script.index("taskkill.exe /PID $emulatorProcess.Id /T /F"),
            script.index('throw "Android emulator did not finish booting'),
        )

    def test_emulator_start_rejects_a_ready_serial_for_the_wrong_avd(self):
        script = read("mobile/android/start_emulator.ps1")
        self.assertIn('$adb -s $serial emu avd name', script)
        self.assertIn('getprop ro.boot.qemu.avd_name', script)
        self.assertIn('$observedAvd -ne $AvdName', script)
        self.assertIn("Use the matching AVD or another port.", script)
        self.assertLess(
            script.index("$observedAvd -ne $AvdName"),
            script.index('Write-Host "$AvdName is ready"'),
        )
        self.assertIn('"start-emulator"', self.workshop_script)
        self.assertIn('if ($runningBefore) {', self.workshop_script)
        self.assertIn('$adb -s $serial emu avd name', self.workshop_script)
        self.assertIn('getprop ro.boot.qemu.avd_name', self.workshop_script)
        workshop_identity_check = self.workshop_script.index('$observedAvd -ne $AvdName')
        workshop_reuse = self.workshop_script.index('Reusing ready Android emulator')
        workshop_start = self.workshop_script.index(
            'Invoke-BoundedScript (Join-Path $scriptRoot "start_emulator.ps1")'
        )
        self.assertLess(workshop_identity_check, workshop_reuse)
        self.assertLess(workshop_reuse, workshop_start)
        self.assertIn('elseif ($runningOnWindows) {', self.workshop_script)
        self.assertIn(
            'Workshop seam expects the platform runner to provide a ready Android emulator on non-Windows hosts.',
            self.workshop_script,
        )

    def test_release_wrapper_uses_platform_appropriate_tools_and_paths(self):
        self.assertIn('"adb$executableSuffix"', self.release_script)
        self.assertIn('"stasis$executableSuffix"', self.release_script)
        self.assertIn("$runningOnWindows", self.release_script)
        self.assertNotIn("$isWindows", self.release_script)
        self.assertIn("$runningOnWindows", self.emulator_script)
        self.assertNotIn("$isWindows", self.emulator_script)
        self.assertIn("[System.IO.Path]::Combine", self.release_script)
        self.assertNotIn('"platform-tools\\adb.exe"', self.release_script)
        self.assertNotIn('"android\\app\\build', self.release_script)

    def test_emulator_entrypoint_rejects_physical_targets_and_runs_all_seams(self):
        self.assertIn("Expected exactly one ready Android emulator", self.emulator_script)
        self.assertIn("^emulator-\\d+$", self.emulator_script)
        self.assertIn('"x86_64" -notin $abiList', self.emulator_script)
        self.assertIn("-Target android-x86_64", self.emulator_script)
        for project in (
            "samples/android_resource_restore_seam",
            "samples/android_aot_seam",
            "samples/android_touch_seam",
            "samples/android_orientation_seam",
            "samples/android_storage_seam",
        ):
            self.assertEqual(1, self.emulator_script.count(project))
        self.assertEqual(2, self.emulator_script.count("samples/android_packaged_assets_seam"))
        self.assertIn("samples/android_asset_rejection_seam/android_seam_expectations.json", self.emulator_script)
        for entry in ("main", "tick", "render"):
            self.assertIn(
                f"samples/android_lifecycle_failure_seam/{entry}",
                self.emulator_script,
            )
        self.assertIn("[int]$PerSeamTimeoutSeconds = 660", self.emulator_script)
        self.assertLess(6 * 660 + 900 + 3 * 360, 120 * 60)

    def test_gradle_resolvers_only_select_native_application_launchers(self):
        for name, script in (
            ("release shell", self.release_script),
            ("Workshop", self.workshop_script),
        ):
            resolver = re.search(
                r"(?ms)^function Resolve-Gradle \{(?P<body>.*?)^\}", script
            )
            self.assertIsNotNone(resolver, name)
            body = resolver.group("body")
            self.assertIn(
                '$gradleName = if ($runningOnWindows) { "gradle.bat" } else { "gradle" }',
                body,
                name,
            )
            self.assertRegex(
                body,
                r"Get-Command \$gradleName -CommandType Application -All .*?\|\s*"
                r"Where-Object \{ \[System\.IO\.Path\]::GetFileName\(\$_\.Source\) "
                r"-eq \$gradleName \}\s*\|\s*Select-Object -First 1",
                name,
            )
            self.assertNotRegex(body, r"Get-Command gradle(?:\.bat)?\b", name)
            self.assertIn(
                "if ($runningOnWindows -and $env:ChocolateyInstall)", body, name
            )

    def test_release_wrapper_defaults_to_all_seams_in_stable_order(self):
        self.assertIn('[string]$TestId = ""', self.emulator_script)
        self.assertIn('$selectedSeams = if ($ProjectPath)', self.emulator_script)
        self.assertIn('} elseif ($TestId) {', self.emulator_script)
        ordered_ids = [
            self.emulator_script.index(f'TestId = "{test_id}"')
            for test_id in ("IT-020", "IT-017", "IT-018", "IT-019", "IT-021", "IT-022", "IT-023", "IT-024")
        ]
        self.assertEqual(sorted(ordered_ids), ordered_ids)
        self.assertIn('} else {\n    $seams\n}', self.emulator_script)

    def test_workflow_dispatch_can_scope_it021_without_changing_workflow_call(self):
        self.assertIn("workflow_call:\n  workflow_dispatch:\n    inputs:", self.workflow)
        self.assertIn("release_shell_test_id:", self.workflow)
        self.assertIn('type: string', self.workflow)
        self.assertIn(
            'STASIS_RELEASE_SHELL_TEST_ID: ${{ inputs.release_shell_test_id }}',
            self.workflow,
        )
        self.assertIn(
            'test_release_shell_emulator.ps1 -TestId "$STASIS_RELEASE_SHELL_TEST_ID"',
            self.workflow,
        )
        self.assertNotIn(
            'test_release_shell_emulator.ps1 -TestId "$env:STASIS_RELEASE_SHELL_TEST_ID"',
            self.workflow,
        )
        self.assertNotIn(
            'test_release_shell_emulator.ps1 -TestId "${{ inputs.release_shell_test_id }}"',
            self.workflow,
        )
        self.assertIn('Where-Object { $_.TestId -eq $TestId }', self.emulator_script)
        self.assertIn('TestId = "IT-021"', self.emulator_script)
        self.assertIn('TestId = "IT-023"', self.emulator_script)
        self.assertEqual(3, self.emulator_script.count('TestId = "IT-024"'))

    def test_it021_audio_telemetry_waits_for_ready_handles_after_runtime_step(self):
        source = self.mobile_main
        initialize = source.index("int status = stasis_mobile_runtime_initialize")
        loop = source.index("while (status == STASIS_MOBILE_RUNTIME_OK)", initialize)
        initialization_block = source[initialize:loop]
        self.assertNotIn("collect_it021_audio_telemetry();", initialization_block)

        step = source.index("status = stasis_mobile_runtime_step();", loop)
        telemetry = source.index(
            "if (seam_it021_audio && !seam_it021_audio_collected", step
        )
        frame_marker = source.index(
            "if (seam_test_id != NULL && (frame == 1", telemetry
        )
        self.assertLess(step, telemetry)
        self.assertLess(telemetry, frame_marker)
        telemetry_block = source[telemetry:frame_marker]
        self.assertIn("seam_global(seam_audio_handle) > 0", telemetry_block)
        self.assertIn("seam_global(seam_voice_handle) > 0", telemetry_block)
        self.assertIn("collect_it021_audio_telemetry();", telemetry_block)
        self.assertIn("seam_it021_audio_collected = 1;", telemetry_block)
        self.assertEqual(1, source.count("collect_it021_audio_telemetry();"))

    def test_it024_entry_failure_contract_is_exact_and_grouped(self):
        expected = {
            "main": (41, [1, 0, 0]),
            "tick": (42, [1, 1, 0]),
            "render": (43, [1, 1, 1]),
        }
        for entry, (code, calls) in expected.items():
            fixture = read(f"samples/android_lifecycle_failure_seam/{entry}/main.stasis")
            expectations = json.loads(read(
                f"samples/android_lifecycle_failure_seam/{entry}/android_seam_expectations.json"
            ))
            failure = expectations["entry_failure"]
            self.assertEqual("IT-024", expectations["test_id"])
            self.assertEqual(entry, failure["entry"])
            self.assertEqual(code, failure["code"])
            self.assertEqual(calls, [
                failure["main_calls"], failure["tick_calls"], failure["render_calls"]
            ])
            self.assertIn(f"return {code};", fixture)
        render = read("samples/android_lifecycle_failure_seam/render/main.stasis")
        self.assertNotIn("begin_frame();", render)
        self.assertNotIn("end_frame();", render)
        self.assertIn('Output = "android_entry_failures/', self.emulator_script)
        self.assertIn("path: artifacts/android_entry_failures/*/e", self.workflow)
        for token in (
            '\\"event\\":\\"entry_failure\\"',
            'stasis_mobile_runtime_last_entry()',
            'stasis_mobile_wait_for_error_surface_quit();',
        ):
            self.assertIn(token, self.mobile_main)
        self.assertIn('if expectations.get("entry_failure") is not None:', self.release_runner)
        self.assertIn("validate_entry_failure_process_identity", self.release_runner)
        self.assertIn("validate_no_android_fatal_evidence", self.release_runner)

    def test_it023_storage_scope_and_lifecycle_contract(self):
        source = read("runtime/stasis_graphics.c")
        sample = read("samples/android_storage_seam/main.stasis")
        expectations = json.loads(
            read("samples/android_storage_seam/android_seam_expectations.json")
        )
        self.assertIn("#if defined(__ANDROID__)", source)
        self.assertIn('"%s%s/%s.%s"', source)
        self.assertIn('storage_save_i32("it023_target", "durable_value", 230023)', sample)
        self.assertIn('storage_save_i32("..", "escape", 9)', sample)
        self.assertEqual("IT-023", expectations["test_id"])
        self.assertEqual(230023, expectations["storage"]["exact_value"])
        self.assertIn("android-storage-persistence-seam", self.workflow)

    def test_release_wrapper_rejects_unknown_test_ids_before_execution(self):
        self.assertIn('$TestId -notin $validTestIds', self.emulator_script)
        self.assertIn('Unknown Android release-shell seam test ID', self.emulator_script)
        validation = self.emulator_script.index('$validTestIds =')
        first_execution = self.emulator_script.index('test_release_shell.ps1')
        self.assertLess(validation, first_execution)

    def test_packaged_assets_use_the_non_lifecycle_resource_pixel_oracle(self):
        self.assertIn('if expectations.get("resource_regions"):', self.release_runner)
        expectations = json.loads(
            read("samples/android_packaged_assets_seam/android_seam_expectations.json")
        )
        self.assertNotIn("lifecycle", expectations)
        self.assertGreater(len(expectations["resource_regions"]), 0)

    def test_it022_declares_all_controlled_rejection_variants(self):
        self.assertEqual(
            {
                "missing",
                "tampered",
                "traversal",
                "duplicate",
                "oversized",
                "malformed-manifest",
            },
            set(self.asset_rejection_expectations["variants"]),
        )
        self.assertIn("asset_rejection", self.release_runner)
        self.assertIn("native_rejection_before_game_runtime", self.release_runner)
        variant_copy = self.release_script.index("Copy-Item -LiteralPath $packageRoot")
        variant_build = self.release_script.index(":app:assembleDebug", variant_copy)
        self.assertLess(variant_copy, variant_build)
        self.assertIn("--asset-variant $variant", self.release_script)
        self.assertIn("one-byte bound override", read("mobile/shells/android/README.md"))

    def test_it022_pregraphics_rejection_logs_use_stable_android_tag(self):
        source = self.mobile_main
        helper_start = source.index("static void stasis_pregraphics_info_log")
        helper_end = source.index("#if defined(__APPLE__)", helper_start)
        helper = source[helper_start:helper_end]
        rejection_start = source.index("const char *asset_error")
        rejection_end = source.index(
            "return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;", rejection_start
        )
        rejection = source[rejection_start:rejection_end]
        rejection_with_return = source[
            rejection_start : rejection_end
            + len("return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;")
        ]
        marker_start = source.index("static void log_asset_rejection_marker")
        marker_end = source.index("#endif", marker_start)
        marker = source[marker_start:marker_end]

        self.assertIn("#include <android/log.h>", source)
        self.assertIn(
            '__android_log_vprint(ANDROID_LOG_INFO, "Stasis", format, args)',
            helper,
        )
        self.assertIn(
            "SDL_LogMessageV(SDL_LOG_CATEGORY_APPLICATION, SDL_LOG_PRIORITY_INFO, format, args)",
            helper,
        )
        self.assertIn("stasis_pregraphics_info_log(", rejection)
        self.assertIn(
            '"Stasis IT-022 asset verification rejected package: %s", asset_error',
            rejection,
        )
        self.assertIn("stasis_pregraphics_info_log(", marker)
        self.assertIn('\\\"event\\\":\\\"asset_rejected', marker)
        wait_start = source.index(
            "static void stasis_mobile_wait_for_error_surface_quit"
        )
        wait_end = source.index("#if defined(STASIS_ENABLE_SEAM_TESTS)", wait_start)
        wait_helper = source[wait_start:wait_end]
        self.assertIn("#if defined(__ANDROID__)", wait_helper)
        self.assertIn("SDL_InitSubSystem(SDL_INIT_EVENTS)", wait_helper)
        self.assertIn("SDL_Init(SDL_INIT_EVENTS)", wait_helper)
        self.assertLess(
            wait_helper.index("SDL_InitSubSystem(SDL_INIT_EVENTS)"),
            wait_helper.index("SDL_WaitEvent(&event)"),
        )
        self.assertIn("SDL_WaitEvent(&event)", wait_helper)
        self.assertIn("SDL_EVENT_QUIT", wait_helper)
        self.assertIn(
            "stasis_mobile_wait_for_error_surface_quit();", rejection_with_return
        )
        self.assertLess(
            rejection_with_return.index("stasis_mobile_wait_for_error_surface_quit();"),
            rejection_with_return.index("return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;"),
        )
        self.assertLess(
            source.index("stasis_pregraphics_info_log"),
            source.index("stasis_mobile_runtime_initialize"),
        )
        self.assertLess(
            wait_start,
            source.index("stasis_mobile_runtime_initialize"),
        )

    def test_runtime_error_accessibility_description_preserves_full_diagnostic(self):
        source = read(
            "mobile/shells/android/app/src/main/java/com/stasislang/game/MainActivity.java"
        )
        start = source.index("private void showRuntimeError")
        end = source.index("private static int debugColorForBudget", start)
        method = source[start:end]
        self.assertIn('String displayMessage = "Release runtime error\\n" + message;', method)
        self.assertIn("runtimeError.setText(displayMessage);", method)
        self.assertIn(
            'runtimeError.setContentDescription("Stasis runtime error\\n" + displayMessage);',
            method,
        )
        self.assertIn("runtimeError.announceForAccessibility(displayMessage);", method)

        update_start = source.index("private void updateRuntimeError")
        update_end = source.index("private void updateJoinUrl", update_start)
        update_method = source[update_start:update_end]
        self.assertIn(
            "message.equals(startupAssetVerificationDiagnostic)",
            update_method,
        )
        self.assertIn(
            '"Asset verification failed\\n" + startupAssetVerificationDiagnostic',
            update_method,
        )
        self.assertNotIn("endsWith", update_method)
        self.assertIn("showRuntimeError(message);", update_method)
        catch_start = source.index("} catch (Exception error)")
        catch_end = source.index("super.onCreate(state);", catch_start)
        self.assertIn(
            "startupAssetVerificationDiagnostic = diagnostic;",
            source[catch_start:catch_end],
        )

        runner_start = self.release_runner.index("asset_rejection =")
        runner_end = self.release_runner.index("return 0", runner_start)
        rejection_runner = self.release_runner[runner_start:runner_end]
        self.assertLess(
            rejection_runner.index("ensure_test_activity_foreground("),
            rejection_runner.index("capture_it022_error_overlay("),
        )
        self.assertLess(
            rejection_runner.index("capture_it022_error_overlay("),
            rejection_runner.index("validate_rejection_process_identity("),
        )
        self.assertIn('time.sleep(1.0)', rejection_runner)
        self.assertLess(
            rejection_runner.index('time.sleep(1.0)'),
            rejection_runner.index("validate_rejection_process_identity("),
        )
        self.assertIn('capture_path', rejection_runner)
        self.assertIn('"foreground_restored": foreground_restored', rejection_runner)
        self.assertIn(
            'ui_hierarchy_path = args.output / "ui-hierarchy.xml"', self.release_runner
        )
        self.assertIn(
            'evidence["artifacts"]["ui_hierarchy"] = str(ui_hierarchy_path)',
            rejection_runner,
        )
        artifacts_start = self.release_runner.index('"artifacts":')
        artifacts_end = self.release_runner.index('"install_policy":', artifacts_start)
        self.assertNotIn('"ui_hierarchy"', self.release_runner[artifacts_start:artifacts_end])

    def test_strategy_makes_emulator_the_readiness_gate(self):
        self.assertIn("hosted x86_64 emulator is the CI and readiness", self.strategy)
        self.assertRegex(
            self.strategy, r"Production Android\s+packaging remains ARM64"
        )
        for test_id in ("IT-017", "IT-018", "IT-019", "IT-021"):
            row = next(line for line in self.checklist.splitlines() if f"| {test_id} |" in line)
            self.assertTrue(row.endswith("| Emulator |"), row)

    def test_checklist_owns_integration_seam_catalog(self):
        catalog_ids = re.findall(r"^\| (IT-\d{3}) \|", self.checklist, re.MULTILINE)
        self.assertEqual([f"IT-{number:03}" for number in range(1, 33)], catalog_ids)
        self.assertNotRegex(self.strategy, r"(?m)^\| IT-\d{3} \|")
        self.assertIn(
            "build_checklist.md#integration-seam-rollout-order", self.strategy
        )
        self.assertIn("### Integration seam rollout order", self.checklist)

    def test_checklist_seams_have_status_and_evidence(self):
        rows = re.findall(r"^\| IT-\d{3} \|.*$", self.checklist, re.MULTILINE)
        self.assertEqual(32, len(rows))
        for row in rows:
            with self.subTest(task=row.split("|")[1].strip()):
                cells = [cell.strip() for cell in row.strip("|").split("|")]
                self.assertEqual(7, len(cells), "Expected status and evidence columns")
                self.assertIn(cells[4], ("Implemented", "In progress", "Planned"))
                links = re.findall(r"\]\(([^)#]+)(?:#[^)]*)?\)", cells[5])
                self.assertTrue(links, "Expected repository evidence link")
                for link in links:
                    self.assertTrue((ROOT / "docs" / link).exists(), link)

    def test_touch_drag_is_long_enough_for_hosted_emulator_sampling(self):
        inside_drag = next(
            gesture
            for gesture in self.touch_expectations["touch"]["gestures"]
            if gesture["name"] == "inside_drag"
        )
        self.assertGreaterEqual(inside_drag["duration_ms"], 2000)

    def test_workshop_it025_isolated_from_release_shells(self):
        self.assertIn("[int]$StepTimeoutSeconds = 300", self.workshop_script)
        self.assertIn("timeout-minutes: 75", self.workflow_job_body("workshop-seams"))
        self.assertIn("-StepTimeoutSeconds 1200 -TotalTimeoutSeconds 1500", self.workflow)
        self.assertIn('"${Phase}-timing.json"', self.workshop_script)
        self.assertIn("elapsed_seconds = $phaseElapsedSeconds", self.workshop_script)
        self.assertIn("timed_out = $timedOut", self.workshop_script)
        self.assertIn('"render-acceptance-timing.json"', self.workshop_script)
        self.assertIn("completed = $renderAcceptanceSucceeded", self.workshop_script)
        self.assertIn("after ${phaseElapsedSeconds}s", self.workshop_script)
        self.assertIn("1200 seconds per", self.android_readme)
        self.assertIn("1500 seconds for the full script", self.android_readme)
        self.assertIn("build-workshop-timing.json", self.android_readme)
        self.assertIn("1500-second", self.strategy)
        self.assertIn("1500 seconds", self.checklist)

    def test_workshop_rust_bridge_provenance_pins_utility_module_to_host(self):
        self.assertIn("Join-Path $PSHOME", self.provenance_script)
        self.assertIn("Microsoft.PowerShell.Utility\\Microsoft.PowerShell.Utility.psd1", self.provenance_script)
        self.assertIn("Import-Module $utilityModule -ErrorAction Stop", self.provenance_script)
        self.assertIn("Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256", self.provenance_script)

    def test_workshop_capture_uses_bounded_vertical_viewport_refinement(self):
        self.assertIn("--viewport-y-search-radius=32", self.workshop_script)
        self.assertEqual(1, self.workshop_script.count("--viewport-y-search-radius"))
        self.assertIn("--profile android_emulator", self.workshop_script)
        self.assertNotIn("--viewport-y-search-radius=0", self.workshop_script)
        self.assertNotIn("--viewport-y-search-radius=1080", self.workshop_script)
        self.assertNotIn("min_coverage", self.workshop_script)

    def test_workshop_it032_readiness_helpers_execute_bounded_terminal_cases(self):
        pwsh = shutil.which("pwsh")
        if not pwsh:
            self.skipTest("PowerShell is unavailable for executable readiness-helper checks")
        start = self.workshop_script.index("function Get-WorkshopIT032ReadinessState(")
        end = self.workshop_script.index("function Fit-LogicalViewport(", start)
        helpers = self.workshop_script[start:end]
        passed = json.dumps(
            {
                "schema": "stasis.workshop_soak.v1",
                "test_id": "IT-032",
                "event": "bounded_soak",
                "status": "passed",
                "frame_count": 300,
                "cleanup_receipt": {"status": "Restored"},
            },
            separators=(",", ":"),
        )
        failed = json.dumps(
            {
                "schema": "stasis.workshop_soak.v1",
                "test_id": "IT-032",
                "event": "bounded_soak",
                "status": "failed",
                "cleanup_receipt": {"status": "Restored"},
            },
            separators=(",", ":"),
        )
        script = f"""
$ErrorActionPreference = 'Stop'
{helpers}
function Assert-Throws([scriptblock]$Action, [string]$Expected) {{
    try {{ & $Action | Out-Null }} catch {{
        if ($_.Exception.Message -like "*$Expected*") {{ return }}
        throw
    }}
    throw "Expected an exception containing '$Expected'"
}}
$passed = '{passed}'
$failed = '{failed}'
$milestone = 'I Stasis Workshop IT-032 milestone: ' + $passed
if ((Get-WorkshopIT032ReadinessState @($milestone)) -ne 'pending') {{
    throw 'An IT-032 milestone was accepted as terminal readiness'
}}
Assert-Throws {{ Get-WorkshopIT032ReadinessState @('I Stasis Workshop IT-032: {{broken') }} 'malformed'
Assert-Throws {{ Get-WorkshopIT032ReadinessState @("I Stasis Workshop IT-032: $failed") }} 'reported failure'
Assert-Throws {{
    Get-WorkshopIT032ReadinessState @("I Stasis Workshop IT-032: $($passed.Replace('IT-032', 'IT-031'))")
}} 'unexpected schema or identity'
Assert-Throws {{
    Get-WorkshopIT032ReadinessState @("I Stasis Workshop IT-032: $($passed.Replace('Restored', 'failed'))")
}} 'restored cleanup'
$logState = [pscustomobject]@{{ Count = 0 }}
$readPid = {{ '4242' }}
$readLog = {{
    param($ProcessId)
    $logState.Count += 1
    if ($logState.Count -eq 1) {{ $milestone }} else {{ "I Stasis Workshop IT-032: $passed" }}
}}.GetNewClosure()
$ready = Wait-ForWorkshopIT032Readiness -TimeoutMilliseconds 500 -PollIntervalMilliseconds 1 `
    -ReadProcessId $readPid -ReadProcessLog $readLog
if ($ready.ProcessId -ne '4242' -or $logState.Count -ne 2) {{
    throw 'Readiness did not wait through a milestone for the terminal receipt'
}}
$probeState = @{{ NextProbeAt = [DateTime]::MinValue }}
$probes = [pscustomobject]@{{ Count = 0 }}
$probe = {{ if (Take-WorkshopSurfaceProbe $probeState) {{ $probes.Count += 1 }} }}.GetNewClosure()
& $probe
& $probe
if ($probes.Count -ne 1) {{ throw 'The readiness surface probe was not throttled across callback calls' }}
$pendingLog = {{ param($ProcessId) $milestone }}
Assert-Throws {{
    Wait-ForWorkshopIT032Readiness -TimeoutMilliseconds 35 -PollIntervalMilliseconds 3 `
        -ReadProcessId $readPid -ReadProcessLog $pendingLog
}} 'not observed'
$noPidState = [pscustomobject]@{{ LogCalls = 0 }}
$noPidLog = {{ param($ProcessId) $noPidState.LogCalls += 1; $passed }}.GetNewClosure()
Assert-Throws {{
    Wait-ForWorkshopIT032Readiness -TimeoutMilliseconds 35 -PollIntervalMilliseconds 3 `
        -ReadProcessId {{ '' }} -ReadProcessLog $noPidLog
}} 'not observed'
if ($noPidState.LogCalls -ne 0) {{ throw 'The log was read without a package process id' }}
'readiness helper cases passed'
"""
        result = subprocess.run(
            [pwsh, "-NoProfile", "-NonInteractive", "-Command", script],
            check=False,
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        self.assertIn("readiness helper cases passed", result.stdout)

    def test_workshop_lifecycle_video_start_is_platform_safe_and_preserves_contract(self):
        pwsh = shutil.which("pwsh")
        if not pwsh:
            self.skipTest("PowerShell is unavailable for executable lifecycle-video checks")
        start = self.workshop_script.index("function Start-PresentationLifecycleVideo(")
        end = self.workshop_script.index("function Invoke-VideoProbe(", start)
        helper = self.workshop_script[start:end]
        script = f"""
$ErrorActionPreference = 'Stop'
{helper}
$runningOnWindows = $false
$AvdName = 'Stasis_API_35'
$serial = 'emulator-5554'
$adb = '/android-sdk/platform-tools/adb'
$artifactRoot = Join-Path ([System.IO.Path]::GetTempPath()) 'stasis-lifecycle-video-contract'
$TotalTimeoutSeconds = 30
$script:expectedWindows = $false
$script:failStartProcess = $false
$script:adbCalls = [System.Collections.Generic.List[string]]::new()
$script:lastStart = $null
$script:fakeProcess = [pscustomobject]@{{ Id = 4242; HasExited = $false; ExitCode = 0 }}
$script:fakeProcess | Add-Member ScriptMethod Refresh {{}}
$script:fakeProcess | Add-Member ScriptMethod WaitForExit {{ param([int]$TimeoutMilliseconds) return $true }}
$script:fakeProcess | Add-Member ScriptMethod Kill {{}}
function Assert-In-Time([string]$Step) {{ }}
function Invoke-Adb([string[]]$Arguments) {{
    $joined = $Arguments -join ' '
    [void]$script:adbCalls.Add($joined)
    if ($joined -like '*cat /sdcard/Movies/stasis-present-only-*') {{ return '8123' }}
    return @()
}}
function Start-Process {{
    param(
        [string]$FilePath,
        [string]$ArgumentList,
        [switch]$PassThru,
        [string]$RedirectStandardOutput,
        [string]$RedirectStandardError,
        [string]$WindowStyle
    )
    if ($script:failStartProcess) {{ throw 'simulated process start failure' }}
    $hasWindowStyle = $PSBoundParameters.ContainsKey('WindowStyle')
    if ($FilePath -ne $script:adb -or -not $PassThru.IsPresent) {{
        throw 'lifecycle recorder lost its ADB path or returned-process contract'
    }}
    if ($script:expectedWindows -and (-not $hasWindowStyle -or $WindowStyle -ne 'Hidden')) {{
        throw 'Windows lifecycle recorder did not request a hidden process'
    }}
    if (-not $script:expectedWindows -and $hasWindowStyle) {{
        throw 'WindowStyle is unsupported on non-Windows PowerShell'
    }}
    if ($ArgumentList -notmatch '^-s emulator-5554 shell "screenrecord --size 720x1280 --time-limit 165 ') {{
        throw 'lifecycle recorder lost its quoted ADB screenrecord arguments'
    }}
    if ($RedirectStandardOutput -notmatch '-adb-stdout\\.log$' -or
        $RedirectStandardError -notmatch '-adb-stderr\\.log$') {{
        throw 'lifecycle recorder lost stdout/stderr capture paths'
    }}
    $script:lastStart = [pscustomobject]@{{
        FilePath = $FilePath
        ArgumentList = $ArgumentList
        RedirectStandardOutput = $RedirectStandardOutput
        RedirectStandardError = $RedirectStandardError
        WindowStyle = $WindowStyle
        HasWindowStyle = $hasWindowStyle
    }}
    return $script:fakeProcess
}}
foreach ($testWindows in @($false, $true)) {{
    $script:expectedWindows = [bool]$testWindows
    $runningOnWindows = $script:expectedWindows
    $script:lastStart = $null
    $session = Start-PresentationLifecycleVideo 'video-probe' 165
    if (-not $session.process -or $session.process.Id -ne 4242 -or
        $session.remote_pid -ne '8123' -or $session.record.host_adb_pid -ne 4242 -or
        $session.record.device_screenrecord_pid -ne 8123 -or
        $session.record.status -ne 'recording' -or
        $session.record.duration_limit_seconds -ne 165 -or
        $session.record.output_size -ne '720x1280') {{
        throw 'lifecycle video did not publish its owned host/device PIDs and readiness record'
    }}
    if ($session.adb_stdout -ne $script:lastStart.RedirectStandardOutput -or
        $session.adb_stderr -ne $script:lastStart.RedirectStandardError) {{
        throw 'lifecycle video session lost its redirected ADB logs'
    }}
}}
$script:expectedWindows = $false
$runningOnWindows = $false
$script:failStartProcess = $true
$script:adbCalls.Clear()
try {{
    Start-PresentationLifecycleVideo 'cleanup-probe' 100 | Out-Null
    throw 'expected a simulated host-process startup failure'
}} catch {{
    if ($_.Exception.Message -notlike '*host process could not start: simulated process start failure*') {{ throw }}
}}
$cleanupCalls = $script:adbCalls -join "`n"
if ($cleanupCalls -notmatch 'shell rm -f /sdcard/Movies/stasis-present-only-' -or
    $cleanupCalls -notmatch 'shell rmdir /sdcard/Movies/stasis-present-only-') {{
    throw 'lifecycle recorder startup failure did not clean up its remote video files'
}}
'lifecycle video process contract passed'
"""
        result = subprocess.run(
            [pwsh, "-NoProfile", "-NonInteractive", "-Command", script],
            check=False,
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        self.assertIn("lifecycle video process contract passed", result.stdout)

    def test_rotation_restore_retries_mismatch_but_rejects_stuck_setting(self):
        pwsh = shutil.which("pwsh")
        if not pwsh:
            self.skipTest("PowerShell is unavailable for rotation restoration checks")
        start = self.workshop_script.index("function Restore-AndroidRotationSetting(")
        end = self.workshop_script.index("function Assert-PresentationBaselineMatrix(", start)
        script = self.workshop_script[start:end] + r"""
$ErrorActionPreference = "Stop"
function Start-Sleep([int]$Milliseconds) { }
function Invoke-AdbQuiet([string[]]$Arguments) {
    if (($Arguments -join " ") -ne "shell settings put system $setting 1") { throw "bad write" }
    $script:writes++
}
function Invoke-Adb([string[]]$Arguments) {
    if (($Arguments -join " ") -ne "shell settings get system $setting") { throw "bad read" }
    if ($writes -lt $ready) { return "0" }
    return "1"
}
$setting = "accelerometer_rotation"
$writes = 0
$ready = 2
Restore-AndroidRotationSetting $setting "1"
if ($writes -ne 2) { throw "expected exactly one retry" }
$setting = "user_rotation"
$writes = 0
$ready = 99
try {
    Restore-AndroidRotationSetting $setting "1"
    throw "accepted stuck setting"
} catch {
    if ($writes -ne 5 -or $_.Exception.Message -notlike "user_rotation restored as 0*") { throw }
}
Write-Output "rotation checks passed"
"""
        result = subprocess.run(
            [pwsh, "-NoProfile", "-NonInteractive", "-Command", script],
            capture_output=True, text=True, timeout=15,
        )
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        self.assertIn("rotation checks passed", result.stdout)

    def test_resize_receipt_waits_for_later_exact_settled_surface(self):
        pwsh = shutil.which("pwsh")
        if not pwsh:
            self.skipTest("PowerShell is unavailable for executable resize-helper checks")
        start = self.workshop_script.index(
            "function Resolve-PresentationBaselineResizeReceipt("
        )
        end = self.workshop_script.index(
            "function Assert-PresentationBaselineMatrix(", start
        )
        helper = self.workshop_script[start:end]
        script = f"""
$ErrorActionPreference = 'Stop'
$RenderTimeoutSeconds = 45
$script:waitCalls = 0
function Read-SurfaceBounds {{ param($Description, $XmlPath, $Package) @(0, 102, 810, 1635) }}
function Wait-PresentationBaselineReceipt {{
    param($Package, $Predicate, $AfterReceiptCount, $TimeoutSeconds, $Description, $InitialProcessId)
    $script:waitCalls += 1
    if ($AfterReceiptCount -ne 8 -or $TimeoutSeconds -ne 45 -or
        $Description -ne 'later surface-reset receipt matching settled UI bounds' -or
        $InitialProcessId -ne '4098') {{
        throw 'settled receipt wait did not preserve the bounded continuation identity'
    }}
    $transient = [pscustomobject]@{{
        receipt_kind = 'renderer'; event = 'surface_reset_placeholder';
        surface_generation = 3; surface_size = @(810, 1601)
    }}
    $sameGeneration = [pscustomobject]@{{
        receipt_kind = 'renderer'; event = 'surface_reset_placeholder';
        surface_generation = 3; surface_size = @(810, 1635)
    }}
    $settled = [pscustomobject]@{{
        receipt_kind = 'renderer'; event = 'surface_reset_placeholder';
        surface_generation = 4; surface_size = @(810, 1635)
    }}
    if (& $Predicate $transient) {{ throw 'transient resize receipt matched settled bounds' }}
    if (& $Predicate $sameGeneration) {{ throw 'same-generation resize receipt matched settled bounds' }}
    if (-not (& $Predicate $settled)) {{ throw 'settled resize receipt did not match exact bounds' }}
    [pscustomobject]@{{ receipt = $settled; next_receipt_index = 9 }}
}}
{helper}
$firstReceipt = [pscustomobject]@{{
    receipt_kind = 'renderer'; event = 'surface_reset_placeholder';
    surface_generation = 3; surface_size = @(810, 1601)
}}
$first = [pscustomobject]@{{ receipt = $firstReceipt; next_receipt_index = 8 }}
$resolved = Resolve-PresentationBaselineResizeReceipt `
    'com.stasislang.workshop' 'preview' $first 'missing.xml' '4098'
if ($script:waitCalls -ne 1 -or $resolved.reset.receipt.surface_size[1] -ne 1635 -or
    $resolved.transient_receipt.surface_size[1] -ne 1601 -or
    ($resolved.settled_surface -join ',') -ne '0,102,810,1635') {{
    throw 'transient-to-settled resize resolution was not preserved'
}}
$script:waitCalls = 0
$matching = [pscustomobject]@{{
    receipt = [pscustomobject]@{{
        receipt_kind = 'renderer'; event = 'surface_reset_placeholder'; surface_size = @(810, 1635)
        surface_generation = 4
    }}
    next_receipt_index = 10
}}
$direct = Resolve-PresentationBaselineResizeReceipt `
    'com.stasislang.workshop' 'preview' $matching 'missing.xml' '4098'
if ($script:waitCalls -ne 0 -or $null -ne $direct.transient_receipt -or
    $direct.reset.next_receipt_index -ne 10) {{
    throw 'already-settled resize receipt did not return directly'
}}
'resize helper cases passed'
"""
        result = subprocess.run(
            [pwsh, "-NoProfile", "-NonInteractive", "-Command", script],
            check=False,
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        self.assertIn("resize helper cases passed", result.stdout)

    def test_background_barrier_separates_transition_receipts_from_quiescence(self):
        pwsh = shutil.which("pwsh")
        if not pwsh:
            self.skipTest("PowerShell is unavailable for executable background-helper checks")
        start = self.workshop_script.index("function Wait-ForPackageBackgrounded(")
        end = self.workshop_script.index(
            "function Assert-PresentationBaselineMatrix(", start
        )
        helpers = self.workshop_script[start:end]
        script = f"""
$ErrorActionPreference = 'Stop'
$script:activityCalls = 0
function Invoke-Adb {{
    param([string[]]$Arguments)
    $script:activityCalls += 1
    if ($script:activityCalls -eq 1) {{
        'mResumedActivity: ActivityRecord{{1 com.stasislang.workshop/.MainActivity}}'
    }} elseif ($script:activityCalls -eq 2) {{
        'mResumedActivity: null'
    }} else {{
        'mResumedActivity: ActivityRecord{{2 com.google.android.apps.nexuslauncher/.NexusLauncherActivity}}'
    }}
}}
{helpers}
$barrier = Wait-ForPackageBackgrounded 'com.stasislang.workshop' 5 1
if ($script:activityCalls -ne 3 -or
    $barrier.resumed_activity -notlike '*nexuslauncher*') {{
    throw 'background barrier did not wait for a different resumed activity'
}}
$transition = [pscustomobject]@{{
    receipt_kind = 'renderer'; event = 'accepted_snapshot_captured'
}}
$control = [pscustomobject]@{{ receipt_kind = 'control'; event = 'pause' }}
$quiet = [pscustomobject]@{{ receipts = @($transition, $control) }}
Assert-NoBackgroundPresentationReceipt $quiet 1
$late = [pscustomobject]@{{
    receipts = @($transition, [pscustomobject]@{{
        receipt_kind = 'renderer'; event = 'accepted_snapshot_captured'
    }})
}}
$failedClosed = $false
try {{
    Assert-NoBackgroundPresentationReceipt $late 1
}} catch {{
    if ($_.Exception.Message -like '*while Workshop was backgrounded*') {{
        $failedClosed = $true
    }} else {{
        throw
    }}
}}
if (-not $failedClosed) {{ throw 'post-barrier accepted frame was not rejected' }}
$failedClosed = $false
try {{
    Assert-NoBackgroundPresentationReceipt ([pscustomobject]@{{ receipts = @() }}) 1
}} catch {{
    if ($_.Exception.Message -like '*receipt stream shrank*') {{
        $failedClosed = $true
    }} else {{
        throw
    }}
}}
if (-not $failedClosed) {{ throw 'truncated receipt stream did not fail closed' }}
'background helper cases passed'
"""
        result = subprocess.run(
            [pwsh, "-NoProfile", "-NonInteractive", "-Command", script],
            check=False,
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        self.assertIn("background helper cases passed", result.stdout)

    def test_workshop_waits_for_terminal_soak_before_resolving_capture_viewport(self):
        readiness = self.workshop_script.index("Wait-ForWorkshopIT032Readiness `")
        viewport = self.workshop_script.index("$surface = Read-SurfaceBounds", readiness)
        self.assertLess(readiness, viewport)
        self.assertIn("StartupReadinessTimeoutSeconds = 90", self.workshop_script)
        self.assertIn("startup_readiness_timeout_seconds = $StartupReadinessTimeoutSeconds", self.workshop_script)
        self.assertIn("readiness_elapsed_seconds = $script:workshopReadinessElapsedSeconds", self.workshop_script)
        self.assertIn("capture_timeout_seconds = $RenderTimeoutSeconds", self.workshop_script)
        self.assertIn("capture_elapsed_seconds = $script:workshopCaptureElapsedSeconds", self.workshop_script)
        self.assertIn("render_timeout_seconds = $RenderTimeoutSeconds", self.workshop_script)
        self.assertIn('"{0}-attempt-{1:D3}-{2}.png"', self.workshop_script)
        self.assertIn('Destination $capture -Force', self.workshop_script)
        self.assertIn("Take-WorkshopSurfaceProbe $surfaceProbeState", self.workshop_script)

    def test_observed_workshop_surface_maps_to_exact_crop_on_dedicated_avd(self):
        app_window = (0, 136, 1080, 2337)
        surface = (
            app_window[0],
            app_window[1],
            app_window[2] - app_window[0],
            app_window[3] - app_window[1],
        )
        logical_width, logical_height = 640, 360
        width, height = surface[2], surface[3]
        if width * logical_height > height * logical_width:
            viewport_width = int(height * logical_width / logical_height + 0.5)
            viewport_left = surface[0] + (width - viewport_width) // 2
            viewport = (viewport_left, surface[1], viewport_width, height)
        else:
            viewport_height = int(width * logical_height / logical_width + 0.5)
            # Renderer y is bottom-origin and integer-divided; flip that fitted rect to screen top-origin.
            viewport_top = surface[1] + (height - viewport_height + 1) // 2
            viewport = (surface[0], viewport_top, width, viewport_height)
        # Preserve the failed run's floor-based diagnostic as a historical fixture.
        reported_height = width * logical_height // logical_width
        reported_top = surface[1] + (height - reported_height) // 2
        reported_pre_fix_viewport = (surface[0], reported_top, width, reported_height)
        self.assertEqual((0, 933, 1080, 607), reported_pre_fix_viewport)
        self.assertEqual((0, 933, 1080, 608), viewport)
        self.assertNotEqual(reported_pre_fix_viewport, viewport)
        self.assertIn("avd-name: Stasis_API_35", self.workflow)
        self.assertIn("-Headless -AvdName Stasis_API_35", self.workflow)
        self.assertIn(
            "$viewportHeight = [int][math]::Floor(($width * $logicalHeight / $logicalWidth) + 0.5)",
            self.workshop_script,
        )
        self.assertIn(
            "$viewportTop = $Surface[1] + [int][math]::Ceiling(($height - $viewportHeight) / 2.0)",
            self.workshop_script,
        )

        android_regions = self.capture_manifest["capture_profiles"]["android_emulator"]["regions"]
        atlas = next(region for region in android_regions if region["name"] == "atlas_canvas_sprite")
        self.assertEqual(0.40, atlas["min_coverage"])

    def test_workshop_waits_for_usable_surface_before_render_acceptance(self):
        activity = self.workshop_activity
        gate = activity.index("WorkshopRenderSurfaceReadiness.hasTimedOut")
        abi_acceptance = activity.index("WorkshopJniFrameAbiAcceptance.run")
        self.assertLess(gate, abi_acceptance)
        self.assertIn(
            "RENDER_ACCEPTANCE_SURFACE_READY_TIMEOUT_MS = 30_000L", activity
        )
        self.assertIn("renderAcceptanceSurfaceWaitStartedAtMillis", activity)
        self.assertIn("gamePreview.isAcceptanceSurfaceReady()", activity)
        self.assertIn("preview surface is not ready:", activity)
        self.assertIn("renderer.drawableWidth(), renderer.drawableHeight()", activity)
        self.assertIn("surface readiness timed out", activity.lower())
        self.assertIn("return width > 1 && height > 1;", self.surface_readiness)

    def test_workshop_collects_and_verifies_it029_identity_captures(self):
        for phase in (
            "project_a_first",
            "project_b_before_recreation",
            "project_b_after_recreation",
            "project_a_return",
        ):
            self.assertIn(phase, self.workshop_script)
        self.assertIn('"--it029-capture", $it029Capture', self.workshop_script)
        self.assertIn("/sdcard/Android/data/$Package/files/it029/$phase.png",
                      self.workshop_script)

    def test_workshop_it029_mutates_public_direct_text_and_fails_closed(self):
        source = self.workshop_resource_scope
        self.assertIn('draw_text(font, \\"direct parity\\"', source)
        self.assertIn('alpha ? "scope alpha!!" : "scope beta!!!"', source)
        self.assertIn("replaceRequiredOnce", source)
        self.assertIn("marker is missing", source)
        self.assertIn("marker is ambiguous", source)
        self.assertNotIn("directTextAssignments", source)
        self.assertNotIn("cmd_u8", source)

    def test_workshop_it029_customizes_assets_before_project_activation(self):
        method = self.workshop_resource_scope.split(
            "private static JSONObject activateCustomizeRender", 1
        )[1].split("private static void customize", 1)[0]
        self.assertLess(
            method.index("activity.materializeIt029Project(project);"),
            method.index("customize(project.root, identity);"),
        )
        self.assertLess(
            method.index("customize(project.root, identity);"),
            method.index("activity.activateProject(project)"),
        )

    def test_workshop_fatal_scan_delegates_only_valid_it031_case_records(self):
        self.assertIn("ConvertFrom-Json -ErrorAction Stop", self.workshop_script)
        self.assertIn('$case.test_id -eq "IT-031"', self.workshop_script)
        self.assertIn("$null -ne $case.native", self.workshop_script)
        self.assertIn("$null -ne $case.ui", self.workshop_script)
        self.assertIn("$markerIndex = $line.IndexOf($markerText)", self.workshop_script)
        self.assertIn("$line = $line.Remove($markerIndex, $markerText.Length)", self.workshop_script)
        self.assertIn("$fatalScanLog | Select-String -SimpleMatch $fatalPatterns", self.workshop_script)
        self.assertIn("Leave malformed case lines in the fatal scan", self.workshop_script)

    def test_workshop_fatal_scan_retains_ambient_prefix_before_case_record(self):
        self.assertIn('"Render resource error"', self.workshop_script)
        self.assertIn('"resource restore failed"', self.workshop_script)
        self.assertIn("Stasis Workshop IT-031 case:\\s+(\\{.*\\})\\s*$", self.workshop_script)
        self.assertIn("$line = $_", self.workshop_script)
        self.assertIn("$markerIndex = $line.IndexOf($markerText)", self.workshop_script)
        self.assertIn("$line = $line.Remove($markerIndex, $markerText.Length)", self.workshop_script)
        self.assertIn("$line\n    })", self.workshop_script)
        self.assertIn("[math]::Min($StepTimeoutSeconds, $remainingSeconds)", self.workshop_script)
        self.assertIn("verify_android_workshop_seam.py", self.workshop_script)
        self.assertIn('Join-Path (Join-Path (Join-Path $repoRoot "artifacts") "android_workshop_seam") "e"', self.workshop_script)
        self.assertIn('"start-emulator"', self.workshop_script)
        self.assertIn('GetMethod("Kill", [Type[]]@([bool]))', self.workshop_script)
        self.assertIn('$process.Kill()', self.workshop_script)
        self.assertIn('taskkill.exe /PID $process.Id /T /F', self.workshop_script)
        self.assertNotIn('"-SkipRustBridgeBuild"', self.workshop_script)
        for path_fragment in ("tools\\ci\\", "samples\\render_parity\\", "app\\build\\outputs\\apk\\", "artifacts\\android_workshop_seam\\"):
            self.assertNotIn(path_fragment, self.workshop_script)
        self.assertIn('"linux-x86_64"', self.rust_bridge_script)
        self.assertIn("cargo_cache.py", self.rust_bridge_script)
        self.assertIn("[System.IO.Path]::IsPathRooted", self.rust_bridge_script)
        self.assertNotIn('"app\\src\\workshop\\jniLibs\\$abi"', self.rust_bridge_script)
        self.assertNotIn('"$abi\\libstasis_android_bridge.so"', self.provenance_script)


if __name__ == "__main__":
    unittest.main()

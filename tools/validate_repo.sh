#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

signing_mode="${STASIS_SIGNING_MODE:-}"
signing_profile="${STASIS_SIGNING_PROFILE:-}"
if [[ "${OS:-}" == Windows_NT && "${signing_mode,,}" != production && "${signing_profile,,}" != production && -n "${STASIS_AOT_SIGN_TOOL:-}" ]]; then
  unset STASIS_AOT_SIGN_TOOL
  export STASIS_REQUIRE_SIGNED_EXECUTION=1
fi

PYTHON="$(command -v python3 || command -v python)"

if [[ -f "$HOME/.cargo/env" ]]; then
  source "$HOME/.cargo/env"
fi

if [[ "${OS:-}" == Windows_NT ]]; then
  if [[ "${STASIS_VALIDATE_REENTRY:-}" != 1 ]]; then
    bash_executable="$(cygpath -aw "${BASH:?Git Bash must provide BASH}")"
    validation_script="$(cygpath -aw "$ROOT/tools/validate_repo.sh")"
    exec "$PYTHON" tools/windows/prepare_validation.py --launch \
      --bash-exe "$bash_executable" --script "$validation_script"
  fi

  export RUSTUP_TOOLCHAIN="${STASIS_VALIDATE_RUSTUP_TOOLCHAIN:?MSVC Rust selection is missing}"
  case "${STASIS_VALIDATE_TARGET_MODE:-}" in
    set)
      export CARGO_BUILD_TARGET="${STASIS_VALIDATE_CARGO_BUILD_TARGET:?MSVC target selection is missing}"
      ;;
    unset)
      unset CARGO_BUILD_TARGET
      ;;
    *)
      printf 'Windows validation setup failed: MSVC target selection mode is missing or invalid.\n' >&2
      exit 2
      ;;
  esac
  msvc_bin="$(cygpath -u "${STASIS_VALIDATE_MSVC_BIN:?MSVC linker path is missing}")"
  export PATH="$msvc_bin:$PATH"
  "$PYTHON" tools/windows/prepare_validation.py --verify-reentry
fi

"$PYTHON" tools/ci/check_stasis_src_layout.py
"$PYTHON" tools/ci/check_action_versions.py
"$PYTHON" -m unittest tools.ci.test_action_versions
if command -v cc >/dev/null 2>&1; then
  mkdir -p target/audio-ring-test
  audio_test=target/audio-ring-test/stasis_audio_ring_test
  case "${OSTYPE:-}" in msys*|cygwin*|win32*) audio_test="${audio_test}.exe" ;; esac
  cc -std=c11 -Wall -Wextra -Werror -Iruntime \
    runtime/stasis_audio_ring.c runtime/tests/stasis_audio_ring_test.c \
    -o "$audio_test"
  "$PYTHON" tools/windows/stasis-rustc-wrapper.py --sign-artifact "$audio_test"
  "$audio_test"
fi
"$PYTHON" tools/ci/check_sdl3_migration.py
"$PYTHON" tools/ci/check_deterministic_live_simulation_roadmap.py
"$PYTHON" tools/ci/check_jit_generation_contract.py
"$PYTHON" tools/ci/check_runtime_abi_contract.py
"$PYTHON" tools/ci/check_host_runtime_contract.py
"$PYTHON" tools/ci/check_unsafe_boundaries.py
"$PYTHON" tools/ci/run_architecture_characterization.py --check
"$PYTHON" -m unittest tools.ci.test_run_architecture_characterization
"$PYTHON" tools/ci/run_architecture_characterization.py --run-fast
"$PYTHON" -m unittest tools.ci.test_jit_generation_contract
"$PYTHON" -m unittest tools.ci.test_deterministic_live_simulation_roadmap
"$PYTHON" -m unittest tools.ci.test_runtime_abi_contract
"$PYTHON" -m unittest tools.ci.test_host_runtime_contract
"$PYTHON" -m unittest tools.ci.test_cargo_cache
"$PYTHON" -m unittest tools.ci.test_windows_validation_environment
"$PYTHON" -m unittest tools.ci.test_run_workspace_tests
"$PYTHON" -m unittest tools.ci.test_pr_ci_cargo_policy
"$PYTHON" -m unittest tools.ci.test_unsafe_boundaries
"$PYTHON" -m unittest tools.ci.test_desktop_network_diagnostics
"$PYTHON" -m unittest tools.ci.test_android_local_play tools.ci.test_ios_local_play
"$PYTHON" -m unittest tools.ci.test_nightly_network_support
"$PYTHON" -m unittest tools.ci.test_build_android_runtime
"$PYTHON" -m unittest tools.ci.test_android_emulator_seams tools.ci.test_materialize_android_test_signing tools.ci.test_verify_android_test_signer
"$PYTHON" -m unittest tools.ci.test_qualify_staged_archive tools.ci.test_verify_staged_archive_receipts tools.ci.test_record_staged_archive_runtime tools.ci.test_collect_staged_archive_evidence
"$PYTHON" -m unittest tools.ci.test_nightly_freshness tools.ci.test_removed_ai_surface
"$PYTHON" -m unittest tools.ci.test_release_provenance
"$PYTHON" -m unittest tools.ci.test_audio_stream_native_acceptance
"$PYTHON" -m unittest tools.ci.test_local_toolchain_install
"$PYTHON" -m unittest tools.ci.test_sdl3_migration
"$PYTHON" -m unittest tools.ci.test_generate_sdl_scancodes
"$PYTHON" -m unittest tools.ci.test_windows_sign_runner
"$PYTHON" -m unittest tools.ci.test_windows_signing_policy
"$PYTHON" -m unittest tools.ci.test_windows_signing_trust
"$PYTHON" -m unittest tools.ci.test_windows_rustc_signing
"$PYTHON" tools/ci/test_android_project_baseline_policy.py
"$PYTHON" -m unittest tools.ci.test_verify_android_render_performance
"$PYTHON" -m unittest tools.ci.test_verify_render_parity
"$PYTHON" tools/ci/verify_render_parity.py
node --test runtime/web/tests/orientation_host_frame.test.mjs
node --test runtime/web/tests/viewport_fit.test.mjs
node --test runtime/web/tests/sys_memcpy_typed.test.mjs
node --test runtime/web/tests/asset_paths.test.mjs
node --test runtime/web/tests/audio_suspended_queue.test.mjs
node --test runtime/web/tests/ad_lifecycle_contract.test.mjs
node --test runtime/web/tests/network_mailbox_contract.test.mjs

set +e
# Keep the reporting-only compiler microbenchmark opt-in; correctness tests must run.
ignored_tests="$(rg -n -U --pcre2 '#\s*\[\s*(?!ignore\s*=\s*"representative timing report; run explicitly with --ignored"\s*\]\s*fn\s+hot_render_compiler_microbenchmark\s*\()(?:ignore\b|cfg_attr\s*\([^\]]*\bignore\b)' apps crates mobile tests -g '*.rs' 2>&1)"
ignored_status=$?
set -e
if [[ $ignored_status -eq 0 ]]; then
  printf 'Rust tests must run by default; move external smoke checks to examples:\n%s\n' "$ignored_tests" >&2
  exit 1
elif [[ $ignored_status -ne 1 ]]; then
  printf 'Failed to audit Rust ignore attributes:\n%s\n' "$ignored_tests" >&2
  exit "$ignored_status"
fi

"$PYTHON" tools/ci/run_workspace_tests.py

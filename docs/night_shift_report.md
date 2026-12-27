# Night Shift Report

## 2026-10-24 - Maddox #277 ordinary-shell Windows validation

The canonical `tools/validate_repo.sh` now prepares Windows validation when
started from ordinary Git Bash. A Python helper selects and verifies supported
Visual Studio 17/18 x64 VC tools and the installed Rust MSVC toolchain/target,
uses a temporary CMD bridge for `vcvars64`, and rechecks `cl.exe`, `link.exe`,
and Rust target state after Bash login. It preserves a valid explicit MSVC
toolchain, normalizes a GNU target against that toolchain, reports missing
components with install guidance, and leaves the non-Windows path unchanged.
Focused tests cover selection policy, environment paths with spaces, re-entry,
missing tools/targets, subprocess output and status, and the uppercase Windows
environment keys exposed by Git Bash. Contributor and Windows validation docs
describe the ordinary-shell workflow.

The first ordinary-shell full run stopped before workspace tests with exit 2
after 0.812 seconds: Git Bash exposed `SYSTEMROOT` and `WINDIR` in uppercase,
while the Python environment lookup was case-sensitive. The uppercase-key
regression failed before the fix and passed after matching environment names
case-insensitively; the focused environment suite passed 19/19. That first-run
failure is retained at
`D:/code/.automation-evidence/nightly-20261024-task277-final-canonical-r1-systemroot-fail.log`.

The final canonical run used an ordinary non-Developer shell with no external
Visual Studio, linker, Rust toolchain, target, or linker override preloaded.
It passed all checks with process exit 0 in 1,573.984 seconds. The four
feature-preserving workspace shards passed in 395.781 seconds (`workspace-core`),
377.000 seconds (`stasis-integrations`), 412.438 seconds
(`windows-game-launch`), and 167.015 seconds (`other-integrations`); each
reported `timed_out=false`. The full log is
`D:/code/.automation-evidence/nightly-20261024-task277-final-canonical.log`.

Fresh ordinary, presentation-poison, and audio runtime fixtures were built and
checked against source commit `cc2aa22e6bc9d1cd29627f2085a6ca6dcd99c52a`,
release `local-cc2aa22e6bc9`, and fingerprint
`b0b9cb5136bfa55a8787a70ad36aee3901eb94c121824eeaabbb7f8368085550`. The
first sandbox-started fixture build stalled during CMake glob checking; its
owned process tree was stopped and verified gone, then the same fresh build
completed on the host. The final fixture receipt records the build commands,
exported identities, and artifact hashes at
`D:/code/.automation-evidence/nightly-20261024-task277-runtime-fixture-receipt.json`.
Signing used the existing vault-backed ephemeral process fixture without
certificate-store mutation or secret output.

All six review personas are GREEN. Language Designer found no language change;
Compiler Architect and Code Expert approved the helper boundary, tests, and
canonical entrypoint wiring; Runtime Engineer confirmed post-login tool
verification and unchanged non-Windows behavior; Performance Expert found no
coverage reduction or tool installation; Human Advocate found the failed first
run, successful retry, fixture provenance, and shell requirements explicit.

Theory gained: a selected Rust MSVC target does not prove that Cargo and raw
linking will use the matching Visual Studio linker after shell startup. Git Bash
login can reorder `PATH`, so toolchain selection and compiler/linker verification
must run at the canonical process boundary and be checked again after login. An
adjacent GNU target override should normalize to the selected MSVC toolchain
without replacing a valid pinned MSVC version.

Good: tests-first environment fixtures caught the uppercase Git Bash environment
case that only appeared in the ordinary-shell integration path. Bad: the first
implementation assumed Windows environment names retained their conventional
capitalization when exposed to Python. Adjustment: compare environment keys
case-insensitively and keep the launcher regression tied to the real Git Bash
boundary; retain the initial failure and sandbox build stall as non-passing
evidence.

Visual evidence: not applicable; this change affects validation tooling and
headless test setup, with no user-visible graphical behavior.

## 2026-10-09 - Maddox #638 supervised live authority

Added an opt-in Windows supervisor mode that launches the existing Stasis CLI as
the live JIT authority and bridges bounded control, response, readiness, peer,
and capture channels without a hidden child process. The authority stages and
verifies a fresh network guest bundle, reserves its host before application
startup, and publishes readiness only after the live workspace and frame setup
are ready. Fixed-schema requests accept normal host input, pause/resume, one-tick
scheduling, captures, and quit; current viewport checks reject invalid input and
oversized captures before acknowledgement or native image scheduling. Requests,
pipe writes, capture evidence, peer receipts, and shared shutdown cleanup have
explicit bounds. Packaged supervision remains on its existing mode.

Added a separate real-game TTT fixture using four byte-identical modules pinned
to Maddox and Friends commit `cb43e41a2c0a9c1f1123365885f731a35184a351` with
hashes recorded in `tests/fixtures/network_supervision/live_ttt/provenance.json`.
The host uses ordinary pointer frames and the peer uses the authenticated native
`NetworkClient` protocol. The independent peer oracle verified the win, rematch,
draw, and catalog return across 20 exact snapshots and 43 numeric receipts.
Four retained 640x360 PNGs were inspected; they show the win, cleared rematch,
full draw, and catalog. Six additional process cases passed: unread supervisor
stdout, malformed JSONL, stdin EOF, idle timeout, peer exit, and authority exit.
Each failed nonzero within its bound and both recorded child processes were gone.

Validation through the frozen Windows/MSVC runtime launcher passed:

- `cargo test -p stasis_runner supervised_live::tests -- --test-threads=1` (5/5).
- `cargo test -p stasis supervised_ -- --test-threads=1` (5/5).
- `cargo test -p stasis_network --features supervision-cli --lib supervision:: -- --test-threads=1 --nocapture` (7/7).
- `cargo test -p stasis_network --test supervision -- --test-threads=1` (3/3).
- `cargo test -p stasis_network --test native_client -- --test-threads=1` (6/6).
- `cargo test -p stasis_dynload --features network --lib -- --test-threads=1` (88/88).

Fresh `stasis`, `stasis-network-supervise`, and `supervision_live_ttt_peer`
binaries were built with the same local validation identity. The end-to-end
`run_acceptance.ps1` passed the exact state, receipt, capture-hash/dimension,
aggregate-evidence-size, and bounded-child-cleanup oracles. `cargo fmt --all`
and `git diff --check` passed. The legacy packaged regression
`tools/ci/test_network_supervision.ps1` also passed with fresh CLI and matching
graphics runtime/runner artifacts (`NETWORK_SUPERVISION_ACCEPTANCE_OK`). The
cold Windows CI job now derives the commit identity and builds matching native
artifacts before running that source-checkout test.

Visual evidence: inspected the four retained PNGs from the successful live run;
the application rendered a red host win, an empty rematch board, the complete
red/blue draw, and the catalog. Also inspected
`D:/code/.automation-evidence/nightly-20261009/task638/live-acceptance/evidence/ttt-checkpoint-sequence.mp4`,
a 223-frame checkpoint sequence assembled from those four actual captures. It
marks win, rematch, draw, and catalog; it is not a continuous input recording.
The SDL dummy display means the PNGs are captured renderer output, not a visible
desktop window recording.

Theory gained: a scheduled step is only an acknowledgement that one tick was
queued; the peer's next authoritative snapshot is the evidence that host input
actually reached the game. Windows JSONL clients commonly use CRLF, so the
supervisor strips exactly the terminal CR while preserving embedded CR for the
strict DTO parser to reject.

## 2026-10-03

- Added a dispatch-only iOS Generics simulator workflow with fresh matching host runtime/compiler builds, ARM64 runner checks, fail-closed package provenance/evidence validation, and partial artifact upload.
- Updated the mobile packaging guide and added focused workflow policy coverage; the new lane remains outside PR and nightly required checks and does not claim physical-device qualification.
- Verification: 107 focused workflow/helper/Android seam, placement, network-policy, and action-version tests passed; action-version and SDL migration checks passed; YAML parse and git diff check passed. Hosted iOS dispatch remains pending infrastructure merge and registration on the default branch.
- Visual evidence: not applicable; no user-visible behavior changed.
- Theory gained: package linking is not simulator runtime evidence; the generated app must run the selected generics oracle on an ARM64 simulator, and every saved result must carry the dispatched source commit.

- Documented the public `SpriteRunWriter` frame contract and a compilable Rig2D-to-sprite attachment recipe with an explicit destination-local pivot.
- Added Rig2D to the knowledge index and linked its example from the graphics and assets guide.
- Verification: fresh current-branch CLI fixture `format --check` and `check`; `cargo fmt -- --check`; `generated_knowledge_examples_compile_and_test`; `git diff --check`.
- Visual evidence: not applicable.

### Maddox #786 integer bitwise operators

Implemented integer `&`, `^`, `|`, `~`, `<<`, and `>>` across frontend validation, HIR/data-flow, and JIT/AOT/Wasm lowering. Literal-only trees inherit an exact expected integer lane recursively; validation rejects non-integer operands, mismatched typed lanes, and out-of-range contextual literals. Shift counts are masked by the left lane width, signed `i32 >>` is arithmetic, unsigned `>>` is logical, and narrow results are normalized. Generic type scanning now keeps parenthesized shift operators inside values such as `Bits<(1 << 3)>`, while parsing the following declaration separately. Docs, VS Code operator scopes, and LSP diagnostics cover the same surface. A shared `.stasis` oracle probes runtime parameters across `i32`, `u8`, `u16`, and `u32`; the existing generics sample runs the same oracle without changing its 507 digest.

Validation so far: `python tools/cargo_cache.py run -- cargo test -p stasis_compiler -j1 --test bitwise_operators_jit_aot_wasm -- --test-threads=1` passed 4/4, including JIT, linked/signed Windows native AOT execution, Node no-import Wasm, the public shifted-generic JIT fixture, operand/range diagnostics, and unsupported compounds. `python tools/cargo_cache.py run -- cargo test -p stasis_lsp -j1 -- --test-threads=1` passed 36/36, including diagnostic clearing after a full-document change. VS Code `npm test` passed 16/16; Rust formatting and `git diff --check` passed. The full serial compiler library suite passed 920/920 under the initialized Windows linker. Fresh exact-feature-SHA packaged sample and Android/iOS runtime gates remain pending.

Visual evidence: not applicable (language semantics and editor token scopes; runtime behavior has executable parity oracles).

Theory gained: runtime-parameter callees keep expected operator cases dynamic, so each backend is checked against independent golden values rather than a frontend-folded result. Narrow-lane correctness also needs chained expressions that expose whether an intermediate result was normalized before the next shift.

Good: one runtime-parameter oracle feeds JIT, linked AOT, Wasm, and the sample, with independent golden results, contextual-lane failures, and generic value-application coverage.
Bad: the initial compound-assignment fixture required the wrong diagnostic phase; the public generic test also exposed a scanner bug where shift `>` inside parentheses was treated as a generic closer and swallowed the next global declaration.
Adjustment: assert the unsupported-assignment cause independent of phase, track nested parentheses while scanning generic values, and document the required parentheses around shift expressions in generic applications. Initialize the supported MSVC environment so native AOT links and executes.

## 2026-03-27

- Completed issue #263 by replacing the fixed OpenGL sprite atlas model with pageable atlas textures and reusable free-rect allocation in [runtime/stasis_graphics.c](/home/ben/StasisLang/runtime/stasis_graphics.c).
- Removed the fixed compile-time sprite table ceiling by growing sprite handles at runtime and honoring `STASIS_GFX_MAX_SPRITES`, while atlas page sizing now respects runtime GL limits and the atlas env var overrides.
- Added source-level regression checks in [apps/stasis/src/lib.rs](/home/ben/StasisLang/apps/stasis/src/lib.rs) for the two issue-critical guardrails: clamped sprite table growth and clearing reused atlas padding before mipmap regeneration.
- Documented the run outcome here after rebasing onto the existing remote `ned/issue-263` branch instead of overwriting earlier issue work.
- Verification: `tools/validate_repo.sh`
- Good: fetching and rebasing onto the already-populated bot branch preserved the earlier issue implementation and avoided another non-fast-forward failure.
- Bad: the first local pass started from `main` and only later discovered the remote issue branch already contained overlapping atlas work, which forced a rebase and report correction.
- Adjustment: when rerunning work on a reused Ned branch, fetch the remote issue branch before coding so the starting point matches the real handoff state.

## 2026-03-21

- Started the real Android AOT prerequisite slice for issue #254 instead of landing template-only scaffolding.
- Enabled Cranelift arm64 support in the workspace, added an explicit `AotTarget` config path, and taught the AOT backend to emit `aarch64-linux-android` ELF objects when that target is selected.
- Added Android bridge export coverage in `apps/stasis` so the runtime bridge now emits the fixed Android entry ABI symbols (`stasis_init`, `stasis_tick`, `stasis_render`, `stasis_on_input`) on the Android target path.
- Verification: `cargo test -p stasis_compiler aot_process_emits_android_arm64_elf_objects_when_target_is_configured -- --nocapture`, `cargo test -p stasis engine_bundle_runtime_bridge_source_includes_android_entry_exports -- --nocapture`, `tools/validate_repo.sh`
- Good: this slice stayed narrow but still proved the two core prerequisites in code and tests instead of only adding config plumbing.
- Bad: the first Android target compile failed because the workspace had only host-arch Cranelift enabled, so the target-selection code alone was not enough.
- Adjustment: whenever a new backend target is introduced, add one object-format test immediately so missing Cranelift feature flags surface before higher-level packaging work starts.

## 2026-03-19

- Refreshed PR #252 again after `main` advanced, merging the current branch tip into `chore/night-shift-workflow` and resolving the only conflict in `docs/night_shift_report.md`.
- Kept the reviewed `docs/night_shift_loop.md` branch-ownership wording intact, so the PR still preserves the runner-prepared branch instead of creating or switching branches locally.
- Verification: `tools/validate_repo.sh`
- Good: the follow-up refresh stayed isolated to report history, so the reviewed workflow change itself did not need to move again.
- Bad: GitHub still showed the PR as conflicting after the earlier refresh because `main` advanced again almost immediately.
- Adjustment: before closing a conflict-resolution pass, compare the live PR base SHA with the current remote `main` SHA so a second refresh is not missed.

## 2026-03-19

- Refreshed PR #252 by resolving the remaining merge conflicts against `main` without restoring the deleted repo-local Night Shift wrapper.
- Kept the branch-ownership wording in `docs/night_shift_loop.md` and aligned the related process docs so the PR branch now reflects the review fix on top of current `main`.
- Verification: `tools/validate_repo.sh`
- Good: the unresolved merge was confined to the same Night Shift process files already under review, so the refresh stayed narrow.
- Bad: the PR had already fixed the review comment, but the dirty merge state obscured that and kept the branch from moving forward.
- Adjustment: when a review thread is already resolved but the PR still shows `DIRTY`, check mergeability before assuming more content changes are needed.

## 2026-03-18

- Verified issue #250 against GitHub and the repo task list, and found the remaining work was repo-tracking cleanup rather than compiler code changes.
- Removed the stale open item from `docs/bugs.md` and recorded issue #250 as done so local workflow docs match the completed Rust compilation review task list.
- Verification: `tools/validate_repo.sh`
- Good: the issue scope was easy to resolve once the GitHub issue text and the repo task list were checked side by side.
- Bad: the repo still had an open tracking line for work that the task list already marked complete, which forced a second pass just to reconcile status.
- Adjustment: when a review task list item is completed, clear the matching `docs/bugs.md` or inbox-tracking entry in the same change so issue state does not drift from repo state.

## 2026-03-17

- Addressed PR #247 review feedback on preserve-mode branch safety in `tools/nightshift.sh`.
- `NIGHTSHIFT_BRANCH_MODE=preserve` now fails fast when `HEAD` is detached instead of continuing with an unattached commit path.
- Added `tools/ci/test_nightshift_preserve_mode.sh` and promoted it into the standard validation gate via `tools/validate_repo.sh`.
- Verification: `tools/ci/test_nightshift_preserve_mode.sh`, `tools/validate_repo.sh`
- Good: the launcher bug was easy to isolate once the shell regression ran inside a temporary git repo instead of the main workspace.
- Bad: inherited `NIGHTSHIFT_EXPECT_BRANCH` environment in the local shell initially masked the detached-HEAD path and made the first failing test less precise.
- Adjustment: clear inherited Night Shift environment variables in script-level regressions so each harness asserts one branch-management behavior at a time.

## 2026-03-16

- Prepared StasisLang for Night Shift style repo-local runs.
- Added process docs, validation script, and launcher script aligned with the existing Cargo and CI workflow.
- Verification: `tools/validate_repo.sh`
- Needs input from user: decide whether inbox-synced review feedback should map to `docs/bugs.md` only or also back-reference explicit checklist sections when both apply.
- Completed review Task 4 from `docs/reviews/rust-compilation-task-list-2026-03-10.md` by replacing AOT extern prefix heuristics with an explicit runtime export contract in `crates/stasis_compiler/src/backend/runtime_exports.rs`.
- Added regression coverage so fake `gfx_*` externs no longer resolve unless their symbol is explicitly exported, while existing runtime-shim and explicit-symbol extern cases still pass.
- Verification: `cargo test -p stasis_compiler aot_process_rejects_fake_runtime_prefix_extern_without_export_contract_entry -- --nocapture`, `cargo test -p stasis_compiler aot_process_accepts_known_runtime_shim_families -- --nocapture`, `cargo test -p stasis_compiler aot_process_prefers_known_runtime_extern_symbol_over_source_alias -- --nocapture`, `cargo test -p stasis_compiler aot_runtime_export_contract_requires_exact_symbol_matches -- --nocapture`, `tools/validate_repo.sh`
- Good: the failing case was easy to isolate because extern candidate resolution already sat behind one shared helper.
- Bad: the runtime export surface was implicit across `stasis_dynload` and compiler tests, so enumerating the real contract required source spelunking.
- Adjustment: keep runtime-callable export symbols in one compiler-owned table and add focused tests whenever a new export family is introduced.
- Completed review Task 5 from `docs/reviews/rust-compilation-task-list-2026-03-10.md` by adding `parity_corpus_covers_shared_lowering_shapes` in `crates/stasis_compiler/src/backend/aot.rs`.
- The new corpus covers extern calls, globals/collection access, control flow, struct-view field access, and string literal handling; it also captures AOT CLIF text and checks stable shape markers from the shared lowering path.
- Verification: `cargo test -p stasis_compiler parity_corpus_covers_shared_lowering_shapes -- --nocapture`, `cargo test -p stasis_compiler aot_engine_bundle_manifest_includes_string_literals -- --nocapture`, `cargo test -p stasis_compiler aot_process_prefers_known_runtime_extern_symbol_over_source_alias -- --nocapture`, `tools/validate_repo.sh`
- Good: writing the parity cases as one corpus made it easy to tighten IR-shape assertions after the first run exposed where helper calls actually appear.
- Bad: some CLIF expectations that looked obvious at first were wrong because collection and struct-view access lower through shared helper calls rather than inline load/store ops.
- Adjustment: keep future parity CLIF checks at the shared-lowering seam that is actually stable, and use behavior assertions for the rest instead of overfitting to incidental instruction placement.

## 2026-03-17

- Addressed PR #247 review feedback in `tools/nightshift.sh` by rejecting detached-HEAD preserve runs unless `NIGHTSHIFT_EXPECT_BRANCH` names a local branch whose tip matches `HEAD`, in which case the script now reattaches before continuing.
- Added `tools/test_nightshift.sh` and wired it into `tools/validate_repo.sh` so detached preserve-mode rejection and explicit reattach behavior stay covered.
- Verification: `tools/test_nightshift.sh`, `tools/validate_repo.sh`
- Good: the branch-mode logic sits in one small shell block, so the safety fix stayed narrow and easy to regression-test.
- Bad: the first implementation pass landed on the wrong local branch because the synced PR bug and the starting checkout did not match.
- Adjustment: when `docs/bugs.md` points to a specific PR, confirm the local checkout matches that PR head before editing and fast-forward it before the first validation run.

## 2026-03-18

- Updated the Night Shift process to treat GitHub issues, PR comments, and PR reviews as the only source of work selection.
- Repo-local docs now serve only as context and validation guidance; they no longer act as a competing task queue for Night Shift runs.
- Added a runner guard that stops when no selected GitHub item was provided, and kept the runner self-snapshot logic so editing `tools/nightshift.sh` during a run does not break the live process.
- Verification: `tools/test_nightshift.sh`
- Good: removing the split between GitHub-selected work and repo-local queue files makes the automation easier to reason about.
- Bad: standalone repo-local Night Shift runs are now intentionally narrower and require the inbox handoff to provide a selected item.
- Adjustment: keep repo-local docs focused on how to change and validate the repo, and keep work selection in GitHub.
- Removed the stale preparation step in `docs/night_shift_loop.md` that still told the executor to sync the default branch and create a fresh `nightshift/...` branch for issue-driven work.
- The loop contract now tells the executor to preserve the branch prepared by the central Ned inbox runner and to stop on branch/check-out mismatches instead of mutating local branch state.
- Verification: `tools/validate_repo.sh`
- Good: the review comment pointed to one concrete contract mismatch, so the fix stayed narrow and easy to verify.
- Bad: the loop doc still had one leftover instruction from the older repo-local runner model even after the ownership note moved branch setup to the inbox runner.
- Adjustment: when workflow ownership moves across systems, re-read the procedural checklist line by line and delete stale executor steps in the same change.

## 2026-03-24

- Completed issue #258 by adding a lookup CLI to `apps/stasis/src/main.rs` with `s|search`, `sig|signature`, and `def|definition` support plus `--entry` import-closure scope and `--file` single-file scope.
- Added parser-backed struct definition ranges in `crates/stasis_compiler/src/frontend/parser.rs` so definition lookups can print exact struct bodies without a second ad-hoc parser.
- Verification: `cargo test -p stasis parse_lookup -- --nocapture`, `cargo test -p stasis run_lookup_command -- --nocapture`, `cargo test -p stasis_compiler parses_top_level_struct_definition_ranges -- --nocapture`, `cargo run -p stasis -- sig tick --file samples/brickout_revenge/brickout_revenge.stasis`, `tools/validate_repo.sh`
- Good: keeping the lookup output parser-backed made the new command small and let the whole-directory search ignore invalid fixture files cleanly.
- Bad: the compiler parser exposed function ranges but not struct ranges, so exact struct-definition output needed a small parser extension before the CLI work could stay clean.
- Adjustment: when a new tooling feature needs source excerpts, expose precise ranges from the shared parser first instead of duplicating extraction logic in the CLI.

## 2026-07-18

- Completed Maddox #121 by adding deterministic TalkBack/keyboard traversal, visible focus treatment, keyboard and accessibility-action Paint editing, contrast-audited colors, configuration-retained Paint state, and compact/medium/expanded layouts that respond to font scale.
- Verification: `python tools/ci/check_android_shell.py`, `python tools/ci/check_stasis_src_layout.py`, `gradle :app:testWorkshopDebugUnitTest --no-daemon --max-workers=1`, `gradle :app:lintWorkshopDebug --no-daemon --max-workers=1`, `gradle :app:assembleWorkshopDebug --no-daemon --max-workers=1`, `git diff --check`.
- Good: pure layout/contrast policies made adaptive and accessibility decisions fast to test without an emulator.
- Bad: the first broad Cargo validation exhausted the host drive and hit a Windows PDB linker limit even though this slice changes only Android Java/resources.
- Adjustment: keep Android UI slices on the bounded Android/JVM/APK gates first, then attempt the full Cargo gate only with verified workspace capacity.

## 2026-08-01

- Maddox #180: introduced immutable compiler-owned `ProgramSnapshot` shared by JIT, AOT, runner-facing metadata, and app packaging. The snapshot is the canonical state-layout digest owner; target code pointers/object paths are non-semantic artifact mappings.
- Verification: ProgramSnapshot 14/14, state layout 5/5, JIT 178/178, compiler library 399/400 runnable plus 1 ignored with the Application Control-blocked case passing on isolated retry, Workshop 32/32, app compiler backend 84/84 plus 6 ignored benchmarks, Android bridge 48/48 plus 1 ignored, repository Python checks 29/29, workspace and release checks, Windows launch acceptance, Android JIT/AOT render acceptance, formatting, and diff checks. The 1,000-function selective-update benchmark improved from 202 ms to 27.560 ms p95 while emitting 2/1001 functions.
- Theory gained: one accepted semantic snapshot can safely outlive failed candidates because target artifacts are attached metadata, not an alternate source of program truth. Compiler-produced data-flow summaries are already immutable at index completion, so sharing their owner into snapshots preserves completeness while avoiding semantic-vector copies; an adjacent prediction is that other large immutable semantic tables can use the same ownership boundary.
- Good: moving the existing analysis cache behind the snapshot retained one-pass lowering data while the same compiler-owned records replaced app and Workshop reparsing; CI profiling then exposed and removed an unnecessary full data-flow copy.
- Bad: initial transaction boundaries missed prepared JIT delivery and AOT buffer rollback, and initial snapshot copies regressed selective compilation above its stop condition; staged candidates also failed to propagate custom analysis roots.
- Adjustment: every future snapshot consumer must test publication, post-mutation rejection, retained diagnostics, custom-root staged compilation, complete accepted semantic/artifact preservation, and the existing performance stop conditions.

## 2026-08-07

- Maddox #190: added one Git-common-directory-derived Cargo target for Codex/automation, child-scoped `CARGO_INCREMENTAL=0`, worktree/profile/incremental measurement, dry-run-first confined cleanup, and explicit CI/validation routing. The measured baseline was 46.72 GiB across 13 registered worktree targets; two concurrent Cargo checks safely shared the new target.
- Verification: cache policy 9/9; concurrent `stasis_assets` and `stasis_dynload` checks; toolchain CLI 21/21; JIT 17/17; Android bridge 51/51; portable policy/render tests 47/47; Windows launch 1/1; full workspace/all-target suite passed with one pre-existing ignored external-root test when the installed MSVC linker was explicit; Rust formatting and diff checks passed. Repository validation still reports two unchanged `origin/main` policy findings before Cargo: an unsafe boundary in `crates/stasis_ai/src/lib.rs` and the ignored external-root language-service test.
- Theory gained: build-cache identity belongs to the repository/toolchain/profile combination rather than a task branch; deriving the cache from Git's common directory preserves that identity across arbitrary linked-worktree locations. This predicts future automation entrypoints can share artifacts safely if they cross the same explicit wrapper boundary and retain Cargo's own locking.
- Good: real size measurement, two-worktree resolution, concurrent builds, and destructive-path tests made cache ownership and safety observable.
- Bad: the first implementation documented the wrapper but left the canonical validation script's Cargo phase outside it; cold validation also exposed hidden network and linker prerequisites.
- Adjustment: whenever automation policy changes an execution boundary, test every canonical entrypoint for that boundary and run one cold plus one concurrent representative build before publication.

- Added one SDL3-backed bounded PCM16 WAV mixer shared by desktop and mobile, with overlapping
  voice handles and Brickout-compatible music/effect helpers for loop, pause, stop, volume, and pan.
- Replaced the desktop JIT/AOT lifecycle-query stubs with optional calls into the same graphics
  runtime, and added release/mobile source inventory coverage so the mixer ships in generated
  archives and the iOS shell.
- Verification: focused JIT/AOT audio compiler tests; seven C runtime contract tests; mobile package
  and release-provenance tests; full pinned SDL runtime build; Windows AOT sample build and launch
  through SDL's dummy audio backend.
- Theory gained: audio samples and cursors are nondeterministic host resources while Stasis owns
  only opaque handles and deterministic decisions to play or adjust them. The successful AOT sample
  proves that this ownership boundary survives compilation, packaging, dynamic loading, decoding,
  and callback startup; an adjacent prediction is that a future streaming decoder can replace the
  asset source behind the same voice mixer without changing game state layouts.
- Good: the isolated executable test exposed three dev-tree blind spots—escaping imports, an invalid
  manifest shape, and a lifecycle stub—before the API reached a game.
- Bad: the first runtime-only contract passed even though the AOT host bridge still returned a fake
  unavailable result.
- Adjustment: every new runtime export family must include one packaged AOT executable that crosses
  the dynamic boundary and asserts real host behavior, not only compiler resolution and C-local tests.

## 2026-09-05 - Task 515: desktop game screenshots

- Replaced scheduled-only capture acknowledgement with bounded, cancelable PNG completion evidence and runtime identity checks. Wired active-task attachment, PNG preview, content hashes, upload/analysis state, and fail-closed provider image routing.
- Verification: 61 AI library tests, 18 desktop editor tests, five runtime capture tests, and a fresh SDL runtime integration capture; formatting and diff checks passed. Baseline `tools/validate_repo.sh` stops at existing unsafe-boundary findings in `stasis_network`; no unrelated policy files were changed.
- Visual evidence: `target/task515-evidence/live-game.png` was inspected and shows the expected 320x180 red rectangle on a dark background. `capture.json` records matching PNG dimensions, byte length, SHA-256, and runtime identity with the game paused at tick 0. The native runtime and SDL dependencies were freshly built from pinned sources.
- Theory gained: presentation continues while deterministic gameplay is paused, so a screenshot can complete without a gameplay step. The observed tick-0 PNG predicts that future paused-state inspection can share this presentation boundary without changing simulation state.
- Good: task/request snapshots and content hashes prevent late completion from marking newly attached images uploaded.
- Bad: the initial runtime fixture omitted the required `on_code_swap` entrypoint and failed before capture.
- Adjustment: live runtime fixtures must include all required lifecycle entrypoints before testing a new host interaction.

## 2026-09-05 - Task 516: generated images and native focus (desktop gate pending)

- Added task-scoped OpenAI/OpenRouter image production, bounded in-memory PNG previews, provider/routing/fallback/cost attribution, explicit review, and create-only asset import. Fixed one-shot editor focus requests, wrapped notices, scrolling, and splitter dragging. Added an optional native SDL focus capability without changing frame ABI layouts.
- Verification: 66 AI library tests and 26 desktop-filtered CLI tests passed. The native dynload focus test and live paused-focus/capture integration passed against a freshly built SDL runtime. Runtime ABI (797 comparisons), host contract (953 comparisons), 45 contract tests, Rust formatting, and diff checks passed. The full shell entrypoint cannot start with this Windows shell's missing dirname/python3; the direct unsafe audit still reports only the two pre-existing stasis_network files.
- Visual evidence: inspected `target/task516-evidence/runtime-focus.png`, the expected 320x180 red rectangle on a dark background after focus; `runtime-capture.json` records the focus response and unchanged paused tick. Desktop PNG/MP4 acceptance remains blocked: computer-use access to Stasis was denied, and automatic approval review rejected a retry because the app was not approved. No workaround was attempted after that rejection; validation processes were closed. No paid image provider was invoked.
- Theory gained: approval must be validated on a candidate task state before publishing image bytes; create-only publication failure then preserves approval for retry. The paused-focus integration also confirms that native window requests can share the tick boundary without advancing simulation.
- Good: review caught approval-after-write ordering before release, and regression tests now prove that pending/rejected imports leave assets untouched.
- Bad: desktop interaction evidence could not be completed because app-specific computer-use approval was unavailable.
- Adjustment: resume the native window sequence documented in `docs/desktop_editor_images.md` once Stasis computer-use access is approved; inspect both PNG and MP4 before marking the desktop gate complete.

## 2026-09-09 - Task 516: attribution refinement and authorized desktop retry

- Preserved retained image/import/focus implementation. Added pre-request attribution-capacity checks and explicit unknown labels for malformed reported identity, retaining generated bytes. Three regression tests cover pre-request rejection, the exact boundary, and accepted session attribution.
- Validation: 69 AI tests, 26 desktop tests, eight focused image tests, fresh SDL runtime capture integration, formatting, diff checks, and ABI/host contracts passed. The full validation script reaches existing unsafe-boundary failures in unchanged stasis_network files.
- Visual evidence: inspected `target/task515-evidence/live-game.png`, proving the expected red rectangle after a paused focus request. Desktop PNG/MP4 and interaction acceptance remain pending: connector recovery returned `Computer Use was not approved to use stasis` despite task authorization. No paid calls. Task-owned processes stopped.
- Current-main integration remains pending; the older editor must be ported into main's persistence/attachment/timeline architecture without overwriting it. No Git or Maddox state/publication operation occurred.
- Theory gained: provider metadata must fit session attribution before network access; malformed reported identity must stay explicitly unknown while artifact bytes remain reviewable.
## 2026-09-09 - Task 338: post-SVGO game SVG evaluation

- Preserved the recovered 300/1500-path LIVE masters and provenance. Added reproducible precision-2 baselines, isolated optimization experiments, structural audits and a native probe using the existing ThorVG bridge. No production optimization or renderer change: other passes provide no gain, increase compressed size, or alter rendered coverage.
- Verification: fresh MSVC/ThorVG Release build; 2/2 CTest and 4/4 Python tests; 420 full-image candidate/target/background comparisons; three identical native renders per unique SVG/target; independent regeneration reproduced all hashes and raw/gzip/Brotli sizes; diff checks passed. Commands and measurements are in `tools/svg_evaluation/README.md` and `evidence/`.
- Visual evidence: inspected `tools/svg_evaluation/evidence/review.png` for candidate comparisons and `tools/svg_evaluation/evidence/screen/baseline-1080x2400.png` for the full screen/contain behavior. Enlarged and background gates compare all pixels automatically.
- Theory gained: unchanged decimal precision does not guarantee unchanged raster coverage after another path normalization; the enlarged-size failures predict that future numeric passes need the same complete render matrix.
- Good: hashing recovered sources removed the previous missing-corpus blocker without rerunning vectorization.
- Bad: MSBuild initially misreported missing compilers because the inherited environment contained both Path and PATH.
- Adjustment: the standalone build helper normalizes Windows environment keys before invoking CMake/MSBuild.

### Task 338 render acceptance review repair

- Enforced the reviewed per-candidate, target, and background outcome matrix. Unexpected passes, failures, missing/extra comparisons, and inconsistent aggregate results now fail validation, including under `python -O`. Timing noise and nonzero delta magnitudes remain diagnostic.
- Preserved both branches' report entries while resolving the prepared merge conflict. Validation: eight Python tests, fresh native build and two CTest tests, and the complete 420-comparison render matrix.
- Visual evidence: not applicable; this repair changes validation and documentation only, preserving the existing SVG and visual evidence.

## 2026-09-06 - Task 312: safe external URL host action

- Added `open_external_url(string): i32` with a 2048-byte UTF-8 bound, strict HTTP(S) validation, one-attempt input authority, and invalid/ignored/accepted results. Desktop SDL, Android release/Workshop, iOS, and web adapters use platform browser APIs; headless/recording execution cannot launch a browser. JIT swap hooks suppress the action before dispatch.
- Preserved the existing string-handle ABI, AOT runtime export, wasm import, and release-package dynamic text metadata. The Stasis pointer fixture requests one Maddox Labs link on a down edge and does not repeat while held. No consumer UI was added in this task.
- Verification: all seven focused compiler/dynload/Android bridge tests pass, including actual linked AOT execution and JIT edge/swap assertions. The 118 web runtime tests, web metadata and mobile-shell package tests, 44 enabled dynload tests, two fresh native C executables, and 38 Python host/runtime ABI tests pass. Full validation stops at existing `stasis_network` unsafe-boundary findings; the broader compiler run also encounters missing optional signing certificates and a shared-cache access denial. Task builds use the required Cargo wrapper with an explicit worktree-local target because the shared cache is outside the allowed worktree.
- Visual evidence: browser/device media was not captured. There is no new in-canvas UI; real popup behavior remains a validation limit. The local web package harness rejected an unverified CLI build fingerprint and the Playwright wrapper did not become available. Android Java compilation could not resolve Android Gradle Plugin 8.7.3 from configured repositories. Android/iOS browser dispatch requires device validation; Xcode was unavailable on this Windows host.
- Theory gained: guest input values are data, not proof of a user gesture. The native/Workshop/web tests show that host-owned authority must be transferred to one tick/frame and consumed once, while swap execution suppresses dispatch. Adjacent privileged host actions should reuse that explicit authority boundary rather than infer permission from simulated input.
- Good: the edge fixture and host injection exercise real guest compilation without launching external applications.
- Bad: an initial AOT check skipped execution because the optional signer lacked a certificate; initial Workshop authority also incorrectly relied on simulated touch state.
- Adjustment: verify executable checks actually run, preserve required-signing policy, and supply trusted platform activation separately from guest-visible input.
## 2026-09-06 - Task 354: native guest transport ABI

- Added an optional Windows/Android native client using the existing browser WebSocket protocol, bounded mailbox, private pairing/resume identity, reconnect backoff, and shell background lifecycle. Client-only packages link transport support without host bundles or listeners.
- Verification: 33 network tests, seven network package tests, focused package/runtime configuration tests, Windows static-link probe, Android x86_64 static-link and AOT bridge probes, and real Chrome guest acceptance passed. Release provenance, ABI contracts, formatting, and diff checks passed.
- Validation limit: `tools/validate_repo.sh` reaches its existing ignored-test audit and fails on unchanged timing tests in `stasis_dynload/src/lib.rs` and `stasis_compiler/src/backend/program_snapshot.rs`; the workspace-wide Cargo phase therefore did not run. The optional Android Workshop source check also fails an unchanged `allowAiImageGeneration.setChecked(false)` assertion. No packaged graphical client or multi-device LAN run is claimed.
- Visual evidence: inspected `target/network-browser-acceptance/browser.png` and all five one-second samples of `browser.mp4`; they show browser join, snapshot, bidirectional command, and resumed-session stages without credentials. Native probe results are in `target/native-client-windows/result.txt` and `target/android-network-client/result.txt`.
- Theory gained: a connection generation owns socket work and queued messages. Lifecycle and slow-frame tests show obsolete work is discarded; another provisioning surface can reuse this boundary without adding sockets or credentials to deterministic state.
- Good: independent review exposed lifecycle races before the final platform probes.
- Bad: the first bridge include incorrectly treated the separately packaged network header as a runtime-local file.
- Adjustment: validate optional external header provenance alongside ABI and package capability tests.

### Task 354 review follow-up

- Gate the Windows CMake mode helper with its caller's platform condition. Protect Android join provisioning with an app-namespaced signature permission on the explicit NetworkJoin alias; direct launcher intents discard join extras.
- Replace blocking TCP establishment with a single cancellable nonblocking attempt, and replace 2 ms idle socket polling with a 25 ms command-interruptible wait. Regression coverage includes shutdown, background, generation cancellation, and component policy rejection cases.
- Validation: the exact architecture characterization fast lane passed on Windows; a non-Windows warnings-as-errors probe passed after reproducing the CI failure. All 35 network tests, package generation, seven Java admission policy scenarios, fresh Windows static-link probes, Android target compilation, ABI audits, formatting, and diff checks passed.
- Theory gained: the public launcher and private provisioning route need distinct component permissions even when they share an activity; lifecycle cancellation must also cover TCP establishment before a WebSocket exists.
- Good: a non-Windows compile probe reproduced the CI warning without suppressing warnings.
- Bad: the previous shutdown tests started after TCP establishment and missed dropped SYNs.
- Adjustment: test each transport phase's cancellation authority, including an indefinitely pending TCP readiness probe.
- Visual evidence: not applicable; this follow-up changes transport and component admission, with no graphical UI change.

- Android admission evidence: API 35 fixture using the exact production policy and provisioning method admitted the same-signer alias caller, denied the differently signed caller with SecurityException before dispatch, and rejected direct MainActivity provisioning in onCreate and onNewIntent. Inspected target/android_admission_evidence/evidence.txt; this is a minimal admission fixture, not the packaged SDL game.

### Task 424: focused desktop conversation layout

Removed the editor's fixed task/game placeholder split in favor of a narrow
resizable sidebar and one active conversation, matching the revised separate
native game window direction. Anchored reply/actions below the scroll area
and moved the verified screenshot preview into the active thread. Added a
layout regression test for composer visibility with a long thread at 900x600
and 1440x900. No provider, source-edit, or runtime contracts changed.

Validation (2026-09-08 retry): a fresh worktree-local Cargo build passed all
32 desktop_editor tests through tools/cargo_cache.py. The retained layout
test exposed clipped composer actions at 900x600; reserving 180 pixels for
the composer fixed it. The test now skips egui's invisible initial sizing
pass and verifies both subsequent frames at 900x600 and 1440x900. rustfmt
and git diff --check passed. No task-local test processes remained.

Git Bash with its utility PATH restored and a python3-to-python shell
function started tools/validate_repo.sh. Runtime ABI (797 comparisons),
host contracts (953 comparisons), compiler characterization, failed-publication
rollback, browser storage/network, and shared protocol fixtures passed.
The entrypoint then stopped at vscode.protocol because TypeScript dependencies
were absent. This is not a complete repository validation pass.

A fresh cargo run of the editor stopped before window creation: the CLI has
no verified build fingerprint. The installed-toolchain identity gate remains
intact. Read-only GitHub verification found prerequisite PR #697 OPEN with
mergedAt null; remaining child implementations are not integrated here.
Visual evidence: unavailable; fresh runtime PNG/MP4 capture and visual review
remain required. This bounded layout change does not complete parent acceptance:
image generation/import, bounded-context presentation, diff rendering, routing
policy acceptance, and full runtime workflow evidence still require follow-up.

Theory gained: a bottom-anchored composer still needs enough minimum height
for wrapped actions; the 900x600 regression demonstrated this. Additional
actions or a narrower sidebar allocation should rerun the clipping assertions.

Latest worker recheck (2026-09-08): preserved the retained layout changes.
`git diff --check` and file-scoped `rustfmt --check --edition 2021` passed.
A fresh worktree-local `python tools/cargo_cache.py run -- cargo test -p stasis
desktop_editor -- --test-threads=1` failed before tests: Application Control
blocked the glutin_egl_sys build script (OS error 4551). The repository signing
helper, run with ExecutionPolicy Bypass, found no matching signing certificate.
This attempt does not reproduce the earlier recorded passing tests. No
worktree-target processes remained after the failed build.
An authenticated `gh pr view 697 --repo benwmaddox/StasisLang --json
state,mergedAt,headRefName` still returned OPEN and mergedAt null. The local
GenerateImage and ImportImage intents still have no execution adapter; they
remain queued by flush_intents. Integrating the assigned child implementations
is still required before parent acceptance. No branches, commits, PRs, or task
state were modified. Visual evidence: unavailable in this recheck; fresh
desktop capture acceptance remains incomplete.

Current task-424 revalidation (2026-09-08): preserved the retained layout
implementation and rebuilt dependencies in target/task424-validation through
`python tools/cargo_cache.py run -- cargo test -p stasis --bin stasis desktop_editor -- --test-threads=1`.
All 36 selected tests passed, including long-thread composer visibility at
900x600 and 1440x900, task isolation, cancellation, screenshots, and hash-checked
apply/test receipts. Optional signing reported no matching certificate, but
the test executable ran successfully; the historical OS error 4551 did not recur.
File-scoped rustfmt and git diff --check passed.
Read-only authenticated GitHub checks show #697 still OPEN/unmerged and #699
MERGED. Local GenerateImage/ImportImage intents still fall through to the
pending queue without an adapter. Parent acceptance therefore remains incomplete
pending its assigned child integration; no Git or Maddox mutations were made.
Visual evidence: unavailable in this revalidation; headless layout assertions
are not native desktop PNG/MP4 workflow evidence.

Task-424 recheck (2026-09-10): preserved the retained layout implementation.
Fresh worktree-local validation through `python tools/cargo_cache.py run --
cargo test -p stasis --bin stasis desktop_editor -- --test-threads=1` passed
all 36 tests. Optional signing found no certificate, but execution succeeded.
File-scoped rustfmt and git diff --check passed. Live read-only GitHub evidence
confirms PR #722 merged at 2026-09-10T12:11:33Z; earlier open-PR dependency
claims above are historical. The supplied current task record identifies #516
as the only unfinished child. This checkout still queues GenerateImage and
ImportImage without execution adapters; the GitHub publication search found
no corresponding child PR. Its retained implementation is outside the supplied
worktree, so parent integration and generation/import acceptance remain pending.
Visual evidence: unavailable in this recheck; headless layout tests do not
replace the required reviewed native desktop generation/import workflow.

Task-424 recheck (2026-09-12): preserved the retained layout implementation.
Fresh worktree-local dependencies and desktop validation through
`python tools/cargo_cache.py run -- cargo test -p stasis --bin stasis
 desktop_editor -- --test-threads=1` passed all 36 tests, including composer
visibility at 900x600 and 1440x900. The initial exact short-name filter selected
zero tests and was corrected; it is not counted as validation. Optional signing
found no certificate, but the fresh executable ran. File-scoped rustfmt and
`git diff --check` passed.
Live read-only GitHub inspection now finds child PR #762 OPEN, mergedAt null,
with no checks reported. Its description explicitly records unfinished
current-main session-persistence integration and missing desktop PNG/MP4 review.
GitHub main matches local origin/main at fff47841e66bf86767db6a0bbf756208ed56881e;
that version explicitly reports image generation/import as unavailable.
Thus checking current main does not provide an integrated fallback. Parent
acceptance awaits the assigned child implementation and integrated evidence.
No branches, commits, pushes, PR mutations, or Maddox operations were performed.
Visual evidence: unavailable in this recheck; headless assertions do not prove
the required native desktop generation/import workflow.

### 2026-09-08 - Task 529: packaged Web AudioStream bindings

- Restore the eight public streaming imports and five AudioVoice imports, including the `stasis_jit_audio_play` failure reported by Gambit Guard. Stream pushes own copied stereo PCM, report bounded partial acceptance, and reject unavailable devices. Existing effect voice behavior is shared by the public aliases.
- Validation: all 119 Web runtime tests, all 15 Web packaging tests, 31 provenance/installer tests, native C11 ring tests, 797 runtime ABI comparisons, 953 host/runtime comparisons, Cargo formatting, and diff checks passed. The repository-wide Bash entrypoint could not start in this Windows shell (`dirname` and `python3` missing); the applicable checks were run directly.
- Chrome 152 acceptance: `build/audio-browser/receipt.json` binds seven rendered-PCM captures covering gesture, volume, mute, swap/reopen, lifecycle resume, device recovery, and reload. Stereo ratio error was zero, peaks were 0.5/0.25/0 as expected, and the signal was 480 Hz. The optimized package also passed startup and reload in `build/audio-browser-release/receipt.json`, retaining all thirteen imports.
- Native JIT evidence: `build/audio-native/receipt.json` records 96,000 stereo frames at 48 kHz, 479.72 Hz measured frequency, RMS 0.4731, and stereo ratio RMS error below 3e-8, with compiler/runtime/fixture/capture SHA-256 values.
- Provenance: local packages truthfully identify development/local_release and dirty source; these are not official release artifacts. SDL 3.4.10 and SDL_image 3.4.4 archives matched the repository's pinned SHA-256 before fresh native builds. Worker publication must ship the matching compiler/runtime/stdlib through the normal release workflow, then consumers can repin with official checksum provenance. No consumer snapshot was patched.
- Follow-ups: platform conformance can reuse the fixture and receipts; Android physical listening is separate. Marble Run and Gambit Guard still need their normal rebuild/deployment acceptance after the official release.
- Visual evidence: not applicable to this audio-only repair; rendered PCM and receipts provide the behavioral evidence. No physical listening is claimed.
- Theory gained: public extern names must survive both Wasm reachability and JavaScript feature pruning. Real optimized-package instantiation and PCM capture demonstrate this boundary; adjacent public audio APIs should extend the same import fixture rather than add consumer aliases.
- Good: real browser PCM capture caught the complete import-to-output path, including optimized packaging.
- Bad: inherited runtime and signing environment settings initially selected an unrelated binary or unavailable optional signer.
- Adjustment: validate with explicit matching local compiler/runtime paths and distinguish development evidence from official release provenance.
- Standalone native AOT: fresh desktop development packaging succeeded with optional signing unconfigured. `build/audio-aot/receipt.json` records 192,512 output frames, 190,656 nonzero frames, peak 0.5, zero stereo ratio error, and 479.98 Hz through the SDL disk driver; executable SHA-256 is `04345638e6907eaed7d4b15e81cdc583adb74d696acd22a93a4ea6eeabb0d0d4`. The bounded four-second probe is preserved in `build/probe_audio_aot.py`.

## 2026-09-08 - Task 312 recovery

- Reconciled the existing URL action with available main, preserving Android permissions and both URL/network lifecycle hooks. Updated the source-closure assertion to accept the added platform service source.
- Fresh CLI/runtime artifacts, SHA-256 values, focused validation, and baseline limits are recorded in `docs/task312_recovery_evidence.md`. The headless consumer probe returned 312 as expected. Publication remains worker-owned.
- Visual evidence: not applicable; no consumer UI was added and no device/browser media is claimed.
- Theory gained: independent host capabilities require additive lifecycle cleanup; the merged hooks preserve one-shot URL authority alongside network suspension.
- Good: fresh builds exposed the stale source adjacency assertion.
- Bad: optional signing initially skipped AOT execution.
- Adjustment: verify that executable checks actually execute, and check source sets rather than ordering.

### Task 529 merge repair

- Preserved both AudioStream and task 312 recovery reports when resolving the prepared main merge.
- Updated the audio test event mock to retain all listeners, preserving audio visibility checks alongside the new external URL listener. All 124 Web runtime tests pass.
- Visual evidence: not applicable; this repair changes report text and test infrastructure only.
- Theory gained: independent browser features share event types; test dispatch must retain every listener just as the DOM does.

### Task 529 runtime-selection review repair

- Require the selected native runtime to be the compiler's canonical sibling, then verify both binary paths and SHA-256 values through editor-info before recording. Reject changed binaries before publishing a receipt.
- Added six runtime-selection regressions to PR CI and repository validation. All 26 combined provenance and selection tests passed; diff checks passed.
- The retained target/debug compiler lacks a verified build fingerprint. The live probe correctly rejected it before creating an evidence directory; no new native audio capture is claimed for this review repair.
- Visual evidence: not applicable; this change validates evidence provenance, not graphical behavior.
- Theory gained: environment overrides cannot prove runtime selection when bundle siblings take precedence; evidence must verify the loader-selected pair.

### Task 532 receiver-owned named-struct arrays

- Route indexed receiver field reads and writes through the existing typed collection helpers using the receiver's storage handle. Fixed-capacity bounds traps remain ahead of access; unsupported whole-element and non-scalar operations fail deterministically.
- Cover Bone[24] scalar lanes, dynamic boundary reads/writes, nested calls, two independent owners, data-flow summaries, state layout, capacity invalidation, and hot-swap preservation/rejection. Wasm validates each owner candidate's scalar lane layout.
- Focused validation: 7 native seam/state tests and 29 receiver-related compiler tests passed, including linked native AOT and Node/Wasm execution. Fresh stasis_dynload artifacts were built. Formatting and source-layout checks passed.
- Downstream integration: temporarily tested the four rig2d seam/source files from b44dd6c0 in this worktree. Both rig2d_jit_aot_seam tests passed, including linked AOT result parity and all 11 Stasis cases; temporary source files were removed.
- Visual evidence: not applicable; this change has no graphical behavior.
- Theory gained: a receiver carries a stable owner path hash; appending the collection field selects the same flattened scalar lanes as concrete global access. The two-owner tests support this mapping, and capacity-only edits must re-emit unchanged accessors because their bounds are compiled constants.
- Good: shared typed helpers preserve scalar behavior without another parser path.
- Bad: inherited optional signer configuration failed despite unsigned local execution being supported; overlapping validation also exposed a Windows DLL lock.
- Adjustment: run validation serially with only applicable optional tool settings, and require actual linked executable results.
- Repository validation coverage passed in bounded runs: tools/validate_repo.sh preflight and all application targets, then `cargo test -p stasis_compiler --all-targets` (including 618 unit tests), then `cargo test --workspace --exclude stasis --exclude stasis_compiler --all-targets`, each Cargo invocation through tools/cargo_cache.py. Final Rust formatting, Stasis source-layout, and diff checks passed; no lingering test processes remained.
- Validation setup: fresh source-fingerprinted CLI/SDL runtime, MSVC environment and explicit linker, absolute worktree Cargo target, and checksum-verified local SDL archives for release builds. Optional unavailable signing settings were isolated in the test process. The real Git index retained an older unformatted probe; the compiler formatter gate passed against an isolated candidate index/object directory containing the corrected working copy. The worker's real index was preserved.

### Task 532 compiler benchmark review repair

- Restored the reporting-only compiler microbenchmark's original ignored attribute. Added a narrow validator exception for that named benchmark and documented its explicit `--ignored` invocation; ordinary correctness tests remain mandatory.
- Validation: exact default selection reports one ignored test; explicit `--ignored` execution passes. Repository ignore audit and rejection probes, shell syntax, Rust formatting, and diff checks pass.
- Visual evidence: not applicable; test scheduling only.
- Theory gained: correctness gates and timing reports have different execution contracts; the default skip and explicit successful run verify that separation.
- Good: the benchmark remains available without ordinary CI cost. Bad: the blanket ignore audit conflicted with its intended opt-in status. Adjustment: keep the exception restricted to this named reporting benchmark.

### PR 774 approved-model acceptance review

- Validate each task turn's transport `resolved_model` against the workspace allowlist and report every distinct observed model separately from the configured selection. Approved fallback models pass; missing evidence or an unapproved later turn fails acceptance.
- Validation: 8 focused harness tests, all 150 Windows desktop editor tests, and 67 ABI/host/roadmap/cache-policy tests passed. Rust formatting and diff checks passed. The repository script stopped on an existing evidence-file permissions error; its ABI check passed with a fresh report path (801 comparisons). Host execution resolved the desktop suite's evidence-file permissions failure. Local tests used the supported unsigned configuration because the optional development certificate was unavailable.
- The credentialed OpenRouter live run remains unverified because no credential was configured.
- Visual evidence: not applicable to this report-validation fix; no new graphical behavior.
- Theory gained: configured model selection is request intent; task-scoped transport usage records describe execution across fallback and repair turns. Mixed-model and unapproved-later-turn tests verify this distinction.

## 2026-09-23 - #639 Web physical text sampling

- Fixed Web text sampling for nonuniform and >8x backing transforms; fractional Canvas rounding now preserves the logical baseline through the atlas mapping. Added focused static/dynamic/fallback cache and restoration tests plus a reproducible real-browser capture harness.
- Validation: all 210 Web tests, Chrome host-renderer acceptance, Node syntax and diff checks passed. The required repository baseline is blocked by a pre-existing unsafe-boundary violation in `crates/stasis_compiler/tests/sprite_run_writer_public_seam.rs`.
- Visual evidence: inspected `docs/evidence/task639-web-text/before.png` and `after.png`; text is sharper with identical logical bounds/baselines and no visible clipping for the captured strings. This is real Canvas2D/WebGL2 with a synthetic guest ABI and SwiftShader, not packaged-game or physical-device qualification.
- Cross-platform #639 remains Active. `docs/validation/text_physical_raster_639.md` records native/Workshop cap and rounding gaps and unavailable Apple/physical-phone qualification. #547 retains consumer migration and desktop lifecycle acceptance.
- Theory gained: text sampling must cover both actual backing axes independently of the bounded scalar sprite tier; unchanged text scale can safely reuse its resource when only the sprite tier changes.


## 2026-09-23 - Restore baseline before Maddox #701

- Moved the Windows sprite writer seam's DLL registry bootstrap and raw storage reads into an owning, audited `stasis_dynload::AotProbeSession`. Typed descriptors come from compiler `StateLayout`; snapshots copy registered lanes while both DLLs remain loaded. Occupied registries are rejected and session storage is cleared before unloading.
- Kept unsafe compiler-test exemptions forbidden. Added coverage for occupied state preservation, foreign-thread literal mutations, teardown/reopening, malformed descriptors and mismatched snapshot types; retained linked JIT/AOT packet assertions.
- Restored the local installer's missing cJSON and replay-consumer source entries to match release provenance and actual runtime build inputs.
- Kept generated Windows replay bridges freestanding under `/X`: a bounded byte-copy helper handles signed-integer and floating-point snapshot bit copies without `<string.h>`. Snapshot forward declarations now carry the same export attribute as their later definitions. Mixed-lane and integer-only bridge tests compile the emitted C, and the no-default-library-directive check remains enforced.
- Restored recording argument validation before installed-runtime provenance preflight; valid requests still pass through the unchanged provenance gate. The existing pinned-vendor regression covers invalid bounds without runtime startup.
- Settled the desktop input fixture with one complete initial host frame before logical-coordinate injection, preserving the first guest tick and exact coordinate assertions.
- Aligned the manifest asset fixture with the documented sibling-first runtime contract and kept its configured-path precedence check; direct graphics and JIT asset calls now use the same selected DLL.
- Restored the generated mobile integration harness source list with the replay-consumer and cJSON compilation units already used by the canonical CMake mobile targets.
- Validation: focused sprite JIT/AOT/session, installer, freestanding bridge, recording, desktop input/assets, and generated mobile checks pass; all 334 application library and 481 CLI unit tests pass. Final formatting and diff checks pass. The exact repository gate reached its 900-second bound in Windows launch tests and did not reach remaining compiler workspace targets. A bounded single-test rerun identified ignored `samples/windows_launch_smoke/dist` artifacts copied by the fixture as the launch failure: packaging correctly rejected an already-existing output directory. No artifact cleanup, additional repair, push, or PR was performed; full validation remains unpassed.
- Visual evidence: not applicable; these changes repair native test boundaries and build inputs.
- Theory gained: a separately loaded runtime DLL has a separate storage registry. Retaining both DLLs and clearing that registry before unloading avoids exporting borrowed host-registry lifetimes into it. The linked seam and session lifecycle assertions exercise that mapping; additional exported storage lanes should extend the same typed descriptor path.
- Good: independent review found and closed a literal-table ownership race before publication.
- Bad: the original unsafe audit hid further installer and freestanding-bridge baseline failures; shared Cargo artifacts also retained a deleted worktree path.
- Adjustment: verify the full canonical-checkout gate with fresh package build scripts, and keep freestanding generated C independent of SDK headers.

### Follow-up: source-only Windows launch fixture

- Reused the existing copied-fixture cleanup for `build`, `dist`, `target`, and `.stasis_cache` in the failed launch matrix. The original sample artifacts remain untouched. The exact launch regression now passes (171 seconds).
- The separate bounded remaining-workspace run passed compiler unit/integration coverage and all four sprite seam tests, then stopped at the existing native-window focus seam: the graphics runtime rejected its focus request. Eleven later dynload tests failed from the poisoned shared mutex (41 passed, 12 failed). No further source repairs were attempted. The complete repository gate remains unpassed; its prior aggregate run exceeded 900 seconds.
- Visual evidence: not applicable; fixture isolation change, with existing pixel assertions exercised by the launch test.
- Theory gained: copying a developer sample must exclude generated output before testing package creation; the package command correctly refuses pre-existing output.
- Good: the exact failed launch test now completes successfully. Bad: local generated artifacts obscured the source-only fixture assumption. Adjustment: reuse source-only fixture setup and disclose independent baseline limits.


## 2026-09-23 - #640 Web PNG physical sampling (partial)

Prepare sprite pixels from both framebuffer axes, retain actual scales above
8x, and keep sheet crops in logical source coordinates. Separate sprite sampling
invalidation preserves sufficient cached resources across smaller-axis changes.
213 Web tests pass; real Chrome before/after, 1x/2x/fractional and pixel-identical
context restoration passed. Full repo baseline stops at the unrelated missing
CLI build fingerprint in `desktop_hot_swap_generation_seam`.

Visual evidence: inspected `docs/evidence/task640-web-png/{before,after,one,two,fractional,restored}.png`;
fine detail improves, crops remain stable, and restoration matches. Native,
Workshop, Apple and physical-device acceptance remains incomplete. See
`docs/validation/png_physical_raster_640.md` for the backend audit and limits.

Theory gained: physical sampling dimensions and logical source crop dimensions
are separate invariants; unchanged destination geometry alone cannot prove crop
parity. Visual review caught the distinction and the sheet test now enforces it.


## 2026-09-23 - Maddox #689 declared packaged host exports

Added parser-owned `@host_export(name)` with ABI-v1 scalar signatures, retained
reachability, stable `stasis_host_v1_*` symbols, typed manifest provenance and C
headers. JIT, Web, Windows packaging and shared mobile/monolithic bindings use
the same declaration. Android and browser adapters initialize host state after
main and before the first tick/frame. Existing lifecycle/layout versions remain
unchanged. Live swaps reject removal or signature changes of accepted exports.

Tests first observed missing JIT symbols, missing native manifest metadata and
missing browser startup invocation. Real JIT and Wasm execution now observe the
setter; generated native AOT objects execute through the mobile C runtime and
export the stable symbol in the Windows PE table. Android bridge ordering and
ABI rejection/rollback checks pass. Runtime and host contract audits retain
810 and 975 comparisons. Focused commands are recorded in the PR.

Baseline `tools/validate_repo.sh` reached workspace integration tests then
stopped because the CLI lacked the installed runtime's build fingerprint.
Rebuilding/signing the native runtime and rebuilding the CLI with matching
explicit provenance restored the exact failing desktop hot-swap test (4/4).
The full aggregate was not rerun; final validation uses focused bounded gates.
No Android device/emulator run was performed for this scalar ABI change.

Visual evidence: not applicable.

Theory gained: a host export is a source-owned reachability and ABI contract,
while FnId/object names remain compiler implementation details. The generated
mobile executable observes a setter between main and tick, and Web/JIT observe
the same scalar lanes. An adjacent host capability setter can use the same
annotation and adapters without a game-specific compiler path.

Good: shared typed metadata drives native headers/wrappers and backend export
selection; executable tests check the boundary rather than only string output.
Bad: the baseline initially paired a freshly built CLI with mismatched installed
runtime provenance, and two test-only metadata constructors required updating.
Adjustment: establish the matching signed CLI/runtime pair before aggregate
gates and compile metadata-owning library tests early in schema changes.


## 2026-09-23 - Maddox #654 release callback reachability

Packaged AOT and release Web compilation use an explicit release reachability
policy. Development JIT/live AOT retain the zero-argument void swap callback.
Resolved FunctionIds preserve ordinary same-name calls and shared dependencies;
release snapshots, active objects, imports, string literals and asset staging
exclude the reload-only closure. Policy participates in snapshot/cache identity.
Desktop/mobile implicit swap aliases and mobile manifest/header entries are gone.
Graphics construction roots and platform resource restoration are unchanged.

Validation and platform limits are recorded in `docs/release_swap_validation.md`.
Visual evidence: inspected local `build/654-desktop-startup.png` and
`build/654-android/android_resource_restore/e/stable-frame.png`; sprites and
text render after standalone startup and Android resource lifecycle actions.
Android IT-020 also checks initial, resumed and recreated resource pixels.

Theory gained: packaging must use the same policy for compilation and asset
preflight/staging. A release compiler alone cannot remove a reload-only asset
when the no-manifest staging fallback copies the complete asset directory.
The paired final Web packages and all three mobile object targets demonstrate
that snapshot-owned asset roots remove it while retaining the shared asset.
An adjacent package target should select the policy before snapshot construction.

Good: final Wasm interfaces, AOT objects, staged assets and real hosts validate
the policy across the compiler/package boundary.
Bad: installed and sibling build DLLs initially overrode matching runtime paths;
an empty inferred asset set also initially published an unnecessary identity file.
Adjustment: stage a fresh matching CLI/runtime pair and test both inferred assets
and assetless packages before interpreting package-size or host-smoke results.


## 2026-09-23 - Maddox #654 PR CI timeout follow-up

PR #833 job 107427103256 exhausted the integration step's 15-minute budget
while Web package assertions were still passing. Compilation took 2m40s;
Web started 6m26s into the step after the earlier integrations. Web packaging
now runs in its own 15-minute step in the same required job, reusing the Cargo
build. The broad target loop excludes it so each suite still runs once.
No timeout was increased and no test was disabled.

Validation: existing Cargo/placement policy tests (19) and action-version policy
passed. `python tools/cargo_cache.py run -- cargo test -p stasis --test
web_package -- --test-threads=1` passed all 17 tests locally in 46.74s;
`git diff --check` passed. Hosted Linux timing remains for CI verification.
Visual evidence: not applicable (workflow-only follow-up).
Theory gained: the timeout budget must match the owning suite, including compile
cost; passing suites can exceed a combined step budget without a failed assertion.
Good: retained the same required job and shared compilation.
Bad: the previous combined budget hid the Web suite's independent runtime cost.
Adjustment: preserve separate bounded steps and guard single ownership in the
existing CI placement tests.

## 2026-09-24 - Maddox #639 native physical text sampling

Completed the shared native and Android Workshop portions after the Web repair.
Text now samples from the larger actual viewport axis without the sprite 8x cap,
while logical widths, bearings, baselines, and quads remain unchanged through an
exact inverse transform. Native text invalidation is independent of sprite
density. Workshop cache identity includes exact scale and font source identity;
physical RGBA bytes, entry count, GL texture limits, eviction, replacement, and
surface-loss deletion are explicitly accounted for.

Fresh Visual Studio Release native contracts passed 2/2. Fresh ARM64 and x86_64
JNI bridges were built, their provenance verified, and the Workshop debug unit
suite passed. Visual evidence: no new native or Android capture was produced;
the Windows host cannot qualify Apple, and no emulator or physical-phone pass
was run. Web Chrome visual evidence remains in
`docs/evidence/task639-web-text/`.

Theory gained: layout preservation requires the physical raster extent and its
inverse mapping to be one contract; a nominal scale alone is insufficient after
integer allocation. Resource identity must include every input that can change
those physical pixels.

Good: lifecycle, fractional-axis, >8x, GL-limit, and cache-ownership behavior is
covered at the implementation seams. Bad: this host cannot provide Apple or
physical-device evidence, and a fresh native screenshot was not captured.
Adjustment: run the same focused contracts before platform-lane visual capture,
then qualify Apple and phone font backends without weakening the shared source
guarantees.

## 2026-09-24 - Agent symbol CLI workflow

Generated game guidance now starts with a compact discovery/edit/validation loop,
uses read-sourced v2 selectors, and explains v1 batches for dependent additions.
The CLI and offline references agree on discovery scope, hash guards, dry runs,
supported text-edit exceptions, test policy, and receipt recovery.

Validation: a fresh Cargo CLI/test build and the signed test harness passed all
7 semantic-symbol tests and 2 generated-project documentation tests. All 5 JSON
request examples were also applied in fresh temporary projects with a real
`tick() == 2` regression test. Release-provenance tests (29), Android shell
guidance checks, Rust formatting, and diff checks passed.

The Windows Cargo build stages an optional graphics DLL without embedding a
matching CLI fingerprint. The first Cargo test run therefore rejected runtime
startup in two headless tests. Running the freshly built harness in supported
source-development layout (temporarily unstaging that DLL after the build)
passed; the original staged DLL was restored and its SHA-256 verified.

Visual evidence: not applicable (documentation and executable-example coverage).

## 2026-10-01 - Maddox #775 SIMD validator repair

The bounded ARM64 SIMD characterization now runs in the default compiler test
suite instead of being hidden behind `#[ignore]`. Its existing default remains
one compile repetition across 12 cases, with five-tick JIT correctness checks,
JIT/AOT CLIF capture, and AOT object inspection. The explicit measurement tool
still raises repetitions, retains artifacts, and adds NDK disassembly.

Validation: the focused compiler test passed 12 characterization cases in 1.08
seconds; the exact ignored-test policy audit passed; the Python wrapper compiled;
and a fresh one-repetition measurement produced
`D:\code\.automation-evidence\nightly-20261001\775\simd-smoke\analysis.json`.
Visual evidence: not applicable (compiler validation policy only).

Theory gained: compiler-owned semantic and code-generation characterization can
run as a bounded correctness test; only external NDK analysis and repeated
sampling belong in the explicit wrapper. A future characterization can reuse
this split without suppressing its correctness oracle.

Good: the repair removed the policy mismatch without changing SIMD semantics or
expanding the ignore allowlist. Bad: the measurement test had mixed required
correctness with opt-in repetition, which hid both from normal validation.
Adjustment: keep the one-repetition correctness core default-on and add sampling
only in the artifact-producing wrapper.

## 2026-10-01 - Maddox #773 allocation-free numeric text

Added checked decimal formatting into caller-owned `ascii[N]` storage for the
full `i32` range and every finite binary32 value at fixed precision `0..6`.
Replace, append, and left-pad operations preflight capacity including the NUL,
return the resulting length or `-1`, and leave the complete header and payload
unchanged on rejection. Fixed formatting uses exact binary32 quantization,
halfway-away-from-zero rounding, and unsigned output for rounded negative zero.
The implementation has one fixed local digit array and no host formatter,
allocator, runtime ABI, or `i64` surface.

At the source freeze, the independent `BigUint` JIT corpus passed across every
normal exponent with selected significands, signs, and precisions, plus numeric
boundaries, tie neighbors, powers of ten, and deterministic raw-bit samples.
Literal byte and NUL self-checks also passed in JIT, a linked native AOT
executable, and executable Wasm. Native objects had no formatting or allocator
imports, and the Wasm module had no imports. The checked-in Stasis behavior
suite and 115 Android receipt/source-contract tests passed. Fresh exact-head
API 35 x86_64 execution, arm64 package/link verification, and the complete
bounded repository gate are recorded externally after the reviewed freeze
commit because pre-freeze packaging correctly refuses an unverified build
identity.

Visual evidence: pending at the source freeze. The formatter itself is a byte
contract; the exact-head API 35 run will capture the sample's green receipt
frame alongside its literal 98-case device log. No desktop visual change is
expected.

Theory gained: exact decimal output does not require a host formatting ABI when
the binary32 mantissa and exponent are reduced into a bounded decimal digit
vector. Backend parity is strongest when each executable compares literal
bytes and mobile reads the registered typed storage rather than inferring
behavior from compilation.

Good: one pure-stdlib implementation serves every backend, while independent
oracles cover arithmetic, transactionality, capacity, and ownership. Bad:
compile-only mobile evidence and a prefix-only log regex could hide byte
differences or trailing corruption. Adjustment: execute literal checks on each
backend, validate the typed Android header/NUL/full log line, and keep arm64
link evidence distinct from x86_64 execution evidence.

## 2026-10-01 - Maddox #787 stable LSP worker admission

Replaced the deprecated atomic conditional update in LSP live-request worker
admission with a private weak compare-exchange loop. The existing 64-worker cap,
successful `AcqRel` publication, `Acquire` observations, backpressure response,
and both `fetch_sub(AcqRel)` release paths remain unchanged.

Validation at source freeze: the unchanged source reproduced the Rust 1.99.0
warnings-denied deprecation in `cargo build -p stasis` while stable Rust 1.92.0
passed the same command. After the repair, that exact build passed under both
toolchains. Four boundary/contention admission tests passed, including one
128-thread race with exactly 64 successful reservations, the existing real
backpressure-path test passed, and all 35 `stasis_lsp` library tests passed
serially under both Rust versions. The pre-edit repository validator exposed a
stale native-runtime sibling; after building and verifying one matching source,
release, and fingerprint tuple, its exact failed display-metrics target passed
1/1. Final commit-head artifact identity and bounded full target coverage remained
pending at this source-freeze checkpoint.

Visual evidence: not applicable (private LSP concurrency and compiler-version
compatibility only).

Theory gained: a small explicit compare-exchange loop can preserve the exact
linearization point and ordering of a convenience atomic update while spanning
stable compiler versions on both sides of an API rename.

Good: boundary, overfull, real-path, and concurrent-cap behavior now have direct
oracles. Bad: the first broad baseline loaded a stale native DLL, obscuring an
otherwise unrelated gate. Adjustment: verify one source/release/fingerprint
tuple before native integration tests and keep compatibility checks explicit for
both the existing local and current stable toolchains.

## 2026-10-01 - Maddox #789 cross-thread launch-console minimization

Changed the visible console root-owner request in runtime/stasis_graphics.c from SW_MINIMIZE to SW_FORCEMINIMIZE. The console frontend is owned by a different UI thread; the forced show state is the Win32 operation intended for minimizing a window owned by another thread. The one-time guard, STASIS_CONSOLE_START_MINIMIZED opt-out, visible-window condition, ConPTY iconify fallback, and SDL game-window path are unchanged. No ABI, test, CMake, workflow, signing, or global desktop configuration changed.

Validation at the source-freeze checkpoint: a fresh build of accepted baseline 62bc5dc45f26abaedbfc52a6c1a3deecaaf7bd6c reproduced the default-mode stage-4 console failure. The direct console contract failed at stage 4; the configured pair passed sprite reservation and failed the console contract (1/2). After the one-call change, the direct four-mode contract passed. An unisolated local configured run also recorded a hidden stage-7 SW_RESTORE failure when a separate Windows Terminal root-owner stayed iconic through the existing one-second wait; that receipt is retained and does not establish a general product cause. A subsequent controlled configured run passed 2/2 under the independently reviewed owned-console isolation guard, which acted only on two proven test-owned frontend UUIDs and left no owned frontends or processes. This local isolation result is bounded evidence, not a claim about general Windows Terminal behavior.

The render-parity play on the dirty candidate exited 0, and the portable second-frame verifier passed with frame 2 lifecycle evidence, three sprites, SDL backend, and trace 1523793427. The inspected 640x360 capture at [frame.png](D:/code/.automation-evidence/nightly-20261001/789/dirty-candidate/parity/frame.png) shows the full test scene: checked sprites, overlapping circles, central bar, both diagonal lines, text bands, and guide marks without cropping or blank output. This capture demonstrates that the game still renders; the existing four-mode HWND-state contract is the evidence for console minimization.

Dirty-candidate provenance: source HEAD 62bc5dc45f26abaedbfc52a6c1a3deecaaf7bd6c; release candidate-789-dirty-62bc5dc45f26; fingerprint 451d5fd171815e48aa3476d2c5fe42e7b6f82d1305ce8d031782b80bd1f98971. Only runtime/stasis_graphics.c was dirty, SHA-256 A2F1C2DC6AF4A5998DEC9CA160DF30F809BE7988CCB16C7ABE2000C68DB15E83. The source and effective runtime hashes matched at A065AF6CF11662501E3FFC49FEA8BB3CF471AF7C5D0CDA15B74054180F218899; direct editor-info reported the same source, release, and fingerprint. The runner manifest contained both expected per-monitor DPI tags. See the [dirty-candidate parity receipt](D:/code/.automation-evidence/nightly-20261001/789/dirty-candidate/parity/dirty-candidate-parity-summary.md) and [post-implementation six-persona review](D:/code/.automation-evidence/nightly-20261001/789/postimplementation-review.md).

The clean-baseline monolithic tools/validate_repo.sh attempt timed out with exit 124 after 1052.97 seconds because its wrapper exceeded the limit while draining after timeout; it is incomplete and receives no full-validation credit. Its pre-Cargo source/policy checks and Cargo metadata succeeded, identifying 68 target entries: 66 selectable and two custom-build targets. Final validation is pending on the immutable commit: use the exact pre-Cargo commands and complete metadata-mapped coverage through 20 bounded serial shards, then the planned platform and hosted gates. No literal whole-shell validator pass is claimed. The hosted Windows console/bootstrap gate must pass twice on fresh executions.

Visual evidence: inspected the fresh parity frame described above. It is intentionally limited to the game rendering; it cannot prove the console state transition.

Theory gained: the selected console root-owner belongs to an external frontend thread, so the ordinary minimize request was not reliable for this cross-thread target. The force-minimize request preserves the synchronous startup behavior while leaving the separate ConPTY request path intact.

Good: the production patch changes one show-state constant and keeps the existing behavioral oracle unchanged. Bad: the accepted baseline reproduced the visible-console failure, and the unisolated local restore attempt exposed a separate frontend interaction; broad final validation and hosted repetitions are still pending. Adjustment: retain the one-time, opt-out, hidden, and ConPTY paths without retries or timeout changes; complete fresh exact-commit serial coverage and both hosted repetitions before treating the repair as accepted.

## 2026-10-06 - Maddox #625 isolate Windows presentation test instrumentation

Recovered the focused three-file fix from the recovery-only stash without applying or dropping the stash. The nightly Windows lane builds a separate poison-instrumented DLL and routes only its two poison-dependent recovery tests to it. Ordinary desktop and mobile consumers retain the ordinary runtime. The workflow audits separate paths, compile flags, five test-only exports, distinct hashes, and matching release/fingerprint compatibility. Public ABI v4 and production runtime behavior are unchanged by this follow-up.

Refreshed PR #909 against main while preserving main's six qualification/receipt files, genuine historical stale vendor fixture, strict vendor identity checks, and coherent v2 schemas. Presentation qualification remains intact. The explicitly rejected guest-owned redraw proposal #528 remains draft.

Validation: fresh ordinary configure/build took 33.78/44.83 seconds; ordinary CTest passed in 6.38 seconds. Poison configure/build passed in 3.07/3.04 seconds using the freshly built dependency tree. The exact Windows DesktopSdl suite passed all six targets in 162.11 seconds, including all four recovery tests and 48 consistent hot-swap frames. Python fixtures passed 84 tests, runtime ABI passed 961 comparisons, and Web tests passed 234/234. Cargo formatting, three workflow actionlint checks, PowerShell parsing, and plain diff checks passed. All 2,971 frozen tracked inputs and both DLL hashes remained unchanged after validation; no test processes remain.

Limits: the initial broad repository validator failed with a stale/mismatched runtime and does not receive a pass. The first focused suite failed on an ignored CLI-sibling DLL from nightly 331; its bytes were preserved outside the checkout before staging the fresh matching ordinary runtime and rerunning the complete suite successfully. A scratch CMake long-path attempt and direct Python import-path attempt also failed before their corrected executions. This is focused Windows/Python/Web evidence, not a new complete repository validator or iOS simulator pass. Actual iOS simulator evidence and an official post-fix SDK release remain task #625 completion gates.

Visual evidence: inspected D:/code/.automation-evidence/stash625-integration/windows/present-only-physical-poison.png (red logical canvas within fully initialized black physical margins) and it-009-recovered-valid-frame.png (valid scene recovered after malformed submissions). These stills do not establish motion or lifecycle timing.

Theory gained: test instrumentation changes binary identity while preserving source compatibility identity. Distinct paths, compile flags, exports, and hashes distinguish variants; a matching release/fingerprint lets both exercise the same loader contract. A CLI-sibling runtime takes priority over an environment path, so fresh native validation must provision the matching sibling as well.

## 2026-10-07 - Maddox #832 scalar math and short f64 text

Added the shared f32/f64 scalar math API, with signed-zero, NaN, infinity,
power-domain, and rounding behavior, plus its current tolerance bounds. Decimal
float literals default to f32, so callers use explicitly typed f64 locals when
they need wider overloads. Integer powers use a bounded 32-step repeated-square
path; floating powers with negative bases require integral exponents. The
sample's added f32/f64 math and short-text assertions run before the unchanged
13-value f32 raw-bit digest `-1430176193`.

Added `ascii_write_f64_short`, `ascii_from_f64_short`, and
`ascii_append_f64_short`, including precision `0..6`, magnitude-based fixed or
scientific notation, carry behavior, lowercase specials, unsigned signed-zero
output, and full-capacity transactional rejection. It stages digits as local
integers, then writes to the destination after capacity preflight, preserving
the caller-owned buffer contract.

Focused validation: `python tools/cargo_cache.py run -- cargo test -p stasis --test stasis_behavior_suite -- --test-threads=1 --nocapture` passed 22 math and 7 numeric-text assertions in 48.645 seconds. The recorded receipt is `D:\code\.automation-evidence\nightly-20261007\math832\focused-final\run-format-refactor\result.json`. The source snapshot reviewed here had `src/stdlib/math.stasis` SHA-256 `801FA3722E0E91815095795F60914393A45F06E9B132B7910CC71EC6887B0327` and `src/stdlib/stdlib.stasis` SHA-256 `09FCBBFD89EECA84BF50E9320DBE7276992E085C4CC947C05097BD91C8C203A8`.

This is bounded focused evidence. No final exact-source JIT/native AOT/Wasm/Android/iOS parity matrix, complete repository validator, hosted gate, or nightly publication pass is claimed here. The separate numerical-review artifacts at `D:\code\.automation-evidence\nightly-20261007\math832\numerical-review\review_final.md` and `review_rounding.md` are review evidence, not backend executions. Final identity-bound backend, full-gate, and hosted receipts will be recorded with the reviewed PR and Maddox ledger when they are available.

The desktop presentation prerequisite was also rechecked: its recovery seam waits for matching physical, drawable, native, and readback state across three continuous observations spanning 500 ms, with a five-second bound; existing pixel and counter assertions remain. The exact four-test target and five fresh whole-target processes passed. This prerequisite result does not establish math parity.

Visual evidence: inspected `D:\code\.automation-evidence\nightly-20261007\math832\post-fix-five-full-recovery-fresh\run-5\artifacts\seam-tests\present-only-physical-poison.png`. It shows the red logical rectangle with black physical margins and no magenta contamination for the desktop presentation prerequisite; it is not a visual test of scalar math.

Theory gained: the base argument selects the power result lane, while explicit local types make f64 intent visible before overload resolution. Relative error alone can misstate subnormal behavior, so the shared oracle pairs it with an absolute minimum-subnormal allowance and a separate zero/subnormal classification check.

Good: one shared Stasis oracle covers both precision lanes and exact ASCII output before the retained digest, while focused evidence has a concrete bounded receipt. Bad: focused host evidence and numerical review do not yet prove the final artifact on every backend. Adjustment: finish the source/vendor freeze, then record exact-source backend receipts separately and keep the focused result clearly bounded.

The packaged mobile check exposed a separate runtime parity gap in indexed text
views. An unchanged Android sample returned 21; a temporary diagnostic narrowed
the failure to comparison with the literal `1.00e-300`. The destination had
length 9, a NUL terminator, and first byte 49, while the literal's first indexed
byte read as zero. Desktop indexed loads already resolve unbound literal hashes;
the mobile loader omitted that lookup. The repair gives registered integer,
byte, and UTF-16 arrays priority, including out-of-range reads, and resolves
literal bytes only for an unbound field-zero view. It adds no ABI export, layout,
capacity, or format version.

The regression first failed through both the native runtime contract and a
generated Stasis executable linked to the real mobile runtime. The generated
fixture checks valid ASCII and UTF-8 indices; native contract checks cover
unsigned bytes, field selection, bounds, and registered-array collisions.
Language-level bounds traps remain separate from the native accessor's zero
result. Temporary diagnostic instrumentation is removed from the production
sample. Final mobile, merge, and subsequent official-nightly receipts remain
external acceptance gates recorded with PR #917 and the task ledger.

Theory gained: a text-view argument carries a hash that can name either an
array or a literal. Runtime array registration must win even when an index is
outside that array; only an unbound view may resolve the literal table.

Good: controlled original-versus-diagnostic Android runs localized the failure
before changing math kernels. Bad: host parity checks did not expose the mobile
literal lookup omission. Adjustment: retain a generated executable regression
for indexed literal arguments and require packaged mobile acceptance before
merging this slice.

## 2026-10-07 - Maddox #833 browser ad lifecycle and portal profiles

Added typed ad-task and portal-lifecycle modules, native/JIT/AOT/mobile unavailable
stubs, Web request/poll/release handling, four portal profiles, deterministic
upload ZIPs, and a no-SDK default. Browser requests remain asynchronous: the
frame pump and guest polling continue while the guest blocks simulation. Rewards
require provider-specific proof and are consumed once. The direct Web package
selects one portal SDK; native desktop/mobile LAN guest bundles remain plain Web.

Validation before the final user-facing message tweak: the full Web Node suite
passed 279/279 and the focused ad lifecycle suite passed 34/34. After the tweak,
the focused audio/runtime suite passed 20/20. Native unavailable
coverage passed 1/1 each for the dynload shim, JIT execution, linked Windows AOT
executable, and generated mobile AOT runtime seam. The fresh Windows CLI build
was `082f3ff3a66daa5062253ad6cd56f276eb2f0187e631d07d583802e2ab320b63`;
fresh `none` and all four portal development packages completed with exit 0 and
left the installed CLI unchanged. The packaged Wasm hash was
`dd5e37a5ef52e5bef119323d131cec89e0a3e0f421dc2bd171bfa4ed620982fa`.
The friendly adapter-import failure message was then checked with a new CLI
build (`fc1903518e03d51d2367ba1d2692d9d8441bf9f4a5964b5f1decd65dbcf1eb0a`), a
fresh GameMonetize package, and a new Chrome 404 run.

Real Chrome 155 CDP acceptance used deterministic SDK fakes intercepted at the
selected provider's actual script request; no SDK globals were preloaded. The
`none` build requested no SDK and returned `Unavailable` with no handle. All
four selected profiles made exactly one selected SDK request. CrazyGames and
Poki reported start/terminal callbacks and lifecycle boundaries; GameMonetize
reward requests were explicitly unavailable; GameDistribution's mouse and
390x844 Chrome touch-emulation paths both issued `showAd` inside a trusted
pointer-up while user activation was active. The GD browser run proved that a
promise without `SDK_REWARDED_WATCH_COMPLETE` grants zero, while proof followed
by a rejected promise remains consumable exactly once. Audio acceptance used a
real `AudioContext`: it resumed from the trusted gesture, suspended on actual
ad start, resumed on completion, and preserved an independently suspended
context. Requesting/playing frames held the simulation counter steady while
poll/render counters advanced; completion and no-fill resumed without catch-up
or replaying a held key. The optional CDP hidden/visible transition was skipped;
visibility lifecycle behavior has Node coverage, but this run makes no claim of
real-browser visibility-transition acceptance.

Separate real-browser failure runs returned to a playable state with
`mainResult=0`, guest `Unavailable`, no open handle, no gameplay block, and
continuing simulation/rendering when (a) the selected GameMonetize SDK script
failed to load and (b) the actual dynamic `ad_lifecycle.js` request returned
HTTP 404. Both paths executed no SDK break. The primary-source notes and product
docs state the user-selected GD policy: the global reward event belongs to the
latest issued rewarded call until its owner is released/reset/disposed/timed
out or a newer rewarded call is issued. The event has no documented ID, order,
or delay bound, so a late completion from an older call can be attributed to a
newer one; no vendor correlation guarantee is claimed. GameMonetize rewarded
remains unsupported.

The complete `tools/validate_repo.sh` attempt at the recorded baseline reached
its 900-second process-tree limit and is incomplete, not a pass. Bounded
remaining coverage shards passed, but exact-final-source validation still must
run after the focused commit. Actions was confirmed disabled, so no hosted
workflow was started. No live portal account, ad fill, submission approval,
publication, or supported release was tested; the nightly dependency is still
blocked by #832. The unreleased branch therefore does not establish downstream
#834 readiness.

Visual evidence: PNGs and actual timestamped Chrome screencast MP4s were captured
for the full matrix under
`D:\code\.automation-evidence\nightly-20261007\task833\browser-acceptance`.
Captured stage frames include `none-noaudio-mouse-JX1dhZ/frame-02.png`,
`crazygames-audio-mouse-K1aRpa/frame-02.png`, `frame-03.png`, and `frame-06.png`,
`gamemonetize-noaudio-mouse-ckoMeE/frame-02.png`, `frame-03.png`, and
`frame-06.png`, `gamedistribution-noaudio-mouse-cgtifK/frame-02.png`,
`frame-04.png`, and `frame-08.png`, the corresponding touch stages in
`gamedistribution-noaudio-touch-UhtQdP`, `poki-noaudio-mouse-84bLaz/frame-02.png`,
`frame-03.png`, and `frame-06.png`, SDK-failure `frame-02.png` in
`gamemonetize-noaudio-mouse-m5pfwB`, and module-failure `frame-02.png` in both
`gamemonetize-noaudio-mouse-7P1xsY` and the friendly-message recheck
`gamemonetize-noaudio-mouse-oJlSxV`. Each run directory contains `browser.mp4`,
encoded from real screencast timestamps; durations range from 0.65 to 17.31
seconds. Root directly inspected representative none, CrazyGames, GameDistribution
desktop/touch, SDK-failure, and pre-fix module-failure frames/MP4 samples; the
browser owner inspected the refreshed friendly-message frame. The remaining
captured media is available but is not claimed as individually reviewed. SDK
fakes prove local host behavior only, not live vendor ad delivery.

Theory gained: request acceptance, physical ad start, provider resume, and reward
proof are independent observations. A host can keep the browser frame pump
running while Stasis blocks only simulation, and a reward token should be
consumed only after explicit provider evidence. Untagged global callbacks with
no correlation contract set a real cross-request attribution limit that local
generation counters cannot remove.

Good: focused cross-backend contracts, four fresh packages, real browser
pointer/touch/audio paths, failure recovery, and visible motion evidence are
recorded. Bad: the full repository validator, hosted checks, portal approval,
and a published release are still outstanding. Adjustment: refresh artifact
identity from the focused commit, run final bounded validation, and keep #834
blocked until the supported release and payload verification exist.

## 2026-10-08 - Workshop render budgets (#836)

Set the configured Android Workshop render ceilings to P50 4.0 ms and P95
14.0 ms in the reusable device seam workflow and its contract assertions.
Nightly acceptance reuses that workflow. The measured baseline remains
historical evidence; sampling, retries, comparison and other budgets stay intact.
Validation: the task-specified Android emulator, PR seam placement and Android
release-shell Python contract suites; git diff --check.
Visual evidence: not applicable (configuration only).
Theory gained: the reusable device workflow owns the CI budget; documented
baseline measurements do not define the user-selected acceptance limits.

## 2026-10-08 - Maddox #815 standalone desktop adapter contract

Added a real CLI regression for an adapter-enabled v3 desktop project whose
guest exposes only `main()`. Against the frozen pre-fix source, the exact test
showed `package --target desktop --development-build` returning success and
publishing `dist/standalone_adapter_probe-desktop` while silently ignoring the
adapter. With the guard, the named test passes by asserting the exact
engine-callback diagnostic, no published adapter output, and success for the
adapter-free standalone baseline.

The implementation guard uses the existing engine-mode predicate: an
adapter-enabled desktop AOT build requires both a zero-argument `tick()` and
`render`. It runs before choosing the engine or standalone packaging branch.
Web and mobile packaging enter their target-specific flows before this desktop
AOT path. No visual runtime behavior changes.

Visual evidence: not applicable; this slice rejects an invalid desktop package
before publication and does not alter rendered output.

Theory gained: desktop adapter registration is meaningful only when the guest
provides the engine callbacks the adapter pumps. A successful standalone
package with a declared adapter is therefore a contract violation, while an
adapter-free standalone package must remain publishable.

Good: the real source-built CLI now rejects the incompatible package and keeps
the plain-standalone path working.
Bad: the first Windows adapter acceptance run exposed that its test harness
copied the stamped CLI without its required sibling graphics runtime, before
the first package could be generated.
Adjustment: stage the freshly built matching runtime beside the isolated CLI;
the two-generation lifecycle acceptance is pending on the frozen source.

## 2026-10-08 - Maddox #784 bounded two-bone IK

Added `Rig2D.solve_two_bone()` for a direct upper/lower chain. The lower bone's
local translation supplies the upper-link vector; its local X axis supplies the
virtual lower link. The solver validates the cached chain and inputs, projects
targets to the reachable annulus, applies the upper local-angle limit, recomputes
the elbow from its preserved offset, then aims and constrains the lower angle.
Invalid input leaves the rig unchanged. The Stasis behavior suite now covers
direction/radius/bend sweeps, nested and rotated parents, non-axis offsets,
reach boundaries, equal-link root targets, seam/wide arcs, post-clamp aiming,
and atomic rejection. The same deterministic sweep runs as a JIT, linked-AOT,
and Node-Wasm oracle.

The RED seam first failed because the public method did not exist. The solver
snapshots only the scalar FK and local fields it needs, then defers its two
local-angle writes until validation and calculations pass.

Validation: signed-required `python tools/cargo_cache.py run -- cargo test
--package stasis_compiler --test rig2d_jit_aot_seam -- --test-threads=1`; 3/3
Rust tests passed, including all 21 Stasis behavior cases and JIT/linked-AOT/
Node-Wasm oracle parity. The existing MSVC 14.44 linker and Rust sysroot
`gcc-ld` were added to PATH only for the test process. Documentation and
formatting checks remain part of final review.

Visual evidence: not applicable; this is renderer-independent pose math with no
user-visible graphics change.

Theory gained: a child's parent-relative offset is the geometric upper link,
while its frame angle controls a virtual distal X axis. The `(3, 4)` offset sweep
confirmed that compensating for the offset bearing preserves endpoint reach
under rotated roots and nested parents. This predicts that any translated or
rotated parent hierarchy should behave identically when the caller runs FK
before and after the helper.

Good: analytic reach, bend, and limit behavior now stays inside the existing
stdlib FK representation, and one oracle executes in all three backends. Tiny
positive links remain supported while a zero upper-link offset is rejected
atomically; both joints are checked across the limit sweep.
Bad: one limit-sweep call failed frontend resolution when target arithmetic and
trig calls were passed inline, although the same call resolves with equivalent
local arguments. The first AOT attempt also lacked an inherited linker PATH.
Adjustment: snapshot only the needed scalar fields and defer writes; assign
target coordinates to local `f32` values before that call without changing
compiler resolution behavior; and add the installed MSVC and Rust LLD
directories only to the bounded test process.

## 2026-10-08 - Maddox #815 desktop package provenance receipt

Fixed the official macOS package verification failure from release run
37804747943. The current CLI emits a `native_adapter` key in the desktop
package receipt, including `null` when no adapter is configured; the verifier
previously accepted only the two-key legacy receipt. It now accepts the exact
legacy or current root shape, preserves legacy receipts only when the packaged
manifest has no adapter, and verifies configured adapter ABI, normalized
source, digest syntax, and system links against the packaged manifest. The
manifest's system-link field remains optional; current non-null receipts
require the producer's system-link object, including `{}` when no links are
configured. Source normalization follows the validated desktop target's path
dialect and the Rust producer's serializer. The verifier does not dereference
the metadata source or claim to recompute its digest because the native C
source is not present in the final package.

Validation: the current-shape RED is preserved at
`D:\code\.automation-evidence\nightly-20261008-resumed\task815\verifier-repair\red-current-null.log`;
the focused desktop receipt tests pass 2/2, the complete release provenance
module passes 36 tests, and the exact PR-CI Python step passes 60 tests. The
full `tools/validate_repo.sh` gate and a fresh official cross-platform nightly
remain pending; the prior release failure is not treated as a release pass.

Visual evidence: not applicable; this changes release metadata verification,
not rendered output.

Theory gained: the receipt's adapter source is serialized metadata, and
backslashes in a valid POSIX filename can become slash-looking text after the
producer's normalization. The producer also always emits the system-link
object, while its empty platform lists and the manifest's default field are
omitted. Validate path semantics on the manifest value, then compare the
serialized receipt value exactly instead of interpreting it as a second
filesystem path.

Good: current and legacy receipts are both checked against the packaged
manifest, while ABI, hash, required system-link object, link enums, duplicates,
and capacity remain fail-closed.
Bad: the existing verifier rejected every current receipt before checking its
contents; the first path attempt also rejected valid POSIX backslash metadata.
Adjustment: validate the new root field and metadata contract explicitly,
require a validated target for configured adapters, and keep source digests
syntax-only when the packaged source is unavailable.

## 2026-10-08 - MaddoxTasks #268 browser playground

Implemented bounded virtual-project compilation in the browser compiler, an editor
with shared-lexer highlighting and compiler-backed completion, production Web-host
preview, transactional same-layout state-preserving swaps, safe PNG/SVG import, and
static ZIP export. Compiler analysis has isolated buffers, UTF-16 ranges, qualified
type identity, incomplete-draft recovery, and no retained symbols from deleted files.
The original ABI v1 fixed-sample request remains compatible. StaticWasm owns the
StasisLang.com route and its existing Cloudflare Git deployment integration.

Validation: compiler library 19/19; focused editor/runtime Node 12/12; existing Web
runtime 283/283; fresh wasm32 release core; fixed-sample Chrome smoke; standalone
Chrome acceptance (109 frames); site-wrapper acceptance (111 frames). Browser
acceptance covers completion keyboard insertion, canonical state/hook execution,
all rollback cases, overlapping sessions, PNG/SVG rendering, independent exported
WebGL2 execution, and zero application-server requests after readiness. Formatting,
syntax, action-version policy, and diff checks pass. Independent review findings
for session publication, qualified types, enum variants, and keywords were fixed.

The local full validation gate exposed an installer staging omission (fixed by
PR #922), an audio-stripping regression (fixed and exact owning test passes), and
stale native test artifacts. Fresh private native artifacts passed the display
seam; the hot-swap seam requires a matched CLI/runtime fingerprint. The final
matched native gate remains a separate pre-push check, not a claimed pass here.

Visual evidence: inspected `D:/code/.automation-evidence/task268/site-reviewed-editor/`
`syntax-highlighting-autocomplete.png`, `uploaded-asset-game.png`, and
`exported-asset-game.png`; decoded and inspected a frame from
`playground-acceptance.mp4`. They show the embedded editor, signature suggestions,
the running production renderer, and both imported images in the exported game.

Theory gained: canonical state migration and host resource lifetime are separate;
same-layout swaps preserve user bytes but must not rerun resource initialization.
Good: candidates publish only after restore and an effect-free hook succeed.
Bad: replacing a mounted iframe resets its browsing context, and matching bare
type names loses imported-module identity.
Adjustment: retain the winning mounted frame, use request tokens for publication,
and resolve completion types by their defining file as well as their name.

The full workspace gate exposed two Web packaging regressions in the playground
host: its import allowlist retained stripped input names, and its collection-view
ABI variable no longer matched the immutable boot contract. Input names now carry
the existing import-stripping markers, and compatible swaps retain the boot-time
collection ABI. The owning Web package tests remain the acceptance oracle; they
are rerun before push rather than weakening their expectations.

Theory gained: optional host imports must share the packager's feature boundaries,
while a compatible state swap cannot change the collection ABI. Good: packaging
tests caught both regressions. Bad: browser-only validation missed stripped
production packages. Adjustment: include the owning package suite in this slice.
Visual evidence: the final staged-site editor and image captures under
`D:/code/.automation-evidence/task268/site-final-git-build-passed/` were inspected;
the browser receipt records successful completion, swaps, assets, export, and zero
HTTP application requests after readiness.

## 2026-10-09: direct UTF-8 integer conversion and Pong receiver APIs (#838)

Pong formats each score directly into one bounded UTF-8 scratch buffer with
`buffer.from_i32(value)`. ASCII and UTF-8 share the concise method name through
normal typed overloads; their buffer representations remain distinct for call
arguments, typed lets, assignments, and returns. Explicit `from_ascii` copies
ASCII into UTF-8. Scalar numeric conversion statements retain their existing
fallback behavior. Legacy function-form aliases remain available.

The direct formatter uses negative-domain arithmetic for `i32::MIN`, checks
capacity before writes, and synchronizes the terminator and byte/character
lengths. Receiver normalization now uses the semantic walker before graph and
effect analysis so imported methods on global/nested buffers remain reachable.
Generated overload names already include receiver/parameter types; no ranking
rule or text-specific naming mechanism was added. No host ABI changed.

Validation: exact Linux core Cargo gate passed 1,246 tests across 44 suites,
plus the focused diagnostic-order regression. Final numeric integration passed
9/9 on Linux and Windows host, including linked native AOT and executable Wasm;
the fresh CLI passed 8 numeric-text tests. Node playground/publication tests
passed 24/24. ABI and host-runtime contract audits passed 964 and 1,150
comparisons; 69 tooling/policy tests passed. Fresh Wasm compiler bundle SHA-256:
`0b526b4fee3115dfb175e0bd5e69c3ada3dec092320ea9f7b13accfefc68420f`.
Full Chrome acceptance passed scoring, restart, hot swap, rollback, asset import,
ZIP export, and exported-game boot, with zero failures or post-readiness requests.
All six independent review personas returned GREEN. The user requested
consolidation into existing Pong PR #926 rather than a stacked PR.

Visual evidence: inspected starter, game-over, restart, and exported Pong PNGs
under `D:/code/.automation-evidence/nightly-20261009/task838-browser/`, plus decoded
frames from `pong-multistep-export.mp4` (H.264, 1440x960, 211 frames, 10.55 seconds).
They show font scores, the CPU's five-point win/restart message, restarted play,
and the exported game's sprites and scores.

Theory gained: source overload selection and generated symbol identity are
separate stages. Distinct text-family compatibility selects the right overload;
normalizing receiver calls before graph analysis preserves their executable
bodies. Adjacent receiver APIs should reuse that path rather than infer identity
from method spelling.
Good: executable backend tests caught both reachability and text-layout mistakes.
Bad: an initially broad Wasm argument guard rejected existing numeric widening.
Adjustment: validate the specific representation boundary before encoding and
retain the established contextual encoder for numeric conversions.

## 2026-10-09: bounded browser ad loading (#847)

Accepted ad requests wait five seconds without loading evidence. Documented
GameDistribution progress sets Loading=6 and starts a fixed 30-second budget;
playback clears that budget. Existing state values are preserved. Explicit
errors/cancellation settle promptly. A timed-out public request cannot regain
reward eligibility, while late physical playback still owns the provider slot
and pauses the game. A GameDistribution `SDK_ERROR` fails the public handle but
keeps its issued call reserved until the promise settles and any observed pause
resumes, or an ad-specific terminal event arrives. Previously verified reward
proof survives provider errors.

Validation: deterministic host-clock tests cover both deadline boundaries,
repeated progress, actual playback, cancellation, late callbacks, and reward
proof. SDK error tests cover reservation through handle release or guest reset,
late playback, resume, and promise settlement. Fresh native JIT and linked AOT
Loading fixtures pass. The generated mobile seam remains blocked by an existing
non-ASCII-to-ASCII fixture expression.
The fresh verified SDK browser sample receives Loading=6 and blocks simulation.
Exact test receipts and final source identity are recorded in PR #928.

Visual evidence: inspected Loading/Playing PNGs and browser.mp4 frames under
`build/task847-web-ad-browser-acceptance/gamedistribution-noaudio-mouse-IMOiHC/`.
They show gesture activation, frozen simulation while loading/playing, and
resumed simulation on terminal outcomes; exact time budgets use host-clock tests.

Theory gained: loading evidence, physical playback, and verified reward proof
are separate signals. The browser sample and late-callback tests support keeping
their ownership separate; additional providers should promote Loading only from
documented progress events.
Good: fresh browser evidence exposed a stale timeout message on late playback.
Bad: the first provider-error implementation erased already verified proof.
Adjustment: test reward evidence independently of request outcome and timing.

## 2026-10-15: action-only receiver API migration (#839)

Removed redundant receiver-family prefixes across the public standard library
and migrated maintained samples, tests, documentation examples, editor and
playground callers, and generated vendor snapshots. This is an intentional
source-breaking rename with no permanent compatibility aliases; host extern
symbols and ABI contracts remain stable. Calls now resolve from the typed
receiver and selected declaration identity, including imported overloads.
Sprite and SpriteSheet asset metadata stays attached to the selected loader,
and render analysis treats only exact trusted draw and loader declarations as
known behavior. The 48-entry mapping and real name collisions are recorded in
`docs/receiver_api_migration.md`.

Validation so far: all six maintained consumers passed using the fresh Windows
CLI, with `stasis --workspace <path> check`:

- `& 'D:\code\StasisLang\build\codex-cargo-target-windows\debug\stasis.exe' --workspace 'samples/asset_breakout' check`
- `& 'D:\code\StasisLang\build\codex-cargo-target-windows\debug\stasis.exe' --workspace 'samples/brickout_defense' check`
- `& 'D:\code\StasisLang\build\codex-cargo-target-windows\debug\stasis.exe' --workspace 'samples/generics_collections' check`
- `& 'D:\code\StasisLang\build\codex-cargo-target-windows\debug\stasis.exe' --workspace 'samples/swarm_field' check`
- `& 'D:\code\StasisLang\build\codex-cargo-target-windows\debug\stasis.exe' --workspace 'samples/ui_gallery' check`
- `& 'D:\code\StasisLang\build\codex-cargo-target-windows\debug\stasis.exe' --workspace 'mobile/android/app/src/main/assets/workshop_sample' check`

`python samples/brickout_defense/tools/build_asset_catalog.py` verified 738
recovered files, 622 images, and 597 animation frames. The asset manifest
verified with `python samples/brickout_defense/tools/build_asset_manifest.py`
for 622 images, 3 preserved font masters, and 6 audio assets (631 entries).
All six vendor snapshots report the same current hash:
`9248c6b1aad1d868abfd58516de721d643586854a5d42df6b2145b4f05ba1175`.

Validation also passed: the full nightly integration suite (59 tests across 18
targets), web package suite (21 tests), Windows behavior suite (1), numeric-text
JIT/AOT/Wasm (1), resolved-call JIT/AOT/Wasm dispatch (1), unrelated-enum
backend rejection (1), and the focused text-array metadata regression (1). ABI
and host-runtime contract audits passed 981 and 1,167 comparisons. The fresh
Wasm bundle SHA-256 is
`c0033d66687067cc0fe4c19ec225266eae26896ddbfa0848a41c184887aef391`.
Chrome smoke and full acceptance passed with 137 captured frames, a 657,635-byte
export, zero errors, and zero post-readiness requests. The final exact Linux
core CI rerun passed 1,876 Rust tests across 48 suites and all seven architecture
characterization commands. The full GitHub Nightly Release run is pending
PR/merge.

Theory gained: method spelling does not carry enough identity for overloaded
APIs; the receiver type and selected declaration must stay available through
analysis and backend dispatch. Extern declaration identity also cannot use
TypeIds from a particular compiler context: stable keys use canonical declared
type spellings, while each backend binds that declaration to its own typed ABI
signature and selected physical symbol. Collection metadata should derive text
array lanes from the canonical array model, where ASCII/UTF-8 index as `u8`,
while preserving declared nominal identity and without changing ABI widening.
Good: maintained consumer and backend tests caught stale names, asset identity
loss, and contextual return-type mistakes.
Bad: table-local TypeIds and bare receiver spellings each lost declaration
identity in a different analysis stage.
Adjustment: keep stable extern declaration keys separate from backend-bound
typed signatures, and reuse canonical TypeTable array indexing for element
metadata.
Visual evidence: inspected current game-over, restarted, exported Pong, and
exported-asset PNGs plus frames 1, 5, and 9 decoded from `browser.mp4` under
`D:/code/.automation-evidence/nightly-20261015-task839-browser/`.

### #839 nightly follow-up: packaged-assets sprite reference

The full Nightly Release on merged PR #929 reached IT-021 and rejected the
packaged-assets sample assigning `Sprite.reference(): SpriteRef` to an `i32`
global. The strict compiler result check was correct. Migrated that global,
its initialization and render validity test to `SpriteRef`/`SpriteRef.Invalid`,
matching the desktop manifest asset seam. The separate Windows IT-015 fixture
also now retains `SpriteRef`. Native telemetry still reads the same i32 ABI
lane; no compiler coercion or safety check changed.

Reproduced the exact `package-mobile --target android-x86_64 --out d
--development-build` failure with a fresh copy of the sample and canonical
stdlib. After the migration, that command passed and emitted the Android AOT
objects and published binding manifest. Canonical Stasis formatting, diff
checks, runtime ABI (981 comparisons) and host-runtime contract (1,167) passed.
The exact Windows `cargo test -p stasis --test mobile_packaged_assets_seam --
--test-threads=1 --nocapture` passed against the checked native SDL runtime,
with the existing host signing identity required. It verified linked AOT,
packaged image/font/audio content, native handles, offline mixing, and render
trace. All 34 Windows ABI regression tests passed, including the updated
fixture mutation oracle. The full nightly device/packaged execution gate
remains pending the follow-up.

Theory gained: a host's raw telemetry storage type does not define the source
type of an opaque handle. The existing desktop seam demonstrates typed source
handles with unchanged native i32 observation.
Good: the full nightly exercised a packaged sample absent from the local core
suite and caught an incomplete nominal-type migration.
Bad: migrating receiver spellings alone missed the sample's stale i32 handle.
Adjustment: validate maintained packaged consumers, including their typed
destinations and invalid sentinels, rather than only migrated call names.
Visual evidence: not applicable to the three-line type/sentinel correction;
Android device rendering assertions and capture remain a pending nightly gate.

### #839 nightly follow-up: process-scoped Android bounds evidence

Staged Android generics acceptance captured 2,758 all-buffer log lines, above
the 2,500-line app-log budget. The target process emitted one correct SIGILL;
most extra records came from unrelated Android/Google services. Bounds probes
now identify the unique initialized/index PID and validate its complete records,
including continuation lines, under the unchanged 2,500-line/1,000,000-byte
limits. Raw device snapshots remain separate diagnostic artifacts. Existing
receipt fields refer to the process slice with an explicit scope; raw paths
and metrics are additive. Signal/index/PID identity, no post-trap frames,
Java/abort rejection, process exit and no-restart checks remain mandatory.

The focused Windows suite passed 76 tests; the final Linux focused and
downstream batch passed 145 tests. Replaying both original failed-run captures
passed: low PID 4242 had 247 process lines/29,906 bytes; high PID 4420 had 248
process lines/30,012 bytes. The canonical PID parser accepts both padded short
tags and unpadded long tags, so foreign records cannot become continuations
and unpadded app records cannot escape the budget. Native continuation lines are
retained; no tail truncation or raised cap hides excess app output. The full
merged-source nightly remains pending.

Theory gained: a process-output budget must follow process identity rather
than a shared device buffer. Raw capture and validated app evidence serve
different purposes and need distinct paths and metrics.
Good: archived logs distinguished a valid bounds trap from unrelated log noise.
Bad: the old all-buffer line count treated other services as app behavior.
Adjustment: scope complete records before applying app budgets and preserve
the raw snapshot for diagnosis.
Visual evidence: inspected the archived Android generics `stable-frame.png`
under `D:/code/.automation-evidence/nightly-20261015-839-staged-android-evidence/`
(`android/bundled/runtime/`); it shows the expected green rectangle and fitted
dark viewport before the separate bounds probes. New device execution remains
a pending full-nightly gate.

### #840: scalar field defaults and state-owned Pong settings

Scalar struct and global-block fields now accept checked compile-time defaults.
A separate typed initialization plan carries exact value bits and declaration
identity across JIT, native AOT, and Wasm without entering persisted state layout
or compatibility digests. Fresh storage and supported migration additions/growth
receive incoming defaults; compatible live values remain intact. Unsupported
runtime expressions and unallocated nested-array lanes fail at their source.
The existing conservative enum-collection migration policy remains in place.

Pong now owns its seven tuning values in nested PongSettings. Window dimensions
and win score remain i32; geometry stays f32. Explicit i32_to_f32 conversions use
the existing function form for nested field expressions. Scancode IDs, sprites,
font scores, first-to-five behavior, restart, and offline export are preserved.

Validation: exact Linux PR CI passed workspace all-target tests, the 349-test CLI
library suite, the 250-test CLI command suite (one existing provenance exclusion),
Rust formatting, and all seven architecture commands. Compiler unit tests passed
795/795. Fresh Linux and required-signed Windows executions passed both shared
JIT/linked-native-AOT/Node-Wasm fixtures, including all seven scalar widths, exact
float bits, generic defaults, enum initialization, u32 negation, f64 precision,
compatible default edits, and supported field/growth migration. Runtime ABI and
host contracts passed 981 and 1,167 comparisons. Node playground/swap tests passed
25/25. Canonical Stasis formatting and diff checks passed.

Fresh browser compiler: 3,183,658 bytes, SHA-256
653d62ace2fc08b532d8230d1446819f755b73f59cfc94bbc2312e5736f6b9cb.
Actual Chrome smoke and full playground acceptance passed with 127 captured
frames and a 657,067-byte offline export. A full merged-source nightly is the
remaining post-merge gate.

Theory gained: declaration defaults describe creation of owner storage; they do
not describe its current value or layout identity. The default-only cache test
refreshes plan bits while preserving function parsing/HIR and layout digest;
actual migration preserves live values while initializing new lanes. Future
constant namespaces can feed the same checked plan without changing state ABI.
Good: real executable and browser checks caught unsigned compatibility and
nested-field conversion assumptions that source-pattern tests missed.
Bad: the first migration fixture combined enum lanes with a deliberately
unsupported layout change, and an AOT byte test retained its old enum path.
Adjustment: separate fresh enum initialization from supported migration and
preserve existing replay/bitwise oracles while testing canonical conversions.
Visual evidence: inspected starter-pong-game-over.png (0:5 and restart prompt),
starter-pong-restarted.png (0:0 and resumed ball), exported-starter-pong.png
(offline assets and play), and browser.mp4 via decoded frames at 1/5/9 seconds
(Pong, live-swap scene, imported assets), all under
D:/code/.automation-evidence/nightly-20261015-task840-browser/.

## #841: state-owned tuning in fresh projects and executable defaults lessons

Fresh project agent/architecture guidance now puts runtime tuning in coherent owned
state, uses bools/enums for state choices, and reserves constants for compile-time
requirements and immutable external contracts. It explains new-storage defaults,
compatible live-state preservation, supported explicit migration, and external-resource
updates. Canonical embedded sources and packaged knowledge agree; generator behavior,
templates, and the minimal scaffold remain unchanged.

The maintained Pong lesson nests declaration-defaulted court settings and tests fresh
values, configured bounds, reset preservation, scoring once, and derived-center movement.
The state-owner TowerRules lesson and quick-reference AgentSettings example now have
matching compiler-checked backing source. Their exact-excerpt checks are retained.
The post-#840 Windows nightly also exposed a test-only object-reader assumption: COFF
and Mach-O do not supply data-symbol sizes through the locked object reader. The AOT
oracle now uses explicit ABI extents for those formats, validates reported sizes where
available, and reads strict checked section ranges. All byte and layout assertions remain.

Validation:
- Rust/Stasis formatting and final diff checks passed.
- Full Linux CLI executable suite: 250 passed, one official-provenance test filtered
  exactly as in CI. Exact nightly integration: 59 passed, including all 41 CLI tests.
  Separate web packaging: 21 passed in 651.49 seconds, within the 900-second limit.
- Fresh source-built CLI generated new/init projects; inspected guides and packaged
  README, checked canonical content, formatted/checked/tested both, and ran the new
  starter headlessly. Copied packaged examples: 35 tests passed across eight files.
- Focused AOT storage oracle passed on Linux; the exact required-signed Windows compiler
  command passed 1080 tests (986 unit and 94 integration), including the previously failing oracle.
- Runtime ABI: 981 comparisons passed. Host runtime contract: 1167 comparisons passed.
- Six independent reviewer personas are green. Full merged nightly remains pending
  post-merge and must be verified before the current run is reported complete.

Theory gained: defaults initialize owner storage once; tuning then remains ordinary live
state. The configurable-court test and eight-lane defaults test support that mapping.
An adjacent change to a source default should affect new storage without resetting an
existing compatible game. Object-file metadata must be interpreted by format; initialized
bytes and explicit language ABI widths remain the portable validation contract.

Good: new guidance and behavior assertions failed before implementation, and exact
nightly checks caught documentation drift and the platform-specific oracle assumption.
Bad: #840's defaulted snippets were changed without updating all executable backing files,
and its object-byte helper assumed ELF symbol metadata on Windows.
Adjustment: validate every packaged Stasis fence against real examples and keep object
inspection explicit about each format's available metadata.

Visual evidence: not applicable to this documentation, headless lesson, and test-only
oracle change. Prior #840 Pong PNG/MP4 acceptance evidence remains recorded above.

## #842: typed compile-time constant groups

One-level `const GROUP { MEMBER: Type = value; }` declarations now resolve through
qualified local and imported names. Parser-owned source identities feed the shared
compile-time index, generic evaluation, typed HIR, and exact JIT dependencies.
Groups create no runtime object or storage. Flat declarations remain supported;
namespace ambiguity, missing members, value shadowing, duplicates, invalid unused
initializers, and assignment to members receive deterministic source diagnostics.
String constants retain literal ASCII/UTF-8 view semantics. Asset discovery consumes
resolved string operands, including imported groups and receiver-form loader calls.
Formatter, grammar, browser/workshop tooling, language service, and reference docs
now agree on group visibility and source ownership.

Validation:
- Exact Linux CI workspace command: 1341 tests passed across 49 targets; exact CI
  formatting and diff checks passed. No lingering Linux test executables remained.
- Real JIT, linked native AOT, and Node/Wasm execution passed on Windows and Linux.
  Fixtures cover imported array capacity, scalar and enum lanes, strings, unsigned
  boundaries, and f64 precision. Group semantics: 18 passed. Frontend: 261 passed,
  including the existing 9999/10000/10001 step and dependency-depth boundaries.
- Incremental JIT changes execution and recompiles callers for a referenced member;
  sibling and same-spelling other-module edits reuse code. Asset tests: 17 passed,
  including source spans, explicit manifest resolution, and JIT/AOT parity.
- The characterization update changes only Wasm's run-local array TypeId 8 to 10;
  every other recorded fact, layout, generated-code fact, and result is unchanged.
- Windows preflight passed ABI 981/host 1167 comparisons, architecture checks, and
  policy tests. Workspace validation completed in commands bounded to 900 seconds:
  core 1556 tests across 49 targets (including 998 compiler unit tests); application
  library 373, CLI 250, and all desktop/mobile seams; CLI integration 46, web package
  21, web replay 1, desktop adapter 1, and launch matrix 11. The latter builds and
  executes fresh native packages. The complete Stasis behavior suite also passed.
- Signed ordinary and isolated presentation-poison runtimes share the documented
  local source fingerprint; flags, exports, and distinct hashes were verified.
  Hot swap observed 59 frames with no mixed-generation frames. The existing host
  SpriteRef extension and duplicate-variant diagnostics retain their semantics.
- The quick-reference group is an exact excerpt of the shipped, compiler-checked
  example; its test uses dependent members as real array indices. Generated
  knowledge integration and Stasis formatting passed.
- VS Code TypeScript/unit checks passed all 16 tests. Final six-persona review is
  GREEN. No lingering owned compiler/test processes remained after validation.

Theory gained: stable declaration identities are distinct from run-local TypeIds.
Resolved HIR must retain the compiler's authoritative type table; real mixed-type
execution exposed the discarded semantic clone. Long generic constant chains need
streaming evaluation with a shared declaration budget and fresh expression budgets.
An adjacent grouped literal should reuse these same identity and evaluation paths.
Source-owned enum lookup must retain the explicit canonical host extension seam.

Good: execution, exact resource-boundary tests, cache-reuse tests, and manifest
validation exposed errors before publication.
Bad: transient semantic types and a new recursive expression tree initially broke
backend identity and the established evaluation budget.
Adjustment: retain one type table, reuse streaming evaluation with shared lookup,
and verify real execution, limit neighbors, and the full Stasis behavior suite after
resolver changes. Keep documentation fences in shipped, executable examples.

Visual evidence: not applicable to this compiler and headless tooling change.

## 2026-10-17 - MaddoxTasks #843: stdlib typed constant groups

Migrated six related i32 families across graphics, external URLs, platform services,
and immediate UI to qualified typed groups. Values and types are unchanged; public
old-to-new maps document the intentional breaking names without redundant aliases.
Standalone capacities, typed enums (including Scancode), tuning state, and the host
ABI retain their existing definitions. Repository callers use the qualified names.

Validation:
- Tests-first real-library fixture failed on the missing grouped response-field
  COUNT before migration. All four grouped-constant fixtures now pass on Linux and
  Windows, including actual JIT, executed linked native AOT, and Node Wasm. The new
  fixture imports all four real modules and checks animation, safe invalid request
  paths, constant array extents/indexes, and deduplicated UI status flags.
- Exact Linux PR core CI command passed 1342 tests across 49 targets. The complete
  Stasis behavior integration passed on Windows, as did the platform-services
  mailbox consumer and generated packaged knowledge examples.
- Fresh development CLI SHA-256 f1e5ce4d28cccf434cee3a06cf8248701f54dc1d3ddf24cf304e9f241f13ba27
  refreshed all six vendor workspaces through status/update/status. Every snapshot
  reports hash version 2, current, verified pin, and no local changes, with package
  SHA-256 00040f158cab49356b8b6586ce87e3f66c62e4c5357130da256c4cadd794256d.
  An independent audit matches all 77 copied package files per workspace to source.
  The official refresh also carries previously merged knowledge improvements.
- All six workspace suites passed 44 tests across 8 files, including 14 tests in
  Brickout Defense's three files. Fresh JIT development builds passed for sprite
  animation, UI gallery, and asset breakout. Sprite animation's tests reside in the
  root behavior suite; it has no separate workspace tests directory.
- Rust and Stasis formatting, old-name source audit, and diff checks passed. ABI
  981/host 1167 comparisons passed. All six final review personas are GREEN.
  No owned compiler or test executables remained running after validation.

Theory gained: a typed constant group changes source organization while preserving
scalar contracts through imports, array extents, indexes, and backend execution.
The real-library fixture and unchanged ABI comparisons support this mapping. A new
related scalar family should use the same qualified access without runtime storage.

Good: testing actual imported libraries in both executed backends verifies the API
migration beyond source spelling. Official vendor refresh plus independent copied
content checks catches stale snapshots even under a shared development release ID.
Bad: the initial validation plan assumed a sample-local tests directory and an old
CLI test syntax; the repository's actual root suite is an integration-test target.
Adjustment: inspect each workspace manifest and the selected CLI interface before
recording validation commands, and use content hashes as vendor provenance evidence.

Visual evidence: not applicable; these API spelling changes preserve runtime behavior.

## 2026-10-17 - MaddoxTasks #844: grouped browser starters

Pong and the selectable Sprite starter use local typed SCANCODE groups with the
same i32 key slots. Existing PongSettings, state ownership and gameplay remain
unchanged. The coordinated website change will pin this exact merged source;
production deployment is tracked separately and is not claimed by this slice.

Validation:
- Tests-first starter assertions failed against the flat declarations, then all
  12 playground Node tests passed. JavaScript syntax and final diff checks pass.
- Fresh browser compiler release build completed in 51.55 seconds; official stage
  produced 3,312,948 bytes with SHA-256
  b666e63974f96fe61166f63b649e03ea754617279079840768400495fae8e87a.
  Real Chrome compiler smoke and the final playground acceptance passed.
- Final browser run captured 216 frames with no failures. It edited the actual
  textarea, compared textarea/highlight/editor source, compiled the grouped Pong,
  and byte-compared exported project/main.stasis with the displayed source.
  ArrowUp/W moved the paddle from 144 to 139 to 134. Scoring and Space restart passed.
  Two compatible swaps retained live settings/state (win score 6, player score 2,
  paddle 130); New session restored source defaults (score target 5, scores 0, y144).
- The selectable Sprite starter was generated through its real UI for the selected
  imported SVG, checked for that exact asset path, compiled to 43,950 bytes, and
  executed ArrowLeft movement 282 to 279 through HostFrame. Its exported source
  exactly matched the displayed text. Existing PNG/SVG, rollback, concurrent-session
  and exported-game checks also passed; the main export was 656,071 bytes.
- Independent final six-persona source review is GREEN. The two starter source
  changes contain no runtime fallback, aliases, or input/settings redesign.

Theory gained: a source disclosure is an executable contract across textarea,
highlighting, compiler input and exported project. Real UI edits and byte parity
checks verify this mapping; inspecting only the editor API can miss a stale view.
An adjacent starter should use its own compile metadata for state observations.

Good: actual grouped-source compilation and input events cover both changed starters.
Bad: the initial harness exercised a synthetic asset program rather than the actual
selectable Sprite starter, leaving the changed starter's execution unproven.
Adjustment: exercise each changed starter through its existing UI, exact selected
asset, native source representation and export, then inspect captured media.

Visual evidence: D:/code/.automation-evidence/nightly-20261017-task844-browser-final/
contains inspected starter-pong.png, starter-pong-game-over.png and
starter-pong-restarted.png showing the preserved game and restart sequence.
Encoded browser.mp4 was inspected through decoded frames at 1, 6 and 12 seconds;
they show Pong, live compilation/rollback and the imported-asset render sequence.

## 2026-10-17 - MaddoxTasks #845: shared SDL scancode constants

Theory before implementation: SDL scancodes are physical-key slot numbers at the
HostFrame boundary, not runtime state or a text-input API. The existing typed
constant/import path can expose the complete table without changing the 512-slot
host layout. Predict that replacing literal indexes with imported i32 members
preserves key reads in JIT, linked native AOT, and the browser.

- Added the complete 246-entry SCANCODE group to sdl_scancodes.stasis while
  retaining the existing Scancode enum. Values and order match the reviewed
  SDL 3.4.10 header (249 declarations including three excluded markers).
  UNKNOWN=0, RESERVED=400 and COUNT=512 are not indexable members. DIGIT_0..9
  are explicit legal names for SDL's numeric suffixes; LANG6..9 remain documented
  reserved named slots. No HostFrame ABI, input mapping or runtime storage changed.
- Added a pinned-header generator/checker and independent full-table oracle.
  Generation rejects changed pins/hash, unknown expressions, conditionals,
  aliases, mapped-name collisions and marker-value collisions. Its output
  round-trips through the official formatter. Eleven Python regressions pass.
- Migrated first-party samples, README, Pong and Sprite starters to shared
  imports. Kept web_export_smoke keys[9] as its custom host signal and raw ABI
  probes as independent wire-contract observations. The quick-reference A/B
  group remains an intentional declaration/sibling-reference language fixture,
  now explicitly linking the shared keyboard API.
- Shipped the short SDL guide through docs/knowledge and the actual SDK required
  document list. Its exact source excerpt has executable backing and a test
  that writes A, LEFT and neither into the real host-memory seam and calls the
  actual HostFrame.refresh path. The generated SDK knowledge gate passes.
- Updated all six existing vendor workspaces through the official CLI, preserving
  their established tracked/ignored policy. Hash-v2 status verifies current,
  pin_verified and no local changes with SHA-256
  0d9cd7a1bab476cdf9abc548ccc6ac570fab6d314093e3b89d77dfb2cd4b1c43.
  Independent root audit verifies all 80 paths and normalized source bytes in
  each snapshot; the six workspace suites pass 44 tests in total.
- Tests-first native fixtures failed on the missing imported SCANCODE owner.
  After implementation Linux JIT/linked AOT/table tests pass, as do Windows
  JIT and signed linked AOT. The exact Linux core CI command passes 1,345 tests
  across 50 targets. Windows full Stasis behavior and generated knowledge gates
  pass. Rust formatting, workflow-policy tests, ABI981/host1167 and diff checks pass.
- Real Brickout native AOT compile/two-tick execution tests pass (2), as do the
  actual web_export_smoke and Brickout web-package tests (1 each). Bucket Catcher
  compiles through the supported exact-file headless legacy CLI in JIT and AOT;
  both report one successful compile, zero failures and zero runtime launches,
  and AOT reports a linked-image activation. Asset Breakout and Brickout Defense
  prepare/check/test/dev builds pass.
- Pointer Pong prepare/check/dev build pass. Its extra project suite reports
  three passing tests and one score-formatting failure. The same fresh CLI and
  exact pre-task 58b4d830 source reproduce the identical failure; the task source
  was restored byte-for-byte. That unchanged scoring failure is disclosed and
  retained, not converted to a pass or repaired as part of this keyboard API task.
- Browser compiler library tests pass 22/22, source/swap Node tests 25/25, and a
  fresh locked Wasm build plus official staging and Chrome compiler smoke pass.
  The engine remains 3,312,948 bytes with SHA-256
  b666e63974f96fe61166f63b649e03ea754617279079840768400495fae8e87a;
  the new API is delivered in stdlib.json, whose module exactly matches source.
- Final real Chrome acceptance passes with 244 captured frames, zero failures,
  full source/export parity and a 662,334-byte export. ArrowUp/W/S/ArrowDown move
  y144 ->139 ->134 ->139 ->144. Two swaps retain win6/score2/y130; New session
  restores win5/zero scores/y144. Space restart and Sprite left/right movement
  pass. All six independent final reviewer personas are GREEN.
- StaticWasm/public-site publication remains in blocked #844; this task changes
  only StasisLang and its SDK/browser delivery, without reapplying that recovery stash.

Theory gained: source tables, SDK documentation, editor project graphs and actual
host-memory reads are separate contracts. Complete imports and compiled excerpts
make failures visible; the native, SDK and Chrome observations agree on the same
physical-key slots. Another host-supported SDL key should use the same namespace
without changing memory layout or duplicating a game-local table.

Good: independent full-header/source/vendor inventories and actual JIT/AOT/browser
execution verified the API beyond representative copied constants.
Bad: an incomplete editor fixture hid its imports; the new guide initially lacked
compiled backing, and an external WSL auditor initially matched two empty trees.
Adjustment: validate fixture graph closure, back every shipped guide snippet with
real checked code, and require existing nonempty inventories and exact file counts
before accepting cross-platform audit results.

Visual evidence: D:/code/.automation-evidence/nightly-20261017-task845-browser-final2/
contains inspected starter-pong.png, starter-pong-game-over.png and
starter-pong-restarted.png showing the preserved game, scoring and restart.
Encoded browser.mp4 was inspected through decoded frames at 1, 3 and 6 seconds,
showing Pong movement and the live compile/game transition. Receipt fields prove
keyboard positions, settings/state preservation, new-session defaults and exports.

## 2026-10-17: #845 clean Pointer Pong fixture imports

The full nightly caught a sample-fixture gap after the shared scancode migration.
Its Windows sprite-run seam rebased only graphics, leaving the new scancode
import in an absent prepared cache. Rebase the complete stdlib import prefix,
assert both real imports resolve locally, and reject any remaining cache prefix.
The actual JIT/AOT compilation and score-source assertions remain unchanged.

Validation: the exact failing Windows command passed with CI's Rust 1.99.1:
`python tools/cargo_cache.py run -- cargo test -p stasis_compiler -- --test-threads=1 --nocapture`.
The focused Windows seam passed all four tests; the Linux scancode JIT/AOT target
passed all three. The Windows-only seam selects zero tests on Linux and is not
counted there. Rust formatting and diff checks passed; all six reviewers are green.
An old local Rust 1.92 build produced a malformed signed world-camera test image;
matching CI and rebuilding cleared that artifact without changing signing policy.

Theory gained: a fixture compiling cache-authored sample source must rebase the
whole import namespace. A prepared local cache hid the missing dependency, while
the clean CI checkout exposed it. Another stdlib import should now compile from
canonical sources without first preparing a sample SDK.

Good: the real clean nightly found the hidden fixture dependency, and the exact
Windows command now verifies the correction with required signed execution.
Bad: the local prepared cache masked a fresh-checkout failure; the default Rust
version also differed from CI during the first reproduction.
Adjustment: make fixture import closure explicit and reproduce signed Windows
commands with the recorded CI toolchain version before drawing product conclusions.

Visual evidence: not applicable; this correction changes only test-fixture import
resolution and preserves the previously inspected game behavior.

### #647 - Isolate local-installer smoke workspace

The post-activation smoke copies the nine tracked fixture inputs into a confined `target` workspace, runs real `prepare` and `record`, then cleans it in `finally`. Integration receipts record cache presence and hashes, supporting fresh checkouts without a cache. The integration driver clears `STASIS_RUNTIME_*` overrides while retaining signing settings. The injected frames-zero path uses the real CLI; unexpected success fails validation, while integration requires the authentic rejection after successful prepare.

**Tests and receipts:** `python -m unittest tools.ci.test_local_toolchain_install -v` passes 18/18, covering callback success/failure, nine fixture hashes, populated-cache preservation, and absent cache. `git diff --check` passes. The clean-candidate command `python -m tools.ci.test_local_toolchain_install --real-install-integration --evidence-dir D:\code\.automation-evidence\nightly-20261017-task647-real-integration-r2` passed on commit `025cd8dc8a6f5767a0c8ba80a9ece57d0b50360b`. Real install recorded a 320x180 PNG. The frames-zero failure preserved BinRoot NTFS ID `1688849863917183`, CLI SHA-256 `fb75133d92fefac23d1a2e27ae9a81b7b731f2ab0a7d01687917ff4ff0dd3ac1`, and CLI/runtime fingerprint `9e44be7c533978c53ffb8e0ece531469c789e63bbceec4902928b0c5cc53e7a1`. Three cache receipts match the independent 77-file oracle; all nine inputs match baseline hashes. No owned staging, backup, workspace, or failed-record output remained. Summary and logs: `D:\code\.automation-evidence\nightly-20261017-task647-real-integration-r2`.

**Visual evidence:** [successful-record-frame.png](D:/code/.automation-evidence/nightly-20261017-task647-real-integration-r2/successful-record-frame.png) is 320x180; independent review confirmed the magenta PNG circle, green SVG check, dark-blue field, and yellow StasisParity font bars.

**Theory gained:** Transactional promotion can validate the activated candidate with real lifecycle commands while keeping mutable compiler cache state outside the canonical sample; a real post-prepare record failure is the meaningful rollback trigger.

**Good:** The fast behavior test exercises the same disposable-workspace helper on both callback success and failure, and the real integration verifies the previous executable remains usable after rollback. Six-persona review was GREEN; independent Sol review confirmed source/runtime evidence.

**Bad:** The first real integration attempt failed before promotion because the long disposable root exceeded Windows PowerShell 5's MAX_PATH. This was harness path length, not cache isolation.

**Adjustment:** Shortened only the driver root to `target/local-it-<8 hex>`; fresh-build integration then passed. Tests-first chronology: the initial static contract check was RED on the canonical sample path; behavioral coverage followed and passed. All post-change quality gates passed. The full validation entrypoint policy/Python/Node/architecture phase returned 0. Cargo targets were split into four bounded groups: `python tools/cargo_cache.py run -- cargo test --workspace --lib --bins --examples -- --test-threads=1`; 19 app integration targets; all 11 Windows launch/recording tests; and the remaining 33 integration targets. All returned 0 in 556.02, 436.36, 645.84, 230.05 seconds. Exact commands and receipts are in `D:\code\.automation-evidence\nightly-20261017-task647-post-cargo-manifest.json`. The implementation was tested on clean `025cd8dc`; this follow-up adds only this report, with identical installer/test blobs.

## 2026-10-24 - MaddoxTasks #830: routine validation performance

The canonical validator now discovers all Cargo targets from `cargo metadata` and
runs four bounded, serial test commands. Every command keeps `--workspace`
selection, so resolver-v2 feature unification is the same as the former
`cargo test --workspace --all-targets` command: workspace core (`--lib --bins
--examples --benches`), 19 Stasis integration targets, the Windows launch target,
and 33 remaining integration targets. New or unknown target kinds, missing required
targets, and duplicate global integration target names fail with an actionable
diagnostic. Each Cargo child has a 900-second deadline, owns its process tree, and
reports its result and elapsed time. PR and nightly preflight both exercise the
sharder unit tests.

The runtime ABI checker now indexes the eight audited legacy-render token patterns
by possible first character, while retaining the original full regular expression
as the authority and falling back to the original scan for any unknown pattern or
flags. Consumer order, pattern order, the first non-allowlisted match, exact token
allowlists, Unicode word boundaries, comments and strings, and overlapping tokens
remain unchanged.

Validation and timing evidence:
- The pre-change ABI module took 321.049 seconds for 34 tests. The final canonical
  run passed 39 tests in 74.136 seconds. An isolated alternating same-process
  benchmark over 37 preloaded consumers, eight patterns, and 15 paired samples
  measured a median 0.797015 seconds for the reference loop and 0.258905 seconds
  for the indexed matcher (3.08x for the isolated scan). Equality was asserted for
  every sample; this is a scan result, not a claim about total validator speed.
- The pre-change monolithic command reached the 900-second process limit after
  about 875 seconds of test execution and before the remaining targets, proving
  the technical need for bounded orchestration but not a passing baseline. A later
  1,471.19-second sum from package-selected diagnostics is also nonqualifying
  because those commands did not preserve workspace feature unification. The final
  feature-preserving canonical run supplies the complete coverage: it passed all
  policy, Python, Node, ABI, signing, and Cargo checks in 1,570.078 seconds total.
  Its four Cargo commands passed in 392.532, 366.187, 429.609, and 172.454 seconds;
  each reported `timed_out=false` and retained `--test-threads=1`.
- The final four-command `--no-run` oracle matched the original command's complete
  compiler-artifact signatures: all 342 dependency and workspace artifacts and
  all 87 workspace artifacts, with no missing or extra entries. Signatures include
  activated features, package, target kind/name/crate types, required features,
  complete test profile, and executable presence. Warm order-sensitive timings
  were 56.219 seconds for the monolith and 103.609 seconds summed across the four
  commands. The bounded orchestration is a reliability tradeoff, not a build-speed
  improvement. An earlier six-package-shard name-only comparison (about 110 versus
  335 seconds) was rejected because it changed workspace feature unification and
  did not prove coverage.
- Immutable GitHub run 37348785313 recorded release Cargo builds of 481 seconds on
  Windows, 470 on macOS, and 326 on Linux. The run is completed with a cancelled
  aggregate conclusion, but those individual build steps completed successfully.
  Backlog #849 owns attribution of cold dependency, build, link, and signing setup
  before any cache change. Referenced PR run 37347750450 recorded the Linux
  workspace Cargo step at 137 seconds, Stasis build/unit/main at 47/43/111 seconds,
  architecture characterization at 62 seconds, the layout check at 119 seconds,
  and the complete preflight job in 153 seconds.
- Whole healthy suites may exceed 120 seconds. The final fresh Windows desktop
  package lifecycle case itself took 151.78 seconds; held #795 remains its specific
  follow-up owner. No tests, signing checks, ABI checks, or engine triggers were
  removed to meet a stopwatch target.

Fresh local fixture provenance used source commit
`2e1bb9ec853d341e71030ce8d3ffb007c7d03b55`, fingerprint
`cea3cedff14be5ef96438739a4920714586b4f022840a4becd036b78ae480525`, and
the explicitly nonpublished local-test identity `nightly-20261024-830`. SHA-256:
ordinary runtime `136B68FD7CD42025BC9DD2A1BFE5A43D3CBF58B8157D25C204AB8B84BE451050`,
import library `EB1E35C4718A5ACDA03B8F99FEDAD13EF06FF3625C5DA5ED6BE3163050B26BCB`,
runner `81D625BA446A8BA01B93D38D5363B3B488AF684BF381154BA7B307D553CCD993`,
presentation-poison runtime
`74A4E754E4BBE944053E8C7DE2E839FF1F1FDA34C9556D5B2117122F16A7569D`,
and audio runtime `0210F3A536C8C414CB0017C8E5AF2976E43A85497C8D566BBC918321FC2B8F01`.
The audio fixture was rebuilt with that exact identity. The stamped audio profile
test then passed both focused and inside the full canonical run. The test harness
stages this verified audio DLL beside its isolated stamped CLI; it retains the
explicit library override and all audio behavior assertions.

Failed receipts remain part of the record: a stale ambient runtime, absent poison
fixture, sandbox loopback restriction, absent signing configuration, Git Bash
linker shadowing, inherited signing-fixture credentials, the rejected six-package
feature plan, and the unstamped/empty-fingerprint audio fixture. None is counted as
a pass. The final run used the existing vault-backed ephemeral signing path without
store mutation or logged secrets. The implementation and artifact signature oracle
were frozen before the successful gate; all 12 reviewed blobs remained identical.

All six final personas are GREEN. Language and compiler reviewers found no language
or compiler behavior change. Runtime review confirmed process-tree cleanup,
feature-preserving workspace selection, fresh fixture identity, and unchanged
signing/ABI enforcement. Code review found the metadata planner, fallback matcher,
and tests direct and maintainable. Performance review accepted the measured matcher
gain and the disclosed sharding overhead. Human review found the command boundaries,
exceptions, failed attempts, and follow-up ownership explicit.

Theory gained: Cargo target selection and Cargo feature selection are separate
contracts. A bounded test plan preserves the old command only when every target and
the resolved feature/profile artifact graph agree. An adjacent target kind should
either map exactly once to an existing semantic shard or stop validation until its
coverage is designed.

Good: an executable artifact-signature oracle caught a feature-unification error
that a target-name inventory missed, and the final gate exercised every real fixture.
Bad: the first six-shard design appeared complete by target name while changing
resolver behavior; a development-cache artifact also hid the stamped audio mismatch.
Adjustment: compare resolved features and profiles before timing shards, and require
fresh stamped sibling fixtures for integration tests that launch copied executables.

Visual evidence: not applicable; this change affects headless validation tooling and
test fixture setup with no user-visible graphical behavior.

## 2026-10-24 - Maddox #848 active test phase timings

`stasis test` now exposes the runner's existing discovery, prepare, compile, execute, and total
durations in JSON integer-microsecond fields (`timing_discovery_us`, `timing_prepare_us`,
`timing_compile_us`, `timing_execute_us`, and `timing_total_us`) and in text with three decimal
places in milliseconds. No timing measurement or test-runner behavior changed. Test-summary
failures retain their existing `command_failed` message and exit code while adding the result;
pre-summary setup errors retain the generic error envelope without fabricated timing fields.
The `test_workspace()` error contract remains in place for internal apply/revert rollback callers.
Guest exit 7 remains an outer `ok: true` result, and fresh-runtime audio exit 1 remains a normal
result. The documented runner total excludes CLI preflight and later scenario execution.

Validation on frozen source commit 3ade46ac65413dbdab1a2a737ae62dc8d30665b3:
- `cargo fmt --all -- --check` and `git diff --check` passed.
- `python tools/cargo_cache.py run -- cargo test -p stasis --test toolchain_cli -- --test-threads=1`
  passed 46/46, including success/failure text and JSON, generic setup errors, scenario receipts,
  guest exit 7, fresh-runtime audio, and rollback coverage.
- `python tools/cargo_cache.py run -- cargo test -p stasis --test windows_desktop_adapter -- --test-threads=1`
  passed 1/1 in 139.39 seconds using the canonical MSVC validation bridge.
- The ordinary-shell `C:\Program Files\Git\bin\bash.exe tools/validate_repo.sh` gate passed all
  checks in 1,522.672 seconds. The four feature-preserving workspace shards passed in 379.453
  seconds (workspace-core), 371.844 seconds (stasis-integrations), 399.953 seconds
  (windows-game-launch), and 167.969 seconds (other-integrations); each reported `timed_out=false`.
  Full log:
  `D:\code\.automation-evidence\nightly-20261024-task848-r2-final-canonical-shorttemp.log`.

The full R1 run exited 101 after 822.656 seconds when MSBuild's GetOutOfDateItems task hit
Windows' 260-character path limit while configuring the desktop adapter test. The test itself
failed after 31.74 seconds; it was not timed out. Its complete log is preserved at
`D:\code\.automation-evidence\nightly-20261024-task848-r1-pathlength-fail.log`. The isolated
desktop adapter target then passed with process-local `TEMP`, `TMP`, and `TMPDIR` set to the
15-character task-owned root `D:\code\.tmp848`, followed by the successful R2 full gate. No
product code, assertions, or runtime fixtures changed between R1 and R2. Earlier nonpassing setup
receipts remain separate: the sandbox temp ACL denial
(D:\code\.automation-evidence\nightly-20261024-task848\focused-test-sandbox-temp-denial.txt),
the unstamped guest-run attempt
(D:\code\.automation-evidence\nightly-20261024-task848\focused-test-no-build-fingerprint.txt),
and the tests-first red result
(D:\code\.automation-evidence\nightly-20261024-task848\focused-test-tests-first-red.txt).

Fresh ordinary, presentation-poison, and audio runtime fixtures use the explicitly nonpublished
local identity local-3ade46ac6541, source commit 3ade46ac65413dbdab1a2a737ae62dc8d30665b3,
and fingerprint 8c75ca2a3bb840ff46c1ea4a459dd9f5c8b1bb5871605a9d8a8e09a1bc155e85. Their DLL
exports and hashes were rechecked against
`D:\code\.automation-evidence\nightly-20261024-task848-runtime-fixture-receipt.json`. The
canonical validation bridge selected the installed Rust MSVC toolchain and Visual Studio tools;
the only validation-specific environment adjustment was the child-process temp root.

All six review personas are GREEN. Language Designer confirmed no language-semantic change.
Compiler Architect confirmed the report consumes the existing runner summary and leaves the
measurement boundary unchanged. Runtime Engineer verified guest exit and audio result behavior
and internal rollback callers. Code Expert approved explicit test-failure disposition and the
preserved generic error path. Performance Expert found no new runner work or omitted coverage.
Human Advocate confirmed text precision, unchanged failure messages, and absence of timings on
pre-summary errors.

Theory gained: outer command success cannot be inferred from a nonzero guest result code. An
explicit result disposition preserves that distinction while allowing test-summary failures to
carry structured details without changing generic command errors. Surfaced timings should also
name the exact subsystem boundary represented by their total.

Good: tests-first CLI regressions and the full real integration gate checked both additive timing
output and the existing result, receipt, and rollback contracts. Bad: the first ordinary gate used
a temp root whose depth exceeded the Windows MSBuild path limit. Adjustment: shorten only the
process-local temp root, prove the exact failing owner target, and rerun the unchanged canonical
gate.

Visual evidence: not applicable; this change affects CLI reporting and has no graphical behavior.

## 2026-10-25 - PR #927 current-main refresh

Rebased the existing two CSS commits onto current `main` at 18b23d6f. The desktop workbench row remains bounded to the available viewport, and a populated sidebar scrolls without moving the diagnostics or preview footer. Mobile remains stacked, and source, editor, and completion text disable ligatures.

Validation: browser compiler Rust tests passed 22/22; focused playground/runtime Node tests passed 25/25; fresh release Wasm build and staging passed; Chromium playground acceptance passed. A populated 16-image sidebar at 1024x600 scrolled to its footer while both panel footers remained at y=600. At 390x844, the workbench stayed one column without horizontal overflow. Computed styles showed `font-variant-ligatures: none` and `liga`/`calt` disabled on all three editor layers. The required `tools/validate_repo.sh` baseline stopped in shard 2/4 at `apps/stasis/tests/desktop_display_metrics_seam.rs:189`: native display event injection returned 0 instead of 1. The isolated test rerun failed identically after a fresh native build. Shards 3/4 were not run. This native display seam failure is unrelated to the CSS-only PR changes; it has not been verified against main.

All six review personas are GREEN. The code review found no desktop/mobile layout regressions, compiler/runtime boundary changes, or performance path changes. Human Advocate confirmed the PR text and evidence describe only the current CSS behavior.

Theory gained: desktop grid rows need a zeroable minimum when a viewport must contain fixed panel controls; placing the sidebar's overflow on the independent column preserves those controls while its children retain their full size. The 16-image, 1024x600 Chromium probe showed the sidebar scroll height at 654px within a 536px workbench row and kept both footers at y=600. This predicts that additional file/asset content will add sidebar scroll range without expanding the workbench; mobile remains outside the desktop media query and uses page scrolling.

Visual evidence: inspected `D:/code/StasisLang/target/browser-playground-layout-acceptance/starter-pong.png` (game and editor at 1440x960), `D:/code/StasisLang/target/browser-playground-layout-acceptance/1024x600-populated-sidebar-scrolled.png` (sidebar scroll, diagnostics, and preview footer), `D:/code/StasisLang/target/browser-playground-layout-acceptance/390x844-mobile-top.png` (mobile stacked flow), and `D:/code/StasisLang/target/browser-playground-layout-acceptance/390x844-mobile-literal-operators.png` (literal `!=` and `>=` in editor).

## 2026-10-26 - Maddox #853: name the web fullscreen scancode

`web_export_smoke` uses `SCANCODE.F` (HostFrame slot 9). A stateless key-view helper returns 0, 1, or 2; `main` retains every existing global and applies flags/sequence only for a request.

The focused test drives input_testkit through `HostFrame.refresh` and checks flags 0/2/0/0/0/1. It does not call `tick()` or inspect `host_req_seq`; main wiring was reviewed separately. The native runner cannot call `tick()` because its browser-only `web_begin_frame` extern is unresolved.

Validation: focused test 1/1, fresh #416 web package, formatting, diff check, and maintained-sample numeric-key scan passed. The package retains all `host_req_*` globals and `main`/`tick`/`render` exports. The clean pre-change baseline passed all four shards; immutable identity and logs are in `D:/code/.automation-evidence/nightly-20261026-task846-release416/immutable-baseline-625498f6/`. See the Maddox #853 final commit/PR receipt for implementation identity and final full-gate evidence.

All six review personas are GREEN. No language, compiler, runtime ABI, or global state ownership changed; the HostFrame view adds no allocation.

Theory gained: HostFrame keyboard slots are SDL physical scancodes. F is slot 9; a held key emits one request until release clears the latch. New sample key handlers should use named scancodes and preserve that edge behavior.

Good: testkit input reaches the shared production decision through `HostFrame.refresh`. Bad: the native runner cannot resolve the browser render extern through `tick()`. Adjustment: test the key-view decision directly while keeping existing state globals in `main`.

Visual evidence: not applicable; output pixels are unchanged.

## 2026-10-31 - Maddox #864: shared touch helpers

Added shared `primary_pointer_index`, `touch_pair`, `pinch`, and native-surface/drawable
pixel conversions. The generated display example and new-project checklist explain native SDL
slot semantics, Web's single slot, SDL's pinned trackpad behavior, iOS indirect-input defaults,
pair IDs, minimum spread, and invalid-output baseline resets. `touch_pair` is the sole pair
selection policy; no host ABI or compiler semantics changed.

The first changed-tree AOT gate exposed that importing the helper from the compiler-owned
`graphics.stasis` made older embedded graphics copies fail its exact-source ownership guard.
`ui_pointer.stasis` remains a separate explicit import, keeping the graphics implementation
byte-identical while leaving the pointer API available to projects that request it.

Validation: the focused Android Pong and iOS AOT bundle regressions, generated knowledge example,
and generated AGENTS checklist each passed 1/1. `cargo fmt --all -- --check` and `git diff --check`
passed. The generated Android project copied the helper byte-for-byte from the frozen stdlib
source and its root AGENTS prefix matched the source guide; project `fmt --check`, `check`, and
four tests passed. A native x86_64 APK (`com.stasislang.task864input`, API 35) ran on emulator
`emulator-5554` with the existing vault-origin debug signing key.

The final witness showed one contact mirrored in mouse slot 0 and touch slot 1, with no valid pair
and primary selection 0. A second contact 200 ms later produced a valid slots 1 and 2 pair and
pinch; IDs stayed stable as separation changed from 120 to 180 native surface pixels, conversion
passed, and the new press selected primary slot 2. The 10.672-second current13 video starts with
fresh waiting flags and shows the initial screen, single-contact movement, mirror state, two live
contacts, and completed pinch. Root inspected decoded frames 01, 02, 03, 05, and 07 individually.
Frames 03/04 and 06-11 are repeated, fully rendered states; the earlier black/partial appearance
was a multi-image preview artifact. The older final2 clip did begin with success panels latched,
so it does not independently prove the full transition. No physical iOS device or physical-phone
ergonomics test was performed.

The canonical full validator passed on clean source commit `13db4e3e30eb5154b53c6303600e2a5eec6866b1`:
`C:\Program Files\Git\bin\bash.exe tools/validate_repo.sh` exited 0 at 2026-10-31T08:34:27Z in
2,224.640 seconds. All four shards passed with `timed_out=false`: workspace-core 671.141s,
stasis-integrations 432.359s, windows-game-launch 550.344s, and other-integrations 191.015s. The
receipt is `D:/code/.automation-evidence/nightly-20261031-864-final/validation-runs/final-gate-13db-20261031T075723Z-b71be96e/validation-run.json`;
the full log is `D:/code/.automation-evidence/nightly-20261031-864-final/validation-runs/final-gate-13db-20261031T075723Z-b71be96e/validate_repo.log`.

All six source-review personas are GREEN. The upstream helper implementation is validated; Maddox
#864 still requires the helper-bearing official Stasis release and the Gerbal Tower and Maddox
Marble Run consumer migrations.

Theory gained: pointer slots identify host event streams, not guaranteed physical fingers. Stable
pair IDs plus explicit invalid transitions prevent a mirrored mouse event or a replacement contact
from reusing an old gesture baseline; native-surface distance must be converted using drawable
width, content scale, and native surface width.

Good: shared helpers, generated guidance, focused AOT regressions, and the emulator witness cover
the slot-selection and pinch contracts. Bad: the old final2 recording began with success panels
already latched, so it could not establish the full transition. Adjustment: use the fresh current13
recording and individually inspected, hash-verified frames; do not carry the preview artifact's
black/partial interpretation into the evidence.

Visual evidence: inspected
`D:/code/.automation-evidence/nightly-20261031-864-device/task864_touch_mirror_current13.png`,
`D:/code/.automation-evidence/nightly-20261031-864-device/task864_touch_pair_pinch_current13.png`,
and decoded frames from
`D:/code/.automation-evidence/nightly-20261031-864-device/task864_touch_witness_current13_final.mp4`.
The individual frames show the mirror/no-pair case, the two-contact pinch, and the completed state.

## 2026-11-29 - asset_folder AssetPaths constants (Maddox 217cc5fe)

Games can name a folder of assets in source
(`const S: AssetPaths = asset_folder("assets/s", "*.png")`) and choose one at
runtime with `S.path(i)`; `S.count()` is a constant. The folder is listed once
per analysis and folded into the declaring file's hash. Every backend registers
all listed paths, an out-of-range index traps, and asset discovery emits one
reference per file. Evidence: `asset_folder_jit_aot_wasm` (JIT, linked AOT,
Node Wasm, both traps, JIT add/remove reload), `asset_folder_compiler`, asset
discovery and packaging tests, and a `stasis record` / `package --target web`
run of a scratch game.

Persona gate: Language Designer, Compiler Architect, Runtime Engineer, Code
Expert, and Human Advocate GREEN; Performance Expert GREEN with one note: JIT
and AOT select among N handles with a linear chain (N <= 1024), Wasm uses
`br_table`.

Open: the browser playground supplies no asset listing; watch mode needs a
source save after files are added or removed. Found and not changed: web
packaging rejects `print_string` of a non-literal string, and the `stasis new`
template has no `on_code_swap`, which `stasis record` requires.

Theory gained: a constant's value reaches warm JIT patching only through the
HIR facts a function carries, so a folded `count()` must stay a resolved
constant with its own identity rather than a bare integer; the add/remove
reload test shows it, and any future compile-time query over external input
will need the same.

Good: probing the current tree first showed the flat constant was silently
dropped. Bad: the first editor analyses had no project root and would have
failed on these projects. Adjustment: when a feature needs compiler
configuration, enumerate every non-test `Compiler::new()` caller up front.

Visual evidence: inspected `D:/code/_scratch_twf/asset_folder_t2.png` (three
stickers loaded through `path(i)` in sorted order, square selected),
`D:/code/_scratch_twf/asset_folder_t10.png` (triangle selected, so the runtime
index changed), and three decoded frames of
`D:/code/_scratch_twf/asset_folder_cycle.mp4` in
`D:/code/_scratch_twf/asset_folder_cycle_sheet.png` (selection cycles square,
circle, triangle). Per-persona results are in PR #948.

## 2026-11-30 - desktop F3 HUD kept its numbers during `--profile-functions`

With F3 on, `stasis play --profile-functions ... --profile-warmup N` showed the
full HUD for N frames and then only the backend line. The profiler re-arms
`stasis_host_set_performance_metrics_enabled` before every submission so an
exported sample is never stale; that reset the one snapshot the HUD also drew
from, and the HUD draws before the frame's new sample is published. The HUD
now draws from its own copy of the last published sample, cleared only by a
HUD toggle. The profiler-facing snapshot and its reset are unchanged.

Tests: `performance_hud_keeps_its_lines_while_the_profiler_rearms_every_frame`
in `apps/stasis/tests/desktop_render_recovery_seam.rs` failed on the unfixed
runtime (text pixels per HUD line `[176, 0, 0, 0, 0]` on the first re-armed
frame) and passes on the fixed one; it also asserts the re-arm still returns an
unavailable sample and the post-submit sample is that frame's. The two
poison-runtime tests in that file were not run locally (no poison DLL built).
`cargo test -p stasis --lib profile` (14) and `--bin stasis profile` (4) pass.

Theory gained: the snapshot getter is a freshness contract for the profiler,
while the HUD is a display of the last completed frame; one buffer cannot
serve both once the reader re-arms every frame. Prediction: any other
per-frame caller of the enable toggle (for example a mobile shell polling
metrics) would have blanked the HUD the same way and no longer does.

Good: the existing seam harness already had F3 injection and screenshots, so
the check exercises the real overlay. Bad: the first pixel check assumed white
text and missed that a slow screenshot frame turns the HUD purple.
Adjustment: HUD pixel checks must accept every budget color.

Visual evidence: inspected `target/hud-play/baseline-plain.png` (plain play,
five HUD lines), `target/hud-play/baseline-profile.png` (unfixed profiled play
at frame 420 after a 120-frame warmup, only `SDL  [F3]`), and
`target/hud-play/fixed-profile.png` (fixed runtime, same run, five lines), all
from `stasis play samples/render_parity/main.stasis` with F3 posted to the
window. Local captures, not committed.

## 2026-11-30 - Web loading shell progress bar (user request)

The packaged Web shell now shows a determinate progress bar by default. The
first 30% follows the streamed Wasm download against the packaged size; the
rest counts settled assets: sprites and fonts loaded by `main()`, plus sprite
and audio requests made from `tick()` while the shell is up. The game runs
behind the shell after startup, and the shell hides once no tracked request
has been outstanding for 200 ms. `docs/web_packaging.md` describes the
contract.

Verification: all `runtime/web/tests/*.test.mjs` and
`crates/stasis_browser_compiler/web/*.test.mjs` files pass under `node --test`,
including three new behavior tests in `asset_paths.test.mjs`. The
`toolchain_cli` Web index unit tests pass. `apps/stasis/tests/web_package.rs`
could not run on this Windows checkout: all 21 tests, including untouched
ones, stop at "no verified build fingerprint" because the build stages the
stale repository-root `stasis_graphics.dll` beside the test CLI. Its two new
assertions are therefore unverified locally. A copy of `samples/asset_breakout`
packaged with the rebuilt CLI contained `total=17023`, the Wasm size.

Residual risks: a game with no assets shows the shell about 200 ms longer;
a guest trap during the hold leaves the shell up; the playground and export
shells have no bar element and only get the status text.

Theory gained: the shell can only know about assets the runtime was asked for,
so tick-time loaders are covered by observing requests during a quiet window,
not by a manifest. Observation: the sequential sample loader advanced
30, 65, 77, 83 percent, then hid. Prediction: a game that waits for a tap
before requesting assets hides the shell after 200 ms and shows its own screen.

Good: packaging a real sample exposed that half the games load from `tick()`.
Bad: the first version only tracked `main()` loads and was tested before that
was known. Adjustment: package a representative game before writing the
behavior tests for shell changes.

Visual evidence: inspected `D:/code/_scratch_twf/loading-progress/phone-code.png`
(844x390, "Preparing" with the bar partly filled during the Wasm download),
`desktop-assets.png` (1280x720, "Loading assets" at 65% while tick-time
requests are outstanding), and `desktop-ready.png` (shell hidden, game drawn
with all four assets) from the same folder.

## 2026-11-30 - Android release shell loading page (user request)

The generated Android release shell now shows the same loading page as the Web
shell: app label, status line, and progress bar, drawn by the Activity over the
SDL surface. `runtime/stasis_graphics.c` counts blocking sprite and font loads
and background asset tasks and exposes them through
`stasis_host_read_loading_progress`. `StasisLoadingGate` holds the page until
`main()` has returned and no load has been outstanding for 200 ms.
`docs/mobile_packaging.md` describes the contract.

Verification: `StasisLoadingGateTest` passed 3 of 3 under Gradle
`testDebugUnitTest`. IT-001 runtime ABI contract passed (993 comparisons). A
copy of `samples/asset_breakout` packaged for `android-x86_64` with
`--development-build` ran on the `Stasis_API_35` emulator; logcat reported
`Loading page hidden after asset_loads=4` on a cold and a reused asset cache,
about one second after the native loading frame. Not run: the device seam
suite, and no physical phone. `tools/ci/check_android_shell.py` fails at its
Workshop `installGameStatusOverlay(root, true)` assertion on a file this
change does not touch.

Residual risks: the bar was seen at 30% on the device but not mid-advance,
because the sample's assets settle within a second; the advance is covered by
the unit test only. The page appears only after asset-cache preparation and the
system splash. The counters also run on desktop and iOS, where nothing reads
them. A runtime warning such as an underprovisioned sprite hides the page.

Theory gained: on Android the UI thread stays live while `main()` blocks the
SDL thread, so an Activity-drawn page can report blocking loads that a
runtime-drawn page could not. Observation: the page drew over the SDL surface
and hid on the gate's signal. Prediction: a game with many blocking loads in
`main()` shows the bar advancing one load at a time.

Good: a log line at hide time turned an unobservable sub-second event into a
checkable fact. Bad: one CLI rebuild silently did not run and cost a build
cycle. Adjustment: confirm the generated shell contains the edit before
building the APK.

Visual evidence: inspected
`D:/code/_scratch_twf/loading-progress/android-loading-frames.png` (emulator
frames: "NEON BREAKOUT", "Loading assets", bar at 30%, then the game),
`android-sheet2.png` (launch sequence from system splash to page to game), and
`android-final.png` (game drawn with all four assets after the page hid).

## 2026-11-30 - Loading bar total from packaged asset count (user request)

Three Worlds loads about ninety sprites inside `main()` and 35 background
tasks. With an unknown total the bar reached about 97% within two seconds and
then crawled. Both shells now measure settled loads against the packaged asset
count: `game.asset_urls` on Web, and the sprite, font, and audio files under
the asset root on Android.

Verification: `asset_paths.test.mjs` passed 18 of 18 with a new test for
one-at-a-time requests. `StasisLoadingGateTest` passed 4 of 4. A scratch copy
of Three Worlds packaged for `android-x86_64` ran on the `Stasis_API_35`
emulator: the page stayed up for the whole load, the bar advanced from about
33% to about 85% across eleven screenshots, and logcat reported
`Loading page hidden after asset_loads=124` 7.5 seconds after the native
loading frame. The Three Worlds project itself is unchanged.

Residual risks: a game that loads only part of its packaged assets at startup
hides the page with the bar short of full.

Theory gained: a count of requests seen so far cannot give an even bar for
sequential loads; only a total known before the first request can.
Observation: started climbed 29, 50, 60, 124 across the load while the old
formula stayed above 96%. Prediction: a game with far more packaged assets
than startup loads shows a bar that stops early, which the manifest could fix
by marking startup assets.

Good: testing a real game with a hundred blocking loads exposed the flaw the
four-asset sample hid. Bad: the first Android report claimed the bar worked
without having seen it advance. Adjustment: verify progress display against a
game whose load takes seconds.

Visual evidence: inspected `D:/code/_scratch_twf/loading-progress/tw-bars.png`
(bar region from sixteen consecutive emulator screenshots: system splash, then
the bar filling step by step), `twshot05.png` (full page: "THREE WORLDS",
"Loading assets", bar about one third full), and `tw-game.png` (home screen
drawn after the page hid).

## 2026-11-30 - Faster loading page and stdlib loading batch (user request)

Decision from the user: the shell page is the loading screen on Web and
Android; the stdlib bar is what desktop players see. Two changes follow.

The Android shell gained `StasisGameTheme`, which gives the launch window and
the Android 12 splash the loading page's background color. On the emulator the
page itself still appears about 2 seconds after process start (asset cache
0.5 to 1.3 s, SDL setup about 1 s), but the wait before it now matches it.

`src/stdlib/asset_tasks.stasis` gained `LoadingBatch` (`start_count`, `count`
for `ImageAsset` and `AudioAsset`, `finish_count(progress)`), and
`graphics.stasis` gained `draw_loading_bar`. The vendored stdlib copies in the
Workshop sample and four samples were updated with `stasis vendor update`.
`runtime/README.md` documents the helper.

Verification: a scratch workspace vendored from the rebuilt CLI ran
`tests/stasis/asset_tasks.test.stasis` plus a `draw_loading_bar` call test:
5 passed. `stasis_android_bridge --lib` passed 89 of 89.
`mobile_shells_are_platform_projects_over_one_shared_runtime` passed. A
scratch Three Worlds build with the themed shell ran on `Stasis_API_35`. Not
run: the full `stasis` crate tests, desktop visual capture of
`draw_loading_bar`, and the device seam suite.

Residual risks: `LoadingBatch` takes the `LoadingProgress` as an argument
because a nested struct receiver (`self.progress.advance`) fails in the JIT
path with "unknown local struct field path". No game uses the helper yet, and
desktop still shows the runtime's own loading frame while `main()` blocks.

Theory gained: the compiler trusts a stdlib file only when it matches the copy
built into the CLI, so a stdlib edit needs a CLI rebuild before any test of
it. Observation: the edited file failed as "SpriteRef is a sealed
compiler-owned graphics type" until the rebuild. Prediction: a vendored copy
that differs by one byte fails the same way.

Good: measuring the launch timeline first showed the page could not come
sooner without moving asset preparation off the UI thread, so the theme was
the small change. Bad: two test runs were spent before finding the built-in
stdlib match rule. Adjustment: rebuild the CLI immediately after any stdlib
edit.

Visual evidence: inspected `D:/code/_scratch_twf/loading-progress/tq-sheet.png`
(eight emulator screenshots from launch: dark green splash with the app icon,
then "THREE WORLDS" with the bar advancing). `draw_loading_bar` has no visual
capture.

## 2026-11-30 - LoadingBatch request window and Three Worlds background loading (user request)

Moving Three Worlds (88 sprites, 36 clips) to background loading exposed two
stdlib gaps, fixed here. The native host has 64 asset task slots, so
requesting everything at once fails about 60 requests; `request_slot()` now
keeps at most `LOADING_BATCH_WINDOW` (16) in flight. `publish()` resets an
`ImageAsset` to `None`, so counting the image alone reported published sprites
as unrequested; `count(image, sprite)` publishes and counts a filled `Sprite`
as loaded. Every `count` returns whether the asset still needs a request.
`docs/knowledge/loading-screens.md` and `runtime/README.md` describe the API,
and the five vendored stdlib copies were re-synced.

Three Worlds itself is unchanged; it pins nightly-20261031-426, which lacks
these APIs. A scratch copy was converted by
`D:/code/_scratch_twf/loading-progress/patch_tw.py` (generators emit
`count_sprites`/`count_sounds`; `main()` no longer blocks; `render()` draws
`draw_loading_bar` while loading).

Verification: stdlib tests 6 of 6; all `runtime/web/tests` files;
`stasis_android_bridge --lib` 89 of 89;
`mobile_shells_are_platform_projects_over_one_shared_runtime`; and
`apps/stasis/tests/web_package.rs` 21 of 21, run from a clean target with the
stale staged runtime DLL removed. `tools/ci/check_android_shell.py` fails on
clean HEAD at the Workshop `installGameStatusOverlay(root, true)` assertion;
with only that line disabled it reports "android shell structure ok" on this
branch. The scratch Three Worlds loaded 124 of 124 assets with none failed on
the `Stasis_API_35` emulator, on Web in Chromium, and in a desktop `record`
with a runtime built from this source.

Residual risks: Android background loading took about 8.5 s from the first
native frame against about 6.5 s for blocking loads, because the asset worker
does not start a new decode while a decoded one waits for the next poll. Web
uses the manifest `name` ("THREEWORLDS") as the page title while Android uses
`android.label`.

Theory gained: a dev CLI built in the shared Cargo target, or run without a
matching runtime beside it, can render frames that a clean build of the same
source renders correctly. Observation: `asset_breakout` was rejected with
`invalid_sprite_instance` on shared-target builds, yet recorded 3 of 3 times
from both a clean HEAD build and a clean branch build in separate targets.
Prediction: any `ImageAsset.publish` game shows the same split.

Good: a clean A/B in separate targets settled a question that piecemeal DLL
swaps could not. Bad: about an hour went to swapping runtime DLLs while the
CLI picked its runtime from an environment variable at run time.
Adjustment: compare dev builds only from separate clean targets, with the
runtime DLL named on the command line.

Visual evidence: inspected `D:/code/_scratch_twf/loading-progress/t6-sheet.png`
(emulator: themed splash, then the bar advancing), `t6_game.png` (home
screen, every sprite drawn), `web-mid.png` (Web page at about half),
`web-game.png` (Web home screen), and `tw6-desktop-sheet.png` (desktop:
in-game bar, then the home screen).

### Validation follow-up

`tools/validate_repo.sh` was run with a locally fingerprinted runtime and CLI
(release id `ci-local-loading`, built as the nightly workflow builds them).
The workspace-core shard passed. The integration shards were then run directly
with `--no-fail-fast`. The Stasis blocks added to `loading-screens.md` were not
exact excerpts of a compiled example, which
`generated_knowledge_examples_compile_and_test` requires. The new
`docs/knowledge/examples/src/loading_batch.stasis` and its test fix this. The
examples workspace passes 46 of 46, and both affected tests pass.

The remaining failures need setup this Windows checkout lacks:
- MSVC `cl.exe` for IT-012 and IT-015.
- `lld-link`, and Git Bash's `/usr/bin/link` shadowing the MSVC linker, for
  five AOT seams.
- `STASIS_PRESENTATION_POISON_RUNTIME_DLL_PATH`; CI builds that runtime only on
  Linux.
- `new_project_enforces_formatting_before_commits` fails inside the generated
  PowerShell pre-commit hook, where `NativeCommandError` wraps the formatter's
  output. That code is unchanged here; clean HEAD was not checked.

## 2026-12-01 - Asset worker decodes ahead within a byte budget (user request)

The asset worker paused after each decode until the result was published,
so background loading of many small assets ran at about one asset per frame.
It now keeps decoding while decoded results awaiting publication total under
8 MiB; one large asset still pauses it, so peak memory stays bounded.

Verification: the new `stasis_asset_tasks_test` case (three clips, nothing
polled, no frames) fails on the old rule and passes now, 3 of 3 runs. All 29
native runtime tests pass on Windows, and the IT-001 ABI contract passes. A
124-asset game (Three Worlds, background loading) on the `Stasis_API_35`
emulator went from 8.4 s and 7.3 s from the first native frame to the hidden
loading page down to 4.7, 4.6, and 3.1 s, with all 124 assets loaded.

Visual evidence: inspected `D:/code/_scratch_twf/loading-progress/pr2-game.png`
(emulator home screen after a background load with this change, every sprite
drawn).

## 2026-12-01 - Acceptance screenshots wait for the loading page to hide

Nightly run 46633568281 failed `staged_archive_desktop_acceptance` on Linux and
Windows: the generics browser acceptance took its screenshot after
`dataset.ready` and two frames, while the loading page (#974) was still up for
its 200 ms quiet hold (0 game pixels in the frame). The four screenshot-based
browser acceptance scripts now also wait for `#stasis-loading` to be hidden.

Verification: with the bundle's hold lengthened to 3 s, the old generics script
fails with the CI message and the fixed one passes; with the normal bundle both
pass locally. `node --check` passes for all four scripts.

## 2026-12-01 - Web replay snapshot code no longer grows with array length

The Web backend emitted one load/store sequence per array element in
`stasis_replay_state_snapshot_write` and twice that in `..._restore`, so
`global input: u8[524288];` produced a ~22.5 MB `game.wasm` that exceeded the
engine's maximum function size. Each collection lane is now one write with an
element count, emitted as a runtime loop. Snapshot byte format, bool
normalization, clear-then-decode order, and rejection checks are unchanged. No
bulk-memory instructions were added. A lane with an authored default still adds
data-section bytes in proportion to its length.

Verification: new tests round-trip every element of six lane shapes (the
2,048-element case also passes on the old emitter), and the 524,288-element load
and module-size tests failed before the fix and pass after. A `stasis new`
project with the array packages to a 9,349-byte `game.wasm` that Node loads.

Visual evidence: not applicable.

## 2026-12-02 - Struct literal, web print, enum_to_i32 and snapshot-size fixes

Five issues found while building a game against a toolchain from main (56a9edf7):

- Struct literals failed with "unknown struct" when no struct field in the
  program had a default: the literal catalog read struct declarations from the
  scalar-default catalog, which is empty in that case. It now reads the
  normalized layouts. `global = Name { ... }`, struct fields and struct array
  elements all work, as spec 4.2.4 says.
- Any generic struct in the program (stdlib `rig2d` declares one) broke every
  literal: generic expansion renames ordinary struct declarations to generated
  names but skipped the name in `= Name { ... }`. The rename now covers literal
  heads, and body-parse errors show the declared name.
- The web backend typed the host `print_string` import as a plain i32 and
  rejected the text handle the stdlib `print(value: string)` /
  `print(value: ascii[])` overloads forward to it. It now accepts any i32-ABI
  value, as the native backends do.
- `enum_to_i32` (spec section 8) was documented but never implemented. It is
  now a typed intrinsic on JIT, AOT and web.
- The pre-swap runtime-state capture stored each array element as a 16-byte
  tagged scalar (a `u8[32768]` field cost 524 KB). Lanes are captured and
  counted at their element width. The 8 MiB live limit is unchanged.

- Implicit enum conversion is now rejected (spec section 8), as the owner asked:
  an enum only exchanges values with its own type, and using one as an integer
  (i32 target, operator, index, integer comparison) needs `enum_to_i32`.
  Assignments, `let`, returns, operators, indexes and comparisons were all
  loose before; only call arguments were checked. A struct literal now fills an
  omitted enum field with the member that has the default value.
- `enum_from_i32(value, fallback)` converts an integer to the member with that
  value, or the fallback when none has it; `enum_has_i32(example, value)` is the
  validity check. Both run on JIT, AOT and web.

Verification: `struct_literals_jit_aot_wasm`, `web_print_overloads_wasm`,
`enum_to_i32_jit_aot_wasm` and the `state_migration` unit tests; each new test
failed before its fix.

Visual evidence: not applicable.

## 2026-12-02 - Wasm struct views use state-block offsets

- Wasm now lays every root struct instance and struct collection out as a state
  block (`docs/state_blocks.md`). A struct view is `{block offset, index, len}`,
  and each field, nested struct and `self.items[j]` member is offset arithmetic
  plus one load or store. The compare chains that chose a field's storage by the
  view's base, one branch per instance, are deleted.
- Enum fields are `i32` block members in every target (the planner rejected them
  by name before). Text fields (`ascii[48]`) are block lanes in Wasm only; native
  builds keep their registered storage until text length cells have offsets.
- The web host reads view fields at their offsets; its hash-getter branch for
  whole structs is gone. `collectionViewAbiVersion` is 3.
- Module sizes: brickout_defense 248316 -> 227059 bytes, swarm_field 21306 ->
  20617, Bannerfall 89658 -> 86685, DollyHouse 65215 -> 62505, RobotTournaments
  123793 -> 81635 (same 97 functions), TowerIdle 126535 -> 121464.

Verification: `wasm_struct_view_offsets` (view code does not grow with the
number of instances), the compiler lib suite, every `*_wasm` target, the native
state-block and view targets, the `stasis_jit`/`stasis_dynload`/`stasis_runner`
libs and the web host node tests.

## 2026-12-02 - Wasm arrays by address

- Wasm array arguments are five `i32` words: handle, data address, capacity,
  and the addresses of the `.length` and `.char_length` cells
  (`docs/state_blocks.md`, Status 6). Array-returning functions return five
  values. Indexing a parameter is one bounds check and one load or store, and
  `.length` is one load.
- String literals carry an 8-byte `{length, char_length}` header in memory, so
  a literal is passed like any array. Top-level text `.length` cells are memory
  cells, read by the web host at their offsets.
- Deleted the registered-collection, collection-meta, literal-meta and byte-op
  lookup chains (1600 literal-meta, 576 byte-op, 148 meta and 19 store
  chain sites across six games before).
- The checked byte operations (`index_of_byte`, `index_of_non_ascii`,
  `fill_bytes`, `copy_bytes`) trap for arrays outside global state, as JIT and
  AOT do, with one compare against the end of the state.
- Module sizes (B1 -> B2): brickout_defense 227059 -> 201116, swarm_field
  20617 -> 20654, Bannerfall 86685 -> 88035, DollyHouse 62505 -> 63412,
  RobotTournaments 81635 -> 82038, TowerIdle 121464 -> 103998. Games with few
  arrays grow slightly from the wider argument words.

Verification: `wasm_array_param_offsets` (fails before this change: 3975 vs
1672 bytes of growth from 2 to 8 arrays; passes after), the compiler lib
suite, every `*_wasm` target, `no_name_hash_lookups`, the web host node tests.

## 2026-12-02 - Host externs take arrays by address

- Every array or text argument of a host extern is passed as the array's
  words, `{data, len, length, char_length}` (`docs/host_extern_arrays.md`,
  `docs/state_blocks.md` Status 7): pointers in JIT, AOT and Android, memory
  offsets on the web. The hosts read and write in place.
- Deleted the hosts' name-hash and literal-id resolvers for these arguments:
  dynload `jit_text_arg_bytes` and its helpers, the Android runtime's
  `resolve_text`, and the web host's handle-keyed layout maps and literal
  table lookups. Web storage scope and key now accept runtime text buffers.
- Wasm arrays drop the handle word (five words to four).
- String literals are valid arguments to the bulk byte operations (user
  decision); every `sys_*` op checks its range against `len`. The native
  copy helper no longer allocates.
- Module sizes (B2 -> C1): brickout_defense 201116 -> 197866, swarm_field
  20654 -> 20645, Bannerfall 88035 -> 86068, DollyHouse 63412 -> 63799,
  RobotTournaments 82038 -> 82344, TowerIdle 103998 -> 103385.

Verification: `stasis_compiler` lib and all 50 test targets (1226 tests),
`stasis_dynload`/`stasis_runner`/`stasis_browser_compiler` libs (165), the
Android runtime C test, web host node tests (322), the desktop input seam,
web packages of TowerIdle and Brickout Defense played in the browser.

## 2026-12-03: hot-render analysis on image-heavy games

- A flow with an unknown render bound no longer carries ordered draw pairs.
  With 311 images that table reached about 96,000 string pairs, merged at
  every call. Nothing published reads it once a bound is unknown.
- Each function body is analyzed once per set of image arguments.
- Hamster Haven Tycoon, one trivial test, release build: 88.1 s -> 1.7 s.

Verification: 32 `hot_render` tests. The old and new analysis gave identical
results on 17 games and 500 generated programs.

## 2026-12-04: Windows unwind data for JIT functions

- Cranelift's encoder gave wrong places for saved registers, so unwinding a
  JIT frame corrupted its caller. `jit_unwind.rs` now encodes the data itself.
  The upstream fix is first in Cranelift 0.138, which needs Rust 1.97.
- The unsafe code of the unwind test moved to `stasis_dynload`, so
  `check_unsafe_boundaries.py` passes again.

Verification: `jit_windows_unwind` traps inside JIT code, lets Windows unwind
it and compares the caller's registers. It fails with the old encoder.

## 2026-12-04: Nested struct fields through parameters and elements

- `self.sheet`, `rows[i].sheet`, foreach items, view locals and
  `self.items[i]` can now be passed as struct views. The nested view is the
  owner's view with its base moved `len * start` bytes, with the same index and
  bounds check.
- Still unsupported: arrays of structs inside array elements, whole-struct copy
  through a parameter, and (JIT only) passing or iterating `self.items`.

Verification: `nested_struct_views_jit_aot_wasm` runs the fixture in the JIT,
linked Windows AOT and Wasm, and runs the stdlib sprite shape in the JIT.

## 2026-12-04: Wasm array fields of viewed array elements

- The web build rejected an array field reached through a struct parameter
  when the struct existed only as an element of a global array. The address
  already comes from the block layout, so the search for a global of that
  struct type is removed.

Verification: `element_view_array_fields_jit_aot_wasm` (JIT, linked Windows
AOT, Wasm in node) failed first; `stasis_compiler` 1245 passed.

## 2026-12-04: Struct-array fields of views, and whole-struct copies

- `self.spare` can now be passed as a `T[]` argument and iterated with
  `foreach` in the JIT and AOT. The member's address is the owner's block plus
  a compile-time offset, computed once at the call or before the loop.
- `self.a = self.b`, and other copies between struct views of one type, now
  work in JIT, AOT and Wasm: one load and store per scalar field, both element
  checks before the first store. Copies of types that hold arrays are compile
  errors.
- A global path copy whose path starts at a parameter or local with a global's
  name now copies through that binding, not the global.
- Still unsupported: arrays of structs inside array elements, and (JIT only) a
  local alias of an array of structs (`let list: Rig[] = self.spare;`).

Verification: `struct_array_members_and_copy_jit_aot_wasm` runs each gap in the
JIT, linked Windows AOT and Wasm, including the copy bounds traps, and checks
the rejected copy forms in all three compilers.

## 2026-12-04: diagnostic for struct arrays inside array elements

- `rows: Row[8]` where `Row` holds `cells: Cell[4]` still cannot be used as a
  struct view. The block layout could address it, but the per-field storage
  entries describe one unbroken lane, and here a field is split per row.
- JIT, AOT and Wasm now name the struct, field and array, and suggest a
  separate global array. The same programs compile as before.

Verification: `cargo test -p stasis_compiler -- --test-threads=1` (1249
passed) before a final wording edit; the 7 new tests passed after it.

## 2026-12-04: Optional JPEG and WebP sprite decoders

- Sprites load JPEG and still WebP, recognized by content. A final Windows or
  Android build links a decoder only when its packaged assets contain that
  format; the shared runtime loads it from a library beside itself.
- Size over main with a PNG-only game: 0 bytes from source, 512 bytes with the
  prebuilt Windows runtime, 768 bytes with the prebuilt Android arm64 kit.
- iOS gets no new decoders. The libwebp license is not copied into game
  packages.

Verification: `stasis_image_formats_contract` on Windows (shared and static)
and the shared runtime on Linux; a packaged Windows executable and an x86_64
Android APK on an emulator drew PNG, JPEG and WebP with transparency.

## 2026-12-04: JIT debug instrumentation with struct, array and text bindings

- Instrumented JIT compilation failed the Cranelift verifier for any function
  with a struct, array-of-structs, numeric array or text binding: each holds an
  address, and the debug value report treated it as an i32.
- The debug frame now carries scalar values only. Those bindings are omitted, as
  struct `foreach` items already were. A local fixed array, which used to report
  a stand-in 0, is omitted too. Debug metadata still lists every name.
- Pre-existing at that point, fixed in the next entry: an `i64` local failed
  instrumented compilation with "unsupported debug value type id".

Verification: `cargo test -p stasis_compiler -- --test-threads=1` (1260 passed); `cargo test -p stasis --bin stasis dap` (6 passed, debuginfo off).

## 2026-12-04: JIT debug instrumentation with i64 bindings

- An `i64` local or parameter failed instrumented JIT compilation. The debug
  value report now passes a 64-bit integer to `value_i64` unchanged; 32-bit
  values are still sign- or zero-extended.
- `i64` is the only 64-bit integer type and `f64` already worked. `i64` storage
  is unsupported, so no global or `foreach` path carries one. The DAP formatter
  already prints it as a signed `i64`.

Verification: `cargo test -p stasis_compiler -- --test-threads=1`;
`cargo test -p stasis --bin stasis dap -- --test-threads=1`; `cargo fmt --all`.

## 2026-12-05: sprite rasters follow what is being drawn

- Native sprite rasters only ever grew. In a game with a camera zoom, one pinch
  to 2.2x left sheets large for good, and every new zoom value rebuilt them
  again.
- Requirements above 1x are now rounded up to quarter-octave steps. A step that
  no draw has needed for 300 accepted frames is given back, one sheet per frame.
  Smaller rasters take fitting atlas slots and extra empty shared pages are
  destroyed.
- Measured on one game, three scripted one-second pinches 1x -> 2.2x -> 1x with
  rest between (desktop, engine built at the game's pin, old against new):
  sprite preparation on the first pinch 17.2 s -> 1.8 s, later pinches 0.3 s
  and 0 s -> 1.8 s each; worst frame 494 ms -> 546 ms; frames over 16.7 ms over
  all three 74 -> 30. Texture pages at the end 461 MB -> 168 MB, the same
  after eight pinches. A fresh start is 84 MB.
- So memory comes back, the first zoom is far cheaper, and every later zoom now
  pays again. Growth still happens in the frame that needs it. Open follow-ups:
  limit growth per frame or rasterize off the presenting thread.
- Rebuild cost per large sheet on this desktop: 33-62 ms to grow, 8-17 ms to
  shrink. Phones compile this runtime and rasterize slower; not measured.
- A sheet shrunk by one step keeps its slot (reuse is only refused at twice the
  needed area).
- The atlas lifecycle contract now expects a 3x draw to prepare 68 px, not 60.
- Not covered: Web and Android Workshop sizing.

Verification (Windows): native renderer tests (`STASIS_GRAPHICS_BUILD_TESTS`)
10/10; runtime contract tests (`STASIS_MOBILE_RUNTIME_BUILD_TESTS`) 18/18.
`tools/validate_repo.sh` did not complete in one pass in this worktree: it
needed a `bin/` junction, installed extension packages, a locally built and
fingerprinted runtime, the poisoned test runtime and a vcvars environment, each
found by a run stopping. Its checks before Cargo and the `workspace-core` shard
passed; the other three shards were then run directly. Tests that failed there
for lack of `cl.exe` or on a first launch attempt (IT-012, IT-015, the
format-hook test, Windows game launch) passed on rerun with vcvars, the last two
also against a runtime built from the base commit. In the last shard 245 tests
passed with `bitwise_operators_jit_aot_wasm` left out: Authenticode
verification of that test executable failed twice while signing.

Good: zoom behavior is tested through submitted frames with a fixed recording
surface. Bad: the full validation was rerun several times to discover setup
needs one at a time. Adjustment: set up the CI-equivalent runtime and MSVC
environment before the first full validation in a new worktree.

## 2026-12-05: sprite shrinking is opt-in

- Giving unused sprite growth back after 300 frames (#1031) undoes a loading
  warm-up that draws each sheet at the closest zoom: sheets shrink and the first
  zoom rebuilds them in play.
- Shrinking is now off unless the project sets
  `graphics.shrink_unused_sprites`. The value is carried to `stasis play`, the
  packaged desktop launch file and shell, and the mobile shell, and each fails
  if the runtime cannot honor it.
- Quarter-octave growth steps stay on. For the warm-up in Gerbil Tower they add
  about 30% to the warmed sheets at 1.2x density (203 MB to 264 MB, computed
  from sheet sizes, not measured); none passes the 16M-pixel limit there. At
  higher densities some sheets already passed it with exact sizes.

Verification (Windows): native renderer tests 10/10. `validate_repo.sh` with a
`bin/` junction, fingerprinted and poisoned runtimes and vcvars: pre-Cargo
checks, `workspace-core` and `stasis-integrations` passed. In
`windows-game-launch` one test failed once on capture size and passed alone.
The last shard passed 245 tests with `bitwise_operators_jit_aot_wasm` left out
because Authenticode verification of that executable fails while signing. The
packaged-runner contract, Unix only, was compiled and passed under WSL.

Theory gained: a policy that frees resources changes what other games rely on;
a warm-up is a promise that prepared art stays. The same applies to any later
eviction, such as the planned second sprite size.

## 2026-12-04: web packages with text or array returns failed in wasm-opt

- `stasis package --target web` failed with "Tuples are not allowed unless
  multivalue is enabled". Since #989 a function returning text or an array has
  four Wasm results, but the module declared `multivalue` only when the program
  also called a bulk byte operation.
- The module now declares it whenever any function type has more than one
  result. A features section also lists `mutable-globals`, which the games
  need. A module that needs no section is unchanged.
- Gap: `configured_wasm_opt_produces_a_valid_release_module` feeds wasm-opt an
  empty module and runs only when `STASIS_WASM_OPT` is set.

Verification: `cargo test -p stasis_compiler -p stasis_browser_compiler
--no-fail-fast -- --test-threads=1` (1284 passed); four games packaged for web with `wasm-opt -Oz` and loaded in
headless Chrome with no console errors.

## 2026-12-06: sprite growth without a pause

- A draw above a sprite's raster size rebuilt the whole sheet on that frame: 33-62 ms
  for a large one on desktop, and many of them in a row while a camera zoomed.
- `graphics.async_sprite_growth` (default off; the same plumbing as
  `shrink_unused_sprites`) keeps the old raster for that draw. One worker
  rasterizes, converts to straight alpha and pads the result, off the drawing
  thread; the drawing thread reserves a slot, uploads about 512K pixels a frame,
  then switches the sprite over and frees the old slot.
- Measured in Playground Tycoon, packed park, three scripted pinches to 2.2x, real
  desktop renderer, one line per frame of time spent preparing art: worst frame
  781 ms -> 3 ms, frames over 8 ms 9 -> 0, over 2 ms 9 -> 20 (bands are about 1 ms
  each), total 2.8 s -> 0.3 s. Every large copy was in place within about 3 s of
  the zoom starting. Memory is unchanged: both sizes exist while zoomed.
- What took the time on the first run: creating a new page cleared it
  (a 54 MB page took 33 ms). Pages made for background growth now skip the clear.
- Not covered: shrinking is still immediate, `stasis_restore_renderer_resources`
  rebuilds on the drawing thread, Web and the Android Workshop, and a phone.
  A sync rasterization on the drawing thread waits for a worker rasterization
  (one SVG lock).
- Written in the nightly-lane order: native runtime tests with the nightly's CMake
  options (34 pass), release provenance tests, the Unix launcher contract under WSL.

Good: timing the phases found the page clear, which no estimate had. Bad: the
first measurement used the software renderer and overstated page creation.
Adjustment: time on the real renderer before choosing what to split.

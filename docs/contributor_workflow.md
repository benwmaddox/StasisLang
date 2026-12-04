# Contributor Workflow

## Goal

Make the next useful change, verify it, and leave the repository in a reviewable state.

## Preparation

1. Inspect `git status --short`.
2. If the tree is dirty because a cross-repo inbox synced tracked docs, either commit that sync first or stop if the state is unsafe to modify.
3. Run the baseline validation command: `tools/validate_repo.sh`.
   Its Cargo phase derives four semantic shards from `cargo metadata` and gives
   each Cargo process a 900-second deadline. The inventory assigns every
   selectable workspace target exactly once; an unknown target kind or a
   missing calibrated Windows launch target stops validation with an actionable
   error instead of silently reducing coverage. Every shard retains workspace
   package selection so resolver-v2 feature unification stays unchanged. On
   Windows, the canonical validator selects and verifies the installed x64 MSVC
   Rust toolchain and Visual Studio VC tools from an ordinary Git Bash session;
   it does not require a preloaded developer prompt.
4. If validation fails, fix it first or move the task to `NEEDS INPUT FROM USER` with evidence.
5. Run `tools/install_git_hooks.ps1` once per clone. This repository's pre-commit hook blocks noncanonical staged Stasis source. Run the Android Workshop JIT render-parity emulator gate explicitly for rendering changes; the arm64 release shell has its own package-content and device gates.
6. Codex and other automation must invoke Cargo through `python tools/cargo_cache.py run -- cargo ...`. This shares one repository-owned cache across linked worktrees and disables incremental artifacts only for the child Cargo process. See `docs/cargo_cache_policy.md` for measurement and safe cleanup.

## CI boundaries

- Pull requests run three checks: preflight policy/runtime checks, the consolidated Linux Cargo core, and the `test` summary that fails if either required lane does not succeed.
- The reusable `nightly-validation.yml` workflow keeps the full Rust shard set, browser compiler, cross-platform generics, Windows/VS Code/Android seams, native runtime C tests, and complete validation summary. Nightly release calls it before publication; contributors can also run it manually.
- Performance benchmarks and full network/browser acceptance are manual or nightly-only workflows. Their results gate nightly publication. The package-time contract tests remain in PR preflight, so the benchmark workflow does not repeat them.

## Choose work

1. Read `docs/bugs.md`; choose the highest-severity item in `READY`.
2. If no bug is ready, choose the highest-priority active item from `docs/build_checklist.md`.
3. If no implementation task is available, improve docs, validation, or task hygiene.

## Understand the task

- Read the chosen checklist or bug entry.
- If the task came from PR review feedback, use the included GitHub links and thread context to understand what needs a reply.
- Load only the docs needed for that task.
- Read the relevant Rust and `.stasis` code before proposing changes.

## Tests-First Workflow

1. Write a brief testing plan in working notes or commit history, not for human review.
2. Add or expand automated checks to capture the desired behavior.
3. Run the checks and confirm they fail for the expected reason before implementation.
4. Keep Rust correctness tests runnable by default; `tools/validate_repo.sh` rejects `#[ignore]` under product and test source roots except the reporting-only `hot_render_compiler_microbenchmark`, which runs explicitly with `--ignored`. Put checks that require external credentials or installed tools in explicit examples instead.
5. Keep unsafe Rust inside the audited platform-boundary crates and follow `docs/unsafe_rust.md`; repository validation rejects unsafe blocks in orchestration and product crates.
6. Give focused Cargo test commands an owning target (`--lib`, `--bin <name>`, or `--test <name>`). An unexpected `running 0 tests` is a failed test selection, not a successful check; correct the package, target, or full test path before continuing.


## Reviewer Gate Before Implementation

- Run the personas in `docs/review_personas.md`.
- If any persona is `BLOCKED`, update docs, tests, or plan before changing code.

## Implement

- Make the smallest change that satisfies the failing checks.
- Run the full quality gates after each meaningful change.

## Reviewer Gate After Implementation

- Re-run the personas against the diff.
- Iterate until all personas are `GREEN` or the task is explicitly blocked by missing user input.

## Wrap-Up

1. Update any docs that would prevent repeating the same mistake.
2. If the task came from PR review feedback, reply on GitHub when appropriate with the fix, clarification, or follow-up question.
3. For user-visible graphical work, capture and inspect reviewable evidence in addition to automated checks. Use PNG for a representative still state; use MP4 for motion, timing, animation, input, or multi-step interaction. Keep captures focused on the behavior under review and exclude unrelated windows, notifications, secrets, and personal data.
4. Every AI-authored work summary must include `Visual evidence:` followed by the inspected PNG/MP4 paths and what they prove. Use `Visual evidence: not applicable` when the change has no user-visible behavior. If capture was relevant but unavailable, say so explicitly and record the remaining validation gap.
5. Commit with a message that explains what changed, why, how it was verified, and any residual risks.
6. Append a concise entry to `docs/night_shift_report.md`.

## Stop Conditions

- No `READY` bugs remain and no runnable checklist work remains.
- The task requires a product, design, or business decision from the user.
- Validation cannot be restored safely within the current run.

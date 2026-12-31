# MiaoType agent guide

MiaoType turns mixed Chinese and English speech into an editable draft. The user
decides when to send it. Keep dictation independent of the installed input method.

## Before changing behavior

- Read the affected code and tests. Check the [product draft](docs/prd-zh.md)
  for user expectations and the [design draft](docs/design-zh.md) for engineering
  trade-offs. Treat proposed layouts and milestones as plans until implemented.
- Trace a problem from a real entry point. Keep the fix focused and update the
  relevant draft when an agreed behavior or limitation changes.
- Keep desktop-specific shortcuts, focus detection and paste behavior behind
  capability checks. A missing desktop feature should still leave a usable draft
  when it is safe to retain one.

## Dictation and delivery

- Treat speech as text. Never execute a spoken command, answer a dictated question
  or press Enter to submit it. Keep the original transcript available for comparison.
- Preserve negation, alternatives, units and the association between names and
  values. A clean diff cannot detect an ASR omission. Route risky edits to review.
- Cancel capture promptly and discard late results from cancelled or superseded
  sessions. Allow at most one automatic delivery attempt per session.
- Recheck the target before automatic paste. If focus or clipboard safety is
  uncertain, offer manual retrieval. Never overwrite a newer copy or touch
  `PRIMARY`. A simulated keystroke or clipboard read cannot confirm insertion.
  Report uncertainty and avoid automatic retries.
- Keep processing local by default. Remote processing requires explicit opt-in.
  Limit polishing requests to the transcript, relevant terms and instructions.
  Keep audio, transcripts, clipboard contents and credentials out of logs and Git.

## Verification and review

- Reproduce a bug before fixing it when practical. Add a regression case for the
  observable result. Use synthetic or anonymized fixtures, fake providers and
  controlled event ordering for offline tests.
- For text changes, replay the same inputs before and after. Include explicit
  corrections and unresolved choices, such as “改成 15 秒，不，50 秒” and
  “15 秒还是 50 秒，先不定”. Track critical meaning errors and unnecessary
  review prompts alongside editing time.
- For delivery changes, exercise cancellation during inference, switching fields
  in one window, copying during processing and a non-text clipboard. Record the
  desktop and target app for live checks. Distinguish simulated from observed results.
- Once a Cargo workspace exists, run focused tests first, then `cargo test --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all --check`
  for Rust changes. For documentation, check links and consistency with the drafts.
- In reviews, tie each finding to a changed line, reachable trigger and user-visible
  consequence. Compare with the base revision before attributing a regression.

## Git and handoff

- Preserve unrelated work. Commit, rewrite history, push or open a PR or issue
  only when requested. Inspect staged changes for private data and build outputs.
- Use focused English Conventional Commits, for example
  `fix(delivery): preserve text copied during transcription`.
- Before releasing `v<version>`, match `[workspace.package].version` in
  `Cargo.toml` and write user-facing release notes in
  `docs/release/releasenote-<version>.md` (for example,
  `docs/release/releasenote-0.1.0.md` for tag `v0.1.0`). The release workflow
  verifies this file exists and uses it as the GitHub Release body; keep
  private paths, transcripts, credentials and unverified desktop claims out of
  it.
- Summarize the change, checks run and remaining gaps. State which claims still
  need recordings, a live desktop or a specific provider to confirm.

# Contributing

## Language

Everything written into this repository is in **English**: code, comments, UI text, commit
messages, pull requests, issues, plans, and documentation.

## Before Opening a Pull Request

Run the same checks as CI ([.github/workflows/ci.yml](.github/workflows/ci.yml)):

```bash
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy -p tlstack-core --no-default-features --all-targets --locked -- -D warnings
cargo test --release --workspace --locked
cargo build --release --workspace --locked
python tools/third_party_notices.py --check
```

After changing dependencies, regenerate the notices file:

```bash
python tools/third_party_notices.py
```

## Local-Only Verification (Real GPU & Real Data)

Hosted CI runners lack a hardware GPU and the local RAW sequence (`tests/TL01`), so GPU parity
tests return early there and `#[ignore]` tests are skipped. Before tagging a release or closing
a phase, run locally on a machine with a hardware GPU:

```bash
cargo test --release --workspace --locked gpu_adapter_report -- --nocapture
cargo test --release --workspace --locked -- --ignored
```

Then walk through [docs/manual-test-checklist.md](docs/manual-test-checklist.md).

The full engineering rules and quality gates are in
[ROADMAP_PLAN.md §14](ROADMAP_PLAN.md#14-engineering-rules-and-quality-gates). See
[docs/README.md](docs/README.md) for the complete documentation index.

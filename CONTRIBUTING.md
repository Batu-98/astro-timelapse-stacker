# Contributing

## Language

Everything written into this project is in **English**: code, comments, UI text, commit
messages, pull requests, issues, plans and documentation.

Documents written in Turkish before this rule (2026-12-17), such as `ROADMAP_PLAN.md`,
are translated when they are next revised.

## Before opening a pull request

Run the same checks as CI (`.github/workflows/ci.yml`):

```
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy -p tlstack-core --no-default-features --all-targets --locked -- -D warnings
cargo test --release --workspace --locked
cargo build --release --workspace --locked
```

After changing dependencies, regenerate the notices:

```
python tools/third_party_notices.py
```

The engineering rules and quality gates are in `ROADMAP_PLAN.md`, section 14.

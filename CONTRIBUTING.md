# Contributing to Kprompter

Thanks for helping out! Bug reports, ideas and pull requests are all welcome.

## Before you start

- Found a bug or have an idea? Open an issue using one of the templates.
- Planning a big change? Open an issue first so we can agree on the approach.

## Build and test

Install the build dependencies listed in the [README](README.md#install), then:

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked -j 4
cargo build --release --locked
```

Tips:

- On Arch Linux, build with `AWS_LC_SYS_STATIC=1` to avoid an `aws-lc` linker clash.
- Add `--offline` to cargo if your dependencies are already downloaded.
- The first build compiles a lot of code (speech and GPU libraries), so give it a few minutes.

## Pull requests

- Keep changes small and focused. One idea per pull request.
- Make sure the four commands above pass. CI runs the same checks.
- If you change what users see, add a line to the top of [CHANGELOG.md](CHANGELOG.md) in plain English.
- If you change settings or shortcuts, update [CONFIGURATION.md](CONFIGURATION.md) or [KEYBINDINGS.md](KEYBINDINGS.md).
- Changing a workflow? Run [`actionlint`](https://github.com/rhysd/actionlint) first.

## Releases

Maintainers release by bumping `version` in `Cargo.toml` and adding a matching section to `CHANGELOG.md`. Pushing to `main` then builds and publishes every package automatically. If the version tag already exists, nothing is rebuilt.

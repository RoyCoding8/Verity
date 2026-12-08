# Verity

Local-first CLI for delegating coding tasks to Pi agents. Each task runs in an isolated Git worktree, and checked tasks must pass their tests or formal checks before you can merge them.

## Status

Early developement. Expect breaking changes. A desktop app is planned.

## Build

```sh
cargo build --release -p verity-cli
./target/release/verity capabilities
```

Install `verity` onto your `PATH` with `cargo install --path crates/verity-cli`.

## License

Licensed under [Apache-2.0](LICENSE).

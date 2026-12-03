# Contributing

Thanks for your interest in OpenCPU.

## Contributor license agreement

OpenCPU's platform crates are offered under two licenses: the AGPL-3.0 and a
commercial license (see [LICENSING.md](LICENSING.md)). To keep that possible,
every contribution must be covered by a contributor license agreement (CLA)
with Atlantic. The CLA:

- keeps the copyright of your contribution with you;
- grants Atlantic a perpetual, worldwide, royalty-free license to use, modify
  and relicense your contribution, including under commercial terms;
- includes a patent license for your contribution;
- confirms that you have the right to make the contribution.

The CLA is not published yet. Until it is, pull requests can be discussed but
not merged.

## Licenses of contributions

Contributions to a crate are released under that crate's license as well:
Apache-2.0 for the core and AGPL-3.0-only for the platform crates.

## Before sending a change

```bash
cargo fmt --all
cargo clippy --workspace --all-targets
cargo test --workspace
```

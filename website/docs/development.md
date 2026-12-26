---
title: Development and releases
description: Build Foreman and the documentation site from the source checkout.
---

## Interface changes

Follow the [Foreman design system](https://github.com/banksio/foreman/blob/main/DESIGN.md) for presentation, command examples, accessibility and regression checks. The shared Rust renderer lives in `src/ui/`.

## Build and test

```bash
git clone https://github.com/banksio/foreman.git
cd foreman
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

CI uses Rust 1.100.0. Use a disposable Debian or Raspberry Pi OS host for package, reboot, timer and Docker integration tests. The container package test verifies installation, reinstallation, removal and purge on Debian 12.

If a machine-readable output type changes, regenerate its schema with `cargo run --locked -- __schemas schemas` and include the schema diff with the change.

## Preview the documentation

Use Node.js 24 and npm.

```bash
cd website
npm ci
npm run start
```

`npm run build` makes the production static site. The Pages workflow publishes the built site from `main` using the repository's GitHub Actions Pages source.

## Release

Use Conventional Commits and the Git Flow branch model in the repository's agent guide. Merging a versioned `release/MAJOR.MINOR.PATCH` or `hotfix/MAJOR.MINOR.PATCH` pull request into `main` automatically verifies `Cargo.toml`, `CHANGELOG.md`, and `install.sh`, creates and pushes the annotated `vMAJOR.MINOR.PATCH` tag on the merge commit, and runs the release workflow. You can also trigger the workflow by pushing an annotated `vMAJOR.MINOR.PATCH` tag manually. The release workflow tests and builds both architectures against Debian 12 and validates the packages. Once both builds pass, it generates GitHub release notes from Conventional Commits since the previous release, signs the standalone binaries, and publishes the complete release with checksums. [Repository agent guide](https://github.com/banksio/foreman/blob/main/AGENTS.md)

## Standalone release signing

Configure the GitHub Actions repository secret `RELEASE_SIGNING_KEY` with the PEM for a delegated Ed25519 private key authorized by the tagged keyring. Keep the Ed25519 root private key offline. The signer verifies the keyring and checks that the delegate is authorized before the workflow publishes the packages, binaries, keyring, manifest, detached signatures and checksums.

To retry an existing annotated tag, run the Release workflow from `main` and enter the tag. The workflow can complete an existing draft and skips publication for a release that is already public.

The public trust anchor is pinned in the Rust binary and bootstrap installer. The signed keyring in `signing/` delegates authority to release keys. To rotate a delegate, generate a new Ed25519 key, update `signing/keyring.json` with a strictly higher revision, and sign the new file offline with the root. Include both valid delegates during a transition if needed. Leave revoked keys out of the new record. Installations record the highest keyring revision they apply. Use `openssl pkeyutl -sign -rawin -inkey ROOT_PRIVATE_KEY -in signing/keyring.json -out signing/keyring.sig` to sign the new record. The manifest expires within 180 days of signing and by its delegate's expiry date. Publish a new release before the active manifest expires.

A lost or compromised root requires an authenticated maintainer announcement and a fresh trusted bootstrap. Release-key rotation under the existing root leaves the embedded trust anchor intact.

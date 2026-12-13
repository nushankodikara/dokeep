---
name: dokeep-verify
description: Runs the mandatory Dokeep verification suite (Rust unit tests, per-feature integration tests, release build check, and Docker image build) after any code, Cargo, or Docker change.
---

# Dokeep Verification Skill

Run this verification procedure after every code, `Cargo.toml`, `Cargo.lock`, `Dockerfile`, or `docker-compose.yml` change.

## Procedure

1. Run all Rust unit tests and per-feature integration tests:
   ```sh
   cargo test -- --nocapture
   ```
2. Verify that every individual feature test passes with zero failures.
3. Verify that the release binary compiles without errors:
   ```sh
   cargo check --release
   ```
4. When `Cargo.toml`, `Cargo.lock`, `Dockerfile`, or `docker-compose.yml` changed, build the Docker image to verify container compatibility:
   ```sh
   docker build -t dokeep:verify .
   ```
5. Verify that `TODO.md` reflects any newly integrated or modified Paperless-ngx features.
6. Confirm that all modified documentation follows ASD-STE100 and contains zero emojis.

# Temporary compile-time dependency exception

The current dependency path `model-runtime → tokenizers 0.22.2 → paste 1.0.15`
has a temporary maintenance exception, approved on 13 October 2026. Review or
remove it before **13 October 2027**, or before changing that dependency path.
The policy gate rejects builds on or after the deadline.

`paste` is unmaintained ([RUSTSEC-2024-0436](https://rustsec.org/advisories/RUSTSEC-2024-0436.html)).
This advisory reports maintenance risk, rather than a specific vulnerability.
A version bump is not sufficient unless the resolved Rust dependency graph
actually removes `paste` and tokeniser behaviour remains compatible.

## Scope and enforcement

The original approved dependency is a compile-time proc-macro through
`model-runtime → tokenizers 0.22.2 → paste 1.0.15`. Its exact tokeniser and target
constraints remain intact. A separate 30 October review below admits the exact
EVM additions until an earlier deadline. Maintenance risk remains: future defects
may have no upstream fix. Neither exception certifies code security or waives
other vulnerability, source, licence or integrity checks.

Run the complete policy gate with:

```sh
python3 scripts/check_dependency_policy.py
```

The wrapper checks the resolved all-feature graph for the exact versions,
proc-macro target and reviewed direct dependents before invoking
`cargo deny --locked check`. It rejects new users, version changes and removal
of paste while its exception remains. The original tokeniser-only path expires
on 2027-10-13 UTC; the EVM additions expire on 2027-01-30 UTC. Public CI runs this
wrapper.

Direct `cargo deny check` honours the named advisory exception but does not enforce
this deadline or path guard. Use the wrapper for release qualification. The date
is an enforced review deadline, not a scheduled reminder.

## EVM compile-time additions, 30 October 2026

The exact additional direct parents of `paste 1.0.15` are `alloy-primitives 1.7.3`,
`syn-solidity 1.7.3`, and `ark-ff 0.3.0`, `0.4.2` and `0.5.0`. The resolved
metadata includes the Arkworks parents even where the chosen native precompile
backend does not compile them. The check deliberately retains this conservative
scope rather than filtering out optional or other-target paths. The original
`tokenizers 0.22.2` parent must still be present.

Source review found token pasting for Alloy fixed-map aliases, Solidity syntax
constructors and Arkworks field arithmetic identifiers; the latter two Arkworks
versions retain a manifest dependency without a direct source invocation. Paste
still has only the reviewed proc-macro library target. Generated code affects
runtime behaviour, and build-time proc-macros are trusted build inputs, so this
qualification accepts maintenance risk rather than claiming compile-time code
is harmless. The exact source and archive checksums of paste and all additional
parents are bound by the [simulation dependency guard](local-simulation-dependency-review.md).

These additions require re-review before **2027-01-30 UTC**. Partial parent sets,
upgrades, new direct consumers, source changes and an obsolete exception fail the
gate. The existing 2027-10-13 deadline is not extended. No further paste consumer
inherits this review; prefer supported upstream removal when available.

## Removing or renewing the exception

Prefer a stable tokeniser release that removes paste. Before adopting it, test
artefact loading, added and special tokens, truncation behaviour, Unicode and
whitespace boundaries, and pinned Ollama/Qwen token-count parity. Remove the
advisory exception and temporary guard when no longer needed. Renewing it needs a
new documented review; do not silently extend the deadline.

## Duplicate-version warnings

The reviewed 24 October 2026 baseline in `deny.toml` skips duplicate warnings for
exact older versions required by Tauri/platform bindings, build tooling and the
coexisting RustCrypto dependency generations. It does not skip advisory,
licence, source or yanked-version checks for those packages. New duplicate
versions still warn; remove obsolete baseline entries when dependencies change.
The policy runner hides repeated inclusion graphs to keep CI output readable.
Obsolete GTK advisory exceptions have been removed: the supported macOS graph
does not encounter them. Any future Linux support requires a fresh dependency
policy review. The remaining `proc-macro-error` exception concerns build tooling,
not GTK runtime access.

The advisory check explicitly covers unmaintained transitive dependencies.
Cargo-deny 0.22.3 defaults to checking direct workspace dependencies for
maintenance advisories. Checking the full graph keeps the existing narrow
`paste`, `proc-macro-error` and Unicode exceptions active and reviewable.
[Cargo-deny advisory configuration](https://embarkstudios.github.io/cargo-deny/checks/advisories/cfg.html#unmaintained).

The lockfile includes `ctutils` 0.4.5 and Tokio 1.53.3 for RUSTSEC-2026-0385 and
RUSTSEC-2026-0386. These advisories are not ignored.


## Wallet cryptography updates, 24–26 October 2026

RUSTSEC-2026-0387 (published 23 October) affects the previously locked
`crypto-bigint` 0.5.5, inherited through `bip32` 0.5.3 → `k256` 0.13.4 →
`elliptic-curve` 0.13.8. This chain predated the model-import changes.

The stable upstream upgrade uses `bip32` 0.6.0, `k256` 0.14.0,
`elliptic-curve` 0.14.1 and patched `crypto-bigint` 0.7.9, with `ctutils` 0.4.5.
The initial 24 October update selected 0.7.6. Upstream subsequently yanked
0.7.6–0.7.8 following the `NonZero<T>` multiplication trait correction in
[RustCrypto #1373](https://github.com/RustCrypto/crypto-bigint/pull/1373).
The 26 October follow-up changes only the locked `crypto-bigint` version and
checksum to 0.7.9. Registry yank status is live metadata: an unchanged lockfile
can therefore begin failing dependency policy after previously passing.
The removed `std` feature of `bip32` is replaced by its `alloc` feature; the pure
Rust secp256k1 implementation remains selected. No advisory exception, crypto
backend replacement or wallet-format migration is introduced.

API adaptation preserves uncompressed SEC1 public keys, deterministic recoverable
signatures and explicit rejection of high-`s` signatures. Existing fixed address
and signature vectors, vault reopen/restore tests, approval expiry and durable
single-use checks qualify the integration. The duplicate baseline also covers
exact older HMAC, SHA-2 and RNG trait versions still required by other subsystems;
these entries affect duplicate warnings only, not vulnerability checks.


## Registry yanks, 11 December 2026

The dependency policy rejected `ecdsa` 0.17.0 and the `serde`, `serde_core`
and `serde_derive` 1.0.229 releases after crates.io yanked them. The lockfile
now uses 1.0.230 for the three Serde crates. The wallet uses `ecdsa` 0.17.1,
which requires a newer `elliptic-curve` patch release and resolves to 0.14.3.
Its `bip32` 0.6.0 and `k256` 0.14.0 versions are unchanged. The dependency
policy continues to deny yanked versions. [Serde release](https://github.com/serde-rs/serde/releases/tag/v1.0.230) ·
[RustCrypto advisory and fix](https://rustsec.org/advisories/RUSTSEC-2026-0662.html).

## GTK lockfile yank, 28 December 2026

Tauri's GTK dependency resolves `field-offset` in the cross-platform lockfile.
Crates.io yanked 0.3.6 and 0.3.7. GTK's `^0.3` requirement accepts the
unyanked 0.3.8 release, which retains `memoffset` and drops its `rustc_version`
build dependency. The dependency policy still denies yanked versions.
[Crates.io registry record](https://index.crates.io/fi/el/field-offset).

## Public EVM verification arithmetic, 30 October 2026

Local Revm/Base dependencies reintroduce affected `crypto-bigint 0.5.5` for public
recovery/verification. The wallet upgrade above remains intact and its graph
cannot reach that older version. A separate exact applicability exception with
source/checksum/consumer guards expires on 2027-01-30 UTC; see
[local simulation dependency review](local-simulation-dependency-review.md).
The older version remains vulnerable for secret arithmetic. This is not a
rollback of wallet cryptography, a patched-version claim or a global waiver.
